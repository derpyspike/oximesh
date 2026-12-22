# OxiCore room server: a MeshCore room on an OxiMesh node

An OxiMesh node can host a MeshCore room: people join it from the MeshCore
app with the room password, post texts, and the room pushes every post to
the other members, as an upstream room server does.

The room has **an identity of its own** (its own key) next to the node's.
So one node is all three at once: a companion (the MeshCore app on it), a
repeater, and a room server. The room shows up in the app as a separate
contact.

Not in C++ Nexus. Designed with Jenny on 2026-12-13; it follows upstream
`examples/simple_room_server/MyMesh.cpp` (MeshCore `75b04ef`, 2026-11-14).

**Status: built and tested on the host only. Not yet tried against a real
MeshCore app or on hardware.**

## Build

Feature `oxicore-room-server` (it brings `oxicore-repeater-admin`).
`COMPILATION` lists it as `ROOMSERVER`. It is in the release image of
every ESP32-S3 board with PSRAM, and nowhere else: the members, the posts
and the room's buffers live in PSRAM (about 35 KB of it). A board without
PSRAM answers `JC ROOM ON` with "the room needs a board with PSRAM".

## Switching it on

The room is off until you switch it on, and it has no default passwords.
From Nexus:

| Command | What it does |
|---|---|
| `JC ROOM` | Shows whether it is on, its name, the start of its key, whether each password is set, and how many members and posts it has. Never shows a password. |
| `JC ROOM PW <password>` | The room password (1 to 15 characters): who logs in with it may read and write. `JC ROOM PW` alone clears it. |
| `JC ROOM OPEN ON` / `OFF` | An open room lets anyone in, whatever password they send. |
| `JC ROOM ON` / `OFF` | Refused until there is a room password or the room is open. The first `ON` makes the room's key. |
| `JC ROOM NAME <name>` | The name in its ADVERTs (up to 31 bytes; 29 are sent unless `JC ADVTAG OFF`). Default: `<node name> Room`. |
| `JC ROOM ADMIN PW [<password>]` | The admin password; without one there are no admin logins. |
| `JC ROOM POST <text>` | A post by the room itself. |
| `JC ROOM ADVERT [LOCAL]` | Sends the room's ADVERT now (a flood, or zero-hop with `LOCAL`). |
| `JC ROOM RESET` | Removes every member and every post. |

- OxiCore itself must be on (`JC ON`).
- Clearing the room password of a room that is not open switches it off.
- Changing the room password (`JC ROOM PW`) or `JC ROOM OPEN` removes
  every member except the admins: they log in again with the new password.
  The posts stay. `JC ROOM RESET` removes everybody and every post.

## What it does

As upstream:

- **Login** with the room password, the admin password, or anything when
  the room is open. A member who is already in the list can come back with
  an empty password.
- **Posts**: a member's text is stored with its author and our time, and
  ACKed. A retry is ACKed again and not stored twice. Upstream's replay
  guard applies: a frame with an older timestamp than the member's last
  one is dropped, so the app's clock must not be behind the node's.
  Text that is not clean UTF-8 is dropped too (upstream v1.19).
- **Pushes**: the members get the posts they have not seen, in turn, one at
  a time; the next one goes out when the ACK of the last came back. After
  three missed ACKs a member gets nothing until they are heard again (a
  login, a keep-alive, a post). A member's own posts are not sent back.
- **Requests**: keep-alive (answered with the number of posts to come),
  status (upstream's `ServerStats`, from OxiCore's counters), telemetry
  (battery voltage), and the access list for admins.
- **ADVERTs** as a room server, signed with the room's key.

The limits:

| | OxiMesh | Upstream |
|---|---|---|
| Posts kept | 64 | 32 |
| Members | 32 | 32 |
| Post length | 151 bytes | 151 bytes |

When the list is full, a new login takes the place of the least active
member who is not an admin.

## Different from upstream on purpose

- **Its own identity next to the node's.** The room's key is made so that
  its first byte differs from the node's own (MeshCore addresses a
  datagram by that byte).
- **The node's own app needs no radio.** What the MeshCore app on the node
  sends its own room (and what the room answers) is handed over inside the
  node on the next tick; none of it is transmitted. The room's ADVERTs
  reach the node's own app the same way, and go on air too.
- **Members and posts survive a reboot.** Upstream keeps only its admins,
  and no posts. Everyone keeps their place in the posts; after a reboot a
  member gets pushes again once they are heard.
- **No command line.** An admin login to the room gets no CLI; the node's
  command line is repeater admin's, on the node's own identity
  ([`oxicore-repeater-admin.md`](oxicore-repeater-admin.md)). A room admin
  is a member who cannot be pushed out of a full list and who can read the
  access list.
- **No default passwords** (upstream ships `password` and `hello`), and no
  read-only guests: a wrong password gets no answer. After 4 wrong
  passwords in 3 minutes, every login is ignored, a right one too, until
  those 3 minutes are over (as for repeater admin).
- **ADVERT schedule**: the room uses the node's own intervals (`JC`
  advert settings), half a minute after the node's. No position in them.
- **A new post waits 6 s** before it is pushed, measured on our uptime,
  not on the clock: it works on a node that has no time yet.

## Storage

Two files, both the room's own (`/nexus.bin` and `/jencore.bin` are not
touched):

| File | What | Written |
|---|---|---|
| `/prefs/oxicore_room.bin` | The key's seed, the name, the passwords, on/open (101 bytes) | At once on every `JC ROOM` change |
| `/prefs/oxicore_room_data.bin` | Members (with their place in the posts and their path) and posts (up to about 16.5 KB) | At most once an hour while something changed, and before a graceful reboot |

A crash or a power cut loses at most the last hour of posts and logins.
Whoever has the first file has the room's key: it is not shown by any
command.

## Not there

- A command line through the room, and upstream's `setperm`.
- Read-only guests.
- Bridging to Meshtastic: room posts are for MeshCore apps only.
- nRF52 boards and the Heltec V3 (no PSRAM).
