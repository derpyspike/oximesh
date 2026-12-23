// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! LittleFS-backed `/prefs` persistence.
//!
//! The V3 stores the C++ firmware's `/prefs/*.proto` files in the `spiffs`
//! partition at `0x670000`. This module uses the pure-Rust `littlefs2-rust`
//! implementation, so no C toolchain or bindgen is needed in the Xtensa build.
//!
//! The first boot on an empty or incompatible partition formats it and writes
//! safe defaults. Existing files are read first; a corrupt file is logged and
//! left untouched rather than silently overwritten.

use core::cell::RefCell;

use esp_storage::FlashStorage;
use littlefs_rust::{
    BlockDevice, Config as LfsConfig, Error as LfsError, Filesystem, FilesystemMut,
};
use oximesh_node::admin_state;
use oximesh_node::defaults;
use oximesh_node::oxi_backup::Parts;
use oximesh_node::Loaded;
use oximesh_proto::meshtastic::{DeviceState, LocalConfig, LocalModuleConfig};
use oximesh_store::lfs::{write_verified, WriteError};
use oximesh_store::paths;
use oximesh_store::prefs;

/// The `spiffs` partition of the Nexus 8 MB layout, used when the flash has
/// no partition table to read it from.
const FALLBACK_OFFSET: u32 = 0x0067_0000;
const FALLBACK_SIZE: u32 = 0x0018_0000;

/// LittleFS block size used by the ESP32 Arduino implementation.
pub const BLOCK_SIZE: usize = 4096;

/// Rust-only BLE bond cache.
///
/// This is not part of the C++ `/prefs` contract; the name is intentionally
/// outside [`oximesh_store::paths`]. The BLE task owns the encoding.
const BLE_BONDS_PATH: &str = "/prefs/ble_bonds.bin";

/// OxiMesh's former TIER/firewall file, replaced by the vault on 2026-11-27.
const OLD_NEXUS_STATE_PATH: &str = "/prefs/nexus_state.bin";

/// Errors from the preference store.
#[derive(Debug)]
pub enum StorageError {
    /// The LittleFS layer rejected an operation.
    Filesystem(LfsError),
    /// A protobuf could not be encoded.
    Encode,
    /// A protobuf could not be decoded.
    Decode,
    /// A file path is outside the safe preference namespace.
    BadPath,
    /// A written file read back different from what was written.
    Verify,
    /// The partition does not mount and is not erased: it is left untouched
    /// (never formatted) so its data can be saved.
    Unmountable,
    /// The Oxi Backup was not written.
    Backup(crate::oxi_backup::WriteError),
}

impl From<LfsError> for StorageError {
    fn from(error: LfsError) -> Self {
        Self::Filesystem(error)
    }
}

impl From<WriteError> for StorageError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Filesystem(error) => Self::Filesystem(error),
            WriteError::Mismatch => Self::Verify,
            WriteError::Encode => Self::Encode,
        }
    }
}

/// A littlefs block device view over the `spiffs` partition.
pub struct PartitionDevice {
    flash: RefCell<FlashStorage<'static>>,
    config: LfsConfig,
    offset: u32,
}

/// The `spiffs` entry of the flash's partition table: offset and length.
fn spiffs_partition(flash: &mut FlashStorage<'static>) -> Option<(u32, u32)> {
    /// ESP-IDF's data subtype for `spiffs`.
    const SPIFFS: u8 = 0x82;
    data_partition(flash, SPIFFS)
}

/// The first data partition of `subtype` in the flash's partition table:
/// offset and length.
///
/// Read one 32-byte entry at a time (magic 0xAA50, type, subtype, offset,
/// size) rather than with `esp_bootloader_esp_idf::partitions`, whose 3 KiB
/// table buffer and reads put 11 KiB on the V3's boot stack and overflowed
/// it.
pub(crate) fn data_partition(flash: &mut FlashStorage<'static>, subtype: u8) -> Option<(u32, u32)> {
    /// Where ESP-IDF keeps the partition table, and its most entries.
    const TABLE: u32 = 0x8000;
    const ENTRIES: u32 = 95;
    const DATA: u8 = 0x01;
    let mut entry = [0u8; 32];
    for index in 0..ENTRIES {
        flash.read(TABLE + index * 32, &mut entry).ok()?;
        if entry[..2] != [0xAA, 0x50] {
            return None;
        }
        if entry[2] == DATA && entry[3] == subtype {
            let word = |at: usize| {
                u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]])
            };
            return Some((word(4), word(8)));
        }
    }
    None
}

