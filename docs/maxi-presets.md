# The Maxi presets: 1000 kHz at 863.525 MHz

Fast, wide presets for short links with a clear view, `PRESET <name>`.
**LR2021 only**: an SX1262 stops at 500 kHz and cannot read the coding rate.
OxiMesh only for now; C++ Nexus does not have them.

| Preset | SF | Speed |
|---|---|---|
| `MAXIPLAID` | 5 | 104 kbit/s |
| `MAXIPRO` | 6 | 62.5 kbit/s |
| `MAXIFAST` | 7 | 36.5 kbit/s |
| `MAXIMEDIUM` | 9 | 11.7 kbit/s |
| `MAXISLOW` | 11 | 3.6 kbit/s |
| `MAXILONG` | 12 | 2.0 kbit/s |

All are on 863.525 MHz (863.025 to 864.025 MHz) in region `EU_866`, with the
LR2021's long interleaver and convolutional 4/6 (coding rate 13, as `TIER CR`
counts). The speeds are calculated. The first builds (2026-12-26) had them on
865.000 MHz, where Cherubi, a test node, measured 2.3 dB more noise.

## The rules

Short-range devices for wideband data in networks, 863 to 868 MHz: 25 mW ERP,
more than 600 kHz and up to 1 MHz wide, 10 % duty cycle for access points and
2.8 % for others (Decision (EU) 2025/105; in Spain CNAF 2026, note UN-111).
This is our reading, not legal advice.

- **Power:** `EU_866` allows 500 mW only on channels up to 200 kHz. OxiMesh
  sends with 14 dBm at most on wider ones, whatever `SETPOWER` or the app say.
  Lower it for an antenna with gain.
- **External amplifier (PA):** the 14 dBm are what the radio chip sends. The
  firmware only knows an amplifier when the board's file has its gain; behind
  any other one the antenna gets more than 25 mW. Set the power for that, and
  never above what the amplifier's input takes.
- **Duty cycle:** as always in `EU_866`, 10 % for `ROUTER` and `ROUTER_LATE`,
  2.5 % for the other roles. The air time is counted as sent, 4/6: a
  recorded `MAXIFAST` packet of about 220 bytes takes 53 ms. RadioLib, and so
  C++ Nexus, would count it as 4/8, about 70 ms.
- **Width:** measured on `MAXIFAST` with an RTL-SDR (2026-12-26, chip at
  -3 dBm): 99 % of the power in 1.008 MHz, 1.18 MHz wide at -20 dB. On
  863.525 MHz about 0.24 % of it (-26 dB) falls below 863 MHz; on 863.500 MHz
  it would be 0.55 %. Higher up, 864.000 MHz (a harmonic of the radios' 32 MHz
  clock) would move further into the signal.
