# CutreTech ESP32-S3

XIAO-ESP32S3-class board (8 MB flash, octal PSRAM) · E22 module (SX1262 or
SX1268) with RXEN on GPIO6 · no screen, no GPS. C++ env
`cutretech-esp32s3`, built as `EBYTE_ESP32_S3`.

Status: runs on hardware (Jenny, confirmed 2026-12-08).

## Quirks

- Octal PSRAM is brought up at boot (`psram_mode = "octal"`) and holds
  the node table (200, C++'s count for the flash size); if it fails, a
  16-peer internal table is used, as on the XIAO S3.

- Status LED on GPIO21 (the XIAO's orange LED, active low, C++
  `LED_POWER`): heartbeat on battery, charge pattern on external power.
- No button and no GPS (D0 is the battery pin).
- `max_power = 22`, ignoring the E22's PA, as C++.
- The SX1268 takes the same commands as the SX1262, so one driver serves
  both; the module's band decides the frequency range.
- Native USB console.

## Not yet

- The battery (GPIO1, x2): the ESP firmware does not read a battery
  without a divider switch yet.
- The LR2021 variants (`cutretech-esp32s3-lr2021`, `-e80-lr2021`) need the
  LR2021 driver.
