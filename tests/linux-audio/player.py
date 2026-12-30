#!/usr/bin/env python3
"""A media player for the audio suite: MPRIS on the session bus, sound from a child process.

  player.py BUS_NAME IDENTITY LOG COMMAND...

It plays from the start by running COMMAND, as a browser plays from a process of its own. Pause ends
that process and Play starts it again. Every request it gets is a line in LOG, except those of the
suite itself (`player.py --ask BUS_NAME METHOD`), which ends "by hand". The standard library has no
D-Bus, so the few messages needed are written out here.
"""
import os
import signal
import socket
import struct
import subprocess
import sys

CALL, REPLY, ERROR, SIGNAL = 1, 2, 3, 4
PLAYER = "org.mpris.MediaPlayer2.Player"
PATH = "/org/mpris/MediaPlayer2"
BUS = ("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus")


class Writer:
    def __init__(self):
        self.data = b""

    def pad(self, size):
        self.data += b"\0" * (-len(self.data) % size)

    def number(self, value):
        self.pad(4)
        self.data += struct.pack("<I", value)

    def text(self, value):
        self.number(len(value.encode()))
        self.data += value.encode() + b"\0"

    def signature(self, value):
        self.data += bytes([len(value)]) + value.encode() + b"\0"

    def array(self, items, write):
        """Of structs or dictionary entries, which start at multiples of eight."""
        self.number(0)
        at = len(self.data)
        self.pad(8)
        start = len(self.data)
        for item in items:
            self.pad(8)
            write(item)
        self.data = self.data[: at - 4] + struct.pack("<I", len(self.data) - start) + self.data[at:]

    def properties(self, values):
        def entry(item):
            self.text(item[0])
            if isinstance(item[1], bool):
                self.signature("b")
                self.number(int(item[1]))
            else:
                self.signature("s")
                self.text(item[1])

        self.array(values.items(), entry)


class Reader:
    def __init__(self, data):
        self.data, self.at = data, 0

    def pad(self, size):
        self.at += -self.at % size

    def number(self):
        self.pad(4)
        self.at += 4
        return struct.unpack_from("<I", self.data, self.at - 4)[0]

    def text(self):
        size = self.number()
        self.at += size + 1
        return self.data[self.at - size - 1 : self.at - 1].decode()

    def signature(self):
        size = self.data[self.at]
        self.at += size + 2
        return self.data[self.at - size - 1 : self.at - 1].decode()


class Connection:
    def __init__(self):
        path = os.environ["DBUS_SESSION_BUS_ADDRESS"].split("path=")[1].split(",")[0]
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(path)
        self.socket.sendall(b"\0AUTH EXTERNAL " + str(os.getuid()).encode().hex().encode() + b"\r\n")
        assert self.socket.recv(200).startswith(b"OK")
        self.socket.sendall(b"BEGIN\r\n")
        self.serial = 0
        self.call(*BUS, "Hello")

    def send(self, kind, fields, signature="", body=b""):
        """`fields`: header field number to value; 5 is the serial a reply is for."""
        self.serial += 1
        out = Writer()
        out.data = struct.pack("<cBBBII", b"l", kind, 0, 1, len(body), self.serial)

        def field(item):
            code, value = item
            out.data += bytes([code])
            out.signature({1: "o", 5: "u", 8: "g"}.get(code, "s"))
            {5: out.number, 8: out.signature}.get(code, out.text)(value)

        out.array((fields | ({8: signature} if signature else {})).items(), field)
        out.pad(8)
        self.socket.sendall(out.data + body)
        return self.serial

    def exactly(self, size):
        data = b""
        while len(data) < size:
            more = self.socket.recv(size - len(data))
            if not more:
                sys.exit(0)
            data += more
        return data

    def receive(self):
        """The kind, serial, header fields and body of the next message."""
        head = self.exactly(16)
        _, kind, _, _, size, serial, fields = struct.unpack("<cBBBIII", head)
        rest = self.exactly(fields + -fields % 8)
        reader, found = Reader(head + rest), {}
        reader.at = 16
        while reader.at < 16 + fields:
            reader.pad(8)
            code = reader.data[reader.at]
            reader.at += 1
            signature = reader.signature()
            read = {"u": reader.number, "g": reader.signature}.get(signature, reader.text)
            found[code] = read()
        return kind, serial, found, Reader(self.exactly(size))

    def call(self, name, path, interface, method, signature="", body=b""):
        asked = self.send(CALL, {1: path, 2: interface, 3: method, 6: name}, signature, body)
        while True:
            kind, _, fields, _ = self.receive()
            if kind in (REPLY, ERROR) and fields.get(5) == asked:
                assert kind == REPLY, fields
                return


def main():
    bus = Connection()
    if sys.argv[1] == "--ask":
        # Marked, so that the player does not take it for a request of Mixyard's.
        body = Writer()
        body.text("by hand")
        bus.call(sys.argv[2], PATH, PLAYER, sys.argv[3], "s", body.data)
        return
    name, identity, log, *command = sys.argv[1:]
    child = None

    def play(on):
        nonlocal child
        if on and child is None:
            child = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        elif not on and child is not None:
            child.terminate()
            child.wait()
            child = None

    def leave(*_):
        play(False)
        sys.exit(0)

    signal.signal(signal.SIGTERM, leave)

    def state():
        return {"PlaybackStatus": "Playing" if child else "Paused"}

    play(True)
    body = Writer()
    body.text(name)
    body.number(4)
    bus.call(*BUS, "RequestName", "su", body.data)
    while True:
        kind, serial, fields, body = bus.receive()
        if kind != CALL:
            continue
        method = fields[3]
        answer = {5: serial, 6: fields[7]}
        if method == "GetAll":
            out = Writer()
            player = body.text() == PLAYER
            out.properties(state() | {"CanGoNext": True} if player else {"Identity": identity})
            bus.send(REPLY, answer, "a{sv}", out.data)
            continue
        by_hand = fields.get(8) == "s"
        with open(log, "a") as file:
            file.write(method + (" by hand" if by_hand else "") + "\n")
        before = state()
        if method in ("Play", "Pause"):
            play(method == "Play")
        bus.send(REPLY, answer)
        if state() != before:
            out = Writer()
            out.text(PLAYER)
            out.properties(state())
            out.number(0)
            changed = {1: PATH, 2: "org.freedesktop.DBus.Properties", 3: "PropertiesChanged"}
            bus.send(SIGNAL, changed, "sa{sv}as", out.data)


main()
