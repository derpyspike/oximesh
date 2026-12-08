# CutreTech ESP32-S3 LR2021

XIAO-ESP32S3-class board (8 MB flash, octal PSRAM) · NiceRF LR2021 module
(sub-GHz used; IRQ on DIO9, TCXO 3.3 V, RF switch on DIO5-8) · optional
SSD1306 on D6/D7 · no GPS. C++ env `cutretech-esp32s3-lr2021` (hw_model
SEEED_XIAO_S3).

Status: runs on hardware: Delcatty (RX/TX, TIER MADRID, OTA C++ <-> OxiMesh,
2026-12-07) and Cherubi (Wi-Fi OTA from C++ 2.8.301 with RNode and ADS-B,
2026-12-08). The first ESP32-S3 board with an LR2021: the radio settings and
RF switch are the ProMicro NiceRF LR2021's.

## Quirks

- Status LED on GPIO21 (the XIAO's orange LED, active low), button on D0
  (GPIO1), as C++.
- The node table (200) and the satellite lists (250 each) live in PSRAM; a
  16-peer internal fallback if PSRAM fails.
- Sub-GHz only. C++ holds DIO7 (the 2.4 GHz PA supply) high with a RadioLib
  patch; OxiMesh leaves it to the RF switch table.
- Native USB console.
