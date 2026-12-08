# Seeed XIAO ESP32-S3 NiceRF LR2021

Seeed XIAO ESP32-S3 (8 MB flash, octal PSRAM) · NiceRF LR2021 module on the
XIAO LR1121 kit's pads (sub-GHz used; IRQ on DIO9, TCXO 3.3 V, RF switch on
DIO5-8) · optional SSD1306 on SDA 7 / SCL 8 · no GPS. C++ env
`diy-seeed-xiao-s3-nicerf-lr2021` ("Javi LR2021", hw_model SEEED_XIAO_S3).

Status: runs on hardware (Javi, 2026-12-08). Radio settings and RF switch are the
CutreTech LR2021's (same module, same rfswitch.h); only the pins differ.

## Quirks

- Radio on GPIO43/44 (the XIAO's UART0 pads), so the console is native USB
  only.
- Button on GPIO21 with a pull-up and the status LED on GPIO48 (active high),
  as C++. GPIO21 is also the XIAO's orange LED, so it may light while the
  button is held.
- The node table (200) and the satellite lists (250 each) live in PSRAM; a
  16-peer internal fallback if PSRAM fails.
- Sub-GHz only.
