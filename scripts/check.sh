#!/usr/bin/env bash
# Run the host checks that must be green before a change is proposed.
#
# The nRF52 and ESP32-S3 cross-builds are separate because they need extra
# toolchains. They are listed in docs/PLAN.md, Phase 0.
set -euo pipefail

cd "$(dirname "$0")/.."

cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
