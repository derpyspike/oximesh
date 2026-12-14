# Hardware bring-up

The Heltec V3 (ESP32-S3) and the Seeed Wio Tracker L1 (nRF52840) run the full
firmware on the bench every day. On the V3 that is (2026-11-28):

- SX1262 on the configured preset (the bench runs `NarrowPlus`: 869.618 MHz,
  SF6, BW62.5 kHz, CR4-5, preamble 16, sync `0x24B4`).
- NodeDB of 50 nodes with C++ eviction and the protected-node limit.
- Routing as C++: relay rules per role, relay cancelling, ROUTER_LATE late
  window, packet history, next hops learned from ACKs, retries with flood
  fallback, C++ ACK rules.
- Text, NodeInfo, position, telemetry (device, LocalStats, environment,
  power), traceroute, PKI DMs and XEdDSA signatures; remote requests answered
  with the C++ gates.
- Phone API over serial (CP2102 UART0), BLE (`ble`) and Wi-Fi TCP 4403
  (`wifi`), with admin, session keys, backup/restore and factory reset.
- MQTT as C++: direct over Wi-Fi or through the phone proxy, map reports,
  the OxiMesh RAW gateway.
- The Nexus console (178 commands) and the C++ Nexus firewall.
- `/prefs`, `/nexus.bin` and `/oximesh.bin` on LittleFS, drop-in with C++.
- Wi-Fi OTA both ways with C++ and OxiMesh A/B updates.
- The clock from the configured NTP server as C++: when Wi-Fi comes up,
  then every 12 hours; a try without an answer comes again after five
  minutes. An empty `network.ntp_server` switches it off. Verified on a
  XIAO S3 with a static address (2026-12-13): the time was set 26 s after
  boot and matched the test machine's to the second.
- C++-style TX scheduler with CAD, contention windows and airtime/duty cycle.
- SSD1306 status screen with 12 tabs.

## Current V3 behaviour

The firmware derives its node number from a persisted Curve25519 public key and
loads owner, config and channels from `/prefs` (a fresh image defaults to
`oxi`/`NarrowPlus`). It sends one NodeInfo at boot and then every
`device.node_info_broadcast_secs` (60 s on a fresh OxiMesh image; C++ uses
3 h by default). Incoming text is shown on the SSD1306 and forwarded
to every active phone transport.

The nRF52 Wio/ProMicro build now also has the OLED status screen (an SH1106 at
`0x3D` on the Wio) and button rotation. The Wio L1’s five-way control uses
left/right for previous/next tab and up/down for previous/next channel; center
short matches the user button and center long selects the next channel plus the
CHAN tab. The Wio battery
monitor samples the P0.31 divider through SAADC; the header alternates between
the clock and battery voltage every five seconds. BLE is behind the `ble-s140`
feature on the Wio and uses the stock S140 SoftDevice.
The serial, BLE and WiFi transports have independent `PhoneApi` sessions but
share the same NodeDB, radio command queue and live packet queues. A packet is
delivered to every active transport.

On boot the firmware mounts the `spiffs` partition as LittleFS, reads
`/prefs/config.proto`, `channels.proto`, `device.proto`, `module.proto`,
`nodes.proto` and `uiconfig.proto`, and uses that state for identity, radio
link, channels, NodeDB and phone config. A filesystem that does not mount is
formatted and filled with defaults; a single unreadable file is left alone.
On V3 the C++ 2.8.202 and OxiMesh app-only images read each other's LittleFS
files without reformatting, both ways (`/prefs` and `/nexus.bin`).

## Boards

| Board | Firmware crate | Target | Artifact |
|---|---|---|---|
| Heltec V3 | `oximesh-fw-esp32s3` | `xtensa-esp32s3-none-elf` | `out/heltec-v3/release/firmware.elf` |
| Heltec V4 | `oximesh-fw-esp32s3` | `xtensa-esp32s3-none-elf` | `out/heltec-v4/release/firmware.elf` |
| Seeed Wio Tracker L1 | `oximesh-fw-nrf52` | `thumbv7em-none-eabihf` | `out/seeed-wio-tracker-l1/release/firmware.elf` |
| Seeed XIAO ESP32S3 | `oximesh-fw-esp32s3` | `xtensa-esp32s3-none-elf` | `out/seeed-xiao-s3/release/firmware.elf` |
| nRF52 ProMicro DIY | `oximesh-fw-nrf52` | `thumbv7em-none-eabihf` | `out/nrf52-promicro-diy-sx1262/release/firmware.elf` |

## Build

ESP32-S3 needs the esp-rs toolchain. After `espup install --targets esp32s3`,
make sure the toolchain is available (the project's `xtask` selects it for
Xtensa targets):

```sh
source "$HOME/export-esp.sh"
cargo xtask build --board heltec-v3 --release
cargo xtask build --board heltec-v4 --release
cargo xtask build --board seeed-xiao-s3 --release

# V3 with BLE: xtask switches build-std to core,alloc automatically
cargo xtask build --board heltec-v3 --release --features ble

# nRF52 boards
cargo xtask build --board seeed-wio-tracker-l1 --release
cargo xtask build --board nrf52-promicro-diy-sx1262 --release

# Wio L1 with BLE on the stock S140 SoftDevice. The helper locates libclang
# and the ARM newlib headers; xtask forces opt-level=z for nRF releases.
nix shell nixpkgs#rustup nixpkgs#clang nixpkgs#gcc-arm-embedded \
  -c scripts/build-nrf-ble.sh --board seeed-wio-tracker-l1 --release \
  --features ble-s140,crash-capture,boot-delay,module-position-gps,module-external-notification
```

