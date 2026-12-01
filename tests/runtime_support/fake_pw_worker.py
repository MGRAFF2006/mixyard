#!/usr/bin/env python3
"""Fake mixyard-pw-worker speaking worker protocol v1 (docs/linux-preview.md).

Never touches PipeWire. It logs every received line to $FAKE_PW_LOG and behaves
per comma-separated $FAKE_PW_MODE flags:
  fatal=CODE            emit a fatal event at startup and exit 1
  control-unsupported   reply {ok:false, code:"unsupported"} to control
  crash-once-on-apply=N exit 3 on the Nth apply, once per $FAKE_PW_LOG
  reject-apply          reply {ok:false, code:"engine-rejected"} to every apply
  mute-after-apply=N    stop replying to anything after the Nth apply
  crash-once-on-links=N exit 3 on the Nth links op, once per $FAKE_PW_LOG
  ignore-links-after=N  never reply to links ops after the Nth one
  ignore-stop           never reply to stop and keep running
"""
import json
import os
import sys

log_path = os.environ["FAKE_PW_LOG"]
flags = {}
for flag in filter(None, os.environ.get("FAKE_PW_MODE", "").split(",")):
    name, _, value = flag.partition("=")
    flags[name] = value


def send(message):
    sys.stdout.write(json.dumps(message, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def log(line):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(line + "\n")


if sys.argv[1:2] != ["--instance"] or len(sys.argv) != 3:
    sys.exit(2)
if "fatal" in flags:
    send({"event": "fatal", "code": flags["fatal"], "message": "fake fatal"})
    sys.exit(1)
send({"event": "ready", "protocol": 1, "libpipewire": "1.0.5", "server": "1.0.5",
      "rate": 48000, "quantum": 1024, "quantumLimit": 8192})

applies = 0
links = 0
frame = 0
plan = {}
silent = False
for raw in sys.stdin:
    raw = raw.rstrip("\n")
    log(raw)
    op = json.loads(raw)
    if silent:
        continue
    kind, ident = op["op"], op["id"]
    frame += 1024
    if kind == "apply":
        applies += 1
        crash_at = flags.get("crash-once-on-apply")
        marker = log_path + ".crashed"
        if crash_at and applies == int(crash_at) and not os.path.exists(marker):
            open(marker, "w").close()
            sys.exit(3)
        if "reject-apply" in flags:
            send({"reply": ident, "ok": False, "code": "engine-rejected", "message": "fake"})
            continue
        plan = op["plan"]
        send({"reply": ident, "ok": True, "revision": op["revision"], "frame": frame})
        if "mute-after-apply" in flags and applies >= int(flags["mute-after-apply"]):
            silent = True
    elif kind == "control":
        if "control-unsupported" in flags:
            send({"reply": ident, "ok": False, "code": "unsupported", "message": "no live control"})
        else:
            send({"reply": ident, "ok": True, "revision": op["revision"], "frame": frame})
    elif kind == "links":
        links += 1
        crash_at = flags.get("crash-once-on-links")
        marker = log_path + ".crashed"
        if crash_at and links == int(crash_at) and not os.path.exists(marker):
            open(marker, "w").close()
            sys.exit(3)
        if "ignore-links-after" in flags and links > int(flags["ignore-links-after"]):
            continue
        plan["captures"], plan["playbacks"] = op["captures"], op["playbacks"]
        send({"reply": ident, "ok": True})
    elif kind == "levels":
        keys = [m["key"] for m in plan.get("virtualMics", []) + plan.get("playbacks", [])]
        send({"reply": ident, "ok": True,
              "levels": [{"key": k, "peak": 0.5, "rms": 0.25} for k in keys]})
    elif kind == "stop":
        if "ignore-stop" in flags:
            continue
        send({"reply": ident, "ok": True})
        sys.exit(0)
    else:
        send({"reply": ident, "ok": False, "code": "unknown-op", "message": kind})
