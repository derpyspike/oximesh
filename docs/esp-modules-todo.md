<!--
SPDX-License-Identifier: AGPL-3.0-or-later
Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
-->
# Modules still to port (branch `feat/esp-modules`)

The open items of `parity-plan.md`, worked on from 2026-12-24. Every item is
behind its own Cargo feature and is only in the ESP32 release images for now.
"Bench" means tried on the Heltec V3 or V4 over USB.

| # | Item | Feature | Code | Tests | Bench |
| --- | --- | --- | --- | --- | --- |
| 1 | TrafficManagement and `/nexus TM` | `module-traffic-management` | done | done | V4: rate limit, 3 of 8 packets let through |
| 2 | NeighborInfo receive | `module-neighbor-info-rx` | done | done | V4: heard |
| 3 | StatusMessage receive | `module-status-message-rx` | done | done | V4: heard and replayed to the app |
| 4 | Waypoint | `module-waypoint` | done | done | V4: heard, shown, kept over a reboot |
| 5 | RemoteHardware | `module-remote-hardware` | done | done | V4 and V3: read, watch, a radio pin refused |
| 6 | Undecodable packets to the phone (`FORWARD_OPAQUE_TO_PHONE`, `FORWARD_FOREIGN_PKI_TO_PHONE`) | `opaque-to-phone` | done | done | V4: a packet of an unknown channel reaches the app only while the switch is on; foreign PKI not tried |
| 7 | DetectionSensor | `module-detection-sensor` | done | done | V4: detected |
| 8 | MQTT traceroute with our hop | `mqtt-traceroute-hop` | done | builds only | |
| 9 | `FULLCONFIGDUMP` | `cmd-full-config-dump` | done | builds only | V4: complete, Wi-Fi and MQTT passwords hidden |
| 10 | Store & Forward | `module-store-forward` | done | done | V4: statistics and an empty history |
| 11 | Key verification | `module-key-verification` | done | done | V3 and V4, each asking a node or asked by one whose key it lacks: number, same characters on both; a wrong number refused |
| 12 | Serial | `module-serial` | done | done | |
| 13 | Saved text history | `module-message-history` | done | done | V4: the 20 texts are there after a reboot |
| 14 | Canned message input | `module-canned-message` | done | done | |
| 15 | Background noise in the airtime | none | nothing to do | | |
| 16 | JenWAN | `jenwan` | done | done | V4 with a real SX1302 gateway and a small test server: join, 12 uplinks, 8 of 9 replies in window 2 (SF12, -120 dBm: the gateway module was the US915 version, used at 868 MHz), session kept over a reboot. The same gateway at 916.6 to 918 MHz (SF7, 14 dBm, 1 % both ways): joins answered in both windows, all uplinks in, 4 of 4 replies in window 1 and 2 of 2 in window 2; -34 dBm there against -106 dBm at 868 MHz in the same place. ESP915: see [its page](esp915.md) |
| 17 | JenTag | `jentag` | done | done | V4: 10 s of every 40 s, the right 31 bytes, then the own name again; not yet with Find My |

Not planned: the C++ backup format, microReticulum, Leviculum (later).

## Choices made here, to confirm

- **TrafficManagement, unknown packets.** In C++ 2.8 the threshold never
  works: packets it cannot decode leave the router before the module sees
  them. Here it works as documented. It is off unless configured.
- **TrafficManagement, times** are kept in seconds, not in C++'s ticks of 1
  to 6 minutes, so a 60 s rate window is 60 s and not 5 minutes.
- **TrafficManagement** follows 2,048 nodes with PSRAM and 250 on nRF, as
  C++ does. The Heltec V3 has it off, there too.

- **NeighborInfo and StatusMessage** already send on every board, and some
  nRF images have 64 B of flash left. Receiving is therefore a feature of its
  own (`...-rx`), only in the ESP32 images.
- **A phone that connects** now also gets the stored environment readings
  and statuses, as in C++ (with `module-status-message-rx`).

- **RemoteHardware** sends a pin change on the `gpio` channel where the
  watch was asked for. C++ sends it on the primary channel, where everybody
  can read it. It also names the pins (`gpio_mask`), which C++ leaves at 0,
  and an empty `available_pins` list opens no pin (in C++ it opens GPIO 2).

- **Waypoint** keeps the C++ file, but saves a change at most once an hour
  (C++: 2 hours) and before a reboot. The screen page is a list, shown only
  while there is a waypoint. The geofence alerts of C++ are not ported; the
  choice of the app is kept in the file.