On the nRF52 boards use `ble-s140`, not `ble`. The `ble` feature is the
nrf-sdc/MPSL stack, which is a dead end with the stock S140 bootloader; see
"Why not nrf-sdc" in [`nrf52-s140-bringup.md`](nrf52-s140-bringup.md).

Wio Tracker L1 uses the normal Rust target:

```sh
cargo xtask build --board seeed-wio-tracker-l1
```

`xtask` copies each board's ELF to its own `out/<board>/<profile>/` directory.
Building V3 and V4 no longer overwrites the same artifact.

Generate the application-only image:

```sh
cargo xtask image --board heltec-v3 --release
```

This writes `out/heltec-v3/release/firmware-app.bin` and a default-bootloader
`firmware-factory.bin`. **On this Heltec V3 the default espflash factory image
did not boot.** The working V3 image uses the known-good Nexus bootloader and
partition table.

Build the working V3 image with the helper:

```sh
NEXUS_FACTORY=/home/j/forgejo/nexus-firmware/outbuilds/jenny-jenny-firmware/firmware-heltec-v3-2.8.202.a4c509e.factory.bin

python3 scripts/fetch-ota-loader.py
python3 scripts/make-esp32-boot-image.py \
  --factory "$NEXUS_FACTORY" \
  --app out/heltec-v3/release/firmware-app.bin \
  --ota out/ota/mt-esp32s3-ota-v1.0.2.bin \
  --out out/heltec-v3/release/firmware-ble.bin
```

The helper extracts the bootloader (`0x0..0x8000`) and partition table
(`0x8000..0x9000`) from the known-good factory image, places the Rust app at
`0x10000`, optionally places the OTA loader at `0x340000` (`app1`), and writes a
compact factory image. The OTA loader is the pinned v1.0.2 esp32s3 asset from
`derpyspike/esp32-unified-ota`; `fetch-ota-loader.py` verifies its SHA-256
before use.

For an app-only update on an existing Nexus/OxiMesh layout, flash
`firmware-app.bin` at `0x10000`. This was verified in both directions with C++
Nexus 2.8.202: the app changes but the LittleFS `/prefs` and `app1` remain
untouched.

Wi-Fi OTA works both ways on the V3 (verified 2026-11-28) with the stock CLI,
`meshtastic --host <node IP> --ota-update <app.bin>`, from OxiMesh to C++
2.8.202 and back; owner, channels, role, region and Wi-Fi settings survive.
OxiMesh needs a `wifi` build with Wi-Fi enabled for `--host`. Either firmware
writes the `MeshtasticOTA` NVS record, points `otadata` at `app1` with the
image state "new" (as IDF does on these rollback-enabled bootloaders) and
reboots into the loader, which joins the node's Wi-Fi on the same IP and takes
the upload on TCP 3232. OxiMesh marks itself valid at boot, as the Arduino core
does, so the bootloader does not roll it back after an OTA install. The
loader's UDP discovery broadcast does not cross Tailscale. If an upload
never comes, erase `otadata` (`espflash erase-region 0xe000 0x2000`) to boot
`app0` again.

### A/B updates (OxiMesh only)

`/nexus OTAMODE AB` switches a node to A/B updates; `OTAMODE` alone shows the
mode, `WIFIOTA` shows both slots. The upload command stays the same
(`meshtastic --host <ip> --ota-update <app.bin>`), but now OxiMesh itself
takes it on TCP 3232 with the loader's protocol, streams it into the slot it
is not running from (4 KiB at a time, SHA-256 checked) and reboots into it
with the image state "new". The node keeps meshing during the upload.

- Health check: after the radio loop has run for 60 s with storage mounted,
  the new firmware marks itself valid. If it crashes or hangs before that,
  the next reset boots the previous firmware (rollback-enabled bootloader).
- `/nexus ROLLBACK` boots the other slot by hand (refused if it holds no
  firmware or the loader).
- Back to the loader: in A/B mode, while running from `app0`, upload the
  loader image (`out/ota/mt-esp32s3-ota-v1.0.2.bin`) with the same command.
  It goes into `app1` without booting, and the mode returns to MT.
  `OTAMODE MT` works only when the loader is already in `app1`.
- The mode is A/B when chosen (NVS `oximesh/ota_ab`) or when `app1` holds no
  loader. A/B needs a `wifi` build; BLE uploads are refused in A/B mode.
- Verified on the V3 (2026-11-28): A/B upload 51 s with the CLI exiting
  cleanly, health check marked the slot valid, `ROLLBACK` app1 -> app0,
  loader upload back to MT, MT update 54 s.

`espflash save-image --bootloader <file>` was ignored by espflash 4.4.0, which
is why the direct `xtask image` factory path is not used for V3 yet.

## Flash

```sh
# Heltec V3, working image with the Nexus bootloader
espflash write-bin --port /dev/ttyUSB0 0x0 \
  out/heltec-v3/release/firmware-ble.bin

# Monitor in plain text (the firmware logs with esp-println)
espflash monitor --port /dev/ttyUSB0 --non-interactive

# Wio L1: the build also writes app-only UF2, HEX, BIN and DFU ZIP files.
# Drag firmware.uf2 to the mounted bootloader drive, or use the DFU package:
nrfutil dfu usb-serial   -pkg out/seeed-wio-tracker-l1/release/firmware.zip -p /dev/ttyACM0
```

`cargo xtask build` packages nRF52 artifacts automatically. Use
`cargo xtask package --board <name> --release` to regenerate them from an
existing ELF. `cargo xtask flash --board <name> --port <port> --release`
defaults to the DFU ZIP for `nrfutil` boards. Automatic port selection is still
TODO.

## If the node does not boot

The espflash default factory image boot-looped on this V3. Use the known-good
Nexus bootloader image described above.

