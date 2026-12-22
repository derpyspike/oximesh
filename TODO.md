# OxiMesh TODO

Status snapshot: 2026-11-28. Full command detail and aliases live in
[`docs/nexus-coverage.md`](docs/nexus-coverage.md); the architecture and phase
plan live in [`docs/nexus-port-plan.md`](docs/nexus-port-plan.md).

## Now

- [x] Phone-app Nexus console with paged `OM` text replies.
- [x] Two-stage Android handshake (`want_config_id` 69420/69421) and
      `excluded_modules` metadata.
- [x] `QueueStatus` for every phone ToRadio packet, so Android channel edits
      release their write queue.
- [x] Plain `/nexus` from the phone is transmitted to the mesh; `-local` stays
      phone-only.
- [x] Mesh command answers go to both the origin channel and the phone.
- [ ] Verify adding a channel in the Android app UI and across a reconnect.
- [x] Phone Admin fixes: owner get/set now carries `request_id`, replies to our
      own node number, merges names without wiping key/ID, and answers UI,
      canned-message, ringtone and connection-status getters.
- [x] Admin reboot request now resets the MCU through a platform hook.
- [x] Admin actions: favorites/ignored/muted/remove node, NodeDB reset, fixed
      position, UI-config persistence, canned-message/ringtone get/set, contacts.
- [x] Admin session passkeys for local and remote setters.
- [x] Admin factory-reset config/device, file delete, flash backup/restore/remove.
- [x] Admin DFU/shutdown hooks (DFU on ESP32-S3 and nRF52; shutdown on nRF52;
      ESP32-S3 reports `canShutdown=false` and NAKs shutdown).
- [x] LoRa config applied: hop limit, TX enable, rebroadcast mode and OK_TO_MQTT.
- [x] NodeDB stores/persists peer position, device/environment metrics,
      favorite/ignored/muted/key-verified/signed flags; phone NodeInfo exposes them.
- [x] Fixed position is stored in `/prefs/nodes.proto` and survives reboot.
- [x] Bluetooth enabled and pairing mode applied at boot.
- [x] Canned-message and ringtone strings persisted in `/prefs/admin_strings.bin`.
- [x] Key verification `DO_VERIFY`/`DO_NOT_VERIFY` updates the NodeDB flag.
- [x] Fixed BLE PIN via a minimal vendored `trouble-host` patch.
- [x] C++-compatible OTA request handoff: app1 loader check, NVS
      `MeshtasticOTA` records, explicit `ota_1` activation and reboot.
- [x] Pinned `derpyspike/esp32-unified-ota` v1.0.2 esp32s3 loader is embedded
      in `app1` by the factory-image wrapper (`scripts/fetch-ota-loader.py`).
- [x] OTA handoff verified to switch to the loader and reboot.
- [x] Wi-Fi OTA verified both ways on the V3 (2026-11-28) with
      `meshtastic --host <ip> --ota-update <app.bin>`: OxiMesh -> C++ 2.8.202
      (67 s) and C++ -> OxiMesh (58 s); owner, channels, role, region and
      Wi-Fi settings survive both.
- [ ] Write the NVS `meshtastic` keys the loader reports in `VERSION`
      (`hwVendor`, `firmwareVersion`, `rebootCounter`); OxiMesh leaves the
      last C++ values there.
- [x] Verified an app-only OxiMesh image flashed at `0x10000` boots on a C++
      Nexus bootloader/partition table.
- [x] Verified the reverse: a C++ 2.8.202 app-only image at `0x10000` boots,
      reads the OxiMesh-written LittleFS `/prefs` unchanged, and preserves owner
      and channels; OxiMesh reads the state back after reflashing.
- [x] Complete an actual OTA upload through the loader into app0/app1.
- [ ] Remaining admin: sensor/scale config and lockdown auth.
- [x] ESP32-S3 internal CPU temperature in `SYS`.
- [x] Heltec V3 battery ADC feeds device telemetry.
- [x] nRF52 NMEA GPS path behind `module-position-gps`; throttled position request replies; GPS UI tab with per-constellation counts; ESP32 GPS pending.
- [x] V3 BME280/BMP280 and INA219 sensor tasks plus `PowerMetrics` broadcast behind optional telemetry features.
- [x] Random Meshtastic packet IDs (22 random high bits + 10 rolling low bits).
- [x] Sign Nexus mesh replies and jitter broadcast replies like C++.
- [x] Wire the `oximesh-module` ingress/tick bus into `radio_task`.
- [x] ExternalNotification text/bell LED pulse on nRF52 behind `module-external-notification`.
- [x] Persona seam (`oximesh-persona`): Meshtastic, OxiCore and OxiRNode
      adapters, per-link TX queue entries, non-Meshtastic RX dispatch, and
      CORE/RNODE status tabs (verified on V3).
