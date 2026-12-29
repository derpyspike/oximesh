# Hybrid personas, TIER, firewall and modules

Status: **persona seam implemented; MeshCore and RNode personas are first
slices**. Last updated: 2026-11-28.

This document fixes the boundaries that let Meshtastic, MeshCore,
Reticulum/RNode, JenWAN and future companion apps share one firmware without a
later rewrite. It was written before MeshCore or Reticulum support landed, so those
implementations fill interfaces instead of reshaping the core.

What exists as of 2026-11-28 (9382c26, 3bc60a4, then the firewall, routing
and MQTT work):

- `oximesh-persona` defines `Persona`, `PersonaSet`, `PersonaAction`
  (`Transmit(TxFrame)`, `HostData`, `Log`), a bounded `ActionQueue`, the
  `HostLink` trait, and two personas: `OxiCorePersona` (MeshCore) and
  `OxiRNodePersona` (RNode KISS).
- Meshtastic is `MeshtasticPersona` inside `oximesh-node::radio_task`. It
  still queues its replies directly; the other personas return actions that
  the radio loop applies.
- `radio_task` classifies each RX frame with `oximesh-hybrid` and dispatches
  it through a `PersonaSet`.

## 1. Layer stack

```text
 phone transports        USB / BLE / TCP / Serial
        |
        v
 persona phone layer     Meshtastic PhoneAPI, MeshCore companion, KISS
        |
        v
 protocol personas       Meshtastic, MeshCore, RNode/Reticulum, JenWAN
        |
        v
 packet policy           oximesh-firewall (Nexus drop masks, lists, rate limits),
                         C++ routing rules (oximesh-mesh::relay)
        |
        v
 radio scheduler         oximesh-hybrid TIER table, RX slot selection, TX arbitration
        |
        v
 radio drivers           SX126x, LR2021, future radios
```

Rules:

1. Only the radio scheduler touches the radio. Today that is the single radio
   loop in `oximesh-node::radio_task`; there is no separate scheduler task.
2. A persona never owns a radio; it asks for a TX slot and receives classified
   RX frames.
3. The firewall sees a protocol-neutral metadata view before and after protocol
   decoding.
4. Phone transports speak to personas through explicit APIs; no transport
   reaches into radio or NodeDB internals.
5. Board code wires buses and devices; protocol code never knows GPIOs.

## 2. Protocol-neutral vocabulary

`oximesh-policy` owns the smallest shared vocabulary:

- `Protocol`: Meshtastic, MeshCore, RNode, JenWan, Unknown.

Its first rule firewall (`Rule` / `Firewall`, with `Direction` and
`PacketMeta`) was replaced by the Nexus bitmask firewall in
`oximesh-firewall` on 2026-11-27 (5bed8c1) and removed on 2026-12-22.

`oximesh-hybrid` owns the radio-table vocabulary:

- `multi_sf`: the C++ TIER table (`MultiSfConfig`, `TierChannels`, presets,
  `validate`), byte-compatible with the vault (see §7).
- `Classifier` and `FrameEnvelope`: which protocol a received frame belongs to.

`oximesh-radio` remains the only place that knows modulation registers; the
TIER table holds SF and syncword bytes, as C++.

## 3. RX and TX flow

RX:

1. Radio scheduler reads the active TIER slot.
2. It classifies the frame by sync word, modulation and persona probes.
3. For Meshtastic: the ignore lists, then `oximesh-firewall`'s private rules
   for frames we cannot decode. A drop ends processing.
4. The owning persona decodes its frame.
5. The packet history decides duplicate, better copy or fallback; then the
   Nexus ingress firewall (drop tags, rate limits, INVALID, FSIG) sees the
   decoded packet. A drop also cancels a queued relay.
6. The C++ relay rules decide deliver, relay or drop; a duplicate may cancel
   our queued relay instead.
7. Delivery goes to the phone persona and local modules; relay goes back
   through the scheduler with the updated hop metadata.

TX:

1. A persona/module submits a frame plus metadata.
2. The firewall checks egress.
3. The scheduler chooses a TX slot for the protocol (or reuses the active slot).
4. The radio driver transmits.
5. Retry/ACK state stays in the persona that needs it, not in the scheduler.

The Meshtastic path follows this shape in `oximesh-node::radio_task`, with
the Nexus firewall (`oximesh-node::firewall`) on ingress, on undecodable
packets and on egress. MQTT downlinks enter the same RX path with transport
MQTT.

## 4. Meshtastic parity

Required before treating parity as complete:

- [x] Secondary channels on RX and TX, including per-channel hashes and keys.
- [x] ACK proofs, route-health scoring and traceroute relay hop insertion.
- [x] C++-style TX arbitration: contention window, CAD, airtime/duty cycle and
  retry policy.
- [x] Channel utilisation and TX airtime telemetry.
- [x] NodeDB position and device/environment telemetry persistence.
- [x] C++ relay rules per role, relay cancelling, ROUTER_LATE window,
  next-hop use and learning, retries with flood fallback, ACK rules
  (2026-11-28).
- [x] Remote telemetry, position and NodeInfo replies with the C++ gates.
- [x] MQTT uplink/downlink, direct and through the phone proxy.
- [ ] GPS, battery and environment sensor drivers. *(Partly done: ESP32-S3
  battery, BME280/BMP280 and INA219/INA260 in `sensor_task`/`battery_task`;
  Wio L1 battery and GPS in the nRF firmware. Still missing: ESP32-S3 GPS
  (V4, XIAO) and nRF environment sensors.)*
- [ ] NodeDB text-history persistence.
- [ ] Official app and Jentastic end-to-end tests.

The channel table resolves all eight slots. `radio_task` selects a key by the
incoming header hash and uses the phone packet's channel index for TX; UI
channel selection and per-channel histories are implemented.

## 5. MeshCore persona

Target compatibility from the C++ Nexus notes:

- Sync word `0x12` (`0x1424` on SX126x), same frequency/SF as the hybrid tier.
- Byte-oriented flood/routed mesh, XEdDSA DMs, AES-128-ECB + truncated
  HMAC-SHA256 group messages.
- `JC:` and `MC:` channel names bridged to Meshtastic phone channels.
- Raw MeshCore tunnel frames delivered to a companion app that runs its own
  decoder.

Status (2026-12-11): all of the above is in. Group texts, DMs and the
`JC:`/`MC:` channel bridge are in `oximesh-node/src/jc_companion.rs`; the
MeshCore companion protocol for the MeshCore phone apps in `mc_companion.rs`
([`../meshcore-app.md`](../meshcore-app.md)); raw frames reach a custom app
over the JRAW tunnel (`raw_tunnel.rs`), not over the RNode KISS socket. The
text below the implementation order is the original plan (2026-11-28).

Implementation order:

1. Frame envelope and classifier. *(done)*
2. MeshCore header/path parser with golden vectors from Nexus. *(parser done;
   golden vectors not captured)*
3. Group RX/TX and bridge to the phone channel model.
4. Companion/raw tunnel.
5. Admin and path commands.

## 6. Reticulum / RNode persona

Target compatibility:

- RNode KISS framing and the 500-byte MTU.
- RNode sync word `0x12`; hybrid receive shares the MeshCore slot.
- TCP KISS server on port 7633 when WiFi is enabled.
- Nordic UART Service BLE persona for Columba/Sideband/NomadNet.
- Raw Reticulum payload tunnel for a host-side RNS stack.

The persona is a bridge, not a Reticulum router. It must be able to run without
Meshtastic and without a phone session.

Status: `OxiRNodePersona` wraps RX frames in KISS `CMD_DATA` and transmits
KISS data frames from the host. On ESP32-S3 the `persona-rnode` feature makes
the WiFi task serve an RNode KISS host link on TCP 7633 next to the Meshtastic
phone API (`wifi_task.rs`, 3bc60a4). This is **not verified on hardware** with
a real RNS host. The NUS BLE persona, the RNode command set (detect, radio
config) and the raw payload tunnel are not implemented, and the persona does
not run without the Meshtastic radio loop.

## 7. TIER / Madrid / Catalonia

TIER is the C++ `MultiSFConfig` (`oximesh-hybrid::multi_sf`): one main
detector and up to three side detectors on the same carrier, each owned by a
protocol (Meshtastic, RNode, MeshCore, or a shared detector), plus up to 8
per-channel Meshtastic TX overrides. It is an LR2021 feature: C++ compiles
`TIER` only for LR2021 boards, and so does OxiMesh.

- Stored as C++ does: the vault fields `multi_sf` (v70) and `tier_channels`
  (v73). `TIER` commands change the vault copy in RAM; `SAVE` or `TIER SAVE`
  writes `/nexus.bin`. At boot and on `LOAD` the C++ `loadVault` checks run
  (an enabled table that does not fit the LoRa link is switched off, SPLIT is
  switched off when TIER is on, bad overrides are dropped).
