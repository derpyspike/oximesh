# Feature support

What each image carries. Features are compile-time: a feature that is not
in an image is not there at all (missing Meshtastic modules show as
excluded in the app). An ESP32-S3
has room for almost everything; an nRF52840 has about 780 KB for the app,
so its images carry a chosen set, and some protocols come as separate
image variants.

For how to use the protocols, see [`quick-start.md`](quick-start.md).

## Protocols per chip

| | ESP32-S3 release images | nRF52840 release images |
|---|---|---|
| Meshtastic (routing, NodeDB, PKI DMs, telemetry, admin, phone API) | ✅ USB, BLE, Wi-Fi (TCP 4403), MQTT | ✅ USB, BLE; MQTT through the phone app's proxy |
| OxiCore (MeshCore / JenCore relay, `JC` channels and DMs) | ✅ every image | ✅ every image |
| MeshCore phone apps | ✅ every image: BLE (Nordic UART) and Wi-Fi (TCP 5000) | in the `-oxicore` and `-oxicore-rnode-all` images, BLE |
| The full MeshCore app: managing other repeaters and room servers (`mcapp-full`) | ✅ every image | in the `-oxicore` and `-oxicore-rnode-all` images |
| OxiCore repeater admin: logging in to this node as to a MeshCore repeater | ✅ every image | the ProMicro boards' plain images; the `-oxicore` and `-oxicore-rnode-all` images |
| OxiCore room server: a MeshCore room on the node, with its own identity ([`oxicore-room-server.md`](oxicore-room-server.md)) | ✅ boards with PSRAM; not the Heltec V3 | — (needs PSRAM) |
| OxiRNode (Reticulum) | ✅ boards with PSRAM (TCP 7633); not the Heltec V3 | in the `-oxicore-rnode-all` images (BLE) |
| TIER (several SFs at once) | LR2021 boards | LR2021 boards |
| ADS-B receive (`SETADSB`) | LR2021 boards | LR2021 boards |
| Nexus console, firewall, `/nexus FAULTS` | ✅ | ✅ |
| Wi-Fi OTA (`meshtastic --ota-update`, A/B with `OTAMODE AB`) | ✅ | — (UF2) |
| Clock from NTP (`network.ntp_server`, when Wi-Fi comes up and every 12 hours) | ✅ | — (phone app or `SETTIME`) |
| Two BLE apps at once | one BLE link | ✅ two links, one per role (Meshtastic, MeshCore, RNode) |
| Stack overflow guard | ✅ esp-hal guard word | ✅ MPU, lowest 256 bytes of the stack read-only |
| Crash record (reset reason, PC) readable after the reset | ✅ | ✅ `crash-capture` |

## Release images

`cargo xtask release-plan` prints the list; a board's `board.toml`
(`[release]` and `[[release.variant]]`) defines it. Every image also comes
as `-spain` (SFNarrow built in, see [`../defaults/README.md`](../defaults/README.md)).

| Board | The plain image adds | Other images |
|---|---|---|
| Heltec V3 | environment and power telemetry | — |
| Heltec V4, Station G2, Station G3 | GPS position, XModem, MeshBeacon, OxiRNode, room server | — |
| Vision Master E290, XIAO ESP32S3, CutreTech ESP32-S3 | XModem, MeshBeacon, OxiRNode, room server | — |
| CutreTech ESP32-S3 LR2021, XIAO ESP32-S3 NiceRF LR2021 | XModem, MeshBeacon, OxiRNode, room server, ADS-B | — |
| Wio-LR2021 Dev Kit | XModem, MeshBeacon, OxiRNode, room server, ADS-B | — |
| Wio Tracker L1 | contacts on QSPI flash | `-oxicore`, `-oxicore-rnode-all` (without MeshBeacon: flash) |
| Mesh-Tracker X1 | environment telemetry (SPA06), contacts on QSPI flash, ADS-B | `-oxicore`, `-oxicore-rnode-all` (without the Nexus `HELP` command: flash) |
| ProMicro NiceRF LR2021 | repeater admin, ADS-B | `-oxicore`, `-oxicore-rnode-all` |
| ProMicro SX1262 (and no-screen) | repeater admin | `-oxicore`, `-oxicore-rnode-all` |
| ProMicro TCXO | repeater admin | `-oxicore` (without `HELP`: flash), `-oxicore-rnode-all` (also without MeshBeacon) |
| T1000-E, WisMesh Tag, RAK3401 1W | | `-oxicore`, `-oxicore-rnode-all` |
| XIAO nRF52840 Kit | contacts on QSPI flash | `-oxicore`, `-oxicore-rnode-all` |
| XIAO nRF52840 NiceRF LR2021 | contacts on QSPI flash, ADS-B | `-oxicore`, `-oxicore-rnode-all` |

