#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
"""Wrap an ESP32 application image in a known-good bootloader/partition layout.

The Heltec V3 factory image from Nexus is known to boot on this board. The
default bootloader produced by `espflash save-image --merge` did not, so this
helper extracts the bootloader and partition table from a known-good factory
image and places our app at the Nexus app0 offset.

Usage:
    python3 scripts/make-esp32-boot-image.py \
        --factory /path/to/nexus-heltec-v3.factory.bin \
        --app out/heltec-v3/release/firmware-app.bin \
        --out out/heltec-v3/release/firmware-nexus.bin
"""

from __future__ import annotations

import argparse
import hashlib
from pathlib import Path

BOOTLOADER_SIZE = 0x8000
PARTITION_TABLE_SIZE = 0x1000
APP_OFFSET = BOOTLOADER_SIZE + PARTITION_TABLE_SIZE
APP_PARTITION_OFFSET = 0x10000
OTA_PARTITION_OFFSET = 0x340000
OTA_PARTITION_SIZE = 0x330000


def parse_size(value: str) -> int:
    return int(value, 0)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--factory", required=True, type=Path,
                        help="known-good factory image to take bootloader/table from")
    parser.add_argument("--app", required=True, type=Path,
                        help="application-only image from espflash save-image")
    parser.add_argument("--out", required=True, type=Path,
                        help="output factory image")
    parser.add_argument("--bootloader-size", type=parse_size,
                        default=BOOTLOADER_SIZE)
    parser.add_argument("--partition-table-size", type=parse_size,
                        default=PARTITION_TABLE_SIZE)
    parser.add_argument("--app-offset", type=parse_size,
                        default=APP_PARTITION_OFFSET)
    parser.add_argument("--ota", type=Path,
                        help="optional OTA loader image for app1")
    parser.add_argument("--ota-offset", type=parse_size,
                        default=OTA_PARTITION_OFFSET)
    parser.add_argument("--ota-size", type=parse_size,
                        default=OTA_PARTITION_SIZE)
    args = parser.parse_args()

    factory = args.factory.read_bytes()
    app = args.app.read_bytes()

    needed = args.bootloader_size + args.partition_table_size
    if len(factory) < needed:
        raise SystemExit(f"{args.factory}: too short for the requested layout")

    bootloader = factory[:args.bootloader_size]
    partition_table = factory[args.bootloader_size:needed]

    if bootloader[0] != 0xE9:
        raise SystemExit(f"{args.factory}: bootloader does not start with 0xE9")
    if partition_table[:2] != b"\xAA\x50":
        raise SystemExit(f"{args.factory}: no partition table at the expected offset")
    if app[0] != 0xE9:
        raise SystemExit(f"{args.app}: application image does not start with 0xE9")
    if args.app_offset < needed:
        raise SystemExit("app offset overlaps the bootloader/partition table")

    app_end = args.app_offset + len(app)
    if args.ota and args.ota_offset < app_end:
        raise SystemExit("OTA loader overlaps the application image")
    if args.ota_offset < needed:
        raise SystemExit("OTA offset overlaps the bootloader/partition table")

    image = bootloader + partition_table + b"\xFF" * (args.app_offset - needed) + app
    if args.ota:
        ota = args.ota.read_bytes()
        if ota[0] != 0xE9:
            raise SystemExit(f"{args.ota}: OTA image does not start with 0xE9")
        if len(ota) > args.ota_size:
            raise SystemExit(f"{args.ota}: OTA image is larger than app1")
        image += b"\xFF" * (args.ota_offset - len(image))
        image += ota

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(image)

    digest = hashlib.sha256(image).hexdigest()
    print(f"wrote {args.out} ({len(image)} bytes)")
    print(f"sha256 {digest}")
    print(f"bootloader={bootloader[:4].hex()} "
          f"partition={partition_table[:4].hex()} app={app[:4].hex()}"
          + (f" ota={args.ota}" if args.ota else ""))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
