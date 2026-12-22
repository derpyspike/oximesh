#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
"""Capture the raw nRF52 filesystem flash printed by an `fs-dump` build.

Usage:
  stty -F /dev/ttyACM0 raw -echo
  cat /dev/ttyACM0 | nrf-fsdump.py OUT.bin

Reads the serial output from stdin (or a saved capture), waits for one
complete `FSDUMP BEGIN ... FSDUMP END` block, checks every address and the
CRC-32, and writes the bytes to OUT.bin. Standard library only.
"""

import binascii
import sys


def lines():
    for raw in sys.stdin.buffer:
        yield raw.decode(errors="replace").strip()


def main() -> int:
    out = sys.argv[1]
    data = bytearray()
    start = length = crc = None
    for line in lines():
        if line.startswith("FSDUMP BEGIN"):
            _, _, start_hex, length_text, crc_hex = line.split()
            start, length, crc = int(start_hex, 16), int(length_text), int(crc_hex, 16)
            data = bytearray()
            print(f"begin 0x{start:08X}, {length} bytes, crc {crc:08X}")
        elif line == "FSDUMP END" and start is not None:
            if len(data) != length:
                print(f"incomplete ({len(data)} of {length} bytes), waiting for the next dump")
                start = None
                continue
            actual = binascii.crc32(data) & 0xFFFFFFFF
            if actual != crc:
                print(f"CRC mismatch ({actual:08X}), waiting for the next dump")
                start = None
                continue
            with open(out, "wb") as handle:
                handle.write(data)
            print(f"wrote {out}: {len(data)} bytes, CRC OK")
            return 0
        elif start is not None and " " in line:
            address_hex, payload = line.split(" ", 1)
            if int(address_hex, 16) != start + len(data):
                print("gap in the dump, waiting for the next one")
                start = None
                continue
            data += bytes.fromhex(payload)
    return 1


if __name__ == "__main__":
    sys.exit(main())