impl PartitionDevice {
    /// The filesystem lives where the flash's partition table puts
    /// `spiffs`, as C++ finds it: 0x670000 on the 8 MB layout, 0xC90000 on
    /// the 16 MB one (where 0x670000 is the second OTA slot).
    fn new(mut flash: FlashStorage<'static>) -> Self {
        let (offset, size) = match spiffs_partition(&mut flash) {
            Some(found) => found,
            None => {
                crate::logln!(
                    "storage: no spiffs partition in the table; using 0x{:X}",
                    FALLBACK_OFFSET
                );
                (FALLBACK_OFFSET, FALLBACK_SIZE)
            }
        };
        crate::logln!("storage: spiffs at 0x{:X}, {} KiB", offset, size / 1024);
        Self {
            flash: RefCell::new(flash.multicore_auto_park()),
            config: LfsConfig {
                block_size: BLOCK_SIZE,
                block_count: size as usize / BLOCK_SIZE,
            },
            offset,
        }
    }

    fn address(&self, block: u32, off: usize) -> u32 {
        self.offset + block * BLOCK_SIZE as u32 + off as u32
    }
}

impl PartitionDevice {
    /// True when every byte of the partition reads 0xFF. A read error counts
    /// as not erased, so it is never formatted on a guess.
    fn is_erased(&self) -> bool {
        let mut chunk = [0u8; 256];
        for block in 0..self.config.block_count as u32 {
            for off in (0..BLOCK_SIZE).step_by(chunk.len()) {
                if self.read(block, off, &mut chunk).is_err()
                    || chunk.iter().any(|&byte| byte != 0xFF)
                {
                    return false;
                }
            }
        }
        true
    }
}

/// One flash page on the stack, word-aligned as the flash ROM wants it.
#[repr(align(4))]
struct InternalPage([u8; 256]);

/// `write_nor`, copying `data` through internal RAM a page at a time: it may
/// lie on the heap's PSRAM spill region, and the flash ROM would read it
/// there itself while it owns the bus both chips share.
pub(crate) fn write_through_internal(
    flash: &mut FlashStorage<'_>,
    offset: u32,
    data: &[u8],
) -> Result<(), esp_storage::FlashStorageError> {
    let mut page = InternalPage([0; 256]);
    for (at, chunk) in (offset..)
        .step_by(page.0.len())
        .zip(data.chunks(page.0.len()))
    {
        let copy = &mut page.0[..chunk.len()];
        copy.copy_from_slice(chunk);
        flash.write_nor(at, copy)?;
    }
    Ok(())
}