Every image has Meshtastic with NeighborInfo and StatusMessage, and
OxiCore. Every ESP32-S3 image has Wi-Fi, BLE, the full MeshCore app and
repeater admin. Every nRF52 image has BLE (S140), crash capture, GPS
position, external notification, XModem and MeshBeacon (but the
`-oxicore-rnode-all` images of the Wio L1 and the ProMicro TCXO leave
MeshBeacon out, and the X1's leaves the Nexus `HELP` command out: flash).

The three nRF images of every board, each on top of the one before:

| Image | Adds |
|---|---|
| plain | Meshtastic and OxiCore |
| `-oxicore` | the MeshCore phone apps over BLE (`meshcore-app`), the full app (`mcapp-full`) and repeater admin (`oxicore-repeater-admin`) |
| `-oxicore-rnode-all` | OxiRNode (`persona-rnode`): everything that fits |

The Heltec V3 has no PSRAM, and its stack is the limit (`cargo xtask
stack`, 2026-12-12 at `1c86a65`): 7,504 B of margin as released, 3,672 B
with XModem and MeshBeacon, -4,888 B with OxiRNode. So it carries none of
the three.

### Leaving Nexus commands out

A build can leave Nexus commands out to save flash, as C++ Nexus'
`NEXUS_COMMAND_EXCLUDE_*`. The image then answers them as unknown
commands. What they count keeps being counted; only the command and its
texts go.

| Feature | Leaves out | Flash saved |
|---|---|---|
| `no-cmd-help` | `HELP`, and the help texts of all commands | 8,224 B |
| `no-cmd-zerohop` | `ZH` | 5,736 B |
| `no-cmd-netscan` | `NETSCAN` | 296 B |
| `no-cmd-chs` | `CHANNELSTATS`, `SORTEDCHANNELSTATS` | 2,112 B |
| `no-cmd-packetstats` | `PACKETSTATS`, `SORTEDPACKETSTATS`, `HOPSTATS`, `HOPMATRIX`, `RSSILOG` | 3,232 B |
| `no-cmd-relaystats` | `RELAYS`, `SORTEDRELAYSTATS` | 1,880 B |
| `no-cmd-clientscan` | `CLIENTSCAN` | 432 B |
| `no-cmd-watch` | `WATCH` | 3,976 B |
| `no-cmd-noise` | `NOISE`, `FREQSCAN` | 752 B |
| `no-cmd-presetscan` | `PRESETSCAN`, `PRESETSWEEP` | 5,256 B² |
| `no-cmd-lna` | `LNA`, `SETLNA` (boards without a front-end module) | 928 B¹ |
| `thin-mobile` | the first four, as C++ `NEXUS_THIN_MOBILE` | 16,232 B |

The savings are measured on the X1's `-oxicore` image (2026-12-17 at
`364c352`; ¹ on its `-oxicore-rnode-all` image, 2026-12-20;
² on the ProMicro NiceRF LR2021 image, 2026-12-22 at `6d396fc`). Only the
X1's `-oxicore-rnode-all` image uses any: `no-cmd-help`, `no-cmd-lna` and
`no-cmd-zerohop`.

### Flash left on nRF

Any board builds with other features (`./build-oximesh.sh <builder>
--targets <board> --features <list>`; the list replaces the release set,
so start from `cargo xtask release-plan`). Flash left at `789c1fb`
(2026-12-13; app region minus `firmware.bin`, built as the release does,
generic; a `-spain` image is about 260 B bigger):

| Board | plain | `-oxicore` | `-oxicore-rnode-all` |
|---|---|---|---|
| RAK3401 1W | 95.5 KB | 52.7 KB | 43.6 KB |
| WisMesh Tag | 91.3 KB | 48.8 KB | 39.7 KB |
| T1000-E | 88.3 KB | 46.0 KB | 36.7 KB |
| ProMicro SX1262 no-screen | 77.3 KB | 51.6 KB | 42.8 KB |
| XIAO nRF52840 Kit | 77.3 KB | 32.5 KB | 23.5 KB |
| ProMicro NiceRF LR2021 | 62.5 KB | 37.0 KB | 28.1 KB |
| ProMicro SX1262 | 56.0 KB | 30.2 KB | 21.4 KB |
| Mesh-Tracker X1 | 54.8 KB | 10.3 KB | 1.8 KB |
| Wio Tracker L1 | 53.1 KB | 8.5 KB | 3.9 KB (without MeshBeacon) |
| ProMicro TCXO | 36.0 KB | 10.1 KB | 5.5 KB (without MeshBeacon; 1.1 KB with it) |

