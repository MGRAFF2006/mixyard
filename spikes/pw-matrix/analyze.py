"""Independent audio oracle for the pw-matrix spike (numpy only, no engine code).

gains   write a deterministic send matrix (mix-minus: mix m never hears source m)
amps    per-tone amplitude of each captured mix vs the expected gain matrix
clicks  second-difference discontinuity of a captured single tone
lag     frame lag between channel 0 (reference) and channel 2 (processed)
track   per-window amplitude of given tones (dropout / continuity checks)
"""
import argparse
import json
import random
import sys

import numpy as np


def read_raw(path, channels):
    x = np.fromfile(path, dtype="<f4")
    x = x[: len(x) // channels * channels]
    return x.reshape(-1, channels).astype(np.float64)


def tone_amp(x, f, rate):
    t = np.arange(len(x)) / rate
    return 2.0 / len(x) * abs(np.sum(x * np.exp(-2j * np.pi * f * t)))


def db(v):
    return 20 * np.log10(max(v, 1e-12))


def cmd_gains(a):
    rng = random.Random(a.seed)
    lines = []
    for s in range(a.sources):
        for m in range(a.mixes):
            if s == m:
                continue  # mix-minus
            gdb = rng.uniform(-24.0, 6.0)
            muted = 1 if rng.random() < 0.15 else 0
            lines.append(f"{s} {m} {10 ** (gdb / 20):.9f} {muted}")
    open(a.out, "w").write("\n".join(lines) + "\n")


def load_gains(path):
    g = {}
    for line in open(path):
        f = line.split()
        if f:
            g[(int(f[0]), int(f[1]))] = (float(f[2]), f[3] == "1")
    return g


def cmd_amps(a):
    gains = load_gains(a.gains)
    result = {"mixes": [], "ok": True}
    worst_err, worst_floor = 0.0, -999.0
    for m in range(a.mixes):
        x = read_raw(f"{a.dir}/rec{m}.raw", 2)
        start = int(a.skip * a.rate)
        windows = (len(x) - start) // a.rate
        if windows < 1:
            result["ok"] = False
            result["mixes"].append({"mix": m, "error": f"only {len(x)} frames captured"})
            continue
        mix = {"mix": m, "windows": windows, "sends": []}
        for s in range(a.sources):
            g, muted = gains.get((s, m), (0.0, False))
            expect = 0.0 if muted or (s, m) not in gains else g
            for ch, off in ((0, 0.0), (1, a.step / 2)):
                f = a.base + a.step * s + off
                meas = [
                    tone_amp(x[start + w * a.rate : start + (w + 1) * a.rate, ch], f, a.rate) / a.amp
                    for w in range(windows)
                ]
                lo, hi = min(meas), max(meas)
                if expect > 0:
                    err = max(abs(db(lo) - db(expect)), abs(db(hi) - db(expect)))
                    worst_err = max(worst_err, err)
                    state = "send"
                else:
                    err = None
                    worst_floor = max(worst_floor, db(hi))
                    state = "muted" if (s, m) in gains else "mix-minus"
                if ch == 0:
                    mix["sends"].append({"source": s, "state": state, "expect_db": round(db(expect), 3) if expect else None,
                                         "meas_db": round(db(hi), 3), "err_db": None if err is None else round(err, 5)})
        result["mixes"].append(mix)
    result["worst_send_err_db"] = round(float(worst_err), 6)
    result["loudest_absent_db"] = round(float(worst_floor), 2)
    result["ok"] = bool(result["ok"] and worst_err < a.tol_db and worst_floor < -90)
    json.dump(result if a.verbose else {k: v for k, v in result.items() if k != "mixes"}, sys.stdout)
    print()
    return 0 if result["ok"] else 1


def cmd_clicks(a):
    x = read_raw(a.raw, 2)[:, 0]
    x = x[int(a.skip * a.rate) : len(x) - int(0.2 * a.rate)]
    d2 = np.abs(x[2:] - 2 * x[1:-1] + x[:-2])
    bound = a.amp * (2 * np.pi * a.freq / a.rate) ** 2  # steady sine
    i = int(np.argmax(d2))
    over = int(np.sum(d2 > 2 * bound))
    # Signal must actually have changed: report level before/after the action window.
    q = len(x) // 6
    out = {"max_d2_over_sine_bound": round(float(d2[i] / bound), 2), "samples_over_2x_bound": over,
           "at_s": round(a.skip + i / a.rate, 4), "rms_first_sixth": round(float(np.sqrt(np.mean(x[:q] ** 2))), 4),
           "rms_middle": round(float(np.sqrt(np.mean(x[len(x) // 2 - q // 2 : len(x) // 2 + q // 2] ** 2))), 4)}
    json.dump(out, sys.stdout)
    print()


def cmd_lag(a):
    x = read_raw(a.raw, 4)
    x = x[int(a.skip * a.rate) :]
    ref, sig = x[:, 0], x[:, 2]
    n = min(len(ref), a.rate * 2)
    ref, sig = ref[:n], sig[:n]
    best, best_lag = -1, None
    for lag in range(-a.max_lag, a.max_lag + 1):
        if lag >= 0:
            c = np.dot(ref[: n - lag], sig[lag:])
        else:
            c = np.dot(ref[-lag:], sig[: n + lag])
        if c > best:
            best, best_lag = c, lag
    norm = best / np.sqrt(np.dot(ref, ref) * np.dot(sig, sig))
    json.dump({"lag_frames": best_lag, "correlation": round(float(norm), 6)}, sys.stdout)
    print()


def cmd_track(a):
    x = read_raw(a.raw, 2)[:, 0]
    w = int(a.win * a.rate)
    freqs = [float(f) for f in a.freqs.split(",")]
    rows = []
    for i in range(len(x) // w):
        seg = x[i * w : (i + 1) * w]
        rows.append([round(i * a.win, 2)] + [round(db(tone_amp(seg, f, a.rate) / a.amp), 2) for f in freqs])
    json.dump({"freqs": freqs, "rows": rows}, sys.stdout)
    print()


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("gains")
    p.add_argument("--sources", type=int, required=True)
    p.add_argument("--mixes", type=int, required=True)
    p.add_argument("--seed", type=int, default=11)
    p.add_argument("--out", required=True)
    p = sub.add_parser("amps")
    for k, t, d in (("sources", int, 8), ("mixes", int, 6), ("rate", int, 48000), ("amp", float, 0.05),
                    ("base", float, 300.0), ("step", float, 100.0), ("skip", float, 1.0), ("tol-db", float, 0.01)):
        p.add_argument("--" + k, type=t, default=d)
    p.add_argument("--dir", required=True)
    p.add_argument("--gains", required=True)
    p.add_argument("--verbose", action="store_true")
    p = sub.add_parser("clicks")
    p.add_argument("--raw", required=True)
    for k, t, d in (("rate", int, 48000), ("amp", float, 0.5), ("freq", float, 1000.0), ("skip", float, 1.0)):
        p.add_argument("--" + k, type=t, default=d)
    p = sub.add_parser("lag")
    p.add_argument("--raw", required=True)
    for k, t, d in (("rate", int, 48000), ("skip", float, 1.0), ("max-lag", int, 4096)):
        p.add_argument("--" + k, type=t, default=d)
    p = sub.add_parser("track")
    p.add_argument("--raw", required=True)
    p.add_argument("--freqs", required=True)
    for k, t, d in (("rate", int, 48000), ("amp", float, 0.05), ("win", float, 0.1)):
        p.add_argument("--" + k, type=t, default=d)
    a = ap.parse_args()
    sys.exit({"gains": cmd_gains, "amps": cmd_amps, "clicks": cmd_clicks, "lag": cmd_lag, "track": cmd_track}[a.cmd](a) or 0)


if __name__ == "__main__":
    main()
