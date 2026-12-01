"""Writes the spike's input WAVs (Float32, 48 kHz, stereo).

a.wav: L is a sample-index ramp, exact in Float32: ((i % 32768) - 16384) / 32768.
       R is constant 0.25. The ramp makes stale, repeated, shifted or foreign
       buffers visible as wrong values or discontinuities.
b.wav: constant L=0.2, R=-0.4 (b and a start at independent times, so b must be DC).
"""
import struct
import sys

RATE = 48000
PERIOD = 32768


def wav(path, frames):
    data = b"".join(struct.pack("<ff", l, r) for l, r in frames)
    fmt = struct.pack("<HHIIHH", 3, 2, RATE, RATE * 8, 8, 32)
    fact = struct.pack("<I", len(data) // 8)
    body = b"WAVE" + b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"fact" + struct.pack("<I", 4) + fact
    body += b"data" + struct.pack("<I", len(data)) + data
    with open(path, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", len(body)) + body)


def main():
    out, seconds = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 20
    n = seconds * RATE
    wav(out + "/a.wav", ((((i % PERIOD) - PERIOD // 2) / PERIOD, 0.25) for i in range(n)))
    wav(out + "/b.wav", ((0.2, -0.4) for _ in range(n)))


if __name__ == "__main__":
    main()
