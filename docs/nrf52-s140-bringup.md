# nRF52 S140 BLE bring-up

Status (2026-11-27, checked 2026-11-28): **the Wio L1 connects to Jentastic over S140 BLE**,
pairs from Android Settings with the fixed PIN, completes the config
handshake, sends and receives text, and reconnects through its stored bond
after a reset. See **Phone connection fixes (2026-11-27)** below. The sections
up to **Plan** record the original investigation.

This document records why the stock Adafruit/S140 bootloader path is being used,
the current failure, the comparison with the C++ Nexus implementation, and the
plan to make `ble-s140` work without replacing the bootloader or its DFU/OTA.

## Constraints

- Keep the stock Adafruit 0.10 + S140 v7 bootloader and its BLE OTA.
- Only replace the application region.
- The Wio L1 is the bring-up target.
- BLE must be optional at build time (`ble-s140`) and disabled safely in crash
  safe mode.

## Original failure (fixed)

Before the 2026-11-19 fixes below, with `ble-s140,crash-capture,boot-delay,...` the app reaches:

```text
boot: ble
ble: s140 enable
boot: ble done
boot: gps
boot: display spawn
boot: radio
radio: init
```

and then resets. The crash record on the next boot says:

```text
panicked at vendor/nrf-softdevice/nrf-softdevice/src/softdevice.rs:20:46:
Softdevice memory access violation. Your program accessed registers for a peripheral reserved ...
```

`softdevice.rs:20` is the `info != 0` branch, so this is a protected peripheral
access, not a SoftDevice RAM overlap.

The trace line is not reliable as a toast: the trace channel may not flush before
the panic reset. The useful inference is that the fault happens after S140 is
enabled and shortly after radio startup begins.

## Most likely root cause: post-S140 hardware RNG access

`oximesh-fw-nrf52::init_state_platform` installs a platform RNG callback. Today:

```rust
#[cfg(feature = "ble")]
{
    let mut seed = [0u8; 4];
    random_bytes(&mut seed);
    SOFTWARE_RNG.store(u32::from_le_bytes(seed).max(1), Ordering::Relaxed);
    state::set_random(software_random);
}

#[cfg(not(feature = "ble"))]
state::set_random(random_bytes);
```

`ble-s140` is not `ble`, so an S140 build installs `random_bytes`, which drives
the nRF `RNG` peripheral directly. S140 reserves `RNG`.

`next_packet_id()` allocates random high bits through `random_u32()`. The first
call after S140 is enabled is in `send_node_info`, which runs as the radio task
starts:

- `oximesh-node/src/state.rs`: `next_packet_id`
- `oximesh-node/src/radio_task.rs`: `send_node_info`
- `oximesh-node/src/radio_task.rs`: `send_node_info_to` -> `next_packet_id`

That matches the last flushed trace (`radio: init`) closely enough to test
first. `PREGION=8192` is bit 13; RNG is peripheral/interrupt number 13 and the
`nrf-softdevice` troubleshooting example uses `PREGION=8192` for a reserved
peripheral fault. The full panic line was truncated before `PREGION`, so this
should still be confirmed by a build.

C++ Nexus does not hit this: `HardwareRNG` uses the nRF CryptoCell on nRF52 and
is seeded before Bluefruit/S140 starts. It does not touch `NRF_RNG` after the
SoftDevice is enabled.

## Comparison with C++ Nexus

### BLE startup order

`src/main.cpp` initializes SPI, I2C, display, USB and `initLoRa()` before
`PowerFSM_setup()`. BLE is enabled later by the power state machine
(`PowerFSM.cpp`), roughly three seconds into boot.

The Rust firmware enables S140 before GPS, display and radio. That is the
opposite order from the proven C++ path and should be aligned.

### SoftDevice event loop

`NRF52Bluetooth.cpp` uses Adafruit Bluefruit's `SD_EVT_IRQHandler`, which wakes
the BLE and SoC FreeRTOS tasks (`bluefruit.cpp`). C++ also drains SoC events
(`checkSDEvents`) for flash operation completion.

