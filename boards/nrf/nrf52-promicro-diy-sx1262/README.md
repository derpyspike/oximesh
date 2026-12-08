# DIY nRF52840 ProMicro + SX1262

nRF52840 ProMicro (nice!nano-style) · SX1262 module · optional SSD1306 ·
optional GPS · BLE (S140 v7 SoftDevice).

- **Pins from:** Nexus `variants/nrf52840/diy/nrf52_promicro_diy_sx1262/variant.h`.
- **Status:** runs on Jenny's ProMicro. The `-noscreen` build
  (`nrf52-promicro-diy-sx1262-noscreen`) is for boards without a display.
- **Flash:** UF2 only (copy the `.uf2` to the bootloader drive). Jenny's
  ProMicros mostly run the Adafruit nRF52 bootloader 0.10.0. No zip DFU.
