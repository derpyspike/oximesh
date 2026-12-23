# The MeshCore app on OxiMesh

MeshCore phone apps can talk to the node's OxiCore side with MeshCore's
companion protocol, as upstream MeshCore v1.18.0 implements it in
`examples/companion_radio`. C++ Nexus does not have this; the design was
agreed with Jenny on 2026-12-01.

- Protocol: `crates/oximesh-meshcore-companion` (frames, parsing, framing,
  offline queue, channel list, client detection).
- Node: `crates/oximesh-node/src/mc_companion.rs`.
- Transports:
  - TCP **5000** on ESP32 boards with WiFi and `persona-oxicore`
    (`wifi_task.rs`, next to Meshtastic on 4403).
  - BLE on ESP32 boards with `ble` and `persona-oxicore` (`ble_task.rs`):
    the Nordic UART service next to the Meshtastic one, same pairing, PIN
    and bond. One BLE connection at a time, so one app at a time.
  - BLE on nRF52 (`ble_s140.rs`) only with the `meshcore-app` feature. It
    is not in the plain nRF images but in the `-oxicore` and
    `-oxicore-rnode-all` ones of every nRF board (`[release.variant]` in
    each `board.toml`). A plain release image does not advertise the
    Nordic UART service, so MeshCore apps do not list the node at all
    (Sniv, an X1 on the plain image, 2026-12-10). An image with OxiRNode
    and no MeshCore app serves it to RNode hosts only, and only while
    RNode BLE is on. It costs 19 to 21 KB of flash (measured at `1c86a65`
    on the Wio and the ProMicro NiceRF LR2021); what each image has left
    is in [`feature-support.md`](feature-support.md).
- Test client: `tools/meshcore_app_probe.py <node-ip>` (standard library
  only).

## Design

