# OxiMesh — execution plan

Status: **V3 and Wio in daily bench use; C++ routing, MQTT, Nexus firewall and console, drop-in storage and Wi-Fi OTA in place**. Last updated: 2026-11-28.

Since 2026-11-27 the parity work against C++ Nexus is planned goal by goal in
[`parity-plan.md`](parity-plan.md); this file keeps the original phases, the
contracts and the progress log.

This document is the source of truth for scope and order. It is intentionally
plain Markdown so it can be updated as the work teaches us something.

## 1. Mission

Replace the C++ Nexus firmware with a Rust firmware that is:

- wire-compatible with Meshtastic, JenCore/MeshCore, RNode/Reticulum and
  LoRaWAN peers;
- compatible with the existing on-flash configuration, identity and vaults;
- maintainable by a small team, with small crates and readable code;
- first-class on **ESP32-S3** and **nRF52840**, starting with the boards below.

Full Nexus parity is the long-term goal. The first usable release is a
Meshtastic basic client.

## 2. Locked decisions

| Area | Decision |
|---|---|
| Compatibility oracle | Nexus tag `v2.8.202`, commit `8d66ce8c4` |
| First boards | Heltec V3, Heltec V4, Seeed Wio Tracker L1, Seeed XIAO ESP32S3, nRF52 ProMicro DIY |
| nRF52 bootloader | stock Adafruit 0.10 + S140 v7; never replaced, flash layout fixed |
| v1 client features | text, NodeInfo, Traceroute, phone API/config, channels/PKI, NodeDB |
| Phone apps | Jentastic and upstream Meshtastic, both from day one |
| Stored state | reuse the C++ on-flash formats; migrate at boot without data loss |
| UI | new implementation; one status screen per board family |
| Core memory | `no_std`, allocation-free hot path |
| Code style | modular, readable, comments explain intent |

The C++ project remains read-only reference material. We do not copy its
source into this tree and we do not modify it.

## 3. Scope

### v1 in scope

- Boot, clocks, watchdog, panic handling, logging over USB serial.
- SX1262 radio TX/RX, syncword `0x2B`, hybrid `0x14B4`, TCXO and RF switches.
- Meshtastic channel encryption (AES-CTR), PKI direct messages and XEdDSA
  packet signatures.
- MeshPacket routing: flood, next-hop, duplicate suppression, hop limits.
- NodeDB and `/prefs/*.proto` persistence, compatible with `v2.8.202`.
- Phone API over USB serial, BLE GATT and WiFi TCP.
- Text, NodeInfo and Traceroute modules, plus phone-supplied position and
  device uptime/time telemetry.
- Status screen on SSD1306 (V3) and SH1106 (Wio L1); Heltec V4 TFT is still pending.
- Migration from the C++ firmware on first boot; the C++ `/prefs` filesystem
  round-trips both ways on V3.
- C++-style transmit arbitration: contention window, CAD, airtime/duty cycle.
- Phone AdminMessage surface for owner/config/channels/nodes/admin actions.
- Meshtastic C++ WiFi/BLE OTA handoff using the unified OTA loader in `app1`.

### v1 out of scope

- Full position/telemetry parity. (Partly implemented anyway: V3 and Wio
  battery, ESP32-S3 BME280/BMP280 and INA219/INA260, Wio GPS. ESP32-S3 GPS
  for V4/XIAO is still missing.)
- Wi-Fi web UI, store-and-forward, ATAK, range test.
- JenWAN, JenTag, microReticulum.
- Full TFT/touch UI, keyboard, games.

Moved into scope since (see `parity-plan.md`): MQTT (done 2026-11-28), the
Wi-Fi OTA upload (done both ways, plus A/B), JenCore/OxiCore and OxiRNode,
TIER and LR2021 multi-SF on the Seeed Mesh-Tracker-X1, the I2C sensors that
matter.
- Portduino, RP2040/RP2350, STM32WL, nRF54, other ESP32 variants.

## 4. Hardware targets

| Board | MCU | Radio | Display | Other |
|---|---|---|---|---|
| Heltec V3 | ESP32-S3 | SX1262 | SSD1306 | no GPS, WiFi/BLE |
| Heltec V4 | ESP32-S3 | SX1262 + GC1109/KCT8103L frontend | TFT | PSRAM, L76K GPS, WiFi/BLE |
| Seeed Wio Tracker L1 | nRF52840 | SX1262 | SH1106 @ 0x3D | L76K GPS, QSPI P25Q16H, S140 v7 SoftDevice |
| Seeed XIAO ESP32S3 | ESP32-S3 | SX1262 expansion | optional SSD1306 | L76K GPS, WiFi/BLE |
| nRF52 ProMicro DIY | nRF52840 | SX1262 | optional | GPS, S140 v7 SoftDevice, headless first |

The V3, V4 and XIAO S3 validate the ESP32-S3 path; the Wio L1 and ProMicro DIY
validate nRF52840, SoftDevice BLE and the internal LittleFS storage path.

## 5. Working principles

1. **Compatibility before elegance.** If the C++ behaviour is odd but peers
   depend on it, mirror it and document why.
2. **Small modules.** One crate, one reason to change. One module, one
   protocol or hardware concern.
3. **Readable code.** Explicit types, short functions, no hidden macro logic.
4. **Comments are part of the code.** Explain invariants, hardware quirks,
   and the C++ function a compatibility path mirrors.
5. **No allocation in the core, heapless first.** Fixed pools, streaming
   codecs, one reply page at a time. Measure RAM (`/nexus RAM`, the stack
   budget in `hardware-bringup.md`) when adding statics or deep calls.
6. **One radio owner.** A single radio loop (`oximesh-node::radio_task`) owns
   the radio. Other tasks send it a `RadioCommand`; personas return
   `PersonaAction::Transmit` and never reconfigure the radio themselves. (The
   lease model in ADR 0003 was never built; see its 2026-11-27 amendment.)
7. **Time is injected.** Protocol and routing code takes `oximesh-time::Millis`;
   host tests can drive wraparound deterministically.
8. **Every compatibility change gets a vector.** Capture bytes from the C++
   oracle under `tests/vectors/`, not just a self-round-trip.

## 6. Crate map

