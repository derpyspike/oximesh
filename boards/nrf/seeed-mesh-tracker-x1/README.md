# Seeed SenseCAP Mesh-Tracker X1

nRF52840 · LR2021 (TCXO 1.6 V, IRQ on DIO8, no DIO RF switch) · GPS (115200
baud) · DRV2605 haptic driver · SPA06 pressure sensor · no screen. C++ env
`seeed_mesh_tracker_X1`.

Status: runs on Jenny's X1 (2026-12-02): Meshtastic, OxiCore, the
MeshCore app over BLE (`meshcore-app`), buzzer and RGB LED.

## Quirks

- The radio is the LR2021 driver in the vendored `lora-phy` (written from
  RadioLib 7.7.1), through `MeshtasticRadio::from_kind`: LoRa only, the LF
  PA up to 22 dBm (C++ `LR2021_MAX_POWER`), RX boost 7 as Meshtastic.
- Frames go out with the long interleaver at 4/5, 4/6 and 4/8 (4/7 has
  none), as C++ `LR20x0Interface` (`setCodingRate(cr, cr != 7)`, upstream
  Meshtastic too). Received frames carry their coding rate in the header.
- `initVariant`'s lines are held from boot through `[hold]`. GPS enable is
  driven on (C++ starts it off and lets the GPS code switch it).
- The button (P0.06, active high with a pull-down) works as C++ without a
  screen: two presses send our position (or NodeInfo without one), three
  switch the GPS off/on, four mute the external notification, and a 4 s
  hold (30 s after boot or later) shuts down.
- The buzzer (P0.25, PWM, as C++ `PIN_BUZZER`) plays the Nexus `BELL` and
  ringtone melodies and the boot, shutdown and GPS sounds.
- 50 nodes, as every nRF board since 673ce3f (C++ keeps 60): the RAM went
  to the RNode host queue.
- The 8 MB GD25Q64C QSPI flash holds Nexus `EXT` storage, as on the Wio. Its
  rail (P0.15) is switched on and given 100 ms before the JEDEC probe, as
  C++ `PIN_QSPI_POWER`.

- The sensor I2C bus (P1.15/P1.14, 100 kHz, internal pull-ups as Adafruit's
  Wire) carries the **DRV2605** vibration motor driver and the **SPA06**
  temperature/pressure sensor. The DRV2605 is powered (P1.05) and set up
  at boot as C++ `main.cpp` (LRA); the external notification module
  drives it as its output 1 (`alert_message_vibra`, `alert_bell_vibra`,
  the C++ alert waveform). The SPA06 is configured as C++
  `SPA06Sensor` (8x oversampling, 1 Hz, continuous) and feeds
  environment telemetry.

## Not yet

- Hardware checks the driver flags as unverified: warm-sleep retention and
  the TCXO start time.
- A buzzer melody on message alerts (`alert_message_buzzer`).
