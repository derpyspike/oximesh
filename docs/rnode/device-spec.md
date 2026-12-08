# RNode device-side host-link specification (for a from-scratch no_std reimplementation)

Written 2026-12-03 (checked with `date`).

## 0. Sources and citation conventions

| Tag | Tree | Version |
|---|---|---|
| (none) | `/home/j/src/RNode_Firmware` (Mark Qvist, primary reference) | git `180207a`, reports firmware 1.85 (`MAJ_VERS 0x01`, `MIN_VERS 0x55`, Config.h:22-23) |
| `RNS:` | `/home/j/src/reticulum/reticulum-upstream/RNS/Interfaces/RNodeInterface.py` (host side, only used to say what a host checks) | RNS 1.2.9, git `6c989eb38` |
| `rnodeconf:` | `/home/j/src/reticulum/reticulum-upstream/RNS/Utilities/rnodeconf.py` | same |
| `mR:` | `/home/j/forgejo/microReticulum_Firmware` (fork, only for differences) | git `592c826`, reports 1.86 (`MIN_VERS 0x56`, mR:Config.h:25) |

Citations are `file:line`. `ino` = `RNode_Firmware.ino`. Where code is board-specific, the SX1262 path on
ESP32 (S3) and nRF52840 is described. Things that look like bugs in the reference are marked **[QUIRK]** so
you can decide whether to copy them; hosts do not depend on any of them unless stated.

---

## 1. KISS framing

### 1.1 Special bytes (Framing.h:19-22)

| Name | Value | Meaning |
|---|---|---|
| FEND | 0xC0 | frame delimiter |
| FESC | 0xDB | escape |
| TFEND | 0xDC | escaped FEND (FESC TFEND -> 0xC0) |
| TFESC | 0xDD | escaped FESC (FESC TFESC -> 0xDB) |

Frame = `FEND <cmd> <payload, escaped> FEND`. There is no port nibble: the command byte is used raw
(`CMD_DATA = 0x00`). Adjacent frames may share a single FEND (RNS's detect burst does exactly that,
RNS:484). All multi-byte integers on the link are **big-endian** (e.g. ino:824, Utilities.h:934-937).

### 1.2 Command byte table (Framing.h:24-116, all values)

| Name | Hex | Direction / meaning |
|---|---|---|
| CMD_UNKNOWN | 0xFE | parser sentinel, never sent |
| CMD_DATA | 0x00 | packet payload (both directions) |
| CMD_FREQUENCY | 0x01 | set/query frequency, u32 Hz |
| CMD_BANDWIDTH | 0x02 | set/query bandwidth, u32 Hz |
| CMD_TXPOWER | 0x03 | set/query TX power, u8 dBm |
| CMD_SF | 0x04 | set/query spreading factor |
| CMD_CR | 0x05 | set/query coding rate (denominator 5..8) |
| CMD_RADIO_STATE | 0x06 | radio on/off/query |
| CMD_RADIO_LOCK | 0x07 | query "radio locked" (config incomplete) |
| CMD_DETECT | 0x08 | detect handshake |
| CMD_IMPLICIT | 0x09 | implicit-header length |
| CMD_LEAVE | 0x0A | host leaving |
| CMD_ST_ALOCK | 0x0B | short-term airtime limit |
| CMD_LT_ALOCK | 0x0C | long-term airtime limit |
| CMD_PROMISC | 0x0E | promiscuous mode |
| CMD_READY | 0x0F | queue-ready query / answer |
| CMD_STAT_RX | 0x21 | RX packet counter |
| CMD_STAT_TX | 0x22 | TX packet counter |
| CMD_STAT_RSSI | 0x23 | last packet RSSI |
| CMD_STAT_SNR | 0x24 | last packet SNR |
| CMD_STAT_CHTM | 0x25 | channel time / airtime / load / noise floor |
| CMD_STAT_PHYPRM | 0x26 | PHY parameters (symbol time, preamble, CSMA slot, DIFS) |
| CMD_STAT_BAT | 0x27 | battery state + percent |
| CMD_STAT_CSMA | 0x28 | contention-window band/min/max |
| CMD_STAT_TEMP | 0x29 | temperature (+120 offset) |
| CMD_BLINK | 0x30 | blink LED n times |
| CMD_RANDOM | 0x40 | one random byte |
| CMD_FB_EXT | 0x41 | external framebuffer enable/disable/query |
| CMD_FB_READ | 0x42 | read 512-byte framebuffer |
| CMD_FB_WRITE | 0x43 | write one framebuffer line |
| CMD_FB_READL | 0x44 | defined, **not handled** anywhere |
| CMD_DISP_INT | 0x45 | display intensity |
| CMD_BT_CTRL | 0x46 | Bluetooth off/on/pairing |
| CMD_BOARD | 0x47 | board model byte |
| CMD_PLATFORM | 0x48 | platform byte |
| CMD_MCU | 0x49 | MCU byte |
| CMD_FW_VERSION | 0x50 | firmware version |
| CMD_ROM_READ | 0x51 | dump 200-byte EEPROM info/config area |
| CMD_ROM_WRITE | 0x52 | write one EEPROM byte |
| CMD_CONF_SAVE | 0x53 | persist radio config (TNC mode) |
| CMD_CONF_DELETE | 0x54 | delete persisted radio config |
| CMD_RESET | 0x55 | reset (arg 0xF8); also sent by device at boot |
| CMD_DEV_HASH | 0x56 | device hash (32 B) |
| CMD_DEV_SIG | 0x57 | store device signature (64 B) |
| CMD_FW_HASH | 0x58 | store target firmware hash (32 B) |
| CMD_UNLOCK_ROM | 0x59 | erase EEPROM (arg 0xF8) |
| CMD_HASHES | 0x60 | read hashes (subtype 1..4) |
| CMD_FW_UPD | 0x61 | firmware-update-mode flag |
| CMD_BT_PIN | 0x62 | device->host: BLE pairing PIN (u32) |
| CMD_DISP_ADDR | 0x63 | display I2C address |
| CMD_DISP_BLNK | 0x64 | display blanking timeout |
| CMD_NP_INT | 0x65 | NeoPixel intensity |
| CMD_DISP_READ | 0x66 | read display buffers (1024 B) |
| CMD_DISP_ROT | 0x67 | display rotation |
| CMD_DISP_RCND | 0x68 | display recondition |
| CMD_DIS_IA | 0x69 | disable interference avoidance |
| CMD_WIFI_MODE | 0x6A | WiFi off/STA/AP |
| CMD_WIFI_SSID | 0x6B | SSID |
| CMD_WIFI_PSK | 0x6C | PSK |
| CMD_CFG_READ | 0x6D | dump 256-byte config sector (ESP32 WiFi) |
| CMD_WIFI_CHN | 0x6E | WiFi channel |
| CMD_BT_UNPAIR | 0x70 | delete BLE bonds |
| CMD_LOG | 0x80 | defined, unused in reference (used by mR, see §10) |
| CMD_TIME | 0x81 | defined, unused |
| CMD_MUX_CHAIN | 0x82 | defined, unused |
| CMD_MUX_DSCVR | 0x83 | defined, unused |
| CMD_WIFI_IP | 0x84 | static IP (4 B) |
| CMD_WIFI_NM | 0x85 | netmask (4 B) |
| CMD_ERROR | 0x90 | device->host error, 1-byte code |

Sub-values: `DETECT_REQ 0x73`, `DETECT_RESP 0x46` (Framing.h:99-100); `RADIO_STATE_OFF 0x00`, `ON 0x01`
(Framing.h:102-103); `ROM_UNLOCK_BYTE 0xF8`, `CMD_RESET_BYTE 0xF8` (Framing.h:90,92).
Error codes (Framing.h:110-116): `ERROR_INITRADIO 0x01`, `ERROR_TXFAILED 0x02`, `ERROR_EEPROM_LOCKED 0x03`,
`ERROR_QUEUE_FULL 0x04` (never emitted, see §3.4), `ERROR_MEMORY_LOW 0x05`, `ERROR_MODEM_TIMEOUT 0x06`.

There is **no** `CMD_INTERFACES` (0x71) or per-interface data commands (`CMD_INT1_DATA 0x10` …) in either
firmware; those exist only in RNS's `RNodeMultiInterface.py:77-82` for other multi-radio firmwares.

### 1.3 Sizes (Config.h:59-63, Boards.h)

