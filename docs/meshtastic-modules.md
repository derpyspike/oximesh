# Meshtastic module parity matrix

Status snapshot: 2026-11-28. Oracle: Nexus `v2.8.202` (`8d66ce8c4`).

This is the working checklist for Meshtastic protocol/module parity. It is not
the Nexus command surface; commands continue in
[`nexus-coverage.md`](nexus-coverage.md).

## Rules

- Every optional module gets a compile feature named `module-<name>` in
  `oximesh-node` and the firmware crate. The module is compiled out completely
  when that feature is off.
- Runtime enablement comes from `/prefs/module.proto`; compile-time support is
  only a capability gate.
- A module never owns the radio. It receives decoded data through the module
  runtime and asks the runtime to send data.
- Every module must expose its phone-visible config through Admin and update
  `DeviceMetadata.excluded_modules` when compiled out.
- A board that cannot support a module still registers a stub with a clear
  `not supported on this build` response.
- Module memory is fixed-capacity. The ingest path must not allocate.

## C++ target flags

The target matrix comes from the oracle's variant files:

- `variants/esp32s3/heltec_v3/platformio.ini`
- `variants/nrf52840/seeed_wio_tracker_L1/platformio.ini`
- `variants/nrf52840/diy/nrf52_promicro_diy_sx1262/platformio.ini`

Legend: **C** compiled, **O** compiled but runtime-configurable, **X** excluded,
**R** role-gated, **-** not applicable.

| Module | Port | Config | V3 | Wio L1 | ProMicro | OxiMesh status | Phase |
|---|---|---:|---|---|---|---|---|
| Admin | 6 | `_` | C | C | C | local + remote admin, session keys | A2 |
| NodeInfo | 4 | `device.node_info_broadcast_secs` | C | C | C | send/record/rebroadcast; replies with the C++ 12 h / 40% / 30 min throttles | A2 |
| TextMessage | 1 | `text_message` | C | C | C | basic RX/TX + RAM text backlog; local broadcast echo to the phone (529b9de); DM echo pending | A2 |
| Routing | 5 | `_` | C | C | C | C++ relay rules per role (`oximesh_mesh::relay`): relay cancelling, ROUTER_LATE late window, hop-limit keep for favourite infrastructure and Nexus Zero-Hop (manual and auto masks), Nexus hop masks on our own packets, packet history with relayers, next-hop learning from ACKs, retries with flood fallback, intermediate next-hop retries, C++ ACK/NO_RESPONSE rules. HopScaling and TrafficManagement not yet | A2 |
| Traceroute | 70 | `_` | C | C | C | destination response + relay append; C++ initiated untested | A2 |
| Position | 3 | `position` | C | C | C | phone/fixed position, nRF NMEA GPS, request replies (3 min throttle, `request_id`, C++ reply hop limit, NO_RESPONSE without a position) and a GPS status tab; ESP32 GPS pending | A2 |
| DeviceTelemetry | 67 | `telemetry` | C | C | C | uptime/time/util + V3 battery ADC + Wio battery divider (6d32d12); answers device-metrics, LocalStats, environment and power requests (multi-hop broadcasts only as SENSOR/ROUTER/ROUTER_LATE) | A3 |
| EnvironmentTelemetry | 67 | `telemetry.environment_*` | O | X | X | BME280/BMP280 task behind `module-environment-telemetry`; nRF sensors pending | A3 |
| PowerTelemetry | 67 | `telemetry.power_*` | O | X | X | INA219 + `PowerMetrics` broadcast behind `module-power-telemetry`; nRF sensors pending | A3 |
| AirQualityTelemetry | 67 | `telemetry.air_quality_*` | X | X | X | not needed on these targets | - |
| HealthTelemetry | 67 | `telemetry.health_*` | X | X | X | not needed on these targets | - |
| NeighborInfo | 71 | `neighbor_info` | C | X | X | broadcast + throttled request reply behind `module-neighbor-info`; RX/phone graph pending | A2 |
| Waypoint | 8 | `waypoint` | X | X | X | deferred | A4 |
| Geofence | - | `_` | X | X | X | deferred | A4 |
| DetectionSensor | 10 | `detection_sensor` | O | X | X | missing | A4 |
| CannedMessage | - | `canned_message` | O | O | X | strings persist; no input/UI module | A4 |
| ExternalNotification | - | `external_notification` | O | O | X | nRF LED pulse on text/bell behind `module-external-notification`; V3 has no notification output | A4 |
| SerialModule | 64 | `serial` | O | O | C | phone UART only | A4 |
| RemoteHardware | 2 | `remote_hardware` | O | X | X | missing | A4 |
| StatusMessage | 36 | `statusmessage` | O | X | X | broadcast behind `module-status-message` | A4 |
| MeshBeacon | 37 | `mesh_beacon` | O | X | X | missing | A4 |
| KeyVerification | 12 | `_` | C | C | C | NodeDB flag only, with the C++ protected-node limit | A2 |
| TAK/ATAK | 72 | `tak` | R | X | X | missing; role-gated | A4 |
| StoreForward | 65 | `store_forward` | X | X | X | deferred | A4 |
| RangeTest | 66 | `range_test` | X | X | X | deliberately skipped | - |
| TrafficManagement | - | `traffic_management` | X | X | X | lowest optional priority | A4 |
| HopScaling | - | `_` | O | O | O | not built: own broadcasts use the configured hop limit | A4 |
| MQTT | - | `mqtt` | C | C (proxy) | C (proxy) | C++ uplink/downlink, direct over ESP32 Wi-Fi or through the phone proxy on every board, map reports (port 73), OxiMesh RAW gateway; no JSON (as this fork) | A2 |
| Paxcounter | 34 | `paxcounter` | X | X | X | not needed on these targets | - |
| Audio | 9 | `audio` | X | X | X | post-v1 | - |
| AmbientLighting | - | `ambient_lighting` | X | X | X | post-v1 | - |