```text
oximesh-proto          protobuf and wire codecs; no hardware, no policy
oximesh-crypto         hashes, key derivation, channel and PKI encryption
oximesh-time           wrap-safe millisecond time and throttles
oximesh-store          LittleFS, /prefs codecs, /nexus.bin and /oximesh.bin vaults,
                       verified writes, the nRF v1 reader and migration
oximesh-radio          radio traits and modulation-neutral configuration types
oximesh-radio-sx126x   SX1262/SX1268/LR11x0 facade over vendored lora-phy
oximesh-mesh           MeshPacket, channels, NodeDB, C++ relay rules and packet
                       history, route health
oximesh-meshcore       MeshCore/JenCore frame and group-text codecs
oximesh-module         module ingress/send contract
oximesh-node           platform-neutral state, admin, radio task and phone data (the hub)
oximesh-nexus          Rust Nexus command parser and status rendering
oximesh-persona        persona seam: Persona, PersonaSet, actions, OxiCore/OxiRNode
oximesh-phone          StreamAPI framing and phone-visible message flow
oximesh-mqtt           minimal MQTT 3.1.1 client packets
oximesh-firewall       the Nexus firewall: drop tags, lists, rate limits, stats
oximesh-policy         protocol classification (its old rule firewall is unused)
oximesh-hybrid         TIER slots, frame classifier and scheduler interface
oximesh-i2c            shared multi-bus I2C access (not used by firmware yet)
oximesh-rnode          RNode/Reticulum KISS framing
oximesh-ui             status model and display abstraction
oximesh-ui-ssd1306     SSD1306/SH1106 status renderer
oximesh-boards         board capabilities (pins live in the firmware crates)
boards/           per-board TOML manifests (PlatformIO env + variant.h)
oximesh-fw-esp32s3     ESP32-S3 entry points and HAL glue
oximesh-fw-nrf52       nRF52840 entry points and HAL glue
oximesh-sim            host simulator and protocol playground
xtask             repository tasks, codegen and oracle checks
```

Dependency direction is enforced by review. The firmware crates depend on
`oximesh-node`, which is the hub over mesh, phone, module, persona, nexus,
store, firewall, hybrid and policy; the firmware also uses radio-sx126x, ui,
boards and (ESP32) mqtt directly. Everything below the firmware crates is hardware independent. See
`docs/architecture/overview.md` §1 for the graph.

## 7. Phase 0 — de-risking spikes

Goal: prove the assumptions that would otherwise sink Phase 1.

| # | Spike | Acceptance | State |
|---|---|---|---|
| 0.1 | Scaffold, docs, oracle worktree | `cargo test --workspace` green; oracle at `v2.8.202` | done |
| 0.2 | `micropb` from `protobufs/` | types generated; prefs codecs and `cargo xtask prefs <dir>` inspector; real C++ captures round-trip (V3, Wio; private golden data) | done |
| 0.3 | SX126x via `lora-phy` | board `InterfaceVariant`, front-end wrapper, `oximesh-radio` adapter and real firmware binaries; Heltec V3 TX/RX verified; Wio L1 LoRa works in non-BLE builds after the SPI MISO/MOSI fix; Wio LoRa under S140 and V4/XIAO/ProMicro hardware paths still pending | in progress |
| 0.4 | nRF52 filesystem | LittleFS v2 in the C++ InternalFS region and geometry (28 KiB at `0xED000`, 128-byte blocks); the C++ v1 image is read and converted once on first boot (one-way by decision); verified on the Wio 2026-11-27 | done |
| 0.4b | ESP32 `/prefs` interop | C++ 2.8.202 and OxiMesh app-only images round-trip on V3 without reformatting; owner and channels preserved both ways | done |
| 0.5 | nRF52 BLE | S140 SoftDevice + host stack works with existing bootloader. Decided: S140 through the vendored `nrf-softdevice` (`ble-s140`). The nrf-sdc/MPSL path (`ble`) is a dead end under the stock S140 bootloader: the watchdog fires with the CPU stuck in `MPSL_IRQ_CLOCK_Handler` (see `docs/nrf52-s140-bringup.md`). S140 is implemented with a fixed PIN and an 8-peer bond table saved to flash; the Wio pairs from Android Settings, completes the Jentastic handshake, sends and receives text and reconnects through its stored bond after a reset (2026-11-27). Open: storing sys attrs for Service Changed | done on Wio |
| 0.6 | ESP32-S3 BLE + USB | Meshtastic GATT service and USB StreamAPI work on V3; both verified with the Python CLI | done |
| 0.7 | Heltec V4 hardware | TFT, PA frontend, PSRAM, GPS, TX power verified | pending |
| 0.8 | PhoneAPI | `meshtastic` CLI over serial, BLE and TCP; Jentastic pairs and completes the handshake on the Wio (S140) | done |
| 0.9 | Board manifests + `xtask boards` | V3, V4, Wio L1, XIAO S3 and ProMicro DIY validate; schema documented | done |
| 0.10 | `xtask build` / `flash` shell | build command, per-board artifacts, flash command and dry-run select the right target/tool | done |
| 0.11 | ESP32-S3 WiFi + TCP | station + TCP 4403; DHCP lease, TCP client and concurrent BLE verified on a real router | done |

Each spike ends with a short note in this file: result, evidence, fallback.

### Suggested order

1. 0.1 (this scaffold) and the oracle checkout.
2. 0.2, because every other spike needs the wire types.
3. 0.3 and 0.4 in parallel: radio and storage are the two hard constraints.
4. 0.5/0.6 BLE, then 0.7 board hardware, then 0.8 the phone loop.

## 8. Phase 1 — Meshtastic basic client

Goal: a node that the phone app can configure and that talks to existing
C++ nodes.

### 8.1 Foundations

- [x] `oximesh-time`: millis, wraparound helpers, `Throttle`, host tests.
- [x] `oximesh-crypto`: channel AES-CTR, X25519, SHA-256 and AES-256-CCM PKI, with C++ PKC vectors.
- [x] `oximesh-proto`: generated Meshtastic messages, bounded decode/encode.
- [x] `oximesh-store`: ESP32 LittleFS v2 and nRF52 internal LittleFS v2 backends write/read `/prefs` and the vaults, every write read back like C++ `SafeFile`. On ESP32, C++ 2.8.202 and OxiMesh read each other's files both ways; on nRF52 the C++ v1 image is converted once (one-way by decision).
- [ ] `oximesh-radio-sx126x`: the V3 SX1262 path is verified; Wio L1 works in non-BLE builds; V4 PA, Wio under S140 and XIAO/ProMicro hardware paths are pending.

