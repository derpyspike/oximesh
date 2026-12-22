#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
#
# =============================================================================
# Example Nexus master keys library for build-oximesh.sh
# -----------------------------------------------------------------------------
# build-oximesh.sh sources a keys library to bake up to 4 Nexus master keys
# into the firmware (env OXIMESH_NEXUS_MASTER_KEY_1..4, C++
# -DNEXUS_MASTER_KEY_1..4). This file shows the format with made-up keys.
#
# To use your own keys: copy it OUTSIDE the repository, put your keys in,
# and point the builder at it:
#
#   cp nexus-keys-lib.example.sh ~/nexus-keys-lib.sh
#   NEXUS_KEYS_LIB=~/nexus-keys-lib.sh ./build-oximesh.sh jenny
#
# (Default path: $HOME/forgejo/nexus-keys-lib.sh.) Never commit real keys.
# A master key is the 32-byte public key of the node allowed to send Nexus
# admin commands, written as a C++ hex array.
# =============================================================================

# Sourced once.
if [[ -n "${__NEXUS_KEYS_LIB_LOADED:-}" ]]; then
    return 0
fi
__NEXUS_KEYS_LIB_LOADED=1

# Registry: NEXUS_KEYS["<name>"]="<C++ hex array of 32 bytes>".
# These are EXAMPLE values (byte patterns), not real keys.
declare -A NEXUS_KEYS

NEXUS_KEYS["alice"]="{ 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f }"

NEXUS_KEYS["bob"]="{ 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11 }"

# Keys used by builders whose key mode is "default" (and --default-keys).
NEXUS_DEFAULT_KEYS=("alice" "bob")

# The firmware has 4 master key slots.
NEXUS_MAX_KEYS=4

# Resolves names to hex arrays, in order, into the named array.
# Usage: nexus_resolve_keys <out_array> <name> [name...]
nexus_resolve_keys() {
    local out_name=$1
    shift
    local -a resolved=()
    if [[ $# -gt $NEXUS_MAX_KEYS ]]; then
        echo "❌ Error: too many keys requested ($#), max is $NEXUS_MAX_KEYS" >&2
        return 1
    fi
    local key
    for key in "$@"; do
        if [[ -z "${NEXUS_KEYS[$key]:-}" ]]; then
            echo "❌ Error: unknown master key '$key'. Available:" >&2
            local k
            for k in "${!NEXUS_KEYS[@]}"; do
                echo "    - $k" >&2
            done
            return 1
        fi
        resolved+=("${NEXUS_KEYS[$key]}")
    done
    local -n out_ref=$out_name
    out_ref=("${resolved[@]}")
}

# Lists the key names (build-oximesh.sh --list-keys).
nexus_list_keys() {
    echo "Available master keys:"
    local k d marker
    for k in "${!NEXUS_KEYS[@]}"; do
        marker=""
        for d in "${NEXUS_DEFAULT_KEYS[@]}"; do
            [[ "$k" == "$d" ]] && marker=" (default)"
        done
        echo "  - $k${marker}"
    done
}