`-oxicore` costs 43 to 45 KB (the MeshCore app about 21 KB, the full app
6.4 KB, repeater admin 17 KB), and about 26 KB on the ProMicro boards,
whose plain image has repeater admin already. OxiRNode costs about 9 KB.
The stack margin (`cargo xtask stack`) is 18 KB or more in every plain and
`-oxicore` image and 9.4 KB (Wio) to 13.5 KB in the `-oxicore-rnode-all`
ones.

## The nRF52 trackers in detail

✅ works · ❌ not yet · — not on this board.

| Feature | Wio Tracker L1 | Mesh-Tracker X1 |
|---|---|---|
| **Radio** | SX1262 | LR2021, with TIER (several SFs at once) |
| Meshtastic core: routing, NodeDB, PKI DMs, traceroute, position, device telemetry, admin, HopScaling | ✅ 50 nodes | ✅ 50 nodes |
| MQTT (through the phone app's proxy) | ✅ | ✅ |
| Nexus console, firewall, `/nexus FAULTS` | ✅ | ✅ |
| OxiCore (MeshCore / JenCore relay, `JC` channels and DMs) | ✅ | ✅ |
| MeshCore phone apps over BLE | in the `-oxicore…` images | in the `-oxicore…` images |
| OxiRNode | in the `-oxicore-rnode-all` image (which has no MeshBeacon: flash) | in the `-oxicore-rnode-all` image |
| Phone API over BLE and USB | ✅ | ✅ |
| Two BLE apps at once (e.g. Meshtastic + MeshCore) | ✅ | ✅ |
| Wi-Fi | — | — |
| Screen | ✅ SH1106 status tabs | — |
| Buttons | ✅ button and D-pad | ✅ button (2/3/4 presses, 4 s hold) |
| GPS | ✅ L76K | ✅ |
| Buzzer: Nexus `BELL`/ringtone melodies, boot/shutdown/GPS sounds | ✅ | ✅ |
| Buzzer melody on a message alert (`alert_message_buzzer`) | ❌ | ❌ |
| LED | ✅ status and notification | ✅ RGB: power, charging, TX/RX, faults |
| External notification module | ✅ LED | ✅ vibration motor |
| External QSPI flash (Nexus `EXT`) | ✅ | ✅ |
| Vibration motor (DRV2605) | — | ✅ message and bell alerts |
| Temperature / pressure sensor (SPA06) | — | ✅ environment telemetry |
| Environment telemetry | ❌ no sensor | ✅ (SPA06) |
| Power telemetry, NeighborInfo, StatusMessage | ❌ not in the release set | ❌ not in the release set |
| Canned messages, Store & Forward, TrafficManagement, RangeTest, DetectionSensor, RemoteHardware, TAK | ❌ | ❌ |
| Crash capture (reset reason and PC/LR, readable over BLE) | ✅ | ✅ |
| Stack overflow guard (MPU; never made to fire on purpose) | ✅ | ✅ |
| USB log trace build (`boot-delay`) | ✅ without the external notification | ❌ does not fit with `meshcore-app` |
| Updates | UF2 | UF2 |

## Sensors and optional modules

Each sensor driver is its own feature, so an image carries only the
sensors its board can have: `sensor-bme280` (BME280/BMP280),
`sensor-spa06` (the X1's own sensor) and `sensor-ina` (INA219, INA226,
INA3221); each turns on the telemetry module it feeds
(`module-environment-telemetry`, `module-power-telemetry`). The V3's
release image has the BME280 and INA drivers (its I2C pins are on the
header); the X1's only the SPA06 (nothing else can be fitted). Every other
optional Meshtastic module (`module-status-message`,
`module-external-notification`, ...) is a feature too, and the app's
settings switch the built ones on and off.

**XModem** (`xmodem`): the phone app reads and writes files on the node,
and the handshake lists them (up to 32 files, paths up to 63 bytes), as
C++ `xmodem.cpp`. In the ESP32-S3 release images except the V3 (it has no
PSRAM, and the file list and buffers cost it about 3.6 KB of stack); not
in the nRF52 release sets (about 7 KB of flash there). Two C++ bugs are
fixed: a CAN removes only an unfinished upload (C++ also deletes a file
just read or already written), and a block the flash cannot take ends the
upload with CAN and removes the partial file (C++ ACKs it and the file
ends up cut short).

## Meshtastic modules

Module by module, against C++: [`meshtastic-modules.md`](meshtastic-modules.md).
Every optional module is a `module-<name>` feature, compiled out completely
when off; which modules a node has, and their settings, follow the
Meshtastic app as usual. Nexus commands: [`nexus-coverage.md`](nexus-coverage.md).
