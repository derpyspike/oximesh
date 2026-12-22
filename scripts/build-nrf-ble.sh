#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
# Build an nRF52 firmware with a BLE stack that needs bindgen (libclang and
# the ARM newlib headers). All arguments are passed to `cargo xtask build`.
#
# Run inside a shell that provides rustup, clang and gcc-arm-embedded, for
# example (Wio L1 with the stock S140 bootloader):
#   nix shell nixpkgs#rustup nixpkgs#clang nixpkgs#gcc-arm-embedded \
#     -c scripts/build-nrf-ble.sh --board seeed-wio-tracker-l1 --release \
#     --features ble-s140,crash-capture,boot-delay,module-position-gps,module-external-notification
#
# `ble-s140` uses the S140 SoftDevice the bootloader already installed (the
# nrf-sdc/MPSL path was removed, see docs/nrf52-s140-bringup.md).
set -euo pipefail

if ! command -v arm-none-eabi-gcc >/dev/null 2>&1; then
    echo "arm-none-eabi-gcc is required (nix shell nixpkgs#gcc-arm-embedded)" >&2
    exit 1
fi

if [ -z "${LIBCLANG_PATH:-}" ]; then
    libclang=$(find /nix/store -path '*clang*-lib/lib/libclang.so' 2>/dev/null | head -1 || true)
    if [ -n "$libclang" ]; then
        export LIBCLANG_PATH=$(dirname "$libclang")
    fi
fi

sysroot=$(arm-none-eabi-gcc -print-sysroot)
export BINDGEN_EXTRA_CLANG_ARGS="--target=thumbv7em-none-eabihf -isystem $sysroot/include -isystem $(arm-none-eabi-gcc -print-file-name=include)"
exec cargo xtask build "$@"