- **Store & Forward** keeps 1000 texts unless `records` says otherwise (at
  most 2000; C++ takes 3/4 of the PSRAM). A full history drops its oldest
  text; C++ starts again from zero. After `history_return_max` texts the
  server is free again; C++ stays "busy" until the client aborts. A request
  counts only when it is to us or broadcast; C++ also answers one it
  overhears for another server.
- **Key verification** talks to the owner through the app only; the node's
  screen shows no number and no menu (C++ shows both). The final notice also
  carries the eight characters in `verification_characters`, which C++
  leaves empty.
- **Serial** has the modes `SIMPLE`, `TEXTMSG`, `NMEA` and `CALTOPO`, on two
  free pins (UART2). Not ported: `PROTO`, the WS85 weather station and
  the output on the console's own UART. Pins the board uses are refused with
  a notice on the phone. A changed config applies without a reboot. NMEA
  lines carry C++'s fields; in its `SIMPLE` mode a node without a channel
  named `serial` sends on the primary one and prints
  nothing it hears.
- **Saved text history**: the received texts only, as the screen lists them
  (C++ keeps ours too), in C++'s file, at most once an hour (C++ every 2 h)
  and before a reboot. PSRAM boards only.
- **Canned messages** go out with the one button most boards have: hold it on
  the new `SEND` page to open the list, press for the next message, hold to
  send it to everybody on the channel the message page shows. C++'s menus
  for a destination, free text and emoji are not ported. The page is there
  only while the owner has canned messages (C++ makes some up).
- **JenTag** answers only locally or when addressed to this node: a plain
  `/nexus JENTAG !key` would make every node the same tag. Turns as in C++
  (30 s node, 10 s tag, never while a phone is connected).
- **`DISABLE_AGC_RESET`** has nothing to switch off: OxiMesh has no periodic
  AGC reset. `RAW_TUNNEL_TO_PHONE` was already done.

## Questions for Jenny

None yet.
- **Background noise in the airtime** needs no work: C++ logs `RX_ALL` only
  for damaged frames, frames while no region is set and frames cut off by
  its own transmission, and damaged frames are counted here already.
- **JenWAN regions:** EU868, EU433, IN865 and ESP915, a plan of our own for
  Spain that C++ does not have ([ESP915](esp915.md)). The other bands of C++
  answer "not supported here yet": US915, AU915 and CN470 use fixed channel
  blocks, AS923 and KR920 listen before they talk.
- **JenWAN is LoRaWAN 1.0.x.** A separate network key (1.1) is refused with a
  message. Register the device as 1.0.x.
- **JenWAN writes the flash less.** C++ writes `/jenwan.bin` after every
  uplink. Here the saved counters are ahead (64 uplinks, 8 joins), so a
  reboot skips some numbers, which LoRaWAN allows, and repeats none.
- **JenWAN file:** settings, keys and join nonces have the C++ layout. The
  session is our own format, so the node joins once more after a change
  between C++ and OxiMesh.
- **JenWAN commands** need a target (`/nexus-device`), because the keys belong
  to one device. `JW CLEAR` also starts the join nonces from zero, as in C++:
  with the same keys the network then refuses joins until its own nonce
  check is reset.
- **JenWAN leaves the mesh** for about 2 s per uplink and 6 s per join.
  Frames of the mesh in that time are missed, as in C++.
- **`FULLCONFIGDUMP`** is back only as a feature for ESP32: it was removed on
  2026-11-30 because it costs about 16 KB of flash. It needs a target.
- **The lost SX1262 CAD interrupt** (nRF52840 with S140) is still open: it
  needs an nRF board on the bench. The timeout still recovers it.
- **`BLEOTA`** (Bluetooth update, merged from `feat/ble-dfu`) is left out of
  the `-oxicore-rnode-all` images of the ProMicro TCXO and the X1: they were
  about 256 B over with it.

## Key verification: better than C++ in two places

Jenny's yes, 2026-12-24.

- The question and the answer go out on the channel, only the proof with PKI.
  C++ encrypts all three when it has the other key, and a node that lacks the
  sender's key cannot read them. A question that came with PKI is answered
  with PKI.
- The pause of 60 s after an abandoned exchange counts from when its time was
  up. In C++ it starts with the next request, which is therefore ignored.