impl BlockDevice for PartitionDevice {
    fn config(&self) -> LfsConfig {
        self.config
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> Result<(), LfsError> {
        if block as usize >= self.config.block_count || off + out.len() > BLOCK_SIZE {
            return Err(LfsError::OutOfBounds);
        }

        self.flash
            .borrow_mut()
            .read(self.address(block, off), out)
            .map_err(|_| LfsError::Io)
    }

    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> Result<(), LfsError> {
        if block as usize >= self.config.block_count || off + data.len() > BLOCK_SIZE {
            return Err(LfsError::OutOfBounds);
        }

        let address = self.address(block, off);
        write_through_internal(self.flash.get_mut(), address, data).map_err(|_| LfsError::Io)
    }

    fn erase(&mut self, block: u32) -> Result<(), LfsError> {
        if block as usize >= self.config.block_count {
            return Err(LfsError::OutOfBounds);
        }

        let from = self.address(block, 0);
        self.flash
            .get_mut()
            .erase(from, from + BLOCK_SIZE as u32)
            .map_err(|_| LfsError::Io)
    }

    fn sync(&mut self) -> Result<(), LfsError> {
        Ok(())
    }
}

/// Default state used when the filesystem cannot be mounted.
pub fn default_loaded() -> Loaded {
    let mut loaded = Loaded::default();
    fill_defaults(&mut loaded);
    loaded
}

/// Writes the defaults into `loaded` in place (see `defaults::fill_defaults`).
pub fn fill_defaults(loaded: &mut Loaded) {
    defaults::fill_defaults(
        loaded,
        crate::board::HW_MODEL,
        oximesh_node::state::DEFAULT_NODE_NUM,
        crate::board::HAS_SCREEN,
    );
}

/// Puts `loaded` back to the defaults after a failed load. Out of line so
/// the caller's frame holds no second copy of the settings.
#[inline(never)]
pub fn reset_loaded(loaded: &mut Loaded) {
    fill_defaults(loaded);
}

/// The mounted preference store.
pub struct Storage {
    fs: FilesystemMut<PartitionDevice>,
    formatted: bool,
    /// Settings files that were not there (fresh filesystem, factory
    /// reset): the Oxi Backup goes over their defaults if there is one.
    missing: Parts,
    /// Settings files that did not read or decode: the Oxi Backup goes
    /// over them if there is one; without one the file is kept and the
    /// node runs on RAM defaults.
    damaged: Parts,
}

impl Storage {
    /// Mounts the existing filesystem, formatting it only when no LittleFS root
    /// can be found.
    ///
    /// The caller must have initialised a global allocator first: this crate's
    /// filesystem implementation uses `alloc`.
    // Out of line: inlined, its locals sat in `boot_storage`'s frame (18 KB).
    #[inline(never)]
    pub fn load(
        flash: FlashStorage<'static>,
        loaded: &mut Loaded,
        erase_first: bool,
    ) -> Result<Self, StorageError> {
        crate::ota::set_flash_capacity(flash.capacity());
        // MCUINFO's chip facts (C++ esp_chip_info): the S3 has two cores,
        // 2.4 GHz Wi-Fi and BLE; the flash size is what the ROM detected.
        let mac = esp_hal::efuse::base_mac_address();
        let mut mac_bytes = [0u8; 6];
        mac_bytes.copy_from_slice(&mac.as_bytes()[..6]);
        crate::state::set_mcu_facts(oximesh_nexus::McuFacts::Esp32 {
            model: "ESP32-S3",
            cores: 2,
            features: "WiFi,BLE",
            flash_bytes: flash.capacity() as u32,
            sdk: "none (Rust, esp-hal 1.2)",
            mac: mac_bytes,
        });
        let mut device = PartitionDevice::new(flash);
        if erase_first {
            // FSFORMAT CONFIRM: the user chose to give up the old contents.
            crate::logln!("storage: formatting on request");
            Filesystem::format_device(&mut device)?;
        }

        let formatted = match Filesystem::mount_device(&device) {
            Ok(_) => false,
            Err(error) => {
                crate::logln!("storage: LittleFS mount failed ({error:?})");
                // Format only an erased partition (a new board). Anything
                // else is kept byte for byte: the caller runs on RAM
                // defaults and the data can still be backed up.
                if !device.is_erased() {
                    crate::logln!("storage: partition not erased, left untouched");
                    return Err(StorageError::Unmountable);
                }
                crate::logln!("storage: partition erased, formatting");
                Filesystem::format_device(&mut device)?;
                true
            }
        };

        let mut fs = Filesystem::mount_device_mut(device)?;
        let _ = fs.create_dir("/prefs");

        let mut missing = Parts::default();
        for (path, part) in [
            (paths::CONFIG, &mut missing.config),
            (paths::CHANNELS, &mut missing.channels),
            (paths::DEVICE_STATE, &mut missing.device),
        ] {
            *part = matches!(fs.as_filesystem().stat(path), Err(LfsError::NotFound));
        }

        let mut created_defaults = false;
        let mut damaged = Parts::default();
        loaded.config_invalid = load_or_default(
            &mut fs,
            paths::CONFIG,
            prefs::decode_config,
            || defaults::default_config(crate::board::HAS_SCREEN),
            &mut created_defaults,
            &mut loaded.config,
        )?;
        damaged.config = loaded.config_invalid;
        damaged.channels = load_or_default(
            &mut fs,
            paths::CHANNELS,
            prefs::decode_channels,
            defaults::default_channels,
            &mut created_defaults,
            &mut loaded.channels,
        )?;
        damaged.device = load_or_default(
            &mut fs,
            paths::DEVICE_STATE,
            prefs::decode_device_state,
            || {
                defaults::default_device_state(
                    crate::board::HW_MODEL,
                    oximesh_node::state::DEFAULT_NODE_NUM,
                )
            },
            &mut created_defaults,
            &mut loaded.device,
        )?;
        load_or_default(
            &mut fs,
            paths::MODULE_CONFIG,
            prefs::decode_module_config,
            defaults::default_module_config,
            &mut created_defaults,
            &mut loaded.module_config,
        )?;
        load_or_default(
            &mut fs,
            paths::UI_CONFIG,
            prefs::decode_ui_config,
            defaults::default_ui_config,
            &mut created_defaults,
            &mut loaded.ui_config,
        )?;

        (loaded.canned_messages, loaded.ringtone) = admin_state::load(
            fs.read_file(paths::CANNED_MESSAGES).ok().as_deref(),
            fs.read_file(paths::RINGTONE).ok().as_deref(),
            fs.read_file(admin_state::LEGACY_PATH).ok().as_deref(),
        );

        fs.sync()?;
        crate::logln!(
            "storage: mounted LittleFS (formatted={formatted}, defaults={created_defaults})"
        );

        Ok(Self {
            fs,
            formatted,
            missing,
            damaged,
        })
    }

