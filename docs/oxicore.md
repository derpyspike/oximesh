# OxiCore: MeshCore on OxiMesh

OxiCore is OxiMesh's MeshCore persona: the node becomes a MeshCore
repeater and client next to Meshtastic, on the same radio. It relays floods
and routed frames, sends adverts, answers discovery, traces and pings,
honours regions, and carries channel texts and DMs, interoperable with
upstream MeshCore. It is the Rust port of the MeshCore side of C++ Nexus;
its command is `JC`.

- **In every image**, ESP32-S3 and nRF52, and **off by default**.
- **The MeshCore phone apps** can use the node as a companion: every
  ESP32-S3 image, and the `-oxicore…` nRF images. See
  [`meshcore-app.md`](meshcore-app.md).
- **Remote admin from the MeshCore app** (images with
  `oxicore-repeater-admin`): [`oxicore-repeater-admin.md`](oxicore-repeater-admin.md).
- **A room server** (ESP32-S3 boards with PSRAM, `oxicore-room-server`):
  [`oxicore-room-server.md`](oxicore-room-server.md).

## Which app to use

There are three ways to use OxiCore from a phone. **The MeshCore app is the
preferred one.**

1. **A MeshCore phone app (preferred).** The node is a MeshCore companion,
   as upstream's: contacts, DMs with delivery reports, channels, adverts,
   paths, regions, and logins to repeaters and room servers, all on the
   node's own OxiCore identity. Over BLE (next to Meshtastic's service) or
   Wi-Fi (TCP port 5000). Setup and details: [`meshcore-app.md`](meshcore-app.md).
