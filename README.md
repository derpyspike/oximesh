

<h1 align="center">OxiMesh</h1>

<p align="center">
  <b>A multiprotocol LoRa mesh firmware in Rust and Embassy.</b><br>
  A rewrite of the <a href="https://github.com/derpyspike/jentastic">Nexus / JenTastic</a> firmware for ESP32-S3 and nRF52840.
</p>

<p align="center">
  <i>Made with human reviewed and human curated agentic engineering.</i>
</p>

<p align="center">
  <img src="docs/images/oximesh-splash.png" alt="The OxiMesh boot splash: a pixel cat above &quot;OxiMesh/JenTastic-rs&quot; and &quot;With ♥ by @derpyspike&quot;, lavender on black" width="560">
</p>


<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-no__std-orange?logo=rust">
  <img alt="Embassy" src="https://img.shields.io/badge/async-Embassy-blue">
  <img alt="MCUs" src="https://img.shields.io/badge/MCU-ESP32--S3%20%7C%20nRF52840-blue">
  <img alt="Licence" src="https://img.shields.io/badge/licence-AGPL--3.0-red">
  <img alt="MT Protocol" src="https://img.shields.io/badge/MT_Protocol-2.8.2-green?logo=rust">
  <img alt="MC Protocol" src="https://img.shields.io/badge/MC_Protocol-1.18-white?logo=rust">
</p>




---

> [!NOTE]
> *Meshtastic® is a registered trademark of Meshtastic LLC. This project is an independent community initiative and is not affiliated with, sponsored by, or endorsed by Meshtastic LLC.*

---

## What it is

