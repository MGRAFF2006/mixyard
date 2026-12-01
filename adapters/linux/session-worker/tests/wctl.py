"""Drives mixyard-pw-worker in CI cases without the runtime (standard library only).

  wctl.py plan [options]            print one `apply` line for the test scenario
  wctl.py wait LOG (--reply ID | --event NAME [--key K] [--state S]) [--since N] [--timeout S]
                                    wait for a worker output line, print it
  wctl.py lines LOG                 number of lines in LOG (a --since mark)
  wctl.py gainstep --captured WAV --gains 1,0.5,0,0.5 [--max-ramp N] [--min-segment N]
                                    a recorded `ramp` signal (W7 harness) passes
                                    through these output gains in order, each
                                    change within N frames, exact in between

Scenario (one fixed config, so cases can predict every output exactly):
  sources  a (app "app-a"), b (app "app-b"), mic (mic, ci_hw_source)
  mixes    m1 = a, m2 = b, m3 = mic             (each send gain 1, stereo)
  outputs  o1: m1 -> virtual mic v1, o2: m2 -> v2, o3: m3 -> v3,
           spk: m1 -> device ci_hw_sink
`--drop-source b` removes b, m2 and o2 (a port-layout change).

wait exits 0 when a matching line arrived (for --reply: and it is ok:true,
unless --expect-error CODE names its error code), 1 on a wrong reply and 2 on
timeout or a fatal event.
"""
import argparse
import json
import math
import os
import struct
import sys
import time

DEVICE_PREFIX = "pipewire:node.name:"


def scenario(rate, revision, generation, max_frames, drop):
    def keep(x):
        return x not in drop

    sources = [
        ("a", {"kind": "app", "applicationId": "app-a"}),
        ("b", {"kind": "app", "applicationId": "app-b"}),
        ("mic", {"kind": "mic", "deviceUid": DEVICE_PREFIX + "ci_hw_source"}),
    ]
    sources = [s for s in sources if keep(s[0])]
    mixes = [m for m in ("m1", "m2", "m3") if not (m == "m2" and "b" in drop)]
    sends = [{"source": s, "mix": m, "gain": 1.0} for s, m in (("a", "m1"), ("b", "m2"), ("mic", "m3"))
             if keep(s) and m in mixes]
    outputs = [
        ("o1", "m1", {"kind": "virtual-input", "endpointId": "v1"}),
        ("o2", "m2", {"kind": "virtual-input", "endpointId": "v2"}),
        ("o3", "m3", {"kind": "virtual-input", "endpointId": "v3"}),
        ("spk", "m1", {"kind": "device", "deviceUid": DEVICE_PREFIX + "ci_hw_sink"}),
    ]
    outputs = [o for o in outputs if o[1] in mixes]
    fmt = {"channels": 2, "sampleRateHz": rate}
    stereo = ["FL", "FR"]
    config = {
        "schemaVersion": 2,
        "revision": revision,
        "sources": [{"id": i, "selector": sel} for i, sel in sources],
        "mixes": [{"id": m, "name": m, "channels": 2, "sampleRateHz": rate} for m in mixes],
        "sends": sends,
        "outputs": [{"id": i, "mix": m, "target": t, "gain": 1.0} for i, m, t in outputs],
    }
    host = {
        "config": config,
        "inventory": {
            "schemaVersion": 2, "revision": 1, "platform": "linux", "evidence": "simulated",
            "sources": [{"observedId": "source:" + i, "selector": sel, "origin": "external", "format": fmt}
                        for i, sel in sources],
            "outputs": [{"observedId": "output:" + i, "target": t, "format": fmt} for i, _, t in outputs],
        },
        "generation": generation,
        "clockId": 1,
        "maxFrames": max_frames,
        "limits": {"maxSources": 8, "maxMixes": 8, "maxSends": 16, "maxOutputs": 8,
                   "maxBufferSamples": 1048576, "maxTotalBytes": 67108864,
                   "maxDspWorkUnitsPerBlock": 10000000},
        "sources": [{"observedId": "source:" + i, "encoding": "f32-le", "sampleRateHz": rate,
                     "channels": stereo, "mapping": stereo} for i, _ in sources],
        "outputs": [{"observedId": "output:" + i, "sampleRateHz": rate, "channels": stereo, "mapping": stereo}
                    for i, _, _ in outputs],
        "missingInput": "silence",
    }
    plan = {
        "virtualSinks": [{"key": "source:" + i, "name": i, "description": "Mixyard: " + i}
                         for i, sel in sources if sel["kind"] == "app"],
        "virtualMics": [{"key": "output:" + i, "name": t["endpointId"], "description": "Mixyard Mic: " + i}
                        for i, _, t in outputs if t["kind"] == "virtual-input"],
        "host": host,
    }
    return plan


PERIOD = 32768


def f32(x):
    return struct.unpack("<f", struct.pack("<f", x))[0]