## Board support

| Board | C++ target status | OxiMesh target |
|---|---|---|
| Heltec V3 | ESP32-S3, SSD1306, no GPS, BLE/WiFi, 50 nodes | first full Meshtastic reference (HW) |
| Seeed Wio Tracker L1 | nRF52840, SH1106 (0x3D), L76K GPS, QSPI flash, BLE, 50 nodes | first nRF52 target (HW) |
| nRF52 ProMicro DIY | nRF52840, headless, optional SSD1306/GPS, BLE | second nRF52 target |
| Heltec V4 | ESP32-S3, TFT, GPS, PA | after V3 and nRF |
| Seeed XIAO ESP32S3 | ESP32-S3, optional SSD1306, GPS | after V3 and nRF |
| Seeed Mesh-Tracker-X1 | nRF52840, LR2021, GNSS, no screen, 50 nodes | the LR2021/TIER board; no manifest yet |

## Optional module features

Both firmware crates forward these to `oximesh-node`:

```text
module-neighbor-info
module-environment-telemetry
module-power-telemetry
module-detection-sensor
module-canned-message
module-external-notification
module-serial
module-remote-hardware
module-status-message
module-mesh-beacon
module-key-verification
module-tak
module-store-forward
module-traffic-management
module-hop-scaling
```

MQTT is not a feature: every build has it (the C++ firmware compiles it into
these targets too; nRF52 uses the phone proxy).

`module-position-gps` is currently an nRF52-only feature because the GPS task
uses the nRF UARTE and board enable pins. `module-environment-telemetry` and
`module-power-telemetry` currently add the BME280/BMP280 and INA219 drivers on
the ESP32-S3 target.

Example:

```sh
cargo xtask build --board seeed-wio-tracker-l1 --release \
  --features module-position-gps,module-neighbor-info,module-status-message
```

## Module runtime contract

Each module must provide:

```text
id / compile feature
wants(portnum)
on_receive(ctx, header, data)
tick(ctx, now)             optional periodic work
on_config_changed(ctx)     optional
```

The runtime owns:

- ingress dispatch after routing, signature and firewall checks;
- the phone packet/log queue;
- the radio TX queue;
- NodeDB and neighbour helpers;
- clock, random and persisted module config;
- the compiled-module list used for phone exclusions.

## Acceptance per module

- Host tests for payload encode/decode and config defaults.
- C++ → OxiMesh and OxiMesh → C++ interop for the module port.
- Phone config get/set, persistence across reboot, and exclusion metadata.
- Runtime disable stops both ingress handling and periodic TX.
- Compile-out produces no dead symbols and reports the module as excluded.
- V3 and both nRF52 targets build; hardware smoke where the board has the
  required hardware.
