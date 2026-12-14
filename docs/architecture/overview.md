# Architecture overview

## 1. Shape of the system

OxiMesh is a layered firmware. Hardware-specific code sits at the outside;
`oximesh-node` holds the shared tasks and protocol glue in the middle; data
types and protocol primitives sit at the bottom.

```text
+---------------------------------------------------------------+
| oximesh-fw-esp32s3                 oximesh-fw-nrf52            |
| boot, HAL, USB/UART, BLE, Wi-Fi    boot, HAL, USB CDC, S140    |
| (phone API, OTA, MQTT client),     BLE, flash/LittleFS, GPS,   |
| flash/LittleFS, OTA slots, display display, pins               |
+-------------------------------+-------------------------------+
                                |
        +-----------------------v------------------------+
        | oximesh-node  (the hub)                        |
        | radio task, routing glue, MQTT rules, phone    |
        | service, admin, Nexus context, shared state    |
        +--+------+------+-------+-------+------+-----+--+
           |      |      |       |       |      |     |
   oximesh-mesh -phone -module -persona -nexus -store -firewall
   crypto,      proto  proto   hybrid,  firewall, proto
   proto, time                 meshcore, hybrid,
                               policy,   policy,
                               radio,    radio,
                               rnode,    store
                               time

   oximesh-node also depends directly on oximesh-hybrid, -policy, -radio,
   -crypto, -proto and -time.

   Leaf crates (no workspace deps): oximesh-proto, -crypto, -time, -radio,
   -policy, -meshcore, -rnode, -firewall, -mqtt, -ui, -boards, -i2c.
```

Each firmware crate also depends directly on crates that `oximesh-node` does
not pull in:

- `oximesh-radio-sx126x` (wraps the vendored `lora-phy`, implements
  `oximesh-radio`);
- `oximesh-ui` and `oximesh-ui-ssd1306` (the SSD1306/SH1106 renderer);
- `oximesh-boards`;
- `oximesh-mqtt` (ESP32-S3, `wifi` feature: the MQTT 3.1.1 client packets);
- plus `oximesh-mesh`, `oximesh-phone`, `oximesh-proto`, `oximesh-radio` and
  `oximesh-store` directly (the ESP32 crate also uses `oximesh-crypto` and
  `oximesh-time`; the nRF crate also uses `oximesh-module`).

Host-only crates sit outside the firmware graph: `oximesh-sim` (boards,
crypto, phone, time) and `xtask` (proto, store). `oximesh-i2c` is a workspace
member that nothing depends on yet.

Each line or listing means "depends on". A lower layer never imports a higher
one. The graph is derived from each crate's `Cargo.toml` `[dependencies]` as
of 2026-11-28.

## 2. Runtime model

- Embassy executor, one task per long-lived concern: radio, phone, storage,
  UI/display, buttons, and the periodic module broadcasters (NodeInfo,
  position, telemetry, neighbor info, status).
- Communication between tasks uses `embassy-sync` primitives. Prefer a
  `Channel` for streams, a `Signal` for latest-value notifications, and a
  `Mutex` only for a mutable resource that truly needs sharing.
- Interrupt handlers do the minimum: acknowledge the radio/GPIO and wake a
  task. They do not parse packets or touch the filesystem.
- One radio loop owns the radio: `oximesh-node::radio_task::run`. Other tasks
  never touch the peripheral; they send a `RadioCommand` (`SendPacket`,
  `SendNodeInfo`, `SendBroadcast`, `ReloadLink`, `SendDeferredReplies`,
  `MqttDownlink`) on the `RADIO_COMMANDS` channel in `oximesh-node::state`.
- The radio loop also owns the TX queue (16 frames, C++ order: late frames
  last, then priority, relays before our own). The C++ routing rules are
  plain functions in `oximesh-mesh::relay` (packet history, role policy,
  contention windows, hop rules); `oximesh-node::routing` feeds them our role,
  the Nexus vault switches and NodeDB lookups. Relay cancelling, the
  ROUTER_LATE late window and better-copy replacement are queue operations.
