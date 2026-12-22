# OxiCore repeater admin: logging in to an OxiMesh node

People can log in to an OxiMesh node from the MeshCore app (or
`meshcore-cli`) the way they log in to an upstream MeshCore or ZephCore
repeater: with an admin, a read-only or a guest password. Guests and
read-only clients see its status, telemetry and neighbours; admins also get the access list and a command
line.

This is the node being administered. The other direction (the MeshCore
app on an OxiMesh node managing *other* repeaters and room servers,
feature `mcapp-full`) is in [`meshcore-app.md`](meshcore-app.md).
A room hosted on the node is [`oxicore-room-server.md`](oxicore-room-server.md).
Meshtastic's own remote admin (the admin key) is something else again:
[`hardware-bringup.md`](hardware-bringup.md).

Not in C++ Nexus. Designed with Jenny on 2026-12-12; it follows upstream
`examples/simple_repeater/MyMesh.cpp`, `ClientACL` and `CommonCLI`
(MeshCore `75b04ef`, 2026-11-14; ZephCore `da3513a` uses the same
protocol). The read-only password and the hardening listed under
[Clients](#clients) follow MeshCore v1.19.0.

**Status: built and tested on the host only. Not yet tried against a real
MeshCore app or on hardware.**

## Build

Feature `oxicore-repeater-admin` (it needs `persona-oxicore`).
`COMPILATION` lists it as `REPEATERADMIN`. It is in:

- every ESP32-S3 release image;
- the plain images of the ProMicro boards (the usual repeater boards);
- the `-oxicore` and `-oxicore-rnode-all` images of every nRF52 board.

It costs about 17 KB of nRF flash. What each image has left:
[`feature-support.md`](feature-support.md).

## Switching it on

All passwords are off until you set them. From Nexus:

| Command | What it does |
|---|---|
| `JC ADMIN`, `JC GUEST` or `JC READONLY` | Shows the enable bits, whether each password is set, and how many clients are logged in. Never shows a password. |
| `JC ADMIN PW <password>` | Sets the admin password (1 to 15 characters). `JC ADMIN PW` alone clears it and switches admin off. |
| `JC ADMIN ON` / `OFF` | The admin enable bit. `ON` is refused while there is no password. |
| `JC GUEST PW [<password>]` | Sets the guest password. Empty means anyone can log in as a guest (upstream's default), once `GUEST` is `ON`. |
| `JC GUEST ON` / `OFF` | The guest enable bit. |
| `JC READONLY PW [<password>]` | Sets the read-only password (upstream's `ro.password`). It has no enable bit: read-only logins work while it is set, and `JC READONLY PW` alone switches them off. |

The passwords that are set must all differ; a change that makes two the
same is refused.

- Each change is saved at once to `/prefs/jencore_admin.bin` (its own
  file: `/jencore.bin` stays as C++ reads it, and `/nexus.bin` is not
  touched) and logs every client out.
- A file with a read-only password is a new version: OxiMesh 0.2.1 and
  older do not read it and start with every login off. Without one the
  file is the same as before.
- Logins are answered whenever a bit is on, whatever the node's role. The
  MeshCore app shows the login only for a node that advertises as a
  repeater (role `ROUTER`, `ROUTER_LATE` or `REPEATER`).
- OxiCore itself must be on (`JC ON`).

## What clients get

| | Guest, read-only | Admin |
|---|---|---|
| Status (upstream's 56-byte `RepeaterStats`) | yes | yes |
| Telemetry: battery voltage (Cayenne LPP) | yes | yes |
| Neighbours | yes | yes |
| Owner info: firmware version (`OxiMesh <commit>`, or the version number on a release) and name | yes | yes |
| Access list | no | yes |
| Command line | no | yes |

Read-only gets the same as guest here: upstream's difference is the
sensor telemetry, and this node sends its battery only. It is a second
password with its own entry in the access list, so guest logins can stay
off.

Before a login, three anonymous requests are answered as upstream (only
when sent direct, at most four every three minutes): the region names, the
node's name, and the clock with the "repeater is off" bit.

- The status counters are OxiCore's: the MeshCore side of the node, not
  its Meshtastic traffic.
- The neighbours are the nodes that answered `JC DISCOVER` (or the command
  line's `discover.neighbors`), with the SNR they heard us at. Upstream
  lists repeaters whose zero-hop ADVERT it heard.

## Clients

- Up to 8 clients (upstream: 32). When the list is full, a new login takes
  the place of the least active guest or read-only login. An admin login
  or `setperm` can also take the place of a client added with `setperm`;
  an admin is never pushed out.
- Somebody who is an admin, or has a role from `setperm`, keeps it when
  they log in with the guest or read-only password.
- The list lives in RAM (PSRAM where the board has it). Nothing is written
  to flash on a login. After a reboot clients log in again; the MeshCore
  app remembers the password.
- A client's requests stop being answered as soon as its role is switched
  off.
- Replay protection is upstream's: a client's timestamp must be newer than
  its last one. Requests and command lines are counted separately.
- A command line must be clean UTF-8 text; a garbled one does not run.
- The node remembers the last 16 texts it sent (its replies, and command
  lines its own app sent to other nodes) and ignores them when they come
  back: both directions share one key, so anybody could send one back as
  a command.
- **Wrong passwords** (not upstream): after 4 in 3 minutes, every login is
  ignored, a right one too, until those 3 minutes are over. One limit for
  the whole node, since a sender can use a new key for every try; the log
  says when it starts.

## The command line

An admin's line is run on the radio loop's next tick. The reply comes back
as CLI data, in up to four messages of 160 bytes. An optional `xx|` prefix
is reflected, as upstream.

Upstream's repeater commands come first:

| Command | Notes |
|---|---|
| `ver`, `board`, `clock`, `neighbors` | |
| `clock sync`, `time <epoch>` | The clock only goes forward. |
| `advert`, `advert.zerohop`, `discover.neighbors` | |
| `reboot` | In 5 s, so the reply can go out first. |
| `clear stats` | OxiCore's counters. |
| `password <new>` | The admin password. Saved; clients stay logged in. |
| `setperm <key-hex> <permissions>` | In RAM: lasts until the next boot. |
| `get name`, `repeat`, `flood.max`, `flood.max.unscoped`, `flood.max.advert`, `advert.interval`, `flood.advert.interval`, `path.hash.mode`, `guest.password`, `ro.password`, `public.key`, `role`, `radio`, `freq`, `tx` | |
| `set guest.password <password>`, `set ro.password <password>` | Saved. An empty one clears it. |
| `set repeat on\|off`, `set flood.max <n>`, `set flood.max.unscoped <n>`, `set flood.max.advert <n>`, `set advert.interval <minutes>`, `set flood.advert.interval <hours>`, `set path.hash.mode <0-2>` | These live in the Nexus vault: the change holds until the next boot, and the reply says so. The line `SAVE` (the Nexus command) keeps it. |
| `set radio <MHz>,<kHz>,<sf>,<cr>` | Without TIER: the node's LoRa config changes 5 s later and is saved. With TIER: refused. |
| `set tx <dBm>` | Without TIER: saved. With TIER: refused. |
| `tempradio <MHz>,<kHz>,<sf>,<cr>,<minutes>` | Without TIER: the radio settings for that long (up to a day, not saved), then the ones before come back and are saved again. `set radio` and `set tx` are refused meanwhile. With TIER: refused. |

Any other line is run as a **Nexus command**, as the serial console runs
it (`JC STATUS`, `LRS`, `SAVE`, ...). `nexus <command>` goes to Nexus
directly, for a Nexus command with the same name as an upstream one.
A line Nexus does not know either answers `Unknown command`.

**An admin password therefore gives the same power as a trusted Nexus
key**, without a signature. Nexus commands do what they always do, with or
without TIER.

Not there (they answer `Unknown command`): `set name`, `set lat`/`lon`,
`set owner.info`, upstream's `region` commands (use `JC REGION`),
`neighbor.remove`, `start ota`, `set prv.key`, `erase`, `poweroff`, the
GPS, sensor, bridge, log and power-saving commands.

Different from upstream on purpose:

- A plain text from a logged-in admin is a chat message for the node, not
  a command (upstream's legacy CLI takes plain texts). The MeshCore app
  and `meshcore-cli` send command lines as CLI data.
- A login with an empty password by a client already in the list also has
  to carry a newer timestamp (upstream does not check it there).
