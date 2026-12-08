# Seeed SenseCAP T1000-E

nRF52840 · LR1110 (TCXO 1.6 V, RF switch on its DIO5-8) · AG3335 GPS
(115200 baud) · buzzer · no screen. C++ env `tracker-t1000-e`.

Status: runs on Jenny's T1000-E (from 2026-11-30).

## Quirks

- The radio is the LR1110 driver in the vendored `lora-phy`, through
  `MeshtasticRadio::from_kind`. Its PA follows RadioLib (and C++ on this
  board): low-power PA up to 14 dBm, high-power above (`PaSelection::Auto`,
  an OxiMesh addition), 22 dBm ceiling (C++ `LR1110_MAX_POWER`).
- The DIO RF-switch table is C++'s `rfswitch.h` as bit masks over DIO5..8
  (`[radio.rf_switch]`).
- `initVariant`'s lines are held from boot through `[hold]`: sensor and
  accelerometer power, sensor enable, buzzer enable, GPS VRTC and SLEEP_INT
  high, GPS RTC_INT low. GPS enable is active high and its reset is held
  released (low).
- Battery on P0.02 with the 2.0 divider.
- Frames go out with the long interleaver at 4/5, 4/6 and 4/8 (4/7 has
  none), as C++ `LR11x0Interface` (`setCodingRate(cr, cr != 7)`).
- The button (P0.06, active high with a pull-down) works as C++ without a
  screen: two presses send our position (or NodeInfo without one), three
  switch the GPS off/on, four mute the external notification, and a 4 s
  hold (30 s after boot or later) shuts down. C++'s button beeps are not
  played yet.

## Not yet

- Accelerometer (QMA6100P), light and temperature sensors, the GNSS scanner
  inside the LR1110.
