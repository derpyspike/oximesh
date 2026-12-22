# OTA plan: signed updates over Wi-Fi and over the radio

Status (2026-12-13): **steps 1 to 3 of "Order of work" are built and ran on
a Heltec V3 and a Heltec V4**, behind the feature `radio-ota`, which no
release image has. See "What is built" at the end. Decisions marked "Jenny"
are hers of 2026-12-13. She also agreed that day ("sounds fine so far") to:
private port 290, the build number being the commit time, another board's
image being carried only when it comes over USB, and serving radio
neighbours only after `OXIOTA OFFER`.

## Goal

Update an ESP32-S3 node without touching it:

- over Wi-Fi as today (loader or A/B), unchanged for the stock CLI;
- over the radio (LoRa, FSK, FLRC), from a neighbour, hop by hop across the
  mesh;
- into the app slot the node is not running from, with a fallback when the
  new image does not come up;
- with every block checked, and the update itself signed.

The protocol is written so that C++ Nexus can implement it too.

## Starting point

- **A/B updates exist** (`OTAMODE AB`, see `hardware-bringup.md`): the upload
  goes into the other app slot, boots as "new", confirms itself after 60 s
  of healthy running, and the rollback-enabled bootloader boots the previous
  slot if it never confirms. `ROLLBACK` switches by hand.
- **Space:** `app0` and `app1` are 0x330000 bytes (3.26 MB) each; the release
  images are 2.2 to 2.3 MB.
- **Signatures:** XEdDSA over Curve25519 keys is in OxiMesh and in C++ Nexus
  for signed commands.
- **nRF52:** one image fits in its 1 MB. Out of scope (Jenny); it would need
  staging on external flash and a bootloader that copies.

## Decisions

| # | Decision | By |
|---|---|---|
| 1 | A radio update is accepted when its manifest is signed by any key the node already trusts: an admin key, a secondary key (`SKEY`) or a compiled-in master key. No separate update key. | Jenny |
| 2 | Wi-Fi uploads stay as they are, without a signature. A signature is required for every update that arrives over LoRa, FSK or FLRC. | Jenny |
| 3 | nRF52 is not part of this plan. | Jenny |
| 4 | Fast transfers may use the EU868 sub-bands with 10% duty cycle and 2.4 GHz LoRa at 2482 MHz (as `MADRID24`). FLRC on 868 MHz is an option. | Jenny |
| 5 | Multi-hop is wanted. | Jenny |
| 6 | Country-specific bands are not built in. The operator enters a manual fast setting: modem (LoRa, GFSK or FLRC), frequency, bitrate and its parameters, TX power and duty cycle. | Jenny |
| 7 | FLRC bursts for updates need not stay compatible with the SX1280: they may use frames bigger than its 127 bytes, so a chunk goes out in one frame. | Jenny |

## Design

### Manifest

One frame, about 150 bytes:

| Field | Purpose |
|---|---|
| format version | so the format can change |
| board name | a node refuses an image for another board |
| firmware version and build number | the build number only goes up |
| flags | "downgrade allowed" is the only one planned |
| image size, SHA-256 of the image | the whole image is checked before it boots |
| block size (4 KiB), hash of the block table | every block is checked before it is written |
| signer key (first bytes) and XEdDSA signature | over all fields above |

A node refuses a manifest with a bad signature, an unknown signer, another
board's name, or a build number that is not higher than its own (unless the
signed flag allows the downgrade).

### Block table and blocks

- The block table has one hash per 4 KiB block (about 560 blocks for 2.3 MB;
  16-byte hashes make it 9 KB). It is fetched first and checked against the
  manifest. On a board without PSRAM it is kept in one LittleFS file.
- The receiver asks for a range of blocks; the sender streams them in frames
  of about 200 bytes; the receiver answers with a bitmap of the frames it
  misses (selective repeat). XModem's stop-and-wait loses too much time on
  radio turnarounds.
- A block counts only after its hash matches. A stranger who injects
  frames cannot spoil a transfer.
- Resume needs no extra flash writes: after a reboot the node hashes the
  slot against the table and asks for what is missing.

### Transports

- **Wi-Fi (TCP), serial, BLE:** the block protocol over a stream. TCP 3232
  with the loader's protocol stays for `meshtastic --ota-update`.
- **Radio:** control messages (offer, manifest, requests, bitmaps, result)
  on a private port on the mesh channel, between neighbours only. For the
  blocks both ends agree on a fast modem setting from the list below, leave
  the mesh channel for short bursts and come back, so the node keeps meshing
  and the duty cycle is kept.
