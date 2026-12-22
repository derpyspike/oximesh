#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
# Wait for an OxiMesh USB serial port and capture raw CDC output.
#
# The boot-trace firmware writes plain text over CDC, so `cat` is the useful
# tool here. Meshtastic's phone protocol expects a handshake and can appear to
# hang on a board that has not reached the phone task.
#
# Usage: scripts/capture-nrf-serial.sh [output.log]
#
# Ctrl-C exits cleanly and terminates the current cat/tee pair.

set -u
out=${1:-/tmp/oximesh-nrf-capture.log}
capture_pid=""

cleanup() {
    trap - INT TERM
    if [ -n "$capture_pid" ]; then
        # setsid made the capture pipeline its own process group.
        kill -TERM -- "-$capture_pid" 2>/dev/null || true
        wait "$capture_pid" 2>/dev/null || true
    fi
    exit 130
}
trap cleanup INT TERM

mkdir -p "$(dirname "$out")"
: > "$out"
echo "capturing to $out (Ctrl-C to stop)"

while :; do
    for port in /dev/ttyACM*; do
        [ -e "$port" ] || continue
        printf '\n=== %s %s ===\n' "$(date -Is)" "$port" >> "$out"
        setsid bash -c 'timeout 60 cat "$1" 2>&1 | tee -a "$2"' _ "$port" "$out" &
        capture_pid=$!
        wait "$capture_pid" || true
        capture_pid=""
        printf '=== disconnected %s ===\n' "$(date -Is)" >> "$out"
    done
    sleep 0.25
done
