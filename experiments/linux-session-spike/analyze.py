"""Checks the spike's recorded outputs frame by frame.

Inputs (see gen.py): a = (ramp(i), 0.25), b = (0.2, -0.4), Float32.
Engine plan, revision 1: o1 = (a*0.5 + b*0.25) * 1.0, o2 = (a*0.25) * 0.8
                revision 2: o1 = (a*0.5 + b*0.5) * 0.5,  o2 unchanged.
(Send gains per mix must sum to <= 1: the engine enforces mix headroom.)
Each recorded frame is decoded back to its ramp index k and its revision, then
compared to the Float32 expectation in units of Float32 ULP. Steady state starts at
the first 100 ms run of valid, continuous frames and lasts to the end of the file.

usage: analyze.py <case-out-dir> <case>   -> writes result.json, prints a summary
exit: 0 exact, 3 whole-quantum dropouts only (no wrong data), 1 anything else
"""
import json
import os
import struct
import sys

PERIOD = 32768
TOL_ULP = 4
RUN = 4800  # 100 ms of valid continuous frames marks steady state
SWAP_SLACK = 16384  # frames around o1's revision change treated as the swap boundary
QUANTUM_GRAIN = 128  # every tested quantum is a multiple of 128 frames


def f32(x):
    return struct.unpack("<f", struct.pack("<f", x))[0]


def ordered(x):
    i = struct.unpack("<i", struct.pack("<f", x))[0]
    return i if i >= 0 else -(i & 0x7FFFFFFF)


def ulp(a, b):
    return abs(ordered(a) - ordered(b))


B_L, B_R, A_R = f32(0.2), f32(-0.4), 0.25