| Topic | Decision |
|---|---|
| Contacts | OxiCore's list, shared with the Meshtastic bridge when `JC BRIDGE` is ON (32, least recently used evicted) |
| Channels | The app's own list (8 slots, `Public` preset in slot 0), saved in `/prefs/meshcore_app_channels.bin`; not the `JC:` channels |
| Received channel texts | The Meshtastic app gets a channel's texts when it is a `JC:` channel and `JC BRIDGE` is ON (off by default); the MeshCore app when it is in the app's list (offline queue of 16, upstream's eviction, `MSG_WAITING` push). A secret in both lists: both apps. Only in the app's list: the MeshCore app alone |
| Received direct texts | Both apps |
| Name | OxiCore's own: `SET_ADVERT_NAME` sets it as `JC NAME <name>` does (31 bytes; the adverts show the first 29, 21 with a position, or 31 and 23 with `JC ADVTAG OFF`); without one the Meshtastic long name is shown |
| BLE PIN | The Meshtastic one |
| Key | OxiCore's; `EXPORT_PRIVATE_KEY` gives the 64-byte orlp form |
| `SET_RADIO_PARAMS`, `SET_RADIO_TX_POWER` | Without TIER: the node's LoRa config, staged and applied 5 s later. With TIER: only the SF, as a choice between the tiers that carry MeshCore (RAM only); the rest is ignored |
| Unknown or not-yet-done commands | `ERR_CODE_UNSUPPORTED_CMD`: the app always gets an answer |

## BLE advertising

A 31-byte advertisement holds the flags and one 128-bit UUID, not two. The
advertisement stays the Meshtastic one, byte for byte. The scan response
carries the Nordic UART UUID and then the name; phones merge both, so
meshcore-open and meshcore.js (they filter on the Nordic UART UUID) find
the node. That leaves 11 bytes for the name. A longer one goes out
shortened, keeping its `_xxxx` ending (`OxiMesh_1a2b` → `OxiMes_1a2b`):
the Meshtastic Android app only lists bonded devices whose name ends in `_`
and four hex digits (`BLE_NAME_PATTERN`). The GAP device name stays whole.
Decided with Jenny on 2026-12-02.

C++ Nexus does the same for its RNode service on nRF52 (Nordic UART UUID in
the scan response), but there it renames the node `RNode _XXXX` while RNode
BLE is on, because Columba only lists names starting `RNode `. On ESP32 C++
does not advertise the Nordic UART service at all.

meshcore_py and meshcore-cli filter on names starting with `MeshCore`; the
name is the Meshtastic one, so give them the node's address instead.

A phone that bonded before the Nordic UART service existed may keep its
cached service list and not see the service: forget the device and pair
again. On nRF `meshcore-app` changes the GATT layout version, so the node
shows up under a new address and every phone pairs again once.

## Telling clients apart

| Where | Meshtastic | RNode | MeshCore |
|---|---|---|---|
| BLE | own service `6ba1b218-…` | Nordic UART `6e400001-…` | Nordic UART `6e400001-…` |
| First byte on Nordic UART | | `0xC0` | 1..=66 |
| TCP | 4403 | 7633 | 5000 |
| Stream first byte | `0x94` / `0xC3` | `0xC0` | `<` |

`transport::on_nordic_uart` and `transport::on_stream` implement the table.

Each TCP port serves one client. As upstream `SerialWifiInterface`, a
new client replaces the current one at once (two sockets per port,
`TakeOver` in `wifi_task.rs`), so a phone that comes back after leaving
Wi-Fi is not refused while its old connection is still half open. On a
board without PSRAM the second socket has 256-byte buffers: a client
served on it is slower, not refused. A frame longer than 176 bytes is
skipped whole, as upstream.

## Commands

Done:

| Code | Command | Notes |
|---|---|---|
| 22 | `DEVICE_QUERY` | version code 14, 32 contacts, 8 channels, the fixed PIN if any |
| 1 | `APP_START` | key, position, the MeshCore link's frequency/BW/SF/CR, advert name |
| 5, 6 | `GET`/`SET_DEVICE_TIME` | set only forward, as upstream |
| 4, 30 | `GET_CONTACTS`, `GET_CONTACT_BY_KEY` | `since` filter on `lastmod` |
| 9, 15 | `ADD_UPDATE_CONTACT`, `REMOVE_CONTACT` | the contact flags are kept (bit 0: favourite, the app's own, not Meshtastic's); a full list never evicts a favourite while another can go |
| 13 | `RESET_PATH` | forgets the contact's learned path: the app's requests to it flood until it sends a path again |
| 2 | `SEND_TXT_MSG` | plain text; the app's timestamp and attempt, so `SENT` and `SEND_CONFIRMED` carry upstream's ACK |
| 3 | `SEND_CHANNEL_TXT_MSG` | on the app's channels, as `"<advert name>: text"` |
| 10 | `SYNC_NEXT_MESSAGE` | |
| 7 | `SEND_SELF_ADVERT` | |
| 8 | `SET_ADVERT_NAME` | OxiCore's name (`JC NAME`), not the Meshtastic long name |
| 11, 12 | `SET_RADIO_PARAMS`, `SET_RADIO_TX_POWER` | see Design |
| 17 | `EXPORT_CONTACT` | ourselves, or a contact: its last ADVERT (kept in RAM, one per contact, and saved in the contacts file), as a flood with no path |
| 16 | `SHARE_CONTACT` | that ADVERT sent zero-hop (transport codes 0, as upstream); `TABLE_FULL` when none is kept |
| 14 | `SET_ADVERT_LATLON` | kept in `/prefs/meshcore_app_position.bin`; `SELF_INFO` shows it before the node's own position. Our ADVERTs carry it only when `SET_OTHER_PARAMS` shares the location (opt-in, off by default; C++ Nexus' adverts never carry one). Only this manually entered position is ever shared, never the node's own (it may be GPS) |
| 37 | `SET_DEVICE_PIN` | the Meshtastic BLE PIN (shared): a six-digit PIN is FIXED_PIN, 0 the Meshtastic default; taken at the next boot, as upstream |
| 61 | `SET_PATH_HASH_MODE` | OxiCore's path hash size (mode + 1 bytes, as `JC PATHSIZE`), saved with the vault |
| 21, 43 | `SET`/`GET_TUNING_PARAMS` | `ERR_CODE_UNSUPPORTED_CMD` on purpose: the relay timing is ZephCore's adaptive one, not configurable yet (logged) |
| 23 | `EXPORT_PRIVATE_KEY` | |
| 24 | `IMPORT_PRIVATE_KEY` | upstream's `validatePrivateKey` (public key not 0x00/0xFF, a key exchange with upstream's test pair agrees and is not zero), else `ILLEGAL_ARG`; live at once (relay and contacts' secrets), saved as a 64-byte `/prefs/jencore_identity.bin`, which C++ Nexus cannot read (it reads the 32-byte seed) |
| 25 | `SEND_RAW_DATA` | `RAW_CUSTOM` along the app's path (4 bytes at least); a flood path is `UNSUPPORTED_CMD`, as upstream |
| 55 | `SEND_CONTROL_DATA` | first byte with bit 7 set: `CONTROL`, zero hop |
| 54 | `SET_FLOOD_SCOPE_KEY` | as upstream, in RAM until reboot: mode 0 with a 16-byte key scopes the app's own floods (texts, channel texts) with that key; a shorter frame or an all-zero key goes back to the default scope (OxiCore's home region); mode 1 sends them unscoped. OxiCore's own floods and the Meshtastic bridge's keep the home region (Jenny, 2026-12-11) |
| 65 | `SEND_RAW_PACKET` | a packet that parses goes out as it is; the priority byte is not used (OxiCore's queue has none per frame) |
| 62 | `SEND_CHANNEL_DATA` | `GRP_DATA` on one of the app's channels, flooded (path length 0xFF) or along a path; `NOT_FOUND`, or `ILLEGAL_ARG` for data type 0, a bad path or more than 165 bytes |
| 66 | `RUN_CLI_COMMAND` | a Nexus command line, run locally; the reply as upstream's CLI reply |
| 19 | `REBOOT` | |
| 20 | `GET_BATT_AND_STORAGE` | storage: the settings filesystem's kB used and total, measured by the storage task at boot and after each save |
| 31, 32 | `GET`/`SET_CHANNEL` | 128-bit secrets, as upstream |
| 40 | `GET_CUSTOM_VARS` | none (no sensor settings) |
| 58, 59 | `SET`/`GET_AUTOADD_CONFIG` | kept in `/prefs/meshcore_app_settings.bin`; default what OxiCore always did (`0x03`, 0: chat nodes, oldest out when full, any hops). Applied as upstream (2026-12-11): without manual add every kind of node is added; with it, only the kinds whose bit is set (0x02 chat, 0x04 repeater, 0x08 room server, 0x10 sensor); overwrite-oldest; the hop limit |
| 38 | `SET_OTHER_PARAMS` | same file, reported in `SELF_INFO`. Applied: manual add (upstream: off adds every type, on only the auto-add types) and the advert location (shares only the `SET_ADVERT_LATLON` position, never GPS). Kept, not applied: telemetry modes (OxiCore answers no telemetry request) and multi ACKs (one ACK) |
| 60 | `GET_ALLOWED_REPEAT_FREQ` | upstream's default table |
| 64 | `GET_DEFAULT_FLOOD_SCOPE` | OxiCore's home region and its key (same derivation, `sha256("#name")[..16]`; our floods carry its code); none without regions |
| 63 | `SET_DEFAULT_FLOOD_SCOPE` | sets OxiCore's home region: one in the list, or a new one added (up to 4); the key must be `#name`'s; clearing is refused (`JC REGION OFF`); live at once, kept by `/nexus SAVE` as `JC REGION` |
| 18 | `IMPORT_CONTACT` | handled as if the ADVERT was heard as a flood (route made FLOOD, transport codes dropped), as upstream's loopback |
| 33–35 | `SIGN_START`, `SIGN_DATA`, `SIGN_FINISH` | up to 8 KiB, Ed25519 with OxiCore's key; the buffer is on the heap only between start and finish |
| 36 | `SEND_TRACE_PATH` | a direct TRACE along the app's hashes; `SENT` with upstream's direct timeout |
| 42 | `GET_ADVERT_PATH` | the last 16 ADVERTs' paths, in RAM (upstream's table) |
| 56 | `GET_STATS` | core, radio, packets: OxiCore's MeshCore traffic; noise floor and receive errors are the whole radio's; error flags as upstream: `ERR_EVENT_FULL` (the TX queue dropped a frame), `ERR_EVENT_STARTRX_TIMEOUT` (RX could not be armed), never cleared; `ERR_EVENT_CAD_TIMEOUT` never (OxiMesh retries channel access instead of giving up) |