    /// The settings files [`Self::load`] found missing or broken: the Oxi
    /// Backup goes over them if there is one.
    pub fn broken_parts(&self) -> Parts {
        Parts {
            config: self.missing.config || self.damaged.config,
            channels: self.missing.channels || self.damaged.channels,
            device: self.missing.device || self.damaged.device,
        }
    }

    /// The settings files that were broken (not merely missing).
    pub fn damaged_parts(&self) -> Parts {
        self.damaged
    }

    /// True when the filesystem had to be formatted during [`Self::load`].
    pub fn was_formatted(&self) -> bool {
        self.formatted
    }

    /// Saves `config.proto`.
    #[inline(never)]
    pub fn save_config(&mut self, config: &LocalConfig) -> Result<(), StorageError> {
        self.write_message(paths::CONFIG, config)
    }

    /// Saves `channels.proto`.
    #[inline(never)]
    pub fn save_channels(
        &mut self,
        channels: &oximesh_proto::meshtastic::ChannelFile,
    ) -> Result<(), StorageError> {
        self.write_message(paths::CHANNELS, channels)
    }

    /// Saves `device.proto`.
    #[inline(never)]
    pub fn save_device(&mut self, device: &DeviceState) -> Result<(), StorageError> {
        self.write_message(paths::DEVICE_STATE, device)
    }

    /// Saves `module.proto`.
    #[inline(never)]
    pub fn save_module_config(&mut self, config: &LocalModuleConfig) -> Result<(), StorageError> {
        self.write_message(paths::MODULE_CONFIG, config)
    }

    /// Saves the canned messages and ringtone to the C++ files and drops
    /// OxiMesh's former `admin_strings.bin`.
    #[inline(never)]
    pub fn save_admin_strings(
        &mut self,
        canned: &admin_state::CannedMessages,
        ringtone: &admin_state::Ringtone,
    ) -> Result<(), StorageError> {
        self.write_message(
            paths::CANNED_MESSAGES,
            &admin_state::canned_messages_config(canned),
        )?;
        self.write_message(paths::RINGTONE, &admin_state::ringtone_config(ringtone))?;
        // Missing after the first save; nothing to report then.
        let _ = self.fs.remove_file(admin_state::LEGACY_PATH);
        Ok(())
    }

