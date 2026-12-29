# Quick start

From a flashed node to the extra protocols. OxiMesh is a Meshtastic node
first: the stock Meshtastic apps work unchanged, and everything else
(OxiCore, the MeshCore apps, OxiRNode, ADS-B, the Nexus console) sits on
top and is off until you turn it on.

- [1. Pick an image](#1-pick-an-image)
- [2. Back up, flash, first boot](#2-back-up-flash-first-boot)
- [3. The Nexus console](#3-the-nexus-console)
- [4. One radio, several protocols](#4-one-radio-several-protocols)
- [5. OxiCore: MeshCore](#5-oxicore-meshcore)
- [6. MeshCore phone apps](#6-meshcore-phone-apps)
- [7. OxiRNode: Reticulum](#7-oxirnode-reticulum)
- [8. ADS-B](#8-ads-b)
- [9. The raw tunnel (JRAW)](#9-the-raw-tunnel-jraw)
- [10. Oxi Backup](#10-oxi-backup)
- [11. Updates](#11-updates)
- [12. When something goes wrong](#12-when-something-goes-wrong)

## 1. Pick an image

Images are named `oximesh-<board>[-<variant>][-spain]-<version>`; a board
with an alias (a product name) has the same images under that name too:

- **ESP32-S3**: `-app.bin` (the app only, for updates) and `-factory.bin`
  (the whole flash, for a first install).
- **nRF52**: `.uf2` (drag and drop) and `.zip` (Adafruit DFU).

**Generic or `-spain`.** A generic image starts as C++ does: region UNSET
(the node neither sends nor listens until you set one), LONG_FAST and the
default channel. A `-spain` image starts on SFNarrow (EU868, 869.618 MHz,
BW 62.5, SF7). These are only first-boot defaults: a node that already has
settings keeps them.

**Variants.** An ESP32-S3 image carries Meshtastic, OxiCore, the MeshCore
phone apps and (on boards with PSRAM) OxiRNode. An nRF52 image is tight on
flash, so every board has three images, each on top of the one before:
plain, `-oxicore` (the MeshCore phone apps over BLE with repeater
management, and logging in to the node as to a repeater) and
`-oxicore-rnode-all` (OxiRNode too). What is in which image: [`feature-support.md`](feature-support.md). Which boards work:
[`hardware-support.md`](hardware-support.md).

## 2. Back up, flash, first boot

> [!WARNING]
> Back up before you switch firmware, in either direction:
> `meshtastic --export-config > backup.yaml` keeps channels, settings and
> the node's keys. A lost private key means a new identity on the mesh.

**What carries over from C++ Meshtastic/Nexus**
([`architecture/storage-migration.md`](architecture/storage-migration.md)):

- **ESP32-S3**, both ways: owner, channels, config, NodeDB and the Nexus
  vault (`/nexus.bin`).
- **nRF52**, one way: the filesystem is converted at the first boot, and
  going back to C++ formats it.
- Not carried over: C++ `/backups/backup.proto` and BLE bonds. Pair your
  phone again once.

**Flashing**

- **nRF52**: double-tap reset and drag the `.uf2` onto the drive that
  appears. The image must match the bootloader's SoftDevice (S140 7 at
  `0x27000`, or 6.1.1 at `0x26000` on RAK and ProMicro boards); the board
  manifests are already set right.
- **ESP32-S3 over USB**: `espflash write-bin --port /dev/ttyUSB0 --baud
  921600 0x10000 firmware-app.bin` keeps settings and vaults.
- **ESP32-S3 over Wi-Fi**: `meshtastic --host <node IP> --ota-update
  <image>-app.bin`, both ways between C++ and OxiMesh (see
  [Updates](#11-updates)).

Then connect the Meshtastic app over USB, BLE or (ESP32-S3) Wi-Fi on TCP
4403, set the region if the image is generic, and it is a Meshtastic node.

**Positions are shared per channel**, as in C++ 2.8: a channel shares
your position only when its position precision is set in the app (channel
settings); a new channel does not. Every position the node sends is cut
to that channel's precision, and a channel anyone can decrypt (the default
key) gets at most 15 bits (cells of about 1.5 km). Your own position still
shows at full precision in your app.

**The clock** comes from the phone app, from `SETTIME`, or on an ESP32-S3
with Wi-Fi from the NTP server in the network config (asked when Wi-Fi
comes up and every 12 hours).

**MQTT** works directly over Wi-Fi (ESP32-S3) or through the phone app's
proxy. TLS is not supported: a config with TLS on is refused, and the app
says why.

## 3. The Nexus console

The Nexus console is C++ Nexus's command line, sent as text messages. The
replies are the same as C++.

| Form | Runs on |
|---|---|
| `/nexus-local <cmd>` | the node your phone is connected to |
| `/nexus <cmd>` | every node that hears it on a Nexus channel |
| `/nexus-device !1a2b3c4d <cmd>` | one node, by ID |
| `/nexus-node SHORT <cmd>`, `/nexus-mac 1a2b <cmd>`, `/nexus-group <grp> <cmd>` | one node by short name or MAC, or a group |

`/jent`, `/jentastic` and `/jt` work as `/nexus`. From the phone only
`/nexus-local` runs on your own node; a plain `/nexus` goes out on the air
for the others.

- **Nexus channels.** A node takes mesh commands on its two Nexus channels,
  named at build time (`Nexus`/`Nexus2` by default), or as DMs when
  allowed. `TRUSTED` adds names.
- **Who may run them.** By default anyone on a Nexus channel. `SECURITY`
  can require a signature from a trusted key (admin keys, `SKEY` keys, or
  the master keys built into the image); DMs and MQTT always need one.
  Commands such as `REBOOT` or `FSFORMAT` only run when sent to one node,
  never from a broadcast.
- **Saving.** Most Nexus settings (OxiCore, OxiRNode, TIER, security) live
  in the vault and change in RAM; `/nexus-local SAVE` writes them to flash.
  Without `SAVE` they are gone after a reboot.

A first look at a node:

| Command | Shows |
|---|---|
| `HELP [topic]` | the commands, by topic |
| `VERSION`, `INFO`, `SYS`, `UPTIME` | firmware, board, system |
| `FAULTS` | subsystem health; a crash shows here after the reset |
| `RAM` | heap, PSRAM, stack |
| `LORA`, `CHASH` | radio settings, channels and their hashes |
| `NODES`, `NEIGHBORS` | the node list, the nodes heard directly |
| `OXIBACKUP` | the backup record ([below](#10-oxi-backup)) |
| `SAVE`, `FREEZE` | write the vault; stop all flash writes |

Every command, against C++: [`nexus-coverage.md`](nexus-coverage.md).

## 4. One radio, several protocols

A node has one LoRa radio, and Meshtastic, MeshCore and Reticulum (RNode)
use different sync words: Meshtastic `0x2B`, MeshCore and RNode `0x12`.
OxiMesh hears them together in two ways:

- **The hybrid sync word (SX1262).** With OxiCore in the image the radio
  listens on `0x14B4`, which hears both `0x2B` and `0x12` frames on the
  same frequency and SF, so all three share the node's frequency and SF.
  The node sorts each frame by its shape: RNode first, then
  MeshCore, then Meshtastic, and sends each protocol with its own
  sync word. `JC HYBRID OFF` goes back to Meshtastic's word alone.
- **TIER (LR2021 only).** The LR2021 listens on up to four spreading
  factors at once (a main detector and three side ones), and each protocol
  can have its own: the `TIER MADRID` preset puts RNode on SF5, Meshtastic
  on SF6/7 and MeshCore on SF8. `TIER STATUS` shows the table, `TIER OFF`
  goes back to one SF, `/nexus-local SAVE` keeps it. Boards with an LR2021:
  Mesh-Tracker X1, ProMicro NiceRF LR2021, CutreTech ESP32-S3 LR2021, XIAO
  ESP32-S3 NiceRF LR2021.

## 5. OxiCore: MeshCore

OxiCore makes the node a MeshCore repeater and client next to
Meshtastic: flood and direct relay, adverts, discovery, trace and ping,
regions, channel texts and DMs, interoperable with MeshCore.
It is in every image and **off by default**.

```text
/nexus-local JC ON              turn it on
/nexus-local JC CHANNELS        add JC:Public, JC:#test and JC:#bot
/nexus-local JC BRIDGE ON       only to see them in the Meshtastic app
/nexus-local JC ADVERT          send an advert now
/nexus-local SAVE               keep it after a reboot
```

- **In the Meshtastic app** (`JC BRIDGE ON`; off by default, as the
  MeshCore app and JRAW are the better ways, see
  [`oxicore.md`](oxicore.md#which-app-to-use)). A Meshtastic channel whose
  name starts with `JC:` (and has a 16- or 32-byte key) is bridged both ways: its texts go
  out as MeshCore group texts and MeshCore texts on it come in.
  `JC CHANNELS ADD <name> [base64-key]` adds one; a `#name` channel takes
  its key from the name, as MeshCore's hashtag channels. MeshCore senders
  show up as nodes named `name (JC)`; a DM to one goes out as a MeshCore
  DM, and their DMs arrive as direct texts. Repeaters show up but cannot be
  messaged. Sending needs the node's clock set (the phone sets it).
- **Useful subcommands.** `JC STATUS`, `JC RELAY ON/OFF`, `JC NAME <name>`,
  `JC ADVTYPE AUTO/COMPANION/REPEATER` (the type in the node's adverts:
  by the Meshtastic role, or forced),
  `JC ADVTAG ON/OFF` (on by default: the adverts say that the node runs
  OxiCore and which version, in two bytes taken from the name),
  `JC ADVERT INTERVAL <local-min> <flood-min>` (automatic adverts, off by
  default), `JC CONTACTS`, `JC DISCOVER`, `JC PING`, `JC TRACE`,
  `JC REGION ...`. `HELP JC` lists them all; every subcommand is in
  [`oxicore.md`](oxicore.md).
- **A repeater that shows up as one.** By default the adverts carry the
  type of the Meshtastic role (ROUTER, ROUTER_LATE and REPEATER advertise
  as repeaters, every other role as a companion). To force it:

  ```text
  /nexus-local JC ADVTYPE REPEATER   adverts say repeater (AUTO: by the role)
  /nexus-local SAVE                  keep it after a reboot
  /nexus-local JC ADVERT             send a flood advert now
  /nexus-local JC ADVERT LOCAL       or a zero-hop one, direct range only
  ```

  `JC ADVERT` answers `flood ADVERT queued`, or says why not (OxiCore off,
  no identity or clock time yet, queue full). With TIER on it goes out on
  the tier that carries MeshCore (SF8 with `TIER MADRID`).
- **Remote admin from the MeshCore app** (images with
  `oxicore-repeater-admin`): off until a password is set, and saved at
  once (no `SAVE` needed):

  ```text
  /nexus-local JC ADMIN PW <password>   1 to 15 characters
  /nexus-local JC ADMIN ON              refused while there is no password
  /nexus-local JC GUEST PW [<password>] empty: anyone may log in as a guest
  /nexus-local JC GUEST ON
  /nexus-local JC READONLY PW <password> read-only logins; on while it is set
  /nexus-local JC ADMIN                 shows all three, never the passwords
  ```

  An admin password gives as much power as a trusted Nexus admin. All
  the details: [`oxicore-repeater-admin.md`](oxicore-repeater-admin.md).

## 6. MeshCore phone apps

MeshCore phone apps (meshcore-open and other meshcore.js clients) can use
the node directly, as a MeshCore companion, next to the Meshtastic
app. This is the preferred way to use OxiCore from a phone (the others:
[`oxicore.md`](oxicore.md#which-app-to-use)). Details:
[`meshcore-app.md`](meshcore-app.md).

1. **An image with it.** Every ESP32-S3 image. On nRF52 only the
   `-oxicore…` images (or a build with `meshcore-app`); a plain nRF
   image does not even show up in the apps.
2. **OxiCore on**: `/nexus-local JC ON` (and `SAVE`). With JC off the app
   gets an error to every command.
3. **Connect:**
   - **BLE**: the node advertises the Nordic UART service next to
     Meshtastic's. The name, the PIN and the bond are the Meshtastic ones.
     A phone that bonded before may need to forget the node and pair again;
     on nRF an `-oxicore…` image also changes the node's BLE address once.
   - **Wi-Fi (ESP32-S3)**: TCP port 5000.

- **One link or two.** On an ESP32-S3 one BLE connection at a time, so the
  Meshtastic app and the MeshCore app cannot both be on BLE (one of them
  can use Wi-Fi). An nRF52 takes two links, one per role.
- **What the app shares with the node.** Contacts are OxiCore's (32, plus
  256 on boards with QSPI flash). Channels are the app's own list (8
  slots, Public first), separate from the `JC:` channels. Changing the
  radio in the app changes the node's LoRa settings (5 s later); with TIER
  on, only the SF, as a choice among the MeshCore tiers.
- **Logins and requests to repeaters and room servers**, telemetry
  requests and path discovery need `mcapp-full`: every ESP32-S3 image and
  the nRF `-oxicore…` images. Private-key import works everywhere.
- **Not there yet**: the app's factory reset and custom variables.

## 7. OxiRNode: Reticulum

OxiRNode makes the node an RNode, the LoRa modem Reticulum uses: `rnsd`,
Sideband and NomadNet drive it as a stock RNode. Details and limits:
[`rnode/README.md`](rnode/README.md).

- **Images**: every ESP32-S3 image of a board with PSRAM (not the Heltec
  V3), and the `-oxicore-rnode-all` image of every nRF52 board.
- **Turn it on**: `/nexus-local JRNODE ON`, then `SAVE`.
  - `BRIDGE` (what `ON` picks): RNode shares the radio with the mesh. The
    host's radio settings are accepted but the node keeps its own, so set
    the host to the node's frequency, bandwidth and SF.
  - `STANDALONE` (`JRNODE MODE STANDALONE`): while a host is connected
    with its radio on, the radio is the host's (its frequency, bandwidth,
    SF, CR and power). Meshtastic and OxiCore pause meanwhile and come back
    when the host leaves.
  - `JRNODE TIER <5-12>`: the RNode tier's SF on LR2021 boards.
  - `JRNODE STATUS`: mode, links, packets, the last RSSI/SNR.
- **Connect a host:**
  - **ESP32-S3**: TCP port 7633. In the RNS config, an `RNodeInterface`
    with `port = tcp://<node IP>`. `JRNODE TCP OFF` closes it.
  - **nRF52**: BLE, the same Nordic UART service as the MeshCore app (the
    first bytes tell them apart), with the Meshtastic PIN. While OxiRNode
    BLE is on the node advertises as `RNode _XXXX`, as RNode clients
    expect; the new name shows after a reboot.
- **Not supported**: `rnodeconf` (configure with `JRNODE`, update as
  OxiMesh), and USB serial (`/dev/ttyACM0`) as the host link.
- **Status**: works on hardware: a Wio with an OxiRNode image in BRIDGE
  passed a full LXMF exchange with an upstream RNode at SF5, both ways
  (2026-12-04). Not yet tried with Columba.

## 8. ADS-B

On an LR2021 board the radio can receive ADS-B, the aircraft position
broadcasts on 1090 MHz. The chip checks each frame; the node sends whole
Mode S frames to the phone over the raw tunnel. It is in the release
images of the four LR2021 boards, and works on the ProMicro NiceRF LR2021,
the Mesh-Tracker X1 and the CutreTech ESP32-S3 LR2021 (Jenny, 2026-12-11).

```text
/nexus-local FEATURES RAW_TUNNEL ON     let frames reach the phone
/nexus-local SETADSB ON                 switch the radio to ADS-B
/nexus-local SETADSB                    status: frames, bad frames, tunnel
/nexus-local SETADSB OFF                back to the mesh
```

- **The mesh stops** while ADS-B is on: nothing is heard or sent on LoRa.
  `SETADSB OFF` brings the old link back unchanged.
- **Local only, RAM only.** `SETADSB` only runs from your own phone or USB
  (over the mesh you could never turn it off again), applies 5 s after the
  reply, and is gone after a reboot.
- **The frames** go to the phone as JRAW type 3 packets, batches of up to
  14 frames with time and RSSI. The stock Meshtastic app ignores them; an
  app has to decode them.
- **Antenna**: 1090 MHz is far from the LoRa band, so a LoRa antenna is
  not tuned for it.

## 9. The raw tunnel (JRAW)

The raw tunnel carries non-Meshtastic frames to and from the Meshtastic
phone link, inside packets the stock app ignores: MeshCore frames (type 1),
Reticulum packets while OxiRNode runs (type 2) and ADS-B batches (type 3,
node to phone). Frames the phone sends back go out on the air as MeshCore
or RNode. It is for custom apps, and off by default:
`/nexus-local FEATURES RAW_TUNNEL ON`, then `SAVE`. Jentastic (the
nexus-android app) uses it for its MeshCore tab: raw packets, MeshCore
contacts, trace, repeater admin and a MeshCore companion of its own (see
[`oxicore.md`](oxicore.md#which-app-to-use)).

## 10. Oxi Backup

The Oxi Backup is one 4 KiB record in its own flash page, outside the
filesystem, that brings a node back after its settings are lost.

- **What it keeps**: the identity (node number, public and private key, up
  to 3 admin keys), the owner (names, licensed, role), the LoRa settings,
  security bits, the 8 channels, BLE bonds (up to 6 on ESP32-S3) and the
  Nexus and Oxi vaults. Not the module settings.
- **When it is written**: only on `/nexus-local OXIBACKUP NOW`, never on its
  own, and only when something changed. Not while `FREEZE` is on. Write it
  once the node is set up, and again after big changes.
- **When it is read back**:
  - on its own at boot, when storage is unreadable or the settings file is
    missing or corrupt (a fresh filesystem, `FSFORMAT`). Each settings file
    is repaired on its own: a broken channels file takes only the channels;
  - on `OXIBACKUP RESTORE`, which asks first, and then `OXIBACKUP RESTORE
    CONFIRM` (restores and reboots).
  If the filesystem does not mount at all, the node runs from the backup
  in RAM.
- **`OXIBACKUP`** alone shows the record: sequence, size, the node ID and
  whether the key pair matches, channels, bonds and vault sizes. Red lines
  flag anything left out.
- **Where**: on nRF52 the page at `0xEC000`; on ESP32-S3 the first sector
  of the `coredump` partition. C++ never writes there, so the backup
  survives flashing C++ and back, but not `esptool erase_flash`.

It does not replace `meshtastic --export-config`, which keeps a copy off
the node. C++ Nexus has no such page; Nexus `BSAVE`/`BLOAD` (a backup file
inside the filesystem, as the phone app's backup) work as well.

## 11. Updates

- **nRF52**: as a first install, drag the `.uf2` in. `meshtastic
  --enter-dfu` should start the bootloader drive without the button
  (not yet tried on hardware).
- **nRF52 over Bluetooth** (not yet tried on hardware): send `/nexus-local
  BLEOTA`, disconnect the phone app, and after 20 s open nRF Connect. The
  bootloader advertises under its own name (`AdaDFU` or the board maker's);
  connect to it and send the `.zip`. OxiMesh itself has no DFU service, so
  nRF Connect cannot start the update on its own.
  - Without an upload the bootloader starts the old firmware again after 6
    minutes (the time in the current Adafruit bootloader); a reset does so
    at once.
  - During that time anyone in Bluetooth range can send an image: the
    bootloader asks for no PIN and checks no signature.
  - The old firmware is erased when the upload starts. If the upload breaks
    off, try again from the bootloader; have a USB cable within reach.
- **ESP32-S3 over Wi-Fi**: `meshtastic --host <node IP> --ota-update
  <image>-app.bin`. The node reboots into the loader and takes the image.
  - **A/B updates**: `/nexus-local OTAMODE AB` makes OxiMesh take the
    upload itself into the other slot while it keeps meshing. The new
    firmware marks itself good after 60 s with the radio running and
    storage mounted; if it never gets there the next reset goes back to the
    old one. `ROLLBACK` switches by hand.
- **Before an OTA**, `RAM` and the build's stack check (`cargo xtask
  stack`) are worth a look: a node far away needs a trip if the new image
  does not boot.

## 12. When something goes wrong

- **`FAULTS`** first: every subsystem's state. A radio, storage or sensor
  failure is reported there and does not take BLE, USB or the phone API
  down.
- **After a crash** the node resets and says why. ESP32-S3: `FAULTS` shows
  the panic (for example `Boot: DEGRADED panic alloc.rs:573: memory
  allocation of 2944 bytes failed`). nRF52: the reset reason, the panic
  message or the program counter of a fault or hang go to the phone app's
  debug log when a phone connects (`boot: reset=... HardFault pc=0x...`).
  A stack overflow faults at the stack guard and resets instead of
  corrupting memory.
- **Safe mode (nRF52)**: after three abnormal resets in a row the next boot
  skips the radio and `FAULTS` says so; BLE, USB and the phone API stay up,
  so a node that dies at every boot can still report and be updated.
- **Lost settings**: the Oxi Backup restores at boot on its own; else
  `OXIBACKUP RESTORE`, or your exported YAML.
