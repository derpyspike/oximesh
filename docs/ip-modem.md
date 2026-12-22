# IP modem

With the `ip-modem` feature (ESP32-S3 boards, which need Wi-Fi) a node is a
radio modem for IP packets: a computer connects to the node over TCP, gets a
TUN interface, and the IP packets it sends on that interface go out on the
radio as they are. The other node hands them to its own client. It works on
any modulation the node is set to (LoRa or FLRC); FLRC is the fast one.

It is a link, not a network: one hop, no addressing of its own, no
encryption. Every node with the modem on that channel hears every packet,
and the IP addresses decide who answers. Put WireGuard on top for privacy.

## Using it

On each computer, once as root (the interface then belongs to the user):

```sh
ip tuntap add dev oxitun0 mode tun user $USER
ip addr add 10.44.0.1/24 dev oxitun0     # 10.44.0.2 on the other side
ip link set oxitun0 mtu 505 up           # FLRC; 250 on LoRa
```

The MTU follows the node's link (see [Limits](#limits)): **505** on FLRC
(an LR2021 node), **250** on LoRa. A node without an LR2021 takes 249.

Then, as the user:

```sh
cd tools/oxitun && cargo build --release
target/release/oxitun 192.168.1.50      # the node's address (port 4430)
```

`oxitun` reconnects every 3 s when the connection drops. A node takes one
client; a new one replaces the old.

## The protocol

**Computer ↔ node (TCP port 4430).** Both ways the same: a 2-byte big-endian
length, then one IP packet. Packets over the node's MTU (505 with an
LR2021, 249 without) are dropped, and so are frames its link can't carry
(over 255 bytes on LoRa); both are counted.

**On air.** One radio frame per IP packet:

```
+------+-----------------+---------------------------+
| 0x40 | CRC-32, 4 bytes | IP packet (20..505 bytes) |
+------+-----------------+---------------------------+
```

So at most 510 bytes. On FLRC the frame layer adds its own header byte in
front (`0x00`, a whole packet) and the radio its CRC-16 behind: up to 511
bytes, the LR2021's FLRC maximum. Frames over its 256-byte FIFO are written
and read while they are on air (FIFO streaming). Every FLRC packet goes
whole in one frame like this, Meshtastic and MeshCore ones too; Nexus
takes 511-byte frames as OxiMesh does, and nodes that take less are not
served (Jenny, 2026-12-19). On LoRa a
frame is at most 255 bytes: IP packets up to 250. The CRC-32 is
CRC-32/ISO-HDLC (as Ethernet and zlib) over the IP packet, big-endian. It
backs up the radio's CRC-16, which lets about 1 in 65,536 damaged frames
through, as Ethernet's 32-bit CRC backs up IP's weak checksums.

A received frame starting with `0x40` is only taken as IP when the IP
header agrees with it (the version is 4 or 6, the header's total length,
for IPv6 40 + payload length, equals the bytes that follow, and an IPv4
header's checksum is right) and the CRC-32 matches. Another protocol's
frame that happens to start with `0x40` stays theirs; a damaged IP frame
is dropped. This check runs before
the multi-protocol (TIER) sorting, so IP is heard on every detector.

**Which link.** On LoRa, IP goes out on the RNode link: the RNode tier when
TIER is on, otherwise sync word `0x12`. Meshtastic nodes don't listen on
`0x12` (and would otherwise relay a packet they can't decrypt); MeshCore
reads `0x40` as packet version 1 and drops it. On FLRC it uses the FLRC
link. Duty cycle counts these frames like every other one: a frame over the
region's limit is dropped.

**No client, no delivery.** IP frames heard while no client is connected
are dropped. For a slow client the node keeps up to 16 received packets in
PSRAM (boards without PSRAM: 4).

## Limits

- **MTU 505 on FLRC, 250 on LoRa, so IPv4 only.** Linux removes IPv6 from
  an interface whose MTU is below 1280, the IPv6 minimum. Set the TUN MTU
  for the link the node is on: a packet over what the link carries is
  dropped, not split.
- **FIFO streaming needs the node to keep up.** At 2600 kbit/s a frame
  passes the FIFO's free space in under a millisecond; if the radio task is
  held up longer (a flash write, for one), that frame is lost.
- **Losses are not retried by the modem.** A full radio queue drops the
  packet; TCP resends, UDP loses it.

## Measured (2026-12-19, two LR2021 boards a few metres apart)

| Link | Test | Result |
|---|---|---|
| LoRa SF5 / 62.5 kHz | ping, 56 B | 8/8, RTT 370–876 ms |
| LoRa SF5 / 62.5 kHz | HTTP GET 5.4 KB over TCP | identical, 32.8 s |
| FLRC 1300 kbit/s CR 1/2 | raw 253 B packets, 30 ms apart | 97/100, 57 kbit/s |
| FLRC 1300 kbit/s CR 1/2 | ping, 56 B | 9/10, RTT 131–345 ms |
| FLRC 1300 kbit/s CR 1/2 | HTTP GET 81 KB over TCP | 42 KB in 120 s (351 B/s), then cut off |
| FLRC, after the listen fixes | HTTP GET 81 KB over TCP | identical, 52.8 s (1533 B/s) |

TCP over FLRC first crawled because a node sending back to back heard
nothing: it heard 0 of 12 frames sent to it while bursting. Two fixes
(2026-12-19): the LR2021 driver skips rewriting settings the chip already
holds (RX re-arm 7.7 → 2.7 ms, a send 10.5 → 7.2 ms), and on FLRC the
receiver listens for two full frames before each of our sends. A bursting
node still misses about two thirds of what is sent to it (4 of 12), so
TCP stays well below the raw rate.