- Received frames are classified by `oximesh-hybrid` and dispatched through the
  persona seam in `oximesh-persona` (`Persona`, `PersonaSet`). Meshtastic runs
  inside `radio_task`; `OxiCorePersona` and `OxiRNodePersona` live in
  `oximesh-persona`. A persona does not transmit itself: it returns
  `PersonaAction::Transmit(TxFrame)` (or `HostData` / `Log`) in a bounded
  `ActionQueue`, and the radio loop queues the frame. The
  `RadioLease`/arbiter model from ADR 0003 was never built; see the amendment
  there.
- MQTT (`oximesh-node::mqtt`) holds the C++ uplink and downlink rules and an
  8-message publish queue. The ESP32 Wi-Fi task drains it to the broker (or
  the phone app drains it in proxy mode); broker messages come back as
  `MqttDownlink` frames and take the normal receive path with transport MQTT.
- The ESP32 Wi-Fi task serves the TCP phone API (4403), firmware uploads in
  A/B mode (3232), the MQTT client and, with `persona-rnode`, the RNode KISS
  port (7633), joined in one task.

## 3. Time

`oximesh-time::Millis` is a 32-bit millisecond timestamp. All comparisons subtract
first, so they survive the 32-bit wrap. `Throttle` is the default way to ask
"has this interval passed?".

Protocol code never reads a clock directly. The firmware passes `Millis` in,
which lets host tests reproduce a wrap or a deadline exactly.

## 4. Memory

- Hot-path crates (`oximesh-proto`, `-crypto`, `-time`, `-radio`, `-mesh`,
  `-phone`, `-store`, `-persona`, `-hybrid`, `-nexus`, `-mqtt` and friends)
  are `no_std` and do not use `alloc`. Heapless and streaming come first:
  Nexus replies are built one page at a time, mesh reply packets one at a
  time.
- `oximesh-node` does use `alloc`: the node database is a
  `Box<NodeDatabase>` built directly on the heap at boot (`defaults.rs`).
- Packet buffers, node tables, the packet history (`max(2 × nodes, 100)`
  records), the TX queue and phone frames have explicit compile-time limits.
  The NodeDB holds 100 nodes by default, 50 on the V3 and the Wio
  (`nodes-50`), with environment metrics in a 40-entry side table.