OxiMesh is a full rewrite of [Nexus](https://github.com/derpyspike/jentastic),
the Meshtastic-based C++ firmware, in `no_std` Rust on the
[Embassy](https://embassy.dev) async runtime. One node speaks several mesh
protocols at once:

- **Meshtastic.** The full node: routing, NodeDB, PKI direct messages,
  telemetry, MQTT, admin and the phone API over USB, BLE and Wi-Fi. The
  upstream Meshtastic apps work unchanged.
- **MeshCore (OxiCore).** Relay, adverts, discovery, trace and
  ping, channels and direct messages, interoperable on air with C++ JenCore
  and MeshCore. Works integrated in the Meshtastic app. **MeshCore phone apps** connect to the node too, over BLE
  (next to Meshtastic) or Wi-Fi. You can also use the [Jentastic Android App](https://github.com/derpyspike/nexus-android)
- **RNode (OxiRNode).** Early: KISS framing over TCP for Reticulum hosts. (Still to implement)
- **TIER.** Several spreading factors on one LR2021 radio at once, each
  protocol on its own tier.

And around them the **Nexus console** (`/nexus …`): firewall, node lists,
storage and vault, OTA, TIER, relay statistics and much more, with the same
replies as C++.

## Boards

| Board | MCU | Radio | On hardware |
|---|---|---|---|
| Heltec V3 | ESP32-S3 | SX1262 | ✅ |
| Heltec V4 | ESP32-S3 | SX1262 | ✅ |
| Heltec Vision Master E290 | ESP32-S3 | SX1262 | ✅ |
| Seeed Wio Tracker L1 | nRF52840 | SX1262 | ✅ |
| Seeed SenseCAP Mesh-Tracker X1 | nRF52840 | LR2021 (TIER) | ✅ |
| Station G2 | ESP32-S3 | SX1262 | ✅ |
| Seeed XIAO ESP32S3 | ESP32-S3 | SX1262 | ✅ |
| CutreTech ESP32-S3 | ESP32-S3 | SX1262 | ✅ |
| CutreTech ESP32-S3 LR2021 | ESP32-S3 | LR2021 (TIER) | ✅ |
| Seeed XIAO ESP32-S3 NiceRF LR2021 | ESP32-S3 | LR2021 (TIER) | ✅ (Javi) |
| Seeed T1000-E | nRF52840 | LR1110 | ✅ |
| RAK WisMesh Tag | nRF52840 | SX1262 | ✅ |
| nRF52 ProMicro DIY SX1262 | nRF52840 | SX1262 | ✅ |
| nRF52 ProMicro NiceRF LR2021 | nRF52840 | LR2021 (TIER) | ✅ |
| Station G3 | ESP32-S3 | SX1262 | builds |
| RAK3401 1W, XIAO nRF52840 Kit, nRF52 ProMicro DIY TCXO (radio detected), ProMicro SX1262 no-screen | nRF52840 | SX1262 | builds |

Each board is one manifest in [`boards/`](boards/), similar to the PlatformIO
environment and variant of the C++ firmware.

### What works currently on the nRF52 trackers

nRF52840 boards have 780 KB for the app and 256 KB of RAM, so their release
builds carry a chosen set of features. ✅ works · ❌ not yet · — not on this
board.

| Feature | Wio Tracker L1 | Mesh-Tracker X1 |
|---|---|---|
| **Radio** | SX1262 | LR2021, with TIER (several SFs at once) |
| Meshtastic core: routing, NodeDB, PKI DMs, traceroute, position, device telemetry, admin, HopScaling | ✅ 50 nodes | ✅ 50 nodes |
| MQTT (through the phone app's proxy) | ✅ | ✅ |
| Nexus console, firewall, `/nexus FAULTS` | ✅ | ✅ |
| OxiCore (MeshCore / JenCore relay, `JC` channels and DMs) | ✅ | ✅ |
| MeshCore phone apps over BLE | in the `-meshcoreapp` release image (`meshcore-app`) | ✅ in the `-meshcoreapp` release image (`meshcore-app`) |
| OxiRNode | in the `-rnode` release image (`persona-rnode`; not with the MeshCore app: flash) | ❌ not in the release set |
| Phone API over BLE and USB | ✅ | ✅ |
| Two BLE apps at once (e.g. Meshtastic + MeshCore) | ❌ | ❌ |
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
| Power telemetry, NeighborInfo, StatusMessage | ❌ not in the nRF build (flash) | ❌ not in the nRF build (flash) |
| Canned messages, Store & Forward, TrafficManagement, RangeTest, DetectionSensor, RemoteHardware, TAK | ❌ | ❌ |
| Crash capture (reset reason and PC/LR, readable over BLE) | ✅ | ✅ |
| USB log trace build (`boot-delay`) | ✅ without the external notification | ❌ does not fit with `meshcore-app` |
| Updates | UF2 | UF2 |
| Flash left in the release image (830ab30) | 23.4 KB (13.2 KB with `meshcore-app`) | 30.6 KB with `meshcore-app` |

## Why Rust, and why this shape
In short, more modular, less hacky and patched than the Nexus firmware, more maintainable, and hopefully in the future just as stable as the Nexus nodes that are the backbone of the Spanish mesh.
So that means:
- **Small crates with one job each.** Protocol, crypto, storage, radio, phone
  transport, routing rules, MQTT, UI and board support stay apart.
- **`no_std` and mostly heapless.** The hot path allocates nothing; RAM is
  tight on both MCUs. Less unpredictability
- **Failsafe subsystems.** A radio, storage, sensor or BLE failure is
  reported (`/nexus FAULTS`) and should never take the node down.
- **Rust all the way down**, apart from what the chip vendors ship closed:
  Nordic's SoftDevice and Espressif's radio libraries. `unsafe` used as least as possible.

## Quick start

Everything builds inside the repo's Nix shell (`flake.nix`), the same on a
laptop and in CI:

```sh
nix develop                                   # the build shell
esp-toolchain                                 # once: the Xtensa toolchain for ESP32-S3
cargo xtask release --defaults spain          # every board, generic and -spain, into dist/
cargo xtask release --boards heltec-v3        # one board
cargo xtask release-plan                      # what would be built
```

Every image comes in two flavours:

- **generic**: a fresh node starts as C++ Meshtastic/Nexus does, region
  UNSET (it neither sends nor listens until you set one), LONG_FAST and the
  default channel;
- **`-spain`**: SFNarrow built in (EU868, 869.618 MHz, BW 62.5, SF7), from
  [`defaults/spain.toml`](defaults/spain.toml).

Nodes that already have settings keep them. Other hardcoded defaults work
the same way, like upstream's `userPrefs.jsonc`: see
[`defaults/README.md`](defaults/README.md). A board's release features and
subvariants (`-meshcoreapp`, …) live in its `board.toml` (`[release]`).
The GitHub workflow (`.github/workflows/release.yml`) runs the same
`cargo xtask release` and drafts a release.

Release images per builder, like the C++ `build-nexus.sh`:

```sh
./build-oximesh.sh jenny --dry-run                    # show the plan
./build-oximesh.sh jenny --targets heltec-v3          # one board
./build-oximesh.sh admins --targets seeed-wio-tracker-l1
./build-oximesh.sh jenny --defaults spain             # with SFNarrow built in
```

Images land in `outbuilds/<builder>/`, named with the commit they were built
from. Master keys reach the firmware at build time
(`OXIMESH_NEXUS_MASTER_KEY_1..4`); the script never prints them.

One board by hand:

```sh
cargo xtask build --board heltec-v3 --release --features wifi,ble,persona-oxicore
cargo xtask build --board seeed-mesh-tracker-x1 --release \
  --features ble-s140,crash-capture,module-position-gps,module-external-notification,persona-oxicore,meshcore-app
```

ESP32-S3 boards need the esp-rs Xtensa toolchain (`espup install --targets
esp32s3`); `cargo xtask build` selects it. nRF52 boards use the normal Rust
toolchain and write `.uf2`, `.hex`, `.bin` and an Adafruit DFU `.zip`.

### Flashing and updates

> [!WARNING]
> **Back up your settings before you switch firmware, in either direction:**
> from upstream Meshtastic or Nexus to OxiMesh, and from OxiMesh back to
> them. Export the configuration with the Meshtastic app or
> `meshtastic --export-config > backup.yaml` (channels, settings and the
> node's keys), and note your Nexus settings. OxiMesh reads the C++ files on
> flash, but a switch can still lose settings: on nRF52 the filesystem is
> converted once, and going back to C++ there reformats it. A lost private
> key means a new identity on the mesh.

- **nRF52:** double-tap reset and drag the `.uf2` onto the bootloader drive.
- **ESP32-S3 over USB** (keeps settings and vaults):
  `espflash write-bin --port /dev/ttyUSB0 --baud 921600 0x10000 firmware-app.bin`
- **ESP32-S3 over Wi-Fi:** the stock Meshtastic CLI works both ways between
  C++ and OxiMesh: `meshtastic --host <node IP> --ota-update firmware-app.bin`.
  `/nexus OTAMODE AB` switches to A/B updates with a health check and
  `/nexus ROLLBACK`.

First installs and the details: [`docs/hardware-bringup.md`](docs/hardware-bringup.md).

## Development

```sh
./scripts/check.sh        # fmt, check, test and clippy, in that order
cargo test --workspace
```

```text
crates/
  oximesh-proto/                Meshtastic protobufs (generated)
  oximesh-crypto/               keys, channel and PKI encryption, XEdDSA
  oximesh-mesh/                 packets, NodeDB, relay rules
  oximesh-node/                 the platform-neutral node
  oximesh-nexus/                the Nexus console
  oximesh-firewall/             drops, lists, rate limits
  oximesh-meshcore/             MeshCore / JenCore frames and relay
  oximesh-meshcore-companion/   the MeshCore companion (app) protocol
  oximesh-rnode/                RNode KISS framing
  oximesh-hybrid/               TIER: the multi-SF table and classifier
  oximesh-store/                LittleFS and the C++ files on flash
  oximesh-radio*/               radio traits, SX126x/LR11x0/LR2021 driver
  oximesh-ui*/                  status screens, SSD1306/SH1106
  oximesh-fw-esp32s3/           ESP32-S3 firmware
  oximesh-fw-nrf52/             nRF52840 firmware
boards/                         board manifests
xtask/                          build, image, flash, proto tasks
docs/                           plans, architecture, ADRs, bring-up notes
```

## Where to read on

- [`docs/parity-plan.md`](docs/parity-plan.md): where OxiMesh stands against
  C++ Nexus, goal by goal.
- [`TODO.md`](TODO.md): the working list.
- [`docs/architecture/overview.md`](docs/architecture/overview.md): layers and
  dependency rules.
- [`docs/nexus-coverage.md`](docs/nexus-coverage.md) and
  [`docs/meshtastic-modules.md`](docs/meshtastic-modules.md): command and
  module parity.
- [`docs/meshcore-app.md`](docs/meshcore-app.md): MeshCore phone apps on
  OxiMesh.
- [`docs/architecture/storage-migration.md`](docs/architecture/storage-migration.md):
  how existing nodes keep their config, keys and NodeDB.
- [`docs/oracle.md`](docs/oracle.md): the pinned C++ reference.
- [`CONTRIBUTING.md`](CONTRIBUTING.md): readability and modularity rules.

## Software bill of materials and bibliography

OxiMesh builds on the following open-source projects: the ones it uses, and
the ones it took code, protocols or specifications from. The vendored ones
keep their licence files under [`vendor/`](vendor/).

| Component | Upstream | Maintainer / organisation | License | Used for |
| --- | --- | --- | --- | --- |
| Nexus / Jentastic firmware | <https://github.com/derpyspike/jentastic> | Jenny (`derpyspike`) and contributors | AGPLv3 | The C++ firmware OxiMesh rewrites, and its specification |
| Meshtastic firmware | <https://github.com/meshtastic/firmware> | Meshtastic project and contributors | GPL-3.0 | Upstream firmware base |
| Meshtacore firmware | <https://github.com/xejarque/meshtacore-firmware> | Xavi (`xejarque`) and contributors | GPL-3.0 + AGPL-3.0 mix | Basis for JenCore; itself a fork of Jentastic |
| MeshCore | <https://github.com/meshcore-dev/MeshCore> | Scott Powell / rippleradios.com; MeshCore project | MIT | JenCore protocol and implementation reference; the companion protocol for the MeshCore apps |
| Dutch-MeshCore MeshCore | <https://github.com/Dutch-MeshCore/MeshCore> | Scott Powell / rippleradios.com; Dutch-MeshCore | MIT | JenCore reference fork for certain features. |
| ZephCore | <https://github.com/liquidraver/ZephCore> | `liquidraver` and ZephCore contributors | MIT | OxiCore reference: the adaptive relay timing (`ContentionTracker`) and some MeshCore companion behaviour |
| microReticulum | <https://github.com/attermann/microReticulum> | Chad Attermann (`attermann`) and contributors | Apache-2.0 | C++ Reticulum stack used for JenRNode |
| microReticulum_Firmware | <https://github.com/attermann/microReticulum_Firmware> | Chad Attermann (`attermann`) and contributors | GPL-3.0 | RNode firmware reference for JenRNode |
| RNode_Firmware | <https://github.com/markqvist/RNode_Firmware> | Mark Qvist (`markqvist`) and contributors | GPL-3.0 | Upstream RNode firmware; reference for JenRNode and OxiRNode |
| Columba | <https://github.com/torlando-tech/columba> | `torlando-tech` and Columba contributors | MPL-2.0 | Client API reference for JenRNode and OxiRNode |
| Embassy | <https://github.com/embassy-rs/embassy> | Embassy project and contributors | MIT OR Apache-2.0 | Async runtime, nRF52 HAL, sync and time |
| esp-hal, esp-radio, esp-storage | <https://github.com/esp-rs/esp-hal> | esp-rs and contributors | MIT OR Apache-2.0 | ESP32-S3 HAL, Wi-Fi and BLE radio (with Espressif's precompiled radio libraries), flash; esp-storage vendored |
| TrouBLE (`trouble-host`) | <https://github.com/embassy-rs/trouble> | Embassy project and contributors | Apache-2.0 OR MIT | BLE host on ESP32-S3 (vendored) |
| nrf-softdevice | <https://github.com/embassy-rs/nrf-softdevice> | Embassy project and contributors | MIT OR Apache-2.0 (S140 bindings: Nordic licence) | The S140 SoftDevice BLE stack on nRF52 (vendored) |
| lora-phy | <https://github.com/embassy-rs/lora-phy> | Embassy project and contributors | MIT OR Apache-2.0 | SX126x / LR11x0 radio driver, with OxiMesh's LR2021 driver added (vendored) |
| RadioLib | <https://github.com/jgromes/RadioLib> | Jan Gromeš (`jgromes`) and contributors | MIT | LR2021 opcodes, constants and sequences (7.7.1) |
| littlefs2-rust | <https://github.com/duanjr/littlefs-rust> | `duanjr` and contributors | MIT | LittleFS in Rust (vendored, with OxiMesh's fixes) |
| micropb | <https://github.com/YuhanLiin/micropb> | Yuhan Lin (`YuhanLiin`) and contributors | MIT OR Apache-2.0 | Protobuf code for the Meshtastic messages |
| heapless | <https://github.com/rust-embedded/heapless> | Rust Embedded working group | MIT OR Apache-2.0 | Fixed-capacity collections |
| Adafruit SPA06_003 | <https://github.com/adafruit/Adafruit_SPA06_003> | Adafruit Industries | MIT | SPA06 temperature/pressure driver reference |
| Adafruit DRV2605 | <https://github.com/adafruit/Adafruit_DRV2605_Library> | Adafruit Industries | MIT | DRV2605 vibration driver reference |

## Licence

AGPL-3.0-or-later. OxiMesh is a derivative work of the AGPL-licensed Nexus
and Meshtastic firmware. See [`LICENSE`](LICENSE).

<p align="center"><sub>With ♥ by <a href="https://github.com/derpyspike">@derpyspike</a></sub></p>