- [x] OxiCore relay (2026-11-29): flood/direct relay, adaptive delay,
      regions, discovery, TRACE/PING, signed ADVERTs; hybrid receive on by
      default as C++. On air with Phantump (C++): DISCOVER and PING both
      ways, our ADVERT accepted (contacts 16 -> 17).
- [x] OxiCore companion: JC: channel texts and DMs both ways with C++,
      delivery reports, contacts file, `JC CONTACTS`/`CHANNELS`, the
      `jc_*` phone metadata fields.
- [ ] OxiCore: the `jc_*` fields are not yet checked in a phone app
      (the Python client drops unknown fields); the Wio image with OxiCore
      is built (7.3 KB left) but not yet run on the Wio; hybrid receive
      measured only at -33 dBm (no weak-signal comparison yet).
- [ ] nRF52 size flags (`-Zlocation-detail=none`, `-Zfmt-debug=none`,
      `aes_compact`, compact SHA-2) need RUSTC_BOOTSTRAP: revisit if the
      toolchain moves to nightly or the image shrinks.
- [x] RNode KISS host link on TCP 7633 (ESP32-S3) and BLE Nordic UART
      (nRF52) behind `persona-rnode`: RNode framing, split packets and
      `READY` backpressure as RNode_Firmware 1.85 (docs/rnode/README.md);
      checked against `rnsd` 1.6.0, and LXMF both ways against an upstream
      RNode on the Wio (2026-12-04). Still to try: Columba.
- [x] RAM tab with static RAM, heap and stack high-water on ESP32-S3 and nRF52.
- [x] Shrink the admin and state stack frames that overflowed (3c7bb65): Wio
      `admin::handle` 57,600 -> 4,128 bytes. With Wi-Fi off the V3 stays
      connected to Jentastic.
- [ ] Re-test the V3 Jentastic session with Wi-Fi on, and re-measure the Wio
      stack high-water after 3c7bb65.
- [x] Re-measured the V3 boot stack peak (2026-11-28, with the traffic
      counters): 35,836 of 46,240 bytes, 10.2 KiB free.
- [ ] Flash and smoke-test the 2026-11-28 Wio image (routing, 50 nodes, MQTT
      proxy); see `docs/nrf52-s140-bringup.md`.
- [x] Interrupt-driven buttons, Wio D-pad and display task; opt-in screen
      timeout on ESP32-S3 behind `power.is_power_saving` (screen-off verified
      on V3).
- [ ] Verify screen wake by button, received text and BLE PIN on hardware.
- [x] `CPU`/`CPUFREQ` Nexus command (OxiMesh-only): shows and sets the
      ESP32-S3 CPU clock, not saved; 240/80/160 MHz measured on V3.
- [ ] Verify LoRa RX and BLE at 80 MHz CPU.
- [ ] Verify BME280/BMP280 and INA219 values on hardware; nRF sensor wiring.
- [x] RAM text backlog for TEXT_MESSAGE_APPs; drains after the phone handshake.
- [x] Echo locally sent broadcast text back to the phone.
- [ ] Verify text backlog and echo on V3 hardware.
- [ ] `TEXT` / `TEXTC` / `DM`.
- [x] NeighborInfo broadcast and throttled request replies behind the optional `module-neighbor-info` feature.
- [x] StatusMessage broadcast behind the optional `module-status-message` feature.
- [ ] NeighborInfo receive-side graph and phone exposure.
- [x] Test a mesh Nexus command from a second node on a Nexus/Jenny channel
      (dual air+phone reply and relay). Verified on the V3 (Jenny,
      2026-11-27).
- [x] C++-style TX scheduler: queued frames, channel/SNR contention window,
      4-symbol CAD before TX, SNR-weighted relay backoff, 60 s/60 min airtime,
      duty-cycle gate, 5 unicast / 3 broadcast attempts and implicit ACKs.