The `hello` binary is built from the same firmware crate and does not start
embassy, `esp-rtos` or the radio. It only initializes esp-hal, prints via the
Heltec UART, and delays. Wrap it with the same helper if a board-level check is
needed.

The working image starts with the Nexus bootloader header `e9 03 02 3f`, has
the partition table at `0x8000`, and the Rust app at `0x10000`.

A boot loop right after `oximesh: scheduler started` (with `RTC_SW_SYS_RST`
and binary noise) is most likely a stack overflow. The noise is a defmt panic;
decode it with `espflash monitor --non-interactive --elf <firmware ELF>
--log-format defmt` (it reads "Detected a write to the stack guard value").

### RAM and stack budget (V3, measured 2026-11-27/28)

The main stack is whatever `.data` and `.bss` leave free, so every static
shrinks it. All tasks run on that one stack.

| | Before the cleanup | After |
|---|---|---|
| Main stack | 43.6 KiB | 59.8 KiB |
| Boot peak | about 45 KiB (overflow with any extra static) | 35.5 KiB |
| Running, after console and mesh commands | not measurable | 20.6 KiB |
| `NODES` static | 46.0 KiB | 32.1 KiB |

The V3 then went from 100 to 50 nodes (`nodes-50` in `boards/esp/heltec-v3/board.toml`):
`NODES` is 20.0 KiB and the main stack 69.8 KiB, with the same 35.5 KiB boot
peak.

Routing, MQTT and the A/B receiver then added statics (packet history of 100
records, the MQTT queue and TX queue, the Wi-Fi socket buffers). The image
flashed on 2026-11-28 (`wifi,ble` + modules, MQTT) has a **50.0 KiB** main
stack: `_stack_start − _stack_end` in its ELF is `0x3fcdb700 − 0x3fccef20` =
51,168 bytes.

The Nexus traffic counters (C++ `updateStats`, 4,772 bytes in `TRAFFIC`)
took it to **45.2 KiB** (46,304 bytes in the ELF). Measured on that image
(2026-11-28): `stack: boot used 35836 of 46240 bytes`, so **10.2 KiB** stay
free at the boot peak. Anything that adds a few KiB of statics must take
RAM from somewhere else first (or live on the heap).

To read the boot line, reset the V3 while listening: opening the port does
not always reset it, but pulsing RTS (`dtr=False`, `rts=True`, then
`rts=False` in pyserial) does.

Heap: 136 KiB in total (72 KiB `dram2` + 64 KiB in `.bss`). Peak use is
73.5 KiB with BLE only and **121 KiB with Wi-Fi connected**, so the heap
cannot shrink.

How to look again:

- `/nexus RAM` shows the heap and `STACK main free:<words>` at the stack's
  high-water mark *since boot finished*; the boot peak is logged once as
  `stack: boot used N of M bytes`.
- Stack frame of every function: disassemble the ELF and read the `entry
  a1, <size>` at each function start (large sizes are printed in hex).
- Largest statics: `xtensa-esp32s3-elf-nm -S --size-sort -C <ELF>`.

What wasted stack, so it is not repeated:

- A helper returning a big buffer by value (`heapless::Vec<u8, 4096>`),
  inlined into each caller: every inlined copy reserves its own buffer.
  Encode into one buffer in one out-of-line function (`lfs::write_message`).
- Big structs returned by value and re-bound (`Loaded`, `Response`, 16
  packets or pages at once). Fill a caller-owned value in place, or build
  one item at a time (`Response::pages`, `reply::response_packets`).
- A large rarely-used local in a hot function (the 8 KiB persona
  `ActionQueue` in the radio loop): move that branch out of line.
- `Box::new(Big::default())` and `mem::take` on a `Box<Big>` build the
  value on the stack first (`NodeDatabase` is 31 KiB).
- A rarely-used field in every element of a big table (232-byte
  environment metrics in each of 100 node records): keep it in a small
  side table.

## Phone API

The firmware exposes the standard StreamAPI framing on UART0, shared with the
CP2102. Boot logs stop as soon as the phone sends a valid frame. Install the
Python CLI in a temporary environment if needed:

```sh
uv venv /tmp/oximesh-venv
uv pip install --python /tmp/oximesh-venv/bin/python meshtastic pyserial
```

Serial:

```sh
/tmp/oximesh-venv/bin/meshtastic --port /dev/ttyUSB0 --info
/tmp/oximesh-venv/bin/meshtastic --port /dev/ttyUSB0 --sendtext "hello"
/tmp/oximesh-venv/bin/meshtastic --port /dev/ttyUSB0 --sendtext "hello" --listen
```

BLE (build with `--features ble`):

```sh
/tmp/oximesh-venv/bin/meshtastic --ble-scan
/tmp/oximesh-venv/bin/meshtastic --ble 'oximesh XXXX' --info
/tmp/oximesh-venv/bin/meshtastic --ble 'oximesh XXXX' --sendtext "hello" --listen
```

The BLE device name is `oximesh XXXX`, where `XXXX` is the low 16 bits of the
node number in hex (`state::ble_name`; the name was plain `oximesh` when the
checks below were run). The address is a static random address
derived from the ESP32 MAC (`DC:51:ED:02:0F:3C` on the current board). The
advertisement carries the Meshtastic service UUID
`6ba1b218-15a8-461f-9fa8-5dcae273eafd`; ToRadio, FromRadio and FromNum use the
standard UUIDs. BLE carries raw protobufs, not the 0x94C3 serial framing.

`--info` verified both transports on 2026-11-15. `--sendtext --listen` showed
the phone packet transmitted and the log record
`tx phone to=0xFFFFFFFF` returned over both transports.

## Android app handshake

The Android apps use the two-stage `want_config_id` handshake from the oracle:

- `69420` — config only: MyInfo, own NodeInfo, metadata, region presets,
  channels, configs and module configs.
