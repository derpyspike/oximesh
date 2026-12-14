# Unsafe code and what is not Rust

Audited 2026-12-02 (branch `chore/unsafe-audit`).

## What is not Rust

| Where | What | Why it stays |
|---|---|---|
| nRF52 image | Nothing: no `cc`, `bindgen` or `-sys` crate in the release build | — |
| nRF52, beside the image | Nordic's S140 SoftDevice (closed binary, below 0x27000, installed with the bootloader), called through `nrf_softdevice::raw::sd_*` (bindings from Nordic's C headers) | The BLE stack the stock bootloader expects |
| nRF52, beside the image | Adafruit UF2 bootloader (C) | Never replaced |
| ESP32-S3 image | Espressif's precompiled WiFi/BLE/PHY libraries (`libnet80211.a`, `libbtdm_app.a`, `libphy.a`, `libwpa_supplicant.a`, …) through `esp-radio` / `esp-wifi-sys-esp32s3`, and mask-ROM functions | Espressif publishes no source for the radio |
| ESP32-S3 factory image | The ESP-IDF second-stage bootloader | Not worth replacing |
| `tests/vectors/prefs/lfs-v1-make-image.c` | Host helper that made a test image | Never in firmware |

Jenny (2026-12-02): no C library swaps, the vendored Rust littlefs stays.

## Unsafe in our crates

Every crate without `unsafe` has `#![forbid(unsafe_code)]` (20 crates,
`oximesh-sim` included). `unsafe` remains only in `oximesh-fw-nrf52`,
`oximesh-fw-esp32s3`, `oximesh-node`, `oximesh-mesh` and `oximesh-radio`, and
every site carries a `// SAFETY:` comment saying why it is sound.

| Purpose | Examples |
|---|---|
| Calls into closed firmware | SoftDevice `sd_flash_*`, `sd_ble_gap_*`, `sd_temp_get`, `sd_power_*`; ESP ROM `rom_i2c_*` (temperature) |
| Memory that survives a reset | crash record, boot phase, breadcrumbs, ESP hibernate/format/restore flags (`.uninit`) |
| Registers by address | FICR/UICR (MCU facts), NVIC enable for the watchdog, TEMP, ESP forced download boot, stack painting, the nRF MPU stack guard, PSRAM self-test |
| Node table over raw memory | `node_db::slots_in` / `from_raw`, `Send for NodeTable`, `place_for_good` in PSRAM, the zeroed NodeDB |
| One-thread sharing | `Send for ThreadOnly` (`ext_flash.rs`): the external storage behind a `ThreadModeRawMutex`, so the radio and BLE tasks can read contacts from it (`ext-contacts`) |
| Runtime glue | `HardFault`, the watchdog capture, the nRF critical section, interrupt markers |
| Taking a peripheral again | `/nexus GPIO` pins, the panic LED, `Softdevice::steal` in the GATT server, the shared ESP flash |
| Flash as memory, static buffers | storage reads, fs-dump/restore, `ERASE_PAGE`, `BACKUP_BUF` |

Removed in the audit: the nine platform hooks (clock, logger, random,
reset, shutdown, DFU, format, trace sink, BLE power and Oxi Backup hooks)
were stored as addresses and turned back into functions with `transmute`;
they are now kept as `fn` values in critical-section cells, without
`unsafe` (and 2.5 KB smaller on the X1).

The vendored crates are outside this count: littlefs2-rust has none;
nrf-softdevice is mostly generated bindings; esp-storage and trouble-host
have their own.