`nrf-softdevice` requires `Softdevice::run()` to be spawned after enable. The
current `ble_s140.rs` never does this, so even past the panic BLE could not
process advertising/connection events correctly.

### Interrupt priorities

C++ keeps application interrupts below the SoftDevice and lets Bluefruit enable
S140 normally. Adafruit's core sets app IRQ priorities (for example GPIOTE 3),
and `nrf-softdevice` examples set `gpiote_interrupt_priority` and
`time_interrupt_priority` in `embassy_nrf::init` before enabling the SD.

The Rust code currently calls `embassy_nrf::init(Default::default())`, then
changes some priorities. `start_watchdog()` enables the WDT IRQ without setting
its priority. Default priority 0 is illegal after S140 starts and is a likely
cause of the earlier `SdmIncorrectInterruptConfiguration`. The clean-NVIC
workaround masks this instead of fixing it.

### S140 configuration

C++ uses:

- `Bluefruit.configPrphBandwidth(BANDWIDTH_HIGH)`: MTU 128, event length 6,
  2 peripheral connections.
- `CFG_SD_ATTR_TABLE_SIZE = 0x1000`.
- `Bluefruit.begin(2, 0)`: 2 peripheral links, 0 central.

The Rust S140 config currently uses `nrf_softdevice::Config::default()` with
only the LFCLK set: 1 connection, event length 3, MTU 23, attribute table 1408.
The Meshtastic GATT service uses two 512-byte characteristics, so the default
attribute table is marginal at best.

### Reserved peripherals after S140

C++ uses SoftDevice APIs rather than direct peripheral access once S140 is up:

- flash writes/erase through `sd_flash_*`, with SOC event completion;
- shutdown/DFU through `sd_power_system_off` and `sd_power_gpregret_*`;
- temperature through `sd_temp_get`;
- RNG through CryptoCell (and SoftDevice APIs where required).

Historical (before the 2026-11-19 fixes): Rust used direct NVMC for LittleFS,
direct `POWER` for shutdown/DFU, and direct `RNG` for random bytes, which would
fault after S140. All three now go through the SoftDevice or a pre-seeded
software RNG; see **Implementation status** below.
USB already uses `SoftwareVbusDetect`, which avoids the direct `POWER`/VBUS path
that C++ has to tear down before enabling S140.

## Plan

### Phase 1: confirm and fix the RNG fault

- Select `software_random` and seed it before S140 for
  `any(feature = "ble", feature = "ble-s140")`.
- Keep the hardware RNG for non-BLE builds.
- Build and flash the same S140 feature set.
- Expected: boot progresses past `radio: init`; BLE is still incomplete because
  the event task is missing.
- If it still faults, extend the crash record to retain `pc`/`PREGION` (or
  enlarge the panic message) before further guesses.

### Phase 2: correct the S140 lifecycle

- Remove the manual NVIC clear/re-enable in `ble_s140::enable`.
- Configure app interrupt priorities before enabling S140:
  `gpiote`/`time` via `embassy_nrf::init`, plus WDT, SPIM3, TWISPI0, UARTE0 and
  USBD at safe priorities.
- Add the required `Softdevice::run()` task.
- Create the GATT server before spawning the S140 event task, following the
  upstream `nrf-softdevice` examples.
- Keep the advertise/connection loop in the peripheral task.

### Phase 3: match the C++ startup order

- Initialize GPS, display and radio before enabling BLE.
- Start BLE after `MeshtasticRadio::new()` + `set_link()` and before the radio
  event loop.
- Ensure no `random_u32`, temperature or flash access occurs between S140 enable
  and radio-ready.
- Optional: reproduce C++'s short post-boot BLE delay for bring-up.

### Phase 4: match S140 connection/GATT configuration

- `conn_gap`: 2 connections, event length 6.
- `conn_gatt`: ATT MTU 128 initially; raise to 247 after stability.
- `gatts_attr_tab_size`: 0x1000.
- `gap_role_count`: 2 peripheral, 0 central.
- LFXO clock as on the Wio C++ variant.
- Verify scan/connect/FromRadio/FromNum/ToRadio before adding fixed-PIN security.