- `69421` — node list only: own NodeInfo and the peer NodeInfos.

Both stages must answer with `ConfigCompleteId` equal to the request. The
config-only path previously cleared the nonce before replying, so the app
discarded stage 1 and never connected. It now echoes both special nonces.

`DeviceMetadata` also carries the phone-visible capability bits:

- `excluded_modules` marks modules this build does not include, so the app
  hides their settings pages instead of probing for configs that do not exist.
  The mask is derived from the compiled `module-*` features
  (`modules::excluded_module_bits`); Bluetooth and Network config are also
  excluded when the build has no `ble` or `wifi` feature.
- `firmware_version` is `2.8.2-Oxi_<commit>` (e.g. `2.8.2-Oxi_7bddacf`), 17
  characters: the oracle's nanopb `max_size:18` (17 and the NUL) is kept, since
  C++ nodes decode the field with nanopb (remote `get_device_metadata`) and a
  longer string fails there. The commit has 7 characters and no `-dirty`, as in
  C++ (`bin/readprops.py`); a compile-time check keeps the string within 17.
  (Until 2026-12-01 it was `2.8.2-OxiMesh_0.1.0`, 19 characters, with the Rust
  field widened to 32: over the upstream limit.)
  A release built by the GitHub workflow carries its version number in
  place of the commit (`2.8.2-Oxi_0.2.0`; `OXIMESH_VERSION`, at most 7
  characters after the `v`), and Nexus `COMPILATION` then adds a `Commit:`
  line. The MeshCore app sees the same without the Meshtastic prefix:
  `Oxi_<commit>` or `Oxi_0.2.0`.
- `device_state_version` is 25, matching `/prefs/nodes.proto`.
- `hasPKC` and `has_xeddsa` are true.
- `GetDeviceMetadataRequest` is handled over local admin as well as the
  handshake.
- Every phone `ToRadio` packet is answered with a `QueueStatus` carrying its
  packet id. The Android/Jentastic write queue releases the next queued packet
  only after this status; without it a manual channel edit can stall after its
  first `begin_edit_settings` write.

Verified on the V3 with a direct StreamAPI script: `69420 -> ConfigCompleteId
69420` with 10 configs, 17 module configs and 8 channels; `69421 ->
ConfigCompleteId 69421` with 8 NodeInfos. At that time (before the mask was
derived from features) the metadata mask was `499679` (MQTT, Serial, ExtNotif,
StoreForward, RangeTest, CannedMsg, Audio, RemoteHardware, NeighborInfo,
AmbientLighting, DetectionSensor, Paxcounter, StatusMessage, TrafficManagement,
TAK and MeshBeacon excluded).

Jentastic/Meshtastic app visual verification is still on the checklist.

## Nexus phone console

The phone app is the command console. Send a text whose first word is a
`-local` root (`/nexus-local`, `/jent-local`, `/jentastic-local`,
`/jt-local`). The node executes it locally and answers with
`TEXT_MESSAGE_APP` packets, so the reply appears in the app's message view.
Neither the command nor the reply is transmitted over the radio. A command
sent on a channel is answered with a broadcast on that channel; a DM to this
node is answered with a DM (3d01ab3, mirroring the C++ dispatcher).

A plain root (`/nexus`, `/jent`, `/jentastic`, `/jt`) from the phone is not
executed by this node: it goes to the radio as a normal text packet so other
nodes can run it (`oximesh-node/src/nexus/mod.rs`).

Reply headers start with `OM`, for example `OM INFO:`. Replies longer than one
200-byte page are split and prefixed `[i/n]`.

Roots and targets follow the oracle: `/nexus <cmd>`, `/nexus-local <cmd>`,
`/nexus-device !id <cmd>`, `/nexus-node SHORT <cmd>`, `/nexus-mac 1a2b <cmd>`
and `/nexus-group grp <cmd>`. The `/jent`, `/jentastic` and `/jt` roots are
equivalent. The phone path accepts `-local`; a `-local` root received over RF
is rejected. Broadcast commands received on a channel named `Nexus` or `Nexus2`
are authorized and answered on the same channel.

Commands received from the mesh on a Nexus channel are executed in the radio
task (`handle_mesh_command` in `radio_task.rs`; PKI-encrypted DMs are not
executed). The addressing rule is the same as for local replies in
`nexus/reply.rs`: a broadcast command is answered with a broadcast on the
channel it arrived on (transmitted with that channel's hash and key, with a
copy queued to the local phone on the same channel index), and a DM is
answered with a DM back to the sender. The channel names are
compile-time defaults; trust a different channel with:

```sh
cargo xtask build --board heltec-v3 --release --features ble \
  --nexus-channel Jenny
```

or set `OXIMESH_NEXUS_CHANNEL_1=Jenny` before the build. An empty value disables
that slot. The channel must exist on the node and use the name exactly.

Implemented and verified on the V3:

```text
HELP  INFO  VERSION  SYS  UPTIME  ROLE  HEAP  CPU
HW  MCUINFO  COMPILATION  PHONE  WIFI
TIME  SETTIME  STATS  RSSI  SHORTRSSI
CHASH/CH  NODES  NODEDB/DB  DBINFO  NEIGHBORS
POS  TELEMETRY  UTIL
LORA  TIER  FIREWALL  SAVE
```

`CPU` (OxiMesh-only, 786c0c9) shows and sets the ESP32 CPU clock
(80/160/240 MHz, not saved); LoRa RX and BLE at 80 MHz are not verified yet.
`OKTOMQTT` is implemented but not yet verified on hardware.

Examples:

```sh
meshtastic --port /dev/ttyUSB0 --dest '!1b2c3de4' \
  --sendtext '/nexus-local INFO' --listen
meshtastic --port /dev/ttyUSB0 --dest '!1b2c3de4' \
  --sendtext '/jent-local HELP' --listen
meshtastic --port /dev/ttyUSB0 --dest '!1b2c3de4' \
  --sendtext '/jent-local TIER STATUS' --listen
```

Firewall and FREEZE changes apply in RAM; `/nexus-local SAVE` writes them to
the `/nexus.bin` vault, as on C++.

A mesh command on a Nexus channel, sent from a second node, is verified on the
V3 (Jenny, 2026-11-27).

## CPU temperature and SYS

The ESP32-S3 internal temperature sensor is not exposed by esp-hal's `tsens`
module (it is gated on `soc_has_tsens`, which is not set for this chip). The
firmware therefore drives the `SENS` / `APB_SARADC` temperature path directly in
`oximesh-fw-esp32s3::temp`, following the ESP-IDF `temperature_sensor` driver
and the Arduino `temperatureRead()` path used by the C++ firmware:

- enable the SAR I2C analog bus and APB SARADC clock;
- reset and power up the `SENS` temperature sensor;
- select one of the five hardware ranges and read `SAR_TSENS_OUT`;
- convert with the ESP-IDF constants and subtract the eFuse `TEMP_CALIB`
  adjustment.

`SYS` now shows the die temperature on the V3, e.g. `DieTemp: 49.7C`. The
reading is sampled with the same 10 s system task as the heap and is range
corrected if it leaves the current hardware band. The sensor is shared with the
PHY, so keep the sample interval modest and watch for PHY races in long runs.

## Preferences and local admin

The V3 stores `/prefs` in the 1.5 MB `spiffs` partition at `0x670000`. The
implementation uses the pure-Rust `littlefs2-rust` crate, so the Xtensa build
needs no C filesystem bindgen. The partition was validated on the host with the
upstream C littlefs: files written by the Rust formatter mount and read
correctly.

Current files:

```text
/prefs/config.proto
/prefs/channels.proto
/prefs/device.proto
/prefs/module.proto
/prefs/nodes.proto
/prefs/uiconfig.proto
/prefs/cannedConf.proto
/prefs/ringtone.proto
/prefs/ble_bonds.bin
/nexus.bin
```

Only `ble_bonds.bin` is Rust-owned. Canned messages, ringtone and the Nexus
vault use the C++ files, so they survive a flash in either direction.

Local AdminMessage writes are applied in RAM and queued to a single storage
task, which serialises flash access and commits each file. Verified changes
survive a reboot:

```sh
meshtastic --port /dev/ttyUSB0 --set-owner "Jenny Test" --set-owner-short "JEN"
meshtastic --port /dev/ttyUSB0 --set lora.tx_power 17
meshtastic --port /dev/ttyUSB0 --ch-set name "NarrowPlus" --ch-index 0
```

`--set` also writes the LoRa link parameters; the radio reloads its link after
a config change. `--ch-set` required a non-zero `QueueStatus` reply, implemented
as `free=1, maxlen=1` for this single-packet radio queue.

Config application is live where the hardware allows it: LoRa reloads the
radio, display changes (including the carousel interval) take effect on the
next frame, device role and NodeInfo interval are re-read, and position /
telemetry intervals are re-read by their tasks. Network changes are persisted
but need a reboot because the WiFi task owns the interface.

## PKI, direct messages and routing

The first boot without a private key generates a Curve25519 identity from the
hardware RNG and stores it in `config.security`. The node number is
`CRC32(public_key)`, and the owner record carries the matching public key.
`--info` reports `hasPKC: true`. The identity survives reboots; the current
bench node is `0x1B2C3DE4`.

Unicast text and admin packets are PKI-encrypted when the destination public key
is known from its NodeInfo. NodeInfo, Routing, Position and Traceroute remain
channel-encrypted, matching the C++ policy. Incoming PKI packets are decoded
with our private key and the sender's public key from the NodeDB, then ACKed
over PKI.

Originated text, NodeInfo, position and telemetry packets carry an XEdDSA
signature over the Meshtastic signing buffer (header metadata plus payload).
The Rust signer matches a signature generated by the oracle Crypto library
byte-for-byte, and relayed copies of our signed NodeInfo verify on receive.
Invalid signatures are dropped. Unsigned packets are accepted under the
default Compatible policy; Strict rejects unsigned signable packets.

Meshtastic remote admin accepts requests only from a public key in
`security.admin_key` and requires the short-lived session passkey returned by
admin getters. Local admin from serial/BLE/WiFi is unauthenticated. Admin-key
rotation is not implemented yet.

Routing follows C++ `Router`, `FloodingRouter` and `NextHopRouter` (the pure
rules are in `oximesh-mesh::relay`, the glue in `oximesh-node::routing` and
`radio_task.rs`):

- Who relays: `CLIENT_MUTE` and rebroadcast mode NONE never relay;
  ROUTER/ROUTER_LATE/CLIENT_BASE keep the hop limit for favourite
  infrastructure (as 2.8.202).
- Relay cancelling: a queued relay is dropped when another node relays the
  same packet first, except for ROUTER, ROUTER_LATE, CLIENT_BASE with a
  favourite involved, and the Nexus `CLIENTALWAYS`, `BASETEXTS` and `IDR`
  switches. ROUTER_LATE moves its relay to the late window instead.
- Delays: the C++ contention windows by SNR (router window for ROUTER, client
  window otherwise; Nexus `T_M` overrides).
- Packet history: C++ `PacketHistory` (relayers, highest hop limit, next hop),
  `max(2 × MAX_NODES, 100)` records.
- Next hops: a byte is used only if it maps to one direct neighbour heard in
  the last 2 h; learnt from ACKs and replies; dropped after 3 failures or
  30 min.
