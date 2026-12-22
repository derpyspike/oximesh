#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
"""Talks to a node's MeshCore app port (TCP 5000) the way the MeshCore apps
do, and prints what comes back. Standard library only.

    tools/meshcore_app_probe.py <node-ip> [port]
    tools/meshcore_app_probe.py <node-ip> --text <channel-index> "hola"

Frames: '<' + 16-bit little-endian length + frame to the node, '>' + length
+ frame back (upstream MeshCore SerialWifiInterface).
"""

import socket
import struct
import sys
import time

ERRORS = {1: "unsupported", 2: "not found", 3: "table full", 4: "bad state",
          5: "file I/O", 6: "illegal argument"}


def send(sock, frame):
    sock.sendall(b"<" + struct.pack("<H", len(frame)) + frame)


def recv(sock, timeout=5.0):
    sock.settimeout(timeout)
    header = b""
    while len(header) < 3:
        chunk = sock.recv(3 - len(header))
        if not chunk:
            raise EOFError("node closed the connection")
        header += chunk
    if header[0:1] != b">":
        raise ValueError(f"bad frame start {header!r}")
    (length,) = struct.unpack("<H", header[1:3])
    body = b""
    while len(body) < length:
        chunk = sock.recv(length - len(body))
        if not chunk:
            raise EOFError("node closed mid-frame")
        body += chunk
    return body


def cstr(raw):
    return raw.split(b"\0", 1)[0].decode("utf-8", "replace")


def show(frame):
    code = frame[0]
    if code == 0:
        return "OK"
    if code == 1:
        return f"ERR {frame[1]} ({ERRORS.get(frame[1], '?')})"
    if code == 13:
        pin = struct.unpack("<I", frame[4:8])[0]
        return (f"DEVICE_INFO ver_code={frame[1]} max_contacts={frame[2] * 2} "
                f"max_channels={frame[3]} ble_pin={pin} built='{cstr(frame[8:20])}' "
                f"maker='{cstr(frame[20:60])}' version='{cstr(frame[60:80])}' "
                f"repeat={frame[80]} path_hash_mode={frame[81]}")
    if code == 5:
        lat, lon = struct.unpack("<ii", frame[36:44])
        freq, bw = struct.unpack("<II", frame[48:56])
        return (f"SELF_INFO type={frame[1]} tx={frame[2]} dBm max={frame[3]} dBm "
                f"key={frame[4:36].hex()[:16]}... lat={lat / 1e6} lon={lon / 1e6} "
                f"freq={freq / 1000} MHz bw={bw / 1000} kHz SF{frame[56]} CR4/{frame[57]} "
                f"name='{frame[58:].decode('utf-8', 'replace')}'")
    if code == 2:
        return f"CONTACTS_START total={struct.unpack('<I', frame[1:5])[0]}"
    if code == 3:
        last_advert, lat, lon, lastmod = struct.unpack("<IiiI", frame[132:148])
        return (f"CONTACT '{cstr(frame[100:132])}' key={frame[1:33].hex()[:12]}... "
                f"type={frame[33]} path_len={frame[35]:#x} last_advert={last_advert} "
                f"lat={lat / 1e6} lon={lon / 1e6} lastmod={lastmod}")
    if code == 4:
        return f"END_OF_CONTACTS newest_lastmod={struct.unpack('<I', frame[1:5])[0]}"
    if code == 9:
        seconds = struct.unpack("<I", frame[1:5])[0]
        return f"CURR_TIME {seconds} ({time.strftime('%F %T', time.gmtime(seconds))} UTC)"
    if code == 10:
        return "NO_MORE_MESSAGES"
    if code == 12:
        mv, used, total = struct.unpack("<HII", frame[1:11])
        return f"BATT_AND_STORAGE {mv} mV, {used}/{total} kB"
    if code == 18:
        return f"CHANNEL_INFO #{frame[1]} '{cstr(frame[2:34])}' secret={frame[34:50].hex()}"
    if code == 16:
        ts = struct.unpack("<I", frame[12:16])[0]
        return (f"CONTACT_MSG from={frame[4:10].hex()} snr={struct.unpack('b', frame[1:2])[0] / 4} "
                f"path_len={frame[10]:#x} ts={ts} text='{frame[16:].decode('utf-8', 'replace')}'")
    if code == 17:
        ts = struct.unpack("<I", frame[7:11])[0]
        return (f"CHANNEL_MSG ch={frame[4]} snr={struct.unpack('b', frame[1:2])[0] / 4} "
                f"path_len={frame[5]:#x} ts={ts} text='{frame[11:].decode('utf-8', 'replace')}'")
    if code == 6:
        flood, ack, timeout = struct.unpack("<BII", frame[1:10])
        return f"SENT flood={flood} ack={ack:#010x} timeout={timeout} ms"
    if code == 0x83:
        return "PUSH msg waiting"
    if code == 0x82:
        ack, trip = struct.unpack("<II", frame[1:9])
        return f"PUSH send confirmed ack={ack:#010x} round_trip={trip} ms"
    if code in (0x80, 0x8A):
        return f"PUSH advert {frame[1:33].hex()[:12]}..."
    return f"code {code} ({len(frame)} bytes) {frame.hex()}"


def ask(sock, frame, label):
    send(sock, frame)
    answer = recv(sock)
    print(f"{label:>18}: {show(answer)}")
    return answer


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    host = sys.argv[1]
    port = 5000
    text = None
    args = sys.argv[2:]
    if args and args[0] != "--text":
        port = int(args.pop(0))
    if args and args[0] == "--text":
        text = (int(args[1]), args[2])

    with socket.create_connection((host, port), timeout=5) as sock:
        ask(sock, bytes([22, 3]), "DEVICE_QUERY")
        ask(sock, bytes([1]) + bytes(7) + b"probe", "APP_START")
        ask(sock, bytes([5]), "GET_DEVICE_TIME")
        ask(sock, bytes([20]), "GET_BATT_AND_STORAGE")
        for index in range(2):
            ask(sock, bytes([31, index]), f"GET_CHANNEL {index}")
        answer = ask(sock, bytes([4]), "GET_CONTACTS")
        while answer[0] != 4:
            answer = recv(sock)
            print(f"{'':>18}  {show(answer)}")
        while True:
            answer = ask(sock, bytes([10]), "SYNC_NEXT_MESSAGE")
            if answer[0] in (10, 1):
                break
        ask(sock, bytes([26]) + bytes(40), "SEND_LOGIN")  # not done yet: ERR 1
        if text:
            channel, body = text
            frame = bytes([3, 0, channel]) + struct.pack("<I", int(time.time())) + body.encode()
            ask(sock, frame, "SEND_CHANNEL_TXT")
        print("listening 10 s for pushes ...")
        end = time.time() + 10
        while time.time() < end:
            try:
                print(f"{'':>18}  {show(recv(sock, timeout=end - time.time()))}")
            except (socket.timeout, TimeoutError):
                break
    return 0


if __name__ == "__main__":
    sys.exit(main())
