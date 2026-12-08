# Compatibility contract

## 1. Oracle

| Item | Value |
|---|---|
| Project | Nexus firmware |
| Tag | `v2.8.202` |
| Commit | `8d66ce8c4` |
| Clean checkout | `../nexus-firmware-v2.8.202` |
| Version file | `version.properties` = 2.8.202 |

The checkout is read-only reference material. Tests may run it, inspect its
files and capture bytes from it. No source is copied into OxiMesh.

`cargo xtask oracle` verifies that the checkout still points at the expected
tag and commit.

## 2. Meshtastic wire contract

- Protobuf definitions come from the oracle's `protobufs/` submodule.
- Field numbers, defaults and enum values must match exactly.
- Packet header: `to`, `from`, `id`, `hop_limit`, `hop_start`, channel hash and
  flags, in the order and bit layout used by `MeshPacket`.
- Channel encryption is AES-CTR with the channel PSK. The nonce is built from
  packet ID, sender and block counter exactly as `CryptoEngine` does.
- PKI direct messages use X25519 ECDH, SHA-256 and AES-256-CCM with the
  existing 12-byte wire overhead.
- Node numbers are derived from the public key with CRC32, matching
  `NodeDB::generateCryptoKeyPair()`.
- `next_hop` and `relay_node` carry the last byte of a node number (0 = none),
  and are forced to 0 for pre-2.3 headers (`hop_start == 0`). The `via_mqtt`
  flag marks packets that came from an MQTT broker.
- Relaying follows `FloodingRouter` / `NextHopRouter` / `ReliableRouter`:
  who relays per role, contention windows, relay cancelling, next-hop use and
  ACK rules are the same as C++ (`oximesh_mesh::relay`, `radio_task`).

## 2a. MQTT contract

- `ServiceEnvelope { packet, channel_id, gateway_id }` on
  `<root>/2/e/<channel|PKI>/!<gateway>`, map reports on `<root>/2/map/`, no
  JSON (this fork ignores `json_enabled`).
- The same uplink filters (`ok_to_mqtt`, private broker, Nexus override mode)
  and downlink filters as `MQTT.cpp`; the phone client proxy uses
  `MqttClientProxyMessage` both ways.
- OxiMesh adds the RAW gateway (`raw/<REGION>/!<sender>`, the muxtastic
  format), off unless switched on.

## 3. Phone contract

Transports:

- USB CDC serial and TCP use StreamAPI framing:
  `0x94 0xC3`, big-endian 16-bit payload length, up to 512 payload bytes.
- BLE uses the Meshtastic GATT service and the existing characteristic UUIDs:

```text
service 6ba1b218-15a8-461f-9fa8-5dcae273eafd
ToRadio f75c76d2-129e-4dad-a1dd-7866124401e7
FromRadio 2c55e69e-4993-11ed-b878-0242ac120002
FromNum   ed9da18c-a800-4f66-a670-aa7547e34453
LogRadio  5a3d6e49-06e6-4423-9944-e9de8cdf9547
```

As of 2026-11-28 neither firmware implements the LogRadio characteristic; the
UUID is listed for completeness. The service, ToRadio, FromRadio and FromNum
UUIDs are served by every BLE stack (ESP32-S3 `trouble-host`, nRF52
`trouble-host`/nrf-sdc and nRF52 S140).

Both Jentastic and the upstream Meshtastic app must be tested. Jentastic may
use Nexus extensions, but the base configuration and text paths must remain
upstream-compatible.

## 4. Stored-state contract

The existing `/prefs/*.proto` files, `/nexus.bin`, `/jencore.bin` and
`/jenwan.bin` are the migration boundary. See
[`storage-migration.md`](storage-migration.md) for the exact paths and the
import algorithm.

The short version:

1. Read the existing files through a compatible filesystem layer.
2. Decode them with bounded protobuf readers.
3. Verify identity, keys, channels and radio configuration.
4. Keep the old files until the new firmware has successfully booted and
   saved its own state.
5. Only then write new-format files, and never remove the old ones during the
   first boot.

Where things stand (2026-11-28):

- ESP32-S3: OxiMesh reads and writes the C++ `/prefs` files and `/nexus.bin`
  byte-compatible; flashing OxiMesh over C++ and back keeps owner, channels,
  config, NodeDB and the vault (verified on the Heltec V3 and on Phantump,
  also by Wi-Fi OTA in both directions). OxiMesh's own settings live in
  `/oximesh.bin`, which C++ ignores.
- nRF52: OxiMesh converts the C++ LittleFS v1 image once into littlefs v2 in
  the same region and geometry (verified on the Wio). Going back to C++ means
  a fresh filesystem; this one-way conversion is a decision, not a gap.
- `/jencore.bin` and the other JenCore files are not used yet.

See `storage-migration.md`.

## 5. Test vectors

Every compatibility-sensitive change is checked against bytes from C++, not
only against our own encoder:

- small vectors sit inline in the unit tests that use them;
- larger ones go under `tests/vectors/` (today a synthetic littlefs v1 image
  for the nRF migration);
- real dumps and console captures from C++ nodes hold keys and node names, so
  they stay in the private `../oximesh-golden` checkout and tests read them
  through an environment variable (see `docs/oracle.md`).

Rules:

- Prefer captured bytes from the oracle over hand-built examples.
- Keep vectors synthetic where possible. Redact node IDs, keys and personal
  messages.
- A vector file describes where it came from and which test consumes it.

## 6. Interop matrix

| Area | Peer | Status (2026-11-28) |
|---|---|---|
| Text, broadcast and DM with ACK | C++ Nexus | verified on air (V3 ↔ Phantump) |
| Relay cancelling, roles | C++ Nexus | verified on air (CLIENT, CLIENT_MUTE, ROUTER_LATE) |
| Telemetry / LocalStats requests | C++ Nexus, Meshtastic CLI | verified |
| Config/NodeInfo | Official Meshtastic app, CLI | verified over serial, BLE and TCP |
| Config/NodeInfo | Jentastic | earlier sessions; re-test with Wi-Fi on is open |
| Traceroute | C++ Nexus | relay append verified; C++-initiated untested |
| Wi-Fi OTA | C++ Nexus ↔ OxiMesh | verified both ways with `meshtastic --ota-update` |
| MQTT downlink/uplink | broker via phone proxy | verified; direct mode connects to Pixie |
| Nexus console replies | C++ Nexus captures | compared with `scripts/nexus-oracle.py` per command |
| JenCore text/path | MeshCore companion | post-v1 |
| RNode | `rnsd` / Sideband / Columba | post-v1 |
| LoRaWAN | TTN | post-v1 |

## 7. What may change

- Rust-internal types, module boundaries and task layout.
- Screen layout. Nexus command replies match C++ word for word, with the
  `JT` header renamed to `OM`; deliberate differences are listed in
  `docs/nexus-coverage.md`.
- Storage implementation, as long as the import and export shapes stay
  compatible.
- Performance characteristics, provided timing and duty-cycle behaviour remain
  legal and observable behaviour does not regress.

What may not change without an explicit compatibility decision:

- protobuf field numbers or enum values;
- packet header layout;
- crypto nonce construction;
- phone framing;
- `/prefs` and `/nexus.bin` file formats (OxiMesh-only settings go to
  `/oximesh.bin`);
- BLE UUIDs and characteristic semantics.
