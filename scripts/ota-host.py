#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
"""Serves a firmware image to a node over the phone API with the OxiMesh block
protocol (docs/ota-protocol.md): offers it, then answers the node's requests.

  ota_host.py --port /dev/ttyUSB0 --image firmware-app.bin --board heltec-v3 \
              --version 2.8.3-Oxi_abc1234 --build 1797170000 [--signature HEX]

The manifest is unsigned unless --signature gives the 64-byte XEdDSA signature
over its first 128 bytes (--print-signed prints those bytes as hex and exits).
"""
import argparse, hashlib, os, queue, struct, sys, time

BLOCK, CHUNK, HASH, PORT = 4096, 200, 16, 290


def name(text):
    raw = text.encode()
    if len(raw) > 24:
        sys.exit(f"'{text}' is longer than 24 bytes")
    return raw.ljust(24, b"\0")


def describe(image, board, version, build, downgrade, signature):
    table = b"".join(hashlib.sha256(image[i:i + BLOCK]).digest()[:HASH] for i in range(0, len(image), BLOCK))
    signed = (b"OXOT" + bytes([1, 1 if downgrade else 0, 0, 0]) + struct.pack("<II", build, len(image))
              + hashlib.sha256(image).digest() + hashlib.sha256(table).digest() + name(board) + name(version))
    assert len(signed) == 128
    manifest = signed + (signature or bytes(64))
    return manifest, table


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port"); ap.add_argument("--host")
    ap.add_argument("--image", required=True); ap.add_argument("--board", required=True)
    ap.add_argument("--version", required=True); ap.add_argument("--build", type=int, required=True)
    ap.add_argument("--downgrade", action="store_true"); ap.add_argument("--signature")
    ap.add_argument("--print-signed", action="store_true")
    ap.add_argument("--idle", type=float, default=120, help="give up after this many seconds without a request")
    args = ap.parse_args()

    image = open(args.image, "rb").read()
    signature = None
    if args.signature:
        try:
            signature = bytes.fromhex(args.signature)
        except ValueError:
            sys.exit("--signature is not hex")
        if len(signature) != 64:
            sys.exit(f"--signature is {len(signature)} bytes, not 64")
    manifest, table = describe(image, args.board, args.version, args.build, args.downgrade, signature)
    if args.print_signed:
        print(manifest[:128].hex()); return
    ident = hashlib.sha256(manifest).digest()[:4]
    streams = {0: image, 1: table}
    blocks = -(-len(image) // BLOCK)
    print(f"image {len(image)} B, {blocks} blocks, id {ident[::-1].hex()}, build {args.build}", flush=True)

    import meshtastic.serial_interface, meshtastic.tcp_interface
    from pubsub import pub
    state = {"last": time.time(), "result": None, "sent": 0, "top": 0, "start": time.time(), "gets": 0}

    # The receive callback runs in the library's reader thread, where a send
    # would wait for the node's queue status and never see it: requests are
    # answered from the main thread.
    inbox = queue.Queue()

    def on_rx(packet, interface):
        raw = packet.get("raw")
        if raw is not None and raw.decoded.portnum == PORT:
            inbox.put(bytes(raw.decoded.payload))

    def answer(msg, interface):
        # Anything on the port that is not a well-formed message for this
        # transfer is ignored.
        if not msg:
            return
        kind = msg[0]
        if kind == 2 and msg[1:5] == ident and len(msg) == 12 and msg[5] in streams:
            stream, block, chunks = msg[5], struct.unpack("<H", msg[6:8])[0], struct.unpack("<I", msg[8:12])[0]
            state["last"] = time.time(); state["gets"] += 1
            data = streams[stream][block * BLOCK:(block + 1) * BLOCK]
            for chunk in range(32):
                if chunks >> chunk & 1 and chunk * CHUNK < len(data):
                    body = data[chunk * CHUNK:(chunk + 1) * CHUNK]
                    send(bytes([3]) + ident + bytes([stream]) + struct.pack("<HB", block, chunk) + body)
                    state["sent"] += 1
            if stream == 0 and block >= state["top"]:
                state["top"] = block
                if block % 25 == 0:
                    took = time.time() - state["start"]
                    print(f"  block {block}/{blocks} after {took:.0f} s, {state['sent']} chunks sent, {state['gets']} requests", flush=True)
        elif kind == 4 and msg[1:5] == ident and len(msg) >= 6:
            state["result"] = msg[5]

    pub.subscribe(on_rx, "meshtastic.receive")
    iface = (meshtastic.tcp_interface.TCPInterface(hostname=args.host) if args.host
             else meshtastic.serial_interface.SerialInterface(devPath=args.port))
    if hasattr(iface, "stream") and not args.host:
        # The library sleeps 0.1 s after every serial write "to give the TBeam
        # a chance"; a node that asks for two chunks at a time does not need it.
        def write(data, stream=iface.stream):
            stream.write(data)
            stream.flush()
        iface._writeBytes = write
    me = iface.myInfo.my_node_num

    def send(payload):
        # Straight to the node, past the library's send queue: that queue waits
        # for the node's radio queue status, which says nothing about packets
        # the node takes itself. The node paces the transfer by what it asks for.
        from meshtastic.protobuf import mesh_pb2
        to_radio = mesh_pb2.ToRadio()
        to_radio.packet.to = me
        to_radio.packet.id = int.from_bytes(os.urandom(4), "little") or 1
        to_radio.packet.decoded.portnum = PORT
        to_radio.packet.decoded.payload = payload
        iface._sendToRadioImpl(to_radio)

    send(bytes([1]) + ident + manifest)
    codes = {0: "installed, the node reboots into it", 1: "stored (carried, not booted) or already held", 2: "failed",
             3: "refused: the node is not in A/B mode", 4: "refused: not a newer build", 5: "refused: other board",
             6: "refused: not signed by a trusted key"}
    while state["result"] is None and time.time() - state["last"] < args.idle:
        try:
            answer(inbox.get(timeout=0.2), iface)
        except queue.Empty:
            pass
    took = time.time() - state["start"]
    if state["result"] is None:
        print(f"no request for {args.idle:.0f} s, giving up after {took:.0f} s ({state['sent']} chunks sent)", flush=True)
    else:
        print(f"result {state['result']}: {codes.get(state['result'], '?')} after {took:.0f} s, {state['sent']} chunks sent, {state['gets']} requests", flush=True)
    os._exit(0 if state["result"] in (0, 1) else 1)


if __name__ == "__main__":
    main()
