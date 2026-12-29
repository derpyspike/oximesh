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
| OxiCore (MeshCore relay, `JC` channels and DMs) | ✅ every image | ✅ every image |
| MeshCore phone apps | ✅ every image: BLE (Nordic UART) and Wi-Fi (TCP 5000) | in the `-oxicore` and `-oxicore-rnode-all` images, BLE |
| The full MeshCore app: managing other repeaters and room servers (`mcapp-full`) | ✅ every image | in the `-oxicore` and `-oxicore-rnode-all` images |
| OxiCore repeater admin: logging in to this node as to a MeshCore repeater | ✅ every image | the ProMicro boards' plain images; the `-oxicore` and `-oxicore-rnode-all` images |
| OxiCore room server: a MeshCore room on the node, with its own identity ([`oxicore-room-server.md`](oxicore-room-server.md)) | ✅ boards with PSRAM; not the Heltec V3 | — (needs PSRAM) |
| OxiRNode (Reticulum) | ✅ boards with PSRAM (TCP 7633); not the Heltec V3 | in the `-oxicore-rnode-all` images (BLE) |
| TIER (several SFs at once) | LR2021 boards | LR2021 boards |
| ADS-B receive (`SETADSB`) | LR2021 boards | LR2021 boards |
| Nexus console, firewall, `/nexus FAULTS` | ✅ | ✅ |
| Wi-Fi OTA (`meshtastic --ota-update`, A/B with `OTAMODE AB`) | ✅ | — (UF2) |
| Update over Bluetooth | — (Wi-Fi) | `BLEOTA`, then nRF Connect with the `.zip`; not in the ProMicro TCXO's `-oxicore-rnode-all` |
| Traffic management (`TM`) | ✅ boards with PSRAM; not the Heltec V3 | every image but the ProMicro TCXO's `-oxicore` and `-oxicore-rnode-all`, and the XIAO Kit's and Wio L1's `-oxicore-rnode-all` (flash) |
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
| Wio Tracker L1 | contacts on QSPI flash | `-oxicore` (without `HELP`: flash), `-oxicore-rnode-all` (also without MeshBeacon) |
| Mesh-Tracker X1 | environment telemetry (SPA06), contacts on QSPI flash, ADS-B | `-oxicore` (without `HELP`: flash, and `ZH`), `-oxicore-rnode-all` (also without repeater admin: the X1 is hardly ever a repeater, and `LNA`) |
| ProMicro NiceRF LR2021 | repeater admin, ADS-B | `-oxicore`, `-oxicore-rnode-all` (without `HELP`: flash) |
| ProMicro SX1262 (and no-screen) | repeater admin | `-oxicore`, `-oxicore-rnode-all` (without `HELP` on the one with a screen: flash) |
| ProMicro TCXO | repeater admin | `-oxicore` (without `HELP`: flash), `-oxicore-rnode-all` (also without MeshBeacon, `PRESETSCAN`, `PRESETSWEEP` and `FREQSCAN`) |
| T1000-E, WisMesh Tag, RAK3401 1W | | `-oxicore`, `-oxicore-rnode-all` |
| XIAO nRF52840 Kit | contacts on QSPI flash | `-oxicore`, `-oxicore-rnode-all` |
| XIAO nRF52840 NiceRF LR2021 | contacts on QSPI flash, ADS-B | `-oxicore`, `-oxicore-rnode-all` (both without `HELP`: flash) |

Every image has Meshtastic with NeighborInfo and StatusMessage, and
OxiCore. Every ESP32-S3 image has Wi-Fi, BLE, the full MeshCore app and
repeater admin. Every nRF52 image has BLE (S140), crash capture, GPS
position, external notification, XModem and MeshBeacon; what some bigger
images leave out for flash is in the table above.

The three nRF images of every board, each on top of the one before:

| Image | Adds |
|---|---|
| plain | Meshtastic and OxiCore |
| `-oxicore` | the MeshCore phone apps over BLE (`meshcore-app`), the full app (`mcapp-full`) and repeater admin (`oxicore-repeater-admin`) |
| `-oxicore-rnode-all` | OxiRNode (`persona-rnode`): everything that fits |