Pushes: `MSG_WAITING`, `SEND_CONFIRMED`, `ADVERT`/`NEW_ADVERT` (also for a
node the auto-add rules left out, so the app can add it; on the Meshtastic
side it shows but cannot be messaged until it is a contact),
`CONTACT_DELETED` (replaced by a new contact), `CONTACTS_FULL`,
`TRACE_DATA` for every TRACE that ends here (whoever sent it, as upstream),
and `LOG_RX_DATA` for every MeshCore packet heard (the apps' RX log; dropped
when the push queue is full, so it never displaces the others).

meshcore-open sends `DEVICE_QUERY`, `APP_START`, `GET_BATT_AND_STORAGE` and
`GET_CUSTOM_VARS` back to back on connect, then (version code 14) the
auto-add, repeat frequency and flood scope getters. BLE frames wait in a
queue of 16 until answered (as upstream).

Pushes wake the BLE link and TCP port 5000 as soon as they are queued (no
polling).

Sending, as upstream (review 2026-12-06): a DM ends at its first NUL (the
receiver hashes up to it for the ACK); one longer than 160 bytes (158 from
attempt 4 on, which rides at the tail) is answered `ERR_CODE_TABLE_FULL`,
never cut. The app's own channel text is remembered, so a repeater's echo
does not come back as incoming. `SELF_INFO` rounds the frequency to kHz.