- The protobuf codec is generated for bounded messages, not dynamic maps.
- Both firmwares provide a heap: ESP32-S3 via `esp-alloc` (storage, Wi-Fi,
  BLE; it peaks at 121 of 136 KiB with Wi-Fi, so it cannot shrink), nRF52 via
  a 64 KiB `linked_list_allocator` heap (`oximesh-fw-nrf52/src/lib.rs`).
  On ESP32-S3 boards with PSRAM the heap has a last, PSRAM region (an
  eighth of the free PSRAM, at most 256 KiB; `oximesh-fw-esp32s3/src/heap.rs`):
  esp-alloc serves the internal regions first, so PSRAM only takes a block
  the fragmented internal heap cannot (Cherubi's `memory allocation of
  2560 bytes failed` panics at the hourly NodeDB save, 2026-12-09). `RAM`
  shows the internal heap and `MB:` its largest free block (now, and the
  lowest seen). Atomics do not work in S3 PSRAM; nothing on the heap uses
  them.
- On the ESP32-S3 the main stack is whatever `.data`/`.bss` leave, so every
  static costs stack. `/nexus RAM` shows the stack high-water mark; the
  budget, the measurements and the patterns that wasted stack are in
  `docs/hardware-bringup.md` ("RAM and stack budget").
- An overflow of the main stack faults instead of writing over the statics
  below it: esp-hal's watchpoint on a guard word on the ESP32-S3, an MPU
  region making the stack's lowest 256 bytes read-only on the nRF52
  (`arm_stack_guard`). Only one frame larger than the guard can jump past
  it. `cargo xtask stack --board <b>` gives the worst-case chain and the
  margin.

## 5. Board abstraction

`oximesh-boards` describes what a board has, not how to drive it:

- MCU family, radio type, display type, RF frontend;
- the SX126x/LR11x0 path uses `lora-phy`, vendored in `vendor/lora-phy` with
  local patches (ADR 0005); LR2021 and later SX128x are planned to use
  dedicated drivers;
- GPS, PSRAM, external flash, SoftDevice presence;
- compile-time board identity used by the firmware crate.

Pin numbers and HAL types live in `oximesh-fw-*`. This keeps the mesh layer free of
ESP-IDF and embassy-nrf types.

## 6. Feature gates

The real feature flags live in each firmware crate's `Cargo.toml`
`[features]`. As of 2026-11-28:

- `firmware` (both): pulls in the HAL and the target-only dependencies.
  `cargo xtask build` enables it; it is off so the host workspace builds.
- Transport, ESP32-S3: `wifi` (on through `firmware`: TCP phone API, A/B OTA
  receiver, MQTT client), `ble` (esp-radio + `trouble-host`), `storage`.
- Transport, nRF52: `ble-s140` (S140 SoftDevice through the vendored
  `nrf-softdevice`, the working path), `ble` (nrf-sdc/MPSL + `trouble-host`,
  a dead end under the stock S140 bootloader), plus diagnostics
  `ble-failsafe`, `ble-disable-s140`, `ble-lfxo`.
- NodeDB size (both): `nodes-50` and `nodes-60`, set by the board manifest
  (C++ `-DMAX_NUM_NODES`); the default is 100.
- Personas: `persona-rnode` (ESP32-S3 only, RNode KISS host link over TCP
  7633).
- Modules (both): `module-neighbor-info`, `module-environment-telemetry`,
  `module-power-telemetry`, `module-detection-sensor`,
  `module-canned-message`, `module-external-notification`, `module-serial`,
  `module-remote-hardware`, `module-status-message`, `module-mesh-beacon`,
  `module-key-verification`, `module-tak`, `module-store-forward`,
  `module-traffic-management`, `module-hop-scaling`, forwarded to the same
  names in `oximesh-node`. nRF52 adds `module-position-gps`. MQTT is not a
  feature: every build has it (over Wi-Fi where there is Wi-Fi, through the
  phone app everywhere).
- UI: `display-tft` (ESP32-S3 capability marker only; no TFT driver yet).
- Debug, nRF52: `crash-capture`, `no-display`, `no-cad`,
  `display-ssd1306-3d`, `boot-delay`, `usb-smoke`, `led-smoke`,
  `busy-led-smoke`, `panic-led`, and the flash tools `fs-dump` and
  `fs-restore`.

The Nexus-style gates (`jencore`, `jentag`, `microreticulum`, `jenwan`,
per-radio `sx126x`/`lr2021`/`sx128x`, `display-ssd1306`) do not exist as
Cargo features. OxiCore and OxiRNode personas are always compiled into
`oximesh-node`.

Because Cargo unifies features across a workspace, each firmware board is its
own binary target. Do not rely on a feature being off merely because another
crate did not enable it.

## 7. Error handling

- Parsing and protocol code returns `Result` and never panics on input.
- Hardware faults are logged and surfaced to the phone or display where
  possible.
- Panics are reserved for programmer errors and boot-time invariant failures;
  the panic handler resets or parks the board with a visible reason.

## 8. Documentation rules

- Crate-level docs explain the crate's responsibility and its boundaries.
- Public items have `///` docs.
- Compatibility-sensitive code cites the C++ source it mirrors.
- ADRs record decisions that would otherwise be re-litigated.

See `docs/adr/` for the decisions behind compatibility-first, no-alloc core,
radio ownership and readability.
