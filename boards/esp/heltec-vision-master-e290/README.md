# Heltec Vision Master E290

ESP32-S3R8 (8 MB flash, 8 MB octal PSRAM) · SX1262 (TCXO 1.8 V, DIO2 RF
switch) · 2.9" e-ink, 296x128 (DEPG0290BNS800) · no GPS. C++ env
`heltec-vision-master-e290`.

Status: runs on Jenny's E290 (2026-11-30) from its C++ flash as-is: octal
PSRAM (8 MB) holds the node table, the C++ LittleFS loads (249 nodes,
Nexus vault), Wi-Fi with its static IP, MQTT, BLE, radio TX/RX. The
e-ink (orientation, fast and full refreshes) and both buttons checked by
Jenny. After flashing, the board needs a manual reset to start the new
image.

## Flashing over C++

- The factory image carries C++'s `default_8MB.csv` and a DIO bootloader
  (C++'s bootloader on this module is DIO, 80 MHz; a QIO one boot-loops in
  the ROM). The phone API and logs are on the native USB port.
- C++ may have left `otadata` pointing at app1: erase it (`espflash
  erase-region 0xe000 0x2000`) so the bootloader starts app0.

## The e-ink screen

- Driven on its own SPI bus (SPI3: SCLK 2, MOSI 1, CS 3, DC 4, RES 5,
  BUSY 6) with GxEPD2's `GxEPD2_290_BN8` sequences: the panel's own full
  waveform, and C++'s experimental fast waveform and voltages for fast
  refreshes. VEXT (GPIO 18, high) powers it and is held from boot.
- Refreshes follow C++ `EInkDynamicDisplay`: the boot screen is drawn
  full; a button press or a new tab is a fast refresh (at most one a
  second, a skipped one comes back on the next frame); timed redraws are
  full and at most every 30 s; an unchanged picture is skipped (once
  redrawn full after fast ones); after 10 fast refreshes the next is full.
- The screens are the 128x64 OLED tabs drawn on a 148x64 canvas, each
  pixel doubled to fill the panel. C++ draws its native-resolution layout
  instead.
- Shown the way up C++ ships it (`DISPLAY_FLIP_SCREEN`, antenna up). The
  `flip_screen` setting is not honoured yet, on any OxiMesh board.
- The panel keeps its picture without power, so there is no screen
  timeout.

## Buttons

- BOOT (GPIO 0): next tab; held, the next channel's messages (as the other
  ESP boards).
- The second button (GPIO 21, C++ `ALT_BUTTON_PIN`): the previous tab
  (C++ `ALT_PRESS`). Its long press only closes C++'s banners and menus,
  which OxiMesh does not have.

## Not yet

- Battery (GPIO 7, `ADC_CTRL` GPIO 46 active high, x5.047): the ESP
  battery task only knows the V3/V4 wiring.
- C++'s ghost-pixel counting is off on this panel in C++ too; the async
  full refresh is awaited here instead of polled.
