# RAK WisMesh Tag

RAK4630 (nRF52840 + SX1262) · GPS · buzzer · two buttons · no screen. C++
env `rak_wismeshtag`.

Status: runs on hardware (Jenny, confirmed 2026-12-08).

## Quirks

- Two rails held high from boot: PIN_3V3_EN (P1.02) and the radio's
  SX126X_POWER_EN (P1.05).
- C++ also names P1.02 `PIN_GPS_EN`; here it is only the rail, so GPS power
  saving can never cut 3V3 for the whole board.
- Battery on P0.05 (A0), divider 1.73.
- The user button works as C++ without a screen: two presses send our
  position (or NodeInfo without one), three switch the GPS off/on, four
  mute the external notification, and a 4 s hold (30 s after boot or
  later) shuts down.

## Not yet

- The second button (P0.12), the low-VDD System OFF, and C++'s OCV table.
