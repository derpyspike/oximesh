# The LEDs

What the lights on an OxiMesh node mean. There are two kinds of board: the
ones with a plain status LED, and the Mesh-Tracker X1, whose RGB LED shows
more in colour. The rules live in
[`crates/oximesh-node/src/status_led.rs`](../crates/oximesh-node/src/status_led.rs),
with host tests for every pattern.

- [Boards with one status LED](#boards-with-one-status-led)
- [The Mesh-Tracker X1's RGB LED](#the-mesh-tracker-x1s-rgb-led)
- [The notification LED](#the-notification-led)
- [Which board has what](#which-board-has-what)
- [Not from the firmware](#not-from-the-firmware)

## Boards with one status LED

The status LED only ever shows power. Nothing else uses it: no radio
activity, no messages.

| What you see | Meaning |
|---|---|
| A very short flash once a second (5 ms) | Running on battery. This is the heartbeat: the node is alive. |
| 1 s on, 1 s off | External power, battery charging. |
| Mostly on: 800 ms on, 200 ms off | External power, battery full (100 %). |
| Dark, no flash at all | The node is not running (switched off or in deep sleep). |

The heartbeat is that short on purpose: it is visible in the dark and costs
almost no battery.

**How the node knows it is on external power.** The T1000-E has pins that
say so (power present, charging). Every other board has none, so a battery
reading above 4.2 V counts as external power. Two things follow:

- A node with no battery on USB may show the heartbeat rather than a
  charging pattern, depending on what its battery input reads.
- "Full" needs the battery level at 100 %; until then the LED shows
  "charging".

A board with two status LEDs (the XIAO ESP32-S3: its own orange LED and the
Wio kit's) blinks both in step.

## The Mesh-Tracker X1's RGB LED

The X1 has one RGB LED and shows everything on it, in colour. When several
things happen at once, the one higher in this list wins:

1. fault
2. transmitting
3. received frame
4. power

### Power (the background pattern)

| What you see | Meaning |
|---|---|
| Lavender flash once a second (5 ms) | Running on battery: the heartbeat. |
| Lavender heartbeat with a red flash in between (50 ms, every 2 s) | Battery below 3.4 V. |
| Amber, 1 s on, 1 s off | External power, charging. |
| Green, 800 ms on, 200 ms off | External power, battery full. |

Amber and green are dimmed to 30 % so they do not glare. The X1 has
power-detect pins, so it does not have to guess from the voltage.

### Radio

| What you see | Meaning |
|---|---|
| Blue, for as long as it lasts | The node is transmitting. |
| Cyan flash (50 ms) | A frame was received that the node had not heard before (or cannot decode). |
| Yellow flash (50 ms) | A frame the node had already heard: a duplicate. |
| Green flash (50 ms) | One of the node's own packets, repeated by another node. Somebody relayed you. |

A received frame first flashes cyan; if the node then finds it to be a
duplicate or its own packet coming back, the flash changes to yellow or
green a few milliseconds later.

### Faults

| What you see | Meaning |
|---|---|
| Magenta flash (50 ms) every 2 s | `/nexus FAULTS` lists something: a subsystem (radio, storage, a sensor…) is not well, or the node restarted after a crash. Ask the node with `/nexus-local FAULTS`. |

The magenta flash sits in the dark gap of whatever power pattern is
showing, and it outranks TX and RX, so it is never hidden.

## The notification LED

Some boards have a second LED for alerts. It belongs to the Meshtastic
*External Notification* module and follows that module's settings in the
app (alert on message, alert on bell, how long). It is dark unless the
module is enabled.

The X1 has no notification LED; its alerts go to the vibration motor. The
ESP32-S3 release images have no notification output.

## Which board has what

| Board | Status LED | Notification LED |
|---|---|---|
| Mesh-Tracker X1 | RGB, as above | — (vibration motor) |
| Tracker T1000-E | ✅ (with power-detect pins) | — |
| Wio Tracker L1 | ✅ | ✅ |
| RAK3401 1W, RAK WisMesh Tag | ✅ green | ✅ blue |
| ProMicro boards (SX1262, no-screen, TCXO, NiceRF LR2021) | ✅ | — |
| XIAO nRF52840 Kit, XIAO nRF52840 NiceRF LR2021 | ✅ green | — |
| XIAO ESP32-S3 | ✅ two, in step | — |
| XIAO ESP32-S3 NiceRF LR2021 | ✅ | — |
| CutreTech ESP32-S3, CutreTech ESP32-S3 LR2021 | ✅ orange (the XIAO's) | — |
| Heltec V3, Heltec V4, Vision Master E290, Station G2, Station G3 | — | — |

On the boards in the last row the firmware drives no LED; the screen shows
the state.

## Not from the firmware

- **Charger and power LEDs** wired straight to the charging chip or the
  supply (on many ProMicro and XIAO boards) light on their own; OxiMesh
  cannot change them.
- **The bootloader** has its own patterns (for example after a double-tap
  on reset on nRF52 boards); those are the bootloader's, not OxiMesh's.
- **Debug builds** with the `panic-led` feature blink the LED forever after
  a crash (5 blinks for a panic, 10 for a HardFault) instead of restarting.
  No release image has it.
