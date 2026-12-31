# Seeed Wio-LR2021 Dev Kit

The Seeed [Wio-LR2021 Dev Kit](https://wiki.seeedstudio.com/wio_lr2021_dev_kit_getting_started/):
an ESP32-S3R8 with 8 MB octal PSRAM, 16 MB QIO flash and native USB, and
Seeed's Wio-LR2021 module — an LR2021 with its 32 MHz TCXO and RF switch
inside the module. A 128x64 CH1116 OLED at `0x3D`, a PCA9535 I/O expander at
`0x21`, a USER button on GPIO46 and a camera/audio Media HAT complete it.

## Pins

From Seeed's Zephyr board definition
([commit 6535dc58](https://github.com/DavidDu-Seeed/wio-lr2021-dev-kit-zephyr/tree/6535dc58cb4343dafaf514491f1dc7d77617359b/boards/seeed/wio_lr2021_dev_kit)),
cross-checked on hardware in GATE0's LR2021-LoRa board baseline
(`docs/wio-lr2021-board.md`, WDM-001):

| Function | Connection |
| --- | --- |
| LR2021 SPI | SCK GPIO4, MISO GPIO5, MOSI GPIO6, NSS GPIO40 (active low) |
| LR2021 BUSY | GPIO7 (pull-up: high while the radio is in reset) |
| LR2021 IRQ | module DIO8 to GPIO45 (a strapping pin) |
| LR2021 reset | **PCA9535 P13**, active low — no GPIO |
| TCXO | the radio's VTCXO at 3.3 V, 3 ms startup |
| I2C | SDA GPIO47, SCL GPIO48: the expander at `0x21`, the OLED at `0x3D` |
| OLED | rail enable P03 (active high, 100 ms startup), reset P05 (active low) |
| Button | USER on GPIO46, 10 k pull-up (a strapping pin) |
| User LED | expander P06, active low (not wired to the firmware yet) |
| Battery voltage | ADC1 on GPIO8, 2:1 divider enabled by expander P10 (active high) |
| Camera/audio rails | expander P01/P02, driven off |

The radio and OLED resets and the OLED rail sit behind the expander, whose
lines all come up as inputs at power-on. Before the I2C scan, the firmware
asserts radio reset, holds the OLED in reset while its rail starts up, then
releases the OLED reset. It leaves the camera and audio rails off. Each radio
reset pulse configures P13 as an output again, so a transient I2C failure
during boot can be recovered when the radio starts.

## Quirks

- The module's RF switch needs no host lines: the only DIO wired out is
  DIO8 (the IRQ), so the manifest passes an empty RF-switch table.
- The panel is a CH1116 driven as the SH1106 the Wio L1 has (page
  addressing, the two-column RAM offset), as Seeed's Zephyr does.
- GPIO45 and GPIO46 are strapping pins. To enter download mode manually, hold
  BOOT (GPIO0) and USER (GPIO46), press and release RESET, then release BOOT
  and USER. [Seeed's strapping pin table](https://wiki.seeedstudio.com/wio_lr2021_dev_kit_getting_started/#strapping-pins)

## Status

- 2026-12-22: brought up on hardware (build df3f218, the `-spain` release
  image). The expander init, the LR2021 behind the PCA9535 reset (SFNarrow
  RX/TX on 869.618 MHz), the CH1116 as an SH1106 (drawing correctly,
  confirmed on the panel) and the USB and BLE phone APIs all run; the phone
  API answers `meshtastic --info` over USB. The user LED (P06) remains
  unimplemented.
- The battery monitor samples at startup and once a minute, publishing
  voltage and estimated charge in device telemetry. With USB connected
  and no cell fitted, the charger can still produce a voltage reading.