| Constant | Value | Use |
|---|---|---|
| MTU | 508 | max packet payload host<->device (2 x 254) |
| SINGLE_MTU | 255 | max LoRa frame incl. 1-byte RNode header |
| HEADER_L | 1 | RNode OTA header |
| MIN_L | 1 | min packet length accepted for TX |
| CMD_L | 64 | max collected argument bytes for non-data commands |
| CONFIG_UART_BUFFER_SIZE | 6144 (T-Echo 32768) | host->device byte FIFO (Boards.h:728,773,827; ESP32 209) |
| CONFIG_QUEUE_SIZE | 6144 | TX ring buffer bytes (Boards.h:729,774,828; ESP32 210) |
| CONFIG_QUEUE_MAX_LENGTH | 200 | max queued TX packets |
| MODEM_QUEUE_SIZE | 8 | RX packets between radio ISR and main loop (ino:45) |

RNS caps a received data frame at `HW_MTU = 508` bytes (RNS:195, RNS:767); do not send larger.

### 1.4 Parser state machine (`serial_callback`, ino:765-1343)

State: `IN_FRAME`, `ESCAPE`, `command`, `frame_len` (Framing.h:119-122), `cmdbuf[64]` (Config.h:168).
Per incoming byte `b`, in this priority order:

1. `IN_FRAME && b==FEND && command==CMD_DATA` -> end of a data frame: `IN_FRAME=false`, commit the queued
   bytes as one TX packet (ino:766-783, details §5.1).
2. else `b==FEND` -> start a new frame: `IN_FRAME=true`, `command=CMD_UNKNOWN`, `frame_len=0` (ino:785-788).
   This is also how a non-data frame "ends": nothing happens at its closing FEND except starting a new frame.
   **[QUIRK]** `ESCAPE` is not reset here.
3. else if `IN_FRAME && frame_len < MTU` (ino:789):
   - first byte after FEND (`frame_len==0 && command==CMD_UNKNOWN`) becomes `command` (ino:791-792);
   - otherwise dispatch on `command` (ino:793-1341).

Argument handling falls in three classes:

- **Data** (`CMD_DATA`): un-escape (ino:797-804) and push straight into the TX ring buffer (ino:805-809).
  `frame_len` is never incremented for data, so frame length is not bounded by the parser; over-length
  packets are dropped later at TX time (`length <= MTU`, ino:589/628).
- **Multi-byte, escaped, collected** (FREQUENCY, BANDWIDTH, ST_ALOCK, LT_ALOCK, ROM_WRITE, FB_WRITE,
  DEV_SIG, FW_HASH, WIFI_SSID/PSK/IP/NM): un-escape, append to `cmdbuf` while `frame_len < CMD_L`, and act
  **exactly when `frame_len` reaches N** (4, 4, 2, 2, 2, 9, 64, 32, NUL-terminated, NUL-terminated, 4, 4).
  Extra bytes beyond N are collected but ignored.
- **Single-byte, NOT un-escaped** (TXPOWER, SF, CR, RADIO_STATE, DETECT, LEAVE, PROMISC, READY, BLINK,
  RANDOM, ROM_READ, CFG_READ, FW_VERSION, PLATFORM, MCU, BOARD, CONF_SAVE, CONF_DELETE, RESET, UNLOCK_ROM,
  STAT_*, RADIO_LOCK, FB_EXT, FB_READ, DISP_READ, DEV_HASH, HASHES, FW_UPD, BT_CTRL, BT_UNPAIR, WIFI_CHN,
  WIFI_MODE, IMPLICIT): the handler runs **on every byte after the command byte**, using that byte raw.
  Consequences: (a) a frame `FEND cmd FEND` with no argument does nothing, so the host always sends a dummy
  byte (RNS sends 0x00 for queries, RNS:484); (b) **[QUIRK]** a frame with two argument bytes runs the handler
  twice. (The display/NP/DIS_IA handlers do un-escape, ino:1245-1338.)

Byte source: bytes are pulled from the active transport into a FIFO by `buffer_serial()` at most
`MAX_CYCLES` bytes per main-loop pass (20 on nRF52, 10 on ESP32; ino:1861-1902), then `serial_poll()`
feeds the whole FIFO through `serial_callback` (ino:1846-1859, called from loop ino:1719-1722). Overflow
of the FIFO drops bytes silently (ino:1890-1896).

---

## 2. Host -> device commands

"Reply" means a frame the device writes back. Replies listed as "raw" are written with `serial_write`
without escaping (safe only because those values never equal 0xC0/0xDB); "escaped" use
`escaped_serial_write` (Utilities.h:824-828). A reimplementation should simply escape everything.

### 2.1 Required for RNS to bring an interface up

RNS sequence (RNS:424-468, 470-487): open port, sleep 2.0 s, start reader, send in one write
`C0 08 73 C0 50 00 C0 48 00 C0 49 00 C0` (DETECT, FW_VERSION, PLATFORM, MCU), wait (serial: 0.2 s; BLE/TCP:
poll up to 5 s), then FREQUENCY, BANDWIDTH, TXPOWER, SF, CR, [ST_ALOCK], [LT_ALOCK], RADIO_STATE=1,
wait (serial 0.25 s, BLE 2 s + 1 s, TCP 1.5 s) and validate.

| Command | Host sends | Device action | Device reply | RNS requirement |
|---|---|---|---|---|
| DETECT 0x08 | `0x73` | if arg==0x73: mark cable connected (unless BLE connected) (ino:991-995) | `C0 08 46 C0` raw (Utilities.h:1182-1187) | **Required**: `detected` must become true (RNS:1127-1131) or the port is closed (RNS:446-448) |
| FW_VERSION 0x50 | any byte | — | `C0 50 <maj> <min> C0` raw = `01 55` (Utilities.h:1189-1195) | **Required in practice**: RNS panics if < 1.52 (RNS:119-120, 643-657). If no reply arrives RNS does not check (`firmware_ok` gates nothing). |
| PLATFORM 0x48 | any | — | `C0 48 <PLATFORM> C0` raw; 0x80 ESP32, 0x70 nRF52, 0x90 AVR (Utilities.h:1197-1202, Boards.h:21-23) | Optional; RNS uses it to enable display features (RNS:451) and ESP32 reset handling (RNS:1091) |
| MCU 0x49 | any | — | `C0 49 <MCU> C0` raw; 0x81 ESP32, 0x71 nRF52 (Utilities.h:1211-1216, Boards.h:25-28) | Optional |
| FREQUENCY 0x01 | 4 B BE Hz, escaped | 0 = query; else `lora_freq=f`, apply if radio online and in host mode (ino:811-833, Utilities.h:1410-1415) | `C0 01 <u32 BE escaped> C0` (Utilities.h:931-939) | **Required**: RNS fails if `|cfg - reported| > 100 Hz` (RNS:671-673). (A missing reply passes: `r_frequency None` is tolerated.) |
| BANDWIDTH 0x02 | 4 B BE Hz, escaped | 0 = query; else `lora_bw=bw`, apply if online+host mode (ino:834-856) | `C0 02 <u32 BE escaped> C0` (Utilities.h:921-929) | **Required, exact match** (RNS:674-676) |
| TXPOWER 0x03 | 1 B dBm | 0xFF = query; else clamp (SX1262: >22 -> 22, or `PA_MAX_OUTPUT` with external PA) (ino:857-882) | `C0 03 <txp> C0` raw (Utilities.h:914-919) | **Required, exact match** (RNS:677-679). A host value above the clamp therefore fails validation. |
| SF 0x04 | 1 B | 0xFF = query; else clamp 5..12 (ino:883-894) | `C0 04 <sf> C0` raw | **Required, exact match** (RNS:680-682) |
| CR 0x05 | 1 B (5..8 = 4/5..4/8) | 0xFF = query; else clamp 5..8 (ino:895-906) | `C0 05 <cr> C0` raw | Reply used for bitrate only, not validated (RNS:819-822) |
| ST_ALOCK 0x0B | 2 B BE, escaped, units 0.01 % | `at==0` -> no limit; else `limit = at/10000`; `>= 1.0` -> no limit (ino:932-954) | `C0 0B <u16 BE escaped> C0`, `limit*10000` (Utilities.h:941-948) | Optional (sent only if configured, RNS:612-622) |
| LT_ALOCK 0x0C | same | same (ino:955-977) | `C0 0C …` (Utilities.h:950-957) | Optional |
| RADIO_STATE 0x06 | 0x00 off, 0x01 on, 0xFF query | mark cable connected (unless BLE); 0x00 `stopRadio()`; 0x01 `startRadio()`; then reply (ino:918-931). See §6. | `C0 06 <radio_online> C0` raw (Utilities.h:844-849). **For 0x01 the reply is sent twice**: once inside `startRadio()` (ino:537/547/554) and once after it (ino:930). | **Required**: must report 0x01 (RNS:683-685). This is where an unprovisioned/unvalidated device fails (§8). |
| DATA 0x00 | payload, escaped | queue for TX (§5) | none | Required |

