# Nexus parity plan

Status: 2026-11-28, OxiMesh at `ff9ea88` (branch `routing/parity`). Plan for
reaching feature parity with the C++ Nexus firmware, first written 2026-11-27
against the OxiMesh code at `a0ec9e5` and the oracle source at `v2.8.202`, both
checked against source, not docs. [`TODO.md`](../TODO.md) stays the fine-grained checklist;
[`nexus-coverage.md`](nexus-coverage.md) tracks individual commands.

## Scope (agreed with Jenny, 2026-11-27)

- **Baseline:** C++ Nexus `v2.8.202` (`8d66ce8c4`). Its Meshtastic base is
  upstream 2.8.2 at `d5f16191c`; everything outside
  `git diff d5f16191c v2.8.202 -- src` (139 files) is plain Meshtastic and is
  matched as Meshtastic behaviour, not as a Nexus feature.
- **Five pillars:**
  1. **Meshtastic main modules** behave like 2.8.2: routing, traceroute,
     telemetry, remote admin, position, NodeInfo, NeighborInfo, text and the
     rest that a phone or a mesh relies on. Niche modules may be explicit
     no-ops (see [No-op list](#explicit-no-ops)).
  2. **The full Nexus command console:** 177 top-level commands, about 292
     names with aliases, counted from `handleNexusCommand`
     (`src/modules/NexusCommands.cpp:571-11160`). OxiMesh has 178 / 281
     (2026-11-28), about 171 of the C++ primary commands.
  3. **MeshCore parity:** OxiCore behaves like C++ Nexus on air and
     towards the phone.
  4. **Drop-in storage:** OxiMesh flashed over a Nexus board keeps its state,
     by reading the same files or by converting them once. On nRF the
     conversion is one-way (decided 2026-11-27).
  5. Only the **I2C sensors that matter** (BME280/BMP280, INA219/INA260 so
     far), not the whole upstream driver set.
- **Parity means observable behaviour:** wire formats, phone protocol, files
  and command output (OM text layout), not the C++ code structure.
- **Out of scope unless decided otherwise:** the private-build commands that
  exist only on Nexus HEAD (`NexusModule_private.*`: ROLEMASK, BAROSPOOF,
  TRACESPOOF, BURNER, SNRO, TIMING, INJECT, FAKEPOS, RELAYSPOOF). The
  133 commits on HEAD past `v2.8.202` are otherwise the unsquashed history of
  the same features, so they add nothing else to scope.

## Code rules

All parity work keeps the code as simple and readable as possible (Jenny,
2026-11-27):

- Match C++ behaviour, not C++ structure. Plain functions and data first; add
  a trait or generic only when a second user needs it.
- Small files with one job each, named after what they do. No speculative
  options, layers or features nobody asked for.
- Clear names over comments; a comment says why, not what.
- When ported C++ logic is long, port it in readable pieces with tests, not
  line by line.

Sizes are rough relative effort: **S** about a day, **M** a few days,
**L** a week or more, **XL** several weeks. "HW" means verified on hardware.

## Where we are

| Area | OxiMesh today |
|---|---|
| Meshtastic core (NodeDB, text, PKI, admin, telemetry, traceroute, phone API over serial/BLE/Wi-Fi) | Mostly HW on the V3; Wio HW for radio, GPS, battery, S140 BLE |
| Routing | C++ relay rules per role, relay cancelling, ROUTER_LATE, packet history, next-hop use and learning, retries with flood fallback, ACK rules; HW on the V3 with Phantump (2026-11-28) |
| Remote requests | telemetry (device, LocalStats, environment, power), position and NodeInfo answered with the C++ gates and throttles; NO_RESPONSE |
| MQTT | C++ uplink/downlink; direct over Wi-Fi (connected to Pixie) and through the phone proxy on every board (HW end to end); map reports; RAW gateway |
| Updates | Wi-Fi OTA both ways C++ ↔ OxiMesh with the stock CLI (HW); OxiMesh A/B mode with health check and ROLLBACK (HW) |
| Nexus console | 178 commands / 281 names (2026-11-28), about 171 of the 177 C++ primary commands; framework (roots, `-local`, OM paging, signed jittered replies) HW |
| OxiCore | Relay (flood/direct, regions, discovery, TRACE/PING, signed ADVERTs), hybrid receive, companion (`JC:` channel texts and DMs, contacts, delivery reports, `jc_*` phone fields) and the `JC` commands; checked on air against C++ on the V3 (2026-11-29). Not yet run on an nRF52; with TIER the MeshCore tier's frames come and go on its side SF (2026-12-01, not on air yet). Raw tunnel (JRAW) both ways since `40f3386` (2026-12-02). Sending needs a valid time, as C++ |
| Storage | ESP `/prefs` and `/nexus.bin` drop-in both ways (HW); nRF converts the C++ LittleFS v1 image one-way (HW on the Wio); `/oximesh.bin` for OxiMesh-only settings; OxiCore files not used yet; backups and BLE bonds in OxiMesh formats (below) |
| Hybrid/TIER | The C++ `MultiSFConfig` table and the full `TIER` command, stored in the vault as C++ (2026-11-28); the LR2021 driver with side detectors steers the radio (2026-12-01, row below); RX/TX and `TIER MADRID` on hardware on Delcatty, a CutreTech LR2021 (b66a6fd, 2026-12-07). Hybrid RX `0x14B4` on SX1262 is on whenever OxiCore is built in |
| Boards | V3 and Wio HW (both with a 50-node NodeDB, as their Nexus builds); V4, XIAO S3, ProMicro build only |

## Phase 0: groundwork

Do these first; later phases build on them.

| Item | Size | Notes |
|---|---|---|
| Golden test data from real Nexus boards: `/prefs/*`, `/nexus.bin` (several vault versions), `/jencore.bin`, `/prefs/jencore_*.bin`, nRF InternalFS images | M | **Started.** First dump: C++ V3 (`2.8.202.a4c509e`), kept outside the repo in `~/forgejo/oximesh-golden/` because it holds keys (see its README). `oximesh-store/tests/golden_prefs.rs` round-trips its `/prefs` files: config, channels and nodes byte-identical; module and device lose nothing but re-encode two fields in a different order. Still wanted: a Wio/ProMicro InternalFS image, a hybrid build with `/jencore.bin`, older vault versions. |
| Oracle text-diff harness for commands: run a command on C++ and OxiMesh, diff the OM text | M | **Started.** `scripts/nexus-oracle.py capture` / `compare [--layout]`; C++ (Xerneas, Phantump) and OxiMesh V3 replies for the 26 read-only commands are captured. **All 26 differed in layout** at first (2026-11-27). After the 3a reply framework and two command batches: 12 identical to C++ (DBINFO, HW, LORA, OKTOMQTT, POS, ROLE, RSSI, SR, TELEMETRY, TIER, UPTIME, UTIL); CHASH, COMPILATION, INFO, NEIGHBORS, PHONE, SYS, TIME, VERSION, WIFI differ only in data; HELP lists our own table by design. Still to port: FIREWALL (3c), MCUINFO, HEAP `MaxBlk` (allocators do not report it), STATS `Noise` (not measured), TIME `LOC` time zones. The capture strips each message's last newline, so trailing newlines are not compared. |
| Atomic writes in `oximesh-store` | done | LittleFS replaces a file in one commit, so no temp/rename is needed; `oximesh_store::lfs::write_verified` adds the C++ `SafeFile` read-back. Every firmware write uses it. HW on V3. |
| Local delivery of phone packets addressed to our own node | done | `local_delivery.rs`: device telemetry, position and NodeInfo requests are answered locally, others get a Routing ACK. HW on V3. Remote requests are answered since 2026-11-28 (Phase 2). |
| Root cause of the lost SX1262 CAD interrupt under S140 | M | Now recovered by a timeout about every five minutes; the real cause (DIO1 under S140) is unknown. |
| ESP boot banner `-dirty` marker | done | Same build-script rules as nRF. |

## Phase 1: drop-in storage (pillar 4)

Goal: flash OxiMesh over Nexus and keep owner, channels, config, NodeDB,
Nexus vault and OxiCore identity. Flashing Nexus back keeps them on ESP32;
on nRF the conversion is one-way.

| Item | Size | Notes |
|---|---|---|
| ESP32 `/prefs` (config, device, channels, module, nodes, uiconfig) | done | HW both directions on V3; drop-in round trip on Phantump 2026-11-27 (only `device.proto` changes, by its reboot count, as on C++). Re-check partition offset `0x670000` on V4 and XIAO (8/16 MB flash). |
| **nRF C++ LittleFS v1 → v2** | done (HW on the Wio, 2026-11-27) | Same region and geometry as C++ (0xED000, 224 × 128 B, littlefs v2; Jenny 2026-11-27: keep the app space). `oximesh_store::lfs_v1` reads v1 (matches the C littlefs v1.7 on the real Wio image); `nrf_migration` moves C++ v1 or the old 4 KiB OxiMesh layout on first boot; the region is blanked before formatting so the migration stays far inside the 8 s watchdog. On the Wio, OxiMesh booted over C++ with its SF6 config, NarrowPlus channel and v75 vault. Adafruit BLE bonds are not kept (phones re-pair). The C++ warm-node-store (0xEA000) is a cache and is not kept. |
| Reverse direction on nRF | — | Decided: one-way. Document that reflashing C++ Nexus after the conversion formats the filesystem. No v1 writer. |
| `/prefs/cannedConf.proto` and `/prefs/ringtone.proto` | done | Read and written as the C++ files; `admin_strings.bin` is read when they are missing and removed on the next save. HW on V3 (admin set, reboot, get). |
| Backups `/backups/backup.proto` (and `event-backup.proto`) | M | OxiMesh copies files to `/prefs_backup/`. C++ writes one `BackupPreferences` proto. Switch to the C++ format so BSAVE/BLOAD and the admin backup/restore interoperate. |
| `/nexus.bin` vault: read | done (codec) | `oximesh_store::nexus_vault`: v65..=v75, C++ `decodeVault` rules, offsets from g++ on the C++ structs. Loaded at boot into state. The Xerneas v75 vault decodes and re-encodes byte-identically. Fields are applied to OxiMesh behaviour as each command group (3c, 3i, 3l…) takes them over. |
| `/oximesh.bin` (OxiMesh-only settings) | done | 2026-11-28: shaped like the Nexus vault (magic, version, fixed fields, appended growth); written by the same SAVE; C++ ignores it. First field: MQTT RAW mode. 2026-12-22: v4 ends in a CRC-32 over the fields; a damaged file is not loaded (v1-v3 files have none and still load). |
| `/nexus.bin` vault: write | partly | A loaded vault is written back (v75, verified) with every Nexus SAVE, untouched fields byte-identical. New vaults use the C++ defaults (byte-identical to a fresh C++ Wio's vault) and `/prefs/nexus_state.bin` is retired (2026-11-27). Drop-in tested 2026-11-27 on Phantump (C++ V3 hybrid, `2.8.202.05a3117`): OxiMesh over C++ loads the vault and every file; OxiMesh SAVE rewrites `/nexus.bin` byte-identical; C++ flashed back says `Nexus vault loaded and validated.` with 100/100 nodes. |
| `/jencore.bin`, `/prefs/jencore_identity.bin`, `/prefs/jencore_contacts.bin` (and legacy `meshcore_*.bin`) | M | Preserve on day one, even before OxiCore uses them (Phase 4). |
| `/jenwan.bin` | S | Preserve untouched until JenWAN exists. |
| `/prefs/warm.dat`, `/prefs/transmit_history.dat` | S–M | Upstream files; read or at least preserve. |
| `/Messages_<label>.msgs` (upstream `MessageStore`), `/prefs/hopScalingState.bin` (HopScaling histogram), legacy `/prefs/meshcore_identity.bin` + `/prefs/meshcore_contacts.bin` (C++ `JenCoreStore` migrates them into `/jencore.bin`) | S each | Found on the C++ V3 dump. Preserve from day one; read the OxiCore legacy pair when OxiCore starts. The message store goes with Phase 2 text history. |
| BLE bonds | M | C++ Bluefruit/NimBLE bonds are in their own formats; OxiMesh uses `/prefs/ble_bonds.bin`. Either convert or accept one re-pair (and say so). |
| Wio external QSPI flash | S | C++ provisions `/ext` and `/secondary` but routes no data there; preserve, do not format. |

## Phase 2: Meshtastic main modules (pillar 1)

| Item | Size | Notes |
|---|---|---|
| Routing: C++ relay rules per role, relay cancelling, ROUTER_LATE window, CLIENT_BASE favourites, hop-limit keep, packet history, next hops from ACKs, retries with flood fallback, intermediate retries, ACK rules, NodeDB caps and C++ eviction | done | 2026-11-28, `oximesh_mesh::relay` + `radio_task`; HW with Phantump: CLIENT_MUTE silent, CLIENT cancels, ROUTER_LATE relays, DMs ACKed both ways. Not yet seen on air: a ROUTER_LATE late-window move and a better-copy replacement (unit-tested). |
| Routing: multi-hop next-hop route tested end to end | S | Needs a 3-node setup. |
| HopScaling, Zero-Hop auto masks, TrafficManagement | M | Zero-Hop is complete (manual and auto masks, 2026-11-28); HopScaling is always built (2026-11-28), TrafficManagement on ESP32 with PSRAM and in most nRF images (2026-12-26). |
| Encrypted packet forwarding to the phone (`radio_task.rs:1736` "not implemented yet") | M | Also needed by Nexus FEATURES `FORWARD_OPAQUE_TO_PHONE`. |
| Traceroute: append our hop when relaying PKI traceroutes; test a C++-started traceroute | S | |
| Meshtastic remote admin: verify against a node that trusts our key; lockdown; admin-key rotation | M | Code exists with host tests only. |
| Telemetry: environment and power on nRF; check BME280/INA219 values on V3 | M | Device telemetry broadcast is HW. Remote requests (device, LocalStats, environment, power) are answered since 2026-11-28, with the C++ multi-hop broadcast gate. |
| Position: ESP32 GPS (V4, XIAO); smart-position movement thresholds | M | nRF GPS is HW. |
| NeighborInfo: receive side, graph, phone exposure | M | TX is done. |
| Text: DM echo, history persistence (upstream MessageStore) | M | History: **done** on `feat/esp-modules` (2026-12-24), ESP32 with PSRAM only; received texts only. |
| KeyVerification: the full interactive flow | M | **done** on `feat/esp-modules` (2026-12-24), ESP32 with PSRAM only. |
| StoreForward, Waypoint, CannedMessage (input/UI), Serial module, DetectionSensor, RemoteHardware | M each | **done** on `feat/esp-modules` (2026-12-24), ESP32 with PSRAM only; see `esp-modules-todo.md`. |
| MQTT (with Nexus override modes 0/1/2) | done | 2026-11-28: C++ `MQTT.cpp` behaviour (this fork has no JSON), direct client over ESP32 Wi-Fi and the phone client proxy on every board, map reports, plus the OxiMesh RAW gateway. HW: proxy end to end; direct connects to Pixie. The traceroute with our hop is behind `mqtt-traceroute-hop` (ESP32). Open: confirm direct uplink on Pixie; TLS stays refused. The HTTP web server is out (no-op). |
| Sleep/power management on nRF; VOLT hibernate/wake | M | The screen timeout is on both platforms; VOLT belongs with Phase 3 automation. |
| RX_ALL noise airtime (background RSSI, CAD busy time) | done | C++ counts only damaged and cut-off frames there, and damaged ones are counted here too (checked 2026-12-24). |

### Explicit no-ops

Answer the phone/mesh correctly (excluded in `excluded_modules`, or a polite
error) without implementing: RangeTest, Paxcounter, Audio, Games,
AmbientLighting, PowerStress, Dropzone, HostMetrics, InkHUD, AirQuality and
Health telemetry, TAK/ATAK, the HTTP web server. Revisit only if a board needs
one.

The no-op answers themselves come last, after the real work.

## Phase 3: Nexus command console (pillar 2)

177 commands in the oracle, grouped as in `NexusCommands.cpp`. Each group
lands with oracle text-diff tests (Phase 0) and updates
[`nexus-coverage.md`](nexus-coverage.md).

| Group | Commands (primary names) | Size | Depends on |
|---|---|---|---|
| 3a Framework | scope suffixes `-device !hex8`, `-node`, `-mac`, `-group`; `R CH\|DM` redirect (depth 3); 5 s broadcast rate limit; HELP topics; explicit "not on this hardware" stubs. From the oracle diff: the signature prefix on every reply (🔒/🟢/🟠/🔴 for the command packet's signature state), C++ paging (`OM: Paging <what>...` then `P<n>: ` pages cut at a byte budget, not `[n/m]`), `OM: Unknown command '<text>'`, and per-command field formats (e.g. `BW:62` not `BW:62500Hz`, `Freq:869.6180MHz`) | M | — |
| 3b System/info | COMPILATION, MCUINFO, PSRAM, RAM/MEM, MODULES, SETTINGS, GOODPRACTICES, BD, REBOOT, PHONE, WIFI (full), TIME (full) | M | — |
| 3c Firewall (C++ model) | DROP/UNDROP, OUTDROP/UNOUTDROP (~45 tags), DROPS, OUTDROPS, HEXDROPS, HEXOUTDROPS, SETHEX, SETHEXOUT, FIREWALL, PR lists, RDROP, IDR, INVALIDS, RATELIMIT/RLS, FSIG, NIGN, IGNOREMQTT, FIREWALLSTATS | L | **Done 2026-11-27/28** except IGNOREMQTT: `oximesh-firewall` crate (Meshtastic rules = C++ `shouldDropPacket`/`shouldDropOutput`/private), all listed commands identical to C++ on Phantump; IDR takes effect with relay cancelling and counts in FWS. Later: a MeshCore tag table for the persona. |
| 3d Hop/routing | HOPMASK, CHM, PHM, ZH, HOPMATRIX, HOPSTATS, HOPSCALE, SETREBROADCAST, CLIENTALWAYS, BASETEXTS, SEARCHRELAY, RELAYS, SRY, INFRA | L | HOPMASK, CHM, PHM, ZH, SETREBROADCAST, INFRA, RELAYS, SRY, HOPSTATS and HOPMATRIX done (HW against Phantump, 2026-11-28). CLIENTALWAYS and BASETEXTS done (BASETEXTS works in OxiMesh; in C++ it reads the port of a still encrypted packet). The routing behaviour behind the rest exists since 2026-11-28; the commands and relay stats are next. |
| 3e Nodes/identity | NODES/FNODE, N28, NEIGHBORS (full), FAVS, IGNORED, ADMINS, FAV family, NAME, OWNER, ROLE, SETROLE, FIXMYINFO, NODECRC, SENDNODE, SHARE, DU, SEARCHKEY | M | NODES, NEIGHBORS, FAVS, IGNORED, the FAV/IGNORE family, DELNODE and ROLE done; the rest next. |
| 3f Channels/config | CH (full), ADDCH, DELCH, SETCHNAME, SETCHPSK, CONFIG, SETCONFIG, FULLCONFIGDUMP (17 sections), TRUSTED, MQTT | M | MQTT done (plus OxiMesh `MQTT RAW`). |
| 3g Radio | LORA (full), LRS, PRESET (~60 preset names), SETLORA, SETPREAMBLE, SETSYNCWORD, SETPOWER, GETTXPOWER, APC, LNA/SETLNA, TX ON/OFF, LCS, NOISE, FREQSCAN, SPLIT; SETFSK/SETFLRC, G3, LR2021_SF as stubs where the chip lacks them | L | Radio driver hooks; SPLIT needs a per-packet TX override |
| 3h Stats/SIGINT | STATS (full), MQS, SS, VS, PS, SPS, CRS, CS, CHS, SCHS, TS, RSSILOG, RSSITEL, WATCH, NETSCAN, CLIENTSCAN | L | The `updateStats` counters exist (`oximesh_nexus::traffic`, 2026-11-28, 4.8 KiB RAM); SIGINT (`updateSigint`) and target stats still to port |
| 3i Security/trust | SECURITY bits (REQUIRE_SIG, ALLOW_DM, SILENT_LOG, AUTO_FAV_*, BYPASS_RP), SKEY (4 keys), CHECKSIG, FEATURES, compile-time master keys `NEXUS_MASTER_KEY_1..4`, replay ring | L | Vault; trust model in C++ `docs/manual.md`. Master keys come in at build time like `build-nexus.sh` (sourced from `nexus-keys-lib.sh`), never stored in the repo. |
| 3j Messaging/alerts | TEXT, TEXTC, DM, DMTEST, DMF, SENDSTATUS, STATUSPS, SENDPOS, TRACE, PPING, TA, MA, BELL, PLAY, STARWARS | M | Buzzer only where a board has one |
| 3k Telemetry/hardware | TELEMETRY (full), ENV, POWER, PMGT, METRICS, POS (full), VOLT (4 rules), SENSORS, GPIO, ACC, INALM, TM | M | Sensors (Phase 2) |
| 3l Automation | ALIAS (16), MACRO (4), GROUP (4), CRON (8) | M | Vault. Fix the C++ alias bug: `MC` goes to OxiCore; MACRO keeps `MACRO` and `MR` (run). Note it in the docs as a deliberate difference. |
| 3m Vault/filesystem | SAVE/LOAD on `/nexus.bin`, VAULT, VAULT DIFF, **FREEZE** (production nodes run read-only; on nRF this also avoids the 4 KiB copy-erase-rewrite on every save), DBFLUSH, BSAVE, BLOAD, LS, RM, CAT, FS, EXT, NODEDB, DBINFO | M | Done except VAULT DIFF, BSAVE/BLOAD and EXT. SAVE also writes `/oximesh.bin`. |
| 3n OTA | WIFIOTA/OTA/OTAINFO | S | Done 2026-11-28, plus OxiMesh `OTAMODE` and `ROLLBACK` (A/B). |
| 3o Persona commands | JC (+22 subcommands), JRNODE, RNS, JENWAN, JENTAG | per persona | Phases 4 and 5 |

## Phase 4: OxiCore (pillar 3)

OxiCore is the MeshCore over-air protocol plus a bridge into the Meshtastic
phone app (C++: `src/mesh/JenCoreRepeater.*`, `JenCoreCompanion.*`).

| Item | Size | Notes |
|---|---|---|
| Golden vectors from the C++ native tests (`test_jencore_meta`, `test_jencore_policy`) and captured frames | M | Phase 0 style. |
| Identity and stores: identity seed, contacts, dedup, `/jencore.bin` policy vault v2 | M | Files preserved since Phase 1; now used. |
| Repeater/sniffer/relay: flood relay, path hash size 1–3, flood limits, advert intervals, regions (home, unscoped), discovery, trace observer | L | |
| Companion bridge, group text: `JC:`/`MC:` channels, GRP_TXT AES-128 + 2-byte HMAC, `#hashtag` keys = SHA256("#name")[:16] | M | Group codec already exists in `oximesh-meshcore`. |
| Companion bridge, direct messages: TXT_MSG over ECDH shared secret, ACK/PATH_ACK, adverts, pseudo-nodes (`0x4D430001`) | L | |
| Phone metadata: `jc_flags`/`jc_relay_node`/`jc_path` (MeshPacket tags 65–67) | S | Proto regeneration. Nexus 2.8.301: `jc_path` 24 → 20 bytes, its 4 bytes to `rx_sf_tier` (tag 68, SF low nibble, TIER high nibble, phone and MQTT only). Done 2026-12-01; OxiMesh receives on the main detector only, so the tier is always 0. `rx_frequency_error` (63, Hz) and `rx_coding_rate` (64, raw header CR) added the same day, as C++ sets them on phone, MQTT, OxiCore companion and implicit-ACK packets. SX1262: the undocumented FEI register 0x076B (RadioLib scaling, now with the exact bandwidth: 62.5 kHz was taken as 62) and the CR register; LR2021: `freq_offset` and CR from the one GetLoraPacketStatus read, now 9 bytes (datasheet Rev 2.2; C++ 2.8.301 reports 0 there). 🔴 LR2021 `freq_offset` layout and sign, and whether its CR is the frame's own, need a bench check. Also fixed: MQTT and OxiCore companion packets never encoded `rx_rssi` (explicit presence not set). |
| Policy ("DerpyCore"): trace alert, name override, block trace/ping/discovery, 8 burner aliases, route-intervene | M | |
| Raw tunnel "JRAW" (MeshCore/RNode frames in the MeshPacket `encrypted` field to/from the phone) | M | Done `40f3386` (2026-12-02), both ways, as C++. OxiMesh adds type 3, batches of ADS-B frames to the phone (`SETADSB`, `crates/oximesh-node/src/adsb.rs`). |
| JC console subcommands (ADVERT … STATUS, 22 of them) | M | With 3o. |
| Host link for Core frames | S | Since `7ae3c25` Core frames are kept off the RNode KISS socket; give Core its own path (raw tunnel). |

## Phase 5: other personas and the hybrid radio

Decided 2026-11-27: the personas in scope are **Meshtastic, MeshCore and
RNode**, plus TIER. OxiRNode completion and TIER are in; the other rows are
deferred.

| Item | Size | Notes |
|---|---|---|
| **TIER config and command (all boards):** the full C++ surface (`STATUS`, `MAIN`, `SIDE`, `TX`, `TXCHANNEL`, `APPLY`, `MADRID`, `CAT`, `EU868`, `OFF`), `validateMultiSF`, stored as `multiSFConfig` + `tier_channels` in `/nexus.bin` (vault v73) | M | **Done 2026-11-28** (radio actions wait for the LR2021 driver). On a board without an LR2021, C++ does not compile `TIER` at all (`#if USE_LR2021`) and answers `JT: Unknown command 'TIER STATUS'` (seen on the C++ V3); we do the same but keep the stored config. |
| **LR2021 driver and multi-SF RX** (main + 3 side detectors, frame tier from the detector, raw TX on the right SF/syncword) | XL | **Done 2026-12-01; on hardware since 2026-12-07** (Delcatty, CutreTech LR2021: RX/TX and `TIER MADRID`; Jenny: the whole TIER system at once). Radio: the LR2021 kind in our `lora-phy` takes up to 3 side detectors with RadioLib's checks (0x0224/0x0225) and writes them after every SetRx as Nexus `startReceive` does (parked while the main SF is at or above a side SF); GetLoraPacketStatus names the detector. While TIER is on: the main detector listens with the table's main sync word (`effectiveMainSyncword`); a frame's detector picks its protocol (Meshtastic, RNode persona, MeshCore; shared tiers by content, DOUBLESHARED drops Meshtastic); `rx_sf_tier` carries the detector as the tier; Meshtastic (our frames and relays) goes out on the channel's tier (TXCHANNEL, TX slot, first Meshtastic side) with its sync word and power; replies to a request (want_response/ACK to us, or `/nexus`) go back on its tier; OxiCore and persona frames on the tier carrying their protocol; RX and TX air time at the real SF, per SF for `CHUTIL`; `TEXTSF`/`TEXTCSF`; a MADRID-style preset with bridges turns OxiCore on. Not ported: the RNode engine's BRIDGE mode (OxiMesh's RNode is a persona without modes, and not in the X1 build). C++'s 301 CAD-handoff re-arm is not needed: the radio loop re-arms RX on every pass. Bench: Seeed SenseCAP Mesh-Tracker-X1 (ADR 0005). |
| Drop the SX1262 slot rotation idea | S | C++ has no TIER on SX1262, and a single demodulator rotating SF would miss frames. SX1262 keeps what C++ has instead: per-protocol TX syncword (done: persona frames carry their own link) and the hybrid RX syncword `0x14B4`. Done: `HybridScheduler`/`TierTable` (and `next_rx`) were removed when TIER moved to the vault (2026-11-28). |
| **Hybrid RX `0x14B4` on SX1262** | S | **Done.** With OxiCore built in the radio listens on `0x14B4` (`jencore::rx_link`, `JC HYBRID ON/OFF`, on by default), as C++ `hybridSyncEnabled`. Measured on the Wio (2026-12-04): it decodes RNode at SF5 and SF8 and MeshCore at SF8 as well as the exact `0x1424`. A build without OxiCore stays on `0x24B4`. |
| **OxiRNode completion:** modes OFF/BRIDGE/STANDALONE, BLE NUS on ESP and nRF (second peripheral link on nRF), host backpressure, hardware test on TCP 7633 | L | **In scope.** |
| microReticulum transport node (ESP32-S3 + PSRAM) | XL | Deferred. No LXMF in C++ either. |
| JenWAN LoRaWAN Class A (OTAA/ABP, 8 regions, CayenneLPP, `/jenwan.bin`) | XL | Deferred. Phase 1 still keeps `/jenwan.bin` untouched. |
| JenTag (OpenHaystack advert, nRF only) | M | Deferred. Needs an S140 advert window next to the phone link. |
| SX128x (2.4 GHz, FLRC fragmentation), LR1110/LR1121 boards | L each | Deferred. lora-phy has LR11x0 code; no board wired. |

## Phase 6: boards and update paths

| Item | Size | Notes |
|---|---|---|
| Heltec V4: PA front end, TFT, GPS | L | Builds today, never flashed. |
| Seeed XIAO S3, nRF52 ProMicro DIY | M each | Build only. |
| OTA: nRF UF2 drag-drop and DFU on hardware; BLE DFU from the app | M | `BLEOTA` reboots into the bootloader's Bluetooth mode (2026-12-24, not on hardware yet); the C++ DFU service that nRF Connect starts itself is not ported. ESP32 Wi-Fi OTA is done both ways with the stock CLI, and A/B mode exists (2026-11-28). |
| S140: store bond sys attrs (CCCD, Service Changed) like Bluefruit; exercise long writes | M | Today's workaround: BLE address tied to `GATT_LAYOUT_VERSION`. |
| **Seeed Mesh-Tracker-X1** (C++ env `seeed_mesh_tracker_X1`, `-hybrid` adds OxiCore + RNode): nRF52840 + S140 like the Wio, LR2021 (TCXO 1.6 V on DIO3, BUSY on DIO2, `rfswitch.h`), QSPI external flash, Airoha GNSS, DRV2605 haptic, no screen | L | **In scope** as the LR2021/TIER board. Reuses the Wio's S140 and storage work. |
| More Nexus targets (Station G2/G3, T1000-E, RAK3401 1W, WisMeshTag, XIAO nRF52840 kit, Vision Master E290) | per board | Out of scope for now (decided 2026-11-27). |
| Cutretech ESP32-S3 LR2021 | M | When Jenny has them; reuses the X1's LR2021 driver. |

## Suggested order

1. **Phase 0** (groundwork, golden data, atomic writes, self-addressed fix).
2. **Phase 1** (drop-in storage). It fixes data loss and defines how every
   later Nexus setting is stored.
3. **Phase 3a + 3b + 3m**, then **3c/3i** on top of the vault: the console
   framework, cheap read commands, then firewall and trust.
4. **Phase 2** items in parallel, by what the bench needs.
5. **Phase 4** (OxiCore).
6. Remaining Phase 3 groups, OxiRNode completion and TIER (Phase 5),
   Phase 6.
7. The explicit no-op answers.

## Decisions (Jenny, 2026-11-27)

1. MQTT: yes (ESP32). HTTP web server: no, it joins the no-op list.
2. Personas in scope: Meshtastic, MeshCore and RNode. microReticulum, JenWAN,
   JenTag and SX128x/LR11x0 are deferred. TIER is in (added the same day):
   config and command on every board, multi-SF RX on the X1.
3. nRF storage conversion may be one-way (Nexus → OxiMesh).
4. Compile-time master keys use the same mechanism as `build-nexus.sh` (keys
   from `nexus-keys-lib.sh` at build time).
5. Fix the `MC` alias: it goes to OxiCore, not MACRO.
6. No boards beyond V3, V4, Wio, XIAO S3 and ProMicro for now, except the
   Mesh-Tracker-X1 for LR2021/TIER (Jenny has one); cutretech LR2021 boards
   when they arrive.
7. The explicit no-ops come later.
8. Code stays as simple and readable as possible (see [Code rules](#code-rules)).
9. nRF filesystem: same region and 128-byte blocks as C++, not a larger
   region lower in flash, so the app keeps its space. Critical nodes run
   frozen (read-only, `/nexus FREEZE`) in production.

## Decisions (Jenny, 2026-11-28)

10. Node limits per board as the Nexus builds: 50 on the Heltec V3 and the
    Wio, 60 on the Mesh-Tracker-X1 (in its manifest since 94d18c5, 2026-12-02). The C++
    protected-node limit (`MAX_NUM_NODES - 2`) applies to phone favourite,
    ignore, verify and add-contact; the Nexus console sets flags without it,
    as C++.
11. OxiMesh gets A/B updates next to the Meshtastic loader mode, chosen per
    node (`OTAMODE`); MT stays the default.
12. MQTT through the phone proxy on every board (nRF included), as C++. No
    TLS for now. JSON is not in this fork, so not in OxiMesh either. Jenny's
    broker is Pixie.
13. A muxtastic-style RAW MQTT gateway, configured in an OxiMesh vault
    (`/oximesh.bin`) rather than new bytes in `/nexus.bin`.
14. CLIENTALWAYS and BASETEXTS: implement them. BASETEXTS works as intended
    in OxiMesh; copying the C++ bug (it reads the port of a still encrypted
    packet) was offered and not asked for, so this is the implementer's
    choice until Jenny says otherwise.
