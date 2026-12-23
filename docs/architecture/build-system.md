# Build system and board variants

## 1. The short answer

Our PlatformIO equivalent is **`xtask` plus declarative board manifests**, not
a single Cargo feature per board.

```text
boards/esp/heltec-v4/board.toml  ->  replaces platformio.ini [env:...] + variant.h
xtask build --board ...      ->  replaces pio run -e ...
xtask image --board ...      ->  replaces the ESP32 firmware/factory .bin step
xtask flash --board ...      ->  replaces pio run -t upload
espflash / nrfutil / uf2     ->  replace the upload tools
(planned) xtask matrix       ->  would replace generate_ci_matrix.py
```

There are no partition CSVs. The ESP32-S3 LittleFS partition is hard-coded at
`0x670000` (`PARTITION_OFFSET` in `oximesh-fw-esp32s3/src/storage.rs`), and
`xtask image` calls `espflash save-image` without a partition table argument.

`xtask` subcommands today (`xtask/src/main.rs`): `oracle`, `proto`, `prefs`,
`boards`, `build`, `package`, `image`, `flash`. It is the right place for build
orchestration because it can read the same manifests, run the right toolchain
and package artifacts without shelling out to a second build language.

## 2. Why not one Cargo feature per board

Cargo features are additive and unified across a workspace. A matrix of 200
board features would let `cargo test --all-features` enable several boards at
once and compile mutually exclusive pin mappings into one binary.

Board selection is therefore a **build-time input**, not an additive feature:

```sh
OT_BOARD=heltec-v4 cargo build -p oximesh-fw-esp32s3
```

`xtask` sets `OT_BOARD`, picks the target and toolchain, and passes the
capability features from the manifest. The firmware crate's `build.rs` reads
`OT_BOARD`, emits a board-specific `cfg` (`oximesh_board_*`) and marks the
variable for rebuilds. The binary then compiles only the selected board setup;
the other boards' pin maps, peripherals and init code are not linked.

This mirrors PlatformIO: one `pio run -e <env>` produces one binary for one
board. Use `cargo xtask build --board <name>` rather than a bare `cargo build`,
and changing `OT_BOARD` for the same target forces a rebuild of the firmware
crate.

## 3. Two kinds of variants

### Hardware variants

Different pins, radio, display, PA, GPS, flash or bootloader. These belong in a
board manifest and a small board module when the hardware needs custom init.

Examples: Heltec V3, Heltec V4, Wio Tracker L1, T-Deck, X1.

### Build variants

Same hardware, different feature gates: `persona-rnode`, `ble`/`ble-s140`,
`wifi`, `module-*`, `crash-capture`, display/sensor choices, and sizing such
as `nodes-50`/`nodes-60` (the C++ `-DMAX_NUM_NODES`). See
`docs/architecture/overview.md` §6 for the real list.

Today these are passed with `cargo xtask build --board <name> --features a,b`
and merged with the manifest's `features`. Named profiles are **planned, not
implemented**: there is no `profiles/` directory and no `--profile` flag. The
intended shape is:

```toml
# profiles/jenny.toml
features = ["persona-oxicore", "rnode", "display"]
```

`xtask build --board heltec-v4 --profile jenny` would merge the board manifest
and the profile, then invoke Cargo once, replacing `build-nexus.sh`.

## 4. Board manifest

The first schema is intentionally small. It records what the firmware needs to
choose a target and initialize the board.

```toml
name = "heltec-v4"
display_name = "Heltec V4"
aliases = []                   # optional: other names, e.g. a product name
mcu = "esp32s3"
target = "xtensa-esp32s3-none-elf"
firmware_crate = "oximesh-fw-esp32s3"
flash_tool = "espflash"
flash_size = "16mb"
ble = "nimble"
display = "tft"
gps = true
psram = true
external_flash = false
features = ["display-tft"]

[radio]
kind = "sx1262"
cs = 8
sck = 9
mosi = 10
miso = 11
reset = 12
busy = 13
dio1 = 14
dio2_rf_switch = true
tcxo_voltage_mv = 1800
dcdc = true
rx_boost = true

[radio.frontend]
# DIO2 drives the GC1109/KCT8103L TX/RX select pins, so they have no
# manifest keys.
kind = "gc1109-kct8103l"
pa_power = 7
pa_enable = 2

[pins]
button = 0
battery = 1
vext = 36
```