### 8.2 Mesh

- [x] `MeshPacket` header encode/decode and packet IDs.
- [x] Channel hashing, PSK handling and AES-CTR decrypt/encrypt.
- [x] PKI identity, NodeNum derivation, direct-message encryption and authenticated decoding.
- [x] XEdDSA packet signing and verification for text, NodeInfo, position and telemetry, pinned by a C++ signature vector.
- [x] Routing as C++ (2026-11-28): relay rules per role, relay cancelling,
  ROUTER_LATE late window, C++ packet history, next hops learned from ACKs,
  retries with flood fallback, intermediate next-hop retries, C++ ACK rules.
- [x] NodeDB persistence through `/prefs/nodes.proto`, including C++ `NodeInfoLite` conversion.
- [x] Text module: TX/RX, received-DM ACK and bounded unicast retransmission.
- [x] Pairwise ACK proofs: HMAC-SHA256 attach/verify with the C++ formula.
- [x] Bounded route-health table and learned next-hop fallback on stale/failed routes.
- [x] Traceroute relay hop insertion with path/SNR append and re-encryption.
- [x] Position rebroadcast and own-node replay; device telemetry broadcasts
  uptime/time, channel utilisation and TX airtime.
- [x] Secondary channels and per-channel key/security handling beyond the primary channel.
- [x] NodeDB position and device/environment telemetry persistence.
- [x] C++-style TX scheduler: queued frames, channel/SNR contention window,
  4-symbol SX126x CAD, duty-cycle gate and 5/3 retry attempts.
- [x] LoRa config application: hop limit, TX enable, rebroadcast mode and the
  OK-to-MQTT bit.
- [x] Remote telemetry, position and NodeInfo requests answered with the C++
  gates; NO_RESPONSE.
- [x] MQTT as C++ (direct over Wi-Fi, phone proxy on every board), plus the
  OxiMesh RAW gateway.
- [ ] NodeDB text-history persistence.
- [ ] GPS, battery and environment sensor drivers. Implemented: V3 battery ADC,
  Wio battery (6d32d12), ESP32-S3 shared-I2C BME280/BMP280 and INA219/INA260,
  nRF NMEA GPS (`gps_task.rs`, `module-position-gps`). Missing: ESP32-S3 GPS
  (V4, XIAO) and nRF environment sensors.

### 8.3 Phone and UI

- [x] StreamAPI 0x94C3 framing (serial) and BLE GATT characteristics.
- [x] `FromRadio` / `ToRadio` flow, config replay, local admin, PKI remote
  admin (authorized by `security.admin_key`) and admin session passkeys.
- [x] NodeInfo and destination-side Traceroute request/response.
- [x] Status screen: 12 tabs (NODE, NODES, CHAN, DMS, LORA, GPS, RADIO, CORE,
  RNODE, SYS, RAM, ABOUT; `oximesh-ui::TAB_COUNT`) with inverted headers, configurable carousel and GPIO0 button rotation. The
  header shows the UTC clock, page position and U/B/W transport flags; SYS
  shows heap usage and chip temperature where available; RAM shows static
  RAM, stack high-water and heap peak. Buttons, the Wio D-pad and the display
  are interrupt-driven, with a screen timeout (a111b22; always applied,
  on nRF too, since 2026-12-13).
- [x] CHAN history is channel-aware; long-press on GPIO0 selects the next
  enabled channel and jumps to CHAN.
- [x] BLE pairing with a random or configured fixed six-digit PIN; bonds are
  stored in `/prefs/ble_bonds.bin` and restored at boot. The Meshtastic GATT
  attributes require an encrypted link. Fixed PIN uses a small vendored
  `trouble-host` patch.
- [x] Transport-generic phone session in `oximesh-node`; serial, BLE and WiFi are
  now thin byte/frame adapters around the shared `PhoneSession`.
- [ ] TFT rendering, battery and GPS on the status screen. GPS tab and the Wio
  header battery voltage exist; TFT rendering is missing.
- [ ] Board bring-up: V3 done (radio/BLE/Wi-Fi/OTA/MQTT). Wio L1: SH1106
  display, LoRa, GPS, battery, D-pad, crash capture, boot banner and S140 BLE
  with the phone app work. V4, XIAO S3 and ProMicro DIY pending.
- [x] nRF52 backend on `oximesh-node`: USB CDC phone transport, internal LittleFS
  `/prefs` storage and the SX126x radio owner. Display and GPS run on the Wio
  L1; the ProMicro has not been flashed.
- [x] S140 SoftDevice BLE GATT transport (`ble-s140`, vendored
  `nrf-softdevice`): Meshtastic GATT service, fixed PIN, 8-peer bond table in
  `/prefs/ble_bonds.bin`; the phone app pairs, completes the handshake, sends
  and receives text and reconnects through the stored bond (2026-11-27).
  Open: storing sys attrs for Service Changed.
- [x] WiFi station: DHCP lease and TCP 4403 verified; `meshtastic --host`
  works as a TCP client and BLE stays usable while WiFi is connected.
- [ ] Position module: phone-supplied position is stored, replayed and
  rebroadcast; the nRF GPS driver exists, the ESP32-S3 GPS driver is pending.
- [x] Phone AdminMessage surface: owner/config/channel/module writes, UI config,
  canned messages/ringtone, contacts, favorites/ignored/muted, NodeDB reset,
  fixed position, backup/restore, factory reset, reboot, DFU and session keys.
- [x] OTA: C++-compatible `MeshtasticOTA` NVS handoff and pinned unified OTA
  loader in `app1`; `meshtastic --ota-update` verified both ways between C++
  and OxiMesh; OxiMesh A/B mode with health check and `ROLLBACK`
  (2026-11-28).
- [ ] Telemetry module: device uptime/time, channel utilisation and TX airtime
  are broadcast; battery (V3, Wio) and ESP32-S3 environment/power metrics are
  implemented; nRF environment sensors are missing.
