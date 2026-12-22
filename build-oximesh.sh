#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
# =============================================================================
# OxiMesh builder — the build-nexus.sh workflow for OxiMesh
# -----------------------------------------------------------------------------
# Builds release firmware per builder (key set + Nexus channel names) and
# collects the images under outbuilds/<builder>/.
#
# Usage:
#   ./build-oximesh.sh jenny                         # 4 default keys, Jenny/Jenny2
#   ./build-oximesh.sh admins                        # no keys, Nexus/JenT
#   ./build-oximesh.sh javi                          # no keys, Nexus/Nexus2
#   ./build-oximesh.sh all                           # the three, one after another
#   ./build-oximesh.sh jenny --targets heltec-v3     # one board only
#   ./build-oximesh.sh jenny --master-key-1 eevee --master-key-2 mew
#   ./build-oximesh.sh jenny --no-default-keys
#   ./build-oximesh.sh jenny --dry-run
#   ./build-oximesh.sh --list-keys
#
# Master keys come from the same registry as build-nexus.sh
# (nexus-keys-lib.sh, by name; see nexus-keys-lib.example.sh for the format).
# They reach the firmware as the build-time
# environment variables OXIMESH_NEXUS_MASTER_KEY_1..4 (C++
# -DNEXUS_MASTER_KEY_1..4); this script never prints their bytes.
#
# Output:
#   outbuilds/<builder>/oximesh-<board>-<version>[-app|-factory].bin  (ESP32)
#   outbuilds/<builder>/oximesh-<board>-<version>.uf2 / .zip          (nRF52)
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

OUT_ROOT="$SCRIPT_DIR/outbuilds"
KEYS_LIB="${NEXUS_KEYS_LIB:-$HOME/forgejo/nexus-keys-lib.sh}"

# builder|default_key_mode|nexus_channel_1|nexus_channel_2
BUILDER_JENNY="jenny|default|Jenny|Jenny2"
BUILDER_ADMINS="admins|none|Nexus|JenT"
BUILDER_JAVI="javi|none|Nexus|Nexus2"

# Boards built when --targets is not given.
DEFAULT_TARGETS="heltec-v3 seeed-wio-tracker-l1"

# Release features per board: the board manifest's [release] features
# (boards/<family>/<board>/board.toml), through `cargo xtask release-plan`.
# A failed release-plan, or one without the board, stops the build: empty
# features would build a different image without a word (review M-20.1).
release_plan() {
    nix shell nixpkgs#rustup -c rustup run 1.95.0-x86_64-unknown-linux-gnu \
        cargo xtask release-plan --boards "$1"
}

features_for() {
    local plan err
    err="$(mktemp)"
    if ! plan="$(release_plan "$1" 2>"$err")"; then
        echo "❌ release-plan failed for '$1':" >&2
        cat "$err" >&2
        rm -f "$err"
        return 1
    fi
    rm -f "$err"
    if ! awk -v board="$1" '$1 == board { found = 1 } END { exit !found }' <<<"$plan"; then
        echo "❌ release-plan has no line for '$1'" >&2
        return 1
    fi
    awk -v board="$1" '$1 == board { print $2 }' <<<"$plan"
}

REQUESTED_BUILDER=""
TARGETS_OVERRIDE=""
FEATURES_OVERRIDE=""
DEFAULTS=""
DRY_RUN=false
LIST_KEYS=false
FORCE_DEFAULT_KEYS=0
FORCE_NO_KEYS=0
USER_KEYS=()

usage() {
    cat <<EOF
Usage: $0 <builder> [options]

Builders:
  jenny       4 default master keys, Nexus channels Jenny / Jenny2
  admins      no keys (unless --default-keys), Nexus channels Nexus / JenT
  javi        no keys (unless --default-keys), Nexus channels Nexus / Nexus2
  all         all three, one after another

Options:
  --default-keys          Use the 4 default keys for a builder without keys.
  --no-default-keys       No keys for a builder that has them by default.
  --master-key-N <name>   Key <name> in slot N (1..4); replaces the default set.
  --targets "<boards>"    Boards to build (default: $DEFAULT_TARGETS).
  --features "<a,b>"      Features for every board instead of the release sets.
  --defaults <name|file>  Hardcoded defaults for a fresh node (defaults/<name>.toml),
                          e.g. spain; the images get a -<name> suffix.
  --dry-run               Show what would be built.
  --list-keys             List the key names and exit.
  -h, --help              This help.

Keys library: $KEYS_LIB (set NEXUS_KEYS_LIB to use another).
Boards: $(ls -d boards/*/*/ | xargs -n1 basename | tr '\n' ' ')
EOF
}