- [x] ACK-priority TX queue, NAK after max unicast retries, and the regional
      duty table for EU868/EU433/EU866/EU_N_868/TH/UA433.
- [x] Preamble/CAD hold and hardware CAD→RX handoff (`SX126x CAD_GOTO_RX`),
      with the hold released after the preamble/header grace or a received
      frame.
- [ ] RX_ALL/noise airtime: corrupt/damaged frames now count at worst-case
      airtime, but background RSSI/noise and CAD-only busy time are still not
      sampled.
- [x] Match oracle text layout for `RSSI`/`SHORTRSSI` (emoji lines, relay names,
      MQTT/PKI/signature flags, `CR = raw + 4`).
- [x] Match oracle layout for `INFO`, `SYS`, `UPTIME`, `ROLE`, `HEAP`, `UTIL`,
      `POS`, `TELEMETRY`, `CHASH`/`CH`.
- [ ] Finish oracle parity where OxiMesh lacks data: `STATS` (Bad/Dp/Relay/Can/
      Drop/Noise), `NODES`/`NODEDB`/`DBINFO`/`NEIGHBORS` (paging, key/fav/
      ignore/admin), `HW`/`MCUINFO`/`COMPILATION` (MCU/radio/clock/build date/
      flags), `TIME` (local time/source), `PHONE`/`WIFI` (BSSID/counters).

## Meshtastic routing (Router / NextHopRouter / ReliableRouter)

- [x] Relay rules per role, relay cancelling, ROUTER_LATE late window,
      CLIENT_BASE favourites, Nexus CLIENTALWAYS/IDR/LATEBASE/TM/SNR override/
      Zero-Hop (manual and auto masks), C++ packet history, TX queue order (2026-11-28).
- [x] Next hops learned from ACKs, used only for fresh unique neighbours;
      retries with flood fallback; designated next hops retry their hop.
- [x] C++ ACK rules and reply hop limits; NO_RESPONSE; remote telemetry and
      LocalStats replies; NodeInfo reply throttles.
- [x] MQTT as C++ (no JSON in this fork): ServiceEnvelope uplink of own,
      decoded and opaque-PKI packets with the ok_to_mqtt / private-broker /
      Nexus override rules; downlink into the receive path as transport MQTT
      (relayed on LoRa with via_mqtt); direct client on ESP32 Wi-Fi; phone
      client proxy on every board; map reports; Nexus `MQTT` command.
      Verified: proxy downlink -> V3 -> LoRa -> Phantump (via_mqtt); uplink
      of own NodeInfo; direct CONNECT/CONNACK against Pixie.
- [x] OxiMesh vault `/oximesh.bin` (OxiMesh-only settings; SAVE writes it).
- [x] MQTT RAW uplink like muxtastic (`MQTT RAW OFF|UNCOVERED|ALL`, topic
      `raw/<REGION>/!<sender>`), verified through the proxy.
- [ ] MQTT direct mode: confirm on Pixie that uplinks arrive (V3 connected
      2026-11-28, test text id 0x0a7e6a16) and test a downlink.
- [x] TIER lives in the vault as C++ (`multi_sf`, `tier_channels`): edits
      change the RAM copy, `SAVE`/`TIER SAVE` write `/nexus.bin`, boot and
      `LOAD` check it like C++ `loadVault` (2026-11-28).
- [ ] LR2021 side of TIER: everything of Nexus 2.8.301 is in (2026-12-01; see
      `docs/parity-plan.md`); still to check on the X1 against a C++ node.
- [x] Remove the unused `Rule`/`Firewall` from `oximesh-policy` (2026-12-22).
- [ ] MQTT: re-encrypt a traceroute before uplink (C++ uplinks the updated
      route); TLS; the default-server region root rewrite.
