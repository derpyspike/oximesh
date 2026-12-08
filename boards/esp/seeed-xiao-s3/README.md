# Seeed XIAO ESP32S3 + SX1262 expansion

ESP32-S3 (8 MB flash, octal PSRAM) · SX1262 on the Wio-SX1262 expansion ·
optional 1.3" OLED · Wi-Fi and BLE (NimBLE).

- **Pins from:** Nexus `variants/esp32s3/seeed_xiao_s3/variant.h`, with
  Jenny's changes below.
- **Status:** runs on hardware (Arcanine, Wi-Fi OTA from C++ 2.8.301,
  2026-12-07). The node table (200) lives in PSRAM.

## Differences from C++ (Jenny, 2026-12-07)

- **Two status LEDs blinking together**: the XIAO's orange LED on GPIO21
  (active low) and the Wio kit's LED on GPIO48 (active high, C++
  `LED_POWER`). Heartbeat on battery, charge pattern on external power
  (`oximesh_node::status_led`). C++ drives only GPIO48.
- **Button on D0 (GPIO1)**, since GPIO21 is the LED. C++ has it on GPIO21.
- **No GPS**: D0 was the L76K standby pin in C++; the GPS module and its
  pins are left out.
