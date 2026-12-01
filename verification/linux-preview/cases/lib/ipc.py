"""Minimal mixyard-runtime IPC client for runtime cases (standard library only).

  ipc.py INSTANCE COMMAND [ARGS_JSON] [--expect-error CODE]

Sends one request line on /tmp/mixyard-<uid>-<INSTANCE>/runtime.sock and
prints the reply line with the round trip added as "elapsedMs". Exits 0 for
a result (or, with --expect-error, for exactly that error code), 1 for any
other reply and 2 on a transport failure. W6 replaces this with the real CLI.
"""
import json
import os
import socket
import sys
import time


def main():
    argv = sys.argv[1:]
    expect = None
    if "--expect-error" in argv:
        i = argv.index("--expect-error")
        expect = argv[i + 1]
        del argv[i:i + 2]
    if len(argv) not in (2, 3):
        print(__doc__, file=sys.stderr)
        return 2
    instance, command = argv[0], argv[1]
    request = {"ipcVersion": 1, "requestId": "case", "command": command}
    if len(argv) == 3:
        request["args"] = json.loads(argv[2])
    path = "/tmp/mixyard-%d-%s/runtime.sock" % (os.geteuid(), instance)
    start = time.monotonic()
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(10)
            s.connect(path)
            s.sendall(json.dumps(request, separators=(",", ":")).encode() + b"\n")
            data = b""
            while not data.endswith(b"\n"):
                chunk = s.recv(65536)
                if not chunk:
                    break
                data += chunk
    except OSError as e:
        print(json.dumps({"transportError": str(e), "command": command}))
        return 2
    elapsed = round((time.monotonic() - start) * 1000)
    try:
        reply = json.loads(data)
    except ValueError:
        print(json.dumps({"badReply": data.decode(errors="replace"), "command": command}))
        return 2
    reply["elapsedMs"] = elapsed
    print(json.dumps(reply, separators=(",", ":")))
    if expect is not None:
        return 0 if reply.get("error", {}).get("code") == expect else 1
    return 0 if "result" in reply else 1


sys.exit(main())