- [x] Zero-Hop auto masks (routers and client bases heard directly).
- [x] HopScaling (own broadcasts' hop limit), 2026-11-28.
- [ ] HopScaling on the bench: the hourly save and its reload, a capped
      broadcast in a dense mesh; byte check against a C++
      `hopScalingState.bin` dump.
- [ ] TrafficManagement module.
- [ ] Backoff redraw after every channel event (C++ re-arms after RX and
      TX-done; OxiMesh draws once per frame plus after CAD busy).
- [ ] NodeInfo reply interval scaling above 40 online nodes.
- [ ] Observe a ROUTER_LATE late-window move and an upgraded copy on air.

## Nexus commands — done

- [x] `HELP`, `INFO`, `VERSION`, `SYS`, `UPTIME`, `ROLE`, `HEAP`
- [x] `HW`, `MCUINFO`, `COMPILATION`
- [x] `PHONE`, `WIFI` (read-only)
- [x] `TIME`, `SETTIME`, `STATS`
- [x] `RSSI`, `SHORTRSSI`
- [x] `CHASH`/`CH`/`CHANNELS` (list)
- [x] `NODES`, `NODEDB`/`DB`, `DBINFO`, `NEIGHBORS`/`DIRECT`
- [x] `POS`, `TELEMETRY`, `UTIL`
- [x] `LORA` (read-only), `TIER` (status/CLEAR/OFF/MADRID/CAT/SAVE), `OKTOMQTT`
- [x] `FIREWALL`/`FW` (C++ paged status, `FW <command>`), `DROP`, `UNDROP`,
      `DROPS`, `HEXDROPS`, `SETHEX`, `OUTDROP`, `UNOUTDROP`, `OUTDROPS`,
      `HEXOUTDROPS`, `SETHEXOUT` (identical to C++), `FREEZE`, `DBFLUSH`, `SAVE`

## Nexus commands — partial

- [x] `TIER`: the full C++ surface and texts (`STATUS`, `MADRID`, `CAT`,
      `EU868`, `MAIN`, `SIDE`, `CLEAR`, `OFF`, `APPLY`, `SAVE`, `TX`,
      `TXCHANNEL`); the radio actions wait for the LR2021 driver
- [x] Firewall: undecodable packets (`PRIVATE`, opaque relay), `PRALLOW`/
      `PRBLOCK`, `RDROP`, `NIGN` (identical to C++)
- [x] Firewall: `INVALIDS`, rate limits (`RATELIMIT`/`RLS`) (identical to C++)
- [x] Firewall: `FSIG`, counters (`FIREWALLSTATS`) (identical to C++)
- [x] Firewall: `IDR` commands, `DROPS` extras (TA/MA, ZH, P_OFF/T_OFF, WL/BL) (identical to C++)
- [x] IDR takes effect: relay cancelling exists (routing/parity, 2026-11-28)
- [ ] `HELP`: topics for every oracle command once stubs are registered
- [ ] `NODES`: `FNODE`, `NODES28`, `FIXMYINFO`, favorites/ignores, delete,
      paging
- [ ] `POS`/`TELEMETRY`/`UTIL`: send position, GPS, environment/power telemetry,
      `ENV`, `POWER`, `PMGT`, `METRICS`, `SENSORS`
- [ ] `LORA`: `SETLORA`, `PRESET`, `SETFSK`, `SETFLRC`, `SETSYNCWORD`,
      `SETPREAMBLE`, `SETPOWER`, `GETTXPOWER`, `LORA-STATUS`, `LNA`
- [ ] `WIFI`: `ON`/`OFF`/`SSID`/`PSK` writes
- [ ] `STATS`: router, dedup, relay, packet, channel, transport and noise views
- [ ] `CH`: `ADDCH`, `DELCH`, `SETCHNAME`, `SETCHPSK`
- [ ] `COMPILATION`/`MCUINFO`: full build flags, boot reason, flash/MAC/RNG
- [x] `SAVE`: read-modify-write the C++ `/nexus.bin` vault; C++ reply text after the verified write

## Nexus commands — missing

### Firewall / filtering

- [x] `DROP`, `UNDROP`, `OUTDROP`, `UNOUTDROP`
- [x] `DROPS`, `OUTDROPS`, `HEXDROPS`, `HEXOUTDROPS`, `SETHEX`, `SETHEXOUT`
- [x] `FIREWALLSTATS`/`FWS`
- [x] `INV`/`INVALID`/`INVALIDS`/`UNINVALID`
- [x] `PRWHITELIST`/`PRALLOW`, `PRBLACKLIST`/`PRBLOCK`
- [x] `RDROP`/`RUNDROP`, `IDR`/`UNIDR`/`IGNORE-DUPE-RELAY`
- [x] `FSIG`
- [x] `FAV`/`UNFAV`/`FFAV`/`FUNFAV`/`FAVS`
- [x] `IGNORE`/`UNIGNORE`/`FIGNORE`/`FUNIGNORE`/`IGNORED`, `NIGN`, `DELNODE`

### Routing / hops

- [x] `ZH` and all subcommands (text-diffed against Phantump, 2026-11-28)
- [x] `HOPMASK`, `CH-HOPMASK`/`CHM`, `PORT-HOPMASK`/`PHM` (HW against Phantump, 2026-11-28)
- [x] `HOPSTATS`/`HS`, `HOPMATRIX`/`HM`
- [x] `HOPSCALE`/`HSC` (texts against Phantump, 2026-11-28)

### Signal analysis

- [x] `RSSILOG`, `RSSITEL`, `SIGSTATS`, `LCS`, `NOISE`, `FREQSCAN` (HW, 2026-11-28)
- [x] `NETSCAN`, `CLIENTSCAN` (unit-tested)
- [ ] `NETSCAN`/`CLIENTSCAN` on air: both broadcast, so only with Jenny's go.

### Radio

- [x] `SPLIT`, `APC` (HW: per-frame power and APC on air, 2026-11-29), `SETFSK`/`SETFLRC` (refused: no FSK/FLRC driver)
- [ ] SPLIT ROOF/CLIENT on air with a second preset (needs an indoor test node on it).
- [ ] `JRNODE` (RNode bridge engine; compiled into the C++ V3/Wio builds).
- Not compiled into the C++ V3/Wio builds, so "unknown command" there too (Phantump, 2026-11-28): `JW`, `LR2021_SF`, `RNS`, `G3`, `JENTAG`.

### Storage

- [x] `EXT`/`XFLASH` (Wio; unit-tested on a fake flash, 2026-11-28)
- [ ] `EXT` on the Wio itself: STATUS JEDEC 856015, FORMAT all, TEST ext/sec.

### Security / features

- [x] `SECURITY`/`SEC`, `SKEY`, `FEATURES`, `TRUSTED`, `CHECKSIG`
- [x] `REQ_SIG`, `ALLOW_DM`, `SILENT_LOG`, `AUTO_FAV_*`, replay ring,
      trusted signatures (admin, SKEY, build-time master keys),
      `-node`/`-mac` targets over the mesh
- [ ] FEATURES behaviours besides LATEBASE: FORWARD_OPAQUE_TO_PHONE,
      FORWARD_FOREIGN_PKI_TO_PHONE, DISABLE_AGC_RESET, RAW_TUNNEL_TO_PHONE
      (the switches are stored; the behaviours are not wired yet)
- [ ] REQ_SIG with a signed command on the bench (Phantump does not sign
      its texts; the trusted match is unit-tested)

### Radio / RF

- [x] `SETLORA`, `PRESET`/`SETPRESET`
- [ ] `SETFSK`, `SETFLRC`
- [x] `SETSYNCWORD`/`SETSW`, `SETPREAMBLE`/`SETPRE`
- [x] `SETPOWER`/`SETPWR`/`SETTXPOWER`, `GETTXPOWER`, `LORA-STATUS`/`LRS`
- [x] `TX ON`, `TX OFF`
- [x] `LNA`/`SETLNA` (NO_FEM until a board has one)
- [x] `SETREBROADCAST`/`REBROADCAST` (applies live; C++ reboots)
- [x] `IGNORMQTT`/`IGNOREMQTT`
- [x] `CLIENTALWAYS`, `BASETEXTS` (2026-11-28)
- [x] `SETROLE` (with C++ `installRoleDefaults`, now also on phone role changes)
- [ ] `VOLT`/`VOLTAGE`\*, `SPLIT`\*, `LR2021_SF`/`MULTISF`/`MSF`\*
- [ ] `G3`/`FRONTEND`\*, `APC`

### Identity / nodes / channels

- [x] `NAME`, `OWNER`
- [ ] `ACC`\*
- [x] `NODES28`/`N28`, `FIXMYINFO`/`FMI`, `ADMINS`
- [ ] `FNODE`
- [x] `INFRA`
- [x] `CONFIG`, `MODULES`/`MOD`
- [x] `SHARE`, `SETCONFIG`
- [x] ~~`FULLCONFIGDUMP`~~ removed 2026-11-30 (unused; flash)
- [x] `ADDCH`, `DELCH`, `SETCHNAME`, `SETCHPSK`

### Stats / SIGINT

- [ ] `NOISE`, `FREQSCAN`, `NETSCAN`, `CLIENTSCAN`
- [ ] `RSSITEL`/`RT`, `RSSILOG`/`PL`
- [x] `VERIFYSTATS`/`VS`, `CRSTATS`/`CRS`, `CLRSTATS`/`CS`
- [ ] `SIGSTATS`/`SS`
- [x] `TRANSSTATS`/`TS`, `MQTTSTATS`/`MQS`
- [ ] `LORACHIPSTATS`/`LCS`
- [x] `SEARCHKEY`, `SEARCHRELAY`/`SRELAY`, `NODECRC`
- [x] `RELAYS`/`RY`, `SORTEDRELAYSTATS`/`SRY` (counters: `oximesh_nexus::traffic`, C++ `updateStats`)
- [x] `PACKETSTATS`/`PS`, `SORTEDPACKETSTATS`/`SPS`
- [x] `CHANNELSTATS`/`CHS`, `SORTEDCHANNELSTATS`/`SCHS`
- [x] `SENDSTATUS`, `STATUSPS`
- [x] `TRACE`/`TR`
- [x] `WATCH`

### Vault / storage / filesystem

- [x] `LOAD`, `VAULT`/`VST`
- [ ] `VAULT DIFF`/`VDF` (about 40 fields, each in its C++ format)
- [x] `FREEZE`, `DBFLUSH`, `BD`
- [x] `LS`, `CAT`, `RM`, `FS`

### Messaging / alerts

- [x] `TEXT`, `TEXTC`, `DM`
- [x] `DM-FORWARD`/`DMF`, `DMTEST`
- [x] `BELL`, `PLAY`, `STARWARS` with the Wio buzzer (RTTTL over PWM)
- [ ] External Notification on the buzzer: ringtone on incoming messages
      and bells (C++ `alert_message_buzzer`/`alert_bell_buzzer`), C++
      buzzer defaults on boards with `PIN_BUZZER`
- [x] `R`/`REDIRECT`
- [x] `PPING` and the responder, emoji triggers (🐱/🙂/🤖)
- [x] `GOODPRACTICES`/`BUENASPRACTICAS`/`GP`/`BP`
- [x] `DU`/`DECODEURL`/`ADDURL`
- [x] `MQTT` (status and override modes; OxiMesh `MQTT RAW`)
- [x] `SENDPOS`, `SENDMYNODE`/`SENDNODE`/`SMN`/`SN`

### Hardware / sensors

- [x] `ENV`, `POWER`, `PMGT`, `SENSORS` (boot-time I2C scan), `INALM`, `TM`, `ACC`
- [x] `PSRAM`
- [x] `GPIO` (board pins refused)
- [x] `RAM`/`MEM`
- [x] `TA`/`TR_ALERT`, `META_ALERT`/`MA` and their alerts
- [x] `WIFIOTA`/`OTA`/`OTAINFO`, plus OxiMesh `OTAMODE` and `ROLLBACK`
- [x] Seeed X1 board manifest. It keeps 50 nodes, as every nRF board since
      673ce3f (the RAM went to the RNode host queue), not C++'s 60.
- [ ] Phone warning (`ClientNotification`) when the protected-node limit refuses
      a favourite/ignore from the phone; OxiMesh only logs it so far.

### Automation

- [x] `ALIAS`, `MACRO`/`MC`, `GROUP`, `CRON` (and `-group` targets over the mesh)

### Rate limits / traffic management

- [x] `RATELIMIT`/`RL`, `RATELIMITSTAT`/`RLS`
- [x] `SETTINGS`/`ST`

### Personas / other protocols

- [x] `JENCORE`/`JC`/`JEN_CORE`/`MESHCORE`/`MCORE`\* (OxiCore; `MC` is
      `MACRO`, as in C++)
- [ ] `JRNODE`/`RNODE`/`RN`/`JRN`\* (the RNODE status tab exists; the command
      does not)
- [ ] `JW`/`LW`/`JENWAN`\*

### System

- [x] `REBOOT`

`*` needs hardware or a subsystem not present on the V3. Register an explicit
stub first so `HELP` and the command index are complete.

- [ ] Deferred file replies (`LS`, `CAT`) longer than one 2 KiB window:
      window them like the direct replies (`nexus::paging`).

## nRF52 / Wio L1

- [x] Wio SH1106 display at 0x3D, LoRa and GPS work on hardware.
- [x] `crash-capture`: panic, HardFault and watchdog records in retained RAM,
      reported over USB on the next boot (works on the Wio).
- [x] Boot banner with version, commit, build time, repo URL and board; it
      rebuilds when git state changes and marks dirty trees.
- [x] Ruled out the nrf-sdc/MPSL `ble` feature on the Wio: with the stock S140
      bootloader the CPU stops in the MPSL clock handler. BLE uses S140.
- [x] Wio S140 BLE (`ble-s140`) with the phone app: fixed PIN, C++-style
      FromRadio reads, long ToRadio writes, 8 persisted bonds, and the BLE
      address tied to `GATT_LAYOUT_VERSION` so phones never keep a stale GATT
      cache. Pairs from Android Settings, handshake, text TX/RX and bonded
      reconnect after a reset verified with Jentastic (2026-11-27). See
      `docs/nrf52-s140-bringup.md`.
- [ ] Store each bond's sys attrs (CCCDs incl. Service Changed) like Bluefruit,
      so a layout change can be announced instead of moving the address.
- [ ] Find why the SX1262 CAD-done interrupt goes missing under S140; the
      radio loop now recovers (`radio: CAD stuck, resetting`), about once per
      five minutes on the bench. Suspected cause (2026-11-30): the radio loop
      dropped `radio.receive()` mid-SPI (CS left low, DMA left running) and
      SX126x cleared all IRQs after reading them (a late RxDone wiped). Both
      fixed on `radio/interrupt-driven`; needs a bench run to confirm.
- [ ] Long ToRadio writes (Prepare/Execute) are implemented but not yet
      exercised by the app on hardware.
- [ ] Phone packets addressed to our own node (the app's telemetry and
      store-forward requests) are transmitted over the air; C++ handles them
      locally.
- [x] Wio battery monitor (P0.31 SAADC, header voltage) and five-way D-pad
      work on hardware (Jenny, 2026-11-27).

- [x] nRF stack guard (d8e1fb5, 2026-12-11): MPU region 0 makes the
      stack's lowest 256 bytes read-only, so an overflow faults (HardFault,
      recorded by `crash-capture`) or resets as `LOCKUP` instead of
      corrupting `.uninit` and the statics. Not made to fire on purpose
      (Jenny: no deliberate crashes on nRF); runs on the RAK3401 1W and the
      no-screen ProMicro.