### Phase 5: remove post-S140 reserved-peripheral access

- Move LittleFS storage from `embassy_nrf::Nvmc` to
  `nrf_softdevice::Flash`/`sd_flash_*`, or a dedicated flash worker.
- Move shutdown/DFU to `sd_power_system_off`/`sd_power_gpregret_*`.
- Use `sd_temp_get` for temperature under BLE.
- Use `sd_rand_application_vector_get` for post-S140 cryptographic randomness;
  software RNG is only acceptable for bring-up packet IDs.
- Audit remaining direct `POWER`, `RNG`, `TEMP`, `NVMC`, `CLOCK`, `RADIO`,
  `RTC0`, `TIMER0`, `ECB`/`CCM` and reserved SWI accesses.

### Phase 6: bench verification

1. Boot reaches `radio: node loop` with S140 enabled.
2. `meshtastic --ble-scan` finds `oximesh XXXX`.
3. Phone connects and reads/writes the Meshtastic service.
4. Radio TX/RX still works while connected.
5. Save config while connected, reboot, verify persistence.
6. Fixed PIN and bond persistence.
7. Crash safe mode still skips BLE and keeps display/radio alive.

## Phone connection fixes (2026-11-27)

Symptom: the app connected (the Wio showed BLE connected), then never got
data and dropped to "Reconnecting". The Wio did not appear in Android
Settings, neither as paired nor as available.

How it was narrowed down:

- Runtime `logln!` went only to defmt/RTT. `boot-delay` builds now copy every
  log line to the USB trace port (`oximesh_fw_nrf52::usb_log`), so the BLE
  session is visible with `cat /dev/ttyACM0` and no probe. Since 2026-11-30
  only those builds carry log lines at all (`oximesh-node/log`, enabled by
  `boot-delay`): on a normal image they compile to nothing (28 KB saved on
  the Wio).
- The phone subscribed to FromNum and wrote `want_config`, but issued **no
  FromRadio read at all**, then disconnected (`Remote User Terminated`).
- dash, acting as the phone with bleak, completed the whole handshake (44
  reads, `config_complete` in 5.1 s), so the GATT server worked.
- The Wio logged that the phone re-encrypted with a stored bond (`bond slot 1`,
  identity `B0:D5:FB:AE:B2:DD`) even after "forget device" and clearing the
  Android Bluetooth storage: the phone kept a hidden bond, and with it the GATT
  database it had cached while FromRadio had the wrong UUID bytes (before
  0c79acd). The firmware never sends Service Changed, so the phone never
  rediscovered.

Fixes in `crates/oximesh-fw-nrf52/src/ble_s140.rs`:

- **GATT layout address.** The static random address is derived from
  `GATT_LAYOUT_VERSION` (factory address with byte 1 XOR `version * 0x5B`;
  byte 0 is left alone because the Adafruit bootloader's DFU address is the
  factory address + 1). A phone sees a changed layout as a new device, with no
  bond and no cached database. **Bump `GATT_LAYOUT_VERSION` whenever a service,
  characteristic, UUID, property or attribute order changes.** Version 1 moved
  this Wio from `C2:44:F8:14:84:1E` to `C2:44:F8:14:DF:1E`.
- **TxPower in the advertising packet**, like C++ `Advertising.addTxPower()`.
- **FromRadio served like C++ `onFromRadioAuthorize`:** the message is stored
  with `sd_ble_gatts_value_set` (which also sets the length, 0 when empty) and
  the read is authorized with `update = 0`; reply errors are logged instead of
  ignored.
