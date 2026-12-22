# Nexus command port plan

Status: **framework done; 178 commands ported**. Last updated: 2026-11-28.
This file is the how (console model, module layout, rules); what is done and
what is next per command lives in [`nexus-coverage.md`](nexus-coverage.md),
and the order of work in [`parity-plan.md`](parity-plan.md) (Phase 3).

The C++ implementation is `src/modules/NexusCommands.cpp` in the pinned
`v2.8.202` oracle: roughly 11,000 lines, one dispatch function, shared scratch
buffers and command logic mixed with hardware access. OxiMesh will not translate
that shape. The port is a flat registry of small command modules.

Reference surface: `docs/nexus-commands.md` in the oracle (160 indexed command
entries including aliases).

## 1. Console model

The phone app is the console.

- Phone text starting with a `-local` form of `/nexus`, `/jent`, `/jentastic`
  or `/jt` is executed by the node and answered on the phone only. It never
  reaches the radio.
- Phone text with the plain roots (`/nexus`, `/jent`, `/jentastic`, `/jt`) is
  transmitted to the mesh as a normal text packet. The origin node does not
  answer its own broadcast; every receiving Nexus node does.
- Replies are `TEXT_MESSAGE_APP` packets from the node to the phone, so they
  appear in the app's message view. They are not log records.