    /// Saves `uiconfig.proto`.
    #[inline(never)]
    pub fn save_ui_config(
        &mut self,
        config: &oximesh_proto::meshtastic::DeviceUIConfig,
    ) -> Result<(), StorageError> {
        self.write_message(paths::UI_CONFIG, config)
    }

    /// Deletes one file if it exists.
    pub fn delete_file(&mut self, path: &str) -> Result<(), StorageError> {
        if !path.starts_with("/prefs/") {
            return Err(StorageError::BadPath);
        }
        self.fs
            .remove_file(path)
            .map_err(StorageError::Filesystem)?;
        self.fs.sync().map_err(StorageError::Filesystem)
    }

    /// Backs up the preference files to `/prefs_backup`, over an earlier
    /// backup (C++ ignores the mkdir result; review H-21).
    pub fn backup_preferences(&mut self) -> Result<(), StorageError> {
        match self.fs.create_dir("/prefs_backup") {
            Ok(()) | Err(LfsError::AlreadyExists) => {}
            Err(error) => return Err(StorageError::Filesystem(error)),
        }
        for path in backup_files() {
            if let Ok(data) = self.fs.read_file(path) {
                let name = path.trim_start_matches("/prefs/");
                let target = alloc::format!("/prefs_backup/{name}");
                write_verified(&mut self.fs, &target, &data)?;
            }
        }
        self.fs.sync().map_err(StorageError::Filesystem)
    }

    /// Restores the preference files from `/prefs_backup`. Without any
    /// backed-up file it fails, so BLOAD answers "Backup not found" and
    /// does not reboot (C++; review H-21).
    pub fn restore_preferences(&mut self) -> Result<(), StorageError> {
        let mut restored = false;
        for path in backup_files() {
            let name = path.trim_start_matches("/prefs/");
            let source = alloc::format!("/prefs_backup/{name}");
            if let Ok(data) = self.fs.read_file(&source) {
                write_verified(&mut self.fs, path, &data)?;
                restored = true;
            }
        }
        if !restored {
            return Err(StorageError::Filesystem(LfsError::NotFound));
        }
        self.fs.sync().map_err(StorageError::Filesystem)
    }

    /// Removes the flash preference backup.
    pub fn remove_backup_preferences(&mut self) -> Result<(), StorageError> {
        for path in backup_files() {
            let name = path.trim_start_matches("/prefs/");
            let target = alloc::format!("/prefs_backup/{name}");
            let _ = self.fs.remove_file(&target);
        }
        let _ = self.fs.remove_dir("/prefs_backup");
        self.fs.sync().map_err(StorageError::Filesystem)
    }

    /// Resets config, channels, modules and UI while keeping identity and nodes.
    pub fn factory_reset_config(&mut self) -> Result<(), StorageError> {
        for path in [
            paths::CONFIG,
            paths::CHANNELS,
            paths::MODULE_CONFIG,
            paths::UI_CONFIG,
            OLD_NEXUS_STATE_PATH,
            paths::CANNED_MESSAGES,
            paths::RINGTONE,
            admin_state::LEGACY_PATH,
        ] {
            let _ = self.fs.remove_file(path);
        }
        self.fs.sync().map_err(StorageError::Filesystem)
    }

    /// Erases the persisted node database.
    pub fn factory_reset_nodes(&mut self) -> Result<(), StorageError> {
        let _ = self.fs.remove_file(paths::NODES);
        self.fs.sync().map_err(StorageError::Filesystem)
    }

    /// Erases all preference state, including identity and nodes.
    pub fn factory_reset_device(&mut self) -> Result<(), StorageError> {
        for path in backup_files() {
            let _ = self.fs.remove_file(path);
        }
        let _ = self.fs.remove_file(BLE_BONDS_PATH);
        self.fs.sync().map_err(StorageError::Filesystem)
    }

