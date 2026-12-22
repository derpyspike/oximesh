# Heltec WiFi LoRa 32 V4 (OLED)

ESP32-S3 (16 MB flash, PSRAM) · SX1262 (TCXO 1.8 V, DIO2 RF switch) behind
a GC1109 or KCT8103L front end · SSD1315 OLED (SSD1306-compatible) · L76K
GPS · Wi-Fi and BLE (NimBLE).

- **Pins from:** Nexus `variants/esp32s3/heltec_v4/variant.h` and the
  `[env:heltec-v4]` flags (`HELTEC_V4_OLED`). The TFT V4 (`heltec-v4-tft`)
  is a different board.
- **Status:** on the bench from 2026-11-29 (`/dev/ttyACM0`, native USB).
- **Build:** `./build-oximesh.sh jenny --targets heltec-v4`.
- **Flash:** the factory image (bootloader, the C++ 16 MB partition table
  from `partitions.csv`, app) at 0x0 on an erased chip; later updates
  app-only at 0x10000 or over Wi-Fi OTA.

## Front end and TX power

- The front end is told apart at boot, as C++ `LoRaFEMInterface::init`:
  with VFEM (GPIO7) on, CSD (GPIO2) reads high on a KCT8103L (V4.3) and low
  on a GC1109. CSD then enables the chip; the GC1109's CPS (GPIO46) or the
  KCT8103L's CTX (GPIO5) follows TX/RX.
- The KCT8103L's receive LNA follows `lora.fem_lna_mode`, as in C++: on
  unless DISABLED, in which case CTX stays high in RX (bypass). `LNA` shows
  it, `SETLNA ON|OFF|BYPASS` sets and saves it. On a GC1109 both answer
  "Hardware does not support LNA control". New configs start ENABLED, but
  DISABLED is the proto's zero and older configs (C++ or OxiMesh) often have
  it saved: on a V4.3, check `LNA` after updating and run `SETLNA ON` if it
  shows BYPASS.
- The PA adds 7-13 dB. TX power goes through the detected chip's C++ gain
  curve (`powerConversion`) after the region's limit, so the configured
  power is what reaches the antenna. Without that, 22 dBm configured would
  leave at about 30 dBm.

## Quirks

- The LittleFS partition is at 0xC90000 (16 MB layout); 0x670000, where the
  8 MB boards keep it, is the second OTA slot here. Storage reads the
  partition table at boot.
- The phone API and logs share the native USB (`console = "usb"`): the
  app or `meshtastic --port /dev/ttyACM0` connects there.
- PSRAM (2 MiB, quad) is brought up at boot with a self-test and shown by
  `RAM`. It holds the node table (250 nodes like C++, `psram_nodes`; ~56 KB)
  and, once JenCore is on, the OxiCore repeater and companion with its
  contacts (~10 KB). It is not part of the heap (atomics do not work in
  ESP32-S3 PSRAM); only plain data is placed there. Should PSRAM fail, the
  table falls back to 16 internal slots.
