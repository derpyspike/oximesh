# OxiRNode

An RNode (Reticulum LoRa modem) built into OxiMesh, feature `persona-rnode`.
A Reticulum host (`rnsd`, Sideband, NomadNet: RNS `RNodeInterface`) drives
the node as it would a stock RNode.

References (Jenny, 2026-12-03): Mark Qvist's **RNode_Firmware 1.85**
(`180207a`) for the device side and **RNS 1.6.0** `RNodeInterface` for what a
host checks. Not the C++ JRNode (its RX path was dropped by hosts), not
reticulum-kt. Upstream has since moved to 1.86 (`56775c5`, 2026-09-27); the
node still answers 1.85 and follows that version.

- [`device-spec.md`](device-spec.md): what RNode_Firmware does, with
  file:line citations.
- [`host-spec.md`](host-spec.md): what RNS expects, and every way a received
  packet can be dropped. (Its Kotlin/Columba sections are kept for the
  record only.)

## Design

- `crates/oximesh-rnode`: no_std, host-tested.
  - `ota`: the 1-byte header (random sequence nibble, split flag), splitting
    packets over 254 bytes into two frames, reassembly as the reference
    (no timeout), RNode's preamble rule and sync word `0x1424`.
  - `host` + `kiss`: the KISS host link. Answers detect (`0x46`), firmware
    1.85, platform/MCU/board, echoes frequency/bandwidth/TX power/SF/CR and
    airtime limits exactly, radio state, RSSI/SNR/counter queries, `READY`.
- `crates/oximesh-node/src/rnode.rs`: the glue.
  - The host parser runs in the transport's task, so answers never wait for
    the radio. Packets for the air cross to the radio task on `rnode::TX`;
    packets for the host come back on `rnode::OUTPUT` and are escaped while
    written.
  - Every received packet goes to the host as `STAT_RSSI`, `STAT_SNR`,
    `DATA` (clean packet, header stripped, split frames joined) in one write,
    only while the host has its radio on (RNS drops earlier frames anyway).
  - Once a host packet has left the radio's TX queue (sent, or given up),
    `CMD_READY 1` is sent, for hosts with flow control (Columba over USB; the
    reference never sends it unasked). READYs are counted beside the packet
    queue, so a burst of received packets cannot crowd one out.
  - The radio half (`Engine`) and the host half only meet here, so a local
    Reticulum stack (Leviculum, later) could take the host's place.
- Never sent unasked: `STAT_RX`/`STAT_TX` (RNS 1.6.0 crashes on them),
  `CMD_RESET`. `CMD_ERROR` (RNS drops the interface) only as a reference
  board whose radio fails to start: `ERROR_INITRADIO` when the host turns
  the radio on, or changes a setting while it is on, with settings this
  board's radio cannot run (band, 250/500 kHz below 400 MHz on SX126x and
  LR11x0, 7.8 kHz on LR11x0); the radio state then stays `00`. No log text on the
  host link. Display, provisioning/EEPROM, Bluetooth and WiFi commands are
  ignored, as on a reference board without them; RNS never needs them.
  `CMD_RESET` (only `rnodeconf` sends it) does not reboot the node.

## Host links

- **ESP32-S3: TCP port 7633** (RNS `port = tcp://<host>`), next to the phone
  API (both at once; before, one blocked the other). One host at a time,
  dropped after 6.5 s of silence as the reference (RNS sends a detect every
  3.5 s). Refused while `JRNODE` is off or `JRNODE TCP OFF`.
- **nRF52: BLE**, the Nordic UART service (`6e400001-…`) shared with the
  MeshCore app (Jenny, 2026-12-03). The first write on a connection tells
  who it is: `0xC0` (KISS) is an RNode host, taken while `JRNODE` is on with
  `JRNODE BLE ON` and no MeshCore app holds the link. KISS is parsed in the
  write handler; answers and packets go out as notifications cut to ATT MTU
  - 3 (185 MTU: 182-byte values), filled as they go. The same pairing as
  the Meshtastic service (fixed PIN, MITM), which RNS's bonded BLE needs.
  While OxiRNode BLE is on the node advertises as `RNode _XXXX` (C++
  `makeRNodeBleName`; RNode clients list "RNode ", the Meshtastic app
  "_XXXX") with the Nordic UART UUID in the scan response. The GAP name is
  set at boot, so after switching `JRNODE` a reboot completes the rename.

## Radio paths

- **SX1262 with the hybrid sync word** (`0x14B4`): nothing but the frame
  tells RNode from Meshtastic or OxiCore. A frame shaped like RNode's (header
  bits 1..3 clear, at least 20 bytes, hop count <= 128) or the second half
  of a waiting split packet goes to OxiRNode **first**, then OxiCore and
  Meshtastic carry on as before (Jenny, 2026-12-03). An RNode header byte
  can pass as a MeshCore one, hence first.
  A frame that also keeps Reticulum's own header rules (`is_certainly_rnode`:
  about 1 foreign Meshtastic DM in 1,600 passes them, no broadcast), is not
  to or from us, does not decode on our channels and names no known node as
  its sender never reaches Meshtastic, so a relaying node does not repeat it
  (Jenny, 2026-12-25). Packets with an access code (IFAC) are masked, cannot
  be told for sure and carry on.
