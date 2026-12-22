#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
"""Fetch the pinned Meshtastic unified OTA loader for the Heltec V3.

The OTA loader lives in app1. The release asset is pinned by version and
SHA-256 so a factory image cannot silently pick up a different binary.
"""

from __future__ import annotations

import hashlib
import sys
import urllib.request
from pathlib import Path

VERSION = "v1.0.2"
URL = (
    "https://github.com/derpyspike/esp32-unified-ota/releases/download/"
    f"{VERSION}/mt-esp32s3-ota.bin"
)
SHA256 = "9d356912f85919a8ebf328618f9fc2cd37d313506da03daef6ef505ca142097b"
OUT = Path("out/ota") / "mt-esp32s3-ota-v1.0.2.bin"


def main() -> int:
    OUT.parent.mkdir(parents=True, exist_ok=True)
    print(f"fetching {URL}")
    with urllib.request.urlopen(URL) as response:
        data = response.read()
    digest = hashlib.sha256(data).hexdigest()
    if digest != SHA256:
        print(f"sha256 mismatch: {digest}", file=sys.stderr)
        return 1
    OUT.write_bytes(data)
    print(f"wrote {OUT} ({len(data)} bytes)")
    print(f"sha256 {digest}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