- [ ] `oximesh-radio-lr2021` and an LR2021 hardware target (post-v1).

### 8.4 Exit criteria

- [x] Rust and C++ Nexus exchange text and ACKed DMs on the same channel
  (V3 ↔ Phantump, 2026-11-28).
- [ ] Official Meshtastic app configures the node and shows NodeInfo.
- [x] Jentastic connects, configures the node and exchanges text (Wio over
  S140, V3 over serial/BLE).
- [x] Traceroute works Rust -> C++ (serial and BLE, verified against SF6).
- [ ] Traceroute initiated by a C++ node reaches the Rust node.
- [x] Reboot preserves identity, keys, channels, NodeDB and config on V3.
- [x] Migration works on V3: C++ and OxiMesh app-only images preserve the
  LittleFS `/prefs` state in both directions.
- [ ] Migration works on all supported boards. Done on the V3 (both ways) and
  the Wio (one-way by decision); V4, XIAO and ProMicro untested.
- [ ] Status screen works on SSD1306 (V3/Wio) and TFT (V4).

### 8.5 Hybrid / multi-protocol foundations

The architecture is fixed in `docs/architecture/hybrid-personas.md`. These are
the seams that must exist before MeshCore, Reticulum or Nexus-RS land.
Command status lives in [`nexus-coverage.md`](nexus-coverage.md) and the active
work list in [`../TODO.md`](../TODO.md).

- [x] Firewall: the C++ Nexus firewall in `oximesh-firewall` (ingress,
  undecodable and egress hooks) replaced the first `oximesh-policy` rule
  firewall (2026-11-27).
- [x] Channel lookup by slot index and on-air hash; phone TX honours
  `MeshPacket.channel`.
- [x] `oximesh-i2c` shared multi-bus device handles (nothing uses it yet; the
  firmwares use `embedded_hal_bus`).
- [x] `oximesh-hybrid` TIER table with protocol and TX-slot lookup.
- [x] Hybrid frame envelope/classifier and scheduler interface; RX slot
  steering is still pending.
- [x] `oximesh-nexus` modular command registry and phone-app console:
  `/nexus`, `/jent` and `-local` roots, `OM` text replies with paging, and the
  first read-only command groups. The full C++ command surface is tracked in
  [`nexus-port-plan.md`](nexus-port-plan.md).
- [x] Nexus settings persist in the C++ `/nexus.bin` vault (SAVE), read at
  boot; the former Rust-owned `/prefs/nexus_state.bin` is removed on the
  first SAVE (2026-11-27).
- [ ] TIER scheduler drives the radio (RX slot rotation on SX1262; simultaneous
  multi-SF on LR2021).
- [x] Persona seam: `oximesh-persona` (`Persona`, `PersonaSet`,
  `PersonaAction`, `HostLink`), `MeshtasticPersona` in `radio_task`, CORE and
  RNODE tabs (9382c26).
- [ ] MeshCore/JenCore persona and phone channel bridge. `OxiCorePersona` is
  raw-frame only; no group decode or phone bridge yet.
- [ ] RNode/Reticulum persona with KISS TCP and NUS BLE. KISS over TCP 7633 on
  ESP32-S3 behind `persona-rnode` (3bc60a4), not verified on hardware; NUS BLE
  not started.
- [ ] Module ingress/send contract for text, telemetry, firewall and commands.
  The `ModuleBus` is wired into radio ingress and drives the nRF
  ExternalNotification module; the other modules do not use it yet.
- [ ] Board I2C bus/device manifests and sensor tasks. `[[i2c]]` sections exist
  in four manifests and ESP32-S3 has a sensor task, but the firmware does not
  read the manifests.

## 9. Post-v1 order

1. Finish position and telemetry (GPS, battery, environment).
2. Nexus command layer and vault.
3. JenCore/MeshCore and hybrid sync.
4. JenRNode/KISS and Reticulum interop.
5. JenWAN and JenTag.
6. LR2021/TIER/Madrid and Seeed X1/RAK3401.
7. UI breadth, sensors, power management, sleep.
8. MQTT/WiFi extras, store-and-forward, ATAK, games.
9. Full parity hardening and release engineering.

The order can change if hardware or user demand says so, but each item must
keep v1 green.

## 10. Compatibility contract

### Meshtastic wire

- Packet header layout, protobuf field numbers and defaults come from
  `protobufs/` at the oracle tag.
- Channel encryption: AES-CTR with a channel-wide PSK.
- PKI: X25519 ECDH, SHA-256, AES-256-CCM with the existing nonce layout.
- Phone framing: `0x94 0xC3`, big-endian 16-bit length, 512-byte limit.

### Stored state

The Rust firmware uses the same paths and formats:

```text
/prefs/config.proto
/prefs/channels.proto
/prefs/module.proto
/prefs/device.proto
/prefs/nodes.proto
/prefs/uiconfig.proto
/prefs/cannedConf.proto  (canned messages, C++ format)
/prefs/ringtone.proto    (ringtone, C++ format)
/prefs/ble_bonds.bin     (BLE bond cache; S140 uses `OXS1` records)
/prefs_backup/           (nRF52 admin backup/restore copy of /prefs)
/nexus.bin               (C++ Nexus vault, v75: freeze flags, firewall masks, ...)
/jencore.bin
/jenwan.bin
```

This is the migration strategy. A successful boot reads the existing files,
verifies identity and channel data, and only writes after the new firmware is
satisfied. The old files are never removed during the first boot.

Plus `/oximesh.bin` for settings only OxiMesh has (C++ ignores it).

Where this stands (2026-11-28): on ESP32-S3 both firmwares read and write the
same files in both directions; on nRF52 the C++ littlefs v1 image is converted
once, by decision. A filesystem that does not mount at all is still formatted
on ESP32-S3. See `docs/architecture/storage-migration.md` §0.

### Operator-visible output

Screen information may be reimplemented, but the values and wire effects must
match. Nexus command replies match C++ word for word (`JT` becomes `OM`); see
`nexus-coverage.md` for the deliberate differences.

## 11. Testing

- Host unit tests for every codec, time helper and crypto primitive.
- Golden vectors generated from the C++ oracle:
  - `/prefs/*.proto` files written by every supported board;
  - `FromRadio`/`ToRadio` captures;
  - Meshtastic packet headers and channel/PKI payloads;
  - later: MeshCore frames, KISS frames and LoRaWAN MAC messages.
