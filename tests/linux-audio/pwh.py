"""Headless PipeWire harness helpers (Python 3 standard library only).

Signals, audio comparison, pw-dump queries and soak sampling for the Linux
audio acceptance suite. Every check prints one JSON line and exits 0 on pass,
1 on fail, 2 on usage or tool errors. See tests/linux-audio/README.md.

Signals are Float32 stereo WAV files, index-coded so that dropped, repeated,
shifted or foreign frames show up as wrong values:
  ramp: L(i) = ((i % 32768) - 16384) / 32768,          R(i) = -L(i) / 2
  mic:  L(i) = (((i + 12345) % 32768) - 16384) / 32768,  R(i) = +L(i) / 2
The opposite R/L relation means no non-silent ramp frame equals a mic frame,
and a channel swap never matches either. All values are exact in Float32, so
engine gains that are exact Float32 products compare bit for bit.
"""
import argparse
import array
import fcntl
import json
import math
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time

PERIOD = 32768
SIGNALS = {"ramp": (0, -0.5), "mic": (12345, 0.5)}  # name -> (phase, R/L factor); "mic" feeds ci_hw_source


def out(result, ok):
    result["ok"] = bool(ok)
    print(json.dumps(result, sort_keys=True))
    return 0 if ok else 1


# ---------------------------------------------------------------- signals