### 2.2 Other commands RNS may send

| Command | Host sends | Device action | Reply |
|---|---|---|---|
| LEAVE 0x0A | 0xFF | unblank display, cable disconnected, reset `current_rssi/last_rssi=-292`, `last_rssi_raw=0`, `last_snr_raw=0x80`. **Does not stop the radio** (ino:909-917). RNS detach sends FB_EXT 0, RADIO_STATE 0, LEAVE (RNS:1189-1197). | none |
| RESET 0x55 | 0xF8 | hard reset (ESP.restart / NVIC_SystemReset) (ino:1013-1016, Utilities.h:377-388). RNS waits 2.25 s afterwards (RNS:560-565). | none (but the reboot emits CMD_RESET, §3.5) |
| FB_EXT 0x41 | 0xFF query, 0x00 disable, 0x01 enable | only if display (ino:1048-1059) | `C0 41 <0/1> C0`; boards without display: no reply at all (handler compiled out), though `kiss_indicate_fbstate` would send 0xFF (Utilities.h:1058-1071) |
| FB_WRITE 0x43 | 9 B escaped: line (0..63) + 8 bytes | copy to `fb[line*8]`, line clamped to 63 (ino:1060-1078) | none. RNS sends 64x64 1-bpp images this way (RNS:513-531) |
| FB_READ 0x42 | non-zero | — (ino:1079-1080) | `C0 42 <512 B escaped>` or `<FF>` without display (Utilities.h:1129-1141) |
| DISP_READ 0x66 | non-zero | — (ino:1081-1082) | `C0 66 <512 B disp_area><512 B stat_area>` escaped, or `<FF>` (Utilities.h:1143-1155) |
| READY 0x0F | any | — | `C0 0F 01 C0` if queue not full, else `C0 0F 00 C0` (ino:1003-1008, 572, Utilities.h:1157-1169). See §5.4 |
| STAT_RX 0x21 / STAT_TX 0x22 | any | — | `C0 21/22 <u32 BE escaped> C0` (Utilities.h:851-869). **[QUIRK]** `stat_rx`/`stat_tx` are never incremented anywhere, always 0 (only Config.h:173-174) |
| STAT_RSSI 0x23 | any | — | last packet RSSI frame (§3.1) |
| RADIO_LOCK 0x07 | any | recompute lock (ino:984-986) | `C0 07 <1 locked / 0 unlocked> C0` raw (Utilities.h:886-891) |
| BLINK 0x30 | n | `led_indicate_info(n)`; blocks n x 200 ms; **n=0 blinks forever (device hangs)** (ino:987-988, Utilities.h:476-486/489-500) | none |
| RANDOM 0x40 | any | — | `C0 40 <random(0xFF)> C0` raw, value 0..254 (ino:989-990, Utilities.h:1051-1056, 1417) |
| PROMISC 0x0E | 0x01 / 0x00 | set flag (ino:996-1002) | `C0 0E <0/1> C0` |
| IMPLICIT 0x09 | len | `implicit_l=len`, implicit mode iff len != 0 (ino:906-908, Utilities.h:1275-1282). Only used in promiscuous TX and `lora_receive()` | `C0 09 <len> C0` |
| BOARD 0x47 | any | — | `C0 47 <BOARD_MODEL> C0` raw (Utilities.h:1204-1209). Values Boards.h:31-123, e.g. RAK4631 0x51, T114 0x3C, T-Echo 0x44, Heltec V3 0x3A, V4 0x3F, T3S3 0x42, T-Beam Supreme 0x3D, XIAO S3 0x3E |

### 2.3 Provisioning / maintenance commands (used by `rnodeconf`, not by `RNodeInterface`)

| Command | Host sends | Device action | Reply |
|---|---|---|---|
| ROM_READ 0x51 | any | — | `C0 51 <200 B escaped> C0`: logical EEPROM addresses 0..199 (Utilities.h:1491-1516). rnodeconf waits 0.6 s (rnodeconf:1008-1020) |
| CFG_READ 0x6D | any | — | `C0 6D <256 B> C0` on ESP32 (WiFi config sector); nRF52: empty payload (Utilities.h:1502-1523) |
| ROM_WRITE 0x52 | 2 B escaped: addr, value | if info not locked (`[0x9B] != 0x73`) and `addr < 200`: write; else error (ino:1021-1035, Utilities.h:1557-1563) | none, or `C0 90 03 C0` (EEPROM locked) |
| CONF_SAVE 0x53 | any | if `hw_ready && radio_online`: store SF, CR, TXP, BW (BE), FREQ (BE), `CONF_OK=0x73`; blink 10x (2 s blocking); else warning blink 10x (ino:1044-1045, Utilities.h:1804-1825) | none |
| CONF_DELETE 0x54 | any | `CONF_OK := 0x00` (Utilities.h:1827-1829) | none |
| UNLOCK_ROM 0x59 | 0xF8 | error blink 50x (10 s), erase all EEPROM (nRF52: **formats the whole InternalFS**), reset (ino:1009-1012, Utilities.h:1831-1834, 1565-1574) | none |
| DEV_HASH 0x56 | non-zero | — (ESP32/nRF only, ino:1083-1088) | `C0 56 <32 B dev_hash escaped> C0` (Utilities.h:1074-1082) |
| DEV_SIG 0x57 | 64 B escaped | Ed25519-verify against built-in `dev_keys` over `dev_hash`; store at `dev_sig_addr` only if valid (ino:1089-1106, Device.h:89-113) | none |
| FW_HASH 0x58 | 32 B escaped | store as target firmware hash; if current firmware was not validated, reset (ino:1125-1142, Device.h:135-143) | none |
| HASHES 0x60 | 1/2/3/4 | — | `C0 60 <sub> <32 B escaped> C0`: 1 target fw hash, 2 actual fw hash, 3 bootloader hash, 4 partition-table hash (Utilities.h:1084-1126). On nRF52 3 and 4 are all-zero (never computed, Device.h:198-201) |
| FW_UPD 0x61 | 0x01 / other | sets `firmware_update_mode` (display only) (ino:1107-1112) | none |
| BT_CTRL 0x46 | 0x00 off, 0x01 on, 0x02 pairing | off: `bt_stop` + persist; on: `bt_start` + persist; 0x02: start if off, then enable pairing unless connected (ino:1221-1238) | pairing -> `CMD_BT_PIN` (§3.6) |
| BT_UNPAIR 0x70 | 0x01 | ESP32: remove all bonds; nRF52: no-op (ino:1239-1242, Bluetooth.h:211-218, 608) | none |
| DISP_INT 0x45 | u8 | intensity, persist ADDR_CONF_DINT (ino:1243-1257) | none |
| DISP_ADDR 0x63 | u8 | persist ADDR_CONF_DADR (ino:1258-1272) | none |
| DISP_BLNK 0x64 | u8 seconds, 0 = off | persist ADDR_CONF_BSET/DBLK (ino:1273-1286, Utilities.h:1740-1751) | none |
| DISP_ROT 0x67 | 0..3 | persist ADDR_CONF_DROT **and reset** (Utilities.h:1753-1760) | none |
| DISP_RCND 0x68 | >0 | start display reconditioning (ino:1312-1324) | none |
| NP_INT 0x65 | u8 | NeoPixel intensity, persist (ino:1325-1340, Utilities.h:1768-1771) | none |
| DIS_IA 0x69 | u8 | persist `ADDR_CONF_DIA = (v>0 ? 1 : 0)` **and reset** (ino:1301-1311, Utilities.h:1762-1766). At boot `avoid_interference = (byte == 0x00)` (ino:287-295), so an erased EEPROM (0xFF) means **avoidance OFF** until a host writes 0x00 |
| WIFI_MODE 0x6A | 0 off / 1 STA / 2 AP | persist, re-init WiFi (ESP32 with WiFi only, ino:1147-1154) | none |
| WIFI_SSID 0x6B / WIFI_PSK 0x6C | string + 0x00 terminator | on the 0x00 byte, store up to 32 bytes zero-padded to 33 in config sector (ino:1155-1192) | none |
| WIFI_CHN 0x6E | 1..13 | persist (ino:1143-1146) | none |
| WIFI_IP 0x84 / WIFI_NM 0x85 | 4 B | persist (ino:1193-1220) | none |