- Retries: 5 tries for our DMs (the last one floods), 3 for broadcasts that
  want an ACK, 3 for next-hop relays.
- ACKs as C++ (`getHopLimitForResponse`, ACKs of ACKs 0-hop, a module reply
  replaces the ACK). Unreadable packets get no NAK: 2.8.202 drops them first.
- Nexus hop masks (`HOPMASK`, `CHM`, `PHM`) rewrite hop start/limit of our
  own packets after the output firewall, as C++ `interceptOutgoing`
  (Phantump saw 2/1 and 6/5 as set, 2026-11-28).
- Remote requests: telemetry (device, LocalStats, environment, power),
  position and NodeInfo answered with the C++ throttles; NO_RESPONSE when
  there is nothing to send.

Verified on the V3 against Phantump (C++ 2.8.202, 2026-11-28): CLIENT_MUTE
relays nothing, CLIENT cancels its relay when Phantump relays first,
ROUTER_LATE relays late, DMs are ACKed in 0.6 s both ways, telemetry and
LocalStats replies arrive.

Relays append their own hop to a channel-encrypted Traceroute
(`append_route_node` in `radio_task.rs`), and destination nodes answer with
the accumulated route.

## MQTT

As C++ 2.8.202 (`MQTT.cpp`), without JSON (this fork has none):

- Uplink of decoded packets as `ServiceEnvelope` on
  `<root>/2/e/<channel>/!<gateway>` (PKI DMs on `PKI`), map reports on
  `<root>/2/map/`. The C++ filters apply: `via_mqtt`, the OK-to-MQTT bit,
  private broker, the `MQTT` override mode, range test and detection sensor
  never go to the default server.
- Downlink: packets from the broker are checked as C++ and go out on LoRa
  marked `via_mqtt`; they never cancel a relay or stop a retry.
- Direct mode (ESP32 `wifi` builds): `oximesh-mqtt` over embassy-net, keep
  alive 15 s, reconnect after 30 s, no TLS yet.
- Phone proxy (every board, `proxy_to_client_enabled`): the phone app carries
  `MqttClientProxyMessage`s, as C++ does for nRF.
- RAW gateway (OxiMesh only, `/nexus MQTT RAW OFF|UNCOVERED|ALL`, saved in
  `/oximesh.bin`): every received LoRa frame as raw bytes on
  `raw/<REGION>/!<sender>`, first copy within 60 s; UNCOVERED only sends
  frames this node's normal uplink did not already publish (undecodable
  ones, or channels without uplink).

Verified on the V3 (2026-11-28): phone-proxy downlink → V3 → LoRa → Phantump
(marked via MQTT), uplink and RAW through the proxy, and direct mode connected
to Pixie's Mosquitto (`OM MQTT [CONNECTED]`). The direct uplink still needs a
check on the broker side.

## Position and telemetry

The phone can supply a position; the firmware stores it, exposes it in our own
NodeInfo, and rebroadcasts it on `position.position_broadcast_secs` (minimum 30
seconds). The nRF52 boards have an NMEA GPS driver (`oximesh-fw-nrf52`
`gps_task.rs`, behind `module-position-gps`) that feeds the position and the
GPS tab. The ESP32-S3 boards (V4, XIAO) still have no GPS driver.

Device telemetry broadcasts `uptime_seconds`, the current wall-clock time,
channel utilisation and TX airtime on `telemetry.device_update_interval`.
Battery voltage comes from the V3 battery ADC and the Wio P0.31 divider;
environment metrics depend on platform sensors. Both modules
are disabled while their configured interval is zero.

## Display

The V3 SSD1306 is powered by `VEXT` (GPIO36, active low), reset on GPIO21, and
talks I2C at address `0x3C` on SDA GPIO17 / SCL GPIO18. A display init failure
is non-fatal and leaves the node headless.

Screen timeout: an OLED always switches off after a while without
activity, on ESP32-S3 and nRF52 boards, with or without power saving. A
panel that stays lit for good burns in.

| `display.screen_on_secs` | The panel goes dark after |
|---|---|
| set (not 0) | that many seconds, at most 1 hour |
| 0, power saving off | 1 hour |
| 0, power saving on | 600 s (the upstream default) |

One hour is the limit for every setting: the apps' "Always on" (a very
large `screen_on_secs`) switches the panel off after an hour too.

A button or D-pad press on a dark screen only wakes it; a received text
message or a new BLE pairing PIN also wakes it. The panel uses its own
display-off command, not `Vext`: Heltec's `variant.h` says Vext also powers
the LoRa antenna boost, and the C++ firmware only cuts it before deep sleep.
The e-paper panel of the Vision Master E290 has no timeout (it does not
burn in).

Verified on the V3 (a111b22) with power saving on and `screen_on_secs` 15:
the panel switched off after 15 s. Not yet tested on hardware: the timeout
without power saving, the timeout on nRF52, and waking by button, message
or PIN.

The screen now has twelve tabs, each with an inverted 12-pixel header bar:

- **NODE** — owner name, node id, channel, uptime, RX/TX, active transports.
- **NODES** — up to five peers, newest heard first, with id, SNR and hops.
- **CHAN** — the last five received channel broadcasts (`sender: text`).
- **DMS** — the last five received direct messages.
- **LORA** — frequency, SF/BW, coding rate, TX power, hop limit and region.
- **GPS** — fix type/quality, HDOP, per-constellation used/visible satellites,
  total used/visible, latitude, longitude and altitude.
- **RADIO** — BLE name, pairing PIN, connection state, WiFi SSID/state
  and IP.
- **CORE** — OxiCore / MeshCore persona status.
- **RNODE** — OxiRNode / Reticulum persona status.
- **SYS** — heap used/total/free, chip temperature and uptime.
- **RAM** — static, stack (with high-water mark) and heap usage, plus the S140
  reservation on nRF (`n/a` on ESP32).