parse_args() {
    if [[ $# -eq 0 ]]; then
        usage
        exit 1
    fi
    REQUESTED_BUILDER="$1"
    shift
    case "$REQUESTED_BUILDER" in
        -h|--help) usage; exit 0 ;;
        --list-keys) LIST_KEYS=true; return ;;
    esac
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --default-keys) FORCE_DEFAULT_KEYS=1 ;;
            --no-default-keys) FORCE_NO_KEYS=1 ;;
            --master-key-1|--master-key-2|--master-key-3|--master-key-4)
                [[ -n "${2:-}" ]] || { echo "❌ $1 needs a key name" >&2; exit 1; }
                USER_KEYS+=("${1##*--master-key-}:$2")
                shift ;;
            --targets)
                [[ -n "${2:-}" ]] || { echo "❌ --targets needs a list" >&2; exit 1; }
                TARGETS_OVERRIDE="$2"
                shift ;;
            --features)
                [[ -n "${2:-}" ]] || { echo "❌ --features needs a list" >&2; exit 1; }
                FEATURES_OVERRIDE="$2"
                shift ;;
            --defaults)
                [[ -n "${2:-}" ]] || { echo "❌ --defaults needs a name or file" >&2; exit 1; }
                DEFAULTS="$2"
                shift ;;
            --dry-run) DRY_RUN=true ;;
            -h|--help) usage; exit 0 ;;
            *) echo "❌ Unknown option '$1'" >&2; usage; exit 1 ;;
        esac
        shift
    done
}