---

## 3. Device -> host frames (unsolicited or side effects)

### 3.1 Received packets: RSSI, SNR, DATA

For every received packet the device writes **three frames in this order**: STAT_RSSI, STAT_SNR, DATA
(ESP32 ino:1660-1671, nRF52 ino:1679-1692). RNS attaches them to the next DATA frame and clears them after
(RNS:701-706).

| Frame | Encoding |
|---|---|
| `C0 23 <rssi_b> C0` | `rssi_b = (uint8)(last_rssi + 157)`, escaped (Utilities.h:871-877, `rssi_offset = 157` Config.h:79). Host: `rssi_dBm = rssi_b - 157` (RNS:115, 877-878). |
| `C0 24 <snr_b> C0` | raw SX1262 `GetPacketStatus` SNR byte, escaped (Utilities.h:879-884, sx126x.cpp:504-508). Host: `snr_dB = int8(snr_b) * 0.25` (RNS:879-881). |
| `C0 00 <payload escaped> C0` | reassembled payload without the RNode header (ino:313-343). |

SX1262 RSSI source: `GetPacketStatus` (0x14) byte 0 `RssiPkt`, `rssi = -RssiPkt/2` (sx126x.cpp:486-494; the
ESP32 ISR path uses the overload at :496-502 which skips the LNA-gain correction). For split packets only the
second frame's RSSI/SNR is reported on ESP32/nRF52 (values are read when the packet is complete; nRF52 even
reads them later in the main loop, ino:1686-1688, so they can belong to a newer frame — **[QUIRK]**).
Initial/after-LEAVE sentinels: `last_rssi=-292`, `last_snr_raw=0x80` (Config.h:157-159, ino:913-916).

### 3.2 CMD_STAT_CHTM (0x25), 11 payload bytes, all escaped (Utilities.h:959-983)

| Offset | Size | Field | Encoding | Host decode (RNS:923-976) |
|---|---|---|---|---|
| 0 | u16 BE | short-term airtime | `airtime * 10000` | /100 -> percent |
| 2 | u16 BE | long-term airtime | `longterm_airtime * 10000` | /100 -> percent |
| 4 | u16 BE | short-term channel load | `total_channel_util * 10000` | /100 -> percent |
| 6 | u16 BE | long-term channel load | `longterm_channel_util * 10000` | /100 -> percent |
| 8 | u8 | current RSSI | `current_rssi + 157` | -157 |
| 9 | u8 | noise floor | `noise_floor + 157` | -157 |
| 10 | u8 | interference | `0xFF` if none, else `current_rssi + 157` | 0xFF -> None |

When: from `update_airtime()` (ino:712), which runs (a) about once per second while the radio is online
(every `UTIL_UPDATE_INTERVAL = 1000/3 = 333` status samples of 3 ms, ino:1453-1468, Config.h:176-180) and
(b) after every TX burst (ino:606, 644). Definitions in §5.3. **[QUIRK]** before the noise floor is sampled
`noise_floor = -292` (Config.h:155) so byte 9 is `(uint8)(-135) = 0x79`.

### 3.3 Other stat frames

| Frame | Payload | When |
|---|---|---|
| STAT_PHYPRM 0x26 | 12 B, six u16 BE escaped: symbol time in µs (`lora_symbol_time_ms*1000`), symbol rate (baud), preamble symbols, preamble time ms, CSMA slot ms, DIFS ms (Utilities.h:996-1014; RNS:978-1007) | from `setPreamble()` inside `updateBitrate()`, i.e. whenever SF, CR or BW is (re)applied **while the radio is online** (Utilities.h:1226-1273). `startRadio()` therefore emits it three times (BW, SF, CR; ino:525-528). |
| STAT_CSMA 0x28 | 3 B escaped: `cw_band`, `cw_min`, `cw_max` (Utilities.h:985-994; RNS:1008-1031) | only when the CW band changes (ino:1614-1619) |
| STAT_BAT 0x27 | 2 B escaped: state (0 unknown, 1 discharging, 2 charging, 3 charged; Config.h:215-218), percent (u8) (Utilities.h:1016-1024; RNS:1032-1050) | boards with PMU: every 5th PMU update at 1 Hz = every 5 s (Power.h:185-193, 391-398) |
| STAT_TEMP 0x29 | 1 B: `temp_C + 120` (Utilities.h:1026-1037, Power.h:18; RNS:1051-1063, host accepts -30..90) | ESP32 with PMU temp sensor only, with STAT_BAT |

### 3.4 CMD_ERROR 0x90 (`C0 90 <code> C0` raw, Utilities.h:837-842)

| Code | Emitted when | RNS reaction |
|---|---|---|
| 0x01 INITRADIO | `LoRa->begin()` failed in `startRadio()` (ino:512-519). Then `led_indicate_error(0)` **loops forever** (Utilities.h:391-418) | IOError -> interface torn down, reconnect (RNS:1073-1076, 1155-1172) |
| 0x02 TXFAILED | `transmit()` while radio offline (ino:762); or after a modem timeout (ino:731-732, 745-746) | IOError (RNS:1077-1079) |
| 0x03 EEPROM_LOCKED | ROM_WRITE on locked EEPROM / addr >= 200 (Utilities.h:1561) | **IOError ("Unknown hardware failure")**, RNS:1086-1088 |
| 0x04 QUEUE_FULL | never emitted (grep: no call site) | would be IOError |
| 0x05 MEMORY_LOW | RX `malloc` failed in ISR (ino:465); reported from loop (ESP32 only if free heap < 8192) (ino:1746-1756) | logged only (RNS:1080-1082) |
| 0x06 MODEM_TIMEOUT | TX-done not seen within 20 s (sx126x.h:17, sx126x.cpp:401-429); always followed by 0x02 and a **hard reset** (ino:729-749) | logged (RNS:1083-1085), then the 0x02 kills the interface |

Implementation note: any code other than 0x05/0x06 makes RNS drop the interface.

### 3.5 CMD_RESET at boot

ESP32/nRF52 write `C0 55 F8 C0` near the end of `setup()` (ino:268-280, Utilities.h:830-835), on whichever
transport is active at that moment (usually USB). RNS treats this as "device reset while online" only when
`platform == ESP32` (RNS:1089-1094).

### 3.6 CMD_BT_PIN 0x62

`C0 62 <u32 BE escaped> C0` (Utilities.h:1039-1049). nRF52: sent when pairing is enabled (Bluetooth.h:593-606).
ESP32 BLE: sent from the passkey-notify callback (Bluetooth.h:241-251).

### 3.7 CMD_READY

Never sent unsolicited by the reference; only as the answer to a host READY query (only call sites ino:1005,
1007). See §5.4.

---

## 4. Over-the-air format (SX1262 path)

### 4.1 RNode header (1 byte, first byte of every LoRa frame)

- High nibble: sequence number, `random(256) & 0xF0` per packet (ino:720). `packetSequence = header >> 4`
  (Utilities.h:1222-1224). `NIBBLE_SEQ 0xF0` (Framing.h:105).
- Low nibble flags: bit 0 = `FLAG_SPLIT 0x01` (Framing.h:106-107, Utilities.h:1218-1220). Other bits 0.
- Not present in promiscuous mode (raw frames both ways).

### 4.2 Transmit / split (ino:716-763)

- `size > SINGLE_MTU - HEADER_L` (i.e. > 254) -> set split flag (ino:721).
- Write header, then payload bytes. When a split packet's frame reaches 255 bytes, `endPacket()`, start a new
  frame and write the **same header** again (ino:729-741). Result for 255..507 bytes: frame 1 = hdr + 254 B,
  frame 2 = hdr + rest. The two frames go out back-to-back with no CSMA between them.
- **[QUIRK]** exactly 508 bytes produces a third frame containing only the header (frame 2 reaches 255 on the
  last byte, then a new frame is begun and ended with 1 byte). Receivers must tolerate a lone 1-byte split frame.
- Max payload: 508 (MTU). Larger queued packets are silently discarded (ino:589, 628).
- Promiscuous TX: no header, truncated to 255, implicit header if `implicit` (ino:753-760).

