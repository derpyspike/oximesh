# Station G2

ESP32-S3 (16 MB flash, 8 MB octal PSRAM) · SX1262 (TCXO 1.8 V, DIO2 RF
switch) feeding an external PA · 128x64 SH1107 OLED · Grove GPS socket.
C++ env `station-g2`.

Status: runs on hardware (2026-12-02).

## Quirks

- Octal PSRAM is brought up at boot (`psram_mode = "octal"`) and holds
  the node table (C++'s count for the flash size); if it fails, the
  internal 50/100-node table is used. Untested on hardware so far.

- `max_power = 19`: C++ caps the SX1262 at 19 dBm so the external PA stays
  below saturation. There is no gain table (C++ `TX_GAIN_LORA` 0).
- The SH1107 runs on the SH1106 driver with C++'s `setSubtype(7)` settings:
  the library init sequence and column offset 0.
- Console and phone API on the native USB (`console = "usb"`).