    /// Streams `/prefs/nodes.proto` into the node table, bit by bit (after
    /// `state::init`). A missing file is written as the empty default.
    #[inline(never)]
    pub fn load_nodes(&mut self) {
        let loaded = oximesh_store::lfs::decode_file_streamed(
            self.fs.as_filesystem(),
            paths::NODES,
            |decoder, len| oximesh_node::state::load_nodes(decoder, len),
        );
        match loaded {
            Ok(Ok(count)) => crate::logln!("storage: {count} nodes loaded"),
            Ok(Err(_)) => crate::logln!(
                "storage: {} is corrupt, keeping it and starting with no nodes",
                paths::NODES
            ),
            Err(LfsError::NotFound) => {
                match oximesh_store::lfs::write_message_streamed(
                    &mut self.fs,
                    paths::NODES,
                    &oximesh_node::state::LiveNodes,
                ) {
                    Ok(()) => crate::logln!("storage: created default {}", paths::NODES),
                    Err(error) => {
                        crate::logln!("storage: could not create {} ({error:?})", paths::NODES)
                    }
                }
            }
            Err(error) => crate::logln!(
                "storage: cannot read {} ({error:?}), starting with no nodes",
                paths::NODES
            ),
        }
    }

    /// Writes `/prefs/nodes.proto` from the live node table, streamed: no
    /// 29 KB snapshot and no buffer the size of the file (both ran the V3 heap
    /// out with Wi-Fi and OxiCore on).
    #[inline(never)]
    pub fn save_nodes(&mut self) -> Result<(), StorageError> {
        Ok(oximesh_store::lfs::write_message_streamed(
            &mut self.fs,
            paths::NODES,
            &oximesh_node::state::LiveNodes,
        )?)
    }

    /// Reads the Rust-only BLE bond cache.
    ///
    /// A missing file is normal on first boot and returns an empty vector.
    /// Reads a small file into `buf`; empty when missing or too large.
    fn read_small<'b>(&self, path: &str, buf: &'b mut [u8]) -> &'b [u8] {
        self.read_bounded(path, buf).unwrap_or(&[])
    }

    /// Reads a small file into `buf`: empty when missing or unreadable, its
    /// size as the error when it is larger than `buf` (so a newer, longer
    /// vault is not mistaken for no vault).
    fn read_bounded<'b>(&self, path: &str, buf: &'b mut [u8]) -> Result<&'b [u8], u32> {
        let fs = self.fs.as_filesystem();
        match fs.read_file_into(path, buf) {
            Ok(len) => Ok(&buf[..len]),
            Err(LfsError::NoSpace) => Err(fs.stat(path).map_or(0, |entry| entry.size)),
            Err(_) => Ok(&[]),
        }
    }

    /// Reads the Rust-only BLE bond cache (at most 512 bytes, as kept).
    pub fn load_ble_bonds<'b>(&self, buf: &'b mut [u8; 512]) -> &'b [u8] {
        self.read_small(BLE_BONDS_PATH, buf)
    }

    /// Writes the Rust-only BLE bond cache.
    #[inline(never)]
    pub fn save_ble_bonds(&mut self, bytes: &[u8]) -> Result<(), StorageError> {
        self.write(BLE_BONDS_PATH, bytes)
    }

    /// Writes the C++ `/nexus.bin` vault and our `/oximesh.bin` (Nexus SAVE)
    /// and removes OxiMesh's former `/prefs/nexus_state.bin`.
    #[inline(never)]
    pub fn save_nexus_vault(&mut self) -> Result<(), StorageError> {
        self.write(paths::NEXUS_VAULT, &oximesh_node::state::nexus_vault_file())?;
        self.write(
            oximesh_store::oxi_vault::PATH,
            &oximesh_node::state::oxi_vault_file(),
        )?;
        let _ = self.fs.remove_file(OLD_NEXUS_STATE_PATH);
        Ok(())
    }

    /// The filesystem for the Nexus file commands.
    pub fn files(&mut self) -> oximesh_store::lfs::LfsFiles<'_, PartitionDevice> {
        oximesh_store::lfs::LfsFiles {
            fs: &mut self.fs,
            nrf52: false,
        }
    }

    /// Reads `/oximesh.bin`; empty when there is none.
    /// Reads `/oximesh.bin`; its size as the error when longer than this
    /// firmware's layout (a newer vault, which is ignored).
    pub fn load_oxi_vault<'b>(
        &self,
        buf: &'b mut [u8; oximesh_store::oxi_vault::LEN],
    ) -> Result<&'b [u8], u32> {
        self.read_bounded(oximesh_store::oxi_vault::PATH, buf)
    }

    /// Reads the C++ `/nexus.bin` vault; empty when there is none.
    pub fn load_nexus_vault<'b>(
        &self,
        buf: &'b mut [u8; oximesh_store::nexus_vault::FILE_LEN],
    ) -> Result<&'b [u8], u32> {
        self.read_bounded(paths::NEXUS_VAULT, buf)
    }

    fn write_message<M: oximesh_proto::Codec>(
        &mut self,
        path: &str,
        message: &M,
    ) -> Result<(), StorageError> {
        Ok(oximesh_store::lfs::write_message(
            &mut self.fs,
            path,
            message,
        )?)
    }

    #[inline(never)]
    fn write(&mut self, path: &str, bytes: &[u8]) -> Result<(), StorageError> {
        Ok(write_verified(&mut self.fs, path, bytes)?)
    }
}