- [ ] Future: make the crash-streak safe mode survive a stack overflow.
      Its counter (`crash::STREAK`) sits at the top of `.uninit`, right
      below the stack, so the overflow that crashed the T1000-E
      (2026-11-30) wiped it first and safe mode never triggered. The stack
      guard above now stops an overflow before `.uninit`; only a frame
      larger than 256 bytes could still reach it. Idea: keep
      the count in `POWER->GPREGRET2`, which survives a soft reset. The
      Adafruit 0.10.0 and RAK bootloaders only use `GPREGRET` (DFU magic)
      in `src/main.c`; check the Seeed bootloader (T1000-E, Wio L1, X1,
      XIAO: read `INFO_UF2.TXT` for its version) and the rest of the
      Adafruit sources before relying on it.
- [ ] Later (Jenny, 2026-12-07): ESP32-S3 radio safe mode, as nRF
      `boot_phase`. On ESP a panic resets the chip (`custom_halt`), and a
      panic inside radio init repeats on every boot: a boot loop in which
      Wi-Fi is up only seconds, too short for a Wi-Fi OTA (USB needed).
      nRF marks "in radio init" in RAM kept over a reset and skips the
      radio on the next boot (plus a crash-streak safe mode). Port: a
      marker in RTC fast memory set before radio init, cleared after;
      found at boot -> `radio_down`, Wi-Fi/BLE/Nexus stay up. Failures
      that return an error (no chip, BUSY stuck, init timeout) already
      park the radio without a reset.