# Fills KEY_NAMES[1..4] (empty = no key in that slot) and KEY_MODE.
resolve_key_names() {
    local base_mode="$1"
    KEY_NAMES=("" "" "" "" "")
    if [[ ${#USER_KEYS[@]} -gt 0 ]]; then
        KEY_MODE="custom"
        local entry
        for entry in "${USER_KEYS[@]}"; do
            KEY_NAMES[${entry%%:*}]="${entry#*:}"
        done
    else
        KEY_MODE="$base_mode"
        [[ "$FORCE_DEFAULT_KEYS" == 1 ]] && KEY_MODE="default"
        [[ "$FORCE_NO_KEYS" == 1 ]] && KEY_MODE="none"
        if [[ "$KEY_MODE" == "default" ]]; then
            local slot=1 name
            for name in "${NEXUS_DEFAULT_KEYS[@]}"; do
                KEY_NAMES[$slot]="$name"
                slot=$((slot + 1))
            done
        fi
    fi
}

# Exports OXIMESH_NEXUS_MASTER_KEY_1..4 for the chosen names (unset when a
# slot is empty), without printing the key bytes.
export_keys() {
    local slot
    for slot in 1 2 3 4; do
        unset "OXIMESH_NEXUS_MASTER_KEY_$slot"
        local name="${KEY_NAMES[$slot]}"
        if [[ -n "$name" ]]; then
            local -a key_hex=()
            nexus_resolve_keys key_hex "$name" || exit 1
            export "OXIMESH_NEXUS_MASTER_KEY_$slot=${key_hex[0]}"
        fi
    done
}

# boards/<family>/<name>/board.toml for a board name or one of its
# `aliases` (a path that does not exist when unknown).
board_manifest() {
    local found
    for found in boards/*/"$1"/board.toml; do
        [[ -f "$found" ]] && { echo "$found"; return; }
    done
    for found in boards/*/*/board.toml; do
        board_aliases_in "$found" | grep -qx -- "$1" && { echo "$found"; return; }
    done
    echo "boards/unknown/$1/board.toml"
}

# A manifest's top-level `aliases = ["a", "b"]` (before its first
# [table]), one per line.
board_aliases_in() {
    sed -n '/^\[/q; s/^aliases *= *\[\(.*\)\]/\1/p' "$1" | tr -d '" ' | tr ',' '\n' | grep -v '^$' || true
}

# The board's own name, for a name or an alias.
board_name() {
    sed -n '/^\[/q; s/^name = "\(.*\)"/\1/p' "$(board_manifest "$1")"
}

board_mcu() {
    sed -n 's/^mcu = "\(.*\)"/\1/p' "$(board_manifest "$1")"
}

build_board() {
    local builder="$1" board="$2" channel_1="$3" channel_2="$4"
    local manifest
    manifest="$(board_manifest "$board")"
    [[ -f "$manifest" ]] || { echo "❌ Unknown board '$board'" >&2; return 1; }
    # An alias builds its board; the images come out under both names.
    board="$(board_name "$board")"
    local mcu features out_dir version
    local -a names=("$board")
    mapfile -t -O 1 names < <(board_aliases_in "$manifest")
    mcu="$(board_mcu "$board")"
    if [[ -n "$FEATURES_OVERRIDE" ]]; then
        features="$FEATURES_OVERRIDE"
    else
        features="$(features_for "$board")" || return 1
    fi
    out_dir="$OUT_ROOT/$builder"
    version="$(git describe --always --dirty 2>/dev/null || echo unknown)"

    local toolchain="1.95.0-x86_64-unknown-linux-gnu" image_step="package"
    if [[ "$mcu" == esp32* ]]; then
        toolchain="esp"
        image_step="image"
    fi
    # One array element per argument, so a value with spaces stays one
    # argument (review C-11.2).
    local suffix=""
    local -a build_args=(--board "$board" --release)
    [[ -n "$features" ]] && build_args+=(--features "$features")
    if [[ -n "$DEFAULTS" ]]; then
        build_args+=(--defaults "$DEFAULTS")
        suffix="-$(basename "$DEFAULTS" .toml)"
    fi
    build_args+=(--nexus-channel "$channel_1" --nexus-channel2 "$channel_2")

    echo ""
    echo "=================================================================="
    echo "  Builder : $builder    Board: $board ($mcu)"
    echo "  Features: ${features:-(board defaults)}"
    echo "  Defaults: ${DEFAULTS:-(C++ defaults)}"
    echo "  Output  : $out_dir"
    echo "=================================================================="
    if [[ "$DRY_RUN" == true ]]; then
        echo "🔍 DRY-RUN: cargo xtask build ${build_args[*]@Q}; cargo xtask $image_step"
        [[ ${#names[@]} -gt 1 ]] && echo "   images also as: ${names[*]:1}"
        return 0
    fi

    local t0=$SECONDS
    # Values go in as positional arguments, never into the script text.
    # shellcheck disable=SC2016
    nix shell nixpkgs#rustup nixpkgs#espflash -c bash -c '
        set -e
        toolchain="$1" image_step="$2" board="$3"
        shift 3
        rustup run "$toolchain" cargo xtask build "$@"
        rustup run 1.95.0-x86_64-unknown-linux-gnu cargo xtask "$image_step" --board "$board" --release
    ' _ "$toolchain" "$image_step" "$board" "${build_args[@]}"
    echo "⏱  Build time: $((SECONDS - t0))s"

    mkdir -p "$out_dir"
    local src="out/$board/release" copied=0 file
    for file in firmware-app.bin firmware-factory.bin firmware.uf2 firmware.zip; do
        [[ -f "$src/$file" ]] || continue
        local ext
        case "$file" in
            firmware-app.bin) ext="-app.bin" ;;
            firmware-factory.bin) ext="-factory.bin" ;;
            firmware.uf2) ext=".uf2" ;;
            firmware.zip) ext=".zip" ;;
        esac
        local each name
        for each in "${names[@]}"; do
            name="oximesh-$each$suffix-$version$ext"
            cp "$src/$file" "$out_dir/$name"
            echo "  📦 $name"
        done
        copied=$((copied + 1))
    done
    [[ $copied -gt 0 ]] || { echo "⚠️  No images found in $src" >&2; return 1; }
}

run_builder() {
    local builder base_mode channel_1 channel_2
    IFS='|' read -r builder base_mode channel_1 channel_2 <<<"$1"
    resolve_key_names "$base_mode"
    local targets="${TARGETS_OVERRIDE:-$DEFAULT_TARGETS}"

    echo ""
    echo "╔══════════════════════════════════════════════════════════════════"
    echo "║  Builder : $builder"
    echo "║  Boards  : $targets"
    echo "║  Channels: Nexus 1=\"$channel_1\" Nexus 2=\"$channel_2\""
    echo "║  Keys    : $KEY_MODE"
    local slot
    for slot in 1 2 3 4; do
        [[ -n "${KEY_NAMES[$slot]}" ]] && echo "║    [slot $slot] ${KEY_NAMES[$slot]}"
    done
    echo "╚══════════════════════════════════════════════════════════════════"

    export_keys
    # Split on whitespace only: a board name is never a glob pattern.
    local board
    local -a target_list
    read -ra target_list <<<"$targets"
    for board in "${target_list[@]}"; do
        build_board "$builder" "$board" "$channel_1" "$channel_2"
    done
}

parse_args "$@"
# Sourced here, not in a function: its `declare -A` would be local there.
if [[ ! -f "$KEYS_LIB" ]]; then
    echo "❌ Keys library not found: $KEYS_LIB (set NEXUS_KEYS_LIB)" >&2
    exit 1
fi
# shellcheck source=/dev/null
source "$KEYS_LIB"
if [[ "$LIST_KEYS" == true ]]; then
    nexus_list_keys
    exit 0
fi
case "$REQUESTED_BUILDER" in
    jenny)  run_builder "$BUILDER_JENNY" ;;
    admins) run_builder "$BUILDER_ADMINS" ;;
    javi)   run_builder "$BUILDER_JAVI" ;;
    all)
        run_builder "$BUILDER_JENNY"
        run_builder "$BUILDER_ADMINS"
        run_builder "$BUILDER_JAVI"
        ;;
    *) echo "❌ Unknown builder '$REQUESTED_BUILDER'" >&2; usage; exit 1 ;;
esac

echo ""
echo "🎉 Done. Output: $OUT_ROOT/"
