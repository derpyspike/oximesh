# Station G3

ESP32-S3 (16 MB flash, octal PSRAM) · SX1262 (TCXO 1.8 V) feeding a ~31 dBm
PA · 128x64 SH1107 OLED · Grove GPS socket. Same pins as the G2
(`station_common.h`). C++ env `station-g3`.

Status: builds; not yet run on hardware.

## Quirks

- Octal PSRAM is brought up at boot (`psram_mode = "octal"`) and holds
  the node table (C++'s count for the flash size); if it fails, the
  internal 50/100-node table is used. Untested on hardware so far.

- `max_power = 19`: 19 dBm into the PA gives about 31 dBm at PA level 1
  (variant.h:8); C++ warns never to exceed 22.

## PA and LNA (`/nexus G3`, `/nexus FRONTEND`)

As C++ `NexusModule`: at boot, once the vault is loaded, each control pin
is latched low, read as an input with no pulls, and

- high (jumper PL1 / LNA-P fitted): DISABLED, never driven;
- low: OFF (PA Hi-Z input; LNA output high, bypassed), or ON when the
  vault's `nexus_variant_bits` says so (PA output high; LNA output low).

`G3 PA ON|OFF`, `G3 LNA ON|OFF|BYPASS` switch at once and stage the bits;
`/nexus SAVE` keeps them. `G3 REINIT` re-runs the boot detection;
`G3` / `G3 STATUS` shows both pins and the vault.