- [ ] ESP32-S3 stack (2026-12-07): `cargo xtask stack --board <b>` shows
      the static worst-case chain per task against `.stack` (lower bound:
      no trait-object calls, no ISR frames; default limit 4 KiB margin).
      Cherubi's overflow was the main-task chain radio RX -> phone packet
      -> mesh Nexus -> deferred reply (~61 KB), not RNode itself. Done:
      radio loop in its own task, `phone_send` and `apply`'s arms out of
      line (CutreTech LR2021+RNode margin 8.8 -> 17.0 KiB, V3 -1.6 ->
      +5.0 KiB). Next big frames: `jc_companion::handle_frame` (9 KB),
      the LR2021 radio task poll (12.9 KB: its 13 KB future is built on
      the stack there, not on the V4), `run_with_modules` (9.4 KB),
      `deferred::deliver` (5.9 KB), BLE `advertise_loop` (8.5 KB).
      nRF (ARM) analysis not done yet. `LRS` shows `JR:OFF` while JRNODE
      is enabled.
- [ ] `LCS` on the LR2021 shows `UNK 100%`: the chip-mode sampler reads
      only the SX126x GetStatus layout (cosmetic).
- [ ] Future (IN-01, compat review 2026-12-06): internal flash writes freeze
      the whole firmware under S140. `wait_softdevice_flash`
      (`crates/oximesh-fw-nrf52/src/storage.rs`) busy-spins on `sd_evt_get`
      until the SoftDevice reports the erase/write done; with one
      thread-mode executor no task runs meanwhile (LoRa RX not serviced,
      BLE unanswered, timers late). About 85 ms per page erase by the
      datasheet, longer with a phone connected (not measured). Rare, since
      saves are at most hourly. Deferred by Jenny on 2026-12-06: the risk
      outweighs the gain for now.
  - Separate small bug in the same loop: `_ => {}` drops every other SoC
    event that arrives during the wait, so nrf-softdevice never sees them.
    Fixable on its own.
  - Option 2 (async littlefs write path) was tried and rejected: +76 KB
    .text and +20 KB .bss on Wio/X1 meshcoreapp (branch `feat/async-flash`,
    WIP a271ded). Don't retry a full async littlefs on nRF.
  - Option 1 (radio task on an `InterruptExecutor` so it preempts the
    spin) costs only +128..152 B flash and +24 B .bss (measured on Wio
    meshcoreapp and T1000-E). The diff was saved in the session
    scratchpad, which may get wiped. Required work first:
    1. Heap: `linked_list_allocator::LockedHeap` is a spin lock, so it
       deadlocks if the radio preempts an allocation. Use a
       critical-section allocator (e.g. `embedded-alloc`).
    2. Ext flash: the radio path (`jc_companion` → `ext_contacts::before_frame`)
       takes `ext_flash.rs`'s `ThreadModeRawMutex`, which panics outside
       thread mode. Hand those reads to the ext-flash task instead. This is a
       design change (frames from flash-stored contacts handled a few ms
       later), so it needs Jenny's yes.
    3. `ModuleBus` must hold `dyn Module + Send` (only `ExternalNotification`
       today).
    4. Give the radio its own breadcrumb byte.
    5. Interrupt: not `SWI5_EGU5` (reserved by the SoftDevice); probably
       `SWI3_EGU3` at P5–P7. Check the S140 spec. `EGU0_SWI0` belongs to MPSL
       in `ble` builds.
    6. IN-05 first: move Ed25519/X25519 out of critical sections, since those
       block the radio executor too.
    7. Audit every `unsafe` (`static mut`, `unsafe impl Send`) on the radio
       path.
    8. Measure the stack on every nRF board (thread peak + radio peak).
    9. Run a long soak with forced saves plus RX traffic before any
       deployed node. A deadlock becomes a WDT reset, possibly mid-save,
       and the store is not reset-safe.
    Critical sections (nrf-softdevice masks all app IRQs) already keep
    `Mutex<RefCell>` state, `CriticalSectionRawMutex` channels and atomics
    safe across executors.

## nRF52 packaging

- [x] App-only `.bin`, `.hex`, `.uf2` and Adafruit/S140 DFU `.zip` generation.
- [x] UF2 family `0xADA52840` at app base `0x27000`; DFU `--sd-req 0x0123`.
- [x] DFU CRC16 and manifest match `adafruit-nrfutil` output.
- [x] UF2 drag-drop works on hardware (how every nRF board is flashed).
- [ ] Hardware-test the Adafruit DFU `.zip` upload, and `meshtastic --enter-dfu`
      (`GPREGRET` 0x57) on Wio/ProMicro.