### 4.3 Receive / reassembly (`receive_callback`, ino:359-506)

Called from the DIO1 ISR on RxDone without CRC error (sx126x.cpp:789-803; CRC-error packets are dropped
silently). Read header, then with `seq` (initially `SEQ_UNSET 0xFF`, Config.h:160):

| Condition | Action |
|---|---|
| split && seq==UNSET | `read_len=0`, `seq=sequence`, buffer payload (first half) (ino:374-391) |
| split && seq==sequence | append, `seq=UNSET`, packet ready (ino:393-404) |
| split && seq!=sequence | discard buffer, treat as a new first half (ino:406-423) |
| not split | if a half was pending, discard it; buffer payload; ready (ino:425-448) |

- No timeout: a lone first half waits until the next frame arrives.
- Buffer bound `read_len < MTU` (ino:347, 352).
- **[QUIRK]** a stale half followed by an unrelated split frame with the same nibble (1/16) is joined and
  delivered corrupted; RNS drops it at the crypto layer.
- ESP32/nRF52: the completed packet is `malloc`ed and posted to an 8-deep FreeRTOS queue; the main loop
  dequeues and sends RSSI, SNR, DATA (ino:462-481, 1659-1692). Queue full -> silently dropped; malloc failure ->
  ERROR_MEMORY_LOW.
- **[QUIRK]** promiscuous RX on ESP32/nRF52 only sets `packet_ready` (ino:502-503) and nothing in the loop
  reads it, so promiscuous mode delivers nothing to the host on these platforms.

### 4.4 Modem settings (sx126x.cpp)

| Setting | Value | Citation |
|---|---|---|
| Packet type | LoRa | :188-192 |
| Sync word | registers 0x0740/0x0741 = **0x14, 0x24** (hard-coded; LoRa "private" word, equal to SX127x 0x12, sx127x.cpp:73) | :764-770, :84 |
| Header | explicit (implicit only for promisc/IMPLICIT) | :809-810, :379-399, :596-618 |
| CRC | on (`enableCrc()` in `begin()` and `startRadio()`) | :337, ino:531, :807 |
| IQ | standard (not inverted) | :271 |
| Preamble | `lora_preamble_symbols` (16-bit field), see below | :262-276, :759-762 |
| LDRO | on iff `long((1<<sf) / (bw_hz/1000)) > 16` with **integer** division | :725-729 |
| CR | `setCodingRate4(denominator)` -> register value `denominator-4` (1..4) | :751-757 |
| BW mapping | host Hz rounded **up** to next supported: <=7.8k 0x00, <=10.4k 0x08, <=15.6k 0x01, <=20.8k 0x09, <=31.25k 0x02, <=41.7k 0x0A, <=62.5k 0x03, <=125k 0x04, <=250k 0x05, else 0x06 (500k) | :734-749 |
| Frequency | `RfFreq = (uint32)(f / (32e6 / 2^25))`; read-back returns the cached Hz value, so echoes are exact | :681-696 |
| Image calibration | at `begin()` only: 430-440, 470-510, 779-787, 863-870, 902-928 MHz bands; outside these `{0,0}` is sent | :301-310 |
| TX power | `SetPaConfig(0x04, 0x07, 0x00, 0x01)`, clamp -9..22, `SetTxParams(level, ramp 0x02 = 40 µs)`, TxClamp workaround reg 0x08D8 `|= 0x1E`, OCP reg 0x08E7 = `OCP_TUNED` (0x18 default, Boards.h:921-925) | :653-677 |
| LNA | reg 0x08AC = 0x96 (boosted gain) | :338 |
| TCXO | DIO3 at 3.3 V (RAK4631, Heltec V3, XIAO S3) else 1.8 V, timeout 0x0000FF (~4 ms) | :627-648 |
| RF switch | `SetDio2AsRfSwitchCtrl(1)` if `DIO2_AS_RF_SWITCH` (RAK4631, Heltec V3/V4, T114, T3S3, T-Beam Supreme, XIAO S3; not T-Echo); RAK4631 additionally drives RXEN pin 37 high (never lowered) | :328-334, :184-186, Boards.h:724-740 |
| RX | continuous (`SetRx(0xFFFFFF)`) | :596-618 |
| IRQ | `SetDioIrqParams(irq=0xFFFF, DIO1=RxDone, DIO2=0, DIO3=0)`; interrupt on DIO1 rising | :567-594 |
| Buffer base | TX 0, RX 0 | :339-340 |
| Standby for TX | STDBY_XOSC | :620-623 |

Worked LDRO cases with that integer rule: SF11/125k -> 2048/125 = 16 -> **off**; SF12/125k -> 32 -> on;
SF10/62.5k -> 1024/62 = 16 -> off; SF11/62.5k -> 33 -> on. The SX127x driver uses the same rule
(sx127x.cpp:457-465), so all RNodes agree; a reimplementation must copy this rule to interoperate.

### 4.5 Bitrate, preamble, CSMA timing (`updateBitrate`, Utilities.h:1231-1263; only while radio online)

```
symbol_rate   = bw / 2^sf                         (baud)
symbol_time   = 1000 / symbol_rate                (ms)
bitrate       = sf * ((4/cr) / (2^sf / (bw/1000))) * 1000      (bps, cr = 5..8)
fast_rate     = bitrate > 30000;  limit_rate = bitrate > 60000;
guard_rate    = !limit_rate && bitrate > 14000
slot_min      = 24 ms (6 ms if fast_rate);  preamble_target = 24 ms (6 ms if fast_rate)
csma_slot_ms  = (int)(symbol_time * 12); if > 100 -> 100; if < 24 -> slot_min
difs_ms       = 0 + 2 * csma_slot_ms
preamble_sym  = target/symbol_time; if < 18 -> 18 else ceil()
preamble_ms   = ceil(preamble_sym * symbol_time);  header_ms = ceil(20 * symbol_time)
```
Constants Config.h:82-127. Example SF8/BW125k/CR5: symbol 2.048 ms, 3125 bps, slot 24 ms, DIFS 48 ms,
preamble 18 sym (37 ms). Example SF5/BW500k/CR5: 62500 bps (limit+fast), slot 6 ms, preamble 94 sym.

---

## 5. TX path, CSMA, airtime, flow control

### 5.1 Host -> TX queue (ino:766-809)

- Bytes go into `packet_queue[6144]` ring; per-packet start/length in two u16 FIFOs of 200 entries
  (ino:23-33, 163-169).
- A byte is stored only while `queue_height < 200 && queued_bytes < 6144` (ino:805); otherwise dropped
  silently. At closing FEND, the packet is committed if the length FIFO is not full and `queued_bytes < 6144`
  (ino:769-783). No error frame is sent on overflow.
- **[QUIRK]** an empty data frame (`C0 00 C0`) computes length = 6144 (wrap) and commits a bogus entry that is
  later dropped by the `length <= MTU` check, but `pop_queue` then subtracts 6144 from `queued_bytes`.
  **[QUIRK]** a frame rejected at commit leaves its bytes in the ring, prefixed to the next packet.
  A clean implementation: reject empty and over-length frames, drop whole frames on overflow.
- The queue is independent of radio state: packets sent while the radio is off stay queued and are sent
  when the radio comes on (`tx_queue_handler` only runs while online, ino:1657-1701; `stopRadio` does not
  clear the queue, ino:559-562).

### 5.2 Channel access (`tx_queue_handler`, ino:1623-1652; `medium_free`, ino:1349-1353)

Runs once per main-loop pass while the radio is online, if `!airtime_lock && queue_height > 0`:

1. If no contention window chosen: `csma_cw = random(cw_min, cw_max)` (Arduino: `[cw_min, cw_max)`),
   `cw_wait_target = csma_cw * csma_slot_ms`.
2. DIFS: wait until medium free, record `difs_wait_start`. If the medium becomes busy at any time during
   DIFS or CW, restart DIFS (CW time already counted in `cw_wait_passed` is **kept**, i.e. frozen backoff).
3. After DIFS, accumulate free time in `cw_wait_passed` until `>= cw_wait_target`.
4. Then: if `!limit_rate && !guard_rate` (bitrate <= 14 kbps) `flush_queue()` = transmit **all** queued
   packets back-to-back; else `pop_queue()` = transmit one. Reset CW/DIFS state.

`medium_free()`: refresh modem status; busy if `avoid_interference && interference_detected`; else `!dcd`.

