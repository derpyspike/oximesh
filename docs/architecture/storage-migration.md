# Storage and migration

> **Status, 2026-11-28.** §0 says what the firmware does today; the later
> sections keep the original design and mark what is still planned.

## 0. Implemented today versus planned

Implemented:

- Both firmwares use the pure-Rust `littlefs2-rust` crate (imported as
  `littlefs_rust`) for a LittleFS **v2** image.
- **ESP32-S3: drop-in both ways.** The partition is at `0x670000`, size
  `0x180000` (`oximesh-fw-esp32s3/src/storage.rs`, `PARTITION_OFFSET`), where
  C++ keeps its v2 filesystem. OxiMesh reads and writes the C++ files with
  bounded codecs: `/prefs/*.proto`, `cannedConf.proto`, `ringtone.proto` and
  the `/nexus.bin` vault (v65..v75, untouched fields kept byte-identical).
  Verified on the Heltec V3 and on Phantump: flashing OxiMesh over C++ and
  C++ back keeps owner, channels, config, NodeDB and the vault, also through
  Wi-Fi OTA in both directions. The golden test
  (`oximesh-store/tests/golden_prefs.rs`, `OXIMESH_GOLDEN_PREFS`) round-trips
  a C++ V3 dump.
- **nRF52840: one-way conversion (decided 2026-11-27).** OxiMesh uses the
  C++ region and geometry (the Adafruit InternalFS, 28 KiB at `0xED000`,
  224 blocks of 128 bytes) with littlefs v2. On first boot
  `oximesh_store::nrf_migration` reads the C++ littlefs v1 image (or
  OxiMesh's earlier 4 KiB-block layout) with a read-only v1 reader, keeps the
  files in RAM, formats the region and writes them back. Verified on the
  Wio. Flashing C++ back afterwards formats the region; that is the decision,
  not a gap.
- **Writes are verified.** Every write is `write_file` + `sync` + a read-back
  comparison (`oximesh_store::lfs::write_verified`), like C++ `SafeFile`.
  There is no temp-file-and-rename step yet.
- An undecodable file is logged, left on disk, and defaults are used in RAM;
  missing files are created from `oximesh-node::defaults`.
- A filesystem that does not mount at all is still formatted on ESP32-S3.
- Files only OxiMesh writes: `/oximesh.bin` (its own settings vault, which
  C++ ignores), `/prefs/ble_bonds.bin` (BLE bonds in OxiMesh's format), and
  `/prefs_backup/` for the admin backup/restore commands. Two former
  OxiMesh files are retired: `/prefs/admin_strings.bin` is read only when the
  C++ canned-message and ringtone files are missing and is removed on the
  next save; `/prefs/nexus_state.bin` is removed by the next `SAVE` (its
  settings now live in `/nexus.bin`).

Planned, not implemented:

- The atomic write helper (§5): `oximesh-store` declares `write_atomic` and
  `temp_path()`, but nothing implements or calls them.
- The "imported from C++" mark and a wider degraded mode (§4, §7).
- The OxiCore files (`/jencore.bin`, `/prefs/jencore_*.bin`, legacy
  `meshcore_*.bin`), `/jenwan.bin`, `warm.dat`, `transmit_history.dat` and
  the message store are not read yet. On ESP32 they stay on disk untouched;
  on nRF the migration carries every file it finds.
- C++ backups (`/backups/backup.proto`) and the C++ BLE bond formats: OxiMesh
  uses its own, so a switch means one re-pair.

## 1. Why migration is part of the architecture

Users already have working nodes with identities, PKI keys, channels, NodeDB
entries and Nexus vaults. Losing those on first boot is not acceptable.
Migration is therefore not a one-off script; it is a property of
`oximesh-store` and the first-boot path.

## 2. Existing paths

From the oracle (`src/mesh/NodeDB.h`, `src/modules/NexusModule.*`,
`src/mesh/JenCoreVault.cpp`, `src/mesh/JenWANVault.cpp`):

| Path | Contents |
|---|---|
| `/prefs/config.proto` | `LocalConfig`: device, display, LoRa, position, power, network, Bluetooth, security |
| `/prefs/channels.proto` | `ChannelFile` |
| `/prefs/module.proto` | `LocalModuleConfig` |
| `/prefs/device.proto` | `DeviceState` |
| `/prefs/nodes.proto` | `NodeDatabase` |
| `/prefs/uiconfig.proto` | `DeviceUIConfig` |
| `/prefs/cannedConf.proto`, `/prefs/ringtone.proto` | canned messages, ringtone |
| `/nexus.bin` | Nexus vault, versioned image |
| `/jencore.bin` | OxiCore vault |
| `/jenwan.bin` | JenWAN keys and session |

The event-profile variants (`event-config.proto`, `event-channels.proto`) are
out of scope for v1 but must not be destroyed.

## 3. Filesystem reality

- ESP32-S3 (Heltec V3/V4): Arduino LittleFS, littlefs v2, in the `spiffs`
  partition from the board partition table.
- nRF52840 (Wio L1): Adafruit LittleFS, littlefs v1, in internal flash.
  Nexus also uses the external QSPI flash (`P25Q16H`) for external-flash
  presets; v1 only needs the internal `/prefs` and vault files.
- The Rust `littlefs2-rust` crate mounts v2 directly. For v1 OxiMesh has a
  read-only reader and converts once (§0).

The migration must not assume that a filesystem can be reformatted safely.
First boot is read-only with respect to the old files. *(On nRF52 the files
are read first and written back after the format; on ESP32-S3 a filesystem
that does not mount at all is still formatted. See §0.)*

## 4. Import algorithm

*Planned design. Only the mount, bounded decode and "keep corrupt file, use
defaults" steps exist today; validation, the "imported" mark and the
non-destructive mount do not.*

```text
boot
  |
  +-- mount the existing filesystem (v1 or v2, board-specific)
  |
  +-- if /prefs/config.proto exists
  |     |
  |     +-- decode LocalConfig with bounded readers
  |     +-- decode channels, module config, device state, NodeDB
  |     +-- validate: identity, public/private key pair, LoRa region,
  |     |             channel count, node table limits
  |     +-- if invalid: log, keep files, start with safe defaults
  |     +-- if valid: keep data in RAM, mark "imported from C++"
  |
  +-- bring up radio, BLE and phone using the imported state
  |
  +-- after a successful first save:
        write new state atomically
        leave the old files in place
```

The old files are removed only by an explicit factory reset or by a future
migration cleanup command, not by normal boot.

## 5. Atomic writes

*Planned. Today every write is `write_file` + `sync` + read-back verify
(`write_verified`); `oximesh-store` only has the `write_atomic` trait method
(unimplemented) and `temp_path()` (unused).*

`oximesh-store` is to provide an atomic write helper:

1. write to a sibling temporary file;
2. flush/sync;
3. rename over the destination;
4. verify the destination is readable.

This mirrors `SafeFile` in the oracle. Directories may need creation first.
The helper must be safe on both LittleFS versions and must not leave a
half-written file if power fails.

## 6. Protobuf compatibility

- Generate Rust types from the oracle's `protobufs/` submodule.
- Keep decoding bounded. A malicious or corrupt `/prefs` file must not
  exhaust RAM.
- Preserve unknown fields? Usually not needed for migration, but the encoder
  must not write fields that the C++ decoder would reject.
- Capture one `/prefs` set per board (done for the V3 and the Wio; private,
  in `../oximesh-golden`, because the dumps hold keys).
- Re-encode test: decode the captured file, encode it again, and compare the
  semantic messages and, where stable, the bytes.

## 7. Key preservation

The most important bytes on the device are:

- `config.security.private_key` and `public_key`;
- channel PSKs;
- NodeDB identities and public keys.

Migration must never regenerate a key pair simply because a file was not
understood. If the config cannot be decoded, start in a degraded mode that
does not overwrite storage, log the reason, and let the user recover.
*(Partly built. An undecodable file is kept on disk and defaults are used in
RAM. If `config.proto` is the one that failed (`Loaded::config_invalid`),
boot does not auto-save the freshly generated key pair. There is no wider
degraded mode: a later save requested by the phone or an admin command still
overwrites the file.)*

## 8. Rollback

During Phase 1 testing, the workflow is:

1. flash the Rust firmware;
2. let it import;
3. verify identity, channels, NodeDB and text;
4. flash the C++ firmware back;
5. verify the old node still works.

The C++ firmware must still find its files intact. Any migration design that
cannot pass this cycle is rejected. *(Passed on ESP32-S3. On nRF52 the cycle
is one-way by decision: see §0.)*