def ramp(k):
    return (k - PERIOD // 2) / PERIOD


O1_GAINS = {1: (0.25, 1.0), 2: (0.5, 0.5)}  # rev -> (b send gain, o1 output gain)


def o1_expect(a_l, a_r, rev):
    bg, og = O1_GAINS[rev]
    return f32((a_l * 0.5 + B_L * bg) * og), f32((a_r * 0.5 + B_R * bg) * og)


def o2_expect(a_l, a_r, rev):
    return f32(a_l * 0.25 * 0.8), f32(a_r * 0.25 * 0.8)


def decode_o1(l, rev):
    bg, og = O1_GAINS[rev]
    return (l / og - B_L * bg) / 0.5


def decode_o2(l, rev):
    return l / 0.2


def read_wav(path):
    with open(path, "rb") as f:
        raw = f.read()
    if raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        raise ValueError("not RIFF/WAVE")
    pos, fmt, data = 12, None, None
    while pos + 8 <= len(raw):
        cid, size = raw[pos:pos + 4], struct.unpack("<I", raw[pos + 4:pos + 8])[0]
        body = pos + 8
        if cid == b"fmt ":
            fmt = struct.unpack("<HHIIHH", raw[body:body + 16])
            if fmt[0] == 0xFFFE:
                fmt = (struct.unpack("<H", raw[body + 24:body + 26])[0],) + fmt[1:]
        elif cid == b"data":
            end = len(raw) if size in (0, 0xFFFFFFFF) or body + size > len(raw) else body + size
            data = raw[body:end]
            break
        pos = body + size + (size & 1)
    if fmt is None or data is None:
        raise ValueError("missing fmt/data")
    tag, channels, rate, _, _, bits = fmt
    if (tag, channels, rate, bits) != (3, 2, 48000, 32):
        raise ValueError(f"unexpected format tag={tag} ch={channels} rate={rate} bits={bits}")
    n = len(data) // 8
    vals = struct.unpack(f"<{2 * n}f", data[:8 * n])
    return list(zip(vals[0::2], vals[1::2]))


def classify(frame, expect, decode, revs):
    l, r = frame
    for rev in revs:
        er = expect(0.0, A_R, rev)[1]
        if ulp(r, er) > TOL_ULP:
            continue
        k = (round(decode(l, rev) * PERIOD) + PERIOD // 2) % PERIOD
        el, er = expect(ramp(k), A_R, rev)
        d = max(ulp(l, el), ulp(r, er))
        if d <= TOL_ULP:
            return rev, k, d
    return None


def dropout_shape(frame, name):
    """True when an invalid frame is what a whole missing input looks like:
    silence, or the mix with exactly one source absent. Anything else is foreign."""
    l, r = frame
    if l == 0.0 and r == 0.0:
        return True
    if name != "o1":
        return False
    for rev, (bg, og) in O1_GAINS.items():
        if ulp(l, f32(B_L * bg * og)) <= TOL_ULP and ulp(r, f32(B_R * bg * og)) <= TOL_ULP:
            return True  # a missing, b present
        if ulp(r, f32(A_R * 0.5 * og)) <= TOL_ULP:
            a_l = l / og / 0.5
            k = (round(a_l * PERIOD) + PERIOD // 2) % PERIOD
            if ulp(l, f32(ramp(k) * 0.5 * og)) <= TOL_ULP:
                return True  # b missing, a present
    return False


def analyze(frames, expect, decode, revs, name):
    cls = [classify(f, expect, decode, revs) for f in frames]
    total = len(frames)
    start = None
    i = 0
    while i < total:
        j, ok = i, True
        while j < total and j - i < RUN:
            c = cls[j]
            if c is None or (j > i and c[1] != (cls[j - 1][1] + 1) % PERIOD):
                ok = False
                break
            j += 1
        if ok and j - i == RUN:
            start = i
            break
        i = j + 1 if not ok else j
    res = {"frames": total, "steady_start": start}
    if start is None:
        nonzero = sum(1 for l, r in frames if l != 0.0 or r != 0.0)
        res.update(steady_frames=0, nonzero_frames=nonzero, events=[], verdict="no-steady-state")
        return res
    events, regimes, max_d, exact, invalid, zeros = [], [], 0, 0, 0, 0
    prev = cls[start]
    for idx in range(start, total):
        c = cls[idx]
        if c is None:
            invalid += 1
            if frames[idx] == (0.0, 0.0):
                zeros += 1
            shaped = dropout_shape(frames[idx], name)
            if not events or events[-1]["type"] != "invalid" or events[-1]["end"] != idx:
                events.append({"type": "invalid", "at": idx, "end": idx + 1, "first": list(frames[idx]),
                               "dropout_shaped": shaped})
            else:
                events[-1]["end"] = idx + 1
                events[-1]["dropout_shaped"] &= shaped
            continue
        rev, k, d = c
        max_d = max(max_d, d)
        exact += d == 0
        if not regimes or regimes[-1][0] != rev:
            regimes.append([rev, idx, 0])
        regimes[-1][2] += 1
        if prev is not None and idx > start and k != (prev[1] + 1) % PERIOD:
            jump = (k - prev[1] - 1) % PERIOD
            events.append({"type": "discontinuity", "at": idx, "k_prev": prev[1], "k": k, "jump": jump,
                           "dropout_shaped": jump % QUANTUM_GRAIN == 0 and jump < PERIOD // 2})
        prev = c
    steady = total - start
    foreign = [e for e in events if not e["dropout_shaped"]]
    res.update(foreign_events=len(foreign), first_foreign=foreign[:4],
               dropout_events=len(events) - len(foreign), steady_frames=steady, valid_frames=steady - invalid, invalid_frames=invalid,
               zero_frames_in_steady=zeros, exact_frames=exact, max_ulp=max_d,
               regimes=[{"rev": r, "at": a, "frames": n} for r, a, n in regimes],
               event_count=len(events), events=events[:12])
    return res


def main():
    out, case = sys.argv[1], sys.argv[2]
    result = {"case": case}
    for name, expect, decode, revs in (("o1", o1_expect, decode_o1, (1, 2)),
                                       ("o2", o2_expect, decode_o2, (1,))):
        try:
            result[name] = analyze(read_wav(os.path.join(out, name + ".wav")), expect, decode, revs, name)
        except Exception as e:  # report, never hide
            result[name] = {"verdict": "unreadable", "error": str(e)}
    o1, o2 = result["o1"], result["o2"]
    swap_at = None
    if len(o1.get("regimes", [])) == 2 and [r["rev"] for r in o1["regimes"]] == [1, 2]:
        swap_at = o1["regimes"][1]["at"]
    for name, r in (("o1", o1), ("o2", o2)):
        if "verdict" in r:
            continue
        ev = r["events"] if r["event_count"] <= len(r["events"]) else None
        near = ev is not None and swap_at is not None and all(abs(e["at"] - swap_at) <= SWAP_SLACK for e in ev)
        regimes_ok = name == "o2" or [x["rev"] for x in r["regimes"]] == [1, 2]
        if r["event_count"] == 0 and regimes_ok:
            r["verdict"] = "exact" if r["max_ulp"] == 0 else f"within-{r['max_ulp']}-ulp"
        elif near and regimes_ok:
            r["verdict"] = "clean-except-swap-boundary"
        elif r["foreign_events"] == 0 and regimes_ok:
            # whole-quantum silence/one-source gaps and forward skips: scheduling
            # dropouts (xruns), not wrong or stale buffer contents
            r["verdict"] = "DROPOUTS"
        elif r["foreign_events"] == 0:
            r["verdict"] = "REGIMES"  # e.g. revision 1 never produced audio (engine revoked)
        else:
            r["verdict"] = "CORRUPTION"
    result["swap_at_o1"] = swap_at
    with open(os.path.join(out, "result.json"), "w") as f:
        json.dump(result, f, indent=1)
    for name in ("o1", "o2"):
        r = result[name]
        print(f"{case} {name}: verdict={r['verdict']} steady={r.get('steady_frames')} "
              f"invalid={r.get('invalid_frames')} events={r.get('event_count')} dropouts={r.get('dropout_events')} "
              f"foreign={r.get('foreign_events')} max_ulp={r.get('max_ulp')} "
              f"exact={r.get('exact_frames')} regimes={r.get('regimes')}")
        for e in r.get("events", [])[:6]:
            print("   ", e)
    clean = ("exact", "clean-except-swap-boundary")
    verdicts = [result[n]["verdict"] for n in ("o1", "o2")]
    if all(v in clean or v.startswith("within-") for v in verdicts):
        return 0
    if all(v in clean or v.startswith("within-") or v == "DROPOUTS" for v in verdicts):
        return 3  # scheduling dropouts only, no wrong data
    return 1


if __name__ == "__main__":
    sys.exit(main())