- **ABOUT** — OxiMesh, version, git commit, `by @derpyspike` and the AGPLv3 license line.

The carousel follows `display.auto_screen_carousel_secs`. A missing display
config defaults to ten seconds; an explicit `0` disables rotation. Pressing the
user button (GPIO0 on V3/V4) always advances one tab and resets the timer. On
the Wio L1, the 5-way control’s left/right buttons move between tabs and its
up/down buttons move between channels. The header clock alternates with the
battery voltage.

CHAN and DMS keep eight received messages each in RAM, newest first, and show
the latest five. Broadcast text goes to CHAN; unicast text addressed to this
node goes to DMS. Sent messages and history across reboots are not shown.

BLE requests security on connection. In `RANDOM_PIN` mode the host generates a
six-digit PIN; in `FIXED_PIN` mode the configured `bluetooth.fixed_pin` is used
(a small vendored `trouble-host` patch). `NO_PIN` uses `NoInputNoOutput`. The UI
switches to RADIO and pauses the carousel while pairing. Both random and fixed
PIN entry were verified from a Linux BlueZ client.

## WiFi

WiFi is built into the firmware and starts only when `network.wifi_enabled` is
true and `network.wifi_ssid` is non-empty. It connects as a station in WPA/WPA2
personal or open mode, then serves the StreamAPI on **TCP 4403**.

Tested on a temporary host hotspot:

- WiFi authentication and association succeeded.
- Static IPv4 (`10.42.0.50/24`, gateway `10.42.0.1`) + TCP worked:
  `meshtastic --host 10.42.0.50 --info` returned the full config.
- DHCP did **not** complete against that NetworkManager hotspot: the stack
  reached link-up but received no lease.

DHCP was then verified on a real router on 2026-11-15 (ba3e2a1): the node got
a lease, `meshtastic --host` read config and traced a route over TCP, and BLE
kept working while WiFi was connected.

`/prefs/config.proto` supports both DHCP and static IPv4 (`network.address_mode`
and `network.ipv4_config`). WiFi is disabled again on the current bench image;
the leftover test SSID is ignored while `wifi_enabled=false`.

The beta ESP radio coexistence is sensitive to startup order. The firmware
starts WiFi authentication/DHCP first, waits up to 20 seconds for a result,
then starts BLE. If WiFi is disabled this wait is skipped.

## Logs

- Heltec V3/V4: plain `esp_println` over UART. Use
  `espflash monitor --port /dev/ttyACM0` without `--log-format defmt`.
- nRF52: on the bench (no debug probe) logs come over USB CDC. Build with
  `boot-delay`, which sends the boot trace as text and waits five seconds so
  the host can attach, and capture with `scripts/capture-nrf-serial.sh`.
  defmt over RTT (`probe-rs run --chip nRF52840_xxAA ...`) still works when a
  probe is attached.

The current V3 boot looks like:

```text
oximesh: main started
oximesh: heltec-v3 board setup
oximesh: scheduler started
oximesh: radio init
ble: advertising as oximesh XXXX
oximesh: radio ready
radio: NarrowPlus SF6/BW62.5 @ 869.618 MHz
tx NodeInfo
```

While BLE is connected and no serial phone is active, the BLE task also logs
GATT reads/writes and reply errors. These lines are suppressed once a serial
phone owns the UART.

## Current on-air behaviour

- NodeInfo at boot and on the configured interval; position and telemetry on
  their configured intervals.
- Broadcast text, or direct text encrypted with PKI when the peer key is known.
- Routing, ACKs and retries as C++ (see "PKI, direct messages and routing").
- Destination-side Traceroute response; relays append their hop.
- SX126x frequency error and received LoRa coding rate are available in
  `RxInfo`; live SF6 packets reported 54/407 Hz and CR 4/5.
- Persisted PKI-derived node number (`0x1B2C3DE4` on the bench unit).

## Verification checklist

- [x] `cargo xtask build --board <name>` succeeds for all five boards.
- [x] V3 serial log shows `radio: NarrowPlus SF6/BW62.5 @ 869.618 MHz`.
- [x] V3 transmits NarrowPlus frames and receives frames.
- [x] V3 `meshtastic --info` works over serial.
- [x] V3 `meshtastic --sendtext` transmits and the TX log reaches the phone.
- [x] V3 `meshtastic --ble-scan` finds `oximesh`.
- [x] V3 BLE GATT exposes the Meshtastic service and the three standard
      characteristics.
- [x] V3 `meshtastic --ble oximesh --info` works.
- [x] V3 `meshtastic --ble oximesh --sendtext ... --listen` transmits and
      returns the TX log record.
- [x] SSD1306 draws with `Baseline::Top`, keeping the first line inside the panel.
- [ ] Visual confirmation of the corrected status screen (needs a human).
- [x] `/prefs` is formatted, written and read back with upstream C littlefs.
- [x] Owner, config and channel changes survive a reboot.
- [x] PKI identity is generated, persisted and survives a reboot with a stable node number.
- [x] `--info` reports `hasPKC: true` and the owner's `publicKey`.
- [x] The C++ PKC decrypt/encrypt vector passes in `oximesh-crypto`.
- [x] `--set-time` is accepted and epoch `last_heard` is used for NodeInfo.
- [x] `/prefs/nodes.proto` is created and loaded across boots.
- [x] Rust XEdDSA signing matches the C++ Crypto signature vector.
- [x] Signed NodeInfo is transmitted and verifies after being relayed back.
- [x] Status carousel advances every 10 s and stops when the setting is 0.
- [x] `--set display.auto_screen_carousel_secs` applies live and persists.
- [x] BLE pairing displays a random PIN and the RADIO tab holds it.
- [x] Entering that PIN manually completes authenticated, encrypted pairing.
- [x] Fixed BLE PIN `123456` completes authenticated pairing on V3.
- [x] Admin getters return `sessionPasskey`; remote setters require it.
- [x] UI config and fixed position survive reboot.
- [x] NodeDB favorite and key-verification flags survive reconnect.
- [x] Flash preference backup/restore/remove ACK cleanly.
- [x] The pinned unified OTA loader is present in `app1` and an OTA request
      reboots into it.