Repeaters and room servers, as upstream (`BaseChatMesh`, Jenny's
choices of 2026-12-11):

| Code | Command | What OxiMesh does |
|---|---|---|
| 26 | `SEND_LOGIN` | our time (a room server's: also its `sync_since`) and the password (15 bytes) as an `ANON_REQ`; `SENT` shows the server's key prefix. The answer: `LOGIN_SUCCESS` (permissions, and for new servers their time, ACL and firmware level) or `LOGIN_FAIL`; a keep-alive interval starts a session |
| 28, 29 | `HAS_CONNECTION`, `LOGOUT` | the sessions (8 at once; upstream 16): a keep-alive `REQ` along the learned path every interval, the session gone after 2.5 intervals without the server (its ACK, a text or an answer); no keep-alive without a path |
| 27 | `SEND_STATUS_REQ` | `REQ` get-status; `STATUS_RESPONSE`, matched by the key prefix as upstream |
| 39 | `SEND_TELEMETRY_REQ` | a contact: `REQ` get-telemetry, `TELEMETRY_RESPONSE`; ourselves (no key): our battery voltage, Cayenne LPP |
| 50 | `SEND_BINARY_REQ` | the app's request after the tag; `BINARY_RESPONSE` with the tag. Answers nobody waits for also come as `BINARY_RESPONSE` |
| 57 | `SEND_ANON_REQ` | an `ANON_REQ`; a node that is no contact becomes one (no name, kind none, zero hop) |
| 52 | `SEND_PATH_DISCOVERY_REQ` | a flooded telemetry request for base data; the answer (in a PATH) as `PATH_DISCOVERY_RESPONSE` with both paths. That path is not kept for the contact (upstream) |
| 2 | `SEND_TXT_MSG` CLI data/command | the command line as a text datagram, no ACK expected (`SENT` with 0) |

A server that still floods its answer although we have a path to it does
not know the way back: it is sent the path that answer came along (direct,
3 s later; upstream `handleReturnPathRetry`), and can answer direct from
then on.

Requests go along the contact's learned path, else flood with the app's
scope; text messages (and CLI command lines) always flood. Only the newest
request's answer is matched, as upstream. Received: a room server's signed
posts (with their author's key prefix, ACKed with our key; the contact's
`sync_since` follows them, in RAM) and CLI replies, both to the MeshCore
app only.

These server commands are the feature `mcapp-full` (6.4 to 7.8 KB of nRF
flash, measured 2026-12-12). It is in every ESP32-S3 image and in the nRF
`-oxicore` and `-oxicore-rnode-all` images; an image built with
`meshcore-app` alone answers them with `ERR_CODE_UNSUPPORTED_CMD`. Learned
paths stay either way.

Not yet (answer `ERR_CODE_UNSUPPORTED_CMD`): `SET_CUSTOM_VAR`,
`FACTORY_RESET`. OxiCore does not answer other nodes' requests (status,
telemetry) as a companion does; as a repeater does, it can: see
[`oxicore-repeater-admin.md`](oxicore-repeater-admin.md).

