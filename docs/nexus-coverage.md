# Nexus command coverage

Snapshot: 2026-12-20 (main `4ba5c16`; first count 2026-11-29, `f61000d`).
Counted by diffing the top-level names
the C++ dispatcher matches (`str(n)casecmp(cmd, "…")` in
`src/modules/NexusCommands.cpp`, pinned `v2.8.202` oracle) against every name
registered here (`command!` and `names: &[…]` in `crates/oximesh-nexus`).

**282 of the 293 C++ command names are covered** (aliases included; the scan
also matches `U` and `UN`, which are flag checks inside commands, not
commands). The 9 left are below. OxiMesh registers 309 names in all,
including its own (`CPU`, `OTAMODE`, `ROLLBACK`, `OXIOTA`, `SDS`, `WINTER`,
`FAULTS`, `OXIBACKUP`, ...; the OxiMesh-only rows below say so). OxiCore's
`JC` subcommands have their own page: [`oxicore.md`](oxicore.md).
`docs/nexus-commands.md` in the oracle is the reference for behaviour.

## Implemented

| Command | Names | Notes |
|---|---|---|
| HELP | HELP, ? | Help index and topics for registered commands |
| INFO | INFO | |
| VERSION | VERSION, V | |
| SYS | SYS | |
| UPTIME | UPTIME, UP | |
| ROLE | ROLE | read-only |
| HEAP | HEAP | |
| CPU | CPU, CPUFREQ | OxiMesh-only: show/set ESP32 CPU clock (80/160/240 MHz), not saved |
| G3 | G3, FRONTEND | Station G3 PA/LNA: C++ texts, jumper detection, vault bits staged until SAVE. Other boards answer `OM G3: only on a Station G3` (C++ does not build it there) |
| WIFIOTA | WIFIOTA, OTA, OTAINFO | C++ text for `app1`, plus OxiMesh `Mode:` and `Booted:` lines |
| BLEOTA | BLEOTA, BLEDFU | OxiMesh-only, nRF52: reboots after 20 s into the bootloader's Bluetooth update mode (GPREGRET `0xA8`, as C++ `enterOTADfu`); needs a target from the mesh, like `REBOOT`. Not in the TCXO's `-oxicore-rnode-all` (flash) |
| OTAMODE | OTAMODE | OxiMesh-only, ESP32 (nRF: "Only available on ESP32", as `WIFIOTA` and `ROLLBACK`): update through the OTA loader (MT) or A/B slots |
| ROLLBACK | ROLLBACK | OxiMesh-only: boot the firmware in the other app slot |
| OXIOTA | OXIOTA | OxiMesh-only, images with `radio-ota`: signed firmware updates over LoRa. `OXIOTA OFFER [ch]` offers the images this node holds to its neighbours (and serves them for a while), `OXIOTA QUERY [ch]` asks the neighbours what they hold, `OXIOTA STOP` ends receiving and serving, bare `OXIOTA` shows the status. See [`ota-protocol.md`](ota-protocol.md) and [`ota-plan.md`](ota-plan.md) |
| SDS | SDS | OxiMesh-only, ESP32-S3 (deep sleep): `SDS [seconds]` puts the node into super deep sleep now: radio asleep, screen off, the chip in deep sleep, the wall clock kept in RTC memory. The timer (1 to 4,294,967 s, about 49.7 days) or the board's button wakes it, then it boots normally. Bare `SDS` sleeps the Meshtastic `power.sds_secs`, or the C++ default (a day for routers, else until the button); on a board without a wake button "until the button" is refused. Targeted only: never from a broadcast. nRF answers `not on this board` |
| BATSLEEP | BATSLEEP | OxiMesh-only, ESP32-S3: `BATSLEEP ON` sends the node into super deep sleep (for the `SDS` time) when it runs on battery below 3100 mV for 10 readings in a row (C++ `updateLowVoltageCounter`). `/nexus SAVE` keeps it |
| WINTER | WINTER | OxiMesh-only, ESP32-S3: `WINTER hh:mm-hh:mm` deep sleeps through a daily window (it may cross midnight), local time when `device.tzdef` is set, else UTC; `WINTER OFF`; bare `WINTER` shows the window, the time now and whether it is inside. Needs a valid clock (without one it stays awake), waits 2 minutes after boot and after the clock becomes valid, and a button press keeps it awake for the rest of that window. `/nexus SAVE` keeps it |
| MQTT | MQTT | link status (live config) and the uplink override mode; OxiMesh adds `MQTT RAW OFF\|UNCOVERED\|ALL` (raw gateway, OxiMesh vault) and a `Raw:` status line |
| HOPMASK | HOPMASK | global hop start/limit for every packet this node sends, as C++ `interceptOutgoing`. Identical to C++, HW-verified |
| CH-HOPMASK | CH-HOPMASK, CHM | the same per channel slot; wins over HOPMASK. Identical to C++ |
| PORT-HOPMASK | PORT-HOPMASK, PHM | the same per port (NI, TL, PO, TR, TX); wins over both. Identical to C++, HW-verified |
| ZH | ZH | Zero-Hop switches, manual mask (ADD/DEL/SYNC/CLEAR/EXPORT/IMPORT), the RAM-only auto router/client masks, LIST/SHORT/PAGED/LISTS views. Identical to C++ (text-diffed against Phantump) |
| SETREBROADCAST | SETREBROADCAST, REBROADCAST | `SETREBROADCAST <mode>` and bare `REBROADCAST` only, as C++. Applies live and saves; C++ reboots (see differences) |
| INFRA | INFRA | paged list of routers/repeaters with a user, our own node first; C++ title quirk `OM OM Infrastructure:`. Identical to C++ |
| RELAYS | RELAYS, RY | per relay byte: direct/relayed/total, one byte (always read as hex; C++ reads it as decimal without `0x`) or paged list |
| SORTEDRELAYSTATS | SORTEDRELAYSTATS, SRY | the same sorted by total (top N), with shares. Identical to C++ |
| HOPSTATS | HOPSTATS, HS | packets by hops used. Identical to C++ |
| HOPMATRIX | HOPMATRIX, HM | packets by hop start and hops used. Identical to C++ |
| PACKETSTATS / SPS | PACKETSTATS, PS, SORTEDPACKETSTATS, SPS | per port, with telemetry/position/NodeInfo details; SPS sorted with rates since CLRSTATS. Identical to C++ |
| CHANNELSTATS / SCHS | CHANNELSTATS, CHS, SORTEDCHANNELSTATS, SCHS | per channel slot (on-air hash for undecodable packets). Identical to C++ |
| TRANSSTATS / MQTTSTATS / CRSTATS / VERIFYSTATS | TRANSSTATS, TS, MQTTSTATS, MQS, CRSTATS, CRS, VERIFYSTATS, VS | Identical to C++ |
| CLRSTATS | CLRSTATS, CS | traffic and firewall counters (not the signature buckets), starts the SPS/SCHS rate window. Identical to C++ |
| SEARCHRELAY / SEARCHKEY / NODECRC | SEARCHRELAY, SRELAY, SEARCHKEY, NODECRC | Identical to C++ (bare `NODECRC` answers with its usage; C++ reads past its buffer), except that the `*XX` form is read as hex, as the reply shows it (C++ reads it as base 0: `*A4` was 0, `*12` was 0x0c) |
| REBOOT / TX / NAME / OWNER | REBOOT, TX, NAME, OWNER | C++ forms (bare or extra words are unknown commands); NAME/OWNER change the owner in RAM only, as C++. Identical to C++ |
| FIXMYINFO | FIXMYINFO, FMI | OxiMesh builds its own entry from the owner, so it is always in sync |
| GOODPRACTICES | GOODPRACTICES, BUENASPRACTICAS, GP, BP | NodeInfo/position 72 h, smart position off, telemetry under 12 h to 24 h; saved. Identical to C++ |
| BSAVE / BLOAD | BSAVE, BLOAD | on the phone app's backup/restore (`/prefs_backup`, not the C++ `/backups/backup.proto`); BLOAD reboots 5 s after a good restore. C++ BSAVE crashes |
| CONFIG / SETTINGS | CONFIG, SETTINGS, ST | Identical to C++ (C++ defaults and the INT32_MAX ms clamp) |
| MODULES | MODULES, MOD | the modules this build runs, by C++ name and creation order |
| PSRAM / METRICS / ADMINS / NODES28 | PSRAM, METRICS, ADMINS, NODES28, N28 | Identical to C++ (NODES28 lines run together, as C++) |
| SETROLE | SETROLE | saved through the admin rules (role defaults, router NONE→ALL, NodeInfo ≥ 1 h) or `RAM`; applied at once (C++ reboots on a saved role change) |
| SETPOWER / GETTXPOWER / IGNOREMQTT | SETPOWER, SETTXPOWER, SETPWR, GETTXPOWER, IGNOREMQTT, IGNORMQTT | Identical to C++ |
| SETPREAMBLE / SETSYNCWORD | SETPREAMBLE, SETPRE, SETSYNCWORD, SETSW | vault overrides (RAM until SAVE), applied to the radio 5 s later. HW: SW 0x12 and back, preamble 32 |
| SETLORA / PRESET | SETLORA, PRESET, SETPRESET | all 57 C++ presets (159 names, generated from the C++ table) and the [Maxi presets](maxi-presets.md) (OxiMesh only, LR2021), band checks by radio chip; staged and applied 5 s later |
| LORA-STATUS | LORA-STATUS, LRS | Identical to C++ (Hyb `OFF/0x14B4`: OxiMesh does not listen on the hybrid word yet) |
| ADDCH / DELCH / SETCHNAME / SETCHPSK | ADDCH, DELCH, UDELCH, SETCHNAME, USETCHNAME, SETCHPSK, USETCHPSK | trusted channels protected unless the U form. Identical to C++; HW round trip on the V3 |
| SHARE / DU | SHARE, DU, DECODEURL, ADDURL | SHARE byte-identical to C++ (nanopb's fixed macaddr included). DU/ADDURL also read the URL-safe `-`/`_` (deliberate difference, Jenny 2026-11-28: C++ skips them and cannot read most SHARE links) |
| SETCONFIG | SETCONFIG | NI, TEL_D/E/P, POS, SMART, FIXED, GPS, LOC through the admin rules. Identical to C++ |
| LNA / SETLNA | LNA, SETLNA | As C++ per detected front end: Heltec V4.3 (KCT8103L) shows ENABLED/BYPASS and `SETLNA ON/OFF/BYPASS` saves `fem_lna_mode`; V4 with GC1109 answers "Hardware does not support LNA control"; other boards `NO_FEM`. A saved DISABLED (the proto default, also in older OxiMesh configs) means bypass, as in C++ |
| R / REDIRECT | R, REDIRECT | runs the command and answers on another channel (`CH`) or as a DM to a node (`DM`), as C++'s mock packet; otherwise the unknown-command reply. HW: `R CH 0` broadcast on channel 0, `R DM Phan` reached Phantump |
| PPING | PPING (any PPING... form, as C++) | the switches (vault `PING_MASK`, C++ SETHEX/GETHEX layout), custom header, emoji mode; the responder answers `/ping`, `/test`, `/prueba` with the C++ text (hops, relay names, RSSI/SNR, Δf/CR, OM/MQTT/UDP/signature flags) or a hop-emoji reaction, phone copy at once and mesh after the C++ jitter. Also the Nexus-channel emoji triggers: 🐱/🙂 answer RSSI, 🤖 the hops as a reaction. HW: DM ping answered in text and emoji mode |
| WATCH | WATCH | 8 watched nodes (RAM), C++ `updateTargetStats` on every new packet off the air: direct-only RF averages, SDs, min/max, hop and port counts, relay, timing. HW: 3 DMs from Phantump counted to the byte |
| TRACE | TRACE, TR | traceroute (15 s cooldown, one at a time) whose C++ result text answers the request; 100 s timeout; traceroute firewall drops pause meanwhile. HW: same layout as Phantump both ways, busy, cooldown and timeout |
| TA / MA | TA, TR_ALERT, MA, META_ALERT | the switches, and the alerts: a traceroute or metadata request to us goes to the phone (as from the sender, with its signal) and the first Nexus channel, with the C++ text (route names, SNRs, FE, CR, 159-byte cut). HW: both alerts from Phantump's traceroute and request |
| BELL / PLAY / STARWARS | BELL, PLAY, STARWARS | RTTTL as the C++ NonBlockingRtttl library, on the Wio's piezo (P1.00, PWM). BELL blinks the notification output and plays the ringtone (stored, else the C++ default); BELL and STARWARS always sound, whatever the buzzer mode (deliberate, Jenny 2026-11-28); PLAY follows C++ (`use_pwm` and the buzzer mode). Boards without one answer with the C++ "unavailable" texts |
| SECURITY | SECURITY, SEC | the 7 switches with the C++ aliases, `SEC ON/OFF`, AFX channel; enforced as C++: 256-id replay ring, REQ_SIG on Nexus channels (trusted signature), ALLOW_DM for PKI DMs from trusted keys, "rejected — …" replies unless SILENT_LOG or the command was for another node, auto-favourites. Deliberate: a change answers with its confirmation (`REQ_SIG -> 0x… (run /nexus SAVE to persist)`; C++ builds it and overwrites it with the overview). HW: REQ_SIG reject, ALLOW_DM off/on, `-node`/`-mac` from Phantump |
| SKEY / TRUSTED | SKEY, TRUSTED | 4 secondary keys (hex or base64, as C++), 2 extra Nexus channel names in the vault. Trusted keys: admin keys `A0`-`A2`, SKEY `S0`-`S3`, build-time master keys `M1`-`M4` (`OXIMESH_NEXUS_MASTER_KEY_1..4`, see `build-oximesh.sh`) |
| FEATURES | FEATURES | the C++ texts and names; deliberate: a bad verb answers (C++ stays silent). LATEBASE, RAW_TUNNEL_TO_PHONE, BASEFILL and BASEEARLY act (the last two as in Nexus 2.8.301: Meshtastic 2.8.3's CLIENT_BASE changes, off by default) |
| CHECKSIG | CHECKSIG | size, upstream and trusted-key result; deliberate: a failed signature shows 🚫 in front (C++ shows 📄 by a compare slip) |
| ENV / POWER / SENSORS | ENV, POWER, SENSORS | the latest environment and power readings; SENSORS lists the boot-time I2C scan (C++ `ScanI2C` names for the chips OxiMesh tells apart: BME280/BMP280/BME680, INA219/226/260/3221, OLED) plus live power, environment and GPS. Deliberate: GPS coordinates keep their sign between 0 and -1° (C++ loses it); the PDOP field shows HDOP (OxiMesh tracks HDOP). HW: identical to Phantump, OLED @0x3C found |
| PMGT / INALM | PMGT, INALM | `config.power` view and changes (applied and saved; C++ goes through handleSetConfig). INALM is the vault switch (C++ stores it and reads it nowhere). HW: identical to Phantump |
| VOLT | VOLT, VOLTAGE | 4 rules in the vault (RAM until SAVE): `<V|mV> <HIGH|LOW> <CMD|HIB|WAKE> [BAT|CH1..3] [cmd]`, checked every 15 s with the C++ debounce (3) and 50 mV re-arm. HIB: ESP32 deep sleep 60 s with a timer wake, the flag in RTC RAM (honoured only after a deep-sleep wake); nRF52 has no timer wake from System OFF, so the receiver sleeps instead and the rules keep checking. Deliberate: every form answers (C++ returns before sending most replies); the debounce state survives the deep sleep, so a WAKE rule can fire (in C++ it restarts each wake and never reaches 3); with no HIB rule left, hibernation auto-wakes as C++ (100 mV over 0). HW (V3): HIB → 60 s deep sleep → DSLEEP wake → auto-wake once the unsaved rules were gone |
| GPIO | GPIO | R/W/M and WATCH (64 pins, vault mask, a change goes to the first Nexus channel every 2 s) with the C++ texts. Pin numbers: GPIO numbers on ESP32, the C++ variant's digital pins on the Wio (`g_ADigitalPinMap`), port × 32 + pin on other nRF boards. Deliberate (Jenny 2026-11-28): pins the board manifest assigns, and the ESP32-S3's USB/flash/console pins, are refused. HW (V3): R/W/M on GPIO 4, radio CS 8 and flash 26 refused, GPIO 23 absent; WATCH 4 then W 4 L reached Phantump as "GPIO 4 changed to LOW"; 8 usage forms identical to Phantump |
| HOPSCALE / HSC WANTS | HOPSCALE, HSC | HopScaling ported with its 21 C++ tests: hop histogram of RF-only packets, a run 30 s after boot then every 5 min, the state saved to `/prefs/hopScalingState.bin` (C++ layout, 522 B) at most once a day and before a graceful reboot (Jenny 2026-11-30; C++ after every hourly roll), congestion gate on the ~21 min smoothed channel utilisation (now in `airtime`), our own POSITION/TELEMETRY/NODEINFO/NEIGHBORINFO broadcasts capped to its hop. Upstream feature, so exactly as C++, quirks included (Jenny 2026-11-28): trimmed entries come back on reload, the 13-roll hold starts at the first scale-down. C++ texts, one line each (C++ runs the paged lines together). HW (V3): texts as Phantump; a traceroute from Phantump added an entry |
| EXT / XFLASH | EXT, XFLASH | Wio Tracker L1 only, as C++: the P25Q16H on QSPI (single line, 2 MHz), partitions as C++ `NexusExtLayout.h` (2026-12-02): raw `ota` (1 MiB, the 16-byte OxiOTA header, v0 written when blank), then `ext` and `sec` (2 MiB: 256K + 768K, 8 MiB: 512K + 6.5M, other sizes 1/4 + 3/4 of the rest); an old layout needs `EXT FORMAT all`; background check/erase/format, STATUS/FORMAT/TEST with the C++ texts. littlefs v2 (C++ v1; a C++ volume is reformatted, it holds nothing). Other boards: unknown command, as C++ builds without it. Not yet on hardware |
| RSSILOG / RSSITEL / SIGSTATS / LCS | RSSILOG, PL, RSSITEL, RT, SIGSTATS, SS, LORACHIPSTATS, LCS | C++ texts. RSSILOG: a 32-packet ring of new wire packets. SIGSTATS: wire/private counts and the noise floor (20 instant-RSSI readings, one per 5 s while the receiver idles, as C++). LCS: one chip sample per second, TX from our own transmits, the rest from an SX126x GetStatus read (no BUSY-pin check: lora-phy waits on BUSY instead). RT as SR plus channel/TX use, battery, power/environment sensors, die temperature and uptime days. HW (V3): all over serial and via `/nexus-device` from Phantump; texts as Phantump |
| NOISE | NOISE | 100 instant-RSSI readings 10 ms apart (15 s / 300 bad readings at most), every 4th listed, avg/min/max. Deliberate: the frequency/bandwidth line shows the real link (C++ prints `override_frequency`/`bandwidth`, 0 on a preset). HW (V3): NOISE at 869.62 MHz -99.5 dBm avg |
| PRESETSCAN / PRESETSWEEP / FREQSCAN | PRESETSCAN, PRESETSWEEP, FREQSCAN | OxiMesh only (not in C++, whose FREQSCAN is a noise snapshot). `PRESETSCAN <preset> [1-60 min]` (default 5) listens on a preset, sends nothing, and answers once back home: noise average, deviation, min and max, packets by protocol (MT Meshtastic, MC MeshCore, RN RNode, `?` unclear), bad CRCs and the strongest packet. `PRESETSWEEP [min]` does it for every different link in the preset table the radio can take (38 on an SX1262, 46 with 2.4 GHz on an LR2021), 5 min at home after each one. `FREQSCAN <MHz> <kHz> [SF 5-12] [1-60 min]` (default SF7, 5 min; since 2026-12-26) is a PRESETSCAN on any link: 31, 62, 125, 250 or 500 kHz, 1000 on an LR2021, and 200, 400 and 800 for 2.4 GHz. `CANCEL` stops any of them; over the mesh it is heard at home only. Over the mesh all need a targeted request. SX1262/SX1268 and LR2021 listen on the hybrid word, other radios on Meshtastic's (the answer says so). A signal the radio cannot decode there, such as another SF on the same frequency, counts as noise and shows as a high deviation and max. The protocol is judged by each packet's shape, so the counts are a good guess. While away the node is off its mesh and TX is off; RAM only, a reboot ends it. HW (V4, 2026-12-22): SFNARROW 14-17 packets a minute, a V3 there counted 14; back home it received as before 2.4 GHz on two LR2021 nodes, 2026-12-22 at -1 dBm: packets both ways on MADRID24 (406.25 kHz) and LF24 (812.5 kHz). |
| NETSCAN / CLIENTSCAN | NETSCAN, CLIENTSCAN | NETSCAN: a zero-hop broadcast traceroute, 60 s of every decoded sender (strongest signal kept), then the C++ report. CLIENTSCAN: sends `CLIENTSCAN Start (Ns)` with a fresh id and lists who repeats it (relay names, delay, RSSI, hops, SNR). A report that fits one message is sent as C++; a longer one is paged (C++ hand-splits it into `NETSCAN P2:` messages). Unit-tested; not run on air yet (they broadcast to the real mesh) |
| SPLIT / APC | SPLIT, APC | C++ texts; the config is the vault `SPLIT_CONFIG` (SAVE persists it). Per frame, at queue time: CLIENT sends our frames on the second preset; ROOF sends relays from outside to the indoor nodes on it and relays from indoor nodes (zero-hop relay byte or favourite) to the mesh, with ECHO also indoors; APC lowers a unicast to a direct peer above 4 dB SNR by the excess (not below MIN). Deliberate: every SPLIT error form answers (C++ returns before replying); an echo is the same frame queued twice (C++ gives the copy a new id, which no longer matches the encryption nonce); ROOF_MSF refused without an LR2021, as C++. HW (V3): SPLIT CLIENT PWR=-9 arrived at Phantump at -48 dBm instead of -36; APC: traceroutes to Phantump at 5 dBm instead of 10 (log), -37.5 instead of -35 dBm at Phantump |
| SETFSK / SETFLRC | SETFSK, SETFLRC | The mesh link on FSK (SX1262 and LR2021, which hear each other) or FLRC (LR2021), RAM only, with C++'s checks, texts and wire format; elsewhere "not supported on this radio". See [`fsk-flrc.md`](fsk-flrc.md). FSK is in all ESP32-S3 images and in the nRF ones with room for it |
| TM / ACC | TM, ACC | `TM`: counters and settings of traffic management, in images with the module, else the C++ text of builds without it. `ACC`: no accelerometer yet, the C++ text too (as Phantump answers) |
| ALIAS | ALIAS | 16 four-letter names in the vault; every node lookup reads them. Identical to C++ |
| MACRO | MACRO, MC, MR | 4 stored commands. One command answers for itself; a `;` sequence runs a step every 10 s and answers where `MR` came from; nesting stops at 3 with the C++ error. HW: steps 10.0 s apart |
| GROUP | GROUP | 4 groups in the vault; `/nexus-group NAME cmd` over the mesh runs only on members. HW: member answered, non-member silent |
| CRON | CRON | 8 jobs (PER/SCH/AT, C++ `parseCron`/`dailyDue`) in the vault, checked once a second, answering the phone only. HW: PER 60 fired after 60.8 s |
| TEXT / TEXTC / DM / DMTEST | TEXT, TEXTC, DM, DMTEST | sent as C++ `sendToMesh` (PKI DM when the key is known). HW: received by Phantump |
| DM-FORWARD | DM-FORWARD, DMFORWARD, DMF | the switch and the forwarding: a text DM that is not a command goes to the first trusted channel as `OM FWDM [...]`, paged when long |
| SENDSTATUS / STATUSPS | SENDSTATUS, STATUSPS | StatusMessage broadcasts (STATUSPS: busiest ports, C++ 80-byte cut and row count). HW: received |
| SENDPOS | SENDPOS | our position to the requester (DM) or the channel |
| SENDNODE | SENDNODE, SN, SENDMYNODE, SMN, SENDMYINFO, SMI (+ C/H/M flags) | NodeInfo for a NodeDB node as from that node, custom hops, OK-to-MQTT bit; matched by prefix as C++. HW: Phantump received Uxie's NodeInfo 5/2 |
| CLIENTALWAYS | CLIENTALWAYS | never cancel a relay when another node relays first |
| BASETEXTS | BASETEXTS | never cancel the relay of a text; works in OxiMesh (C++ reads the port of a still encrypted packet, so it rarely matches) |
| HW | HW | |
| MCUINFO | MCUINFO, MCU | |
| COMPILATION | COMPILATION, COMP | minimal |
| PHONE | PHONE | read-only |
| WIFI | WIFI | read-only |
| TIME | TIME | UTC only |
| SETTIME | SETTIME | |
| STATS | STATS | basic RX/TX/nodes |
| RSSI | RSSI, RS | last decoded packet. **Differs from C++**, which reports the command packet's own signal and stays silent for a local command |
| SHORTRSSI | SHORTRSSI, SR | |
| CHASH | CHASH, CH, CHANNELS, CHHASHES | list only |
| NODES | NODES | search by id/name substring; asked over the mesh it sends five messages at most, then `N more: NODES <name>` (C++ sends them all) |
| FNODE | FNODE | C++ detail block per match, paged as `Node Detail`; `!id` exact, >4 chars long name only |
| NODEDB | NODEDB, DB | id/short/long lookup |
| DBINFO | DBINFO | |
| NEIGHBORS | NEIGHBORS, DIRECT | 0-hop nodes |
| POS | POS | last known fix |
| TELEMETRY | TELEMETRY | device metrics only |
| UTIL | UTIL | |
| LORA | LORA, LR | read-only |
| CONVOLUTIONAL | CONVOLUTIONAL, CONV | C++ Nexus `93ee8a325`: an LR2021 sends every LoRa packet with the long interleaver and convolutional coding, `ON` or `8` = CR8 (4/6), `9` = CR9 (4/8), `OFF`. Only LR20xx chips decode it; receiving is unaffected (the header carries the rate). Its air time is counted as sent, 4/6 or 4/8 (measured); C++ counts 4/8 or 4/9, so its duty cycle runs out sooner. RAM only, gone after a reboot. LoRa only (refused while `SETFSK`/`SETFLRC` is on); other radios answer "LR2021 only". Its replies start with `JT`, not `OM` |
| SETADSB | SETADSB | OxiMesh-only, LR2021 images with `adsb`: `SETADSB ON` turns the radio into an ADS-B receiver on 1090 MHz instead of the mesh, `OFF` goes back. Local only. See [`quick-start.md`](quick-start.md) |
| TIER | TIER | the C++ command (STATUS, MADRID, CAT, EU868, MAIN, SIDE, CLEAR, OFF, APPLY, SAVE, TX, TXCHANNEL), vault fields `multi_sf`/`tier_channels`; LR2021 boards only, as C++. The whole radio side of Nexus 2.8.301 (side detectors, main sync word, protocol by detector, TX on the channel's tier, replies on the request's tier, raw frames on their tier; see `docs/parity-plan.md`), 2026-12-01. `TIER CHUTIL` works on every board, as C++. OxiMesh only: `TX MAIN`, `CR <tier> <5-14\|OFF>` (a coding rate per tier; 13 and 14 are LR2021 only) `MCTX <tier\|AUTO>` (the tier MeshCore goes out on), `PWR <tier> <dBm\|OFF>`, `SPLIT` / `BRIDGE` / `KEEP <MT\|MC> <tier> <tier>` (relays between two tiers, or each on its own) and `MADTEST1`-`4`, see `docs/architecture/hybrid-personas.md` |
| BLE | BLE | Nexus 2.8.301: Bluetooth TX power, live and not saved. nRF52840 with S140 (every nRF release build): the SoftDevice levels -40..8 dBm as C++, applied to the connection at once and to advertising from its next start. Deliberate: ESP32-S3 shows its power (9 dBm, set at controller start) but cannot change it, since the controller blob and ROM have no runtime power call (`esp_ble_tx_power_set` is IDF source esp-radio does not carry), so `BLE <dBm>` answers "fixed on this build"; the same on the unused nRF trouble/SDC stack (0 dBm). Builds without BLE answer C++'s "no Bluetooth on this build" |
| CHUTIL | CHUTIL, MSF CHUTIL, TIER CHUTIL | Nexus 2.8.301: channel use (60 s) and TX use (1 h) per SF, `*` the SF we send on, `?` frames of unknown SF; the C++ texts. `MSF` answers only `MSF CHUTIL` (the LR2021 `MSF` table command is not ported) |
| TEXTSF / TEXTCSF | TEXTSF, TEXTCSF | Nexus 2.8.301: TEXT / TEXTC sent at `<sf>` with the sync word and power of the Meshtastic tier on that SF (pinned, so TIER leaves it); the C++ texts. SF5..12 on every radio. OxiMesh only: a message typed in the phone app as `/sf <5-12> <text>` goes out the same way, without the prefix (any channel or DM; anything else is sent as typed) |
| TRACESF | TRACESF | Nexus 2.8.301: TRACE with the request (and its retransmissions, up to 120 s) pinned to `<sf>`; with TIER on, the syncword and power of the Meshtastic tier on that SF (`meshtasticTxForSf`), else the main syncword with the note. The reply comes back as TRACE's. SF5..12 on every radio (C++ allows SF6+ only on RF95, which OxiMesh does not support) |
| SETROLESF / SETREBROADCASTSF | SETROLESF, SETREBROADCASTSF | Nexus 2.8.301: relay role / rebroadcast mode by the SF a packet was heard on (vault v77 `sf_relay`, RAM tests with `RAM`). Used wherever C++ uses `relayRoleFor` / `relayModeFor`: relay or not, dupe cancel, late window, router window, hop limit, KNOWN_ONLY, CORE_PORTNUMS_ONLY, opaque relay. Deliberate: a saved value waits for `/nexus SAVE` (C++ saves the vault at once); a licensed owner stays LOCAL_ONLY. Until OxiMesh receives on TIER side detectors every LoRa packet is on the main SF |
| OKTOMQTT | OKTOMQTT, OKMQTT, OMQ | ON/OFF/STATUS; the bit is set on every locally originated send. Implemented, not yet hardware-verified |
| FIREWALL | FIREWALL, FW | C++ paged status; `FW <command>`. Identical to C++ |
| DROP / UNDROP | DROP, UNDROP | all 47 C++ tags and aliases, C++ bits in `drop_mask`. Identical to C++ |
| DROPS / HEXDROPS / SETHEX | DROPS, HEXDROPS, SETHEX | with the TA/MA, ZH, P_OFF/T_OFF and WL/BL lines. Identical to C++ |
| OUTDROP / UNOUTDROP | OUTDROP, UNOUTDROP | 6 C++ tags in `out_drop_mask`. Identical to C++ |
| OUTDROPS / HEXOUTDROPS / SETHEXOUT | OUTDROPS, HEXOUTDROPS, SETHEXOUT | Identical to C++ |
| PRALLOW / PRBLOCK | PRALLOW, PRWHITELIST, PRBLOCK, PRBLACKLIST | ADD/REM/LIST on the vault channel-hash lists. Identical to C++ |
| RDROP | RDROP, RUNDROP | relay-byte drop mask, CLEAR/LIST. Identical to C++ |
| NIGN | NIGN | ADD/REM/LIST on the vault ignore list. Identical to C++ |
| IDR | IDR, IGNORE-DUPE-RELAY, UNIDR | Relay-byte mask in the vault, C++ argument rules. Identical to C++. Takes effect: a dupe from a listed relayer does not cancel our queued relay, counted in FWS |
| FAV / IGNORE | FAV, UNFAV, FFAV, FUNFAV, IGNORE, UNIGNORE, FIGNORE, FUNIGNORE, FAVS, IGNORED | NodeDB flags with C++ node lookup (!hex, 0xhex, ALIAS, short name, bare hex). Ignored nodes' packets are dropped before routing, counted as Vanilla Ignore. Identical to C++ |
| DELNODE | DELNODE | Identical to C++ |
| LS / FS / CAT / RM | LS, FS, CAT, RM | Run by the storage task (deferred reply). Identical to C++ apart from each node's files; nRF FS omits C++'s warm-ring line (OxiMesh has no warm ring) |
| LOAD / VAULT | LOAD, VAULT, VST | Read /nexus.bin; LOAD replaces the vault in RAM. Identical to C++ |
| VAULT DIFF | VAULT DIFF, VDF | RAM vault vs /nexus.bin, one line per differing field, then the count; see C++ slips |
| BD | BD | Broadcast-reply jitter maximum (vault), now used for reply timing. Identical to C++ |
| RAM | RAM, MEM | C++ layout. `MB` (largest free block) is `--`; `NEXUS bss` is all static RAM; the stack line is the main stack's free words at its high-water mark since boot |
| RATELIMIT / RLS | RATELIMIT, RL, RATELIMITSTAT, RLS | Token buckets per port (C++ f32 maths), enabled by the RL_* DROP tags. Identical to C++ |
| INVALID | INVALIDS, INVALID, INV, UNINVALID, UNINV | Null Island, outside Spain/Germany, HW unset, ID mismatch, with drop counts. Identical to C++ |
| FSIG | FSIG | 8 payload signatures (hex/base64/text, C++ detection quirks), last ingress rule. Identical to C++ |
| FIREWALLSTATS | FIREWALLSTATS, FWS | C++ layout and totals; IDR counts since relay cancelling exists. Fwd Phone stays 0 (forwarding undecodable packets to the phone is not built). C++ v2.8.202 shows garbage in `Fwd Phone` (uninitialised counters, seen on Phantump: Opaque:1062121201) |
| FREEZE / DBFLUSH | FREEZE, DBFLUSH | C++ flags and texts; DBFLUSH queues the save |
| JC | JC, OC, JENCORE, JEN_CORE, MESHCORE, MCORE | OxiCore, the MeshCore persona: every subcommand in [`oxicore.md`](oxicore.md) |
| JRNODE | JRNODE, RNODE, JRN, RN | OxiRNode, the RNode persona for Reticulum hosts: [`rnode/README.md`](rnode/README.md). C++'s `RNS` alias is not registered |
| BRIGHTNESS | BRIGHTNESS | OxiMesh-only: `BRIGHTNESS [1-255]` shows or sets the screen brightness |
| FAULTS | FAULTS, HEALTH | OxiMesh-only: subsystems running degraded or failed (see the differences below) |
| FSFORMAT | FSFORMAT | OxiMesh-only: `FSFORMAT CONFIRM` erases and formats unreadable storage on the next boot; refused while storage reads fine. Targeted only |
| AUTOFORMAT | AUTOFORMAT | OxiMesh-only: `AUTOFORMAT [ON\|OFF]`, default ON: format a filesystem that does not mount at boot (see the storage repair rules below) |
| OXIBACKUP | OXIBACKUP, NBACKUP | OxiMesh-only: `OXIBACKUP [NOW\|RESTORE [CONFIRM]]`, the Oxi Backup (see below); written only on `OXIBACKUP NOW` |
| SAVE | SAVE | writes and verifies `/nexus.bin` (and OxiMesh's `/oximesh.bin`), then replies with the C++ result text (deferred until the storage task reports). Identical to C++ |

## Partial commands

Registered and answering; what is still missing:

- **STATS**: basic counters. Missing the router/dedup/relay/packet/channel/
  transport/noise breakdowns C++ shows.
- **TIER**: the whole command, stored in the vault; only answers on LR2021
  boards (as C++), and its radio actions (preset switch, `APPLY`, clearing
  detectors) wait for the LR2021 driver.
- **SETFLRC, mini presets**: answer "not supported on this radio" on SX126x,
  as C++ does without an LR2021. **SETFSK** answers it in the nRF images without FSK
  ([`fsk-flrc.md`](fsk-flrc.md)).
- **ENV / POWER / SENSORS**: read the sensors OxiMesh drives (BME280/BMP280,
  INA219/INA260 on the V3); the other C++ sensor drivers are not ported.
  They and **TELEMETRY** read the sensors when asked and answer then; a
  MeshCore CLI, which takes one answer at once, gets the last reading.
- **Arguments**: a number, switch or name that cannot be read is refused and
  nothing changes. C++ takes it as 0 or OFF.
- **HELP**: topics exist for every registered command.

## Missing

| Names | Waits for |
|---|---|
| `RNS` | the RNode status alias; `JRNODE STATUS` answers instead |
| `FULLCONFIGDUMP` / `FCD` | a dump of every LocalConfig and ModuleConfig, behind `cmd-full-config-dump` (ESP32 with PSRAM); needs a target |
| `JW` / `LW` / `JENWAN` | JenWAN, the node as a LoRaWAN 1.0 end device, behind `jenwan` (ESP32 with PSRAM); EU868, EU433, IN865 and [ESP915](esp915.md) (Spain only); needs a target |
| `JENTAG` | OxiTag, behind `jentag` (ESP32 with PSRAM); needs a target |

## Deliberate differences from C++

- `JT` in reply headers is `OM`.
- `RSSI` reports the last decoded packet; C++ reports the command packet's own
  signal and stays silent for a local command.
- `RAM`: `MB` (largest free block) is `--`, `NEXUS bss` is all static RAM, and
  the stack line is the main stack at its high-water mark.
- `FS` on nRF has no warm-ring line (OxiMesh has no warm ring).
- `BASETEXTS` takes effect; in C++ it reads the port of a still encrypted
  packet and almost never matches.
- `MQTT` status reads the live config; C++ reports `CONNECTED`/`PROXY` from an
  MQTT object that only exists if MQTT was enabled at boot. `MQTT RAW` and the
  `Raw:` line are OxiMesh-only.
- `SETREBROADCAST` applies the new mode at once and saves it; C++ saves and
  reboots (its `handleSetConfig` asks for a reboot on a changed mode).
- Long reports page window by window as C++ `PagingWindow` (the command
  runs again for each 2 KiB window). Phone pages beyond what the phone
  queue takes go out 0.5 s apart; C++ sends phone pages 2 s apart. Deferred
  file replies (`LS`, `CAT`) still send one window only.
- Flash writes (Jenny, 2026-11-30): only `/nexus SAVE` and `DBFLUSH` bypass
  FREEZE, and the Nexus vault is written only by `/nexus SAVE`. `TIER SAVE`
  therefore writes nothing ("OM TIER: not saved here; /nexus SAVE keeps the
  vault"); C++ saves the vault there. Two OxiMesh freezes join C++'s four in
  the vault's freeze byte: `FREEZE MC` (0x10, OxiCore policy, identity and
  contacts) and `FREEZE HS` (0x20, the hourly HopScaling state); `FREEZE
  ON/OFF` include them and `FREEZE STATUS` lists them (C++ ignores the bits
  and drops them if it saves the vault). An Oxi Backup restore with any
  freeze flag on stays in RAM; without, it writes config, channels, device
  and bonds back, never the vault. Freeze is opt-in: off by default.
- Flash writes are kept to a minimum (Jenny, 2026-11-30): a file is only
  written when its contents change (an app resending the same settings
  writes nothing); HopScaling state and OxiCore contacts learned from
  adverts at most once a day (C++: every hourly roll, every 10 minutes);
  all of them, and the NodeDB, before a graceful reboot.
- NodeDB writes (Jenny, 2026-11-30): at most once an hour. Received
  packets, contacts, favourites, removals and the like only mark it dirty;
  the hourly timer writes it if dirty, and a graceful reboot, shutdown or
  DFU writes it first (C++ `onReboot`). `DBFLUSH` and `/nexus SAVE` still
  write at once. C++ writes on every User change, at most once a minute;
  OxiMesh had marked it dirty on every decoded packet and written it every
  5 minutes, and every write erases 4 KiB pages under the 128-byte
  LittleFS blocks (not safe against a reset mid-write).
- OxiMesh-only commands: `BLEOTA`, `CPU`, `OTAMODE`, `ROLLBACK`, `MQTT RAW`,
  `FAULTS` (alias `HEALTH`: subsystems running degraded or failed; each
  fault also goes to the phones' debug log as `fault: <part> <state>`
  lines, live and again to every phone that connects, like a crash report;
  a failed settings save shows as `Saves: DEGRADED <file> not saved` until
  a save works again),
  `FSFORMAT CONFIRM` (erase and format unreadable storage on the next boot;
  refused while storage reads fine). The app's factory reset does the same
  on a node with unreadable storage. `AUTOFORMAT [ON|OFF]` (default ON, in
  the Oxi vault: `/nexus SAVE` keeps it, `OXIBACKUP NOW` copies it to the
  backup page): see the storage repair rules below. `OXIBACKUP` (alias
  `NBACKUP`): the Oxi Backup, see below.
- Storage repair at boot (nRF, Jenny 2026-11-30):
  - a settings file (config, channels, device) that is broken takes its
    part of the Oxi Backup if there is one, else defaults, and is written
    over; each part on its own (a broken `channels.proto` does not pull the
    backup's LoRa settings over a good config);
  - a filesystem that mounts read-only but not for writing (one broken
    file stops littlefs's writable mount; the X1, 2026-11-30) is always
    rescued: every file that still reads goes onto a freshly formatted
    filesystem, the lost settings files as above;
  - AUTOFORMAT is `FSFORMAT CONFIRM` without the user: a filesystem that
    does not mount at all is formatted with it ON (then restored from the
    Oxi Backup), left untouched with OFF (RAM defaults, `FSFORMAT CONFIRM`
    by hand);
  - AUTOFORMAT is read from `/oximesh.bin` if that still reads, else from
    the Oxi Backup's copy, else it is ON. Each repair is a Storage fault
    (`rescued: 12 files kept, 1 lost; backup #3`, `config broken;
    defaults`).
  - ESP32 boards (4 KiB littlefs blocks, no page emulation) keep their old
    behaviour for now.
- Oxi Backup (nRF, 2026-11-30): node number, keys, admin keys, owner,
  role, rebroadcast mode, every LoRa setting, security flags, the 8
  channels and BLE bonds in fixed little-endian sections (980 bytes), then
  the Nexus and Oxi vaults raw, each behind a length, filling the remaining
  3096 bytes (Nexus first; today 2711 + 8). A vault that outgrows the page
  is left out and flagged in the header, never cut (`OXIBACKUP` shows it in
  red). Record: `OXBK`, version, flags, length, sequence, CRC-32, in the
  4 KiB page the linker leaves free at 0xEC000 (`memory.x` ends the app
  there). Written only on `OXIBACKUP NOW`, never automatically (Jenny,
  2026-11-30), and only when it differs. Restored automatically when storage is
  unreadable or `config.proto` is corrupt or missing, and on `OXIBACKUP
  RESTORE CONFIRM`; with neither storage nor a valid backup the built-in
  defaults apply. Module config is not kept. C++ has no such page (its
  `BSAVE` writes a file inside LittleFS).
- Nexus vault v77 (Nexus 2.8.301, 2026-12-01): `sf_relay` (16 bytes) is
  appended; OxiMesh reads v65..v75 and v77 and saves v77. v76 is rejected
  with C++'s reason ("v76 is another firmware's format"): a fork saves its
  own v76 layout with the same magic and CRC. Vaults before v77 load with
  no per-SF overrides.
- Nexus vault v78 (OxiMesh, 2026-12-23): `tier_split` (16 bytes) is appended
  for `TIER SPLIT` / `BRIDGE` / `KEEP`; saved as v78 only while one is set, else as v77
  (`docs/architecture/hybrid-personas.md` §7).
- Oxi Backup on ESP32-S3 (2026-12-01): the same record in the first 4 KiB
  sector of the `coredump` partition (0x7F0000 on `default_8MB.csv`,
  0xFF0000 on `default_16MB.csv`), found through the partition table. C++
  reserves it but never writes it (`CONFIG_ESP_COREDUMP_ENABLE=n`), so
  reflashing C++ keeps it; `esptool erase_flash` wipes it. A board without
  that partition answers `OXIBACKUP` as before (no backup page). Same rules
  as nRF: written only on `OXIBACKUP NOW`, restored over each settings file
  that is missing (fresh filesystem, factory reset) or corrupt, in RAM only
  when the filesystem does not mount, and in full on `OXIBACKUP RESTORE
  CONFIRM`. Without a backup a corrupt file is still kept and RAM defaults
  used, as before. ESP BLE bonds are 42-byte records: up to 6 fit, more
  are left out and flagged.
- Vault versions are read only between MIN_VERSION and MAX_VERSION, as
  C++ (Nexus vault 65..=78, see `nexus_vault.rs` and `oxi_vault.rs`). A newer vault may not be
  compatible, so it is ignored, never guessed at: at boot it is reported
  (`FAULTS`: "Nexus vault v79 newer than this firmware; ignored") and its
  defaults are used; a file longer than any known version counts as newer
  instead of reading as no file. A newer vault inside an Oxi Backup is not
  restored (`OXIBACKUP` shows it in red) and the rest of the backup is.
  Too many BLE bonds or a setting that does not fit its byte are left out
  and flagged, never failing the backup.
- nRF flash writes through the SoftDevice are retried (busy or slow
  completion) instead of abandoning a page rewrite half way; a reset in a
  page rewrite can still break LittleFS (128-byte blocks on 4 KiB pages, as
  the C++ InternalFS), which the Oxi Backup covers
  (`crates/oximesh-store/tests/nrf_power_loss.rs`).
- Failures degrade instead of stopping the node (Jenny, 2026-11-30): a
  radio that fails or hangs in init is reported (`FAULTS`) and parked
  while BLE, USB, Wi-Fi and Nexus keep running; a chip that
  stays in standby for 10 s with the receiver armed is reported too (not on
  the LR2021, which does not tell its state); on nRF BLE starts before
  the radio. A storage partition that does not mount is formatted only
  when it is fully erased: otherwise it is left untouched and the node
  runs on RAM defaults (a new BLE bond lives in RAM). On nRF a reset during
  storage load or radio init (watchdog, crash, reset button) skips that
  step on the next boot, and the crash-streak safe mode skips the radio
  instead of BLE. Reboots, shutdown and DFU run in their own task, so they
  work with the radio down. C++ formats on a failed mount and stops on a
  radio init error.
- LEDs (Jenny, 2026-11-30), not C++ `StatusLEDModule`: the nRF status LED
  flashes 5 ms each second (C++ 1 ms) and is never handed to notifications.
  On external power it blinks 1 s on/1 s off while charging and 800/200 ms
  when full (C++: steady on). The X1's three LEDs mix on one spot, so it
  drives them as one RGB LED on PWM1 (`led_red`, `led`, `led_blue`), by
  priority fault > TX > RX > power: a lavender 5 ms heartbeat on battery,
  amber charging and green full (30 %, same timings), a red 50 ms flash every
  2 s below 3.4 V, blue while transmitting, a 50 ms flash per received frame
  (cyan new, yellow a dupe, green our own packet repeated by another node),
  and a magenta 50 ms flash every 2 s while `/nexus FAULTS` lists anything.
  C++ holds red and blue off.
- `FULLCONFIGDUMP`/`FCD` is not in the nRF images (Jenny, 2026-11-30:
  unused, and it cost ~16 KB of nRF flash).
- LR11x0 and LR2021 transmit with the long interleaver from boot (4/5, 4/6,
  4/8; 4/7 has none). C++ starts short (RadioLib `begin()` has no
  long-interleave option) and switches to long only on a live
  `reconfigure()` (`setCodingRate(cr, cr != 7)`), so its waveform depends on
  whether the LoRa settings changed since boot. Always long was chosen for
  the robustness against bursts from the first packet (2026-11-30, Jenny);
  receivers read the coding rate from the header, and the syncword (hybrid
  `0x14B4` included) is set separately and unaffected.

- **`LR2021_SF` / `MULTISF` / `MSF`** are not ported: MULTISF was the older
  multi-SF system and `TIER` covers it (Jenny, 2026-12-20). C++ still answers
  them with the raw LR2021 side-detector list; OxiMesh answers `Unknown
  command`.

### C++ slips OxiMesh does not copy

Jenny, 2026-11-28: match C++ behaviour, not its bugs; every command
answers.

- `GPIO WATCH`: driven by pin edges instead of C++'s 2 s poll, so a pulse
  between two polls is no longer missed. Same texts and vault bit; a change
  is reported at once, then the watch stays quiet for 2 s and reports the
  settled level of any pin that differs from the last report (one alert
  and the final level per burst rather than one per bounce). A saved
  watch resumes at boot and on `LOAD` (pull-ups restored, levels noted);
  C++ drops it ("DEFAULT-OFF") because stray bits boot-looped it on
  flash/PSRAM strap pins, which OxiMesh's drivers refuse.
- `VAULT DIFF` / `VDF`: one line per differing field (C++ `appendPaging`
  adds no separator, so its lines run together). Fields are compared from
  the vault layout, each on its own line under its C++ name (C++ folds a
  few, e.g. `hop_mask` active/start/limit into one); tables, keys and bitmaps
  only say `differs (N B)`.
- `MCUINFO` (ESP32): `MAC` shows the base MAC (C++ prints `n/a (sdk
  missing)`); `IDF` names the Rust toolchain, as there is no ESP-IDF.
- `MCUINFO` (nRF52): the FICR fields decode correctly. C++ prints PART
  0x52840 as `nRF5228`, VARIANT `AAD0` backwards as `0DAA` and PACKAGE
  (a code, `0x2004` = QI) as raw bytes. The heap line gives the low-water
  mark instead of C++'s largest free block, which the Rust heap does not
  report.
- `COMPILATION`: `Flags:` lists the cargo features of the image (C++ lists
  its optional `JENTAG`/`ADV`).
- `FCD`: `powermon_enables` shows its value (C++ prints `0x000000000000000lx`).
- `STATUSPS`: counts the rows actually sent (C++ says one less than asked
  whenever the 80-byte status overflows).
- `WATCH STATS` for a watched node without packets says `No packets seen
  from …` (C++ overwrites that with `Node not in watchlist.`); the RSSI
  minimum starts empty instead of 0.
- `SECURITY` answers a change with its confirmation (C++ overwrites it with
  the overview). `FEATURES` answers a bad verb (C++ returns silently) and
  refuses `0x12zz` (C++ takes 0x12).
- `SKEY` refuses a 64-character key with a non-hex character (C++ stores a
  different key and says "updated").
- `TA`/`MA` refuse a mode outside 0-2 (C++ stores it; it never alerts).
- `GROUP` answers an unknown subcommand with its usage, and a bare `GROUP`
  lists (C++ is silent / unknown).
- `TRACE` ends only on the target's answer to our own request (C++ also
  takes any traceroute request to us meanwhile and reports that route). The `[Last: …dBm]` RSSI
  is not cut to a signed byte.
- `PPING`/🤖 reactions do not set bitfield bit 0 (C++'s "reaction flag" is
  OK-to-MQTT); a 🤖 answer to a DM waits 50 ms, not the broadcast jitter.
- `FSIG` takes base64 with any letter (C++ only recognises a-f) and shows it
  with `=` padding.
- `ZH IMPORT` of a too-long key reports its real size (C++ says 0 bytes).
- `CHECKSIG` puts 🚫 in front of a failed signature (C++ shows 📄).
- `JC BLOCK TRACE ON` answers `block TRACE ON (saved)` (C++ echoes the
  value twice: `block TRACE ON ON`). `JC CONTACTS` pages one contact per
  line (C++ runs them together).
- `VOLT` answers every form (C++ returns before sending most replies), and
  keeps its debounce through a deep sleep so WAKE rules can fire.
- `GPIO` refuses the pins the board uses (C++ lets a remote command drive
  the radio's chip select), and the watch reads levels without changing a
  pin's mode.
- `HOPSCALE`/`HSC WANTS` put each item on its own line (C++ runs them
  together).
- `NOISE` shows the frequency and bandwidth in use (C++ prints the
  override fields, 0.00M/0k on a preset); `RSSILOG` with a negative count
  says 0 entries; `NETSCAN`/`CLIENTSCAN` answer when the radio queue is full
  (C++ stays silent).
- RTTTL: a sharp pause stays a pause (C++ plays a C), and a melody without
  `b=` starts at its notes (C++ adds a pause); `b=0` and octaves outside 4-7
  play nothing instead of reading past the C++ table.

## Next useful slices

1. `STATS` breakdowns and full `COMPILATION` / `MCUINFO`.
2. Sensor drivers beyond BME280/BMP280/INA219/INA260 (C++ has about 50).
3. FSK in the nRF images that have no flash left for it.