- Every reply header starts with `OM` (C++ `JT`), e.g. `OM INFO:` and
  `OM: Unknown command '<text>'`, after the C++ signature prefix (🔒/🟢/🟠/🔴
  for the command packet's signature state).
- Long replies page like C++: `OM: Paging <what>...`, then `P<n>: ` pages cut
  at a byte budget. Pages are built one at a time (`Response::pages`) and, on
  the mesh, sent 2 s apart.
- Commands that need the storage task (SAVE, DBFLUSH, LS, CAT, RM, LOAD, FS)
  reply when the storage task reports (`oximesh-node::nexus::deferred`); the
  waiting mesh reply sits in one static slot that a newer one overwrites, as
  in C++.
- `/nexus-local` (and the other `-local` forms) received over RF is rejected
  with `OM SECURITY: -local prefix is for local interface only`.
- Mesh commands are accepted from a channel named `Nexus` or `Nexus2` (the
  oracle default) and answered on the same channel. Commands in DMs and the
  PKI/admin authorisation come with the security layer. A received command is
  relayed like any other packet (the router suppresses duplicates), so the
  command reaches nodes beyond direct range.
- Every mesh answer is sent twice: once over the air on the origin channel and
  once to the attached phone on that channel index.
- Text layouts follow the oracle's `NexusCommands.cpp` line-for-line where the
  data exists. OxiMesh keeps `OM` as the reply tag instead of the oracle's `JT`.
  `RSSI`/`SHORTRSSI`, `INFO`, `SYS`, `UPTIME`, `ROLE`, `HEAP`, `UTIL`, `POS`,
  `TELEMETRY`, `CHASH`/`CH` are aligned. Missing oracle-only counters and fields
  are tracked in `TODO.md` rather than invented.
- Compile-time overrides mirror `-DNEXUS_TRUSTED_CHANNEL_1/2`:
  `--nexus-channel <name>` / `--nexus-channel2 <name>` on `cargo xtask build`,
  or `OXIMESH_NEXUS_CHANNEL_1/2` environment variables. An empty value disables
  that slot. The two vault-managed trusted-channel slots come with the security
  layer.
- The oracle's 5 s broadcast-command rate limit is enforced for mesh commands.

## 2. Module layout

```text
crates/oximesh-nexus/src/
  lib.rs                 docs and re-exports
  invocation.rs          roots, target suffixes, redirect later
  args.rs                tokenizer, ids, numbers, hex
  command.rs             CommandSpec, CommandTable, category/scope/origin
  response.rs            bounded reply, report and C++ paging
  error.rs               CommandError
  context.rs             NexusContext + snapshot types
  commands/
    mod.rs               the flat COMMANDS table (data only)
    format.rs            shared uptime/SNR/IP/hex formatting
    help.rs, system.rs, build_info.rs, transports.rs, time.rs
    channels.rs, nodes.rs, node_lists.rs, telemetry.rs, stats.rs, sigint.rs
    radio/{mod,tier}.rs
    firewall.rs, firewall_stats.rs, drops.rs, lists.rs, limits.rs,
    signatures.rs, relay_switches.rs
    storage.rs, files.rs
    ota.rs, mqtt.rs
crates/oximesh-node/src/nexus/
  mod.rs                 phone/mesh ingress and dispatch wiring
  context.rs             firmware implementation of NexusContext
  reply.rs               phone and mesh reply packets, one page at a time
  deferred.rs            replies that wait for the storage task
```

Rules:

- A command is a `CommandSpec` with names/aliases, usage, summary, category,
  scope and a small `run` function. `commands/mod.rs` contains data, not logic.
- `CommandTable::dispatch` is a lookup, never a growing `if/else` chain.
- Subcommands live in the domain module as typed parsers and small functions.
- Large domains get submodules (`radio/tier.rs`, future `radio/presets.rs`).
- No command reaches into HAL or `state` directly; `NexusContext` exposes
  snapshots and explicit mutations.
- `HELP` is generated from the same table, so commands cannot ship without help.
- Compatibility notes cite the C++ function or documentation section they mirror.
- Output headers are `OM ...`; comments may still mention the C++ `JT` form.

## 3. Phases

Status per phase on 2026-11-28 (per-command detail in `nexus-coverage.md`):

### Phase 0 — framework and read-only surface (done)

Invocation parser for every root and target suffix, flat registry, C++
paging, signature prefixes, phone and mesh replies, the 5 s broadcast rate
limit, and the read-only system, radio, channel, node, telemetry, SIGINT and
storage commands. Verified on the V3, with a second Nexus-aware node on the
mesh channel. Still read-only and open: `FNODE`, `NODES28`, `FIXMYINFO`,
`ADMINS`, `METRICS`, `MODULES`, `FULLCONFIGDUMP`, `VAULT DIFF`, the
hop, packet, channel, relay, transport, signature, verify and MQTT stats,
`TM`, and the `JENCORE`/`JRNODE` status.

### Phase 1 — C++-style phone backlog and live TX (done, except DM echo)

- A bounded RAM text backlog (8 packets, `state::TEXT_BACKLOG`) stands in for
  `MeshService::toPhoneQueue`; texts are drained after `want_config`.
- Locally sent broadcast text is echoed to the phone (529b9de); DMs are not
  echoed yet.
- Packets still queued in a session when it closes are not returned to the
  backlog. No flash text history; CHAN/DMS stays RAM-only.

### Phase 2 — safe mutations and persistence (partly done)

Done: `LOAD`, `SAVE`, `FREEZE`/`DBFLUSH`, `BD`, `CLIENTALWAYS`, `BASETEXTS`,
`MQTT` (+ `MQTT RAW`), hop masks (`HOPMASK`, `CHM`, `PHM`), `ZH`, `SETREBROADCAST`, node target lists (`FAV`/`IGNORE`/`DELNODE`, `NIGN`),
`OTAMODE`/`ROLLBACK`. Open: `SETCONFIG`, `SETROLE`, `SETPOWER`,
`SETPREAMBLE`, `SETSYNCWORD`, `SETLORA`, `PRESET`,
`IGNORMQTT`, `TX ON/OFF`, `WIFI` writes, `ADDCH`/`DELCH`/`SETCHNAME`/
`SETCHPSK`, `ALIAS`, `GROUP`, `REBOOT`, `SECURITY`, `SKEY`,
`TRUSTED`, `FEATURES`, `APC`, `SETTINGS`.

### Phase 3 — messaging and targeting (open)

`TEXT`/`TEXTC`/`DM`, redirection, targeted roots, `DMTEST`, `DM-FORWARD`,
`SENDSTATUS`/`STATUSPS`, `SHARE`/`DU`, `SENDMYNODE`/`SENDNODE`, `SENDPOS`,
`PPING`, `GOODPRACTICES`.

### Phase 4 — firewall, routing and stats mutations (firewall done)

Done: the whole C++ firewall surface (`DROP` family, `OUTDROP` family, PR
lists, `RDROP`, `IDR`, `FSIG`, `INVALID`, rate limits, `FIREWALL`, `FWS`) in
`oximesh-firewall`, which replaced the earlier ordered-rule firewall. Open:
`ZH` (done), `WATCH`, searches and the sorted statistics.

### Phase 5 — SIGINT scans (open)

`RSSILOG`, `NOISE`, `FREQSCAN`, `NETSCAN`, `CLIENTSCAN`, `CHECKSIG`,
`LORACHIPSTATS`, `CLRSTATS`. These need radio-loop commands and a guaranteed
RX restore.

### Phase 6 — personas and hardware-specific commands (open, `WIFIOTA` done)

`TIER` mutations, `SPLIT`, `JENCORE`, `JRNODE`, `SETFSK`/`SETFLRC`,
`G3`/`LNA`, `VOLT`/`PMGT`/`POWER`/`ENV`/`INALM`/`ACC`, `GPIO`, `PSRAM`, `JW`.
Every name gets registered; unsupported hardware returns a clear `not
supported on this build` response. `LR2021_SF` (`MULTISF`) is left out:
`TIER` replaced it (Jenny, 2026-12-20).

### Phase 7 — automation and security depth (open)

`MACRO`, `CRON`, full `SECURITY` trust model (admin + secondary + master keys),
replay protection, auto-favorites, `SILENT_LOG`, `REQ_SIG`, `ALLOW_DM`.

## 4. C++ vault compatibility track (done)

1. The Rust-owned `nexus_state.bin` is retired; settings live in `/nexus.bin`.
2. `/nexus.bin` v65–v75 is read with the C++ `decodeVault` rules.
3. SAVE writes it back with untouched fields byte-identical (C++ reads it back:
   "Nexus vault loaded and validated").
4. Pinned against captured C++ vaults (private golden data). OxiMesh-only
   settings go to `/oximesh.bin` instead of new vault bytes. TIER uses the
   C++ `multi_sf`/`tier_channels` fields since 2026-11-28.

## 5. Testing

- Table-driven parser tests for every command name and alias.
- Per-module handler tests with a mock `NexusContext`.
- Help/coverage test: every registered command has usage, summary and a help
  topic; no duplicate names or aliases.
- Golden output tests for stable status commands.
- V3 hardware smoke: phone console, paging, mutations, reboot persistence,
  `/nexus-local` RF rejection, Nexus-channel mesh command.
- `./scripts/check.sh`, nRF52 clippy and V3 release build before proposing a
  change.

## 6. Current risks

- The full surface is large; keep the flat table and one module per domain.
- RAM: a 2 KiB report plus 16 pages on the stack once crashed the V3; replies
  are now streamed one page at a time, and new long commands must stay that
  way (see `docs/hardware-bringup.md`, "RAM and stack budget").
- Mesh commands are only authorised on a Nexus channel; DM/PKI-authorised
  commands wait for the security layer.