2. **Jentastic, the nexus-android app, over the raw tunnel (JRAW).** The
   node passes every MeshCore frame it hears to the app as heard, and sends
   the frames the app gives it, inside the Meshtastic link
   ([quick-start: JRAW](quick-start.md#9-the-raw-tunnel-jraw)). The app's
   MeshCore tab then shows the raw packets (channel texts decrypted when it
   has the key), MeshCore contacts, trace and ping, repeater discovery,
   repeater and room admin, and a virtual MeshCore companion for DMs and
   channels. The app's companion has **its own MeshCore identity**, kept in
   the app, not the node's; the node is only its antenna, so it is offline
   while the phone is disconnected. Needs OxiCore on and
   `/nexus-local FEATURES RAW_TUNNEL ON` (and `SAVE`); the app's **Check
   RAW mode** does it for you. Works on every image, also the plain nRF
   ones without the MeshCore app.
3. **The Meshtastic bridge, in any Meshtastic app (off by default).**
   With `JC BRIDGE ON`, OxiCore turns MeshCore traffic into Meshtastic
   packets for the phone: texts on `JC:` channels, MeshCore senders as
   nodes named `name (JC)`, and DMs both ways ([Channels](#channels),
   [Contacts](#contacts)). Handy with the stock Meshtastic app, but it only
   carries texts and is the most limited.

They work together: the MeshCore app, JRAW and the bridge can all be on at
once. A text that the MeshCore app takes (its own channels, room posts)
does not also go to the Meshtastic app. With the bridge off (the default)
nothing MeshCore reaches the Meshtastic app, and nothing typed there goes
out as MeshCore; relaying, adverts, the MeshCore app and JRAW work as
before.

> **Updating from v0.2.1 or older:** those versions always bridged. The
> bridge is now off by default, also on a node that updates, so `JC:`
> channels and `(JC)` nodes stop reaching the Meshtastic app. To keep
> them: `/nexus-local JC BRIDGE ON`, then `/nexus-local SAVE`.

## Getting started

```text
/nexus-local JC ON              turn it on
/nexus-local JC CHANNELS        add JC:Public, JC:#test and JC:#bot
/nexus-local JC ADVERT          send a flood advert now
/nexus-local SAVE               keep it after a reboot
```

`JC` takes the same prefixes as every Nexus command (`/nexus-local` on
your own node, `/nexus` and the targeted forms over the mesh; see
[`quick-start.md`](quick-start.md)). `HELP JC` lists the subcommands.
The names `JC`, `OC`, `JENCORE`, `JEN_CORE`, `MESHCORE` and `MCORE` are the
same command, and subcommands are not case sensitive.

## One radio, three protocols

Meshtastic uses sync word `0x2B`, MeshCore `0x12`. OxiCore shares the
node's radio with Meshtastic (and OxiRNode) in one of these ways:

- **Hybrid sync word (SX1262, the default).** The radio listens on
  `0x14B4`, which hears both words on the node's frequency and SF. Each
  frame is sorted by its shape (RNode first, then MeshCore, then
  Meshtastic) and each protocol sends with its own word. `JC HYBRID OFF`
  listens on Meshtastic's word alone, until the next reboot.
- **TIER (LR2021).** Each protocol can have its own spreading factor, all
  heard at once: `TIER MADRID` puts MeshCore on SF8. Adverts, replies and
  relays go out on the tier that carries MeshCore. See `TIER` in
  [`nexus-coverage.md`](nexus-coverage.md).
- **FSK and FLRC (`SETFSK`, `SETFLRC`).** All three protocols share that
  link; only peers on the same modem and settings hear them.

OxiCore uses the node's Meshtastic frequency, bandwidth and SF (or its
TIER). There is no separate OxiCore radio setting; changing the radio in
the MeshCore app changes the node's LoRa settings.

## What is saved where

| What | Commands | Saved |
|---|---|---|
| Settings, in the Nexus vault | `ON`/`OFF`, `RELAY`, `BRIDGE`, `PATHSIZE`, `ADVTYPE`, `ADVTAG`, `FLOODMAX`, `ADVERT INTERVAL`, `REGION` | in RAM at once; **`/nexus-local SAVE`** writes them, else they are gone after a reboot |
| Policy, `/jencore.bin` | `NAME`, `TRACEALERT`, `BLOCK` | at once (the reply says `(saved)`) |
| Remote admin passwords, `/prefs/jencore_admin.bin` | `ADMIN`, `GUEST`, `READONLY` | at once |
| Room server | `ROOM` | see [`oxicore-room-server.md`](oxicore-room-server.md) |
| `JC:` channels, in the Meshtastic channel list | `CHANNELS` | at once |
| Hybrid sync word | `HYBRID` | RAM only: back ON after every reboot |
| Identity, `/prefs/jencore_identity.bin` | made on first use; the MeshCore app can import one | at once |
| Contacts, `/prefs/jencore_contacts.bin` | learned from adverts, or added by the app | at most once a day when changed, and before a graceful reboot |

`FREEZE MC` stops the policy, identity and contact writes (see `FREEZE`
in [`nexus-coverage.md`](nexus-coverage.md)). The Oxi Backup
(`OXIBACKUP NOW`) holds the vault settings and the `JC:` channels, but not
the OxiCore identity, policy or contacts.

## Commands

### Status and switches

| Command | What it does |
|---|---|
| `JC` or `JC STATUS` | On/off, relay, path hash size, regions, advert intervals, hybrid, bridge, counters (received, duplicates, sent), contacts, name, trace alert and the block bits |
| `JC ON` / `JC OFF` | The persona's master switch. Off: no MeshCore frames are sent, relayed or answered, and the MeshCore app gets an error to every command |
| `JC RELAY ON` / `OFF` | Relay floods and routed frames (default ON). `RELAY ON` also turns OxiCore on. `1`/`0` work too |
| `JC BRIDGE [ON\|OFF]` | The Meshtastic bridge (default OFF; [Which app to use](#which-app-to-use)). OFF: MeshCore texts, DMs, nodes and delivery reports do not reach the Meshtastic app, and a text typed there on a `JC:` channel or to a `(JC)` node is not sent (the app gets a NAK, `NO_INTERFACE`); it does not go out as Meshtastic either. A DM to the node's identity is still acknowledged when the image has the MeshCore app (which keeps it for the app), and not on images without it, so the sender does not see "delivered" for a text nobody can read. `(JC)` nodes already in the node list stay until they age out |
| `JC HYBRID ON` / `OFF` | The hybrid receive word `0x14B4` (default ON, RAM only). Radios without it answer "HybridSync not supported on this radio" |
| `JC STATS` | Airtime and counters: Meshtastic received, bad, sent and channel-busy; MeshCore seen, duplicates, relayed, dropped and busy; airtime of each protocol; channel use and TX use |
| `JC POLICY` | The policy bits in one line: block trace/ping/discovery, trace alert, name |

### Identity and name

| Command | What it does |
|---|---|
| `JC IDENTITY` or `JC ID` | The node's MeshCore identity: the first 4 bytes of the key as its ID, the advert type, the name, and the whole public key. "not loaded yet" until OxiCore was on once |
| `JC NAME` | The name in our adverts, and whether it is the override or the Meshtastic long name |
| `JC NAME <name>` | Override the name (up to 31 bytes). `JC NAME OFF` (or `CLEAR`) goes back to the Meshtastic long name. The MeshCore app's name setting is the same thing |
| `JC PATHSIZE [1-3]` | The path hash width of the frames we send, in bytes (default 3). The MeshCore app's path hash mode sets the same value |

### Adverts

| Command | What it does |
|---|---|
| `JC ADVERT` | Send a flood advert now. `JC ADVERT LOCAL` (or `0`) sends a zero-hop one, direct range only. Answers `flood ADVERT queued`, or why not: OxiCore off, no identity or clock time yet, queue full |
| `JC ADVERT INTERVAL` | The automatic advert intervals |
| `JC ADVERT INTERVAL <local-min> <flood-min>` | Automatic zero-hop and flood adverts, in minutes, 0 to 10080 (a week); 0 is off. Both off by default |
| `JC ADVTYPE [AUTO\|COMPANION\|REPEATER]` | The type our adverts carry. `AUTO` (default) follows the Meshtastic role: ROUTER, ROUTER_LATE and REPEATER advertise as repeaters, every other role as a companion |
| `JC ADVTAG [ON\|OFF]` | Default ON: our adverts say that the node runs OxiCore and which version, in the advert's two FEAT2 bytes (`O`, then the minor version and patch), laid out as ZephCore's tag. Those two bytes come out of the advert's 32 bytes, so the name can be 2 bytes shorter |

Adverts need the clock set; the phone apps and NTP set it. Our adverts
never carry the GPS position: a position goes out only when one is set in
the MeshCore app (`SET_ADVERT_LATLON`), off by default.

### Relay limits

| Command | What it does |
|---|---|
| `JC FLOODMAX` | The flood hop limits |
| `JC FLOODMAX <general> <unscoped> <advert>` | Upstream's `flood_max`, `flood_max_unscoped` and `flood_max_advert`, each 1 to 64 (defaults 64, 64 and 8): a flood that has made more hops than its limit is not relayed |

### Regions

As upstream: only configured regions are repeated. A flood scoped to a
region is relayed only when its region is in the list; with no regions,
none is. Unscoped floods are relayed unless `UNSCOPED OFF`. Regions only
gate relaying; the node's own companion still sees every frame. Details:
[`meshcore-app.md`](meshcore-app.md#regions).

| Command | What it does |
|---|---|
| `JC REGION` or `JC REGION STATUS` | The regions (up to 4, `*` marks the home region) and the unscoped switch |
| `JC REGION ADD <name>` / `DEL <name>` | Add or remove a region |
| `JC REGION HOME <name>` | The home region: our own scoped floods use it. The MeshCore app's default flood scope sets the same |
| `JC REGION UNSCOPED ON` / `OFF` | Relay unscoped floods (default ON) |
| `JC REGION OFF` | Clear every region |

### Discovery, ping and trace

| Command | What it does |
|---|---|
| `JC DISCOVER` | Ask the nodes in direct range who they are. The answers collect in `JC NEIGHBORS` |
| `JC NEIGHBORS` (or `NEIGHBOURS`) | The nodes that answered: ID (first 4 key bytes), type and SNR, numbered from 0 |
| `JC PING <hash\|name>` | A one-hop trace to a node by its key hash (1, 2 or 4 bytes as hex: `a1`, `a1b2`, `a1b2c3d4`) or a contact's name. A leading `1`, `2` or `4` picks the hash size: `JC PING 2 a1b2` |
| `JC PING NEIGHBOR <n> [1\|2\|4]` | Ping neighbour `n` from `JC NEIGHBORS` (4-byte hash by default) |
| `JC TRACE [1\|2\|4] <hashes>` | A trace along a given path: the hashes of each hop as one hex string (up to 63 hops). The size defaults to `PATHSIZE` when that is 1 or 2, else the largest of 4, 2 or 1 that divides the path |

A ping or trace answers `queued (60s)` with its tag at once; the result
follows as a second reply when the trace returns, or after 60 s. One at a
time: a second one answers `trace busy`. 3- and 8-byte hashes are not
originated (they relay fine).

### Privacy

| Command | What it does |
|---|---|
| `JC BLOCK` | The three block bits |
| `JC BLOCK TRACE\|PING\|DISC ON\|OFF` | Do not take part in multi-hop traces, in pings (one-hop traces), or in discovery (`DISCOVERY` works too). Off by default |
| `JC TRACEALERT [ON\|OFF]` | A text to the phone for every trace heard that is not ours (one per trace per 10 s). Off by default |

### Channels

| Command | What it does |
|---|---|
| `JC CHANNELS` | Add `JC:Public`, `JC:#test` and `JC:#bot` to the Meshtastic channel list (free secondary slots), skipping those already there |
| `JC CHANNELS ADD <name> [base64-key]` | Add one: `JC:` is put in front if missing; up to 11 characters with `JC:`; a 16- or 32-byte key. Without a key, a `#name` takes its key from the name (as MeshCore's hashtag channels), any other name the Public key |

With `JC BRIDGE ON`, a Meshtastic channel whose name starts with `JC:`
(and has a 16- or 32-byte key) is bridged both ways: its texts go out as MeshCore group
texts, and MeshCore group texts on it come in to the Meshtastic app. The
MeshCore app's own channel list is separate.

### Contacts

| Command | What it does |
|---|---|
| `JC CONTACTS` | The contacts, one per line (Meshtastic node number, name, the start of the key), paged |

Contacts are learned from adverts or added by the MeshCore app: 32 in
RAM, plus up to 256 on external flash on boards with QSPI flash (X1,
Wio L1, the XIAO nRF52840 boards). With `JC BRIDGE ON`, MeshCore senders
show up in the Meshtastic app as nodes named `name (JC)`; a DM to one goes out as a MeshCore DM, and
their DMs arrive as direct texts. Repeaters show up but cannot be
messaged. Sending needs the node's clock set.

### Remote admin and room server

| Command | What it does |
|---|---|
| `JC ADMIN`, `JC GUEST`, `JC READONLY` | The remote admin passwords and their enable bits: [`oxicore-repeater-admin.md`](oxicore-repeater-admin.md) |
| `JC ROOM …` | The room server: [`oxicore-room-server.md`](oxicore-room-server.md) |

Images without these features answer that they are not built in.

## Differences from C++ Nexus

- Replies start with `OM OXICORE:`, where C++ has `JT JENCORE:`.
- `JC BLOCK TRACE ON` answers `block TRACE ON (saved)` (C++ echoes the
  value twice), and `JC CONTACTS` puts one contact per line.
- Regions as upstream MeshCore: with no regions, scoped floods are not
  relayed (C++ Nexus relayed every flood), and the companion sees frames
  outside our regions.
- Learned contacts are written at most once a day (C++: every 10 minutes).
- The contacts file is version 3 (with the kind, the path and the advert);
  C++ reads only version 1, so back up before going back to C++ Nexus.
- `ADVTAG`, `ADVTYPE` and `BRIDGE` are OxiMesh's own. C++ Nexus always
  bridges; OxiMesh does only with `JC BRIDGE ON`.
