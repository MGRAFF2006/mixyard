"""Relays stdin to stdout line by line and appends each line to LOG as
`{"t": <CLOCK_MONOTONIC ns>, "line": <the JSON line>}`. Used by the traced
worker wrapper so cases can check the order of protocol lines in both
directions (standard library only).

  trace.py LOG
"""
import json
import sys
import time

with open(sys.argv[1], "a", encoding="utf-8") as log:
    for raw in sys.stdin.buffer:
        try:
            sys.stdout.buffer.write(raw)
            sys.stdout.buffer.flush()
        except BrokenPipeError:
            break
        t = time.monotonic_ns()
        text = raw.decode("utf-8", errors="replace").rstrip("\n")
        try:
            line = json.loads(text)
        except ValueError:
            line = text
        log.write(json.dumps({"t": t, "line": line}, separators=(",", ":")) + "\n")
        log.flush()
