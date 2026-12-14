# Station G3

ESP32-S3 (16 MB flash, octal PSRAM) · SX1262 (TCXO 1.8 V) feeding a ~31 dBm
PA · 128x64 SH1107 OLED · Grove GPS socket. Same pins as the G2
(`station_common.h`). C++ env `station-g3`.

Status: runs on hardware since 2026-12-12 (one Station G3, Wi-Fi OTA from
C++ Nexus 2.8.301 to OxiMesh `c99036e`: the release set, then the release
set plus RNode, MeshBeacon and MeshCore remote admin). Config, keys,
channels and the PA/LNA state came over unchanged; the radio receives.
Not yet checked: transmit through the PA (it was OFF on that node), GPS,
the display, RNode with a host.

## Quirks

- Octal PSRAM is brought up at boot (`psram_mode = "octal"`) and holds
  the node table (C++'s count for the flash size) and, with
  `psram-buffers`, the node's larger buffers (traffic stats, MQTT queue,
  text backlog, packet history). With `nodes-in-psram` the internal table
  is only a 16-peer fallback for a PSRAM that failed; the buffers then go
  to the heap. Both features are on since 2026-12-12: they give the main
  stack about 22.6 KB back (Station G3 release, measured). On hardware
  (2026-12-12): PSRAM up with 8 MB, and the main stack's low-water mark
  after the heavy Nexus commands was 41.0 KB free on the release set and
  31.3 KB with RNode, MeshBeacon and remote admin (`RAM`).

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