CW bands (`update_csma_parameters`, ino:1603-1620), evaluated on every `update_airtime()`:
`airtime_pct = (int)(airtime*100)`; `<= 7` -> band 1; else `band = map(airtime_pct+7, 7, 85, 2, 4)`
(Arduino integer map), capped at 4. `cw_min = (band-1)*15`, `cw_max = band*15 - 1`. Initial values band 1,
min 0, max 15 (Config.h:125-127; **[QUIRK]** formula would give 14). Band change -> STAT_CSMA frame.

Carrier detect, SX1262 (`dcd()`, sx126x.cpp:436-462), sampled every 3 ms (ino:1445-1471): read IRQ status;
`HeaderValid` -> carrier; `PreambleDetected` -> carrier, but if it has been latched longer than
`preamble_ms + header_ms` it is cleared, and if no header was seen the radio is put back into RX
(false-preamble recovery).

Noise floor / interference (ino:1355-1443): `current_rssi = -GetRssiInst/2` (sx126x.cpp:470-478).
`interference_detected = !carrier && current_rssi > noise_floor + 11`. Noise floor = mean of 128 samples of
`current_rssi` taken when `!dcd` and (not yet sampled or `rssi < noise_floor + 11`), recomputed every 128 new
samples. If interference persists >= 2.5 s while `rssi < -83 dBm`, the noise floor is re-learned
(Config.h:113-115, ino:1424-1429).

### 5.3 Airtime accounting and locks (ino:654-714, 1673-1697)

- Packet cost (SX1262, SF >= 7): `sym = (8*len + 16 - 4*sf + 8 + 20) / (4*(sf - 2*ldro)) * cr + preamble + 0.25 + 8`;
  SF < 7: `sym = (8*len + 16 - 4*sf + 20) / (4*sf) * cr + preamble + 2.25 + 8`; `ms = sym * symbol_time`
  (`len` = bytes in the LoRa frame incl. header; `cr` = 5..8). Added per LoRa frame (ino:737, 751, 760).
- 480 bins of 7.5 s (`AIRTIME_BINLEN_MS = 3*2500`, 1 h total; Config.h:176-194), stored as u16 ms
  (**[QUIRK]** float truncated).
- `airtime` (short term) = (current bin + previous bin) / 15000 ms; `longterm_airtime` = sum of all bins / 3.6e6.
- Channel utilisation: 2500 DCD samples (7.5 s window); `local = busy/2500`; `total = min(1, local + airtime)`;
  long-term = mean of per-bin maxima of `total` (ino:1451-1468, 704-706).
- Airtime lock, evaluated every loop while online: `lock = (st_limit != 0 && airtime >= st_limit) ||
  (lt_limit != 0 && longterm_airtime >= lt_limit)`; while locked nothing is transmitted (packets stay queued).
  No frame tells the host about the lock other than CHTM numbers.

### 5.4 Flow control towards the host

- None automatic. The device never pushes CMD_READY (§3.7). A host may poll `C0 0F xx C0`; answer
  0x01 = queue not full (`queue_height < 200 && queued_bytes < 6144`), 0x00 = full (ino:572, 1003-1008).
- RNS `flow_control` (off by default, RNS:156) sends one packet then waits for *any* CMD_READY frame
  (RNS:708-741, 1095-1096). With this firmware that would stall after the first packet, so in practice
  hosts run without flow control and rely on the 6 KB / 200-packet queue. If you want hosts with
  `flow_control = yes` to work, push `C0 0F 01 C0` after each TX burst (a deliberate extension).

### 5.5 TX execution and failure

`endPacket()` (sx126x.cpp:401-429): `SetPacketParams`, `SetTx(timeout 0)`, then **busy-polls** IRQ status for
TxDone up to 20 s (blocks the main loop, so no host bytes are processed during TX; they wait in the transport
buffers). Timeout -> ERROR 0x06, ERROR 0x02, hard reset (ino:729-749). After the burst, `lora_receive()`
(ino:599, 640). TX while radio offline -> ERROR 0x02 (ino:762) (only reachable via queue paths that check
`radio_online` first, so in practice not hit).

TX power clamping summary: host byte clamped to 22 (SX1262 without PA) at parse time (ino:862-867), driver
clamps to -9..22 (sx126x.cpp:667-668). With an external PA (`HAS_LORA_PA`, e.g. Heltec V4, `PA_MAX_OUTPUT 28`,
Boards.h:430) the target is mapped through a gain table and `lora_txp` is overwritten with the achievable
value when the radio is online (Utilities.h:1293-1337), but no new TXPOWER frame is sent.

---

## 6. Radio state machine

Variables (Config.h:129-147): `lora_freq=0`, `lora_bw=0`, `lora_txp=0xFF`, `lora_sf=0`, `lora_cr=5`,
`radio_locked=true`, `radio_online=false`, `hw_ready=false`.

- **Lock**: `radio_locked = !(freq != 0 && bw != 0 && txp != 0xFF && sf != 0)` (ino:564-570). CR is not
  required (defaults to 5). Recomputed at every `startRadio()` and on RADIO_LOCK query.
- **Setting parameters while offline**: only stored and echoed; nothing touches the chip (Utilities.h:1390-1415,
  1265-1273). The echo is the clamped host value, not the quantised one.
- **startRadio()** (ino:508-557), on RADIO_STATE 0x01:
  - if already online (or console active): reply state, return.
  - if `!radio_locked && hw_ready`: `LoRa->begin(lora_freq)` = reset (2 x 10 ms), preInit (SPI probe of sync
    word, retried up to 2 s), calibrate, image calibration for that frequency, TCXO, LoRa mode, sync word,
    DIO2, frequency, TX power 2 dBm, CRC, LNA, base addresses, modulation and packet params
    (sx126x.cpp:312-375). On failure: ERROR 0x01 and hang (§3.4). On success: `radio_online = true`,
    reset channel stats, apply TXP, BW, SF, CR (emitting 3 x PHYPRM), CRC, attach RX callback, enter RX, send
    RADIO_STATE=1, blink 3 x 200 ms (blocking ~600 ms) (ino:520-539).
  - else (locked or `!hw_ready`): `radio_online=false`, send RADIO_STATE=0, warning blink 3 x 200 ms. **No
    CMD_ERROR** is sent (ino:542-549).
  - After return, the command handler sends RADIO_STATE again (ino:930).
- **Changing parameters while online**: applied immediately (`SetRfFrequency` without image re-calibration,
  `SetModulationParams`, `SetPacketParams` for preamble) and echoed. **[QUIRK]** after `startRadio()` the BW is
  re-read from the chip (quantised, Utilities.h:1390-1402) but no new BANDWIDTH frame is sent, which is why a
  host that asked for e.g. 41666 Hz still validates (it saw its own value echoed before start).
- **stopRadio()** (ino:559-562): SX1262 sleep, SPI end, `radio_online=false`. Queue and config are kept.
- **Main loop when offline** (ino:1703-1717): if `!hw_ready`, `stopRadio()` is called every pass (radio kept
  asleep); otherwise standby LED.
- **Host mode vs TNC mode**: in `MODE_TNC` (set only at boot when a saved config exists, ino:1554-1558) the
  FREQUENCY/BW/TXPOWER/SF/CR handlers update the variables and echo but do **not** apply them to the running
  radio (`if (op_mode == MODE_HOST)`, ino:830, 853, 879, 891, 903). They take effect on the next
  `startRadio()`.

Invalid values are never reported as errors: SF/CR/TXP are clamped and the clamped value is echoed; BW/freq
are accepted as-is (BW quantised in the chip). The host notices only by comparing echoes.

---

## 7. Transports

### 7.1 Selection of the active host link

Output (`serial_write`, Utilities.h:801-822): if `bt_state == CONNECTED` -> BLE; else if a WiFi TCP client is
connected -> TCP; else USB/UART `Serial`. Input (`buffer_serial`, ino:1866-1902): same priority (BLE if
connected, else TCP client if connected, else Serial). There is no multiplexing: while BLE is connected, USB
input is ignored and output goes only to BLE. All transports carry the identical KISS byte stream.

### 7.2 USB / UART

`Serial.begin(115200)` (Config.h:75, ino:122); on USB-CDC the baud is irrelevant. RNS opens 115200 8N1, no
flow control (RNS:202, 364-379). `while (!Serial)` blocks boot on most ESP32 boards but is skipped for RAK4631,
T114, T-Echo, T3S3, T-Beam Supreme, Heltec V4 (ino:132-138).

