# RNode host-side protocol: what the host expects from the device

> Read-only research notes (2026-12-03). OxiRNode follows the Python RNS
> sections only; the Kotlin/Columba parts are kept for the record.

Research date: 2026-12-03. Read-only study; nothing in any repo was modified.

## Sources and versions

| Tag | Path | Version |
|---|---|---|
| **PY-D** | `/home/j/forgejo/reticulum/RNS/Interfaces/RNodeInterface.py` | RNS 1.6.0 (commit 9a01a20c, 2026-10-25), desktop/rnsd |
| **PY-A** | `/home/j/forgejo/reticulum/RNS/Interfaces/Android/RNodeInterface.py` | RNS 1.6.0, Android (Sideband etc.) |
| **PY-OLD** | `/home/j/src/reticulum/reticulum-upstream/RNS/Interfaces/RNodeInterface.py` | RNS 1.2.9 (commit 6c989eb3) |
| **TR** | `/home/j/forgejo/reticulum/RNS/Transport.py` | RNS 1.6.0 |
| **KT** | reticulum-kt `v0.0.14` `rns-interfaces/.../rnode/RNodeInterface.kt` (cloned read-only to `scratchpad/dl/reticulum-kt`, commit 9885a5d) | the RNode driver Columba uses today |
| **COL** | `/home/j/vscodium/columba` (commit 73803470, 2026-04-25) | Columba app |
| **FW** | `/home/j/src/RNode_Firmware` (180207a) | reference firmware, used only to confirm what a stock device sends |

**The most important finding about Columba:** Columba no longer runs Python RNS for RNodes. It
uses the Kotlin port **reticulum-kt** (`gradle/libs.versions.toml:22` `reticulumKt = "v0.0.14"`;
`COL reticulum/.../protocol/RNodeConnectionHelper.kt:38-71` builds
`network.reticulum.interfaces.rnode.RNodeInterface` and passes its frames to the Kotlin
`Transport.inbound`). `KotlinRNodeBridge.kt` is legacy: only its tests still reference it.
So a device has to satisfy **two different parsers**: the Python one (rnsd, Sideband) and
the Kotlin one (Columba). Where they differ, this document says so.

PY-D readLoop and PY-OLD readLoop are byte-for-byte the same apart from logging. PY-A has the
same per-command parsing as PY-D, but its loop structure and timers differ (see section 7).

---

## 1. Connection / detect handshake

### 1.1 Bytes the host sends (all hosts)

`detect()` sends this as **one write** (PY-D:491-495, PY-A:815-819):

```
C0 08 73 C0 50 00 C0 48 00 C0 49 00 C0
   DETECT req  FW_VERSION  PLATFORM  MCU
```

Python shares one FEND between frames (`... 73 C0 50 00 C0 ...`). Kotlin uses **double FENDs**
(`C0 08 73 C0 C0 50 00 C0 C0 48 00 C0 C0 49 00 C0`, KT:269-277). The device parser must accept
both forms, and must also skip empty frames (`C0 C0`).

Expected replies. These are the stock firmware forms; FW `Utilities.h:1182-1216`:

```
C0 08 46 C0          CMD_DETECT, DETECT_RESP=0x46
C0 50 MM mm C0       CMD_FW_VERSION, major, minor (host unescapes these)
C0 48 PP C0          CMD_PLATFORM: 0x70 nRF52, 0x80 ESP32, 0x90 AVR
C0 49 UU C0          CMD_MCU
```

### 1.2 Desktop Python (rnsd), PY-D `configure_device()` at 429-477

1. Port opened. Serial: 115200 8N1, no flow control, `timeout=0` (PY-D:362-375). pyserial
   asserts DTR and RTS on open by default.
2. `reset_radio_state()` clears `r_frequency`, `r_bandwidth`, `r_txpower`, `r_sf`, `r_cr`,
   `r_state`, `r_lock` and sets `detected=False` (PY-D:419-427).
3. **`sleep(2.0)`** (PY-D:431). Only then does the readLoop thread start. Anything the device
   sends in this window waits in the OS buffer and is parsed later.
4. `detect()` is sent.
5. Wait for the replies:
   - **USB serial: a fixed `sleep(0.2)`** (PY-D:453). There is no polling. `detected` must
     already be True 200 ms after the write. In that time the device has to receive the
     command, parse it, reply, and the host's 80 ms poll loop has to read the reply.
     **This is the tightest timing in the whole protocol.**
   - TCP: polls up to 5.0 s (PY-D:438-442).
   - BLE: polls up to 5.0 s; on timeout in 1.6.0 it also tears down the BLE link (PY-D:443-451).
6. If `detected` is False: log "Could not detect device" and call `serial.close()`
   (PY-D:455-457). The readLoop ends and `reconnect_port()` retries every 5 s (PY-D:1176-1189).
7. If `platform` is ESP32 or NRF52, `display=True` is set (PY-D:460). Nothing else uses this
   in rnsd.
8. `initRadio()` and `validateRadioState()`: see section 2.
9. On success: `interface_ready=True`, `sleep(0.3)`, then `online=True` (PY-D:467-471).