- Interop matrix:
  - Rust <-> C++ Nexus over LoRa;
  - Rust <-> official Meshtastic app;
  - Rust <-> Jentastic;
  - Rust <-> `rnsd`/Sideband (post-v1);
  - Rust <-> TTN (post-v1).
- Hardware-in-loop tests with `probe-rs`/`espflash`, plus a serial/TCP harness
  for phone API and mesh checks.
- CI matrix: host checks, nRF52 cross-build, ESP32-S3 cross-build. *(Planned:
  no CI exists yet. `scripts/check.sh` runs the host checks locally.)*

## 12. Risks and fallbacks

| Risk | Impact | Mitigation / fallback |
|---|---|---|
| nRF52 LittleFS v1 cannot be mounted by Rust | breaks migration | resolved: a read-only v1 reader converts the C++ image once (one-way by decision) |
| SoftDevice S140 + embassy integration | BLE and bootloader conflict | spiked both; `nrf-sdc`/MPSL fails under the stock S140 bootloader, so S140 via vendored `nrf-softdevice` (`ble-s140`) is the path; UF2/DFU flow preserved |
| espflash default factory image does not boot on V3 | cannot flash a working merged image from `xtask image` | use the Nexus bootloader helper (`scripts/make-esp32-boot-image.py`) until a proper bootloader path is built |
| Heltec V4 PA/frontend control | wrong power or RX path | dedicated board HAL spike; measure output and sensitivity |
| nRF52 RAM pressure | no room for BLE + mesh | no-alloc core, fixed pools, compile-time node caps |
| SX126x quirks (LDRO, IQ, TCXO, AGC) | no interop | vendored `lora-phy` plus differential tests against C++; board hooks stay ours |
| Vendored `lora-phy`, `trouble-host`, `esp-storage` and `nrf-softdevice` drift from upstream | missed fixes, harder updates | keep patches tiny (`OXIMESH-PATCH.md` where present: `trouble-host` and `nrf-softdevice`), re-apply on version bumps and run V3 and Wio hardware smoke tests |
| OTA loader version drifts | incompatible upload path | pin `derpyspike/esp32-unified-ota` v1.0.2 by SHA-256 in `scripts/fetch-ota-loader.py` |
| ESP32 RAM: the V3 main stack is what `.data`/`.bss` leave | boot loops or crashes when statics grow | measured budget and `/nexus RAM` (`hardware-bringup.md`); heapless and streaming first; 50-node NodeDB on the V3 |
| Oracle drift | tests chase a moving target | pin `v2.8.202`; update only by deliberate decision |
| Board manifest drifts from `variant.h` | wrong pins or capabilities at runtime | `cargo xtask boards` validation, manifest review against the oracle variant, and a hardware smoke test per board |
| Cargo feature unification | wrong board build | separate firmware crates; compile-time board selection |

## 13. Open questions

- ~~OTA end to end on ESP32.~~ Done 2026-11-28: Wi-Fi OTA both ways with the
  stock CLI, plus A/B mode. nRF52: UF2 drag-drop and DFU are packaged
  (5e26d3b) but not yet tested on hardware as an update path.
- ~~nRF52 BLE stack: decide `nrf-softdevice` vs `nrf-sdc` after spike 0.5.~~
  Decided 2026-11-19: S140 via `nrf-softdevice` (see 0.5).
- GPS/battery/environment: finish before the Nexus command layer, or after it?
- Whether the host simulator should also speak TCP to a real node in Phase 1,
  or stay a pure protocol harness until Phase 2.

## 14. Progress log

