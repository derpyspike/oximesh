# Board manifests

One folder per board, grouped by chip family:

```
boards/
  esp/<name>/board.toml   ESP32-S3 boards
  esp/<name>/README.md    what the board has, status, quirks
  nrf/<name>/board.toml   nRF52840 boards
  nrf/<name>/README.md
```

The folder name is the board's stable name (`--targets`, `OT_BOARD`); it
must match `name` in its `board.toml`, and the family folder must match its
`mcu`. `aliases = ["…"]` gives a board other names (a product name, say):
they work wherever the name does, and release images are copied under each
one too (`cutretech-esp32s3-lr2021` is also `derpywatt-s3`). Each board's README records where its pins come from, what has been
tested and the quirks learned on hardware.

Each `board.toml` is the Rust-side equivalent of a PlatformIO
`[env:...]` section plus `variant.h`:

- target and firmware crate;
- MCU, radio, display, BLE, GPS, PSRAM and external-flash capabilities;
- radio and front-end pins;
- optional board pins used by the UI, GPS and power paths;
- features passed to Cargo: capabilities such as `display-tft`, and sizing
  such as `nodes-50` (every board's internal-RAM table holds 50 nodes; the
  nRF boards gave up `nodes-60` on 2026-12-06 for the RNode host queue's
  RAM). Boards with PSRAM add `nodes-in-psram` and keep `psram_nodes` there
  instead (250 or 200 per board, as C++; the V3 has no PSRAM).

Run `cargo xtask boards` to validate and list them.

## Pin values

- ESP32-S3 boards use integer GPIO numbers.
- nRF52840 boards use port names such as `"P1_14"`.

The manifest is not compiled into the firmware and is not a runtime
configuration file. `cargo xtask` reads it on the host: `build`, `image`
and `flash` use the target, firmware crate, flash size and flash tool
directly, and `build` passes two things on to Cargo:

- the board name as `OT_BOARD`, which the firmware crate's `build.rs` turns
  into a `oximesh_board_*` cfg (for example `oximesh_board_heltec_v3` or
  `oximesh_board_wio_l1`);
- the manifest's `features` list, merged with any `--features` given on the
  command line.

The pins used at run time are hardcoded per board in the firmware crates,
selected by that cfg. The pin values here document the board and are checked
by `cargo xtask boards` (TOML syntax, required fields, known flash tool, BLE
stack and display, I2C buses and addresses, features and non-empty pins), but
changing one does not change the firmware. Keep the manifest and the firmware
in step by hand. Unknown keys are ignored without an error.

## Schema

See `docs/architecture/build-system.md` for the full explanation and
`xtask/src/board.rs` for the authoritative field list.
