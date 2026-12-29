# nRF52 ProMicro DIY SX1262 (No Screen)

The same board and pins as `nrf52-promicro-diy-sx1262`, built without the
display, as C++ env `nrf52_promicro_diy_sx1262-noscreen` (which differs from
the base env only by `MESHTASTIC_EXCLUDE_DISPLAY/SCREEN`).

Status: runs on Jenny's no-screen ProMicro (2026-12-11, image `d8e1fb5`),
as the screen build does on hers.

## Quirks

- PIN_3V3_EN (P0.13) is driven high at boot, as C++ `initVariant`.
- Modules with a TCXO or with a crystal both work, as C++ `TCXO_OPTIONAL`:
  the first radio start tries the TCXO and takes the crystal if it does not
  start. `/nexus HW` shows which one it has.
- Battery on P0.31 with C++'s 1.73 divider.
- The radio is fixed to SX1262, as this C++ env; `nrf52-promicro-diy-tcxo`
  is the board that probes for the module at boot.
- The user button works as C++ without a screen: two presses send our
  position (or NodeInfo without one), three switch the GPS off/on, four
  mute the external notification, and a 4 s hold (30 s after boot or
  later) shuts down.
