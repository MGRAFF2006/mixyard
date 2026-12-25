"""Stands between a `mixyard` and the daemon's socket, as a second program that is always faster.

rival.py DAEMON_SOCKET SOCKET STRIP undo|leave: passes every message on. Right before the first
`PipewireAt` it changes the colour of STRIP. With `undo` it also sets the first send gain that a
`PipewireAt` changed to -3 dB, before `mixyard` hears that its command ran."""
import json
import os
import socket
import sys

daemon_path, path, strip, mode = sys.argv[1:]


def read(connection):
    size = connection.recv(4, socket.MSG_WAITALL)
    if len(size) < 4:
        return None
    return connection.recv(int.from_bytes(size, "big"), socket.MSG_WAITALL)


def ask(connection, message):
    connection.sendall(len(message).to_bytes(4, "big") + message)
    while (answer := read(connection)) is not None and answer.startswith(b'{"Patch"'):
        pass  # the daemon sends its changes at any time; `mixyard` does not need them
    return answer


def change(command):
    with socket.socket(socket.AF_UNIX) as own:
        own.connect(daemon_path)
        answer = json.loads(ask(own, json.dumps({"Pipewire": command}).encode()))
    print(command, answer, flush=True)
    assert "Err" not in answer.get("Pipewire", {"Err": answer}), answer


todo = {"overtake", "undo"} if mode == "undo" else {"overtake"}
os.umask(0o177)
listener = socket.socket(socket.AF_UNIX)
listener.bind(path + ".new")
listener.listen()
os.rename(path + ".new", path)  # whoever sees it can connect
while True:
    client, _ = listener.accept()
    with client, socket.socket(socket.AF_UNIX) as daemon:
        daemon.connect(daemon_path)
        while (message := read(client)) is not None:
            request = json.loads(message)
            command = request["PipewireAt"][1] if "PipewireAt" in request else None
            if command and "overtake" in todo:
                todo.remove("overtake")
                change({"SetNodeColour": [strip, {"red": 1, "green": len(mode), "blue": os.getpid() % 256}]})
            answer = ask(daemon, message)
            if command and "undo" in todo and "SetSendGain" in command and "PipewireAt" in json.loads(answer):
                todo.remove("undo")
                change({"SetSendGain": [*command["SetSendGain"][:2], -3.0]})
            client.sendall(len(answer).to_bytes(4, "big") + answer)
