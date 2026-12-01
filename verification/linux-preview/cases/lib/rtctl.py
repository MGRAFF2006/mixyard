"""Small checks for runtime cases (standard library only).

  rtctl.py wait-applied INSTANCE [--revision R] [--timeout S]
      polls `status` until backendAvailable and appliedRevision == desiredRevision
      (and == R if given); prints the status result; 0 ok, 1 timeout.
  rtctl.py endpoint INSTANCE KEY
      prints the audio-status endpoint KEY as one JSON line; 1 if absent.
  rtctl.py order TRACE_DIR
      prints the runtime -> worker ops and worker replies in time order.
  rtctl.py links-before-apply TRACE_DIR --since-apply N --playbacks-without KEY
      the `links` op that drops KEY from playbacks was replied to before the
      first `apply` sent after the first N applies; prints the evidence.
  rtctl.py plan TRACE_DIR [--index N]
      prints the PLAN of the N-th (default 1st) apply the runtime sent.
  rtctl.py plan-diff A.json B.json [--ignore limits,descriptions]
      compares two apply lines' PLANs after filling serde default fields into
      host.config/inventory (and dropping ignored parts); prints the differing
      paths; 0 equal, 1 different.
"""
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def ipc(instance, command, args=None):
    argv = [sys.executable, "-I", os.path.join(HERE, "ipc.py"), instance, command]
    if args is not None:
        argv.append(json.dumps(args))
    out = subprocess.run(argv, capture_output=True, text=True, check=False).stdout
    return json.loads(out)


def opt(argv, name, default=None, conv=str):
    if name in argv:
        i = argv.index(name)
        return conv(argv[i + 1])
    return default


def wait_applied(argv):
    instance = argv[0]
    revision = opt(argv, "--revision", None, int)
    deadline = time.monotonic() + opt(argv, "--timeout", 10.0, float)
    status = None
    while time.monotonic() < deadline:
        status = ipc(instance, "status").get("result", {})
        if (status.get("backendAvailable") is True and status.get("appliedRevision") is not None
                and status.get("appliedRevision") == status.get("desiredRevision")
                and (revision is None or status.get("appliedRevision") == revision)):
            print(json.dumps(status, separators=(",", ":")))
            return 0
        time.sleep(0.05)
    print(json.dumps({"timeout": True, "status": status}, separators=(",", ":")))
    return 1


def endpoint(argv):
    instance, key = argv[0], argv[1]
    reply = ipc(instance, "audio-status")
    for e in reply.get("result", {}).get("endpoints", []):
        if e.get("key") == key:
            print(json.dumps(e, separators=(",", ":")))
            return 0
    print(json.dumps({"missing": key, "reply": reply}, separators=(",", ":")))
    return 1


def read_trace(directory):
    events = []
    for name, side in (("to-worker.log", "send"), ("from-worker.log", "recv")):
        path = os.path.join(directory, name)
        if not os.path.exists(path):
            continue
        with open(path, encoding="utf-8") as f:
            for raw in f:
                entry = json.loads(raw)
                events.append((entry["t"], side, entry["line"]))
    events.sort(key=lambda e: e[0])
    return events


def summary(side, line):
    if not isinstance(line, dict):
        return "%s %s" % (side, line)
    if side == "send":
        op = line.get("op")
        extra = ""
        if op == "links":
            extra = " captures=%s playbacks=%s" % ([c["key"] for c in line.get("captures", [])],
                                                   [p["key"] + "->" + p["nodeName"] for p in line.get("playbacks", [])])
        elif op in ("apply", "control"):
            extra = " revision=%s" % line.get("revision")
        return "send %s id=%s%s" % (op, line.get("id"), extra)
    if "reply" in line:
        return "recv reply id=%s ok=%s%s" % (line["reply"], line.get("ok"),
                                              "" if line.get("ok") else " code=%s" % line.get("code"))
    return "recv event %s" % json.dumps(line, separators=(",", ":"))


def order(argv):
    t0 = None
    for t, side, line in read_trace(argv[0]):
        t0 = t if t0 is None else t0
        print("%9.3f ms  %s" % ((t - t0) / 1e6, summary(side, line)))
    return 0