def ramp(i):
    """W7 harness `ramp` signal: L = ((i % 32768) - 16384) / 32768, R = -L / 2."""
    left = ((i % PERIOD) - PERIOD // 2) / PERIOD
    return left, -left / 2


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
    if fmt is None or data is None or fmt[0] != 3 or fmt[1] != 2 or fmt[5] != 32:
        raise ValueError("expected Float32 stereo WAV")
    n = len(data) // 8
    vals = struct.unpack(f"<{2 * n}f", data[:8 * n])
    return list(zip(vals[0::2], vals[1::2]))


def matches(frame, k, gain):
    left, right = ramp(k)
    return frame[0] == f32(left * gain) and frame[1] == f32(right * gain)


def cmd_gainstep(args):
    """Proves live gain/mute changes: the recording is the ramp at gains[0],
    then each next gain after a transition of at most --max-ramp frames, exact
    (bit for bit) between transitions, with no non-finite sample anywhere."""
    gains = [float(g) for g in args.gains.split(",")]
    frames = read_wav(args.captured)
    result = {"captured": args.captured, "frames": len(frames), "gains": gains}

    def done(ok, **kw):
        result.update(kw, ok=ok)
        print(json.dumps(result, sort_keys=True))
        return 0 if ok else 1

    if any(not math.isfinite(v) for fr in frames for v in fr):
        return done(False, reason="non-finite sample")
    first = next((i for i, fr in enumerate(frames) if fr != (0.0, 0.0)), None)
    if first is None or gains[0] == 0:
        return done(False, reason="no sound at the first gain")
    # Player link setup can deliver one channel a few quanta before the other
    # (not the worker's doing); start at the first 1024 exact frames within
    # --max-settle frames of the first sound.
    onset = None
    for cand in range(first, min(first + args.max_settle, len(frames) - 1024)):
        k = round(frames[cand][0] / gains[0] * PERIOD) + PERIOD // 2
        if all(matches(frames[cand + j], k + j, gains[0]) for j in range(1024)):
            onset = cand
            break
    if onset is None:
        return done(False, reason="no exact run at the first gain within %d frames" % args.max_settle, first=first)
    k0 = round(frames[onset][0] / gains[0] * PERIOD) + PERIOD // 2
    segments, transitions = [], []
    seg, start, f = 0, onset, onset
    while f < len(frames):
        k = k0 + (f - onset)
        if matches(frames[f], k, gains[seg]):
            f += 1
            continue
        if seg == len(gains) - 1:
            break  # after the last gain only the end of playback (silence) may follow
        segments.append(f - start)
        t = f
        while f < len(frames) and f - t <= args.max_ramp and not matches(frames[f], k0 + (f - onset), gains[seg + 1]):
            f += 1
        if f - t > args.max_ramp or f >= len(frames):
            return done(False, reason="change %d did not settle within %d frames" % (seg + 1, args.max_ramp),
                        at_frame=t, segments=segments, transitions=transitions)
        transitions.append(f - t)
        seg, start = seg + 1, f
    segments.append(f - start)
    tail = frames[f:]
    if seg != len(gains) - 1:
        return done(False, reason="only %d of %d gain segments seen" % (seg + 1, len(gains)),
                    segments=segments, transitions=transitions)
    if any(fr != (0.0, 0.0) for fr in tail):
        return done(False, reason="wrong data at frame %d" % f, segments=segments, transitions=transitions)
    short = [i for i, n in enumerate(segments) if n < args.min_segment]
    if short:
        return done(False, reason="segment(s) %s shorter than %d frames" % (short, args.min_segment),
                    segments=segments, transitions=transitions)
    return done(True, first=first, onset=onset, segments=segments, transitions=transitions)


def cmd_plan(args):
    plan = scenario(args.rate, args.revision, args.generation, args.max_frames, set(args.drop_source))
    line = {"op": "apply", "id": args.id, "revision": args.revision, "plan": plan}
    print(json.dumps(line, separators=(",", ":")))


def read_lines(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read().splitlines()
    except FileNotFoundError:
        return []


def cmd_lines(args):
    print(len(read_lines(args.log)))


def cmd_wait(args):
    deadline = time.monotonic() + args.timeout
    while True:
        for raw in read_lines(args.log)[args.since:]:
            try:
                msg = json.loads(raw)
            except json.JSONDecodeError:
                continue
            if msg.get("event") == "fatal":
                print(raw)
                return 2
            if args.reply is not None and msg.get("reply") == args.reply:
                print(raw)
                if args.expect_error:
                    return 0 if msg.get("ok") is False and msg.get("code") == args.expect_error else 1
                return 0 if msg.get("ok") is True else 1
            if args.event and msg.get("event") == args.event:
                if args.key and msg.get("key") != args.key:
                    continue
                if args.state and msg.get("state") != args.state:
                    continue
                print(raw)
                return 0
        if time.monotonic() > deadline:
            print(json.dumps({"timeout": args.timeout, "reply": args.reply, "event": args.event, "key": args.key}))
            return 2
        time.sleep(0.05)


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("plan")
    s.add_argument("--id", type=int, default=1)
    s.add_argument("--revision", type=int, default=1)
    s.add_argument("--generation", type=int, default=1)
    s.add_argument("--rate", type=int, default=int(os.environ.get("MIXYARD_PW_RATE", "48000")))
    s.add_argument("--max-frames", type=int, default=8192)
    s.add_argument("--drop-source", action="append", default=[], choices=["b", "mic"])
    s = sub.add_parser("wait")
    s.add_argument("log")
    s.add_argument("--reply", type=int)
    s.add_argument("--expect-error")
    s.add_argument("--event")
    s.add_argument("--key")
    s.add_argument("--state")
    s.add_argument("--since", type=int, default=0)
    s.add_argument("--timeout", type=float, default=10.0)
    s = sub.add_parser("lines")
    s.add_argument("log")
    s = sub.add_parser("gainstep")
    s.add_argument("--captured", required=True)
    s.add_argument("--gains", required=True)
    s.add_argument("--max-ramp", type=int, default=480, help="frames per transition (5 ms ramp + slack)")
    s.add_argument("--min-segment", type=int, default=4800)
    s.add_argument("--max-settle", type=int, default=16384, help="frames after the first sound to find the signal")
    args = p.parse_args()
    if args.cmd == "wait" and (args.reply is None) == (args.event is None):
        p.error("wait needs exactly one of --reply or --event")
    cmds = {"plan": cmd_plan, "wait": cmd_wait, "lines": cmd_lines, "gainstep": cmd_gainstep}
    return cmds[args.cmd](args) or 0


if __name__ == "__main__":
    sys.exit(main())