- **Long ToRadio writes reassembled like Bluefruit `_long_wr`:** Prepare Write
  fragments are collected (up to 512 bytes) and delivered on Execute Write.
  This needs the vendored-crate patches in `vendor/nrf-softdevice/OXIMESH-PATCH.md`;
  without them a long write stalled the link (and, with only the user-memory
  reply, would have hit the crate's panicking `on_deferred_write`). Not yet
  observed on the bench: the app's writes so far all fit one packet.
- Connection diagnostics: peer address, bond slot used for re-encryption,
  bonded identity, connection parameters and the disconnect reason.

Still open: persisting each bond's system attributes (CCCDs, including Service
Changed) like Bluefruit, so a layout change could be announced with Service
Changed instead of a new address.

Radio loop fixes made during the same test (`crates/oximesh-node/src/radio_task.rs`):

- The SX126x driver waited for the CAD-done/TX-done interrupt without a
  deadline. With S140 active a lost DIO1 interrupt froze the radio loop (no RX,
  no TX, phone packets dropped with "radio command queue full"). CAD and TX
  are now bounded (`RADIO_STUCK_SLACK_MS`), and a stuck radio is put to sleep
  and its link re-applied. On the bench this fired about once in five minutes
  of use and recovered each time. The missing interrupt itself is not yet
  explained.
- An implicit ACK (another node relaying our broadcast) now sends the phone a
  Routing ACK, and a packet from us that runs out of retries gets a
  `MAX_RETRANSMIT` NAK even when it was a broadcast, as in C++.

## Why not nrf-sdc

The `ble` feature (nrf-sdc + MPSL + trouble-host) was tried first and is a dead
end on a Wio that keeps the stock Adafruit S140 bootloader. These results come
from the author's bench notes of 2026-11-19; they are not in git history.

- BLE start got as far as `ble: sdc ready` and `tasks spawned`, then the
  watchdog fired. The crash record put the CPU in `MPSL_IRQ_CLOCK_Handler`
  (`nrf-mpsl/src/mpsl.rs:458`, `lr=0xFFFFFFE9`).
- RC and LFXO as the LFCLK source behaved identically.
- Holding the MPSL HFCLK made it worse.
- Lowering IRQ priorities, retry backoff, 8 KiB of SDC memory, a separate RPC
  task and no-display variants did not help.
- In a normal (non-BLE) image the watchdog PC landed in the stock S140 flash
  range (`0x0000C17x`), which suggests the bootloader leaves S140 active and
  MPSL then fights it for the clock and radio.

The working path is therefore `ble-s140`, which uses the S140 the bootloader
already installed.

## References

C++ oracle (read-only):

- `src/platform/nrf52/NRF52Bluetooth.cpp`
- `src/platform/nrf52/main-nrf52.cpp`
- `src/main.cpp`
- `src/PowerFSM.cpp`
- `src/mesh/HardwareRNG.cpp`
- Adafruit `Bluefruit52Lib/src/bluefruit.cpp`, `bluefruit.h`

Rust:

- `crates/oximesh-fw-nrf52/src/ble_s140.rs`
- `crates/oximesh-fw-nrf52/src/bin/firmware.rs`
- `crates/oximesh-fw-nrf52/src/lib.rs`
- `crates/oximesh-fw-nrf52/src/storage.rs`
- `crates/oximesh-node/src/state.rs`
- `crates/oximesh-node/src/radio_task.rs`
- `vendor/nrf-softdevice/`

## Implementation status (2026-11-19, updated 2026-11-27)

Implemented:

- `ble-s140` now seeds the hardware RNG once and installs the software RNG
  before S140 enable, so packet IDs and signing randomness never touch the
  reserved `RNG` peripheral.
- `Softdevice::run()` is spawned as its own task. The GATT server is created
  before both the event task and the advertising/phone task are spawned.
- S140 is started after GPS, display and radio initialization, matching the
  C++ startup order.
- The clean-NVIC/re-enable workaround is gone. Embassy's GPIOTE/time priorities
  are set in the init config, and the WDT IRQ is explicitly lowered before it
  is enabled.
- S140 configuration now matches the C++ intent: two peripheral links, event
  length 6, MTU 128, 0x1000 attribute table and two peripheral roles.