### 7.3 BLE (Nordic UART Service)

UUIDs (BLESerial.h:128-130; RNS:1251-1253): service `6E400001-B5A3-F393-E0A9-E50E24DCCA9E`,
RX (host writes) `6E400002-…`, TX (device notifies) `6E400003-…`.

Device name `"RNode XXXX"`, XXXX = hex of bytes 14 and 15 of MD5(6-byte BLE MAC) (Bluetooth.h:331-339,
525-537; the appended signature byte is not hashed because the length passed is 6). RNS scans for the NUS
UUID and, by default, a bonded device whose name starts with `"RNode "` (RNS:1385-1404); it refuses
non-bonded devices. RNS writes without response, chunked to `max_write_without_response_size` (RNS:1362-1364).

nRF52 (Bluefruit, Bluetooth.h:391-615):
- `BLEUart` with 6144-byte RX buffer, TX buffered (`bufferTXD(true)`), characteristic permission
  `SECMODE_ENC_WITH_MITM` for both (Bluetooth.h:37-38, 559-561).
- Security: IO caps display-only, MITM required, static 6-digit passkey `random(899999)+100000`
  (Bluetooth.h:480-490, 511-520). Pairing accepted only while `bt_allow_pairing` (35 s window after BT_CTRL 0x02
  or a 5-10 s button press; Bluetooth.h:44, 454-460, 593-614, ino:1820-1823). After pairing, the link must be
  `sm==1 && lv>=3` (authenticated LESC/MITM) or the bond is deleted; on success the device disconnects so the
  host reconnects bonded (Bluetooth.h:414-452).
- `bt_state = CONNECTED` is set in the *secured* callback (encryption established), not on raw connect
  (Bluetooth.h:462-471, 519). On connect it requests 2M PHY, ATT MTU 515, data-length update; connection
  interval 7.5-15 ms (Bluetooth.h:468-470, 523). TX power 8 dBm.
- Advertising: flags LE-only general discoverable, TX power, 128-bit NUS UUID; name in scan response; DIS
  (manufacturer/model from Boards.h) and Battery Service (Bluetooth.h:547-579, Power.h:297).
- KISS chunking: bytes are written one by one into the BLEUart TX buffer and `flushTXD()` is called on every
  frame-closing FEND (Utilities.h:812-817). Bluefruit sends buffered data as notifications of up to MTU-3 bytes.
- Disconnect: state back to ON (Bluetooth.h:473-478); **the radio is not stopped** and no host-left handling
  happens.
- BT_CTRL 0x00 on nRF only flips the state variable; advertising continues (Bluetooth.h:396-402).
- Persisted enable flag: `ADDR_CONF_BT == 0x73` -> start BLE at boot (Bluetooth.h:492-503, 582-591).

ESP32 BLE (`BLESerial`, BLESerial.cpp; Bluetooth.h:172-389):
- RX characteristic: `PROPERTY_WRITE`, permission write-encrypted-MITM; TX: notify+read, read-encrypted-MITM
  (BLESerial.cpp:150-166). (RNS writes without response; a reimplementation should accept both write types.)
- Security: SC + MITM + bond, IO cap "display only", static passkey, key size 16 (Bluetooth.h:353-377).
  Pairing only while allowed; after pairing it disconnects (Bluetooth.h:284-301).
- `bt_state=CONNECTED` on connect (unless pairing) (Bluetooth.h:303-310), but `write()` drops bytes until
  `ble_authenticated` (BLESerial.cpp:77-88).
- TX chunking: 512-byte buffer, notify when full, at the end of each CMD_DATA frame (`bt_flush`, ino:338-342),
  and from `update_bt()` when 20 ms have passed since the last flush (Bluetooth.h:379-388, BLESerial.h:72).
  The buffer is not limited to the negotiated MTU (not verified here whether the ESP32 stack truncates
  notifications larger than MTU-3).

Classic Bluetooth SPP exists only on original ESP32 boards (`HAS_BLUETOOTH`, Bluetooth.h:22-26, 56-171), not on
ESP32-S3 or nRF52.

### 7.4 WiFi / TCP (ESP32 boards with `HAS_WIFI`: Heltec V3/V4, T3S3, T-Deck, T-Beam Supreme, XIAO S3)

`Remote.h`: TCP server on port **7633**, 1 client (Remote.h:41; RNS:1429). AP mode: IP 10.0.0.1/24, SSID =
configured or BLE device name (Remote.h:42-43, 64-76). STA mode: optional static IP/netmask from config sector
(Remote.h:78-107). Hostname "RNodeXXXX" (Remote.h:128-131). If no bytes are read for 6.5 s the client is dropped
and `host_disconnected()` stops the radio (Remote.h:32, 153-162, Utilities.h:2015-2021). RNS keeps the link alive
by sending DETECT when it has not written for 3.5 s (RNS:1148-1151, 1433-1434). A read with no data returns 0xC0
(Remote.h:188-195). nRF52 has no WiFi.

---

## 8. Provisioning, EEPROM, TNC mode, signatures

### 8.1 Storage

- ESP32: Arduino EEPROM emulation, 1024 B (Boards.h:213-215). nRF52: LittleFS file `"eeprom"` in InternalFS,
  296 B, created filled with 0xFF (Boards.h:731-732; Utilities.h:25, 1427-1453); every `eeprom_update` rewrites
  and closes/reopens the file (Utilities.h:1541-1553, 1525-1530).
- Logical address `a` maps to `a + EEPROM_SIZE - 200` (Config.h:67, ROM.h:54): ESP32 824..1023, nRF52 96..295.
- Below that: device signature (64 B) at `EEPROM_SIZE-200-64` (ESP32 760, nRF52 32) and target firmware
  hash (32 B) at `EEPROM_SIZE-200-96` (ESP32 728, nRF52 0) (Device.h:79-83). ESP32 config sector (WiFi) at
  physical 0..255 (`CONFIG_OFFSET 0`, ROM.h:56-60).

### 8.2 Logical layout (ROM.h:18-52)

| Addr | Size | Field |
|---|---|---|
| 0x00 | 1 | product (e.g. RAK4631 0x10, T114 0xC2, T-Echo 0x15, Heltec V3 0xC1, V4 0xC3, T-Beam Supreme 0xEA, XIAO S3 0xEB, RNode 0x03, homebrew 0xF0) |
| 0x01 | 1 | model (band/variant, e.g. 0x11/0x12 RAK4631, 0xC5/0xCA Heltec V3) |
| 0x02 | 1 | hw revision (must not be 0x00 or 0xFF) |
| 0x03 | 4 | serial number |
| 0x07 | 4 | manufacture timestamp |
| 0x0B | 16 | MD5 over bytes 0x00..0x0A (`CHECKSUMMED_SIZE 0x0B`) |
| 0x1B | 128 | vendor signature (RSA, verified only by rnodeconf, rnodeconf:1150-1170) |
| 0x9B | 1 | info lock, 0x73 = provisioned/locked |
| 0x9C | 1 | saved SF |
| 0x9D | 1 | saved CR |
| 0x9E | 1 | saved TXP |
| 0x9F | 4 | saved BW (BE) |
| 0xA3 | 4 | saved frequency (BE) |
| 0xA7 | 1 | config valid, 0x73 |
| 0xB0 | 1 | BT enabled, 0x73 |
| 0xB1..0xB8 | | display settings (DSET, DINT, DADR, DBLK, PSET, PINT, BSET, DROT) |
| 0xB9 | 1 | interference avoidance (0x00 = enabled) |
| 0xBA | 1 | WiFi mode |
| 0xBB | 1 | WiFi channel |

### 8.3 Boot validation (`validate_status`, ino:1473-1600) -> `hw_ready`

`hw_ready` becomes true only if all of: info lock == 0x73; product valid for the platform (Utilities.h:1588-1608;
nRF52 accepts RAK4631, T114, T-Echo, homebrew); model valid for this `BOARD_MODEL` (Utilities.h:1610-1663);
hwrev not 0/0xFF; MD5 checksum matches (Utilities.h:1678-1706); radio chip probed (`preInit`, ino:205-229); and
`device_init()` succeeds (Device.h:217-266), which needs:
- `bt_ready` (BLE stack initialised) — otherwise `device_init` returns false;
- `fw_signature_validated`: with `VALIDATE_FIRMWARE true` (Boards.h:165) the SHA-256 of the running app
  (ESP32: running OTA partition; nRF52: flash `0x26000 .. 0x26000 + size` where size is the u32 LE at 0xFF008)
  must equal the stored target firmware hash (Device.h:185-210). rnodeconf writes that hash with CMD_FW_HASH.

