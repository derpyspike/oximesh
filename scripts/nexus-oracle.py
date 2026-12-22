#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
"""Capture and compare Nexus console output between C++ Nexus and OxiMesh.

capture: run each command as `/nexus-local CMD` over serial and save the
         replies, one file per command.
compare: diff two capture directories. C++ `JT` headers count as OxiMesh
         `OM` (a deliberate rename). With --layout, digits and hex are masked
         too, so only the text layout is compared, not live values such as
         uptime or RSSI.

Captures hold node names and numbers, so keep them out of the repository.

Usage:
  nexus-oracle.py capture --port /dev/ttyUSB0 --channel 1 --out DIR [CMD ...]
  nexus-oracle.py compare CPP_DIR OXIMESH_DIR [--layout]

Run it with the meshtastic package, e.g.
  nix shell --impure --expr 'with import <nixpkgs> {}; \
    python3.withPackages (p: [ p.meshtastic ])' -c python3 scripts/nexus-oracle.py ...
"""

import argparse
import difflib
import re
import sys
import time
from pathlib import Path

# Read-only commands OxiMesh implements today. Never put a command here that
# changes state or prints keys.
DEFAULT_COMMANDS = [
    "HELP", "INFO", "VERSION", "SYS", "UPTIME", "ROLE", "HEAP", "HW", "MCUINFO",
    "COMPILATION", "PHONE", "WIFI", "TIME", "STATS", "RSSI", "SHORTRSSI",
    "CHASH", "DBINFO", "NEIGHBORS", "POS", "TELEMETRY", "UTIL", "LORA",
    "TIER STATUS", "OKTOMQTT STATUS", "FIREWALL",
]

# How long to wait for a command's replies once they stop arriving.
QUIET_SECONDS = 4.0


def file_name(command: str) -> str:
    return re.sub(r"[^A-Za-z0-9]+", "_", command).strip("_") + ".txt"


def capture(args: argparse.Namespace) -> None:
    import meshtastic.serial_interface
    from pubsub import pub

    replies: list[tuple[float, int, str]] = []
    interface = meshtastic.serial_interface.SerialInterface(args.port)
    our_node = interface.myInfo.my_node_num

    # pypubsub keeps only weak references: the handler must be a named
    # function that stays alive, not a lambda. Text from other nodes on the
    # channel is not a reply.
    def on_text(packet, interface):  # noqa: ARG001 - pubsub signature
        if packet.get("from") != our_node:
            return
        decoded = packet.get("decoded", {})
        replies.append((time.time(), decoded.get("replyId", 0), decoded.get("text", "")))

    pub.subscribe(on_text, "meshtastic.receive.text")
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    try:
        for command in args.commands or DEFAULT_COMMANDS:
            replies.clear()
            sent = interface.sendText(f"/nexus-local {command}", channelIndex=args.channel)
            deadline = time.time() + QUIET_SECONDS
            while time.time() < deadline:
                time.sleep(0.2)
                if replies:
                    deadline = max(deadline, replies[-1][0] + QUIET_SECONDS)
            # One reply packet per line, so pages stay apart.
            parts = [t.rstrip("\n") for _, reply_id, t in replies if reply_id in (0, sent.id)]
            text = "".join(part + "\n" for part in parts)
            (out / file_name(command)).write_text(text)
            print(f"{command}: {len(text)} chars")
    finally:
        interface.close()


def same_header(text: str) -> str:
    """Counts C++ `JT` headers as OxiMesh `OM`."""
    return re.sub(r"\bJT\b", "OM", text)


def mask(text: str) -> str:
    text = re.sub(r"0x[0-9A-Fa-f]+|![0-9a-f]{8}", "#", text)
    return re.sub(r"\d+", "#", text)


def compare(args: argparse.Namespace) -> int:
    left, right = Path(args.cpp), Path(args.oximesh)
    differing = 0
    for path in sorted(left.glob("*.txt")):
        other = right / path.name
        if not other.exists():
            print(f"{path.name}: missing in {right}")
            differing += 1
            continue
        a, b = same_header(path.read_text()), other.read_text()
        if args.layout:
            a, b = mask(a), mask(b)
        if a == b:
            print(f"{path.name}: same")
            continue
        differing += 1
        sys.stdout.writelines(difflib.unified_diff(
            a.splitlines(keepends=True), b.splitlines(keepends=True),
            f"cpp/{path.name}", f"oximesh/{path.name}"))
    print(f"{differing} command(s) differ")
    return 1 if differing else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="mode", required=True)
    cap = sub.add_parser("capture")
    cap.add_argument("--port", default="/dev/ttyUSB0")
    cap.add_argument("--channel", type=int, default=0)
    cap.add_argument("--out", required=True)
    cap.add_argument("commands", nargs="*")
    cmp = sub.add_parser("compare")
    cmp.add_argument("cpp")
    cmp.add_argument("oximesh")
    cmp.add_argument("--layout", action="store_true")
    args = parser.parse_args()
    if args.mode == "capture":
        capture(args)
        return 0
    return compare(args)


if __name__ == "__main__":
    sys.exit(main())