- Shutdown and DFU use `sd_power_*` after S140 is enabled.
- The phone service now uses a fixed PIN (`314159` by default), MITM-protected
  characteristics and pairable advertising with a preprogrammed SoftDevice
  passkey.
- `FromNum` starts at zero instead of the macro's `[123u8; 4]` default.
- Connection/subscription logs now show MTU, CCCD states and ToRadio write sizes.
- S140 GAP name is `oximesh XXXX`; the default `nRF5x` name was confusing phone
  clients after pairing.
- Bonds are persisted: a table of up to 8 peers (master id, LTK, identity
  address) stored as `OXS1` records in `/prefs/ble_bonds.bin`, restored at boot
  and saved whenever a peer bonds. A re-bond from the same identity or master
  id replaces the old entry (0c79acd; this replaced the earlier RAM-only slot).
- The display only pins the RADIO tab while a passkey prompt is active; it no
  longer stays on RADIO forever just because a fixed PIN exists.
- Added a RAM tab showing app/static/stack/heap/S140 totals.
- Added a boot stack high-water marker. The unused stack below the current SP
  is painted with a pattern and scanned every 2 seconds.
- Fixed the S140 GAP-name configuration panic by setting the name through
  `sd_ble_gap_device_name_set` after enable instead of passing a RAM pointer to
  `sd_ble_cfg_set(BLE_GAP_CFG_DEVICE_NAME)`.
- The shared RAM tab is now populated on ESP32-S3 as well: `.data`/`.bss`
  static usage from the linker symbols, main-stack high-water, and the
  `esp_alloc` heap. The S140 line shows `n/a` on ESP32.
- The RAM tab now shows the heap high-water mark as well as current usage.
- S140 FromRadio is a deferred-read characteristic. A read at offset 0 pulls
  the next `PhoneSession` message instead of returning the same stored packet
  forever, matching the C++ read-authorize callback. Read Blob continuations
  (offset > 0, used when a message is longer than ATT_MTU - 1) are answered
  from the value stored by the first read, so long messages are no longer
  spliced from several packets (3e1f4f4).
- ToRadio is offered as write-with-response only, like the C++ firmware
  (`CHR_PROPS_WRITE`). The Android app uses write-without-response whenever it
  is offered, and those writes were silently lost when they raced link
  encryption (65ed799).
- The FromRadio UUID constant had its bytes in the wrong order, so phones did
  not find the characteristic. All four Meshtastic UUIDs are now built at
  compile time from their canonical strings (`uuid_le`) with const asserts
  (0c79acd).
- LittleFS writes switch from direct NVMC to `sd_flash_write` /
  `sd_flash_page_erase` after S140 is enabled. Reads use the memory-mapped
  flash directly. This adapter blocks the storage task until the SoftDevice
  flash event arrives; it is intentionally small for bring-up.

Latest local image (built 2026-11-28 14:47 from the tree of ff9ea88, with
routing, the 50-node NodeDB and the MQTT phone proxy). It is **not yet
flashed or tested on the Wio**. Local build outputs, so the hashes change
with every rebuild:

```text
out/seeed-wio-tracker-l1/release/firmware-s140.uf2
sha256 a5a5339df072755b287092923cfb03a3ad49d51bdb3b36a4d48d011855ecfe01

out/seeed-wio-tracker-l1/release/firmware-s140.zip
sha256 8f3d38633fe41517b1988f47a11b77361fa9de088f1ee797a6e46d93d115ac24
```

Features: `ble-s140,crash-capture,boot-delay,module-position-gps,module-external-notification`
(plus `nodes-50` from the board manifest).

Done on the 2026-11-27 image: the full Jentastic handshake and a bonded
reconnect after a reset. Remaining work:

- Flash and smoke-test the 2026-11-28 image (routing roles, MQTT proxy
  through the phone app).
- Stress save-while-connected, since the synchronous SoftDevice flash adapter
  blocks the executor during writes.
- Persist each bond's system attributes (Service Changed).

FromRadio notification chunking is no longer needed: FromRadio is read-only and
long values are served through Read Blob.