`dev_hash = SHA-256(dev_bt_mac[6] || eeprom[0x1B..0x9A])` (Device.h:217-252). **[QUIRK]** `dev_bt_mac` is never
assigned anywhere (only declared at Bluetooth.h:50), so it hashes six zero bytes. `dev_signature_validated`
(Ed25519 over `dev_hash` with the built-in key, Device.h:54-57, 89-104) is computed but does **not** gate
`hw_ready`.

If `hw_ready` is false, the device still answers DETECT, versions, config echoes etc., but RADIO_STATE=1
answers 0x00 (ino:511, 542-549). Text messages like "Device unprovisioned…" are written raw (not KISS-framed)
to `Serial` (ino:1580-1581 etc.); RNS ignores bytes outside frames.

**Does RNS refuse unprovisioned devices?** RNS (`RNodeInterface`) never reads the EEPROM, device hash or
signatures (constants only, RNS:79; no ROM_READ/DEV_HASH use). It refuses only indirectly: the reference
firmware will not start the radio unless provisioned and firmware-hash-validated, so RNS sees "Radio state
mismatch" and aborts (RNS:683-690). `rnodeconf` is what checks provisioning, MD5 and the vendor signature
(rnodeconf:1031-1170) and warns about unsigned devices. A reimplementation that reports RADIO_STATE=1 is
accepted by RNS without any provisioning. For `rnodeconf` compatibility (reading info, `--info`), implement
ROM_READ returning a 200-byte image with a valid lock byte, product/model/hwrev and MD5.

### 8.4 TNC (standalone) mode

At boot, if `hw_ready` and `[0xA7] == 0x73`: load SF/CR/TXP/BW/FREQ, `op_mode = MODE_TNC`, `startRadio()`
(ino:1554-1558, Utilities.h:1786-1802). The device then forwards RX to whatever host is attached and transmits
host DATA, but ignores host radio parameter changes until the next restart of the radio (§6). CONF_SAVE stores
the *current* parameters only when the radio is online; CONF_DELETE clears 0xA7 (Utilities.h:1804-1829).
Mode values: `MODE_HOST 0x11`, `MODE_TNC 0x12` (Config.h:25-26). On SX127x a "quick reboot" console trick
uses a frequency marker (Config.h:54-55, ino:211-225, 302); it does not work on SX1262 (frequency is not
readable) and is irrelevant for host compatibility.

---

## 9. Timing the host relies on (RNS 1.2.9)

| What | Value | Citation |
|---|---|---|
| Delay after opening port before DETECT | 2.0 s (covers ESP32 auto-reset boot) | RNS:425-426 |
| DETECT reply deadline (USB) | ~0.2 s after the detect burst | RNS:443-448 |
| DETECT reply deadline (BLE / TCP) | 5 s | RNS:433-442 |
| Config echoes (FREQ, BW, TXP, SF, RADIO_STATE=1) present | 0.25 s after RADIO_STATE (USB); BLE 2 s + 1 s; TCP 1.5 s | RNS:470-481, 660-667 |
| Settle after validation | 0.3 s, then online | RNS:458-462 |
| Max gap inside an incoming DATA frame | 100 ms (USB), 1250 ms (BLE), 1500 ms (TCP); after that RNS discards the partial frame | RNS:205, 384, 399, 1133-1140 |
| Max frame payload to host | 508 B | RNS:195, 767 |
| Hard reset settle | 2.25 s | RNS:560-565 |
| TCP keepalive / device idle timeout | host DETECT after 3.5 s idle; device drops after 6.5 s without reads | RNS:1433-1434, 1148-1151; Remote.h:32 |
| BLE pairing window | 35 s | Bluetooth.h:44 |

Device-side blocking that can affect these: `startRadio()` blinks ~600 ms after sending the first RADIO_STATE
(ino:538); CONF_SAVE blinks 2 s; UNLOCK_ROM blinks 10 s; TX busy-waits for TxDone (§5.5); BLINK with 0 hangs.
A reimplementation should not block, and must send all echo frames within the 250 ms window.

---

## 10. microReticulum_Firmware differences (fork, for awareness only)

- Version 1.86 (mR:Config.h:25). KISS parser, command set, OTA header/split logic, CSMA and SX1262 settings are
  the same (diff of serial_callback, transmit/receive and sx126x sync word: mR:RNode_Firmware.ino:1180-1709,
  1710-2322; mR:sx126x.cpp:88, 988-993).
- Adds `CMD_PROVISION_REQ 0x86` / `CMD_PROVISION_RSP 0x87`: a collected, escaped payload (max 512 B on nRF52,
  2048 B elsewhere) handled at the closing FEND, answered with a PROVISION_RSP frame (mR:Framing.h:98-99,
  mR:RNode_Firmware.ino:1731-1735, 1763-1777; mR:Provisioning.h:23-30; mR:Provisioning.cpp:447-461).
- Emits **KISS-framed log lines** as `CMD_LOG 0x80` frames (text payload, escaped) on non-native builds
  (`kiss_framed_logs = true`; mR:RNode_Firmware.ino:90-94, 247-275, 363-372; mR:Utilities.h:1289-1294).
  RNS ignores unknown commands, so this is harmless to RNS.
- Runs an embedded Reticulum transport node: received LoRa packets are also handed to the local RNS stack
  (mR:RNode_Firmware.ino:1189-1201), transport enabled only in TNC mode (mR:RNode_Firmware.ino:1080-1085).
- SX1262 RX interrupt is deferred: ISR sets `_dio0_pending`, the loop calls `handleDio0IfPending()`
  (mR:sx126x.cpp:1013-1038, mR:RNode_Firmware.ino:228-249); also feeds a watchdog in the loop.
- Runtime modem selection (`MODEM_RUNTIME`) for TX-power clamping and airtime formula
  (mR:RNode_Firmware.ino:119-127, 391-413).
- nRF52 BLE advertising uses 200 ms / 1 s intervals with restart-on-disconnect (mR:Bluetooth.h diff at 577-589).
- Native (Linux) build: TCP KISS host link, no firmware-hash validation, EEPROM checksum may be skipped
  (mR:Device.h:186-191, 221-235; mR:RNode_Firmware.ino validate_status `DISABLE_FIRMWARE_CHECKSUM`).

---

## 11. Minimal compatible implementation checklist

1. KISS parser per §1.4 (accept shared FENDs; single-byte commands take the first argument byte).
2. Answer DETECT (0x46), FW_VERSION (>= 1.52; reporting 1.85 = `01 55` is safest), PLATFORM, MCU, BOARD.
3. Store and echo FREQ/BW (u32 BE), TXP/SF/CR (clamped), ST/LT ALOCK (u16 BE, 0.01 %).
4. RADIO_STATE: start only when freq, bw, txp, sf set; reply 0x01/0x00 (one reply is enough; the reference
   sends two for "on").
5. RX: STAT_RSSI (`rssi+157`), STAT_SNR (raw SNR*4 as int8), then DATA with the header stripped and split
   halves joined per §4.3.
6. TX: 1-byte header (random seq nibble, split flag for > 254 B), split at 254 payload bytes per frame,
   sync word 0x1424, explicit header, CRC on, IQ normal, LDRO rule §4.4, preamble rule §4.5.
7. CSMA per §5.2 and airtime locks per §5.3; CHTM about every second, PHYPRM on config changes, CSMA on band
   change (all optional for RNS but shown by `rnstatus`).
8. Only use CMD_ERROR 0x01/0x02 for genuinely fatal conditions; RNS tears down the interface on them.
9. BLE: NUS UUIDs, name "RNode XXXX", bonded + MITM passkey, flush notifications at frame end.

**Where OxiRNode stands on this list** (2026-12-06, after the upstream-compatibility review):
items 1-5 and 9 are done. Item 6: done, with RNode's LDRO rule in STANDALONE only (BRIDGE keeps
the mesh link's setting, see the README). Item 7 is **not implemented**: channel access is
Meshtastic's backoff plus CAD, the airtime locks are stored and echoed but not enforced, and
CHTM, PHYPRM and CSMA are never sent. Item 8: `CMD_ERROR` `0x01` (INITRADIO) is sent only when
the host turns the radio on with settings the board's radio cannot run.