/// Loads one preference file into `out`, writing the default file when it
/// is missing. Returns true when the stored file exists but cannot be used.
/// `out` is filled in place: returned by value, each message was copied
/// through several kilobytes of stack.
#[inline(never)]
fn load_or_default<M, F>(
    fs: &mut FilesystemMut<PartitionDevice>,
    path: &str,
    decode: F,
    default: fn() -> M,
    created_defaults: &mut bool,
    out: &mut M,
) -> Result<bool, StorageError>
where
    M: Default + oximesh_proto::Codec,
    F: Fn(&[u8], &mut M) -> Result<(), prefs::PrefsDecodeError>,
{
    match fs.read_file(path) {
        Ok(bytes) => {
            *out = M::default();
            if let Err(error) = decode(&bytes, out) {
                crate::logln!(
                    "storage: {path} is corrupt ({error:?}), keeping it and using defaults"
                );
                *out = default();
                return Ok(true);
            }
            Ok(false)
        }
        Err(LfsError::NotFound) => {
            *out = default();
            oximesh_store::lfs::write_message(fs, path, out)?;
            *created_defaults = true;
            crate::logln!("storage: created default {path}");
            Ok(false)
        }
        Err(error) => {
            crate::logln!("storage: cannot read {path} ({error:?}), using defaults");
            *out = default();
            Ok(true)
        }
    }
}

fn backup_files() -> &'static [&'static str] {
    &[
        paths::CONFIG,
        paths::CHANNELS,
        paths::MODULE_CONFIG,
        paths::DEVICE_STATE,
        paths::NODES,
        paths::UI_CONFIG,
        paths::CANNED_MESSAGES,
        paths::RINGTONE,
    ]
}

/// Marks the format request (RTC RAM holds garbage after power-on).
const FORMAT_MAGIC: u32 = 0x464D_5446;

#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut FORMAT_REQUEST: u32 = 0;

/// Asks the next boot to format the preference partition, then resets.
/// Installed as the node's format hook while storage is unreadable.
pub fn format_on_next_boot() {
    // SAFETY: a plain u32, written here and read once at boot.
    unsafe { core::ptr::write_volatile(&raw mut FORMAT_REQUEST, FORMAT_MAGIC) };
    crate::state::request_reset(1);
}

/// Whether the previous boot asked for a format; clears the request.
pub fn take_format_request() -> bool {
    // SAFETY: see `format_on_next_boot`.
    let requested = unsafe { core::ptr::read_volatile(&raw const FORMAT_REQUEST) } == FORMAT_MAGIC;
    unsafe { core::ptr::write_volatile(&raw mut FORMAT_REQUEST, 0) };
    requested
}