`aliases` are other names for the board: every command that takes a board
name takes them too (`--board`, `--boards`, `build-oximesh.sh --targets`),
and `cargo xtask release` and `build-oximesh.sh` copy each image under every
alias as well, with any variant and defaults suffix (`oximesh-derpywatt-s3-spain-…`
beside `oximesh-cutretech-esp32s3-lr2021-spain-…`; the same bytes).
Names and aliases share one namespace: lowercase letters, digits and `-`,
each used once across all boards.

Pin values are either an integer (ESP32 GPIO number) or a string (nRF52 port
pin such as `"P1_14"`). That keeps one schema for both MCU families.

This is a trimmed copy of `boards/esp/heltec-v4/board.toml`; the schema is
`BoardManifest` in `xtask/src/board.rs`. Other fields it accepts:
`display_detect`, `softdevice`, `[radio]` `rxen`/`txen`/`ant_sw`/`power_en`,
and `[[i2c]]` buses with `devices`. `[radio.frontend]` only has `kind`,
`pa_power` and `pa_enable`. The schema does not use `deny_unknown_fields`, so
a misspelt or extra key is silently ignored.

Manifests in `boards/` today: `heltec-v3`, `heltec-v4`, `seeed-xiao-s3`
(ESP32-S3); `seeed-wio-tracker-l1`, `nrf52-promicro-diy-sx1262` (nRF52840).
Every nRF board carries `features = ["nodes-50"]` (Jenny, 2026-12-06; was
`nodes-60`), which leaves RAM for the 8-packet RNode host queue.

Note that the firmware does not read the pins from the manifest. `xtask` only
sets `OT_BOARD` and the features; the firmware's `build.rs` turns `OT_BOARD`
into a `cfg`, and the pin numbers are written in the firmware crate. Keep the
two in sync by hand.

## 5. From manifest to code

Phase 0 keeps one firmware crate per MCU family:

```text
oximesh-fw-esp32s3  ->  heltec-v3, heltec-v4, seeed-xiao-s3
oximesh-fw-nrf52    ->  seeed-wio-tracker-l1, nrf52-promicro-diy-sx1262
```

The board module does three things:

1. Selects the pins and peripherals from the manifest.
2. Provides the board `InterfaceVariant` for `lora-phy` (reset, BUSY, DIO1,
   RF switch/PA).
3. Adds board-specific initialization that a generic pin map cannot express
   (V4 PA sequencing, display reset, GPS power).

Most simple variants will only need the manifest and a generated/declarative
board module. Unusual boards get a hand-written module in the firmware crate.

A later `xtask boards gen` can emit a checked-in `oximesh-board-defs` crate from the
manifests. That is deliberately deferred until the first three boards prove the
schema.

## 6. CLI target

Implemented (`xtask/src/main.rs`):

```sh
cargo xtask oracle
cargo xtask proto
cargo xtask prefs <dir>
cargo xtask boards
cargo xtask build --board heltec-v4 [--features a,b] [--release] \
    [--nexus-channel <name>] [--nexus-channel2 <name>] [--dry-run]
cargo xtask package --board seeed-wio-tracker-l1 [--release]
cargo xtask image --board heltec-v4 [--release] [--dry-run]
cargo xtask flash --board heltec-v4 [--port /dev/ttyACM0] [--artifact <path>] \
    [--release] [--dry-run]
```

Planned, not implemented:

```sh
cargo xtask build --board heltec-v4 --profile jenny
cargo xtask monitor --board heltec-v4 --port /dev/ttyACM0
cargo xtask matrix
cargo xtask doctor
```

Mapping:

| PlatformIO | oximesh |
|---|---|
| `platformio.ini` `[env:...]` | `boards/<name>.toml` |
| `variant.h` / `variant.cpp` | manifest pins + board module |
| `build_flags` / `-D` | Cargo features + `OT_BOARD` |
| `board_build.partitions` | hard-coded offset in the firmware (no CSV yet) |
| `pio run -e env` | `xtask build --board name` |
| `pio run -t upload` | `xtask flash --board name` |
| `pio device monitor` | `xtask monitor --board name` (planned) |
| `build-nexus.sh` profiles | `profiles/*.toml` (planned) |
| `generate_ci_matrix.py` | `xtask matrix` (planned) |

