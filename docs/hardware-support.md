# Hardware support

Every board OxiMesh builds for, and how far each one has been tested. Each
board is one manifest in [`boards/`](../boards/README.md) (the Rust-side
equivalent of a C++ PlatformIO env and its `variant.h`), with a README
that records where its pins come from, what was tested and the quirks
found on hardware.

"On hardware" means a release image has run on a real board; "builds"
means it compiles and links but nobody has run it yet.

## ESP32-S3

| Board | Radio | Screen | GPS | PSRAM | Flash | On hardware |
|---|---|---|---|---|---|---|
| Heltec V3 | SX1262 | SSD1306 | — | — | 8 MB | ✅ |
| Heltec V4 | SX1262 | SSD1306 | ✅ | ✅ | 16 MB | ✅ |
| Heltec Vision Master E290 | SX1262 | 2.9" e-paper | — | ✅ | 8 MB | ✅ |
| Station G2 | SX1262 | SH1107 | ✅ | ✅ | 16 MB | ✅ |
| Station G3 | SX1262 | SH1107 | ✅ | ✅ | 16 MB | ✅ (2026-12-12; PA, GPS and display not yet checked) |
| Seeed XIAO ESP32S3 | SX1262 | SSD1306 | — | ✅ | 8 MB | ✅ |
| Seeed XIAO ESP32-S3 NiceRF LR2021 | LR2021 (TIER) | SSD1306 | — | ✅ | 8 MB | ✅ (Javi) |
| CutreTech ESP32-S3 | SX1262 | — | — | ✅ | 8 MB | ✅ |
| CutreTech ESP32-S3 LR2021 (also `derpywatt-s3`) | LR2021 (TIER) | SSD1306 | — | ✅ | 8 MB | ✅ |
| Seeed Wio-LR2021 Dev Kit (also `wio-lr2021`) | LR2021 (TIER) | CH1116 (SH1106) | — | ✅ | 16 MB | ✅ (2026-12-22; expander, radio and panel verified, LED and battery not wired) |

All of them have Wi-Fi and BLE. Boards with PSRAM keep their NodeDB there
(200 or 250 nodes, as C++); the V3 keeps 50 in internal RAM.

## nRF52840

| Board | Radio | Screen | GPS | QSPI flash | Bootloader SoftDevice | On hardware |
|---|---|---|---|---|---|---|
| Seeed Wio Tracker L1 | SX1262 | SH1106 | ✅ L76K | ✅ | S140 7 | ✅ |
| Seeed SenseCAP Mesh-Tracker X1 | LR2021 (TIER) | — | ✅ | ✅ | S140 7 | ✅ |
| Seeed SenseCAP T1000-E | LR1110 | — | ✅ | — | S140 7 | ✅ |
| Seeed XIAO nRF52840 Kit | SX1262 | — | ✅ | ✅ | S140 7 | builds |
| Seeed XIAO nRF52840 NiceRF LR2021 (CutreTech LR2021 wiring) | LR2021 (TIER) | — | — | ✅ | S140 7 | ✅ |
| RAK WisMesh Tag | SX1262 | — | ✅ | — | S140 6.1.1 | ✅ |
| RAK3401 1W | SX1262 + 1 W PA | — | ✅ | — | S140 6.1.1 | ✅ |
| nRF52 ProMicro DIY SX1262 | SX1262 | SSD1306 | ✅ | — | S140 6.1.1 | ✅ |
| nRF52 ProMicro DIY SX1262 no-screen | SX1262 (TCXO or crystal) | — | ✅ | — | S140 6.1.1 | ✅ |
| nRF52 ProMicro DIY TCXO (any radio, found at boot) | SX126x / LR1121 / LR2021 | — | ✅ | — | S140 6.1.1 | builds (radio detected) |
| nRF52 ProMicro NiceRF LR2021 | LR2021 (TIER) | — | ✅ | — | S140 6.1.1 | ✅ |

Every nRF board keeps 50 nodes. The app runs from `0x27000` (S140 7) or
`0x26000` (S140 6.1.1) to `0xEA000`; the image must match the bootloader's
SoftDevice, or it faults at once. See [`feature-support.md`](feature-support.md)
for what fits in each image.

## Not supported

- **SX127x / RF95 radios**: deliberately left out, not a gap.
- **USB serial for RNode hosts**: OxiRNode is reached over TCP (ESP32-S3)
  or BLE (nRF52) only; see [`rnode/README.md`](rnode/README.md).

## Adding a board

Copy the closest manifest in `boards/<family>/`, take its pins from the C++
`variant.h`, add the board's setup to the firmware crate under its
`oximesh_board_*` cfg, and run `cargo xtask boards` to validate it. The
manifest format is in [`architecture/build-system.md`](architecture/build-system.md).
