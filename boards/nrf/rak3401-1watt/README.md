# RAK3401 1W

RAK3401 (nRF52840) + RAK13302 1 W LoRa module (SX1262 + PA) on SPI1 · no
screen. C++ env `rak3401-1watt`.

Status: runs on Jenny's RAK3401 1W (2026-12-11, image `d8e1fb5`).

## Quirks

- The RAK13302 gain curve (C++ `TX_GAIN_LORA`, 22 points) is the manifest
  `tx_gain`, so the node subtracts the PA's gain before setting the SX1262,
  as C++ `limitPower`.
- Rails held high from boot: PIN_3V3_EN (P1.02) and SX126X_POWER_EN (P0.21).
- The IS25LP080D flash shares the radio's SPI1 pins and is not used.
- The RAK13302 is sold for 868 and for 915 MHz: other SAW filters, one before
  the PA and one in the receive path (RAK's schematic). On Jenny's board
  JenWAN's ESP915 joined, but about 36 dB weaker than other nodes in the same
  place (2026-12-28), which an 868 MHz module would explain. Use the 915 MHz
  one for ESP915.