The Heltec V3 has no PSRAM, and its stack is the limit (`cargo xtask
stack`): 4,608 B of margin as released (2026-12-23 at `d0d52bf`; the limit
is 4,096 B). XModem and MeshBeacon cost about 3.8 KB more and OxiRNode about
12.4 KB (2026-12-12 at `1c86a65`), so it carries none of the three.

### Leaving Nexus commands out

A build can leave Nexus commands out to save flash, as C++ Nexus'
`NEXUS_COMMAND_EXCLUDE_*`. The image then answers them as unknown
commands. What they count keeps being counted, except for `WATCH`; only the
command and its texts go.

| Feature | Leaves out | Flash saved |
|---|---|---|
| `no-cmd-help` | `HELP`, and the help texts of all commands | 8,224 B |
| `no-cmd-zerohop` | `ZH` | 5,736 B |
| `no-cmd-netscan` | `NETSCAN` | 296 B |
| `no-cmd-chs` | `CHANNELSTATS`, `SORTEDCHANNELSTATS` | 2,112 B |
| `no-cmd-packetstats` | `PACKETSTATS`, `SORTEDPACKETSTATS`, `HOPSTATS`, `HOPMATRIX`, `RSSILOG` | 3,232 B |
| `no-cmd-relaystats` | `RELAYS`, `SORTEDRELAYSTATS` | 1,880 B |
| `no-cmd-clientscan` | `CLIENTSCAN` | 432 B |
| `no-cmd-watch` | `WATCH`, and its table: 1,124 B of RAM | 3,976 B |
| `no-cmd-noise` | `NOISE` | 752 B |
| `no-cmd-presetscan` | `PRESETSCAN`, `PRESETSWEEP`, `FREQSCAN` | 5,256 B² |
| `no-cmd-lna` | `LNA`, `SETLNA` (boards without a front-end module) | 928 B¹ |
| `no-cmd-bleota` | `BLEOTA` | about 330 B |
| `no-cmd-fwstats` | `FIREWALLSTATS` | 2,848 B³ |
| `no-cmd-ratelimit` | `RATELIMIT`, `RATELIMITSTAT`; limits in the vault still apply | 1,896 B³ |
| `no-cmd-fsig` | `FSIG`; signatures in the vault still apply | 2,336 B³ |
| `no-cmd-hopscale` | `HOPSCALE`; the scaling itself stays | 1,504 B³ |
| `no-cmd-sfrole` | `SETROLESF`, `SETREBROADCASTSF`; what the vault has still applies | 2,088 B³ |
| `thin-mobile` | the first four, as C++ `NEXUS_THIN_MOBILE` | 16,232 B |

The savings are measured on the X1's `-oxicore` image (2026-12-17 at
`364c352`; ¹ on its `-oxicore-rnode-all` image, 2026-12-20;
² on the ProMicro NiceRF LR2021 image, 2026-12-22 at `6d396fc`;
³ on its `-oxicore-rnode-jenwan` image, 2026-12-29). Which
release images use them is in each `boards/*/*/board.toml`; the X1's
`-oxicore-rnode-all` leaves out the most: `no-cmd-help`, `no-cmd-lna`,
`no-cmd-zerohop` and `no-cmd-chs`.

### Flash left on nRF

Any board builds with other features (`./build-oximesh.sh <builder>
--targets <board> --features <list>`; the list replaces the release set,
so start from `cargo xtask release-plan`). Flash left at `69ca886`
(2026-12-25) for `-oxicore-rnode-all` and at `d0d52bf` (2026-12-23) for the
other two (app region minus `firmware.bin`,
built as the release does, generic; a `-spain` image is about 270 B bigger),
and the stack margin of the biggest image (`cargo xtask stack`: the worst
call chain it can find, not a measurement on the board; the limit is
4,096 B, and the smaller images all have 15,268 B or more):