- **Multi-hop:** a node that holds a verified image offers it to its own
  neighbours. The update spreads hop by hop; blocks are never routed through
  the mesh.

### Fast modem settings

Built-in candidates, to be fixed per chip in the spec, plus one manual
setting the operator enters (decision 6). Both ends need the same manual
setting; the offer names which setting a transfer uses, and a node that does
not have it answers on the mesh modem instead.

| Setting | Chips | Note |
|---|---|---|
| LoRa SF5, 250 kHz, EU868 10% sub-band | SX1262, LR2021 | |
| GFSK, about 100 kbps, EU868 10% sub-band | SX1262, LR2021 | |
| FLRC on 868 MHz | LR2021 | the narrowest setting is 260 kbps in 307 kHz (datasheet 18.4.1), wider than the 250 kHz of 869.4 to 869.65 MHz. It goes in 865 to 868 MHz at 1 % duty cycle, where one transmission may use the whole band, so up to 2600 kbps in 2666 kHz (the chip does that below 1 GHz: datasheet table 3-12, measured there at 915 MHz), or in a country-specific band through the manual setting (Jenny, 2026-12-13). Not tried on a board |
| Manual: modem, frequency, bitrate and parameters, TX power, duty cycle | what the chip can do | for country-specific bands; the limits are the operator's to enter |
| LoRa or FLRC at 2482 MHz | LR2021 with a 2.4 GHz antenna | no duty cycle limit |

### Install and fallback

- After the last block: SHA-256 of the whole image, then the existing A/B
  boot with the 60 s health check.
- New: the node reports "installed", "rolled back" or "refused" with the
  reason to the node that served it.
- New: a boot counter, so an image that crashes after it confirmed itself
  does not loop for good.

### C++ Nexus

A protocol spec with test vectors (manifest bytes, signature, block table)
comes first. On C++ the install maps onto the IDF OTA calls and the same
partition table; A/B there means giving up the loader in `app1`, as in
OxiMesh.

## Transfer times

Calculated, not measured: 2.3 MB plus 15% protocol overhead is 21 Mbit.

| Modem | Rate | Airtime | At 10% duty cycle |
|---|---|---|---|
| LongFast | 1.07 kbps | 5.5 h | 55 h |
| SF6, 62.5 kHz | 4.69 kbps | 75 min | 12.5 h |
| LoRa SF5, 250 kHz | 31 kbps | 11 min | 1.9 h |
| GFSK, 100 kbps | 100 kbps | 3.5 min | 35 min |
| FLRC 1.3 Mbps at 2.4 GHz | 1.3 Mbps | 16 s | no limit |

Compression would shorten this; how much is not measured.

## Order of work

1. Protocol spec with test vectors; host tool that signs a manifest.
2. Block protocol over TCP and serial with resume, into the existing A/B
   install.
3. Radio between two neighbours on the mesh modem, with signature check.
4. Fast modem bursts: LoRa, then GFSK, then FLRC and 2.4 GHz on LR2021.
5. Multi-hop spreading, result reports, boot counter.
6. C++ Nexus port.

## Open points

- How big an FLRC frame the bursts use. The LR2021 takes 6 to 511 bytes
  (Semtech datasheet rev. 2.2, 18.4.2 `SetFlrcPacketParams`); above 256
  bytes the driver has to feed and drain the FIFO during the packet (FIFOs
  are 256 bytes by default). The mesh's FLRC frames went from the
  SX1280's 127 bytes to 255 and then to 511 on 2026-12-19, with FIFO
  streaming in the LR2021 driver: every packet goes whole, so a chunk of
  up to 510 bytes fits one frame.
