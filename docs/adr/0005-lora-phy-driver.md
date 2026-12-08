# ADR 0005: Use lora-phy for SX126x and LR11x0

- Status: accepted (amended 2026-11-27, see below)
- Date: 2026-11-14

## Context

The earlier plan assumed we would write our own SX126x driver because the
released `lora-phy` crate hardcodes the LoRaWAN sync words and cannot set the
Meshtastic `0x2B`/`0x24B4` or the SX126x hybrid `0x14B4`.

The current `lora-rs/lora-rs` main branch adds a public raw syncword API,
LR1110/LR1120/LR1121 support and improved IRQ/CAD handling. It already solves
most of the chip-level work we would otherwise duplicate: reset and BUSY
sequencing, TCXO, DCDC/LDO, PA tables, RX modes, CAD, RSSI/SNR and the LoRaWAN
radio adapter.

## Decision

Use `lora-phy` from the pinned git revision as the SX126x/LR11x0 driver.

- Pin `2b70485d7847e1be19e40b40965d4fe5b8a3f893`.
- Depend on it with `default-features = false`.
- Wrap it in `oximesh-radio-sx126x` and expose only our `oximesh-radio` vocabulary to
  the rest of the firmware.
- Implement board RF-switch and PA control in our `InterfaceVariant`.
- Keep the raw syncword helpers in `oximesh-radio-sx126x` so the Meshtastic,
  MeshCore and hybrid values are named in one place.
- Write a dedicated driver for LR2021, and later for SX128x.

Do not fork until a concrete hardware requirement cannot be expressed through
`InterfaceVariant`, `Sx126xVariant` or the public `LoRa` API. If that happens,
vendor the crate rather than tracking a floating branch.

## Consequences

- We delete a large class of chip-level bugs from our critical path.
- The project depends on an unreleased commit. The revision and its
  verification are recorded in `docs/research/lora-phy.md`.
- Offline and long-term reproducible builds will eventually need vendoring or
  an upstream release. That is a packaging task, not a redesign.
- Our `oximesh-radio` trait stays the stable boundary, so replacing the dependency
  later is contained.
- LR2021 remains ours; the `lr2021` crate covers the chip, and the multi-SF
  side-detector policy stays in `oximesh-radio-lr2021`.

## Amendment (2026-11-27)

The fallback in the Decision ("vendor the crate rather than tracking a
floating branch") has been taken. `lora-phy` is no longer a pinned git
dependency:

- It lives in `vendor/lora-phy` and the workspace depends on it by path
  (`Cargo.toml`: `lora-phy = { path = "vendor/lora-phy", ... }`; the crate is
  excluded from the workspace members).
- It carries local patches: 2f02a6e (2026-11-15) vendored it and exposed the
  SX126x frequency error and RX coding rate; 1898419 (2026-11-15) and 2e0d384
  (2026-11-16) added the CAD handoff / CAD-to-RX paths used by the C++-style
  contention scheduler. There is no patch log file in the vendor directory
  yet; `git log -- vendor/lora-phy` is the record.
- The pin `2b70485d…` above and the "unreleased commit" consequence are
  historical. The vendored crate still pulls `lora-modulation` from that same
  git revision (`vendor/lora-phy/Cargo.toml`), so builds are not yet fully
  offline.
