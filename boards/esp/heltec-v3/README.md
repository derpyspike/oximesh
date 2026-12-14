# Heltec WiFi LoRa 32 V3

ESP32-S3 (8 MB flash, no PSRAM) · SX1262 (TCXO 1.8 V, DIO2 RF switch) ·
SSD1306 128×64 OLED · Wi-Fi and BLE (NimBLE).

- **Pins from:** Nexus `variants/esp32s3/heltec_v3/variant.h`.
- **Status:** main development board; built by default and tested on
  hardware (Jenny's "Machop🐱", `!1b2c3de4`).
- **Build:** `./build-oximesh.sh jenny --targets heltec-v3`.
- **Flash:** `espflash write-bin 0x10000 <app.bin>` over USB, or Wi-Fi OTA
  through the unified OTA loader (see `docs/`).

## Quirks

- `ADC_CTRL` (GPIO37) polarity differs between board revisions: the
  firmware reads its resting level at boot and drives the opposite only
  around each battery reading. Left on, the divider loads the charger and
  the red charge LED stays lit without a battery.
- `VEXT` (GPIO36) powers the OLED; the OLED needs its reset pulse (GPIO21).
- RAM is tight: the main stack is what `.data`/`.bss` leave free. Measure
  with `/nexus RAM` before adding statics.
