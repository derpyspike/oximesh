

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
  <img alt="MT Protocol" src="https://img.shields.io/badge/MT_Protocol-2.8.3-green?logo=rust">
  <img alt="MC Protocol" src="https://img.shields.io/badge/MC_Protocol-1.19-white?logo=rust">
</p>




---

> [!NOTE]
> *Meshtastic® is a registered trademark of Meshtastic LLC. This project is an independent community initiative and is not affiliated with, sponsored by, or endorsed by Meshtastic LLC.*

---

## What it is

OxiMesh is a full rewrite of [Nexus](https://github.com/derpyspike/jentastic),
the Meshtastic-based C++ firmware, in `no_std` Rust on the
[Embassy](https://embassy.dev) async runtime. One node speaks several mesh
protocols at once, on one radio:

- **Meshtastic.** The full node: routing, NodeDB, PKI direct messages,
  telemetry, MQTT, admin and the phone API over USB, BLE and Wi-Fi. The
  upstream Meshtastic apps work unchanged.
- **MeshCore (OxiCore).** A MeshCore repeater and client, interoperable on
  air with MeshCore. Works integrated in the Meshtastic app, and **MeshCore
  phone apps** connect to the node too.
  You can also use the [Jentastic Android App](https://github.com/derpyspike/nexus-android).
- **RNode (OxiRNode).** The node works as an RNode for Reticulum hosts
  (`rnsd`, Sideband, NomadNet).
- **TIER.** Several spreading factors on one LR2021 radio at once, each
  protocol or protocols on its own tier.
- **LoRaWAN (OxiWAN).** The node can send its telemetry and position to a
  LoRaWAN gateway too. See [OxiWAN](docs/esp915.md).
- **ADS-B.** On LR2021 boards the radio can be switched to 1090 MHz to
  receive aircraft position broadcasts (`/nexus-local SETADSB ON`); whole
  Mode S frames go to the phone over the raw tunnel. The mesh pauses while
  it is on. See the [quick start](docs/quick-start.md#8-ads-b).

The mesh does not have to be LoRa either:

- **FSK and FLRC** (`SETFSK`, `SETFLRC`): faster links between nodes that are
  near each other. FSK works between SX1262 and LR2021 boards, FLRC is
  LR2021 only. See [FSK and FLRC](docs/fsk-flrc.md).
- **The Maxi presets**: 1000 kHz wide LoRa at 863.525 MHz, up to
  104 kbit/s, LR2021 only. See [Maxi presets](docs/maxi-presets.md).
- **IP modem**: IP packets between two computers over the radio, on ESP32-S3
  images built with it. See [IP modem](docs/ip-modem.md).

And around them the **Nexus console** (`/nexus …`): firewall, node lists,
storage and vault, OTA, TIER, relay statistics, noise scans (`FREQSCAN`,
`PRESETSCAN`) and much more, with the same replies as C++.

Not every image carries everything: flash is tight on the nRF52840, and some
modules (Store & Forward, waypoints, canned messages, JenTag) need an ESP32
with PSRAM. [Feature support](docs/feature-support.md) has the full table.


## Start here

- **[Quick start](docs/quick-start.md)**: pick an image, flash it, and use
  the Nexus console, OxiCore, the MeshCore apps, OxiRNode, ADS-B and the
  Oxi Backup.
- **[Hardware support](docs/hardware-support.md)**: 21 boards, ESP32-S3 and
  nRF52840, and which ones have run on hardware.
- **[Feature support](docs/feature-support.md)**: what each image carries,
  the `-oxicore…` image tiers, and the flash left on nRF52.

## Build

Everything builds inside the repo's Nix shell (`flake.nix`), the same on a
laptop and in CI:

```sh
nix develop                                   # the build shell
esp-toolchain                                 # once: the Xtensa toolchain for ESP32-S3
cargo xtask release --defaults spain          # every board, generic and -spain, into dist/
cargo xtask release --boards heltec-v3        # one board
cargo xtask release-plan                      # what would be built
```

Every image comes **generic** (region UNSET, LONG_FAST, the default
channel, as C++) and as **`-spain`** (SFNarrow built in, from
[`defaults/spain.toml`](defaults/spain.toml)); nodes that already have
settings keep them. A board's release features and variants live in its
`board.toml` (`[release]`); the GitHub workflow
(`.github/workflows/release.yml`) runs the same `cargo xtask release`, one
job per board.

Images per builder, with the builder's Nexus channels and master keys
(`OXIMESH_NEXUS_MASTER_KEY_1..4`, never printed), into `outbuilds/<builder>/`:

```sh
./build-oximesh.sh jenny --dry-run                    # show the plan
./build-oximesh.sh jenny --targets heltec-v3          # one board
./build-oximesh.sh jenny --defaults spain             # with SFNarrow built in
```

One board by hand: `cargo xtask build --board <board> --release --features
<list>` (the list replaces the release set). nRF52 builds write `.uf2`,
`.hex`, `.bin` and an Adafruit DFU `.zip`.

## Flashing

> [!WARNING]
> **Back up your settings before you switch firmware, in either direction**
> (`meshtastic --export-config > backup.yaml`). On nRF52 the filesystem is
> converted once, and going back to C++ reformats it. A lost private key
> means a new identity on the mesh.

- **nRF52:** double-tap reset and drag the `.uf2` onto the bootloader drive.
- **ESP32-S3 over USB** (keeps settings and vaults):
  `espflash write-bin --port /dev/ttyUSB0 --baud 921600 0x10000 firmware-app.bin`
- **ESP32-S3 over Wi-Fi**, both ways between C++ and OxiMesh:
  `meshtastic --host <node IP> --ota-update firmware-app.bin`.
- **nRF52 over Bluetooth:** `/nexus-local BLEOTA`, then nRF Connect with the
  `.zip`. New and not tried on hardware yet: keep a USB cable near.

More in the [quick start](docs/quick-start.md#2-back-up-flash-first-boot);
first installs and bring-up details in
[`docs/hardware-bringup.md`](docs/hardware-bringup.md).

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

## Development

```sh
./scripts/check.sh        # fmt, check, test and clippy, in that order
cargo test --workspace
cargo xtask stack --board seeed-wio-tracker-l1   # after a build: worst-case stack chain and margin
```

```text
crates/
  oximesh-proto/                Meshtastic protobufs (generated)
  oximesh-crypto/               keys, channel and PKI encryption, XEdDSA
  oximesh-mesh/                 packets, NodeDB, relay rules
  oximesh-node/                 the platform-neutral node
  oximesh-nexus/                the Nexus console
  oximesh-firewall/             drops, lists, rate limits
  oximesh-meshcore/             MeshCore frames and relay
  oximesh-meshcore-companion/   the MeshCore companion (app) protocol
  oximesh-rnode/                RNode KISS framing
  oximesh-hybrid/               TIER: the multi-SF table and classifier
  oximesh-lorawan/              LoRaWAN class A, for the node and oxilns
  oximesh-store/                LittleFS and the C++ files on flash
  oximesh-radio*/               radio traits, SX126x/LR11x0/LR2021 driver
  oximesh-ui*/                  status screens, SSD1306/SH1106
  oximesh-fw-esp32s3/           ESP32-S3 firmware
  oximesh-fw-nrf52/             nRF52840 firmware
boards/                         board manifests
tools/oxilns/                   the LoRaWAN server (Linux)
tools/oxitun/                   the IP modem's client (Linux)
xtask/                          build, image, flash, proto tasks
docs/                           plans, architecture, ADRs, bring-up notes
```

## Where to read on

- [`docs/quick-start.md`](docs/quick-start.md),
  [`docs/hardware-support.md`](docs/hardware-support.md) and
  [`docs/feature-support.md`](docs/feature-support.md): using it, and what
  runs where.
- [`docs/parity-plan.md`](docs/parity-plan.md): where OxiMesh stands against
  C++ Nexus, goal by goal.
- [`TODO.md`](TODO.md): the working list.
- [`docs/architecture/overview.md`](docs/architecture/overview.md): layers and
  dependency rules.
- [`docs/nexus-coverage.md`](docs/nexus-coverage.md) and
  [`docs/meshtastic-modules.md`](docs/meshtastic-modules.md): command and
  module parity.
- [`docs/meshcore-app.md`](docs/meshcore-app.md) and
  [`docs/rnode/`](docs/rnode/README.md): the MeshCore phone apps and
  OxiRNode in depth.
- [`docs/leds.md`](docs/leds.md): what the status LED and the X1's RGB LED
  show.
- [`docs/ota-plan.md`](docs/ota-plan.md) and
  [`docs/ota-protocol.md`](docs/ota-protocol.md): A/B updates and signed
  updates over the radio.
- [`docs/oxicore.md`](docs/oxicore.md): OxiCore, the MeshCore
  persona, and every `JC` command.
- [`docs/oxicore-room-server.md`](docs/oxicore-room-server.md): a MeshCore
  room hosted on the node, with an identity of its own (boards with PSRAM).
- [`docs/oxicore-repeater-admin.md`](docs/oxicore-repeater-admin.md): logging
  in to an OxiMesh node from the MeshCore app, as to a MeshCore repeater
  (optional feature).
- [`docs/esp915.md`](docs/esp915.md) and [`docs/oxilns.md`](docs/oxilns.md):
  LoRaWAN at 915 MHz in Spain, and the server for it.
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
| Meshtacore firmware | <https://github.com/xejarque/meshtacore-firmware> | Xavi (`xejarque`) and contributors | GPL-3.0 + AGPL-3.0 mix | Basis for the C++ Nexus MeshCore code that OxiCore is ported from; itself a fork of Jentastic |
| MeshCore | <https://github.com/meshcore-dev/MeshCore> | Scott Powell / rippleradios.com; MeshCore project | MIT | Protocol and implementation reference for OxiCore; the companion protocol for the MeshCore apps |
| Dutch-MeshCore MeshCore | <https://github.com/Dutch-MeshCore/MeshCore> | Scott Powell / rippleradios.com; Dutch-MeshCore | MIT | Reference fork for certain OxiCore features. |
| ZephCore | <https://github.com/liquidraver/ZephCore> | `liquidraver` and ZephCore contributors | MIT | OxiCore reference: the adaptive relay timing (`ContentionTracker`) and some MeshCore companion behaviour |
| microReticulum | <https://github.com/attermann/microReticulum> | Chad Attermann (`attermann`) and contributors | Apache-2.0 | C++ Reticulum stack used for JenRNode |
| microReticulum_Firmware | <https://github.com/attermann/microReticulum_Firmware> | Chad Attermann (`attermann`) and contributors | GPL-3.0 | RNode firmware reference for JenRNode |
| RNode_Firmware | <https://github.com/markqvist/RNode_Firmware> | Mark Qvist (`markqvist`) and contributors | GPL-3.0 | Upstream RNode firmware; reference for JenRNode and OxiRNode |
| Columba | <https://github.com/torlando-tech/columba> | `torlando-tech` and Columba contributors | MPL-2.0 | Client API reference for JenRNode and OxiRNode |
| Embassy | <https://github.com/embassy-rs/embassy> | Embassy project and contributors | MIT OR Apache-2.0 | Async runtime, nRF52 HAL, sync and time |
| esp-hal, esp-radio, esp-storage | <https://github.com/esp-rs/esp-hal> | esp-rs and contributors | MIT OR Apache-2.0 | ESP32-S3 HAL, Wi-Fi and BLE radio (with Espressif's precompiled radio libraries), flash; esp-storage vendored |
| TrouBLE (`trouble-host`) | <https://github.com/embassy-rs/trouble> | Embassy project and contributors | Apache-2.0 OR MIT | BLE host on ESP32-S3 (vendored) |
| esp32-unified-ota | <https://github.com/derpyspike/esp32-unified-ota> | Jenny (`derpyspike`) and contributors | GPL-3.0 | The Wi-Fi/BLE OTA loader (MeshtasticOTA) in the second app slot; the Heltec V3 boot image includes the pinned release binary (`scripts/fetch-ota-loader.py`), not compiled from source |
| nrf-softdevice | <https://github.com/embassy-rs/nrf-softdevice> | Embassy project and contributors | MIT OR Apache-2.0 (S140 bindings: Nordic licence) | The S140 SoftDevice BLE stack on nRF52 (vendored) |
| lora-phy | <https://github.com/embassy-rs/lora-phy> | Embassy project and contributors | MIT OR Apache-2.0 | SX126x / LR11x0 radio driver, with OxiMesh's LR2021 driver added (vendored) |
| lora-modulation | <https://github.com/lora-rs/lora-rs> | Louis Thiery and lora-rs contributors | MIT | LoRa modulation types for lora-phy (vendored, with the LR2021's 2.4 GHz bandwidths added) |
| RadioLib | <https://github.com/jgromes/RadioLib> | Jan Gromeš (`jgromes`) and contributors | MIT | LR2021 opcodes, constants and sequences (7.7.1) |
| littlefs2-rust | <https://github.com/duanjr/littlefs-rust> | `duanjr` and contributors | MIT | LittleFS in Rust (vendored, with OxiMesh's fixes) |
| micropb | <https://github.com/YuhanLiin/micropb> | Yuhan Lin (`YuhanLiin`) and contributors | MIT OR Apache-2.0 | Protobuf code for the Meshtastic messages |
| heapless | <https://github.com/rust-embedded/heapless> | Rust Embedded working group | MIT OR Apache-2.0 | Fixed-capacity collections |
| Adafruit SPA06_003 | <https://github.com/adafruit/Adafruit_SPA06_003> | Adafruit Industries | MIT | SPA06 temperature/pressure driver reference |
| Adafruit DRV2605 | <https://github.com/adafruit/Adafruit_DRV2605_Library> | Adafruit Industries | MIT | DRV2605 vibration driver reference |

## Licence

AGPL-3.0-or-later. OxiMesh is a derivative work of the AGPL-licensed Nexus
and indirectly of the variously licenced references above. See [`LICENSE`](LICENSE).

### Additional permission (AGPL §7)

As an additional permission under section 7 of the GNU Affero General Public
License version 3, the copyright holders of OxiMesh give you permission to
combine OxiMesh with the following and to convey the resulting firmware images:

- Nordic Semiconductor's SoftDevice interface (the `nrf-softdevice-*`
  bindings under `LICENSE-NORDIC`) and the SoftDevice it calls;
- Espressif's precompiled radio and PHY libraries (Wi-Fi, BLE, coexistence,
  linked through `esp-radio` / `esp-wifi-sys`).

The terms of the AGPL do not apply to those parts: you need not provide their
source code, and their own licence terms (such as Nordic's restriction to
Nordic chips) continue to apply to them. Everything else in the image stays
under the AGPL. If you modify OxiMesh, you may extend this permission to your
version, but you are not obliged to do so.

<p align="center"><sub>With ♥ by <a href="https://github.com/derpyspike">@derpyspike</a></sub></p>