| Date | Change |
|---|---|
| 2026-11-14 | Scaffold created; oracle worktree pinned at `v2.8.202`; core crate skeletons and first tests added. |
| 2026-11-14 | `cargo xtask proto` generated all 28 Meshtastic proto files; `ChannelSettings` wire bytes pinned by a test. Real `/prefs` vectors still needed. |
| 2026-11-14 | Added `/prefs` codecs (config, channels, module, device, nodes, uiconfig) with a `ChannelFile` wire vector and a `cargo xtask prefs <dir>` capture inspector. |
| 2026-11-14 | Added the 16-byte `MeshPacket` header codec with the C++ field order and flag-bit layout pinned by a vector. |
| 2026-11-14 | Added channel AES-CTR, channel/PKI nonce helpers, PSK expansion and the channel hash, pinned by RFC 3686 and C++ vectors. |
| 2026-11-14 | Added the complete radio frame codec (header + encrypted `Data`), pinned by an independently generated text-message ciphertext vector. |
| 2026-11-14 | Added the resolved channel table: roles, primary selection, hashes, PSK expansion and secondary-key borrowing from `/prefs/channels.proto`. |
| 2026-11-14 | Investigated `lora-rs/lora-rs`: pinned `lora-phy` supports raw `0x24B4`/`0x14B4` syncwords and LR11x0. Decision recorded in ADR 0005; own driver now only needed for LR2021/SX128x. |
| 2026-11-14 | Added `boards/*.toml` for Heltec V3, V4 and Wio L1 plus `cargo xtask boards` validation. This is the PlatformIO env/variant replacement; see `docs/architecture/build-system.md`. |
| 2026-11-14 | Added `Gc1109Frontend` board glue and the `MeshtasticRadio` `lora-phy` adapter: syncword switching, TX/RX, RSSI/SNR mapping and error translation, with host tests. |
| 2026-11-14 | Added `cargo xtask build` and `cargo xtask flash` paths: manifest lookup, feature merge, target selection and tool selection, with `--dry-run`. |
| 2026-11-14 | Added real smoke firmware for Heltec V3, Heltec V4 and Wio L1. All three cross-compile; artifacts land in `out/<board>/<profile>/`. Hardware TX/RX is not yet verified. |
| 2026-11-14 | Added `cargo xtask image` for ESP32 app and factory `.bin` images; V3 artifacts are generated under `out/heltec-v3/release/`. |
| 2026-11-14 | Heltec V3 smoke firmware verified on hardware: 44-byte NarrowPlus frames TX/RX with valid RSSI/SNR; RX now decodes and prints the Meshtastic payload. |
| 2026-11-15 | Found the default espflash factory bootloader boot-loops on this V3. Added `scripts/make-esp32-boot-image.py` to wrap the app with the known-good Nexus bootloader/partition table; the resulting V3 image boots and radios successfully. Serial logging moved to plain `esp_println` and the default CPU clock. |
| 2026-11-15 | Added the bounded NodeDB, packet-history duplicate suppression, flood router, relay header rewrite, NodeInfo/text/ACK payload helpers and the SSD1306 status renderer. |
| 2026-11-15 | Added the `PhoneApi` state machine, serial StreamAPI task and live packet/log flow. `meshtastic --info`, `--sendtext` and `--listen` work over serial; `--sendtext --listen` shows the TX log record. |
| 2026-11-15 | Added the BLE GATT transport (`esp-radio` 1.0.0-beta.1 + `trouble-host` 0.7) behind the `ble` feature. `--ble-scan` finds `oximesh`, `--ble oximesh --info` works, and BLE text TX returns the TX log. |
| 2026-11-15 | V3 now boots the combined firmware: radio, NodeDB/router, status screen, serial phone API and BLE. Flash remained untouched; state is RAM-only. |
| 2026-11-15 | Fixed the SSD1306 top-line clipping with `Baseline::Top`. |
| 2026-11-15 | Added pure-Rust LittleFS `/prefs` persistence, local AdminMessage writes (owner/config/channel), and the storage serialisation task. Owner/config/channel changes survive reboots. |
| 2026-11-15 | Added a WiFi station and TCP StreamAPI server on 4403. Static IPv4 + `meshtastic --host <ip> --info` verified; DHCP against a temporary hotspot timed out and needs a real-router retest. |
| 2026-11-15 | Added X25519/SHA-256/AES-256-CCM PKI with C++ PKC vectors, generated and persisted a node identity, derived the node number from the public key, and added PKI DMs plus authorized remote admin. |
| 2026-11-15 | Added `/prefs/nodes.proto` persistence via the C++ `NodeInfoLite` shape, phone-supplied wall-clock time and epoch `last_heard`. |
| 2026-11-15 | Added learned next-hop unicast routing, directed relay filtering, five-attempt DM retransmission and destination-side traceroute responses. |
| 2026-11-15 | Added position rebroadcast/own-node replay and device telemetry (uptime/time). GPS, battery and environment metrics remain. |
| 2026-11-15 | Verified against real SF6 nodes: PKI DM ACK and traceroute Rust -> C++. Fixed the router being initialized with the old hard-coded node number, which caused unicast packets addressed to us to be relayed instead of delivered. |
| 2026-11-15 | Added Meshtastic XEdDSA signing/verification (C++ signature vector pinned), signed text/NodeInfo/position/telemetry, and receive-side policy checks. |
| 2026-11-15 | Added the five-tab SSD1306 UI with inverted header bars, NodeDB/Node/LoRa/radio/About screens, configurable carousel (default 10 s, 0 disables) and GPIO0 button rotation. Settings changed over admin now update live where possible. |
| 2026-11-15 | Added BLE security with a random six-digit pairing PIN, shown on the RADIO tab and held while pairing. Manual PIN entry completed authenticated encrypted pairing. |
| 2026-11-15 | Added separate CHAN and DMS status tabs backed by eight-message RAM histories, fed by received broadcast and unicast text. |
| 2026-11-15 | Redesigned `oximesh-radio` around modulation-neutral LoRa/GFSK/FLRC configs and richer receive metadata. |
| 2026-11-15 | Added Seeed XIAO ESP32S3 and nRF52 ProMicro DIY SX1262 manifests, board specs, ESP32 profile and nRF52 smoke profile. Both build. |
| 2026-11-15 | Vendored lora-phy and added SX126x frequency-error and RX coding-rate reads. V3 reported 54/407 Hz error and CR 4/5 on live packets. |
| 2026-11-15 | Extracted `oximesh-node` with platform-neutral state/defaults, admin handling, a generic `Radio`-driven radio task, chat history and phone API data source. ESP32 now re-exports these modules. |
| 2026-11-15 | Finished the `oximesh-node` core move with reusable platform hooks (clock, logger, RNG, device ID) and a firmware data source shared by serial/BLE/WiFi. V3 reflashed and still traceroutes `!0a1b2c67`; latest image sha256 `839e8fcb…`. |
| 2026-11-15 | Added the shared `PhoneSession` in `oximesh-node`; serial, BLE and WiFi now only move bytes and frames in and out. Serial info/traceroute and BLE info/text were re-verified on V3 after the refactor. |
| 2026-11-15 | Made BLE connections bondable and persisted the host bond list in `/prefs/ble_bonds.bin`. A reset restored the bond and reconnected with `EncryptedAuthenticated` without a new PIN. |
| 2026-11-15 | Required encryption on the Meshtastic GATT attributes. An unpaired client is now rejected instead of reading the phone API; a restored bond still reconnects silently. |
| 2026-11-15 | Added the hybrid foundations: `oximesh-policy` firewall hooks, secondary-channel lookup/TX, `oximesh-i2c` shared bus handles and the `oximesh-hybrid` TIER table. Architecture recorded in `docs/architecture/hybrid-personas.md`. |
| 2026-11-15 | Added the first `oximesh-nexus` slice: TIER/FIREWALL status parsing and rendering. Secondary TX was verified on V3 by adding, using and deleting channel index 1. |
| 2026-11-15 | Added hybrid frame classification, MeshCore header/group-text codecs, RNode KISS codec, module bus contract, I2C board manifests, ACK proofs, route health, traceroute relay hops, battery/environment hooks and long-press channel selection. `/nexus TIER` and `/nexus FIREWALL` were verified over self-text on V3. |
| 2026-11-15 | Verified WiFi on a real router: DHCP acquired an address, `meshtastic --host` read config and traced a route over TCP, text TX returned a log record, and BLE worked while WiFi stayed connected. |
| 2026-11-15 | Added the nRF52 backend: USB CDC phone transport, 64 KiB heap, platform hooks, internal LittleFS v2 `/prefs` storage and the shared radio owner for the ProMicro and Wio. Both boards build; hardware flashing is pending. |
| 2026-11-15 | Improved the status header: right-aligned page counter and USB/BLE/WiFi flags, with tests for all tab numbers and flag combinations. |
| 2026-11-15 | Added a centered UTC clock and an eight-tab SYS screen with heap used/total/free, uptime, usage percentage and chip temperature. ESP32-S3 has no esp-hal temperature sensor; nRF samples its internal TEMP peripheral. |
| 2026-11-15 | Added a direct ESP32-S3 temperature driver in `oximesh-fw-esp32s3::temp` (the esp-hal `tsens` module is not compiled for this chip). It follows the ESP-IDF SENS/APB_SARADC sequence and eFuse calibration; SYS reports e.g. `DieTemp: 49.7C`. |
| 2026-11-15 | Fixed the two-stage Android handshake: the config-only nonce 69420 was cleared before `ConfigCompleteId`, so the app discarded stage 1. Both 69420 and 69421 are now echoed, `GetDeviceMetadataRequest` is handled, and `DeviceMetadata.excluded_modules` hides modules the firmware does not implement. |
| 2026-11-15 | Phone-visible firmware version is now `2.8.2-OxiMesh_0.1.0`. The generated `DeviceMetadata.firmware_version` capacity was widened from the oracle's 18-byte nanopb cap to 32; protobuf strings are length-delimited, so the wire remains compatible. |
| 2026-11-15 | Every phone `ToRadio` packet now gets a `QueueStatus` with its packet id, matching the C++ phone queue. This unblocks Android/Jentastic manual channel edits, which wait for the queue status before sending the next write. |
| 2026-11-15 | A phone broadcast `/nexus` on a Nexus channel now executes locally and replies on that channel (`SendChannel` radio command), with a phone copy on the same channel. `-local` stays phone-only; non-Nexus broadcasts are transmitted normally. |
| 2026-11-15 | Renamed the project to OxiMesh and all `ot-*` crates to `oximesh-*`. The repository directory and older notes keep their historical `oxitastic` names. |
| 2026-11-15 | Persisted TIER and firewall state to the Rust-owned `/prefs/nexus_state.bin`, added `/nexus SAVE`, and verified Madrid/Clear plus firewall Allow/Drop across V3 reboots. |
| 2026-11-15 | Replaced the monolithic Nexus handler with a command registry and per-domain modules. The phone app is now the console: `/nexus`, `/jent` and `-local` commands answer with paged `OM` text packets. Added INFO/SYS/HEAP/HW/MCUINFO/PHONE/WIFI/TIME/STATS/RSSI/CH/NODES/POS/TELEMETRY and Nexus-channel mesh command ingress. |
| 2026-11-15 | Added compile-time Nexus channel-name overrides (`--nexus-channel`, `OXIMESH_NEXUS_CHANNEL_1/2`), mirroring the C++ `NEXUS_TRUSTED_CHANNEL_1/2` build flags. The bench image trusts `Jenny` plus the default `Nexus2`. |
| 2026-11-15 | Matched C++ Nexus text layouts for RSSI/SHORTRSSI, INFO/SYS/UPTIME/ROLE/HEAP/UTIL/POS/TELEMETRY/CHASH and exposed RX MQTT/PKI/signature state. |
| 2026-11-15 | Added the C++-style LoRa TX scheduler: queued frames, contention-window backoff, 4-symbol CAD, airtime/duty cycle, and 5 unicast / 3 broadcast retries with implicit ACK cancellation. |
| 2026-11-15 | Fixed phone Admin reads: owner/config/UI/connection getters now carry `request_id`; SetOwner merges names without wiping identity; reboot works. |
| 2026-11-16 | Added the rest of the phone Admin surface: session passkeys, favorites/ignored/muted/remove/reset, fixed position, NodeDB positions/metrics, UI config, backup/restore, factory reset, DFU/shutdown hooks and key verification. Applied hop limit, TX enable, rebroadcast mode and OK-to-MQTT. |
| 2026-11-16 | Added a fixed BLE PIN via a vendored `trouble-host` patch and a C++-compatible `MeshtasticOTA` handoff. The pinned v1.0.2 unified OTA loader is embedded in `app1` by the factory-image wrapper. |
| 2026-11-16 | Verified on V3 that a C++ Nexus app-only image at `0x10000` boots on the OxiMesh bootloader, reads the OxiMesh-written LittleFS `/prefs` unchanged, and preserves owner/channels; OxiMesh reads the state back after the reverse flash. |
| 2026-11-16 | Added the Meshtastic module parity matrix, optional `module-*` features, a generated phone exclusion mask, a RAM text backlog drained after the phone handshake, optional NeighborInfo and StatusMessage broadcasts, an nRF NMEA GPS task with corrected Wio GPS UART pins, the V3 battery ADC, shared-I2C BME280/BMP280 and INA219 telemetry with separate environment/power telemetry broadcasts. NodeInfo, NeighborInfo and Position requests are answered on the origin channel; a GPS status tab shows per-constellation satellite counts. Packet IDs are randomized, Nexus replies are jittered/signed, and the OK-to-MQTT bit is applied to all locally originated sends. The module bus is wired into radio ingress and drives an nRF52 ExternalNotification LED pulse. TX now prioritizes ACKs, NAKs failed unicasts to the phone and uses the full C++ regional duty table. The nRF52 backend now renders the full SSD1306 tab set with button rotation and builds a SoftDevice Controller BLE transport on the `ble` feature (hardware validation pending). |
| 2026-11-16 | Board selection is now compile-time: `build.rs` emits `oximesh_board_*` from `OT_BOARD`, and each image links only its own board setup. The Heltec V3 app shrank from 1,828,528 to 1,779,184 bytes with the same feature set; the Wio BLE+GPS+ExternalNotification image went from 782,736 to 778,432 bytes. The nRF52 application region now ends at `0xEC000` (the C++ warm ring is removed, with one 4 KiB page reserved), giving 806,912 bytes of app space and about 28.5 KiB free on the Wio BLE image. |
| 2026-11-16 | Cut firmware weight without removing features: `NodeTable` and `RuntimeState` now use zero-discriminant slots, so their zero-initialized storage lives in `.bss` instead of flash (about 45.6 KiB and 6.0 KiB saved), and `sha2` is unified on 0.10 with `ed25519-dalek` (one SHA-512 implementation). The Wio BLE+GPS+ExternalNotification image fell from 778,432 to 691,312 bytes, leaving 115,600 bytes free; the Heltec V3 app fell from 1,779,184 to 1,671,792 bytes. |
| 2026-11-16 | Finished the TX scheduler's listen-before-talk path: SX126x CAD now exits directly into RX (`CAD_GOTO_RX`) with a bounded RX timeout, so a detected preamble is read without a standby/re-arm gap. A C++-style preamble hold gates TX for one worst-case frame and becomes peekable after the preamble/header grace. Corrupt/damaged RX frames now contribute worst-case airtime to channel utilisation; background RSSI/noise sampling is still pending. |
| 2026-11-16 | Added pure-Rust nRF52 packaging: `xtask build` now writes app-only BIN, Intel HEX, UF2 (family `0xADA52840`) and Adafruit/S140 DFU ZIP artifacts. A separate `xtask package` regenerates them from an existing ELF, and `xtask flash` defaults to the DFU ZIP for nrfutil boards. The BIN/DAT/CRC match `adafruit-nrfutil genpkg` output for the same HEX. |
| 2026-11-18 | Added the persona seam (`oximesh-persona`: `Persona`, `PersonaSet`, `PersonaAction`, `OxiCorePersona`, `OxiRNodePersona`), CORE and RNODE tabs, and reliability fixes: ESP32 RTC watchdog, panic reset, an invalid `config.proto` is no longer overwritten by a fresh key, 64-bit uptime, unicast-to-us is delivered instead of relayed, only real ACKs clear pending TX (9382c26). V3 `--info` re-verified. |
| 2026-11-18 | RNode KISS host link on TCP 7633 in the WiFi task behind `persona-rnode` (3bc60a4). Not verified with a real RNS host. |
| 2026-11-19 | Wio L1 bench state (from the session notes, not a single commit): SH1106 display (421919d, 856fc68), LoRa after the SPI MISO/MOSI order fix, GPS, crash capture and boot banner work in non-BLE builds. The nrf-sdc/MPSL `ble` transport was abandoned: the watchdog fired with the CPU in `MPSL_IRQ_CLOCK_Handler` under the stock S140 bootloader. Brought up S140 BLE through a vendored `nrf-softdevice` (`ble-s140`) with fixed PIN and GAP name (26fa1e9, fc6261a, 3007897). Added RAM tabs with stack high-water and heap peak on both families, streamed FromRadio reads, the Wio five-way D-pad and Wio battery monitoring. |
| 2026-11-22 | S140 phone fixes: FromRadio Read Blob continuations served from the stored value (3e1f4f4), ToRadio write-with-response only (65ed799), FromRadio UUID byte order fixed and bonds persisted as an 8-peer `OXS1` table (0c79acd). Full phone session still to verify. Also: nRF boot banner rebuilds on git changes, ESP32 stack painter kept off the stack guard, UART drains before panic reset, admin/state stack frames shrunk after a V3 overflow (3c7bb65), Nexus local replies broadcast on the request channel (3d01ab3), interrupt-driven buttons/display with opt-in screen timeout (a111b22) and the Nexus `CPU` command for the ESP32 clock (786c0c9). |
| 2026-11-27 | Phase 0/1 of the parity plan in one day: the C++ parity plan with Jenny's scope decisions; golden C++ `/prefs` round-trip test and the console oracle script (420446f); verified LittleFS writes (a12e33b); canned messages and ringtone in the C++ files (cd9fec2); the C++ `/nexus.bin` vault read and written byte-compatible, `nexus_state.bin` retired (27efad1, 48f9cc1, 5bed8c1); the nRF C++ geometry and a littlefs v1 reader that converts the C++ image once, verified on the Wio (a6c1df3, 77a677d, fbc3010); Nexus replies shaped like C++ (signature prefix, C++ paging) and a first batch of commands matching C++ (26b1718, 535268a, 218dd02); the Wio phone connection fixed over S140 (f0a6495, 7b13061). |
| 2026-11-27 | The C++ Nexus firewall: drop tags and ingress rules (c24ad3d), DROP family (91c9dea), FIREWALL status and output drops (ad3cfbb), undecodable relay behind PRIVATE (edba35b), PR lists, RDROP, NIGN (a38e815), rate limits and INVALID (d2de0b7), FSIG and FWS (65b51a7), DROPS extras and IDR (a96170d); FREEZE/DBFLUSH (dfd5959), SAVE with the real result (ce5b190), FAV/IGNORE/DELNODE (4cd8f6b), LS/FS/CAT/RM/LOAD/VAULT/BD (3a30c29). All checked against Phantump. |
| 2026-11-27 | Signing only packets that still fit, as C++ (dcd365e); the NodeDatabase built directly on the heap (614d36b). |
| 2026-11-28 | RAM: the V3 boot loop was a stack overflow; stack and static waste cut (main stack 43.6 → 59.8 KiB, boot peak ~45 → 35.5 KiB), `RAM` command (ba201ad). 50-node NodeDB on the V3 and Wio with C++ eviction and the protected-node limit (86739fa, 9026737). |
| 2026-11-28 | OTA: admin reboot fired again (it never did since 2026-11-16) and the loader switch set the image state as IDF does (95b0b78); `meshtastic --ota-update` verified both ways C++ ↔ OxiMesh; OxiMesh A/B updates with health check, `WIFIOTA`, `OTAMODE`, `ROLLBACK` (e6f0d73). |
| 2026-11-28 | Routing as C++: relay rules per role, relay cancelling, ROUTER_LATE (d70d148); retransmission, next-hop use and ACK rules (592de91); remote telemetry replies, NodeInfo throttles, NO_RESPONSE (bac24e0); CLIENTALWAYS/BASETEXTS (4ff2d89). Verified with Phantump: CLIENT_MUTE silent, CLIENT cancels, DMs ACKed both ways. |
| 2026-11-28 | MQTT as C++: uplink/downlink, direct over ESP32 Wi-Fi and the phone proxy on every board, map reports, `MQTT` command (b3869bb); the OxiMesh vault `/oximesh.bin` and a muxtastic-style RAW gateway (ff9ea88). Proxy downlink → V3 → LoRa → Phantump verified; direct mode connects to Pixie. |