**Detected flag.** Set by the first data byte of a `CMD_DETECT` frame: `0x46` → True,
anything else → False (PY-D:1131-1135). Every byte in the frame overwrites the flag, so the
reply must be exactly one byte, `46`.

**Firmware version** (PY-D:651-665):
- Checked as soon as two payload bytes of `CMD_FW_VERSION` have arrived (PY-D:837-850; escapes
  are undone).
- Requirement: `major > 1`, or `major == 1 and minor >= 52`.
- **If the version is lower, PY-D calls `RNS.panic()`, which is `os._exit(255)`
  (`RNS/__init__.py:341`). The whole rnsd process dies**, not just the interface.
- PY-D does **not** require that a version arrives at all. `firmware_ok` is never checked in
  `configure_device()`.
- Recommendation: always report at least 1.52. Stock firmware is 1.8x.

**Not checked by any host at runtime:** EEPROM provisioning, signature, product/model/hwrev,
board, device hash, ROM. Only rnodeconf and Columba's flasher (`RNodeDetector.kt`) read
those. Platform and MCU are stored but not validated. The one exception is platform ESP32
(0x80), which turns on the reset rule in section 3.3.

**`hw_errors`.** On desktop this is only filled by `CMD_ERROR` 0x05 and 0x06 (section 3.3).
It has no effect on desktop.

### 1.3 Android Python (Sideband), PY-A `configure_device()` at 721-785

Same sequence, with these differences:
- Serial again waits only a fixed `sleep(0.2)` (PY-A:739). BLE and TCP poll up to 5 s.
- `if not self.detected: raise IOError` (PY-A:741-742).
- **`if not self.firmware_ok: raise IOError("Invalid device firmware")`** (PY-A:747-748). On
  Android the `CMD_FW_VERSION` reply **must** arrive within the same 200 ms window on serial
  (5 s on BLE/TCP). If the version is too low there is no panic; instead `hw_errors` gets
  `ERROR_INVALID_FIRMWARE` (PY-A:994-1011), and that **permanently stops reconnecting**
  (PY-A:1533 `while not self.online and len(self.hw_errors) == 0`).
- After detect, the partial-frame timeout becomes 200 ms on serial and 1500 ms on BT, BLE and
  TCP (PY-A:750-763).

### 1.4 Kotlin / Columba, KT `configure()` at 177-227

1. Clear the r_* fields, start `readLoop` (KT:178-182).
2. `delay(500)` (KT:185), then `detect()`.
3. Poll every 100 ms for up to **5000 ms** (`DETECT_TIMEOUT_MS`, KT:61, 189-193). No
   `detected` → `IOException("Could not detect RNode device")`. The interface goes offline and
   Columba's RNodeRecoveryHelper retries.
4. **The firmware version is only logged** (KT:380-390). There is no rejection and no
   requirement that a version arrives.
5. `initRadio()` (section 2), then a fixed `delay(2000)` (`VALIDATE_TIMEOUT_MS`), then
   `validateRadioState()`.
6. Success: `interfaceReady=true`, `delay(300)`, `setOnline(true)`. If a framebuffer logo is
   enabled it then sends 64 × `CMD_FB_WRITE` (0x43) frames followed by `CMD_FB_EXT 01`
   (KT:212-223). The device should accept those commands or ignore them silently.

Columba USB opens 115200 8N1 and sets **DTR=true, RTS=true** (`COL
reticulum/.../usb/KotlinUSBBridge.kt:612-616`, baud constant at :96).

---

## 2. Radio configuration and validation

### 2.1 Sequence sent by the host

| # | Frame | Payload | PY-D | PY-A | KT |
|---|---|---|---|---|---|
| 1 | `C0 01 f3 f2 f1 f0 C0` | frequency Hz, u32 big-endian, KISS-escaped | yes | yes | yes |
| 2 | `C0 02 b3 b2 b1 b0 C0` | bandwidth Hz, u32 BE, escaped | yes | yes | yes |
| 3 | `C0 03 tt C0` | TX power, 1 raw byte (int 0..37; **not escaped**) | yes | yes | yes |
| 4 | `C0 04 ss C0` | SF 5..12 | yes | yes | yes |
| 5 | `C0 05 cc C0` | CR 5..8 | yes | yes | yes |
| 6 | `C0 0B hi lo C0` | short-term airtime limit, `int(pct*100)` u16 BE, escaped | only if configured | same | **never** |
| 7 | `C0 0C hi lo C0` | long-term airtime limit, same format | only if configured | same | **never** |
| 8 | `C0 06 01 C0` | radio state ON | yes | yes | yes |

Timing between frames:
- PY-D sends all frames back-to-back with no delay (PY-D:479-489), then waits 2 s more on BLE.
- PY-A puts 150 ms between frames (PY-A:787-813).
- KT puts 150 ms between frames (KT:279-292).

Host-side config ranges (PY-D:315-344): frequency 137 M..3 G, TX power 0..37, bandwidth
7800..1625000, SF 5..12, CR 5..8.

Each set-command must be answered by echoing the **actually applied** value in the same
format. Stock firmware: `kiss_indicate_frequency/bandwidth/txpower/...`, `Utilities.h:914-939`,
and `CMD_RADIO_STATE` sends `radio_online` (`Utilities.h:844-849`).

