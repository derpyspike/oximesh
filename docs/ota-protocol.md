# OTA protocol, format 1

The wire and flash formats of the update system planned in `ota-plan.md`,
as implemented in `crates/oximesh-ota`. Written so another firmware (C++
Nexus) can implement the same. All numbers are little-endian.

## Terms

- **Image**: the app image as the bootloader boots it (`firmware-app.bin`).
- **Block**: 4096 bytes of a stream; the last block of a stream is shorter.
- **Chunk**: at most 200 bytes of a block; one chunk per message. A full
  block has 21 chunks (20 of 200 bytes, one of 96).
- **Stream 0** is the image. **Stream 1** is the block table: for every
  image block, the first 16 bytes of its SHA-256, in order.

## Manifest (192 bytes)

| Offset | Length | Field |
|---|---|---|
| 0 | 4 | magic `OXOT` |
| 4 | 1 | format, 1 |
| 5 | 1 | flags: bit 0 "may replace a newer build"; other bits 0 |
| 6 | 2 | reserved, 0 |
| 8 | 4 | build number |
| 12 | 4 | image size in bytes, not 0 |
| 16 | 32 | SHA-256 of the image |
| 48 | 32 | SHA-256 of the block table |
| 80 | 24 | board name, zero padded |
| 104 | 24 | firmware version text, zero padded |
| 128 | 64 | XEdDSA signature over bytes 0..128; all zero when unsigned |

- The signature is Meshtastic's XEdDSA (as on signed packets), made with a
  Curve25519 private key and checked against its public key.
- The **update id** is the first 4 bytes of the SHA-256 of all 192 bytes.
- A manifest with another magic or format, a set reserved bit or byte, or
  image size 0 is not a manifest.

A node installs an update only when the board name is its own and the build
number is higher than the one it runs, or flag bit 0 is set. An update that
arrives over the radio also needs a signature from a key the node trusts
(admin keys, `SKEY` slots, compiled-in master keys).

## Messages

One message per frame, first byte the type.

| Type | Name | After the type byte |
|---|---|---|
| 1 | OFFER | id (4), manifest (192) |
| 2 | GET | id (4), stream (1), block (2), chunk bitmap (4) |
| 3 | DATA | id (4), stream (1), block (2), chunk (1), 1 to 200 bytes |
| 4 | RESULT | id (4), code (1) |
| 5 | QUERY | nothing |

- **OFFER**: "I can serve this update." The id has to be the manifest's.
- **GET**: bit *n* of the bitmap asks for chunk *n* of the block.
- **DATA**: chunk *n* holds bytes *200n* to *200n + 199* of the block, fewer
  at the block's end.
- **RESULT**: what became of the update on the sender:

  | Code | Meaning |
  |---|---|
  | 0 | installed: the node reboots into it |
  | 1 | held: stored without booting (another board's image), or the node had it already |
  | 2 | failed: flash error, or the image is not its manifest's |
  | 3 | refused: the node is not in A/B mode |
  | 4 | refused: not a newer build |
  | 5 | refused: another board's image (radio only) |
  | 6 | refused: no signature of a trusted key (radio only) |

  A refusal is only sent to the phone API; over the radio it stays silent.
- **QUERY**: "What do you serve?" The answer is an OFFER.

## Receiving

1. Store the manifest (see "In flash").
2. Fetch stream 1 block by block. When it is complete, its SHA-256 has to be
   the manifest's; otherwise start the table again.
3. Fetch stream 0 block by block. A complete block counts only when the
   first 16 bytes of its SHA-256 are its table entry; otherwise ask for it
   again.
4. After the last block the SHA-256 of the whole image has to be the
   manifest's.

For one block: send GET with the chunks still missing, collect the DATA
messages, and send GET again for what is missing when nothing arrived for a
while. Chunks of another update, stream or block, and chunks already held,
are ignored.

OxiMesh keeps no block in RAM. Before it asks for a block it erases the
block's flash sector; each chunk is written at its place as it arrives; the
hash is taken over what the flash then holds, and a wrong block is erased
and fetched again. The erase comes before the request on purpose: it stops
the chip for tens of milliseconds, and a chunk already on a serial line
would be lost. Another implementation may buffer a block instead; the wire
is the same.

Before asking for an image block, a receiver checks whether the slot already
holds a block with that table entry and skips it. This resumes a transfer
after a reboot without any saved state, and skips blocks an older image has
in common with the new one.

## In flash

The update lives in the app slot it will boot from:

```text
| image ........ | unused | block table (4 sectors) | manifest (1 sector) |
0                          size - 20480               size - 4096
```

The manifest is at the start of the last 4096 bytes of the slot, the table
at the start of the 16384 bytes before. So an image is at most the slot
size minus 20480 bytes, and at most 4 MiB.

A slot **holds** an update when it has a manifest and both stream hashes
match it. A node serves an update from any slot that holds one: the slot it
runs from (it then spreads the update it installed) or the other one (an
image for another board, carried but never booted).

## Transports

The messages are the payload of a Meshtastic packet on private port 290.

- **Radio:** to direct neighbours only (hop limit 0, no ACK), behind all
  mesh traffic and within the duty cycle. An OFFER or QUERY is a broadcast;
  everything else goes to the one neighbour, on the channel the offer or
  request came in.
- **Phone API** (serial, BLE, TCP): a packet to the node's own number.
  `scripts/ota-host.py` is the server there: it offers an image and answers
  the node's requests. The node asks the phone for two chunks at a time. The
  tool writes its packets straight to the port: the Python library's send
  queue waits for the radio queue status and sleeps 0.1 s per write.

## In OxiMesh

Feature `radio-ota`, ESP32-S3 only, and only in A/B mode (`OTAMODE AB`):
the slot the node does not run from is overwritten.

| Offer from | Taken when | Then |
|---|---|---|
| phone API | always (this board: only a higher build number, or the downgrade flag) | this board's image is installed, another board's is carried |
| radio | this board, higher build number (or the signed downgrade flag), signed by an admin key, an `SKEY` key or a master key | installed |

- **Build number:** the commit time in Unix seconds, compiled in.
- **Board name:** what `COMPILATION` shows as `Tgt`.
- **Install:** the slot boots as "new"; the firmware confirms itself after
  60 s of healthy running, and the bootloader boots the previous slot when
  it never does (as an A/B Wi-Fi update).
- **Serving over the radio** is off until `OXIOTA OFFER [channel]`, which
  broadcasts an OFFER for what the two slots hold and answers requests for
  12 hours. `OXIOTA QUERY [channel]` asks the neighbours, `OXIOTA STOP`
  stops receiving and serving, `OXIOTA` alone shows the state.
- **Signing:** `ota-host.py --print-signed` prints the 128 bytes to sign,
  `cargo run -p oximesh-ota --example ota-sign -- sign <key file> <hex>`
  signs them, `ota-host.py --signature <hex>` sends the signed manifest.

## Not fixed yet

- Timing and retry counts (now: the receiver asks again after three times
  the gap between the last two chunks, at least 5 s and at most 90 s; after
  ten tries without a chunk, every ten minutes; after six of those, an
  hour, it gives up, and a new offer of the same update resumes).
- The fast modem settings for the blocks (`ota-plan.md`).
- Where a node's own build number comes from.