- The command for the manual fast setting, and where it is stored.
- Whether a node may refuse to serve updates (airtime of a relay is its
  owner's).
- Burst length and how long a node may be away from the mesh channel.
- Compression or delta updates.

### Long transfers (noted 2026-12-13, not critical for now: Jenny)

A transfer that runs into the duty cycle pauses and goes on by itself: the
sender drops what it may not send, the receiver asks again (every ten
minutes after ten tries without a chunk), and nothing stored is fetched
twice. Three things stop a transfer of many hours from finishing
unattended:

- **The serving window ends after 12 hours** and nothing extends it; the
  sender then stays silent. It should stay open while requests keep coming.
- **Updates use the node's whole airtime budget**, so at the limit its own
  mesh packets wait too. Updates should get a share of it.
- **A reboot of either node stops the transfer.** The slot keeps what it
  has, but the receiver forgets it was receiving and the sender forgets its
  window; a new `OXIOTA OFFER` goes on from there. A node with a
  half-received update should ask its neighbours again after a boot.

Not run on hardware: a transfer through a duty cycle pause, and a node
database save in the middle of a reception.

## What is built

Formats and rules are in `ota-protocol.md`. Code: `crates/oximesh-ota`
(protocol, no radio or flash in it), `crates/oximesh-node/src/ota_update.rs`
(the node's task), `scripts/ota-host.py` (host tool), the `ota-sign` example
(signing on the host), the `OXIOTA` command.

| Step | State |
|---|---|
| 1 Spec, host tool, signing | built |
| 2 Block protocol over the phone API with resume, A/B install | built; over serial and TCP, not BLE |
| 3 Radio between two neighbours, signature check | built, on the mesh modem only |
| 4 Fast modem bursts | not started |
| 5 Multi-hop spreading, result reports, boot counter | a node can serve what it installed or carries (`OXIOTA OFFER`); nothing spreads by itself; no boot counter |
| 6 C++ Nexus | not started |

### On hardware, 2026-12-13

Heltec V3 (no PSRAM, UART bridge at 115200 baud) and Heltec V4 (PSRAM,
native USB) on a desk, EU868, 869.618 MHz, SF6, 62.5 kHz. The last column
is the build the test ran on; the final build of the day is `3a74c3b`.

| Test | Result | Build |
|---|---|---|
| Host tool to V4 over USB, V4's own image | 2,324,368 bytes in 67 s; booted the other slot, passed the 60 s health check, 132 nodes kept | `3a74c3b` |
| Host tool to V3 over USB, V3's own image | 2,255,040 bytes in 374 s; booted the other slot, no fault | `3a74c3b` |
| Fallback: a V4 image that panics 20 s after boot | installed and booted, panicked, and the bootloader went back to the old slot; the panic is in `FAULTS` | `af1048a` |
| Resume: transfer to the V4 cut after 28 s, V4 rebooted | the next run went on from block 175 and installed | `af1048a` |
| `ROLLBACK` on the V4 after an install | booted the other slot | `af1048a` |
| Host tool to V4, a signed V3 image (carried, not booted) | 63 s | `3a74c3b` |
| V4 to V3 over LoRa, offer without a trusted signature | refused by the V3, nothing written | `6882a89` |
| V4 to V3 over LoRa, offer with an older build number | refused by the V3 | `6882a89` |
| V4 to V3 over LoRa, signed, 32 blocks erased in the V3's slot | 519 blocks skipped as held, 32 fetched in about 8.5 minutes (TX utilisation of the V4 went to 8.5 %), installed and booted, the V4 got the "installed" report | `afe3ffa` |
| The same with 4 blocks | installed and booted, no fault | `3a74c3b` |
| V3: config saved right after `OXIOTA` woke the engine, twice | no fault, no reboot (it panicked before `efefe2f`) | `3a74c3b` |

Not tested: a whole image over the radio, a save in the middle of a
reception (the engine steps aside for it; only the idle case was run), the
fallback after a radio install, BLE, more than two nodes, a transfer over
Wi-Fi (TCP).

### What the tests showed

- **Airtime decides on the mesh modem.** At SF6 62.5 kHz a chunk takes about
  0.7 s with its gap: four blocks a minute. EU_868 allows 10 % of an hour
  (360 s of airtime, about 35 blocks); a whole 2.25 MB image this way takes
  about 16 hours. The fast modem bursts are needed before this is useful
  beyond small differences between builds. (OxiMesh wrongly stopped clients
  at 2.5 % on EU_868 until `18efcb2`; that is EU_866's rule. Jenny caught
  it in the first radio test.)
- **Blocks the slot already holds do not travel.** That made the radio
  tests possible and shortens every repeated load.
- **The Heltec V3 has little heap.** A save needs about 20 KB of it. The
  first version kept a 4 KiB block and the engine there and the V3 panicked
  at the install reboot and at a config save. Now no block is in RAM, the
  engine (3.9 KB) lives only while there is something to do, leaves before
  the install reboot, and steps aside for every save. The V4 never showed a
  fault.
- **USB speed was the Python library's**, not the node's: its send queue
  and a 0.1 s sleep per write. Past them the V4 takes 35 KB/s; the V3 is
  held to about 6 KB/s by its 115200 baud bridge.
- **An erase must not meet data on a serial line.** Erasing a sector when
  its first chunk arrived lost the next chunk on the V3.
- **A trusted key set with `SKEY` is in RAM until `SAVE`:** after a reboot
  the node refuses the signature again.