def links_before_apply(argv):
    directory = argv[0]
    skip = opt(argv, "--since-apply", 0, int)
    key = opt(argv, "--playbacks-without")
    events = read_trace(directory)
    applies = [(t, l) for t, s, l in events if s == "send" and isinstance(l, dict) and l.get("op") == "apply"]
    if len(applies) <= skip:
        print(json.dumps({"ok": False, "reason": "no apply after the first %d" % skip}))
        return 1
    t_apply, apply = applies[skip]
    t_prev = applies[skip - 1][0] if skip else 0
    # The last links op sent between the previous apply and this one.
    links = [(t, l) for t, s, l in events if s == "send" and isinstance(l, dict) and l.get("op") == "links"
             and t_prev < t < t_apply]
    if not links:
        print(json.dumps({"ok": False, "reason": "no links op before apply id %s" % apply.get("id")}))
        return 1
    t_links, op = links[-1]
    if any(p["key"] == key for p in op.get("playbacks", [])):
        print(json.dumps({"ok": False, "reason": "last links before the apply still plays %s" % key, "links": op}))
        return 1
    replies = [t for t, s, l in events if s == "recv" and isinstance(l, dict) and l.get("reply") == op["id"]]
    if not replies or replies[0] > t_apply:
        print(json.dumps({"ok": False, "reason": "links reply did not arrive before the apply was sent",
                          "linksId": op["id"], "applyId": apply.get("id")}))
        return 1
    print(json.dumps({"ok": True, "linksId": op["id"], "applyId": apply.get("id"),
                      "linksSentMsBeforeApply": round((t_apply - t_links) / 1e6, 3),
                      "linksRepliedMsBeforeApply": round((t_apply - replies[0]) / 1e6, 3)}))
    return 0


def plan(argv):
    index = opt(argv, "--index", 1, int)
    applies = [l for t, s, l in read_trace(argv[0])
               if s == "send" and isinstance(l, dict) and l.get("op") == "apply"]
    if len(applies) < index:
        print(json.dumps({"error": "only %d applies" % len(applies)}))
        return 1
    print(json.dumps(applies[index - 1], separators=(",", ":")))
    return 0


def diff(a, b, path, out):
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k not in a:
                out.append({"path": path + "/" + k, "only": "B", "value": b[k]})
            elif k not in b:
                out.append({"path": path + "/" + k, "only": "A", "value": a[k]})
            else:
                diff(a[k], b[k], path + "/" + k, out)
    elif isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            out.append({"path": path, "lenA": len(a), "lenB": len(b), "A": a, "B": b})
            return
        for i, (x, y) in enumerate(zip(a, b)):
            diff(x, y, "%s/%d" % (path, i), out)
    elif a != b or type(a) is not type(b) and not (isinstance(a, (int, float)) and isinstance(b, (int, float))):
        out.append({"path": path, "A": a, "B": b})


# Fields serde writes with their default values; W1's scenario leaves them out.
CONFIG_DEFAULTS = {
    "config": {"mediaControls": []},
    "mixes": {"excludeGroups": [], "master": {"gain": 1.0, "mute": False}},
    "sends": {"mute": False},
    "outputs": {"mute": False, "allowMicMonitor": False},
    "inventory": {"mediaSessions": [],
                  "limits": {"maxExportedMixes": None, "maxOutputRoutes": None, "maxVirtualInputs": None}},
}


def normalize(plan, ignore):
    plan = json.loads(json.dumps(plan))
    host = plan.get("host", {})
    config = host.get("config", {})
    for k, v in CONFIG_DEFAULTS["config"].items():
        config.setdefault(k, v)
    for part in ("mixes", "sends", "outputs"):
        for entry in config.get(part, []):
            for k, v in CONFIG_DEFAULTS[part].items():
                entry.setdefault(k, v)
    for k, v in CONFIG_DEFAULTS["inventory"].items():
        host.get("inventory", {}).setdefault(k, v)
    if "limits" in ignore:
        host.pop("limits", None)
    if "descriptions" in ignore:
        for part in ("virtualSinks", "virtualMics"):
            for entry in plan.get(part, []):
                entry.pop("description", None)
    return plan


def plan_diff(argv):
    ignore = set(filter(None, (opt(argv, "--ignore", "") or "").split(",")))
    with open(argv[0], encoding="utf-8") as f:
        a = json.load(f)
    with open(argv[1], encoding="utf-8") as f:
        b = json.load(f)
    out = []
    diff(normalize(a.get("plan"), ignore), normalize(b.get("plan"), ignore), "/plan", out)
    for d in out:
        print(json.dumps(d, separators=(",", ":")))
    print(json.dumps({"equal": not out, "differences": len(out)}))
    return 0 if not out else 1


COMMANDS = {"wait-applied": wait_applied, "endpoint": endpoint, "order": order,
            "links-before-apply": links_before_apply, "plan": plan, "plan-diff": plan_diff}

if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] not in COMMANDS:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    sys.exit(COMMANDS[sys.argv[1]](sys.argv[2:]))