| Board | plain | `-oxicore` | `-oxicore-rnode-all` | its stack margin |
|---|---|---|---|---|
| RAK3401 1W | 76.5 KB | 33.9 KB | 25.4 KB | 14,132 B |
| WisMesh Tag | 72.4 KB | 30.1 KB | 21.6 KB | 13,340 B |
| T1000-E | 69.1 KB | 26.9 KB | 18.1 KB | 13,092 B |
| XIAO nRF52840 Kit | 58.9 KB | 15.3 KB | 6.7 KB | 13,092 B |
| ProMicro SX1262 no-screen | 57.7 KB | 33.8 KB | 19.4 KB | 13,364 B |
| XIAO nRF52840 NiceRF LR2021 | 42.3 KB | 13.3 KB¹ | 4.8 KB¹ | 7,476 B |
| ProMicro NiceRF LR2021 | 38.1 KB | 14.2 KB | 14.3 KB | 7,220 B |
| ProMicro SX1262 | 37.0 KB | 13.2 KB | 16.8 KB¹ | 11,060 B |
| Wio Tracker L1 | 35.8 KB | 7.1 KB¹ | 3.1 KB¹ ² | 9,996 B |
| Mesh-Tracker X1 | 31.4 KB | 2.8 KB¹ | 2.2 KB¹ ³ | 5,588 B |
| ProMicro TCXO | 11.3 KB | 2.0 KB¹ | 2.1 KB¹ ² ⁴ | 7,676 B |

¹ without `HELP`; ² without MeshBeacon; ³ without `ZH`, `CHANNELSTATS` and
`LNA`; ⁴ without `PRESETSCAN`,
`PRESETSWEEP` and `FREQSCAN`.

`-oxicore` costs 42 to 44 KB, and about 24 KB on the ProMicro boards, whose
plain image has repeater admin already (less where the image leaves commands
out). OxiRNode costs about 9 KB.

## The nRF52 trackers in detail

✅ works · ❌ not yet · — not on this board.

| Feature | Wio Tracker L1 | Mesh-Tracker X1 |
|---|---|---|
| **Radio** | SX1262 | LR2021, with TIER (several SFs at once) |
| Meshtastic core: routing, NodeDB, PKI DMs, traceroute, position, device telemetry, admin, HopScaling | ✅ 50 nodes | ✅ 50 nodes |
| MQTT (through the phone app's proxy) | ✅ | ✅ |
| Nexus console, firewall, `/nexus FAULTS` | ✅ | ✅ |
| OxiCore (MeshCore relay, `JC` channels and DMs) | ✅ | ✅ |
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
| NeighborInfo, StatusMessage | ✅ | ✅ |
| Power telemetry | ❌ not in the release set | ❌ not in the release set |
| TrafficManagement (`TM`) | plain and `-oxicore` images (flash) | plain image (flash) |
| Canned messages, Store & Forward, DetectionSensor, RemoteHardware, Waypoint, Serial, JenTag | ❌ ESP32 with PSRAM only | ❌ ESP32 with PSRAM only |
| JenWAN | ❌ ESP32 with PSRAM only | ✅ `-oxicore-rnode-jenwan` image, also for the T1000-E, WisMesh Tag, Wio Tracker L1 and RAK3401 1W; all five joined a real gateway on 2026-12-28 |
| RangeTest, TAK | ❌ | ❌ |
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
header); the X1's only the SPA06 (nothing else can be fitted). The
ProMicro images have the BME280 and INA drivers too, on SDA P1.04 and SCL
P0.11 as in C++ (with the screen on the same bus where there is one), except
the TCXO's `-oxicore` and `-oxicore-rnode-all` (flash). A device that holds
that bus for 200 ms switches it off, screen included, until the next boot;
`FAULTS` shows it. The measurements are switched on in the app
(`telemetry.environment_measurement_enabled`,
`telemetry.power_measurement_enabled`); an interval of 0 is one hour, 12
hours on a router. Every other
optional Meshtastic module (`module-status-message`,
`module-external-notification`, ...) is a feature too, and the app's
settings switch the built ones on and off.

**XModem** (`xmodem`): the phone app reads and writes files on the node,
and the handshake lists them (up to 32 files, paths up to 63 bytes), as
C++ `xmodem.cpp`. In every release image except the V3's (it has no PSRAM,
and the file list and buffers cost it about 3.6 KB of stack). Two C++ bugs are
fixed: a CAN removes only an unfinished upload (C++ also deletes a file
just read or already written), and a block the flash cannot take ends the
upload with CAN and removes the partial file (C++ ACKs it and the file
ends up cut short).

## Meshtastic modules

Module by module, against C++: [`meshtastic-modules.md`](meshtastic-modules.md).
Every optional module is a `module-<name>` feature, compiled out completely
when off; which modules a node has, and their settings, follow the
Meshtastic app as usual. Nexus commands: [`nexus-coverage.md`](nexus-coverage.md).