- [x] A C++ Nexus app-only image at `0x10000` boots and preserves OxiMesh
      `/prefs`; OxiMesh reads the state back after the reverse flash.
- [x] CHAN and DMS tabs rotate with the carousel.
- [x] `/nexus-local INFO` from the phone returns a text reply in the app.
- [x] `/nexus-local HELP` pages correctly and `/jent-local TIER STATUS` works.
- [x] Nexus reply headers use `OM`, not `JT`.
- [x] Two-stage Android handshake echoes `ConfigCompleteId` 69420 and 69421.
- [x] `DeviceMetadata.excluded_modules` hides unimplemented module pages.
- [x] App-style `begin_edit_settings`/`set_channel`/`commit_edit_settings`
      returns `QueueStatus` plus routing ACK, and the channel survives reboot.
- [x] A plain `/nexus INFO` from the phone is transmitted to the mesh;
      `-local` stays phone-only.
- [x] A receiving Nexus node answers on the origin channel and queues the same
      answer to its phone (verified on the V3, Jenny, 2026-11-27).
- [x] Jentastic connects and shows the module list (Wio over S140, V3).
- [ ] Add a channel in the Android app UI and verify it across a reconnect.
- [x] Nexus-channel mesh command from a second Nexus-aware node (Phantump).
- [ ] A peer text appears in CHAN and a peer DM appears in DMS.
- [x] A real SF6 node ACKs a PKI direct message from the V3.
- [x] Traceroute from the V3 to a real SF6 node returns the route and SNR.
- [x] The router uses the persisted node number, so unicast packets addressed to
      us are delivered instead of only relayed.
- [ ] A real node accepts Meshtastic remote admin from the V3.
- [ ] A multi-hop next-hop route is observed end to end.
- [x] WiFi associates and serves `--host <ip> --info` over TCP with static IPv4.
- [x] WiFi DHCP gets a lease from a normal router.
- [x] A second node receives the text and reports it on the expected channel.
- [x] CLIENT_MUTE relays nothing; CLIENT cancels its relay; ROUTER_LATE relays.
- [x] DMs ACKed both ways with a C++ node; telemetry replies arrive.
- [x] `meshtastic --ota-update` C++ → OxiMesh → C++; A/B upload and ROLLBACK.
- [x] MQTT proxy downlink reaches a C++ node over LoRa; direct mode connects.
- [ ] MQTT direct uplink seen on the broker.
- [ ] RSSI and SNR are plausible and change with distance/attenuation.
- [x] The radio recovers after a transmit and receives the next frame.
- [ ] Heltec V4 transmits only with the front end powered and does not reset
      under load.
- [ ] Wio L1 RXEN/DIO2 switching produces the expected TX and RX paths.

## Known limitations

- PKI identity, direct messages, remote admin, session passkeys and key
  verification exist. Admin-key rotation is still missing.
- BLE supports random, fixed and no-PIN modes; bonds are persisted. Bluetooth
  disable/mode changes take effect on reboot.
- XEdDSA signing is always enabled for text/NodeInfo/position/telemetry on this
  firmware rather than following the Compatible policy on transmit.
- Remote admin needs `security.admin_key` plus a session passkey; local admin is
  unauthenticated.
- CHAN/DMS history is RAM-only, keeps eight messages, and does not include sent
  messages. NodeDB persists position, telemetry and flags; text history does
  not.
- Next-hop routing follows C++, but the bench is two nodes in range of each
  other, so a multi-hop route has not been exercised end to end.
- Traceroute relays append their hop only for channel-encrypted packets; a
  PKI-encrypted traceroute is relayed unchanged.
- Position comes from the phone on ESP32-S3 boards; only the nRF52 boards have
  a GPS driver.
- Telemetry has uptime/time, channel-utilisation/TX-airtime and battery on V3
  and Wio; environment data depends on platform sensors.
- The firewall and the TIER table persist in `/nexus.bin` (after `SAVE`, as
  C++), but nothing steers the radio by TIER yet: that needs the LR2021
  driver. The SX1262 is a single-demodulator radio, so TIER can
  only rotate RX slots (SF/syncword) one at a time; simultaneous multi-SF needs
  an LR2021.
- No sleep/power management. MQTT has no TLS and no JSON.
- WiFi network config changes are applied on reboot, not live.
- GPIO0 button handling exists. The Android app's admin/config getters work in
  Python-equivalent tests; full Android/Jentastic screen-by-screen validation
  is still pending.
- BLE is behind the `ble` feature and uses `esp-radio` 1.0.0-beta.1 plus a
  vendored `trouble-host` 0.7 (fixed-passkey patch).
- OTA loader packaging exists for ESP32-S3; nRF52 builds are packaged as
  app-only BIN, HEX, UF2 and DFU ZIP (5e26d3b).
- `lora-phy` is pinned to the raw-syncword commit recorded in
  `docs/research/lora-phy.md`.
- The default espflash factory image did not boot on Heltec V3; V3 images use
  the Nexus bootloader/partition table via `scripts/make-esp32-boot-image.py`.
- `xtask image` still needs a proper `--bootloader`/`--partition-table` path
  that actually works with espflash 4.4.0.
