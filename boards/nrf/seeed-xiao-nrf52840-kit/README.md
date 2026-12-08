# Seeed XIAO nRF52840 Kit

XIAO nRF52840 + Wio-SX1262 · L76K GPS · 2 MB QSPI flash (P25Q16H) · no
screen. C++ env `seeed_xiao_nrf52840_kit` (MAX_NUM_NODES 60).

Status: builds; not yet run on hardware.

## Quirks

- Pins are C++'s D-pins through `variant.cpp`'s `g_ADigitalPinMap`.
- LEDs are common anode (`LED_STATE_ON 0`): `led_active_low`.
- Battery: x3 divider switched on by P0.14 **low** (`ADC_CTRL_ENABLED LOW`).
- HICHG (P0.13) is held low: 100 mA charging, as C++.
- The `_i2c` and BTB envs move pins; only the default kit is described here.
