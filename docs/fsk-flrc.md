# FSK and FLRC (`SETFSK`, `SETFLRC`)

Both commands move the whole mesh link off LoRa. It keeps its frequency and
power; the LoRa config stays as it was and comes back with `SETFSK OFF`
(or `SETFLRC OFF`) or a reboot, since the setting lives in RAM only. The
change happens 5 s after the command, so the reply still goes out on the old
link.

While it is on, Meshtastic, OxiCore and OxiRNode share the link and frames
are told apart by their content. TIER detectors pause. **Only nodes on the
same modem with the same settings hear each other.**

| | Radios | Command |
|---|---|---|
| FSK | SX1262, LR2021 | `SETFSK <kbps> [deviation kHz] [RX bandwidth kHz] [preamble bits]` |
| FLRC | LR2021 | `SETFLRC <kbps> <cr 2\|3\|4> [bt 0\|1\|2] [preamble bits]` |

`SETFSK` alone shows what is on, `LRS` the details.

## FSK

| | SX1262 | LR2021 |
|---|---|---|
| Bit rate | 0.6 to 300 kbps | 0.5 to 2000 kbps |
| Deviation | 1.5 to 200 kHz | 0.6 to 500 kHz |
| RX bandwidth | 4.8 to 467 kHz | 4.8 to 3076 kHz |

- Without a deviation it is half the bit rate (25 kHz under 3 kbps).
- The signal is about `bit rate + 2 x deviation` wide: `SETFSK 50` takes up
  100 kHz. A narrower RX bandwidth is widened to the next filter that holds
  it. Check that the width fits the band you are in.
- An SX1262 can't make every bit rate exactly (300 kbps is really 300.029).
  An LR2021 uses the same real rate up to 300 kbps, or it would lose the
  SX1262's long packets. A C++ LR2021 doesn't: with those, use rates that
  divide evenly, such as 50, 100, 200 or 250 kbps.
- Set the same bit rate **and** deviation on every node.

The wire format is C++ Nexus's, the same on every chip: sync word
`2D 4B D4 93`, preamble of at least 32 bits, a length byte, CRC-16 (start
`1D0F`, polynomial `1021`, inverted), no whitening, no pulse shaping.

Every ESP32-S3 image has FSK. On nRF it is the firmware feature `gfsk`, in
the images that keep at least 1.5 KB of flash free with it. Without:

| Board | Images without FSK |
|---|---|
| XIAO nRF52840 NiceRF LR2021 | `-oxicore-rnode-all` |
| Wio Tracker L1 | `-oxicore-rnode-all` |
| ProMicro TCXO | all |
| T1000-E | all: its LR1110 driver has no FSK |

## Listening before sending

FSK and FLRC have no channel activity detection. A node measures the signal
strength instead and waits while it is 10 dB over the noise floor (or the
modem's sensitivity, whichever is higher), as C++ does. SNR isn't measured
either; relays weigh their delay by one estimated from the signal strength.

OxiMesh counts the length byte in FSK's air time; C++ leaves it out.