## 7. Artifacts

`xtask build` copies the ELF to a predictable tree. On nRF52 it also runs the
packaging step. On ESP32-S3 the `.bin` files come from a separate
`xtask image` run:

```text
out/
  heltec-v3/release/
    firmware.elf          # xtask build
    firmware-app.bin      # xtask image
    firmware-factory.bin  # xtask image (merged, --skip-padding)
  seeed-wio-tracker-l1/release/
    firmware.elf
    firmware.bin
    firmware.hex
    firmware.uf2      # app-only nRF52840 UF2, family 0xADA52840
    firmware.zip      # Adafruit/S140 DFU package
```

nRF52 packaging is generated by `xtask build` and can be rerun with
`xtask package --board <name> --release`. The UF2 and DFU package contain the
application only; the bootloader and SoftDevice are not replaced.

On the Heltec V3 the espflash default `firmware-factory.bin` does not boot;
first installs use `scripts/make-esp32-boot-image.py`, which takes the
bootloader and partition table from a known-good Nexus factory image and puts
the pinned OTA loader into `app1` (see `docs/hardware-bringup.md`). Updates
afterwards only need `firmware-app.bin`: over USB at `0x10000`, or over Wi-Fi
with `meshtastic --host <ip> --ota-update firmware-app.bin` (loader or A/B
mode).

## 8. Toolchains

- nRF52: stable Rust + `thumbv7em-none-eabihf`; `probe-rs` or UF2/DFU.
- ESP32-S3: esp-rs Xtensa toolchain (`espup`); `espflash`.
- Host tests: stable Rust, no embedded target needed.
- Protobuf generation: `protoc` and `cargo xtask proto`.

A planned `xtask doctor` would check all of these and print the exact missing
command, replacing the PlatformIO platform/package install surprises. It does
not exist yet.

## 9. CI

*Planned. There is no CI configuration in the repository; the local
equivalent of the host job is `scripts/check.sh`.*

- One host job: format, clippy, tests.
- One build job per board/profile pair from `xtask matrix`.
- Cache the Cargo target directory and the Xtensa/esp toolchain.
- Optional hardware job on a self-hosted runner for the boards that are
  physically connected.

## 10. Phases

1. Manifests for V3, V4 and Wio L1; `cargo xtask boards` validation.
2. `xtask build` for one board per MCU family.
3. `xtask flash` and `xtask monitor`.
4. Profiles (`javi`, `jenny`, `jenwan`, ...).
5. `xtask matrix` and CI.
6. `xtask boards gen` only if the manifest-to-code duplication becomes painful.

## 11. Current status

Updated 2026-11-28.

Implemented:

- `boards/<family>/<name>/board.toml` for Heltec V3, Heltec V4, Seeed XIAO ESP32S3, Seeed Wio
  Tracker L1 and the nRF52 ProMicro DIY SX1262
- `[[i2c]]` sections in the V3, XIAO S3, Wio L1 and ProMicro manifests
  (validated by `xtask boards`; the firmware does not read them)
- `cargo xtask boards` validation
- `cargo xtask build --board ...` with feature merge, ESP toolchain selection,
  `--release`, `--dry-run`, Nexus channel overrides and per-board artifacts
  under `out/`
- `cargo xtask image --board ...` for ESP32 app and factory `.bin` images
- nRF52 UF2 and Adafruit DFU packaging (`xtask package`, also run by
  `xtask build`; 5e26d3b)
- `cargo xtask flash --board ...` with tool selection and `--dry-run`

Still needed:

- profile files (`jenny`, `javi`, ...) and `--profile`
- `xtask monitor`, `xtask matrix`, `xtask doctor`
- partition tables per board instead of the hard-coded ESP offset
- CI (none exists; only `scripts/check.sh`)
- hardware TX/RX verification on the boards not yet bench-tested