Received raw kinds, as upstream: a `RAW_CUSTOM` packet that reached us at
the end of its direct path is pushed as `RAW_DATA` (once; SNR, RSSI, path
byte `0xFF`), a zero-hop `CONTROL` packet with bit 7 set as `CONTROL_DATA`,
both only while an app is connected.

Contact kinds and paths (Jenny, 2026-12-11): every contact has its
`ADV_TYPE_*` (chat, repeater, room server, sensor) from its ADVERT or from
the app. Only chat contacts take texts from the Meshtastic side; repeaters
still show there as before, room servers and sensors are the MeshCore
app's only. A PATH a contact sends teaches its route (upstream
`onContactPathRecv`): kept in RAM (64 paths) and in the contacts file,
`PATH_UPDATED` pushed, shown in the app's contact record. It is used for
the app's requests to that contact only; texts keep flooding.

Not yet: `CHANNEL_DATA_RECV`. Location in our ADVERTs
is done (`SET_ADVERT_LATLON` with `SET_OTHER_PARAMS`, above).

## Receiving, as upstream (review 2026-12-06)

- Every ADVERT's signature is checked, also a known contact's with an
  unchanged name; a contact's ADVERT not newer than its last one is a replay
  and dropped (contacts loaded from the file have none until one is heard).
  The name ends with the 32 signed app bytes.
- ACKs of 4 bytes or more count (upstream sends 6).
- A DM whose text is not valid UTF-8 is dropped, as upstream; the ACK is
  hashed over the raw text.
- A frame decrypted as addressed to us is not relayed (upstream's
  do-not-retransmit), only remembered.

## Regions

As upstream (Jenny, 2026-12-06): only configured regions are repeated. A
flood scoped to a region (transport code not 0) is relayed only when the
code belongs to one of `JC REGION`'s regions; with no regions, none is.
Unscoped floods (no transport code, or code 0) are relayed unless
`JC REGION UNSCOPED OFF`, which also works with no regions. Regions gate
relaying only: our companion (and the apps) still sees every frame. Before,
no regions meant every flood was relayed, and a frame outside our regions
was hidden from the companion too (C++ Nexus).

## Contacts file

`/prefs/jencore_contacts.bin`, written at most once a day (and before a
graceful reboot) when something changed. Version 3 (OxiMesh, 2026-12-11):
`MCC`, version, count, then per contact the 32-byte key, the 40-byte name,
the app's contact flags, its `ADV_TYPE_*`, the learned path's length byte
(`0xFF` for none) and its hashes, the ADVERT length and the ADVERT payload.
16 contacts: favourites first, then the most recently used. Versions 2
(no kind or path: chat, path unknown) and C++'s 1 (key and name) still
load; C++ reads only version 1 (back up before going back to Nexus, as the
README says). Contacts on external flash keep their kind (a spare byte of
the record) but not their path.

## Contacts on external flash (`ext-contacts`)

Boards with QSPI flash (X1, Wio L1, XIAO kit) keep up to 256 OxiCore
contacts beyond the 32 in RAM on the external flash's `sec` partition
(Jenny, 2026-12-02): `/extcontacts/0.bin` .. `f.bin`, one file per first hex
digit of the key, each `OXC1` then 256-byte records (key, name, app flags,
node number, ADVERT time, position, last change, the last ADVERT). A change
rewrites one small file; littlefs spreads the wear.

- A contact pushed out of RAM (the least recently used non-favourite) is
  kept there instead of forgotten; a full store gives up its oldest
  non-favourite. With flash room, a full RAM table always takes a new
  contact, so overwrite-oldest only applies once the flash is full.
- A frame or command that needs one brings it back into RAM first: its
  ADVERT, a DM from it (an incoming DM names its sender by the key's first
  byte: the contacts on flash with that byte come back), a send from either
  app, `ADD_UPDATE_CONTACT`. It keeps its Meshtastic node number.
- `GET_CONTACTS` lists RAM then flash, a file at a time; `GET_CONTACT_BY_KEY`,
  `EXPORT`/`SHARE_CONTACT`, `RESET_PATH` and `REMOVE_CONTACT` reach the flash
  ones without bringing them back. `DEVICE_QUERY` reports 288.
- Reads happen where needed (radio or BLE task, about one small file);
  writes are queued and made by the external flash task. An index in RAM
  (~17 bytes per contact) says what is there without reading the flash.
- Flash cost: about 6.5 KB (8.4 KB with `meshcore-app`).