- **Pure `0x1424`**: non-MeshCore frames are RNode's, as before.
- **LR2021 TIER**: the `RNODE` tier's detector says RNode; on shared tiers
  frames that are not OxiCore's and not ours go to RNode (C++ order).
- **TX**: on the tier carrying RNode with TIER on, else on our link with
  sync `0x1424` and RNode's preamble (24 ms, at least 18 symbols). The two
  frames of a split packet are queued one after
  the other, but each goes through its own backoff and channel check, so
  another node can transmit between them (the reference sends the second
  at once).
- **Duty cycle**: with the regional budget used up, RNode frames wait in the
  queue until the TX window moves on (as the reference holds its queue);
  they are not dropped.

## Modes (Nexus `JRNODE`, vault `jen_config` bytes 0-3 as C++)

- `OFF` (default): nothing RNode is heard, sent or tunnelled.
- `BRIDGE` (`JRNODE ON`): shares the radio. The host's settings are echoed
  (so RNS validates) but the radio keeps OxiMesh's.
- `STANDALONE`: the radio is the host's (Jenny, 2026-11-29; C++ only moved
  SF and sync word). While a host is connected with its radio on, the radio
  runs on the host's frequency, bandwidth, SF and CR with sync `0x1424` and
  RNode's preamble, and sends at the host's TX power. The bandwidth is
  RNode's step for the host's value (the first of 7.8, 10.4, 15.6, 20.8,
  31.25, 41.7, 62.5, 125, 250 kHz at or above it, else 500 kHz), as
  `setSignalBandwidth`, and is echoed as that step, as upstream does. Packets the
  host sends while its radio is off are dropped (a real RNode sends
  nothing), with a `READY`. TIER (LR2021 side
  detectors) is off meanwhile; everything heard goes to the host; queued
  Meshtastic frames are dropped and OxiCore does not relay. When the host
  leaves or turns its radio off, OxiMesh's link and TIER come back.
- `MICRORETICULUM`: C++ only; answered "not compiled in".

The phone's JRAW tunnel (type 2) now carries whole Reticulum packets both
ways, as C++ (`deliverCompleteFrame`, `sendReticulumPayload`), and only while
OxiRNode runs.

## Cost (X1, 2026-12-03)

About 9 KB of flash. Static RAM +6.1 KB: two packet channels (to the radio,
to the host), the host's 508-byte parser buffer, the reassembler, a 182-byte
BLE chunk. Builds without OxiRNode got 3 KB back (the old 1 KB host frames).

## Verified

- Host-side unit tests replay RNS's own byte sequences (detect burst with
  shared FENDs, configuration, data, escapes, splits).
- Against the real `rnsd` 1.6.0 (a scratch TCP server around
  `oximesh_rnode::host`, own config, no shared instance): "is configured and
  powered up", all echoes validated, and an announce made by RNS arrived as
  "Valid announce ... [RSSI -80dBm, SNR -1.5dB]" (2026-12-03).
- On hardware (2026-12-04): a Wio with the `4e9f3c8-rnode` release image
  (OxiCore in, BRIDGE) passed a full LXMF test against an upstream RNode
  (Heltec V4, markqvist firmware) at SF5, both ways. Not yet tried with
  Columba.

## Not supported

- **`rnodeconf`**: it does not work with OxiRNode. The ROM, EEPROM,
  provisioning, firmware-hash and Bluetooth/WiFi setup commands are left
  unanswered, and `CMD_RESET` does not reboot the node. Configure OxiRNode
  with Nexus `JRNODE`; update OxiMesh as OxiMesh, not with `rnodeconf`.
- **USB serial host link**: not offered. `rnsd` cannot attach to the node's
  USB port (`/dev/ttyACM0`); use TCP port 7633 on ESP32-S3 boards or BLE on
  nRF52 boards (Jenny, 2026-12-03).

## Known limits

- Airtime limits (`ST_ALOCK`/`LT_ALOCK`) are stored and echoed but not
  enforced; the node's own regional duty cycle applies instead. Channel and
  PHY stats (`STAT_CHTM`, `STAT_PHYPRM`, `STAT_CSMA`, `STAT_BAT`,
  `STAT_TEMP`) are not sent, so `rnstatus` shows no airtime, channel load or
  battery. Channel access is Meshtastic's backoff plus CAD, not the
  reference's CSMA.
- Low data rate optimisation: RNode uses its own rule (`2^sf / (bw/1000)
  > 16` in whole numbers); Semtech's rule, which the drivers use otherwise,
  differs at several pairs (SF11/125 kHz, SF12/250 kHz, SF10/62.5 kHz,
  SF9/41.7 kHz, SF9/31.25 kHz and narrower). STANDALONE uses RNode's rule
  for sending and receiving, so real RNodes work at every pair. BRIDGE
  sends and receives on the mesh link with its (Semtech) setting, so
  OxiRNodes in BRIDGE hear each other, but a real RNode at one of those
  pairs (Meshtastic's LongModerate, SF11/125 kHz, is one) does not.
- The host TX queue holds 8 packets (`rnode::HOST_TX_QUEUE`; the reference
  buffers 200 packets / 6 KB); a burst beyond that is dropped.
- Promiscuous and implicit-header modes are answered as off.