def signal_samples(name, start, count):
    phase, right = SIGNALS[name]
    data = array.array("f")
    for i in range(start, start + count):
        left = ((i + phase) % PERIOD - PERIOD // 2) / PERIOD
        data.extend((left, left * right))
    return data


def write_wav(path, samples, rate, channels=2):
    if sys.byteorder != "little":
        samples = array.array("f", samples)
        samples.byteswap()
    data = samples.tobytes()
    fmt = struct.pack("<HHIIHH", 3, channels, rate, rate * 4 * channels, 4 * channels, 32)
    body = b"WAVE" + b"fmt " + struct.pack("<I", len(fmt)) + fmt
    body += b"fact" + struct.pack("<I", 4) + struct.pack("<I", len(data) // (4 * channels))
    body += b"data" + struct.pack("<I", len(data)) + data
    with open(path, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", len(body)) + body)


def read_wav(path):
    """Returns (rate, channels, samples as array('f'), interleaved)."""
    with open(path, "rb") as f:
        raw = f.read()
    if raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        raise ValueError(f"{path}: not RIFF/WAVE")
    pos, fmt, data, body = 12, None, None, None
    while pos + 8 <= len(raw):
        cid, size = raw[pos:pos + 4], struct.unpack("<I", raw[pos + 4:pos + 8])[0]
        body = pos + 8
        if cid == b"fmt ":
            fmt = struct.unpack("<HHIIHH", raw[body:body + 16])
            if fmt[0] == 0xFFFE:  # WAVE_FORMAT_EXTENSIBLE: real tag in the sub-format GUID
                fmt = (struct.unpack("<H", raw[body + 24:body + 26])[0],) + fmt[1:]
        elif cid == b"data":
            # pw-record leaves the size unset (0 or 0xFFFFFFFF) when interrupted
            end = len(raw) if size in (0, 0xFFFFFFFF) or body + size > len(raw) else body + size
            data = raw[body:end]
            break
        pos = body + size + (size & 1)
    if fmt is None or data is None:
        raise ValueError(f"{path}: missing fmt or data chunk")
    tag, channels, rate, _, _, bits = fmt
    if tag != 3 or bits != 32:
        raise ValueError(f"{path}: need Float32 WAV, got tag={tag} bits={bits}")
    usable = len(data) - len(data) % (4 * channels)
    samples = array.array("f")
    samples.frombytes(data[:usable])
    if sys.byteorder != "little":
        samples.byteswap()
    return rate, channels, samples


def f32(x):
    return struct.unpack("<f", struct.pack("<f", x))[0]


def ordered(x):
    i = struct.unpack("<i", struct.pack("<f", x))[0]
    return i if i >= 0 else -(i & 0x7FFFFFFF)


def ulp(a, b):
    return abs(ordered(a) - ordered(b))


def frames_of(samples, channels):
    return [tuple(samples[i:i + channels]) for i in range(0, len(samples), channels)]


def cmd_tone(args):
    """Stereo (L = R; --channels 1 for a mono negative control) sum of sines:
    --tone FREQ=AMPLITUDE, repeatable.

    Negative controls for `click`: --cut-frame ends the tone in zeros, after a
    fade of --fade-ms (0 = an unramped cut), linear or, with --fade-power P,
    shaped as ((cut - i) / fade) ** P; --dip DEPTH:START_MS:LENGTH_MS lowers
    that fade by up to DEPTH (a half sine) for LENGTH_MS from START_MS into it;
    --cut-zero moves the cut to the next sign change, where an unramped cut
    makes no large step."""
    tones = [(float(f), float(a)) for f, a in (t.split("=") for t in args.tone)]
    n = int(args.seconds * args.rate)

    def tone(i):
        return sum(a * math.sin(2 * math.pi * f * i / args.rate) for f, a in tones)

    cut = args.cut_frame
    if cut is not None and args.cut_zero:
        while cut + 1 < n and (tone(cut) > 0) == (tone(cut + 1) > 0):
            cut += 1
        cut += 1
    fade = round(args.fade_ms * args.rate / 1000)
    data = array.array("f")
    for i in range(n):
        v = tone(i)
        if cut is not None and i >= cut:
            v = 0.0
        elif cut is not None and fade and i >= cut - fade:
            v *= ((cut - i) / fade) ** args.fade_power
            if args.dip:
                depth, start_ms, length_ms = (float(x) for x in args.dip.split(":"))
                t = (i - (cut - fade)) / args.rate * 1000 - start_ms
                if 0 <= t <= length_ms:
                    v *= 1 - depth * math.sin(math.pi * t / length_ms)
        data.extend((v,) * args.channels)
    write_wav(args.out, data, args.rate, args.channels)
    return out({"check": "tone", "path": args.out, "tones": tones, "frames": n}, True)


def tone_amplitude(samples, channels, rate, freq, start, count, channel=0):
    """Amplitude of one sine component by correlation with sin/cos over `count`
    frames of one channel. Over whole seconds of integer-Hz tones, other tones in
    the same signal contribute nothing."""
    w = 2 * math.pi * freq / rate
    i_sum = q_sum = 0.0
    for k in range(count):
        v = samples[(start + k) * channels + channel]
        i_sum += v * math.cos(w * k)
        q_sum += v * math.sin(w * k)
    return 2 * math.hypot(i_sum, q_sum) / count


def cmd_levels(args):
    """Each --expect FREQ=AMPLITUDE tone is present at that amplitude within
    --rel-tol (relative), or, for AMPLITUDE 0, below --floor. Measured per
    whole second after --skip seconds on every channel; every second of every
    channel must pass, so a level that drifts, drops out or is wrong on one
    side fails."""
    rate, ch, samp = read_wav(args.captured)
    frames = len(samp) // ch
    start = int(args.skip * rate)
    seconds = (frames - start) // rate
    res = {"check": "levels", "captured": args.captured, "frames": frames, "seconds": seconds,
           "non_finite": non_finite(samp), "tones": {}}
    errors = []
    if seconds < args.min_seconds:
        errors.append(f"only {seconds} whole seconds after skip, need {args.min_seconds}")
    if ch != 2:
        errors.append(f"{ch} channel(s), expected stereo")
    for item in args.expect:
        f, a = item.split("=")
        freq, expect = float(f), float(a)
        measured = [[tone_amplitude(samp, ch, rate, freq, start + k * rate, rate, c) for k in range(seconds)]
                    for c in range(ch)]
        res["tones"][f] = {"expect": expect, "measured": measured}
        for c, per_second in enumerate(measured):
            for m in per_second:
                if expect == 0.0:
                    if m > args.floor:
                        errors.append(f"{f} Hz on channel {c} at {m:.3g}, expected below {args.floor:g}")
                        break
                elif abs(m - expect) > args.rel_tol * expect:
                    errors.append(f"{f} Hz on channel {c} at {m:.6g}, expected {expect:.6g} "
                                  f"(rel tol {args.rel_tol:g})")
                    break
    # Continuity, checked on its own because a short glitch barely moves a
    # one-second level: in every 10 ms block the signal is exactly the expected
    # tones (no silence, click or skipped frames inside it), and each tone keeps
    # its phase from block to block (a skipped or repeated buffer shifts it).
    audible = {float(f): float(a) for f, a in (item.split("=") for item in args.expect) if float(a) > 0}
    res["gaps"], res["glitches"], res["block_errors"] = [], [], []
    if audible:
        res["gaps"] = silent_gaps(samp, ch, start, start + seconds * rate,
                                  GAP_LEVEL * min(audible.values()), GAP_FRAMES)
        if res["gaps"]:
            errors.append(f"{len(res['gaps'])} silent gap(s), first at frame {res['gaps'][0]['frame']} "
                          f"on channel {res['gaps'][0]['channel']}")
        tones = {float(item.split("=")[0]): float(item.split("=")[1]) for item in args.expect}
        # --fit: tones that are fitted (so they are not residual) but not checked, such as
        # one that stops mid-capture.
        for freq in args.fit:
            tones.setdefault(float(freq), 0.0)
        # --no-blocks: an effect that reshapes the tone (a denoiser) leaves no
        # clean tone to fit, so only the per-second levels and gaps are checked.
        res["blocks"] = None if args.no_blocks else block_analysis(samp, ch, rate, start, seconds,
                                                                   tones, audible)
        if res["blocks"] is not None:
            # A block that is silent throughout fits "no tone" exactly; count
            # the blocks a silent gap covers as glitched, not as level errors.
            n = rate // BLOCKS_PER_SECOND
            for gap in res["gaps"]:
                for b in range((gap["frame"] - start) // n, (gap["frame"] + gap["frames"] - 1 - start) // n + 1):
                    res["blocks"][gap["channel"]][b]["glitched"] = True
            res["glitches"] = glitches(res["blocks"])
            # A short gain or routing fault barely moves a one-second level, so
            # every clean block must hold each tone at its level too (--fit
            # tones are fitted only).
            checked = {f: a for f, a in tones.items() if f in {float(x.split("=")[0]) for x in args.expect}}
            res["block_errors"] = block_errors(res["blocks"], checked, args)
            if res["block_errors"]:
                first = res["block_errors"][0]
                errors.append(f"{len(res['block_errors'])} block level error(s), first {first['freq']:g} Hz "
                              f"in block {first['block']} on channel {first['channel']} at {first['level']:.6g}")
            if len(res["glitches"]) > args.allow_glitches:
                first = res["glitches"][0]
                errors.append(f"{len(res['glitches'])} glitched 10 ms block(s), first block {first['block']} "
                              f"on channel {first['channel']}")
            elif res["glitches"] and args.glitch_span:
                # The accepted glitches must be one event (where a --fit tone
                # stops), not faults spread over the capture.
                found = [g["block"] for g in res["glitches"]]
                if max(found) - min(found) + 1 > args.glitch_span:
                    errors.append(f"glitched 10 ms blocks {min(found)} to {max(found)} span more than "
                                  f"{args.glitch_span} block(s)")
    if res["non_finite"]:
        errors.append("non-finite samples")
    if errors:
        res["error"] = "; ".join(errors)
    res.pop("blocks", None)
    return out(res, not errors)


# A gap: at least GAP_FRAMES consecutive frames on one channel below GAP_LEVEL
# times the quietest expected tone. A tone near a zero crossing stays below
# that level for at most one or two frames. Shorter gaps are found as glitches.
GAP_LEVEL = 0.01
GAP_FRAMES = 8


# Blocks of 10 ms hold whole cycles of every multiple of 100 Hz, so each tone's
# level and phase can be measured per block without the other tones leaking in,
# and a continuous tone has the same phase in every block. A block is glitched
# when a sample differs from the fitted tones by more than RESIDUAL_TOL times
# the expected signal (silence, a click or a jump inside the block), or when a
# tone's phase moved by more than PHASE_TOL radians since the previous block (a
# skipped or repeated buffer at the block boundary). A gain change alone keeps
# the signal a clean tone, so it does not glitch a block.
BLOCKS_PER_SECOND = 100
RESIDUAL_TOL = 0.01
PHASE_TOL = 0.01


def block_analysis(samp, ch, rate, start, seconds, tones, audible):
    """Per channel, per 10 ms block: each tone's (amplitude, phase) and whether
    the block is glitched. None if a tone has no whole cycles per block (then
    continuity is not checked)."""
    n = rate // BLOCKS_PER_SECOND
    if rate % BLOCKS_PER_SECOND or any((freq * n / rate) % 1 for freq in tones):
        return None
    tables = {freq: ([math.cos(2 * math.pi * freq * k / rate) for k in range(n)],
                     [math.sin(2 * math.pi * freq * k / rate) for k in range(n)]) for freq in tones}
    limit = RESIDUAL_TOL * sum(audible.values())
    per_channel = []
    for c in range(ch):
        blocks = []
        for b in range(seconds * BLOCKS_PER_SECOND):
            first = start + b * n
            values = [samp[(first + k) * ch + c] for k in range(n)]
            shift = first % n  # phase against the absolute frame index
            fit, levels = [], {}
            for freq, (cos_t, sin_t) in tables.items():
                i_sum = q_sum = 0.0
                for k, v in enumerate(values):
                    i_sum += v * cos_t[(shift + k) % n]
                    q_sum += v * sin_t[(shift + k) % n]
                levels[freq] = (2 * math.hypot(i_sum, q_sum) / n, math.atan2(q_sum, i_sum))
                fit.append((2 * i_sum / n, 2 * q_sum / n, cos_t, sin_t))
            residual = max(abs(v - sum(a * cos_t[(shift + k) % n] + q * sin_t[(shift + k) % n]
                                       for a, q, cos_t, sin_t in fit))
                           for k, v in enumerate(values))
            blocks.append({"levels": levels, "residual": residual, "glitched": residual > limit})
        for b in range(1, len(blocks)):
            for freq in audible:
                moved = abs((blocks[b]["levels"][freq][1] - blocks[b - 1]["levels"][freq][1] + math.pi)
                            % (2 * math.pi) - math.pi)
                if moved > PHASE_TOL:
                    blocks[b]["glitched"] = True
        per_channel.append(blocks)
    return per_channel


def block_errors(blocks, tones, args):
    """Clean (not glitched) blocks where a tone is off its expected level by
    more than --rel-tol, or an absent tone is above --floor."""
    found = []
    for c, per_block in enumerate(blocks):
        for b, blk in enumerate(per_block):
            if blk["glitched"]:
                continue
            for freq, expect in tones.items():
                level = blk["levels"][freq][0]
                if (level > args.floor) if expect == 0.0 else abs(level - expect) > args.rel_tol * expect:
                    found.append({"channel": c, "block": b, "freq": freq, "level": level})
    return found[:50]


def glitches(blocks):
    return [{"channel": c, "block": b, "residual": blk["residual"]}
            for c, per_block in enumerate(blocks) for b, blk in enumerate(per_block)
            if blk["glitched"]][:50]


def silent_gaps(samp, ch, begin, end, level, min_frames):
    gaps = []
    for c in range(ch):
        run = 0
        for frame in range(begin, end + 1):
            if frame < end and abs(samp[frame * ch + c]) < level:
                run += 1
                continue
            if run >= min_frames:
                gaps.append({"channel": c, "frame": frame - run, "frames": run})
            run = 0
    return gaps[:20]


def cmd_gen(args):
    n = int(args.seconds * args.rate)
    write_wav(args.out, signal_samples(args.signal, 0, n), args.rate)
    return out({"check": "gen", "path": args.out, "signal": args.signal, "frames": n}, True)


def cmd_stream(args):
    """Endless raw Float32 (native byte order) stereo signal on stdout, for
    `pw-cat --playback --format f32 --channels 2 -` (RAW_PW_CAT in session.sh and lib.sh)."""
    chunk, i = 4800, 0
    stdout = sys.stdout.buffer
    try:
        while True:
            stdout.write(signal_samples(args.signal, i, chunk).tobytes())
            stdout.flush()
            i += chunk
    except (BrokenPipeError, KeyboardInterrupt):
        return 0


# ---------------------------------------------------------------- comparison

def silent(frame):
    return all(v == 0.0 for v in frame)


def first_sound(frames, start=0):
    for i in range(start, len(frames)):
        if not silent(frames[i]):
            return i
    return None


def non_finite(samples):
    return sum(1 for v in samples if not math.isfinite(v))


def cmd_compare(args):
    """Captured must contain one contiguous, exact (within --tolerance-ulp) copy of
    expected * gain, at least --min-frames long, followed only by silence.

    The copy must start within --max-settle frames of the first non-silent
    captured frame (onset): links are made port by port, so for a few cycles
    after link setup a channel can still be missing (finding R2). Reports
    onset_frame, settle_frames (onset to the start of the copy) and offset
    (frames of expected missing before the copy)."""
    res = {"check": "compare", "expected": args.expected, "captured": args.captured, "gain": args.gain}
    _, ech, esamp = read_wav(args.expected)
    rate, cch, csamp = read_wav(args.captured)
    if ech != cch:
        return out({**res, "error": f"channel mismatch {ech} vs {cch}"}, False)
    exp = frames_of(esamp, ech)
    cap = frames_of(csamp, cch)[args.from_frame:]
    g = f32(args.gain)
    want = [tuple(f32(v * g) for v in fr) for fr in exp]
    res.update(captured_frames=len(cap), rate=rate, non_finite=non_finite(csamp))
    onset = first_sound(cap)
    res["onset_frame"] = None if onset is None else onset + args.from_frame
    if onset is None:
        return out({**res, "error": "captured is silent"}, False)

    def close(a, b):
        return all(ulp(x, y) <= args.tolerance_ulp for x, y in zip(a, b))

    # Align: the first captured frame (within the settle window) that equals an
    # expected frame whose following 64 frames also match. The index-coded
    # signals make this unambiguous.
    index = {}
    for o, fr in enumerate(want[:args.max_offset + 1]):
        index.setdefault(fr, []).append(o)

    def candidates(frame):
        if args.tolerance_ulp == 0:
            return index.get(frame, [])
        return [o for o in range(min(len(want), args.max_offset + 1)) if close(frame, want[o])]

    start = offset = None
    for i in range(onset, min(len(cap), onset + args.max_settle + 1)):
        if silent(cap[i]):
            continue
        probe = min(64, len(cap) - i)
        for o in candidates(cap[i]):
            if o + probe <= len(want) and all(close(cap[i + j], want[o + j]) for j in range(probe)):
                start, offset = i, o
                break
        if start is not None:
            break
    res["offset"] = offset
    if start is None:
        res["first_captured"] = list(cap[onset])
        return out({**res, "error": f"no alignment within {args.max_settle} frames after onset and "
                                    f"{args.max_offset} frames of expected"}, False)
    res["settle_frames"] = start - onset
    # Frames in the settle window are not free: each channel must already be
    # silent or carry its aligned expected value (one channel may lag).
    for k in range(onset, start):
        e = offset - (start - k)
        if not all(v == 0.0 or (e >= 0 and ulp(v, want[e][c]) <= args.tolerance_ulp)
                   for c, v in enumerate(cap[k])):
            res["first_mismatch"] = {"frame": k + args.from_frame, "captured": list(cap[k]),
                                     "expected": list(want[e]) if e >= 0 else "silence before the signal"}
            return out({**res, "error": f"wrong data in the settle window at captured frame {k + args.from_frame}"},
                       False)
    matched, max_ulp, mismatch, gaps = 0, 0, None, []
    i = start
    while i < len(cap) and offset + matched < len(want):
        w = want[offset + matched]
        d = max(ulp(x, y) for x, y in zip(cap[i], w))
        if d > args.tolerance_ulp:
            resume = first_sound(cap, i) if silent(cap[i]) else i
            if resume is None:
                break  # recording or playback ended early: the run stops here
            if resume > i and close(cap[resume], w):
                # Silence, then the signal continues exactly where it stopped:
                # a delivery gap (dropout/xrun shape), not wrong data.
                gaps.append({"frame": i + args.from_frame, "frames": resume - i})
                i = resume
                continue
            mismatch = {"frame": i + args.from_frame, "captured": list(cap[i]), "expected": list(w), "ulp": d}
            break
        max_ulp = max(max_ulp, d)
        matched += 1
        i += 1
    tail = None
    if mismatch is None:
        tail = first_sound(cap, i)
        if tail is not None:
            mismatch = {"frame": tail + args.from_frame, "captured": list(cap[tail]), "expected": "silence after the match"}
    res.update(matched_frames=matched, max_ulp=max_ulp, first_mismatch=mismatch, gaps=gaps[:10],
               gap_count=len(gaps))
    errors = []
    if len(gaps) > args.max_gaps:
        errors.append(f"{len(gaps)} silent gaps > max {args.max_gaps}")
    if mismatch is not None:
        errors.append(f"mismatch at captured frame {mismatch['frame']}")
    if res["non_finite"]:
        errors.append(f"{res['non_finite']} non-finite samples")
    if matched < args.min_frames:
        errors.append(f"matched {matched} < min {args.min_frames} frames")
    if args.max_onset is not None and res["onset_frame"] > args.max_onset:
        errors.append(f"onset {res['onset_frame']} > max {args.max_onset}")
    if errors:
        res["error"] = "; ".join(errors)
    return out(res, not errors)


def cmd_silence(args):
    """Exact zeros for at least --min-frames frames (an empty file never passes),
    ignoring the frames before --from-frame."""
    _, ch, samp = read_wav(args.captured)
    samp = samp[args.from_frame * ch:]
    frames = len(samp) // ch
    sound = first_sound(frames_of(samp, ch))
    nonzero = sum(1 for v in samp if v != 0.0)
    res = {"check": "silence", "captured": args.captured, "from_frame": args.from_frame,
           "frames": frames, "nonzero_samples": nonzero,
           "first_sound_frame": sound, "non_finite": non_finite(samp)}
    return out(res, frames >= args.min_frames and nonzero == 0 and res["non_finite"] == 0)


def cmd_sound_frames(args):
    """At most --max-frames frames with a non-zero sample (e.g. what a stray link carried before
    it was destroyed), and at least --min-frames frames captured (an empty file never passes)."""
    _, ch, samp = read_wav(args.captured)
    frames = frames_of(samp, ch)
    sound = [i for i, frame in enumerate(frames) if not silent(frame)]
    res = {"check": "sound-frames", "captured": args.captured, "frames": len(frames),
           "sound_frames": len(sound), "max_frames": args.max_frames,
           "first_sound_frame": sound[0] if sound else None,
           "last_sound_frame": sound[-1] if sound else None, "non_finite": non_finite(samp)}
    return out(res, len(frames) >= args.min_frames and len(sound) <= args.max_frames
               and res["non_finite"] == 0)


def cmd_smooth(args):
    """A low tone whose level or colour changes has no corner sharper than --max: the largest second
    difference on any channel over that of the tone at --amplitude, from a quarter of a second
    after the onset on (the recorder may join in the middle of a cycle). A step of 1 % of the
    amplitude at 200 Hz reads about 15."""
    rate, ch, samp = read_wav(args.captured)
    onset = first_sound(frames_of(samp, ch))
    res = {"check": "smooth", "captured": args.captured, "frames": len(samp) // ch, "onset_frame": onset}
    if onset is None:
        return out({**res, "error": "captured is silent"}, False)
    unit = args.amplitude * (2 * math.pi * args.freq / rate) ** 2
    worst, at, start = 0.0, None, onset + rate // 4
    for c in range(ch):
        x = samp[start * ch + c::ch]
        for i in range(1, len(x) - 1):
            bend = abs(x[i + 1] - 2 * x[i] + x[i - 1]) / unit
            if not bend <= worst:
                worst, at = bend, round((start + i) / rate, 4)
    seconds = (res["frames"] - onset) / rate
    res.update(seconds=round(seconds, 2), worst=round(worst, 2), at_s=at)
    return out(res, worst <= args.max and seconds >= args.min_seconds)


def cmd_eq_gain(args):
    """Prints AMPLITUDE through RBJ cookbook filters (SHAPE:FREQ:GAIN:Q) at a frequency: the
    expectation for the equalizer, from the published formulas and not from Mixyard's code."""
    total = args.amplitude
    w = 2 * math.pi * args.at / args.rate
    for spec in args.filter:
        shape, f0, gain, q = spec.split(":")
        a = 10 ** (float(gain) / 40)
        w0 = 2 * math.pi * float(f0) / args.rate
        c, alpha = math.cos(w0), math.sin(w0) / (2 * float(q))
        s = 2 * math.sqrt(a) * alpha
        if shape == "bell":
            b = (1 + alpha * a, -2 * c, 1 - alpha * a)
            d = (1 + alpha / a, -2 * c, 1 - alpha / a)
        elif shape == "low":
            b = (a * (a + 1 - (a - 1) * c + s), 2 * a * (a - 1 - (a + 1) * c), a * (a + 1 - (a - 1) * c - s))
            d = (a + 1 + (a - 1) * c + s, -2 * (a - 1 + (a + 1) * c), a + 1 + (a - 1) * c - s)
        elif shape == "high":
            b = (a * (a + 1 + (a - 1) * c + s), -2 * a * (a - 1 + (a + 1) * c), a * (a + 1 + (a - 1) * c - s))
            d = (a + 1 - (a - 1) * c + s, 2 * (a - 1 - (a + 1) * c), a + 1 - (a - 1) * c - s)
        else:
            b = ((1 + c) / 2, -(1 + c), (1 + c) / 2)
            d = (1 + alpha, -2 * c, 1 - alpha)

        def size(p):
            return abs(p[0] + p[1] * complex(math.cos(w), -math.sin(w))
                       + p[2] * complex(math.cos(2 * w), -math.sin(2 * w)))
        total *= size(b) / size(d)
    print(repr(total))
    return 0


def cmd_stats(args):
    rate, ch, samp = read_wav(args.captured)
    finite = [abs(v) for v in samp if math.isfinite(v)]
    res = {"check": "stats", "captured": args.captured, "rate": rate, "channels": ch,
           "frames": len(samp) // ch, "non_finite": len(samp) - len(finite),
           "peak": max(finite, default=0.0),
           "rms": math.sqrt(sum(v * v for v in finite) / len(finite)) if finite else 0.0,
           "onset_frame": first_sound(frames_of(samp, ch))}
    return out(res, res["non_finite"] == 0)


def cmd_steady(args):
    """A tone that goes on without a gap or a jump, on every channel, from half a second after its
    onset to the end. A sine's next sample follows from the last two; a sample off that by more
    than 2 % of the amplitude is a jump. A pitch off by a part in a thousand, as while a clock is
    corrected, stays far below that.
    With --stalls, what rt-late printed, and --clock, a frame and when it was recorded: `stalled` is
    true if the jumps are all that is wrong, the machine was late just before each of them, and the
    tone is back within a fifth of a second."""
    rate, ch, samp = read_wav(args.captured)
    frames = len(samp) // ch
    onset = first_sound(frames_of(samp, ch))
    res = {"check": "steady", "captured": args.captured, "frames": frames, "onset_frame": onset}
    if onset is None:
        return out({**res, "error": "captured is silent"}, False)
    start = onset + rate // 2
    k = 2 * math.cos(2 * math.pi * args.freq / rate)
    jumps, worst, longest = [], 0.0, 0
    block = rate // 100
    turn = 2 * math.pi * args.freq / rate
    wave = [(math.cos(turn * i), math.sin(turn * i)) for i in range(block)]

    def level(part):
        """The tone's own amplitude in a block, whatever else is in it."""
        return 2 / block * math.hypot(sum(v * w[0] for v, w in zip(part, wave)),
                                      sum(v * w[1] for v, w in zip(part, wave)))

    for c in range(ch):
        x = samp[start * ch + c::ch]
        last = -rate
        wrong = set()
        for i in range(1, len(x) - 1):
            off = abs(x[i + 1] + x[i - 1] - k * x[i]) / args.amplitude
            worst = max(worst, off)
            if not off <= 0.02:
                if i - last > rate // 50:
                    jumps.append({"channel": c, "s": round((start + i) / rate, 3)})
                last = i
                wrong.add(i // block)
        # How long it is not the tone at a stretch, in blocks of 10 ms: silence, or a constant, has no
        # jumps inside. On every channel, as one may fade away while the other has the jump.
        stretch = 0
        for b in range(len(x) // block if args.stalls else 0):
            good = b not in wrong and abs(level(x[b * block:(b + 1) * block]) / args.amplitude - 1) <= 0.1
            stretch = 0 if good else stretch + 1
            longest = max(longest, stretch)
    # The quietest channel's: silence has no jumps either.
    peak = min(max((abs(v) for v in samp[start * ch + c::ch]), default=0.0) for c in range(ch))
    seconds = (frames - start) / rate
    res.update(seconds=round(seconds, 2), jumps=len(jumps), first=jumps[:10], worst=worst, peak=peak)
    sound = seconds >= args.min_seconds and peak >= 0.9 * args.amplitude
    if args.stalls:
        frame, now = float(args.clock[0]), float(args.clock[1])
        stalls = [(float(end) - float(late) / 1000, float(end))
                  for end, late, _ in (line.split() for line in open(args.stalls))]
        # A stall is heard up to three cycles of 43 ms and the bridge's reserve later. The clock is read
        # up to a cycle after its frame.
        times = [now - (frame - jump["s"] * rate) / rate for jump in jumps]
        alone = [round(jump["s"], 3) for jump, t in zip(jumps, times)
                 if not any(begin - 0.1 <= t <= end + 0.25 for begin, end in stalls)]
        res.update(stalls=len(stalls), without_stall=alone[:10], longest_ms=10 * longest,
                   stalled=bool(jumps) and sound and not alone and longest <= 20)
    return out(res, not jumps and sound)


def cmd_mutate(args):
    """Writes a copy with --frames samples from --frame replaced by --value,
    multiplied by --gain, mixed with --add-tone FREQ=AMPLITUDE, or removed
    (--skip, every channel), on --channel or every channel (negative controls
    only)."""
    rate, ch, samp = read_wav(args.captured)
    if args.skip:
        del samp[args.frame * ch:(args.frame + args.frames) * ch]
        write_wav(args.out, samp, rate, ch)
        return out({"check": "mutate", "out": args.out, "frame": args.frame,
                    "frames": args.frames, "skip": True}, True)
    channels = range(ch) if args.all_channels else [args.channel]
    if args.add_tone:
        freq, amp = (float(x) for x in args.add_tone.split("="))
    for frame in range(args.frame, min(args.frame + args.frames, len(samp) // ch)):
        for c in channels:
            i = frame * ch + c
            if args.add_tone:
                samp[i] += amp * math.sin(2 * math.pi * freq * frame / rate)
            elif args.value is None:
                samp[i] *= args.gain
            else:
                samp[i] = float(args.value)
    write_wav(args.out, samp, rate, ch)
    return out({"check": "mutate", "out": args.out, "frame": args.frame, "frames": args.frames,
                "value": args.value, "gain": args.gain, "add_tone": args.add_tone}, True)


def cmd_lag(args):
    """Channel 1 must be an exact copy of channel 0 at lag 0 (no added latency).

    Channel 0 carries the index-coded ramp straight from the player, channel 1 the
    same ramp after the engine. The ramp's left channel is unique within its period,
    so each channel-1 value names the channel-0 frame it came from: the lag is
    measured per frame, not guessed from a correlation peak."""
    rate, ch, samp = read_wav(args.captured)
    res = {"check": "lag", "captured": args.captured, "rate": rate, "channels": ch}
    if ch != 2:
        return out({**res, "error": f"need 2 channels, got {ch}"}, False)
    left, right = samp[0::2], samp[1::2]
    onset = next((i for i, v in enumerate(right) if v != 0.0), None)
    if onset is None:
        return out({**res, "error": "channel 1 is silent"}, False)
    start = onset + int(args.settle * rate)
    stop = min(len(right), start + args.frames)
    where = {}
    for i, v in enumerate(left):
        where.setdefault(v, []).append(i)
    lags, unmatched = {}, 0
    for n in range(start, stop):
        found = where.get(right[n])
        if not found:
            unmatched += 1
            continue
        lag = n - min(found, key=lambda m: abs(n - m))
        lags[lag] = lags.get(lag, 0) + 1
    checked = stop - start
    # A copy only proves something if the reference moves: silent or stuck
    # channels match each other at lag 0 too.
    distinct = len(set(left[start:stop]))
    zeros = sum(1 for n in range(start, stop) if right[n] == 0.0)
    res.update(onset_frame=onset, checked_frames=checked, unmatched_frames=unmatched,
               distinct_reference_values=distinct, zero_frames=zeros,
               lags={str(k): v for k, v in sorted(lags.items())})
    errors = []
    if checked < args.frames:
        errors.append(f"only {checked} frames after settle, need {args.frames}")
    if distinct < 0.99 * checked:
        errors.append(f"channel 0 is not a progressing ramp ({distinct} distinct values in {checked} frames)")
    if zeros > 0.01 * checked:
        errors.append(f"channel 1 is silent in {zeros} of {checked} frames")
    if unmatched:
        errors.append(f"{unmatched} frames are not an exact copy of channel 0")
    if set(lags) - {0}:
        errors.append(f"lag other than 0: {sorted(set(lags) - {0})}")
    if errors:
        res["error"] = "; ".join(errors)
    return out(res, not errors)


def cmd_click(args):
    """A send muted mid-capture fades out linearly over --ramp-ms on every channel,
    then stays exact zeros to the end.

    Per channel: no step larger than --max-ratio times the bound of the fade,
    A * 2 * pi * f / rate (steepest slope of the tone) + A / ramp frames (the
    fade itself); the tone at full level (at least 0.9 A) in every period of the
    --min-full-ms before the fade, so the fade is no longer than the ramp and
    did not happen before the mute command; and the fade linear: in
    each quarter q (0..3) of the ramp the peak lies within
    [1 - q / 4 - h - 0.03, 1 - q / 4 + 0.03] x A, where h is half a period over
    the ramp (|sin| peaks within the first half period of a quarter), so the
    tone did fade (an unramped cut at a zero crossing passes the step bound,
    not this) and did not fade too early, too late or in another shape. Then
    sample by sample: every fade sample is within --shape-tol x A of the same
    sample a whole number of periods earlier (still at full level) times the
    linear gain, allowing the fade to sit up to two frames off, so a dip
    between the quarter peaks fails too. All channels end within a frame of
    each other, and there are --channels of them.

    With --command-frame (the frames recorded just before the command was sent),
    the fade starts no earlier than that frame less --command-slack-ms: the
    recorder counts whole cycles, so that frame is at or before the command. With
    --command-max-ms too, it starts no later than that frame plus that much (the
    cycle that ran and the command's handling: about one quantum in practice)."""
    rate, ch, samp = read_wav(args.captured)
    ramp = max(1, round(args.ramp_ms * rate / 1000))
    period = max(1, round(rate / args.freq))
    bound = args.amplitude * (2 * math.pi * args.freq / rate + 1 / ramp)
    res = {"check": "click", "captured": args.captured, "rate": rate, "ramp_frames": ramp, "bound": bound,
           "non_finite": non_finite(samp)}
    errors = []
    earliest = latest = command_frame = None
    if args.command_frame is not None:
        command_frame = args.command_frame
        earliest = command_frame - round(args.command_slack_ms * rate / 1000)
        res.update(command_frame=command_frame, earliest_fade_frame=earliest)
        if args.command_max_ms is not None:
            latest = command_frame + round(args.command_max_ms * rate / 1000)
            res.update(latest_fade_frame=latest)
    if ch != args.channels:
        errors.append(f"{ch} channels, not {args.channels}")
    channels = []
    full = round(args.min_full_ms * rate / 1000)
    half = rate / (2 * args.freq)
    if ramp // 4 < half:
        return out({**res, "error": f"a quarter of the ramp is shorter than half a period of {args.freq} Hz"}, False)
    # The shortest whole number of periods that is a whole number of frames
    # and reaches back before the fade (plus the two frames of slack).
    shift = next((round(m * rate / args.freq) for m in range(1, 10001)
                  if abs(m * rate / args.freq - round(m * rate / args.freq)) < 1e-6
                  and round(m * rate / args.freq) >= ramp + 2), None)
    if shift is None:
        return out({**res, "error": f"no whole number of {args.freq} Hz periods is a whole number of frames"},
                   False)
    res["shape_shift_frames"] = shift
    for c in range(ch):
        x = samp[c::ch]
        last = next((i for i in range(len(x) - 1, -1, -1) if x[i] != 0.0), None)
        if last is None:
            errors.append(f"channel {c} is silent")
            continue
        fade_start = last + 1 - ramp
        window = range(max(1, fade_start - 4 * ramp), min(len(x), last + 2))
        step = max((abs(x[i] - x[i - 1]) for i in window), default=0.0)
        # Peak of every period in the stretch before the fade; a stretch that
        # starts before the capture counts as silent.
        before = [max((abs(v) for v in x[max(0, end - period):max(0, end)]), default=0.0)
                  for end in range(fade_start, fade_start - full, -period)]
        quarters = []
        for q in range(4):
            lo, hi = fade_start + q * ramp // 4, fade_start + (q + 1) * ramp // 4
            quarters.append(max((abs(v) for v in x[max(0, lo):max(0, hi)]), default=0.0))
        shape = None
        if fade_start - 2 - shift >= 0:
            shape = min(
                max(abs(x[i] - min(1.0, max(0.0, (last + 1 + off - i) / ramp)) * x[i - shift])
                    for i in range(fade_start - 2, last + 1))
                for off in range(-2, 3)) / args.amplitude
        info = {"channel": c, "last_sounding_frame": last, "zero_tail_frames": len(x) - last - 1,
                "max_step": step, "ratio": step / bound,
                "level_before_fade": min(before, default=0.0), "quarter_peaks": quarters,
                "shape_error": shape}
        channels.append(info)
        if earliest is not None and fade_start < earliest:
            errors.append(f"channel {c}: the fade starts at frame {fade_start}, before the command "
                          f"at frame {command_frame} less {args.command_slack_ms} ms")
        if latest is not None and fade_start > latest:
            errors.append(f"channel {c}: the fade starts at frame {fade_start}, more than "
                          f"{args.command_max_ms} ms after the command at frame {command_frame}")
        if info["zero_tail_frames"] < args.min_zero_frames:
            errors.append(f"channel {c}: zero tail {info['zero_tail_frames']} < {args.min_zero_frames} frames")
        if step > args.max_ratio * bound:
            errors.append(f"channel {c}: step {step:.4g} > {args.max_ratio} x bound {bound:.4g}")
        if info["level_before_fade"] < 0.9 * args.amplitude:
            errors.append(f"channel {c}: level {info['level_before_fade']:.4g} in a period of the "
                          f"{args.min_full_ms} ms before the fade, below 0.9 x {args.amplitude}: the fade "
                          f"is longer than {args.ramp_ms} ms or came too early")
        if shape is None:
            errors.append(f"channel {c}: the fade starts too early in the capture to check its shape")
        elif shape > args.shape_tol:
            errors.append(f"channel {c}: the fade differs from a linear {args.ramp_ms} ms fade of the tone "
                          f"by {shape:.3g} x {args.amplitude}, more than {args.shape_tol}")
        for q, peak in enumerate(quarters):
            lo, hi = (1 - q / 4 - half / ramp - 0.03) * args.amplitude, (1 - q / 4 + 0.03) * args.amplitude
            if not lo <= peak <= hi:
                errors.append(f"channel {c}: peak {peak:.4g} in quarter {q} of the fade, outside "
                              f"[{lo:.4g}, {hi:.4g}]: not a linear {args.ramp_ms} ms fade")
                break
    lasts = [info["last_sounding_frame"] for info in channels]
    if lasts and max(lasts) - min(lasts) > 1:
        errors.append(f"channels end at different frames: {lasts}")
    if res["non_finite"]:
        errors.append("non-finite samples")
    res["channels"] = channels
    if errors:
        res["error"] = "; ".join(errors)
    return out(res, not errors)


def cmd_zero_runs(args):
    """After the first sound, no run of all-zero frames longer than --max-run
    (a dropout shows up as exact zeros in a mix of steady tones)."""
    _, ch, samp = read_wav(args.captured)
    frames = frames_of(samp, ch)
    onset = first_sound(frames)
    res = {"check": "zero-runs", "captured": args.captured, "frames": len(frames), "onset_frame": onset}
    if onset is None:
        return out({**res, "error": "captured is silent"}, False)
    longest = run = 0
    at = None
    for i in range(onset, len(frames)):
        run = run + 1 if silent(frames[i]) else 0
        if run > longest:
            longest, at = run, i - run + 1
    res.update(longest_zero_run=longest, at_frame=at)
    return out(res, longest <= args.max_run)


# ---------------------------------------------------------------- pw-dump queries

DAEMON_BINARY = "mixyard-daemon"
DAEMON_APP_ID = "io.mixyard.daemon"
_daemon_clients = set()


def load_dump(path):
    if path:
        with open(path) as f:
            dump = json.load(f)
    else:
        dump = live_dump()
    # Objects created through the daemon's own PipeWire connection carry its client.id.
    _daemon_clients.clear()
    _daemon_clients.update(
        o["id"] for o in dump
        if o.get("type") == "PipeWire:Interface:Client"
        and props(o).get("application.process.binary") == DAEMON_BINARY)
    return dump


def live_dump(attempts=5):
    """pw-dump of the live session. pw-dump can fail or print nothing while
    objects are being created or destroyed, so retry briefly before giving up."""
    error = None
    for _ in range(attempts):
        proc = subprocess.run(["pw-dump"], capture_output=True, text=True, timeout=20)
        if proc.returncode == 0 and proc.stdout.strip():
            try:
                dump = json.loads(proc.stdout)
            except ValueError as e:
                error = f"invalid JSON: {e}"
            else:
                # A live session always has the core and nodes; anything less is
                # an incomplete read, which must not satisfy "no such link".
                types = {o.get("type") for o in dump if isinstance(o, dict)} if isinstance(dump, list) else set()
                if {"PipeWire:Interface:Core", "PipeWire:Interface:Node"} <= types:
                    return dump
                error = "pw-dump returned no core or no nodes"
        else:
            error = f"pw-dump exit {proc.returncode}: {proc.stderr.strip()[-300:]}"
        time.sleep(0.2)
    raise RuntimeError(error)


def props(obj):
    # Most objects carry info.props; Metadata objects carry top-level props.
    return (obj.get("info") or {}).get("props") or obj.get("props") or {}


def nodes(dump):
    return [o for o in dump if o.get("type") == "PipeWire:Interface:Node"]


def owned(o):
    """Created by the Mixyard daemon: through its PipeWire client, or named or
    tagged like its nodes (`mixyard_<name>` nodes, filters with the daemon's
    application.id and a `mixyard/` description). The name and tag rules also
    catch objects that outlive the daemon's connection."""
    p = props(o)
    try:
        client = int(p.get("client.id", -1))
    except (TypeError, ValueError):
        client = -1
    name = str(p.get("node.name", ""))
    return (client in _daemon_clients
            or name.startswith("mixyard_") or name.startswith("mixyard.")
            or p.get("application.id") == DAEMON_APP_ID
            or str(p.get("node.description", "")).startswith("mixyard/"))


def node_summary(o):
    p = props(o)
    return {"id": o["id"], "serial": p.get("object.serial"), "name": p.get("node.name"),
            "media_class": p.get("media.class"), "owned": owned(o)}


def match(p, filters):
    for f in filters:
        key, _, value = f.partition("=")
        if str(p.get(key)) != value:
            return False
    return True


def links(dump):
    """Links as {output_node, input_node, state} with node names resolved."""
    by_id = {o["id"]: o for o in dump}
    result = []
    for o in dump:
        if o.get("type") != "PipeWire:Interface:Link":
            continue
        info = o.get("info") or {}
        src, dst = by_id.get(info.get("output-node-id")), by_id.get(info.get("input-node-id"))
        result.append({"id": o["id"], "state": info.get("state"), "owned": owned(o),
                       "from": props(src).get("node.name") if src else None,
                       "from_owned": owned(src) if src else False,
                       "to": props(dst).get("node.name") if dst else None,
                       "to_owned": owned(dst) if dst else False})
    return result


METADATA_LINE = re.compile(r"key:'([^']*)' value:'(.*)' type:'([^']*)'")


def live_default_metadata():
    """The `default` metadata via pw-metadata, or None while it does not exist.
    (pw-dump does not reliably list metadata that WirePlumber exports.)"""
    proc = subprocess.run(["pw-metadata", "-n", "default", "0"], capture_output=True, text=True, timeout=10)
    text = proc.stdout + proc.stderr
    if 'Found "default" metadata' not in text:
        return None
    result = {}
    for match in METADATA_LINE.finditer(text):
        key, value = match.group(1), match.group(2)
        try:
            value = json.loads(value)
        except ValueError:
            pass
        result[key] = value.get("name") if isinstance(value, dict) else value
    return result


def default_nodes(dump, live):
    if live:
        return live_default_metadata() or {}
    result = {}
    for o in dump:
        if o.get("type") != "PipeWire:Interface:Metadata" or props(o).get("metadata.name") != "default":
            continue
        for entry in o.get("metadata") or []:
            value = entry.get("value")
            if isinstance(value, str) and value.startswith("{"):
                value = json.loads(value)
            if isinstance(value, dict):
                value = value.get("name")
            result[entry.get("key")] = value
    return result


def cmd_nodes(args):
    found = [node_summary(o) for o in nodes(load_dump(args.dump)) if match(props(o), args.prop)]
    return out({"check": "nodes", "filters": args.prop, "nodes": found},
               args.expect_count is None or len(found) == args.expect_count)


def cmd_controls(args):
    """NODE's volume and mute as its Props report them (channelVolumes, mute).
    --expect-volume V: every channel within 0.001 of V (linear gain);
    --expect-mute true|false: the mute flag. Fails if the node or a value is missing."""
    found = [o for o in nodes(load_dump(args.dump)) if props(o).get("node.name") == args.node]
    if len(found) != 1:
        return out({"check": "controls", "node": args.node, "found": len(found)}, False)
    volumes, mute = None, None
    for entry in ((found[0].get("info") or {}).get("params") or {}).get("Props") or []:
        if volumes is None and isinstance(entry.get("channelVolumes"), list):
            volumes = entry["channelVolumes"]
        if mute is None and isinstance(entry.get("mute"), bool):
            mute = entry["mute"]
    ok = volumes is not None and mute is not None
    if ok and args.expect_volume is not None:
        ok = bool(volumes) and all(abs(v - args.expect_volume) <= 0.001 for v in volumes)
    if ok and args.expect_mute is not None:
        ok = mute == (args.expect_mute == "true")
    return out({"check": "controls", "node": args.node, "channelVolumes": volumes, "mute": mute,
                "expect_volume": args.expect_volume, "expect_mute": args.expect_mute}, ok)


def cmd_owned_names(args):
    """Every node the daemon created through its PipeWire connection is named
    `mixyard_<name>` (devices) or `mixyard.<filter>` (filters, bridges), so
    none takes a generic or upstream name; at least one such node exists."""
    dump = load_dump(args.dump)
    made = [props(o) for o in nodes(dump) if _int(props(o).get("client.id")) in _daemon_clients]
    names = sorted(str(p.get("node.name")) for p in made)
    bad = [n for n in names if not (n.startswith("mixyard_") or n.startswith("mixyard."))]
    return out({"check": "owned-names", "names": names, "bad": bad}, bool(names) and not bad)


def _int(value):
    try:
        return int(value)
    except (TypeError, ValueError):
        return -1


def cmd_links(args):
    dump = load_dump(args.dump)
    names = {props(o).get("node.name") for o in nodes(dump)}
    missing = [n for n in (args.to, args.source) if n is not None and n not in names]
    if missing:
        # "No link from X" only means something while X exists.
        return out({"check": "links", "to": args.to, "from": args.source,
                    "error": f"no node named {', '.join(missing)}"}, False)
    found = [lk for lk in links(dump)
             if (args.to is None or lk["to"] == args.to) and (args.source is None or lk["from"] == args.source)
             and (not args.from_owned or lk["from_owned"] or lk["owned"])]
    return out({"check": "links", "to": args.to, "from": args.source, "links": found},
               (args.expect_count is None or len(found) == args.expect_count)
               and (args.min_count is None or len(found) >= args.min_count))


def cmd_assert_no_owned(args):
    """No owned node, other owned object or link touching one. --wait S keeps
    re-checking for up to S seconds (objects of a closed connection disappear
    asynchronously)."""
    deadline = time.monotonic() + args.wait
    while True:
        dump = load_dump(args.dump)
        found = [{"id": o["id"], "type": o.get("type"), "name": props(o).get("node.name"),
                  "client": props(o).get("client.id")} for o in dump if owned(o)]
        found_links = [lk for lk in links(dump) if lk["owned"] or lk["from_owned"] or lk["to_owned"]]
        clean = not found and not found_links
        if clean or args.dump or time.monotonic() >= deadline:
            return out({"check": "assert-no-owned", "owned": found, "owned_links": found_links}, clean)
        time.sleep(0.2)


def cmd_assert_not_linked(args):
    """No link from a Mixyard-owned node into the given node (e.g. an unarmed real sink)."""
    bad = [lk for lk in links(load_dump(args.dump))
           if lk["to"] == args.node and (lk["from_owned"] or lk["owned"])]
    return out({"check": "assert-not-linked", "node": args.node, "owned_links": bad}, not bad)


def cmd_defaults(args):
    """Effective default sink and source (WirePlumber's choice, `default`
    metadata). Fails if either is missing or Mixyard-owned, or differs from
    --expect-sink / --expect-source."""
    dump = load_dump(args.dump)
    d = default_nodes(dump, live=args.dump is None)
    res, ok = {"check": "defaults"}, True
    for kind, expect in (("sink", args.expect_sink), ("source", args.expect_source)):
        name = d.get(f"default.audio.{kind}")
        is_owned = (str(name or "").startswith(("mixyard.", "mixyard_"))
                    or any(props(o).get("node.name") == name and owned(o) for o in nodes(dump)))
        configured = d.get(f"default.configured.audio.{kind}")
        configured_owned = (str(configured or "").startswith(("mixyard.", "mixyard_"))
                            or any(props(o).get("node.name") == configured and owned(o) for o in nodes(dump)))
        res[kind] = {"default": name, "configured": configured, "owned": is_owned,
                     "configured_owned": configured_owned, "expect": expect}
        ok = (ok and name is not None and not is_owned and not configured_owned
              and (expect is None or name == expect))
    return out(res, ok)


def cmd_node_names(args):
    """Sorted node.name of every node in the live session (one per line). Fails
    if the session shows no nodes, so an empty dump is never a baseline."""
    names = sorted(str(props(o).get("node.name")) for o in nodes(load_dump(None)))
    if not names:
        print("no nodes in pw-dump", file=sys.stderr)
        return 1
    print("\n".join(names))
    return 0


def cmd_dump(args):
    """The live pw-dump (retried, validated JSON) on stdout."""
    print(json.dumps(load_dump(None), indent=1))
    return 0


def cmd_app_identity(args):
    """The keys the daemon matches applications by: the node's application.name
    and its client's application.process.binary."""
    dump = load_dump(None)
    node = [o for o in nodes(dump) if props(o).get("node.name") == args.node]
    if len(node) != 1:
        return out({"check": "app-identity", "node": args.node, "found": len(node)}, False)
    p = props(node[0])
    client = [o for o in dump if str(o.get("id")) == str(p.get("client.id"))]
    cp = props(client[0]) if client else {}
    res = {"check": "app-identity", "node": args.node, "name": p.get("application.name"),
           "node_binary": p.get("application.process.binary"),
           "client_binary": cp.get("application.process.binary"), "client_name": cp.get("application.name")}
    return out(res, res["name"] == args.name and res["client_binary"] == args.binary)


METADATA_ENTRY = re.compile(r"id:(\d+) key:'([^']*)' value:'(.*)' type:'([^']*)'")
# pw-metadata -m prints "remove: id:N key:'KEY'" or "remove: id:N all keys".
METADATA_REMOVAL = re.compile(r"^remove: id:(\d+) (?:key:'([^']*)'|all keys)$", re.M)


def default_metadata_entries():
    """Every entry of the `default` metadata, all subjects (default devices and
    per-stream targets such as target.object), as sorted [subject, key, value, type]."""
    proc = subprocess.run(["pw-metadata", "-n", "default"], capture_output=True, text=True, timeout=10)
    if proc.returncode != 0:
        raise LookupError(f"pw-metadata exit {proc.returncode}: {proc.stderr.strip()[-300:]}")
    text = proc.stdout + proc.stderr
    if 'Found "default" metadata' not in text:
        raise LookupError("no default metadata")
    entries = sorted([int(m.group(1)), m.group(2), m.group(3), m.group(4)]
                     for m in METADATA_ENTRY.finditer(text))
    if not entries:
        # WirePlumber always keeps the effective defaults here; none means a failed read.
        raise LookupError("default metadata has no entries")
    return entries


def fallback_sink(entry):
    """True for WirePlumber's effective default sink set to a Mixyard sink, the
    accepted fallback when no other sink exists."""
    subject, key, value, kind = entry
    if (subject, key, kind) != (0, "default.audio.sink", "Spa:String:JSON"):
        return False
    try:
        return json.loads(value).get("name", "").startswith("mixyard_")
    except (ValueError, AttributeError):
        return False


def cmd_metadata_changes(args):
    """Checks a `pw-metadata -n default -m` log across the removal and return of
    every other sink. The window is the part of the log between byte offsets
    --window-start (just before the last other output was removed) and
    --window-end (just before the outputs started to come back); the
    --window-dump, taken in it, must show no other output a default sink
    could be (an Audio/Sink or Audio/Duplex node not named mixyard_*). Rules:
    - before the window (the monitor's initial listing), every entry must be
      one in the --baseline snapshot;
    - in the window, the effective default sink may only fall back to a
      Mixyard sink present in the window dump;
    - after it, every entry must be one in the --baseline snapshot (no second
      fallback);
    - any other entry, and any removal, fails; the log must show the fallback
      (evidence it covers the transition).
    Whether the log shows the restore is reported ("restored") but not
    required: a monitor on PipeWire 1.0.5 has once logged the fallback but not
    the restore that fresh reads showed, so the harness asserts the restore
    with fresh reads instead. A missed entry can only hide a change, never
    invent one.
    So the monitor recorded no write of another sink, the default source, a
    configured default or a stream target; the fresh reads confirm the end
    state. The writer is not attributed: metadata records none, so a fallback
    in the window is accepted whoever wrote it (metadata-writes rules out
    Mixyard). When Mixyard sinks are no longer
    picked as the fallback (ROADMAP), the evidence check needs another
    transition to look for. Not seen: a rewrite of an entry to its baseline
    value."""
    with open(args.log, "rb") as f:
        raw = f.read()
    log = raw.decode("utf-8", errors="replace")
    # The window is given in bytes (stat); match positions are characters.
    start = len(raw[:args.window_start].decode("utf-8", errors="replace"))
    end = len(raw[:args.window_end].decode("utf-8", errors="replace"))
    entries = [([int(m.group(1)), m.group(2), m.group(3), m.group(4)], start <= m.start() < end)
               for m in METADATA_ENTRY.finditer(log)]
    after_window = [m.start() >= end for m in METADATA_ENTRY.finditer(log)]
    removals = [[int(m.group(1)), m.group(2) or "*"] for m in METADATA_REMOVAL.finditer(log)]
    with open(args.baseline) as f:
        before = [list(e) for e in json.load(f)]
    with open(args.window_dump) as f:
        window_nodes = nodes(json.load(f))
    window_sinks = {props(o).get("node.name") for o in window_nodes
                    if props(o).get("media.class") == "Audio/Sink"}
    # WirePlumber may also pick an Audio/Duplex node as the default sink.
    outputs = {props(o).get("node.name") for o in window_nodes
               if str(props(o).get("media.class", "")).startswith(("Audio/Sink", "Audio/Duplex"))}
    other_sinks = sorted(n or "?" for n in outputs if not (n or "").startswith("mixyard_"))

    def accepted(entry, in_window):
        if in_window and entry[:2] == [0, "default.audio.sink"]:
            # While no other sink exists, only a fallback to a live Mixyard sink.
            return fallback_sink(entry) and json.loads(entry[2]).get("name") in window_sinks
        return entry in before

    fallbacks = [e for e, w in entries if w and accepted(e, w)
                 and e[:2] == [0, "default.audio.sink"]]
    unexpected = [e for e, w in entries if not accepted(e, w)]
    sinks_after = [e for (e, _), a in zip(entries, after_window) if a and e[:2] == [0, "default.audio.sink"]]
    restored = bool(sinks_after) and sinks_after[-1] in before
    res = {"check": "metadata-changes", "entries": len(entries),
           "writer_attributed": False,
           "window": [args.window_start, args.window_end],
           "other_sinks_in_window": other_sinks, "fallbacks": fallbacks,
           "unexpected": unexpected, "removals": removals, "restored": restored}
    return out(res, bool(fallbacks) and not other_sinks and not unexpected and not removals)


# One message in PipeWire's own protocol log (PIPEWIRE_DEBUG=conn.protocol-native:4),
# followed by its content, one value per line.
# Matched from the start of the line, so that no value can pass for something else.
PROTOCOL_LINE = r"[^|]*\| *\[[^\]]*\] "
PROTOCOL_OUT = re.compile(PROTOCOL_LINE + r">+ out: id:(\d+) op:(\d+) ")
PROTOCOL_OTHER = re.compile(PROTOCOL_LINE + r"(?:>+ out: done|<+ in)")
PROTOCOL_VALUE = re.compile(PROTOCOL_LINE + r" *(?:(Int) (-?\d+)|(String) \"(.*)|(None)|(\w+).*)")
METADATA_SET, METADATA_CLEAR = 1, 2  # methods of PipeWire:Interface:Metadata


def sent_messages(lines):
    """The messages a client sent: (object id, method, [values])."""
    message = None
    for line in lines:
        start = PROTOCOL_OUT.match(line)
        if start or PROTOCOL_OTHER.match(line):
            if message:
                yield message
            message = (int(start.group(1)), int(start.group(2)), []) if start else None
        elif message:
            m = PROTOCOL_VALUE.match(line)
            if m and m.group(6) != "Struct":
                message[2].append(int(m.group(2)) if m.group(1) else m.group(4).rstrip("\n").removesuffix('"') if m.group(3)
                                  else None if m.group(5) else m.group(6))
    if message:
        yield message


def cmd_metadata_writes(args):
    """A client's PipeWire protocol log shows that it bound the metadata and wrote
    none of it: no default, no stream target, nothing else. A write is
    set_property(subject, key, type, value), by its shape on whichever object (the
    log does not tell a process's connections apart), or clear() on an object
    bound as metadata."""
    metadata, writes = set(), []
    with open(args.log, encoding="utf-8", errors="replace") as f:
        for target, method, values in sent_messages(f):
            # By its types too: a property could have the interface's name as its key.
            if [type(v) for v in values] == [int, str, int, int] and values[1] == "PipeWire:Interface:Metadata":
                metadata.add(values[3])  # registry.bind(global, type, version, new id)
            elif method == METADATA_SET and len(values) == 4 and isinstance(values[0], int) \
                    and all(v is None or isinstance(v, str) for v in values[1:]):
                writes.append({"subject": values[0], "key": values[1], "value": values[3]})
            elif method == METADATA_CLEAR and not values and target in metadata:
                writes.append({"clear": target})
    res = {"check": "metadata-writes", "bound": len(metadata), "writes": writes[:50]}
    if args.expect_key:
        return out(res, bool(metadata) and [w.get("key") for w in writes] == [args.expect_key])
    return out(res, bool(metadata) and not writes)


def cmd_metadata(args):
    """--save FILE: record the `default` metadata. --expect FILE: fail unless it
    is unchanged since then (so nothing wrote defaults or stream targets)."""
    entries = default_metadata_entries()
    if args.save:
        with open(args.save, "w") as f:
            json.dump(entries, f)
        return out({"check": "metadata", "saved": args.save, "entries": entries}, True)
    with open(args.expect) as f:
        before = [list(e) for e in json.load(f)]
    added = [e for e in entries if e not in before]
    removed = [e for e in before if e not in entries]
    return out({"check": "metadata", "added": added, "removed": removed}, not added and not removed)


def port_list(dump, node_name, direction, monitor):
    """(audio.channel, port id, port.name) of a node's ports. Output ports are split
    into monitor and non-monitor ports; --monitor picks a sink's monitor ports."""
    node = [o for o in nodes(dump) if props(o).get("node.name") == node_name]
    if len(node) != 1:
        raise LookupError(f"expected one node named {node_name}, found {len(node)}")
    nid = node[0]["id"]
    ports = []
    for o in dump:
        if o.get("type") != "PipeWire:Interface:Port":
            continue
        info, p = o.get("info") or {}, props(o)
        if info.get("direction") != direction or str(p.get("node.id")) != str(nid):
            continue
        if direction == "output" and (str(p.get("port.monitor")).lower() == "true") != monitor:
            continue
        ports.append((p.get("audio.channel"), o["id"], p.get("port.name")))
    return sorted(ports, key=lambda port: port[1])


def cmd_link(args):
    """Links SOURCE's output ports (or monitor ports) to TARGET's input ports by
    audio.channel (or --by-order, or the single ports --src-port/--dst-port by
    port.name). Also how tests create a foreign link into a Mixyard node to
    check that the worker removes it. Waits up to --timeout for the ports:
    WirePlumber configures adapter ports asynchronously after a node appears."""
    deadline = time.monotonic() + args.timeout
    while True:
        dump = load_dump(None)
        try:
            outs = port_list(dump, args.source, "output", args.monitor)
            if args.src_port:
                outs = [port for port in outs if port[2] == args.src_port]
            ins = [port for port in port_list(dump, args.target, "input", False)
                   if args.dst_port is None or port[2] == args.dst_port]
        except LookupError as e:
            outs, ins, error = [], [], str(e)
        else:
            error = "port mismatch"
        if args.src_port or args.dst_port or args.by_order:
            pairs = list(zip([pid for _, pid, _ in outs], [pid for _, pid, _ in ins]))
        else:
            by_channel = {ch: pid for ch, pid, _ in ins}
            if len(by_channel) != len(ins) or len({ch for ch, _, _ in outs}) != len(outs):
                error = "duplicate audio.channel: use --by-order or --src-port/--dst-port"
                pairs = []
            else:
                pairs = [(pid, by_channel[ch]) for ch, pid, _ in outs if ch in by_channel]
        if pairs and len(pairs) == len(outs) == len(ins):
            break
        if time.monotonic() > deadline:
            return out({"check": "link", "source": args.source, "target": args.target, "error": error,
                        "outputs": outs, "inputs": ins}, False)
        time.sleep(0.1)
    for a, b in pairs:
        subprocess.run(["pw-link", str(a), str(b)], check=True, timeout=10)
    return out({"check": "link", "source": args.source, "target": args.target, "pairs": pairs}, True)


def cmd_unlink(args):
    """Destroys every link from SOURCE to TARGET (both node names)."""
    found = [lk for lk in links(load_dump(None)) if lk["from"] == args.source and lk["to"] == args.target]
    for lk in found:
        subprocess.run(["pw-cli", "destroy", str(lk["id"])], check=True, capture_output=True, timeout=10)
    return out({"check": "unlink", "source": args.source, "target": args.target,
                "destroyed": [lk["id"] for lk in found]}, bool(found) or args.allow_none)


def cmd_wait_node(args):
    deadline = time.monotonic() + args.timeout
    error = None
    while True:
        try:
            found = [node_summary(o) for o in nodes(load_dump(None)) if props(o).get("node.name") == args.name]
            error = None
        except (RuntimeError, subprocess.TimeoutExpired) as e:
            found, error = [], str(e)
        if found or time.monotonic() > deadline:
            result = {"check": "wait-node", "name": args.name, "nodes": found}
            if error:
                result["error"] = error
            return out(result, bool(found))
        time.sleep(0.1)


def cmd_wait_ready(args):
    """Ready = WirePlumber is connected and has published the default metadata."""
    deadline = time.monotonic() + args.timeout
    last = None
    while time.monotonic() < deadline:
        try:
            dump = load_dump(None)
        except (subprocess.SubprocessError, ValueError) as e:
            last = str(e)
            time.sleep(0.2)
            continue
        wp = [o for o in dump if o.get("type") == "PipeWire:Interface:Client"
              and "wireplumber" in str(props(o).get("application.name", "")).lower()]
        meta = live_default_metadata() is not None
        if wp and meta:
            return out({"check": "wait-ready", "objects": len(dump)}, True)
        last = f"wireplumber clients={len(wp)} default metadata={meta}"
        time.sleep(0.2)
    return out({"check": "wait-ready", "error": last}, False)


def cmd_versions(args):
    def run(cmd):
        try:
            return subprocess.run(cmd, capture_output=True, text=True, timeout=10).stdout
        except (OSError, subprocess.SubprocessError) as e:
            return f"error: {e}"
    pw = run(["pipewire", "--version"])
    linked = [ln.split()[-1] for ln in pw.splitlines() if "Linked with libpipewire" in ln]
    compiled = [ln.split()[-1] for ln in pw.splitlines() if "Compiled with libpipewire" in ln]
    core = [o for o in load_dump(None) if o.get("type") == "PipeWire:Interface:Core"]
    wp = run(["wireplumber", "--version"])
    wp_lib = [ln.split()[-1] for ln in wp.splitlines() if "Linked with libwireplumber" in ln]
    res = {"check": "versions", "server": (core[0].get("info") or {}).get("version") if core else None,
           "libpipewire": linked[0] if linked else None, "pipewire_compiled": compiled[0] if compiled else None,
           "wireplumber": wp_lib[0] if wp_lib else wp.strip().splitlines()[-1] if wp.strip() else None}
    return out(res, all(res[k] for k in ("server", "libpipewire", "wireplumber")))


# ---------------------------------------------------------------- soak sampling

def xruns():
    """pw-top's ERR column (driver xruns or follower errors) per node id and name, last iteration."""
    text = subprocess.run(["pw-top", "-b", "-n", "2"], capture_output=True, text=True, timeout=20).stdout
    blocks, current = [], None
    for line in text.splitlines():
        cols = line.split()
        if cols[:2] == ["S", "ID"]:
            current = {}
            blocks.append(current)
            err = cols.index("ERR")
            continue
        if current is not None and len(cols) > 8 and len(cols[0]) == 1 and cols[1].isdigit():
            current[int(cols[1]), cols[-1]] = int(cols[err])
    if not blocks:
        raise ValueError("pw-top printed no table: " + text[:200])
    return blocks[-1]


def rss_kib(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    raise ValueError(f"no VmRSS for {pid}")


def parse_pids(items):
    result = {}
    for item in items:
        name, _, pid = item.partition("=")
        result[name] = int(pid)
    return result


def cmd_sample(args):
    pids = parse_pids(args.pid)
    row = {"t": round(time.monotonic(), 3), "xruns": sum(xruns().values())}
    row.update({f"rss_kib.{n}": rss_kib(p) for n, p in pids.items()})
    return out({"check": "sample", **row}, True)


def cmd_sample_loop(args):
    """Appends one JSON sample per interval to --out until killed. Its xruns are those since the
    sample before, counted per node: a node that goes takes its counter with it. The
    first error of a test player (pw-cat) in the first two samples it is in comes with its start,
    and is counted apart."""
    pids = parse_pids(args.pid)
    counted, started, seen = {}, set(), {}
    start = time.monotonic()
    with open(args.out, "a") as f:
        while True:
            row = {"t": round(time.monotonic() - start, 3)}
            try:
                errors = xruns()
                new = {node: n - counted.get(node, 0) if n >= counted.get(node, 0) else n
                       for node, n in errors.items()}
                starts = [node for node in new
                          if new[node] and seen.get(node, 0) < 2 and node not in started
                          and node[1].startswith("harness.play.")]
                started.update(starts)
                seen = {node: seen.get(node, 0) + 1 for node in new}
                for node in starts:
                    new[node] -= 1
                row["player_starts"] = len(starts)
                row["xruns"] = sum(new.values())
                row["nodes"] = [[name, n] for (_, name), n in new.items() if n]
                counted = errors
                row.update({f"rss_kib.{n}": rss_kib(p) for n, p in pids.items()})
            except (OSError, ValueError, subprocess.SubprocessError) as e:
                row["error"] = str(e)
            f.write(json.dumps(row) + "\n")
            f.flush()
            time.sleep(args.interval)


def cmd_soak_check(args):
    """Bounded xruns and RSS growth over a sample file, ignoring --warmup seconds."""
    with open(args.samples) as f:
        rows = [json.loads(ln) for ln in f if ln.strip()]
    errors = [r for r in rows if "error" in r]
    steady = [r for r in rows if "error" not in r and r["t"] >= args.warmup]
    res = {"check": "soak-check", "samples": len(rows), "steady_samples": len(steady), "errors": errors[:3]}
    if len(steady) < 2:
        return out({**res, "error": "fewer than 2 steady samples"}, False)
    res["duration_s"] = steady[-1]["t"] - steady[0]["t"]
    res["xruns"] = sum(r["xruns"] for r in steady[1:])
    res["player_starts"] = sum(r["player_starts"] for r in steady[1:])
    by_name = {}
    for name, n in (entry for r in steady[1:] for entry in r["nodes"]):
        by_name[name] = by_name.get(name, 0) + n
    res["xruns_by_node"] = by_name
    growth = {}
    for key in steady[0]:
        if key.startswith("rss_kib."):
            growth[key[8:]] = max(r[key] for r in steady) - steady[0][key]
    res["rss_growth_kib"] = growth
    ok = (not errors and res["duration_s"] >= args.min_duration and res["xruns"] <= args.max_xruns
          and all(g <= args.max_rss_growth_kib for g in growth.values()))
    return out(res, ok)


# ---------------------------------------------------------------- real-time audit

def now_ns():
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC)


def cmd_now(args):
    """CLOCK_MONOTONIC in ns, the clock rt-audit.c stamps its events with."""
    print(now_ns())
    return 0


def read_maps(path):
    maps = []
    with open(path) as f:
        for line in f:
            cols = line.split(maxsplit=5)
            if len(cols) < 6 or not cols[5].strip().startswith("/"):
                continue
            start, end = (int(x, 16) for x in cols[0].split("-"))
            maps.append((start, end, int(cols[2], 16), cols[5].strip()))
    return maps


def symbolize(addresses, maps):
    """'function (file+0xoffset)' per address, via addr2line where available."""
    located = []
    for a in addresses:
        hit = next(((path, a - s + off) for s, e, off, path in maps if s <= a < e), None)
        located.append(hit)
    names = {}
    by_path = {}
    for hit in located:
        if hit:
            by_path.setdefault(hit[0], set()).add(hit[1])
    for path, offsets in by_path.items():
        offsets = sorted(offsets)
        try:
            text = subprocess.run(["addr2line", "-f", "-C", "-e", path] + [hex(o) for o in offsets],
                                  capture_output=True, text=True, timeout=60).stdout.splitlines()
        except (OSError, subprocess.SubprocessError):
            text = []
        for i, o in enumerate(offsets):
            fn = text[2 * i] if 2 * i < len(text) else "??"
            names[(path, o)] = fn
    result = []
    for a, hit in zip(addresses, located):
        if not hit:
            result.append(hex(a))
        else:
            result.append(f"{names.get(hit, '??')} ({os.path.basename(hit[0])}+{hex(hit[1])})")
    return result


def cmd_rt_audit(args):
    """No allocation, lock wait, wake or sleep on a PipeWire data thread
    (rt-audit.c's log). With --pid, the log must come from that process alone:
    one that also holds an earlier run's or another process's lines fails."""
    events, alive, threads, ready, overflow = [], 0, 0, [], 0
    with open(args.log) as f:
        for line in f:
            cols = line.split()
            if not cols:
                continue
            if cols[0] == "ready":
                ready.append(int(cols[1]))
            elif cols[0] == "rt-overflow":
                overflow += 1
            elif cols[0] == "rt-thread":
                threads += 1
            elif cols[0] == "alive" and args.since <= int(cols[2]) <= args.until:
                alive += 1
            elif cols[0] == "event":
                t = int(cols[2])
                if args.since <= t <= args.until:
                    events.append((cols[1], t, [int(x, 16) for x in cols[4:]]))
    maps = read_maps(args.maps) if args.maps and os.path.exists(args.maps) else []

    def own_loop(event):
        # From 1.6 on PipeWire's event loop has a lock of its own, which other threads take to
        # add or remove a source: nothing Mixyard's callbacks can hold or wait for.
        kind, _, trace = event
        return kind == "wait" and trace and "(libspa-support.so+" in symbolize(trace[:1], maps)[0]

    loop_waits = sum(1 for event in events if own_loop(event))
    events = [event for event in events if not own_loop(event)]
    counts = {}
    for kind, _, _ in events:
        counts[kind] = counts.get(kind, 0) + 1
    res = {"check": "rt-audit", "log": args.log, "processes": ready, "data_threads": threads,
           "alive_reports": alive, "events": counts, "pipewire_loop_waits": loop_waits}
    if events:
        # Only a thread's first 200 events carry a backtrace (rt-audit.c).
        traced = [e for e in events if e[2]]
        res["first"] = [{"kind": k, "stack": symbolize(trace, maps)[:12]} for k, _, trace in traced[:3]]
        if not traced:
            res["first"] = "no backtrace: the thread's first 200 events came before this window"
    if args.pid is not None and ready != [args.pid]:
        res["error"] = f"the log holds processes {ready}, expected only {args.pid}"
    elif args.expect:
        # A positive control: each KIND must be there, KIND=N exactly N times.
        for item in args.expect:
            kind, _, exact = item.partition("=")
            got = counts.get(kind, 0)
            if got != int(exact) if exact else not got:
                res["error"] = f"{got} {kind} event(s), expected {exact or 'some'}"
                break
        return out(res, threads > 0 and "error" not in res)
    elif overflow:
        res["error"] = f"{overflow} data thread(s) not audited: more alive at once than rt-audit.c tracks"
    elif threads == 0:
        res["error"] = "the audit saw no PipeWire data thread (is rt-audit.so preloaded?)"
    elif alive < args.min_alive:
        res["error"] = f"{alive} reports from a running data thread, expected at least {args.min_alive}"
    elif events:
        res["error"] = f"{len(events)} forbidden calls on a PipeWire data thread"
    return out(res, "error" not in res)


def cmd_terminal(args):
    """Runs a command in a terminal of its own, output to --log, until SIGUSR1 closes the
    terminal as a user closing its window does. The exit status is the command's (128 + N if
    signal N killed it)."""
    master, slave = pty.openpty()

    def terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        signal.signal(signal.SIGHUP, signal.SIG_DFL)  # a suite started with nohup ignores it

    closing = []
    signal.signal(signal.SIGUSR1, lambda *_: closing.append(True))
    child = subprocess.Popen(args.command, stdin=slave, stdout=slave, stderr=slave, preexec_fn=terminal)
    os.close(slave)
    with open(args.log, "wb", buffering=0) as log:
        while not closing and child.poll() is None:
            if select.select([master], [], [], 0.1)[0]:
                try:
                    log.write(os.read(master, 65536))
                except OSError:
                    break
    os.close(master)
    status = child.wait()
    return 128 - status if status < 0 else status


def cmd_ulid(args):
    """A new ULID (48-bit ms time, 80 random bits, Crockford base32)."""
    alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
    value = (int(time.time() * 1000) << 80) | int.from_bytes(os.urandom(10), "big")
    print("".join(alphabet[(value >> (5 * i)) & 31] for i in reversed(range(26))))
    return 0


def cmd_hammer(args):
    """Parameter edits back to back for --seconds while audio plays, from
    --clients connections at once: each round sends, per --set
    FILTER:ID=VALUE, one SetFilterValues batch of --batch copies and one
    SetFilterValue, and each --batch-body FILTER=JSON_LIST as one
    SetFilterValues batch. Every reply must be 200 without an error, and the
    values applied must reach --min-rate in every whole second (a reply comes
    once the daemon applied the batch), with at least --min-filter-requests
    replies for every filter in every whole second, so one stalled filter
    shows. No request starts after the deadline; with --max-overrun the last
    reply must come within that many seconds of it. first_request_ns and
    last_reply_ns (CLOCK_MONOTONIC, read directly) bound the interval the
    acknowledged edits covered: from the first request sent to the last
    successful reply."""
    import http.client
    import threading
    bodies = []  # (filter, body, values it applies)
    for item in args.set:
        target, _, value = item.partition("=")
        filt, _, pid = target.partition(":")
        pid, value = int(pid), json.loads(value)
        batch = [{"id": pid, "value": value}] * args.batch
        bodies.append((filt, json.dumps({"Pipewire": {"SetFilterValues": [filt, batch]}}), args.batch))
        bodies.append((filt, json.dumps({"Pipewire": {"SetFilterValue": [filt, pid, value]}}), 1))
    for item in args.batch_body:
        filt, _, values = item.partition("=")
        values = json.loads(values)
        bodies.append((filt, json.dumps({"Pipewire": {"SetFilterValues": [filt, values]}}), len(values)))
    # One clock (CLOCK_MONOTONIC, ns) for the deadline, the buckets and the
    # interval the edits covered.
    start = now_ns()
    end = start + int(args.seconds * 1e9)
    lock = threading.Lock()
    seconds = max(1, int(args.seconds))
    per_second = [0] * seconds
    # Replies per filter in each whole second.
    per_filter = {filt: [0] * seconds for filt, _, _ in bodies}
    totals = {"requests": 0, "values": 0, "first_request_ns": None, "last_reply_ns": None}
    errors = []

    def client():
        conn = http.client.HTTPConnection("127.0.0.1", args.port, timeout=args.seconds + 5)
        while now_ns() < end and not errors:
            for filt, body, count in bodies:
                if now_ns() >= end:
                    return
                try:
                    # Connected first, so the send time leaves out the connection setup.
                    if conn.sock is None:
                        conn.connect()
                    sent_ns = now_ns()
                    if sent_ns >= end:  # the connection took us past the deadline
                        return
                    conn.request("POST", "/api/command", body=body,
                                 headers={"Content-Type": "application/json"})
                    resp = conn.getresponse()
                    status, text = resp.status, resp.read().decode(errors="replace")
                except (OSError, http.client.HTTPException) as e:
                    status, text = 0, repr(e)
                done_ns = now_ns()
                with lock:
                    totals["requests"] += 1
                    if status != 200 or '"Err' in text:
                        errors.append({"status": status, "reply": text[:200]})
                        return
                    totals["values"] += count
                    if totals["first_request_ns"] is None or sent_ns < totals["first_request_ns"]:
                        totals["first_request_ns"] = sent_ns
                    if totals["last_reply_ns"] is None or done_ns > totals["last_reply_ns"]:
                        totals["last_reply_ns"] = done_ns
                    second = (done_ns - start) // 1_000_000_000
                    if second < seconds:
                        per_second[second] += count
                        per_filter[filt][second] += 1

    threads = [threading.Thread(target=client) for _ in range(args.clients)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    res = {"check": "hammer", "clients": args.clients, "requests": totals["requests"],
           "values": totals["values"], "errors": errors[:3],
           "rate_per_s": round(totals["values"] / args.seconds), "per_second": per_second,
           "first_request_ns": totals["first_request_ns"], "last_reply_ns": totals["last_reply_ns"]}
    overrun = max(0, (totals["last_reply_ns"] or end) - end) / 1e9
    res["per_filter"], res["overrun_s"] = per_filter, round(overrun, 3)
    slowest = min(per_filter.items(), key=lambda item: min(item[1])) if per_filter else None
    if errors:
        res["error"] = "a request failed"
    elif totals["requests"] == 0:
        res["error"] = "no request sent"
    elif min(per_second) < args.min_rate:
        # A second with too few edits leaves a lock the callback shares with them unexposed.
        res["error"] = f"a second with {min(per_second)} values applied, expected at least {args.min_rate:g}"
    elif args.max_overrun is not None and overrun > args.max_overrun:
        res["error"] = f"the last reply came {overrun:.3f} s after the deadline, at most {args.max_overrun:g}"
    elif slowest and min(slowest[1]) < args.min_filter_requests:
        res["error"] = (f"a second with {min(slowest[1])} replies for {slowest[0]}, "
                        f"expected at least {args.min_filter_requests}")
    return out(res, "error" not in res)


def cmd_probe_bound(args):
    """A filter that lived within [--from-ns, --until-ns] and ran --cycles
    cycles, all of --quantum frames, during edits that ran within the
    --hammer JSON's [first_request_ns, last_reply_ns]: at --quantum frames a
    callback runs at most RATE/QUANTUM times a second, so at most
    ceil(d * RATE / QUANTUM) + 1 of its cycles fell in an interval of d
    outside the edits (the +1 for a cycle across its edge). The cycles left,
    a lower bound on those during the edits, must reach --fraction of what
    the quantum gives during them, rounded up."""
    hammer = json.load(open(args.hammer))
    edit_from, edit_until = hammer.get("first_request_ns"), hammer.get("last_reply_ns")
    res = {"check": "probe-bound", "cycles": args.cycles}
    if edit_from is None or edit_until is None:
        res["error"] = "the hammer acknowledged no edit"
        return out(res, False)
    per = args.quantum * 1_000_000_000  # ns * RATE / per = cycles

    def at_most(d_ns):
        return -(-max(0, d_ns) * args.rate // per) + 1 if d_ns > 0 else 0

    outside = at_most(edit_from - args.from_ns) + at_most(args.until_ns - edit_until)
    num, den = args.fraction.split("/")
    need = -(-(edit_until - edit_from) * args.rate * int(num) // (per * int(den)))
    under = args.cycles - outside
    res.update({"edits_s": round((edit_until - edit_from) / 1e9, 4),
                "outside_s": round((edit_from - args.from_ns + args.until_ns - edit_until) / 1e9, 4),
                "outside_at_most": outside, "under_at_least": under, "need": need})
    if args.from_ns > edit_from or args.until_ns < edit_until:
        res["error"] = "the filter's lifetime does not contain the edits"
    elif under < need:
        res["error"] = f"at least {under} cycles during the edits, expected at least {need}"
    return out(res, "error" not in res)


def ws_frames(sock, until):
    """Text payloads of server WebSocket frames (unmasked, as a server sends them),
    until the socket closes or CLOCK_MONOTONIC passes `until`. A socket timeout
    only means no data yet."""
    import socket
    buf = b""

    def recv():
        while (left := until - time.monotonic()) > 0:
            sock.settimeout(min(left, 0.1))
            try:
                return sock.recv(65536)
            except socket.timeout:
                continue
        return None

    while True:
        while len(buf) < 2:
            chunk = recv()
            if not chunk:
                return
            buf += chunk
        length, head = buf[1] & 0x7F, 2
        if length == 126:
            head = 4
        elif length == 127:
            head = 10
        while len(buf) < head:
            chunk = recv()
            if not chunk:
                return
            buf += chunk
        if length == 126:
            length = struct.unpack(">H", buf[2:4])[0]
        elif length == 127:
            length = struct.unpack(">Q", buf[2:10])[0]
        while len(buf) < head + length:
            chunk = recv()
            if not chunk:
                return
            buf += chunk
        opcode, payload, buf = buf[0] & 0x0F, buf[head:head + length], buf[head + length:]
        if opcode == 1:
            yield payload.decode()
        elif opcode == 8:
            return


def cmd_ws_switch(args):
    """Sends one command per NAME=on|off over one connection to the daemon's API WebSocket, --gap
    seconds apart and without waiting for the replies, as a UI does: on or off arms or disarms an
    output, or grants or revokes a microphone. Every one must be answered within --timeout."""
    import base64
    import socket
    import urllib.request
    base = f"http://127.0.0.1:{args.port}"
    with urllib.request.urlopen(base + "/api/get-devices", timeout=5) as reply:
        devices = json.load(reply)["audio"]["devices"]
    commands = []
    for item in args.switch:
        name, _, state = item.partition("=")
        kind, device = next((k, d) for k in ("Source", "Target") for d in devices[k] if d["name"] == name)
        verb = "SetMicConsent" if kind == "Source" else "SetOutputArmed"
        commands.append({"Pipewire": {verb: [device["node_id"], device["id"], state == "on"]}})
    sock = socket.create_connection(("127.0.0.1", args.port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode()
    sock.sendall((f"GET /api/websocket HTTP/1.1\r\nHost: 127.0.0.1:{args.port}\r\nOrigin: {base}\r\n"
                  f"Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                  "Sec-WebSocket-Version: 13\r\n\r\n").encode())
    head = b""
    while b"\r\n\r\n" not in head:
        head += sock.recv(1) or sys.exit("connection closed during the upgrade")
    if b" 101 " not in head.split(b"\r\n")[0]:
        return out({"check": "ws-switch", "error": head.split(b"\r\n")[0].decode()}, False)
    for i, command in enumerate(commands):
        if i:
            time.sleep(args.gap)
        payload = json.dumps({"id": i, "data": command}).encode()
        # A text frame, masked as a client's must be (with zeros: the payload as it is).
        sock.sendall(struct.pack(">BBH", 0x81, 0x80 | 126, len(payload)) + bytes(4) + payload)
    replies = {}
    for text in ws_frames(sock, time.monotonic() + args.timeout):
        reply = json.loads(text)
        if reply["id"] < len(commands):
            replies[reply["id"]] = reply["data"]
        if len(replies) == len(commands):
            break
    return out({"check": "ws-switch", "replies": replies}, len(replies) == len(commands))


def cmd_meter_ws(args):
    """Meter events from the daemon's meter WebSocket: the node --id must report for
    the first time within --max-first-ms (the first client makes the daemon link a
    meter to every strip). In each of the --seconds from then on it must report at least --min-per-second times and at least --min-percent once; no
    reading above --max-percent, and the socket must stay open to the end. --log writes every reading of the
    node with its CLOCK_MONOTONIC time, for meter-steps."""
    import base64
    import socket
    upgrade_end = time.monotonic() + 5
    sock = socket.create_connection(("127.0.0.1", args.port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode()
    sock.sendall((f"GET /api/websocket/meter HTTP/1.1\r\nHost: 127.0.0.1:{args.port}\r\n"
                  f"Origin: http://127.0.0.1:{args.port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                  f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
    head = b""
    while b"\r\n\r\n" not in head:
        left = upgrade_end - time.monotonic()
        if left <= 0:
            return out({"check": "meter-ws", "error": "no upgrade reply within 5 s"}, False)
        sock.settimeout(left)
        try:
            chunk = sock.recv(1)
        except socket.timeout:
            continue
        if not chunk:
            return out({"check": "meter-ws", "error": "connection closed during the upgrade"}, False)
        head += chunk
    if b" 101 " not in head.split(b"\r\n")[0]:
        return out({"check": "meter-ws", "error": head.split(b"\r\n")[0].decode()}, False)
    start = time.monotonic()
    end = start + args.max_first_ms / 1000  # until the first reading moves it
    latest = end + args.seconds
    events, closed, highest, first = 0, False, 0, None
    # The highest reading and the number of readings in each second from the first one on.
    per_second = [0] * max(1, int(args.seconds))
    counts = [0] * len(per_second)
    log = open(args.log, "w", buffering=1) if args.log else None  # line by line: rt.sh waits for the first
    frames = ws_frames(sock, latest)
    while time.monotonic() < end:
        try:
            text = next(frames)
        except StopIteration:
            # The generator ends at the deadline too; before it, the daemon closed the socket.
            closed = time.monotonic() < end
            break
        now = time.monotonic()
        if now >= end:
            break
        event = json.loads(text)
        if event.get("id") == args.id:
            events += 1
            percent = event.get("percent", 0)
            if first is None:
                first, end = now, now + args.seconds
            second = min(int(now - first), len(counts) - 1)
            per_second[second] = max(per_second[second], percent)
            counts[second] += 1
            highest = max(highest, percent)
            if log:
                log.write(json.dumps({"t": now_ns(), "percent": percent}) + "\n")
    sock.close()
    if log:
        log.close()
    rate = events / args.seconds
    first_ms = None if first is None else round((first - start) * 1000)
    res = {"check": "meter-ws", "id": args.id, "events": events, "first_ms": first_ms, "rate_per_s": round(rate, 1),
           "per_second": per_second, "counts": counts, "highest": highest}
    if closed:
        res["error"] = "the daemon closed the meter socket during the window"
    elif first is None:
        res["error"] = f"no reading within {args.max_first_ms} ms"
    elif min(counts) < args.min_per_second:
        res["error"] = f"a second with {min(counts)} readings, expected at least {args.min_per_second}"
    elif min(per_second) < args.min_percent:
        res["error"] = f"a second without a reading of at least {args.min_percent} %"
    elif highest > args.max_percent:
        res["error"] = f"a reading of {highest} %, expected at most {args.max_percent} %"
    elif rate < args.min_rate:
        res["error"] = f"{rate:.1f} events/s, expected at least {args.min_rate:g}"
    return out(res, "error" not in res)


def cmd_meter_steps(args):
    """Judges stretches of a meter-ws --log: for each --step START_NS:END_NS:MIN:MAX,
    every reading from START to END is within MIN..MAX %, and every whole
    second from START that ends by END has at least --min-per-second readings."""
    readings = [json.loads(line) for line in open(args.log) if line.strip()]
    res = {"check": "meter-steps", "log": args.log, "steps": []}
    errors = []
    for step in args.step:
        start, end, low, high = (int(x) for x in step.split(":"))
        seconds = (end - start) // 1_000_000_000
        if seconds < 1:
            errors.append(f"a step of {(end - start) / 1e9:.3f} s, shorter than a second")
            continue
        inside = [r for r in readings if start <= r["t"] < end]
        counts = [0] * seconds
        for r in inside:
            second = (r["t"] - start) // 1_000_000_000
            if second < seconds:
                counts[second] += 1
        outside = [r["percent"] for r in inside if not low <= r["percent"] <= high]
        res["steps"].append({"band": [low, high], "counts": counts,
                             "percent": sorted({r["percent"] for r in inside}), "outside": outside[:10]})
        if min(counts) < args.min_per_second:
            errors.append(f"{low}..{high} %: a second with {min(counts)} readings, "
                          f"expected at least {args.min_per_second}")
        elif outside:
            errors.append(f"{low}..{high} %: {len(outside)} reading(s) outside, first {outside[0]} %")
    if errors:
        res["error"] = "; ".join(errors)
    return out(res, not errors)


# ---------------------------------------------------------------- CLI

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("gen", help="write a deterministic Float32 stereo WAV")
    p.add_argument("out")
    p.add_argument("--signal", choices=sorted(SIGNALS), default="ramp")
    p.add_argument("--seconds", type=float, default=4.0)
    p.add_argument("--rate", type=int, default=48000)
    p.set_defaults(fn=cmd_gen)

    p = sub.add_parser("tone", help="write a Float32 stereo WAV of summed sines")
    p.add_argument("out")
    p.add_argument("--tone", action="append", required=True, help="FREQ=AMPLITUDE, repeatable")
    p.add_argument("--seconds", type=float, default=10.0)
    p.add_argument("--rate", type=int, default=48000)
    p.add_argument("--cut-frame", type=int, help="zeros from this frame on")
    p.add_argument("--cut-zero", action="store_true", help="move the cut to the next sign change")
    p.add_argument("--fade-ms", type=float, default=0.0, help="linear fade ending at the cut")
    p.add_argument("--fade-power", type=float, default=1.0, help="fade shape exponent (1 = linear)")
    p.add_argument("--dip", help="DEPTH:START_MS:LENGTH_MS, a dip in the fade")
    p.add_argument("--channels", type=int, default=2)
    p.set_defaults(fn=cmd_tone)

    p = sub.add_parser("levels", help="tone amplitudes per second match expectations")
    p.add_argument("--captured", required=True)
    p.add_argument("--expect", action="append", required=True, help="FREQ=AMPLITUDE (0 = absent)")
    p.add_argument("--rel-tol", type=float, default=1e-3)
    p.add_argument("--floor", type=float, default=1e-5, help="max amplitude of an absent tone")
    p.add_argument("--skip", type=float, default=0.25, help="seconds ignored at the start")
    p.add_argument("--min-seconds", type=int, default=1)
    p.add_argument("--fit", action="append", default=[],
                   help="FREQ fitted in the 10 ms blocks but not checked (repeatable)")
    p.add_argument("--no-blocks", action="store_true",
                   help="skip the 10 ms block checks (for an effect that reshapes the tone); "
                        "per-second levels and silent gaps are still checked")
    p.add_argument("--allow-glitches", type=int, default=0,
                   help="glitched 10 ms blocks accepted, such as where a --fit tone stops")
    p.add_argument("--glitch-span", type=int, default=0,
                   help="accepted glitched blocks must lie within this many adjacent blocks (0 = anywhere)")
    p.set_defaults(fn=cmd_levels)

    p = sub.add_parser("stream", help="endless raw Float32 stereo signal on stdout")
    p.add_argument("--signal", choices=sorted(SIGNALS), default="mic")
    p.set_defaults(fn=cmd_stream)

    p = sub.add_parser("terminal", help="run a command in a terminal that SIGUSR1 closes")
    p.add_argument("--log", required=True)
    p.add_argument("command", nargs="+")
    p.set_defaults(fn=cmd_terminal)

    p = sub.add_parser("compare", help="captured == expected * gain, contiguous and exact")
    p.add_argument("--expected", required=True)
    p.add_argument("--captured", required=True)
    p.add_argument("--gain", type=float, default=1.0)
    p.add_argument("--tolerance-ulp", type=int, default=0)
    p.add_argument("--min-frames", type=int, default=48000)
    p.add_argument("--max-offset", type=int, default=48000, help="max expected frames lost before the match")
    p.add_argument("--max-gaps", type=int, default=0,
                   help="allowed silent gaps after which the signal continues unchanged")
    p.add_argument("--max-settle", type=int, default=16384,
                   help="max frames from onset to the start of the exact copy (link setup)")
    p.add_argument("--max-onset", type=int, help="fail if the first sound comes later than this frame")
    p.add_argument("--from-frame", type=int, default=0, help="ignore captured frames before this one")
    p.set_defaults(fn=cmd_compare)

    p = sub.add_parser("silence", help="exact zeros, at least --min-frames long")
    p.add_argument("--captured", required=True)
    p.add_argument("--min-frames", type=int, default=48000)
    p.add_argument("--from-frame", type=int, default=0, help="ignore captured frames before this one")
    p.set_defaults(fn=cmd_silence)

    p = sub.add_parser("sound-frames", help="at most --max-frames frames with sound")
    p.add_argument("--captured", required=True)
    p.add_argument("--max-frames", type=int, required=True)
    p.add_argument("--min-frames", type=int, default=48000)
    p.set_defaults(fn=cmd_sound_frames)

    p = sub.add_parser("lag", help="channel 1 is an exact copy of channel 0 at lag 0")
    p.add_argument("--captured", required=True)
    p.add_argument("--settle", type=float, default=0.5, help="seconds ignored after channel 1's onset")
    p.add_argument("--frames", type=int, default=24000, help="frames that must match")
    p.set_defaults(fn=cmd_lag)

    p = sub.add_parser("click", help="a mute fades within the step bound, then exact zeros")
    p.add_argument("--captured", required=True)
    p.add_argument("--freq", type=float, required=True)
    p.add_argument("--amplitude", type=float, required=True, help="tone amplitude before the mute")
    p.add_argument("--ramp-ms", type=float, default=10)
    p.add_argument("--max-ratio", type=float, default=2)
    p.add_argument("--shape-tol", type=float, default=0.05,
                   help="largest sample deviation from a linear fade of the tone, in amplitudes")
    p.add_argument("--min-zero-frames", type=int, default=24000)
    p.add_argument("--min-full-ms", type=float, default=500,
                   help="the tone is at full level this long before the fade")
    p.add_argument("--channels", type=int, default=2)
    p.add_argument("--command-frame", type=int,
                   help="the frames recorded just before the command: the fade must start after them")
    p.add_argument("--command-slack-ms", type=float, default=20)
    p.add_argument("--command-max-ms", type=float,
                   help="with --command-frame: the fade starts at most this long after that frame")
    p.set_defaults(fn=cmd_click)

    p = sub.add_parser("zero-runs", help="no run of all-zero frames after the onset")
    p.add_argument("--captured", required=True)
    p.add_argument("--max-run", type=int, default=1)
    p.set_defaults(fn=cmd_zero_runs)

    p = sub.add_parser("stats", help="frames, peak, rms, onset, non-finite count")
    p.add_argument("--captured", required=True)
    p.set_defaults(fn=cmd_stats)

    p = sub.add_parser("steady", help="a tone goes on without a gap or a jump")
    p.add_argument("--captured", required=True)
    p.add_argument("--freq", type=float, required=True)
    p.add_argument("--amplitude", type=float, required=True)
    p.add_argument("--min-seconds", type=float, required=True)
    p.add_argument("--stalls", help="what rt-late printed meanwhile")
    p.add_argument("--clock", nargs=2, metavar=("FRAME", "TIME"), help="what record_clock printed")
    p.set_defaults(fn=cmd_steady)

    p = sub.add_parser("smooth", help="a changing low tone has no sharp corner")
    p.add_argument("--captured", required=True)
    p.add_argument("--freq", type=float, required=True)
    p.add_argument("--amplitude", type=float, required=True, help="the highest the tone gets")
    p.add_argument("--max", type=float, required=True)
    p.add_argument("--min-seconds", type=float, default=1.0)
    p.set_defaults(fn=cmd_smooth)

    p = sub.add_parser("eq-gain", help="a tone's amplitude through RBJ cookbook filters")
    p.add_argument("--amplitude", type=float, required=True)
    p.add_argument("--at", type=float, required=True)
    p.add_argument("--rate", type=int, required=True)
    p.add_argument("--filter", action="append", required=True, help="low|bell|high|cut:FREQ:GAIN:Q")
    p.set_defaults(fn=cmd_eq_gain)

    p = sub.add_parser("mutate", help="copy a WAV with one sample replaced (negative controls)")
    p.add_argument("--captured", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--frame", type=int, required=True)
    p.add_argument("--frames", type=int, default=1)
    p.add_argument("--channel", type=int, default=0)
    p.add_argument("--all-channels", action="store_true")
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--value", help="float, also 'nan' or 'inf'")
    g.add_argument("--gain", type=float, help="multiply the samples")
    g.add_argument("--skip", action="store_true", help="remove the frames (a skipped buffer)")
    g.add_argument("--add-tone", help="FREQ=AMPLITUDE mixed into the frames (another signal)")
    p.set_defaults(fn=cmd_mutate)

    for name, fn, helptext in (("nodes", cmd_nodes, "list nodes matching --prop key=value"),
                               ("links", cmd_links, "list links, optionally --to/--from a node name"),
                               ("owned-names", cmd_owned_names, "the daemon's nodes all have Mixyard names"),
                               ("assert-no-owned", cmd_assert_no_owned, "no Mixyard-owned objects or links remain"),
                               ("assert-not-linked", cmd_assert_not_linked, "no owned node links into NODE"),
                               ("defaults", cmd_defaults, "default sink/source are not owned (and as expected)"),
                               ("controls", cmd_controls, "NODE's volume and mute (Props), as expected")):
        p = sub.add_parser(name, help=helptext)
        p.add_argument("--dump", help="read this pw-dump JSON instead of the live session")
        p.set_defaults(fn=fn)
        if name == "nodes":
            p.add_argument("--prop", action="append", default=[])
            p.add_argument("--expect-count", type=int)
        if name == "links":
            p.add_argument("--to")
            p.add_argument("--from", dest="source")
            p.add_argument("--from-owned", action="store_true", help="only links from Mixyard-owned nodes")
            p.add_argument("--expect-count", type=int)
            p.add_argument("--min-count", type=int)
        if name == "assert-no-owned":
            p.add_argument("--wait", type=float, default=0)
        if name == "assert-not-linked":
            p.add_argument("node")
        if name == "controls":
            p.add_argument("node")
            p.add_argument("--expect-volume", type=float)
            p.add_argument("--expect-mute", choices=("true", "false"))
        if name == "defaults":
            p.add_argument("--expect-sink")
            p.add_argument("--expect-source")

    p = sub.add_parser("node-names", help="sorted node names of the live session (fails if empty)")
    p.set_defaults(fn=cmd_node_names)

    p = sub.add_parser("dump", help="the live pw-dump, retried and validated")
    p.set_defaults(fn=cmd_dump)

    p = sub.add_parser("app-identity", help="NODE's application.name and its client's process binary")
    p.add_argument("node")
    p.add_argument("--name", required=True)
    p.add_argument("--binary", required=True)
    p.set_defaults(fn=cmd_app_identity)

    p = sub.add_parser("metadata", help="record (--save) or compare (--expect) the default metadata")
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--save")
    g.add_argument("--expect")
    p.set_defaults(fn=cmd_metadata)

    p = sub.add_parser("metadata-changes", help="a pw-metadata -m log shows only effective-default changes")
    p.add_argument("log")
    p.add_argument("--baseline", required=True)
    p.add_argument("--window-dump", required=True, help="pw-dump taken while no other sink existed")
    p.add_argument("--window-start", type=int, required=True,
                   help="size of the log in bytes just before the other sinks were removed")
    p.add_argument("--window-end", type=int, required=True,
                   help="size of the log in bytes when the other sinks started to come back")
    p.set_defaults(fn=cmd_metadata_changes)

    p = sub.add_parser("metadata-writes", help="a client's PipeWire protocol log shows no metadata write")
    p.add_argument("log")
    p.add_argument("--expect-key", help="instead, exactly one write, of this key (positive control)")
    p.set_defaults(fn=cmd_metadata_writes)

    p = sub.add_parser("link", help="link SOURCE outputs (or --monitor ports) to TARGET inputs by channel")
    p.add_argument("source")
    p.add_argument("target")
    p.add_argument("--monitor", action="store_true")
    p.add_argument("--by-order", action="store_true", help="pair ports in id order, ignoring audio.channel")
    p.add_argument("--src-port", help="only this output port (port.name), e.g. output_FL")
    p.add_argument("--dst-port", help="only this input port (port.name), e.g. playback_FL")
    p.add_argument("--timeout", type=float, default=10)
    p.set_defaults(fn=cmd_link)

    p = sub.add_parser("unlink", help="destroy every link from SOURCE to TARGET")
    p.add_argument("source")
    p.add_argument("target")
    p.add_argument("--allow-none", action="store_true", help="pass even if no link existed")
    p.set_defaults(fn=cmd_unlink)

    p = sub.add_parser("wait-node", help="wait until a node with this node.name exists")
    p.add_argument("name")
    p.add_argument("--timeout", type=float, default=10)
    p.set_defaults(fn=cmd_wait_node)

    p = sub.add_parser("wait-ready", help="wait for WirePlumber and the default metadata")
    p.add_argument("--timeout", type=float, default=20)
    p.set_defaults(fn=cmd_wait_ready)

    p = sub.add_parser("versions", help="server, libpipewire and wireplumber versions")
    p.set_defaults(fn=cmd_versions)

    p = sub.add_parser("sample", help="one xrun + RSS sample")
    p.add_argument("--pid", action="append", default=[], help="name=pid")
    p.set_defaults(fn=cmd_sample)

    p = sub.add_parser("sample-loop", help="append samples to --out every --interval s until killed")
    p.add_argument("--out", required=True)
    p.add_argument("--interval", type=float, default=10)
    p.add_argument("--pid", action="append", default=[], help="name=pid")
    p.set_defaults(fn=cmd_sample_loop)

    p = sub.add_parser("soak-check", help="bounded xruns and RSS growth in a sample file")
    p.add_argument("samples")
    p.add_argument("--warmup", type=float, default=30)
    p.add_argument("--min-duration", type=float, default=0)
    p.add_argument("--max-xruns", type=int, default=0)
    p.add_argument("--max-rss-growth-kib", type=int, default=8192)
    p.set_defaults(fn=cmd_soak_check)

    p = sub.add_parser("now", help="CLOCK_MONOTONIC in ns (the rt-audit clock)")
    p.set_defaults(fn=cmd_now)

    p = sub.add_parser("rt-audit", help="no allocation, lock wait, wake or sleep on a PipeWire data thread")
    p.add_argument("log", help="the file rt-audit.so wrote (MIXYARD_RT_AUDIT_LOG)")
    p.add_argument("--since", type=int, default=0, help="CLOCK_MONOTONIC ns; earlier events are ignored")
    p.add_argument("--until", type=int, default=2**63, help="CLOCK_MONOTONIC ns; later events are ignored")
    p.add_argument("--min-alive", type=int, default=1,
                   help="data-thread reports (one per second per thread) required inside the window")
    p.add_argument("--maps", help="/proc/PID/maps of the audited process, to name the code in a backtrace")
    p.add_argument("--pid", type=int, help="the audited process: the only one the log may come from")
    p.add_argument("--expect", action="append", default=[],
                   help="KIND[=MIN]: a positive control; these events must be there (and pass the check)")
    p.set_defaults(fn=cmd_rt_audit)

    p = sub.add_parser("ulid", help="print a new ULID")
    p.set_defaults(fn=cmd_ulid)

    p = sub.add_parser("hammer", help="parameter edits back to back through the daemon's HTTP API")
    p.add_argument("--port", type=int, default=6498)
    p.add_argument("--seconds", type=float, required=True)
    p.add_argument("--batch", type=int, default=1000, help="values per SetFilterValues request")
    p.add_argument("--clients", type=int, default=1, help="connections sending at the same time")
    p.add_argument("--set", action="append", default=[],
                   help='FILTER_ULID:PROPERTY_ID=VALUE_JSON, e.g. 01J...:1={"Float32": -6.0}')
    p.add_argument("--batch-body", action="append", default=[],
                   help='FILTER_ULID=JSON list of {"id", "value"}: one SetFilterValues batch per round')
    p.add_argument("--min-rate", type=float, default=0, help="values applied in every whole second, at least")
    p.add_argument("--min-filter-requests", type=int, default=0,
                   help="replies for every filter in every whole second, at least")
    p.add_argument("--max-overrun", type=float,
                   help="seconds the last reply may come after the deadline (default: any)")
    p.set_defaults(fn=cmd_hammer)

    p = sub.add_parser("ws-switch", help="arm, disarm, grant and revoke over one API WebSocket")
    p.add_argument("switch", nargs="+", metavar="NAME=on|off")
    p.add_argument("--gap", type=float, default=0.5)
    p.add_argument("--timeout", type=float, default=15)
    p.add_argument("--port", type=int, default=6498)
    p.set_defaults(fn=cmd_ws_switch)

    p = sub.add_parser("meter-ws", help="meter events for a node from the meter WebSocket")
    p.add_argument("--port", type=int, default=6498)
    p.add_argument("--seconds", type=float, default=3)
    p.add_argument("--id", required=True, help="the node's ULID")
    p.add_argument("--min-percent", type=int, default=1)
    p.add_argument("--max-percent", type=int, default=255)
    p.add_argument("--min-rate", type=float, default=5, help="events per second (the daemon sends 10)")
    p.add_argument("--min-per-second", type=int, default=5,
                   help="readings of the node in every whole second (the daemon sends 10)")
    p.add_argument("--log", help="write every reading of the node, timed, to this file")
    p.add_argument("--max-first-ms", type=int, default=2000)
    p.set_defaults(fn=cmd_meter_ws)

    p = sub.add_parser("probe-bound", help="a filter's cycles during a hammer's edits, at least")
    p.add_argument("--hammer", required=True, help="the hammer's JSON output")
    p.add_argument("--cycles", type=int, required=True)
    p.add_argument("--from-ns", type=int, required=True, help="before the filter was added")
    p.add_argument("--until-ns", type=int, required=True, help="after its callback stopped")
    p.add_argument("--rate", type=int, required=True)
    p.add_argument("--quantum", type=int, default=64)
    p.add_argument("--fraction", default="3/4")
    p.set_defaults(fn=cmd_probe_bound)

    p = sub.add_parser("meter-steps", help="stretches of a meter-ws --log within their bands")
    p.add_argument("--log", required=True)
    p.add_argument("--step", action="append", required=True, help="START_NS:END_NS:MIN:MAX (repeatable)")
    p.add_argument("--min-per-second", type=int, default=5)
    p.set_defaults(fn=cmd_meter_steps)

    args = ap.parse_args()
    try:
        return args.fn(args)
    except Exception as e:  # any crash is an error (2), never a failed check (1)
        print(json.dumps({"check": args.cmd, "ok": False, "error": f"{type(e).__name__}: {e}"}))
        return 2


if __name__ == "__main__":
    sys.exit(main())