### 2.2 How the host parses the echoes (PY-D readLoop)

- `CMD_FREQUENCY`, `CMD_BANDWIDTH`: the host unescapes and takes the first 4 bytes as a BE u32
  (PY-D:785-815).
- `CMD_TXPOWER`, `CMD_SF`, `CMD_CR`, `CMD_RADIO_STATE`, `CMD_RADIO_LOCK`: **the raw byte, no
  unescaping. Every byte in the frame overwrites the value** (PY-D:817-836). Send exactly one
  byte.
- `CMD_ST_ALOCK`, `CMD_LT_ALOCK`: the host unescapes, takes a u16 BE and divides by 100. The
  values are stored but never validated.

### 2.3 Validation rules

**PY-D `validateRadioState()`** (PY-D:668-696). It first sleeps 0.25 s on serial, 1.5 s on TCP
or 1.0 s on BLE after the last config frame.

| Field | Rule | Result if the echo is missing (None) |
|---|---|---|
| frequency | `abs(cfg - r) > 100` Hz → mismatch | **passes** (the check is skipped) |
| bandwidth | `cfg != r` (exact) | **fails** (`None != int`) |
| txpower | `cfg != r` (exact; r is the raw unsigned byte) | **fails** |
| sf | `cfg != r` | **fails** |
| radio state | `self.state (1) != r_state` | **fails** |
| cr | not checked | n/a |
| airtime locks | not checked | n/a |

On mismatch the host logs "...reported radio parameters did not match...", calls
`serial.close()`, and goes into the reconnect loop every 5 s (PY-D:472-476, 1176-1189).
**rnsd never comes online and every RX frame is dropped.** On serial, all of bandwidth,
txpower, SF and state=1 must have been **received and parsed within 250 ms** of the host
writing `C0 06 01 C0`. Because the host polls every 80 ms, the real budget is about 170 ms.

**PY-A** uses the same rules (PY-A:1014-1039). It waits 1.0 s, or 2.0 s if the platform is
ESP32. On failure it appends `ERROR_INVALID_CONFIG` to `hw_errors` and raises, so
**reconnecting stops permanently** (PY-A:776-785, 1533).

**KT** (KT:349-378) is lenient. Each field is checked only if an echo arrived (null =
skipped), and it **also checks CR**. State must equal 1. A missing echo therefore does not fail
in Columba, but a wrong echo does.

Implications for the device:
- **Bandwidth.** Echo exactly the Hz value the host sent (for example 125000). OxiMesh's
  drivers name the narrow steps as RadioLib does (7810, 10420, 41670) and accept nothing
  else, so OxiRNode first maps the host's value to RNode's step (the first of the values
  below at or above it, as `setSignalBandwidth`) and gives the driver its name for that
  step, while the echo stays the configured number. Stock SX126x firmware echoes its own `getSignalBandwidth()` table, whose
  values are 7800, 10400, 15600, 20800, 31250, 41700, 62500, 125000, 250000, 500000.
- **TX power.** Echo the requested dBm byte. If you clamp (for example a 30 dBm request on a
  22 dBm SX1262), PY-D and KT reject the interface. That is correct behaviour, but it will look
  like "RX broken" because the interface never comes online.
- **Radio state.** Must echo `01`. If radio init failed, echo `00` (and optionally send
  `C0 90 01 C0`; see 3.3).

---

## 3. RX path: KISS parser, stats, and every way a frame can be dropped

### 3.1 The PY-D readLoop state machine (PY-D:747-1174; PY-A 1100-1505 behaves the same)

State: `in_frame=False`, `escape=False`, `command=CMD_UNKNOWN (0xFE)`, `data_buffer=b""`,
`command_buffer=b""`.

For each byte read (desktop reads 1 byte at a time while `in_waiting` is true, otherwise
sleeps 80 ms):

```
A  if in_frame and byte==FEND and command==CMD_DATA:      # PY-D:761
       in_frame=False; process_incoming(data_buffer); clear buffers
B  elif byte==FEND:                                       # PY-D:766
       in_frame=True; command=UNKNOWN; clear buffers
C  elif in_frame and len(data_buffer) < HW_MTU(508):      # PY-D:771
       if len(data_buffer)==0 and command==UNKNOWN: command=byte
       elif command==CMD_DATA: unescape -> append to data_buffer
       elif command==...: per-command handling (table below)
   (else: byte ignored)
```

Consequences a device implementer must respect:

1. **Every frame must start with FEND.** After a data frame ends (branch A), `in_frame` is
   **False**. Bytes are then ignored until the next `C0`. Writing `C0 00 <data> C0 23 rr C0`
   (sharing the data frame's closing FEND) **loses the following stats frame**. Writing
   `C0 23 rr C0 00 <data> C0` (sharing a stats frame's closing FEND) does work, because a
   non-data frame's closing FEND re-opens a frame. The safe form is a leading and a trailing
   FEND on every frame, exactly like the stock firmware.
2. **The command byte must be exactly `0x00`** for data. There is no KISS port nibble: `0x10`,
   `0x20` and so on fall into "unknown command" and are silently ignored. (`0x10`/`0x20`/... are
   sub-interface data commands only in **RNodeMultiInterface**, which also needs firmware
   ≥1.74 and `CMD_INTERFACES`. Not relevant to a single-radio RNode.)
3. **Payload cap is 508 bytes (unescaped).** Branch C requires `len(data_buffer) < 508`. From
   byte 509 on, all bytes are **silently discarded**, but the closing FEND still delivers the
   **truncated** frame. That frame then fails unpack or signature checks downstream. KT does the
   same with `hwMtu=508` (KT:76, 490).
4. **Empty data frames.** `C0 00 C0` gives `process_incoming(b"")`. PY-D 1.6.0 returns
   immediately (PY-D:708). PY-OLD passes it on and Transport drops it as "len ≤ 2". KT skips
   empty frames (KT:479).
5. **Escaping inside data.** `DB DC` becomes `C0` and `DB DD` becomes `DB`. Any other byte
   after `DB` is passed through and `escape` is cleared. **`escape` is NOT reset on FEND**: a
   frame that ends right after a lone `DB` leaves `escape=True` for the next frame. Never emit
   a dangling `DB`.
6. **Partial-frame timeout.** Applies only to a data frame that has at least 1 payload byte.
   If no byte arrives for longer than `self.timeout`, the partial frame is discarded with the
   WARNING "device read timeout in command 0" (PY-D:1137-1144). The values:
   - PY-D serial **100 ms**, BLE 1250 ms, TCP 1500 ms (PY-D:205, 388, 404).
   - PY-A 150 ms before detect, then 200 ms serial / 1500 ms BT, BLE and TCP.
   - KT 1250 ms, checked only when a read times out or returns ≤0. With Columba's blocking
     USB/BLE pipes this effectively never fires; it does fire on TCP (`soTimeout=500`).

   Because PY-D polls only every 80 ms, a gap of 100-160 ms inside one data frame is enough to
   drop it. **Write each KISS frame in one go** (stats + data back-to-back) and never yield
   for a long time mid-frame. For example, don't block on SPI or radio work while half a frame
   sits in the USB CDC buffer.
7. **Non-KISS bytes are dangerous.** After a stats or config frame the parser sits in
   `in_frame=True, command=UNKNOWN`. The next stray byte (for example a log line on the same
   USB CDC) **becomes a command**:
   - `'!'` (0x21) or `'"'` (0x22) start `CMD_STAT_RX`/`CMD_STAT_TX`. Four bytes later this
     **crashes the readLoop** (item 8 below).
   - `'P'` (0x50) parses two text bytes as a firmware version.
   - `'U'` (0x55) is `CMD_RESET`.

   **Never mix debug text into the KISS stream.**
8. **`CMD_STAT_RX` (0x21) and `CMD_STAT_TX` (0x22) with ≥4 payload bytes crash PY-D and
   PY-A.** The code calls `ord(command_buffer[0])` on a Python-3 `int` (PY-D:865, 879), which
   raises TypeError. The readLoop's `except` sets `online=False`, closes the port and
   reconnects (PY-D:1159-1174). PY-OLD has the same bug. Stock firmware only sends these when
   the host asks, and no host asks. **Never send them unsolicited.** KT parses them safely.
9. **There is no requirement** that the interface was detected, that stats came first, or that
   the radio state is ON for the parser to pass a frame up. The parser hands every complete
   `CMD_DATA` frame to `process_incoming`. The gating happens later (3.4).

### 3.2 Per-command RX handling (PY-D). Anything not listed is ignored.

| Cmd | Name | Payload host expects | Host unescapes? | Effect |
|---|---|---|---|---|
| 0x00 | DATA | packet | yes | `process_incoming` |
| 0x01 | FREQUENCY | u32 BE Hz | yes | r_frequency |
| 0x02 | BANDWIDTH | u32 BE Hz | yes | r_bandwidth |
| 0x03 | TXPOWER | 1 byte | **no** (last byte wins) | r_txpower |
| 0x04 | SF | 1 byte | no | r_sf |
| 0x05 | CR | 1 byte | no | r_cr |
| 0x06 | RADIO_STATE | 1 byte (00/01) | no | r_state |
| 0x07 | RADIO_LOCK | 1 byte | no | r_lock |
| 0x08 | DETECT | `46` | no | detected |
| 0x0B / 0x0C | ST/LT_ALOCK | u16 BE (pct×100) | yes | r_st_alock / r_lt_alock |
| 0x0F | READY | any 1 byte (stock sends `01`) | no | `process_queue()` (section 4) |
| 0x21 / 0x22 | STAT_RX / STAT_TX | **do not send** | yes | crash after 4 bytes |
| 0x23 | STAT_RSSI | 1 byte | **no** | `r_stat_rssi = byte − 157` |
| 0x24 | STAT_SNR | 1 byte | **no** | `r_stat_snr = int8(byte) × 0.25`; `r_stat_q` derived from r_sf |
| 0x25 | STAT_CHTM | 11 bytes: ats u16, atl u16, cus u16, cul u16 (all ÷100), crs u8 (−157), nfl u8 (−157), ntf u8 (0xFF = none, else −157) | yes | channel stats |
| 0x26 | STAT_PHYPRM | 12 bytes: symbol time µs u16, symbol rate u16, preamble syms u16, preamble ms u16, CSMA slot ms u16, DIFS ms u16 | yes | phy stats |
| 0x27 | STAT_BAT | 2 bytes: state (0 unknown, 1 discharging, 2 charging, 3 charged), percent | yes | battery |
| 0x28 | STAT_CSMA | 3 bytes: band, cw_min, cw_max | yes | csma |
| 0x29 | STAT_TEMP | 1 byte = °C + 120 (outside −30..90 → None) | yes | temperature |
| 0x40 | RANDOM | 1 byte | no | r_random |
| 0x48 / 0x49 | PLATFORM / MCU | 1 byte | no | stored |
| 0x50 | FW_VERSION | maj, min | yes | firmware check (panic if < 1.52 on PY-D) |
| 0x55 | RESET | `F8` | no | if platform==ESP32 **and** online → IOError → reconnect |
| 0x90 | ERROR | 1 byte code | no | see 3.3 |
| 0x42 / 0x66 | FB_READ / DISP_READ | 512 / 1024 bytes | yes | display mirror |

**RSSI/SNR encoding (exact):**
- RSSI: `uint8(rssi_dBm + 157)` (FW `Config.h:79` `rssi_offset = 157`; FW `Utilities.h:871-877`).
- SNR: the SX126x `GetPacketStatus` SnrPkt byte **as-is**, which is int8 in 0.25 dB steps
  (FW `sx126x.cpp:504-508`).
- Stock firmware passes both through `escaped_serial_write`, but **the host does not unescape
  them**. RSSI never collides in practice: `0xC0`/`0xDB` would mean +35/+62 dBm. SNR raw `0xC0`
  (−16.0 dB) or `0xDB` (−9.25 dB) arrives as `DB DC`/`DB DD`. The host keeps the *last* byte, so
  it reads −9.0/−8.75 dB. That is a slightly wrong number, but **not a drop**. Keep escaping as
  stock does: an unescaped `C0` would end the frame early, which is also harmless but uglier.
- Order sent by stock firmware for every received packet (FW `RNode_Firmware.ino:1660-1692`):

```
C0 23 <rssi> C0   C0 24 <snr> C0   C0 00 <escaped packet> C0
```

  Stats are **optional**. A data frame without them is accepted, and the packet simply carries
  no RSSI/SNR. They must come **before** the data frame to be attached to it. KT reads the
  values synchronously and then sets them to null (KT:479-483). PY-OLD does the same
  (PY-OLD:701-705). PY-D 1.6.0 attaches them later from the inbound queue (TR:2015-2032), so
  for back-to-back packets the values may already belong to the next packet. That is cosmetic.

### 3.3 Device messages that knock the interface offline (all of these drop later frames)

Python, PY-D:1077-1098 and the same code in PY-A:

| Frame | Effect |
|---|---|
| `C0 90 01 C0` (INITRADIO) | `raise IOError`: offline, port closed, reconnect every 5 s |
| `C0 90 02 C0` (TXFAILED) | `raise IOError`: same |
| `C0 90 03 C0` (EEPROM_LOCKED) | "Unknown hardware failure" → `raise IOError` |
| `C0 90 04 C0` (QUEUE_FULL) | "Unknown hardware failure" → `raise IOError`. **Do not send this as a soft back-pressure signal.** |
| `C0 90 05/06 C0` | appended to `hw_errors`, interface stays up. On PY-A a later disconnect then never reconnects (PY-A:1533). |
| any other code | `raise IOError` |
| `C0 55 F8 C0` while online and platform == 0x80 (ESP32) | `raise IOError("ESP32 reset")` → reconnect (PY-D:1093-1098). An nRF52 platform (0x70) ignores it. |

KT only logs `CMD_ERROR` (KT:680-689). KT also throws on `C0 55 F8 C0` from an ESP32 platform
while online (KT:690-696), which ends the readLoop and sets the interface offline.

PY-D also panics the whole process on FW version < 1.52, and when
`panic_on_interface_error` is configured, on any readLoop exception (PY-D:1165).

### 3.4 After the parser: all the places a correctly framed packet is dropped

**PY-D 1.6.0 path:** `process_incoming` (PY-D:707-710) does `rxb += len`, then
`Transport.inbound` → `preprocess_inbound` (TR:1847-1993) → inbound queue → `_inbound`
(TR:2011+).

| # | Condition | Where | Logged? |
|---|---|---|---|
| D1 | Payload empty | PY-D:708 | silent |
| D2 | Transport not ready after 60 s | TR:1849-1855 | WARNING |
| D3 | `len(raw) <= 2` | TR:1881 | protocol_violation (DEBUG) |
| D4 | Interface has IFAC configured (`network_name`/`passphrase` on that RNode interface) and the packet's header bit 0x80 is clear, or the packet is too short, or the IFAC is wrong | TR:1860-1872 | ifac_violation (DEBUG) |
| D5 | **Interface has no IFAC and header byte 0 has bit 0x80 set** | TR:1878-1879 | ifac_violation (DEBUG) |
| D6 | `len(raw) > HW_MTU + ifac_size` | TR:1885-1886 | protocol_violation |
| D7 | `Packet.unpack()` fails (malformed) | TR:1889 | protocol_violation |
| D8 | `packet_filter`: already-seen packet hash (duplicate or **echo of the host's own TX**); transport_id for another instance; PLAIN/GROUP with hops > 1 | TR:1719-1774, 1890 | packet_filter_hit / EXTREME |
| D9 | Announce > 500 bytes, or invalid announce signature | TR:1898-1904 | protocol_violation |
| D10 | Inbound queue full | TR:1992 | EXTREME |
| D11 | **`receiving_interface.online` is False when dequeued** | TR:2013 | silent |

D11 is new in 1.6.0; PY-OLD's `Transport.inbound` has no online check. Frames received
before `online=True` (during the 2 s + detect + validate window) or after an IOError are
dropped.

**KT/Columba path:** `processIncoming` (rns-interfaces `Interface.kt:259-266`)
**`if (!online.value || detached) return`** (silent) → `onPacketReceived` → Kotlin
`Transport.inbound` (rns-core `Transport.kt:2511-2550`), which drops on:
- Transport not started or paused.
- **`raw.size < 19`** (`HEADER_MIN_SIZE`).
- IFAC mismatch. Columba's RNode interface has **no IFAC** (the constructor takes no IFAC
  parameters), so **any packet with header bit 0x80 set is silently dropped**.
- `Packet.unpack` failure.

**Diagnostic tip.** `rxb` (and KT `rxBytes`) is incremented *before* Transport sees the frame.
In `rnstatus`:
- RX bytes rise but nothing arrives → the drop is in D3-D11. Run rnsd with `-vvv` or more to
  see the DEBUG "Protocol violation"/"IFAC violation" lines.
- RX bytes stay at 0 → the frame never got through the readLoop (framing, timeout, or not
  online).

### 3.5 Most likely causes of "host received it but dropped it" (inferred, ranked)

1. **The on-air RNode header byte was not stripped, or split packets were not reassembled.**
   RNode puts a 1-byte header in front of every LoRa frame: high nibble = random sequence,
   bit 0 = `FLAG_SPLIT` (FW `Framing.h:107-108`, `RNode_Firmware.ino:363-440`). The device
   must:
   - read and drop that byte,
   - join two frames with the same sequence and the split flag (payload up to 508 bytes),
   - send only the reassembled Reticulum packet in `CMD_DATA`.

   If the header byte is left in, bit 7 is set about half the time (dropped by D5, or by
   Columba's IFAC check). The rest of the time the packet is shifted by one byte (dropped by D7,
   D8 or D9). Both cases are completely silent at the default log level. This matches the
   reported symptom exactly. TX would still work if the device adds the header correctly on
   transmit.
2. The interface never reached `online` (section 2 mismatch, or 200/250 ms serial timing on
   Python). D11, or KT `processIncoming`.
3. Frames written without a leading FEND after a data frame, or a non-zero port nibble in the
   command byte (3.1 items 1 and 2).
4. Debug text on the same stream, unsolicited `CMD_STAT_RX/TX`, or `CMD_ERROR 0x04` breaking
   the readLoop (3.1 items 7 and 8, 3.3).
5. Gaps over 100 ms inside a frame on desktop serial (3.1 item 6).

---

## 4. Flow control and TX pacing

Python `process_outgoing` (PY-D:712-734) only transmits when `online` is True:
- If `interface_ready` is True: when `flow_control` is on it first sets `interface_ready=False`.
  It then writes the frame `C0 00 <escaped packet> C0` (the host escapes `DB` first, then `C0`;
  PY-D:107-111).
- Otherwise the packet goes into `packet_queue`.
- `CMD_READY` (any frame `C0 0F xx C0`) calls `process_queue()` (PY-D:739-745): it pops one
  queued packet and sends it, or sets `interface_ready=True`.
- `flow_control` **defaults to False** in rnsd (PY-D:156). Without it the host writes packets
  back-to-back, with no pacing at all.

**Columba uses `flowControl = true` for USB** (and false for BLE/TCP;
`RNodeConnectionHelper.kt:48`). KT:755-799 behaves like Python: after each TX, every further
packet is queued until the device sends `CMD_READY`.
- Stock firmware **never sends CMD_READY on its own**. It replies `C0 0F 01 C0` (ready) or the
  not-ready form only when the *host* sends `CMD_READY` (FW `RNode_Firmware.ino:1003-1008`),
  and no host does that.
- So with stock behaviour Columba-over-USB would stall TX after the first packet (inferred
  from the code; not tested).
- **Recommendation:** send `C0 0F 01 C0` whenever a transmission finishes and the TX queue has
  room.
  - This is harmless to rnsd: with flow control off, the queue is always empty, so
    `process_queue` just sets ready=True.
  - Don't spam it. Each one releases exactly one queued packet.

Max frame size the host sends:
- Reticulum MTU is 500, plus IFAC up to 64 bytes if configured (default RNode IFAC size 8).
- The host never sends more than HW_MTU 508 + IFAC; in practice ≤ 508.
- Escaped on the wire the worst case is about 2×. Size device RX buffers for at least
  `3 + 2·508` bytes. The device must also split anything > 254 payload bytes into two LoRa
  frames (stock: 255 single-frame MTU including the header).

Over BLE the host chunks writes:
- PY-D: `max_write_without_response_size`, with `response=False` (PY-D:1373-1376).
- PY-A: chunks of `mtu-5` (PY-A:1727-1740, 1858-1866).
- Columba: chunks of `MTU-3`, waiting for each `onCharacteristicWrite`
  (`BluetoothLeConnection.kt:452-496`).

KISS frames are therefore split across GATT writes, and the device must treat the RX
characteristic as a byte stream.

---

## 5. Keepalives and liveness

| Host | Mechanism | Device obligation |
|---|---|---|
| PY-D serial/BLE | none. A dead port surfaces as an exception (BLE disconnect → `is_open` False → readLoop ends → reconnect) | none |
| PY-D TCP | when no write for 3.5 s (`ACTIVITY_KEEPALIVE = 6.0-2.5`), sends `detect()` (PY-D:1152-1155, 1454-1459). Socket uses TCP keepalive (idle 5 s, interval 2 s, 12 probes) and TCP_USER_TIMEOUT 24 s (PY-D:1461-1464, 1516-1521). EOF → `connected=False` → reconnect | answer detect; keep the TCP stack ACKing |
| PY-A (all transports) | if no port I/O for 3 s (`PORT_IO_TIMEOUT`, PY-A:267), sends `detect()`. If more than 9 s, raises "became unresponsive" (PY-A:1502-1503). `write_mux` refreshes `last_port_io` on every write (PY-A:600-611), so in practice the 9 s case only fires when writes fail | answer detect within 3 s |
| KT TCP | `activityKeepaliveMs = 3500` → `detect()` when idle (KT:801-809; `RNodeConnectionHelper.kt:49`). Socket `soTimeout` 500 ms, TCP keepalive on | answer detect |
| KT USB/BLE | none. An EOF from the pipe (BLE disconnect closes `pipedOut`) ends the readLoop, and the interface goes offline (KT:461-464, 728-731) | none |

Reconnect timing:
- PY-D retries every 5 s.
- PY-A retries every 5 s, but **never again once `hw_errors` is non-empty**.
- Columba's RNodeRecoveryHelper restarts the interface.

A reconnect always runs the full detect and config sequence again, so the device must handle
`detect` and config commands at any time, including while it is already online.

On detach, Python sends `C0 41 00 C0` (only if display), then `C0 06 00 C0` and
`C0 0A FF C0` (PY-D:1191-1210). KT sends `C0 06 00 C0` and `C0 0A FF C0`.

---

## 6. Columba specifics

- **Driver:** reticulum-kt `network.reticulum.interfaces.rnode.RNodeInterface` (pure Kotlin),
  **not** Python RNS. Frames go to the Kotlin Transport (`RNodeConnectionHelper.kt:65-71`).
- **USB** (`KotlinUSBBridge.kt:575-655`):
  - Uses usb-serial-for-android, the first port of the device, 115200 8N1, DTR=1 and RTS=1.
  - Received data goes into a `PipedInputStream` (8 KB) that the readLoop reads 1 byte at a
    time.
  - The device is matched by VID/PID or deviceId. `res/xml/usb_device_filter.xml` lists the
    VID/PIDs that auto-launch the app.
  - Flow control is on (section 4).
- **BLE** (`reticulum/.../call/rnode/BluetoothLeConnection.kt`):
  - Nordic UART Service. Service `6e400001-b5a3-f393-e0a9-e50e24dcca9e`. RX (host→device,
    write) `6e400002-...`. TX (device→host) `6e400003-...`. CCCD `00002902-...` (:49-53).
  - Connects with `connectGatt(..., TRANSPORT_LE)`. Then `requestMtu(512)`; if no MTU callback
    arrives in 2 s it continues anyway with service discovery. Then it writes the CCCD with
    `ENABLE_NOTIFICATION_VALUE`, i.e. **notifications, not indications** (:259-366).
  - If the CCCD is missing it continues anyway. Service discovery plus CCCD must finish within
    15 s; it tries 3 times (:55-58, 156-195).
  - Writes use `writeCharacteristic` with the characteristic's default write type. On Android
    that becomes write-without-response if the characteristic advertises
    WRITE_NO_RESPONSE, otherwise write-with-response. It waits up to 5 s for
    `onCharacteristicWrite` per chunk, and the chunk size is MTU−3 (:448-496).
  - Received notifications go into an 8 KB `PipedInputStream`.
  - **Bonding is not required by the runtime connection.** It looks up `bondedDevices` by exact
    address first. Otherwise it scans with a **ScanFilter on the NUS service UUID** and matches
    `address == cfg` or `name == cfg` (:114-131, 197-252). If a characteristic needs
    encryption, Android pairs on demand.
  - Discovery and wizard (`app/.../viewmodel/RNodeWizardViewModel.kt:1068-1110`,
    `DeviceClassifier.kt:70-78`): the scan filter is the NUS UUID, and **the device name must
    start with `"RNode "`** to be listed. The wizard can bond via `createBond(TRANSPORT_LE)`
    and supports "pair via USB": it sends `C0 46 02 C0` (`CMD_BT_CTRL` pairing mode) and
    expects a PIN reply (RNodeWizardViewModel.kt:1844-1955).
  - Device requirements:
    - Advertise the NUS service UUID in the advertising data (or scan response).
    - Use a name starting "RNode ".
    - TX characteristic with **Notify**.
    - RX characteristic with Write **and** Write Without Response.
    - Accept a 512 MTU request.
- **TCP:** port **7633** by default (`ReticulumConfig.kt:252`). The socket uses
  `tcpNoDelay`, keepalive and `soTimeout 500` (`RNodeConnectionHelper.kt:122-131`). Detect
  keepalive every 3.5 s when idle.
- **Kotlin-specific acceptance:**
  - Detect gets 5 s.
  - The FW version is not enforced.
  - Validation is skipped for missing echoes but includes CR.
  - Packets under 19 bytes are dropped.
  - No IFAC.
  - The interface must be online (about 3.7 s or more after start).

---

## 7. Desktop vs Android vs older Python: differences that matter to a device

| Aspect | PY-D 1.6.0 (rnsd) | PY-OLD 1.2.9 | PY-A 1.6.0 (Sideband) | KT (Columba) |
|---|---|---|---|---|
| Detect wait, serial | fixed 0.2 s after 2.0 s settle | same | fixed 0.2 s | 0.5 s settle + poll up to 5 s |
| Detect wait, BLE/TCP | poll 5 s | same | poll 5 s | 5 s |
| FW version required to arrive | no | no | **yes** | no |
| FW < 1.52 | **process exit** | process exit | hw_error, gives up permanently | warning only |
| Config pacing | burst | burst | 150 ms per frame | 150 ms per frame |
| Validate wait | 0.25 s serial / 1.0 s BLE / 1.5 s TCP | same | 1.0 s (2.0 s ESP32) | 2.0 s |
| Missing echo | fails (except freq) | same | fails | skipped |
| CR checked | no | no | no | **yes** |
| Partial-frame timeout | 100 ms serial / 1250 ms BLE / 1500 ms TCP | same | 200 ms serial / 1500 ms others | 1250 ms (TCP only in practice) |
| Read polling | 1 byte per call, 80 ms sleep when idle | same | bulk read, no sleep on USB | blocking 1 byte |
| Online gate on RX | Transport `_inbound` (TR:2013) | **none** | same as PY-D | `processIncoming` |
| RSSI/SNR attach | async from queue | sync, then cleared | async, inbound on a new thread per packet (PY-A:1057-1062) | sync, then cleared |
| Idle keepalive | TCP only, 3.5 s | TCP only | all transports, 3 s | TCP only, 3.5 s |
| Gives up permanently | never | never | on any `hw_errors` | never (app-level recovery) |
| BLE stack | bleak. Needs **bonded** device + NUS UUID in adv + name prefix "RNode " (or exact name/addr). Writes without response | same (no BLE-detect teardown) | python-for-android `able`. **Paired** devices only (LE/dual), name prefix "RNode " or configured name/addr. MTU 512 must succeed within 7 s or permanent `ERROR_INVALID_BLE_MTU` | see section 6 |
| Classic BT SPP | no | no | yes (RFCOMM UUID 00001101-..., paired, name "rnode ...") | no |
| TCP port | 7633 | 7633 | 7633 | 7633 (configurable) |

---

## 8. Device checklist (derived from all of the above)

1. Reply to `C0 08 73 C0` with `C0 08 46 C0` within **≈100 ms**. Also reply `C0 50 01 xx C0`
   (xx ≥ 0x34, i.e. ≥1.52), `C0 48 70|80 C0` and `C0 49 .. C0`. Accept both shared and doubled
   FENDs.
2. Echo every config command with the exact value applied: freq u32, bw u32 (the host's
   value), txp byte, sf, cr, state `01`, alocks u16. On serial, finish within about 150 ms of
   receiving each command.
3. For each received LoRa packet:
   - Strip the 1-byte RNode header and reassemble split frames (≤ 508 bytes).
   - Then send `C0 23 rssi C0 C0 24 snr C0 C0 00 <escaped packet> C0`, all in one contiguous
     write.
   - Never put a port nibble in the command byte. Never send empty or over-508 payloads.
4. Never send `CMD_STAT_RX`/`CMD_STAT_TX` unsolicited. Never send `CMD_ERROR` 0x01-0x04 unless
   you actually want the host to reset the link. Never send `C0 55 F8 C0` while platform=ESP32
   unless you really rebooted.
5. No log text on the KISS transport.
6. Send `C0 0F 01 C0` after each completed TX (needed by Columba USB flow control).
7. Answer `detect` at any time, including periodically (3-3.5 s) and as part of reconnects.
8. BLE:
   - NUS UUIDs, advertise the service UUID, name "RNode …".
   - Notify on 6e400003, Write + WriteNoResponse on 6e400002.
   - Support MTU 512 and allow bonding (required by rnsd/bleak and by Sideband).
9. TCP: listen on 7633.