- `TIER MADRID`, `CAT` and `EU868` are the C++ presets; `MAIN`, `SIDE`, `TX`
  and `TXCHANNEL` edit the table; `validate` is C++ `validateMultiSF`.
- OxiMesh only: `TIER TX MAIN` (also `TX 0` or `TX <main SF>`) sends our
  Meshtastic frames on the main tier when it carries Meshtastic (MESHTASTIC
  or TRIPLESHARED); on the 0x1B hybrid word they go out with 0x2B. C++
  accepts only sides; the value (`meshtastic_tx_slot` 0xFE) makes C++ switch
  TIER off when it loads such a vault. A `TXCHANNEL` side still wins for its
  channel.
- OxiMesh only: `TIER CR <MAIN|1-3|SF5-12> <5-14|OFF>` gives a tier its own
  coding rate for sending, for every protocol on it (OxiRNode STANDALONE keeps
  the host's). Receiving needs no setting: the LoRa header carries the rate.

  | CR | On air | Who can receive it |
  |---|---|---|
  | `OFF` | the node's CR, with the long interleaver (4/7 has none) | as before |
  | 5, 6, 7, 8 | 4/5, 4/6, 4/7, 4/8, normal interleaver | every LoRa chip |
  | 9, 10, 12 | 4/5, 4/6, 4/8, long interleaver (there is no long 4/7, so no 11) | LR2021 and SX1262 (tested); older chips may not |
  | 13, 14 | convolutional 4/6 and 4/8 (`CONVOLUTIONAL` calls them CR8 and CR9) | **LR2021 only** |

  > **Warning:** CR 13 and 14 are LR2021 only. Every node with another radio
  > (SX1262, SX1276, LR1110, ...) loses all your packets on that tier, relayed
  > ones included. Use them only where every node that must hear you has an
  > LR2021.

  A tier's CR wins over `CONVOLUTIONAL`. A higher rate means more air time, out
  of the same duty cycle: at SF8 / 62.5 kHz, 4/8 takes about 24 to 50 % longer
  than 4/5. `TIER MADRID` sets CR 8 on its MeshCore tier, as Spain's MeshCore
  network uses; a table saved before that needs `TIER CR 8 8` (or `TIER MADRID`
  again) and `SAVE`. The MeshCore app and `get radio` show the nearest of 5 to 8.
- OxiMesh only: `TIER MCTX <MAIN|1-3|SF5-12|AUTO>` picks the tier MeshCore goes
  out on, among those that carry it; `AUTO` is the first one, as C++. Choosing
  an SF in the MeshCore app sets the same. `SAVE` keeps it.
- CR and MCTX are stored in bytes C++ reserves in `multi_sf` (each side's `flags`, and
  the main tier's `reserved` byte: CR in the low 4 bits, MCTX in the high 4).
  C++ keeps the bytes and ignores them, so it sends with its own CR and tier.
  Setting a tier again with `MAIN` or `SIDE` clears its CR.
- OxiMesh only: `TIER PWR <MAIN|1-3|SF5-12> <-9..31|OFF>` gives a tier its own
  transmit power, within the region's limit; `OFF` (the default) is the LoRa
  config's. It uses the power bytes C++ already has in `multi_sf`.
- OxiMesh only (2026-12-23, KEEP 2026-12-27): relays can cross between two
  tiers, for example indoor nodes on a fast SF and the large mesh on a slow
  one, or stay on their own. Set per protocol:

  | Command | Heard on A | Heard on B |
  |---|---|---|
  | (none) | relayed on the TX tier | relayed on the TX tier |
  | `TIER SPLIT <MT\|MC> <A> <B>` | relayed on B only | relayed on A only |
  | `TIER BRIDGE <MT\|MC> <A> <B>` | relayed on A and B | relayed on A and B |
  | `TIER KEEP <MT\|MC> <A> <B>` | relayed on A only | relayed on B only |

  `TIER SPLIT <MT|MC> OFF` ends any of them. Both tiers must carry the protocol.
  - The role still decides: a CLIENT_MUTE node relays nothing. Each packet is
    relayed once (BRIDGE: once per SF); a copy heard on the other SF is a
    duplicate, so two such nodes do not loop.
  - A relay heard from another node cancels ours only on the SF it was heard
    on; an ACK for the packet still cancels every copy. Retries of a forwarded
    packet cross the same way.
  - Relays heard on any other tier, or from MQTT, go out as without a split.
    For the pair, the split wins over `TXCHANNEL`.
  - Our own packets are not repeated on the second tier: Meshtastic goes out on
    `TX` / `TXCHANNEL`, MeshCore on `MCTX`. Replies go out on the request's
    tier in both (MeshCore: ACKs, logins, admin replies, discovery answers;
    messages and room posts we send first stay on `MCTX`).
  - With SPLIT a sender never hears its packet relayed on its own SF, so a
    Meshtastic broadcast is retried and may show as not delivered, and the node
    no longer extends the mesh on either SF. BRIDGE does both, for more air
    time.
  - With KEEP the node carries no packet from one SF to the other. A packet
    heard on both is relayed once, on the SF it was heard on first. Our own
    packets still go out on `TX` / `MCTX`.
  - MeshCore packets with a fixed path are treated the same: use BRIDGE when
    the next hop may be on either SF.
- `TIER MADTEST1` to `4` are test presets, `MADRID` with relays crossing:

  | Preset | SF5 | Meshtastic SF6/SF7 | MeshCore SF5/SF8 |
  |---|---|---|---|
  | `MADTEST1` | TRIPLESHARED (0x12) | as MADRID | SPLIT |
  | `MADTEST2` | TRIPLESHARED (0x12) | SPLIT | as MADRID |
  | `MADTEST3` | TRIPLESHARED (0x12) | SPLIT | SPLIT |
  | `MADTEST4` | TRIPLESHARED (0x12) | BRIDGE | BRIDGE |

  All four set `MCTX` to SF8. Any other preset and `CLEAR` end the splits.
  On SF5 our Meshtastic frames go out on 0x12 too, so stock Meshtastic nodes
  (0x2B) and these nodes do not hear each other on that SF. The hybrid 0x1B
  is not used here: at SF5 an LR2021 listening on it heard 0 of 8 frames
  another LR2021 sent on 0x12 (2026-12-23).
- Splits are the vault field `tier_split` (v78, 16 bytes at offset 2723):
  Meshtastic mode (0 off, 1 SPLIT, 2 BRIDGE, 3 KEEP), Meshtastic SFs (the lower in the
  low 4 bits, the higher in the high 4), then the same two for MeshCore; 12
  bytes spare, zero. The vault is saved as v78 only while a split is set, else
  as v77. **Firmware that knows only v77 ignores a v78 vault completely**: end
  the splits and `SAVE` before going back to it.
- The radio side (a preset's main LoRa link, `APPLY`, clearing the side
  detectors, turning the RNode/OxiCore bridges on) goes through
  `NexusContext::tier_radio`, a stub until the LR2021 driver exists.
- The SX1262 has no TIER (one demodulator). Its hybrid sync quirk stays a
  radio-driver capability and must not leak into personas.

Status (2026-11-28): the table and the command match C++ and persist; nothing
steers the radio by TIER yet. The SX1262 hybrid sync word (`0x14B4`, so
MeshCore frames are heard) exists in the driver but has no caller yet.

## 8. Nexus-RS command layer

Nexus commands become a Rust crate/module, not strings scattered through tasks.
`oximesh-nexus` is a transport-neutral command engine: invocation parsing, a flat
`CommandSpec` registry, response paging and one small module per domain. The
firmware implements `NexusContext` and decides where a reply goes.

The phone app is the console. A text starting with `/nexus`, `/jent`,
`/jentastic`, `/jt` or a `-local` root runs locally and is answered with
`TEXT_MESSAGE_APP` packets, so replies appear in the app's message view. Every
reply header starts with `OM`. Long replies are paged as `[i/n]`. A `-local`
root received over RF is rejected. A broadcast command received on a channel
named `Nexus` or `Nexus2` is authorized in the same way as the C++ default
(REQ_SIG off) and answered on that channel.

Settings live in the C++ `/nexus.bin` vault, read and written byte-compatible
(`oximesh_store::nexus_vault`); commands change the RAM copy and `SAVE` writes
it, as in C++. OxiMesh-only settings (MQTT RAW so far) live in `/oximesh.bin`,
written by the same `SAVE`. The full C++ command surface is tracked in
[`../nexus-port-plan.md`](../nexus-port-plan.md) and the status in
[`../nexus-coverage.md`](../nexus-coverage.md).

- `Invocation`: root, target suffix, command and arguments.
- `CommandSpec`: names/aliases, usage, summary, category, scope and `run`.
- `Response`: bounded text plus phone paging.
- `NexusContext`: snapshots and explicit mutations; no HAL access.
- Per-domain modules: `system`, `build_info`, `radio/tier`, `firewall`,
  `firewall_stats`, `drops`, `lists`, `limits`, `signatures`, `node_lists`,
  `files`, `channels`, `nodes`, `telemetry`, `transports`, `time`, `stats`,
  `sigint`, `storage`, `ota`, `mqtt`, `relay_switches`, and later `security`,
  `personas`, `automation`.

Porting order:

1. Read-only status: system, radio, channels, nodes, firewall, telemetry, stats.
2. Safety controls: firewall add/remove/clear, channel selection.
3. Persona controls: RNODE MODE/TCP/BLE/TIER, JC HYBRID/RELAY.
4. Persistence: the C++ vault is read and written (done; TIER fields not
   mapped yet).
5. Everything else, checked against the Nexus command audit.

The command engine must stay usable from the phone, a future admin transport and
companion clients. It must not depend on the Meshtastic PhoneAPI; only the phone
adapter does.

## 9. Messaging/module bus

Status: wired. `oximesh-module` defines the contract and `ModuleBus<N>`;
`radio_task::run_with_modules` feeds it, and the nRF firmware passes its
module set in. Optional modules are compiled in by the `module-*` features.

Target module contract:

- Each module gets an ingress queue and a send handle.
- Modules do not call `radio.transmit` directly.
- Modules declare the ports/protocols they consume.
- A module can be compiled out per board/feature tier.
- Position, telemetry, text bridge, firewall and command modules use the same
  contract.

This is the seam that lets MeshCore/RNode modules coexist with Meshtastic
modules without sharing internal state.

## 10. Modular I2C

Status: `oximesh-i2c` exists and has host tests, but **no crate uses it**. The
firmwares share I2C buses through `embedded_hal_bus` (for example
`CriticalSectionDevice` in the ESP32-S3 `sensor_task`). The rules below are
the intended design.

`oximesh-i2c` provides:

- `SharedBus<B>`: one async lock around a hardware I2C peripheral.
- `Device<'bus, B>`: address plus `write`, `read`, `write_read`.

Multiple buses are independent instances; multiple devices on one bus serialize
through the bus lock. A board can therefore have I2C0 for an OLED and I2C1 for
sensors, or two OLEDs and a BME280 on one bus, without drivers knowing the
difference.

Rules:

- Device drivers receive `Device<'static, BusType>`, never raw pins.
- Bus ownership is declared in board code/manifests.
- Blocking sensor scans happen in sensor tasks, not the radio task.
- Address conflicts are a board configuration error, not a runtime retry loop.

Board manifest shape. `[[i2c]]` sections like this already exist in the V3,
XIAO S3, Wio L1 and ProMicro manifests and are validated by `xtask boards`
(`I2cBusManifest` in `xtask/src/board.rs`), but the firmware does not read
them yet:

```toml
[[i2c]]
name = "display"
sda = "P0_06"
scl = "P0_05"
frequency_hz = 400000

[[i2c.devices]]
kind = "ssd1306"
address = 0x3C

[[i2c]]
name = "sensors"
sda = "P1_04"
scl = "P0_11"

[[i2c.devices]]
kind = "bme280"
address = 0x76

[[i2c.devices]]
kind = "ina219"
address = 0x40
```

## 11. Feature and memory policy

- `no_std` core; `alloc` only behind known costs (LittleFS, the NodeDB on the
  heap; see the ADR 0002 amendments). Heapless and streaming first.
- Feature gates per persona/transport, never per call site.
- Every new crate gets host tests and a stated RAM/flash cost.
- nRF52 internal FS is 28 KiB; a persona that needs large storage must use
  external flash or a compile-time reduction.
- Firewall and TIER tables are fixed-capacity and allocation-free.

## 12. Work sequence

1. Firewall: the C++ Nexus firewall (`oximesh-firewall`) with ingress,
   private and egress hooks (done).
2. Secondary channels (foundation done; UI/history next).
3. Shared I2C bus crate (done, not yet used by firmware).
4. TIER table crate (done).
5. Hybrid frame envelope/classifier and scheduler interface (classifier done;
   scheduler still does not steer the radio).
6. Nexus-RS command layer: 178 commands, mesh and phone paths, C++ vault
   persistence (done for the current set).
7. MeshCore persona and phone bridge (persona seam and raw-frame
   persona done; phone bridge not started).
8. RNode/Reticulum persona and KISS/NUS transports (KISS over TCP 7633 behind
   `persona-rnode`, unverified on hardware; NUS not started).
9. LR2021 multi-SF/TRIPLESHARED scheduler capability.
10. Meshtastic parity completion (routing, replies, MQTT, HopScaling
    and TrafficManagement done; a few optional modules left).

Each step must keep Meshtastic green and must not add a second radio owner.
