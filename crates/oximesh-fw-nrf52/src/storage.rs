// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! LittleFS-backed `/prefs` persistence on the nRF52840 internal flash.
//!
//! OxiMesh uses the region and geometry of the Adafruit InternalFS that C++
//! Nexus uses: 28 KiB at `0xED000..0xF4000` in 224 blocks of 128 bytes, but
//! littlefs v2 instead of v1. On the first boot over C++ (or over OxiMesh's
//! former 4 KiB-block layout) the files are migrated; see
//! `oximesh_store::nrf_migration`. The C++ warm-node-store below it
//! (`0xEA000..0xED000`) is a cache that OxiMesh does not keep.
//!
//! Flash writes go through `embassy-nrf`'s `Nvmc` driver, or S140 once it
//! owns the flash. The flash erases 4 KiB pages, so erasing a 128-byte block
//! keeps the page's other blocks (see `PartitionDevice::erase`).

use core::cell::RefCell;

#[cfg(feature = "ble-s140")]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering;

use embassy_nrf::nvmc::Nvmc;
use embedded_storage::nor_flash::NorFlash;
use littlefs_rust::{
    BlockDevice, Config as LfsConfig, Error as LfsError, Filesystem, FilesystemMut,
};
#[cfg(feature = "ble-s140")]
use nrf_softdevice::raw;
use oximesh_node::admin_state;
use oximesh_node::defaults;
use oximesh_node::oxi_backup::Parts;
use oximesh_node::Loaded;
use oximesh_proto::meshtastic::{
    ChannelFile, DeviceState, HardwareModel, LocalConfig, LocalModuleConfig,
};
use oximesh_store::lfs::{write_verified, Borrowed, DynDevice, WriteError};
use oximesh_store::nrf_migration;
use oximesh_store::paths;

const BLE_BONDS_PATH: &str = "/prefs/ble_bonds.bin";

/// OxiMesh's former TIER/firewall file, replaced by the vault on 2026-11-27.
const OLD_NEXUS_STATE_PATH: &str = "/prefs/nexus_state.bin";
use oximesh_store::prefs;

use crate::state::{self, SaveRequest};

macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// Start of the Adafruit InternalFS region, the one C++ Nexus also uses.
pub const PARTITION_OFFSET: u32 = 0x000E_D000;

/// Size of the region: 7 flash pages.
pub const PARTITION_SIZE: u32 = 0x0000_7000;

/// The nRF52840 erases flash in 4 KiB pages.
const PAGE_SIZE: usize = 4096;
/// Words one flash write can carry: a 128-byte block plus word padding.
const WORDS_MAX: usize = BLOCK_SIZE / 4 + 1;
/// The page `erase` keeps the other blocks in (4 KiB, static: one at a time).
static mut ERASE_PAGE: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
static ERASE_PAGE_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// LittleFS block size, the C++ InternalFS one (see `nrf_migration`).
pub const BLOCK_SIZE: usize = nrf_migration::LAYOUT.block_size;

/// Number of LittleFS blocks in the region.
pub const BLOCK_COUNT: usize = nrf_migration::LAYOUT.block_count;

const LFS_CONFIG: LfsConfig = nrf_migration::LAYOUT;

const _: () = assert!(BLOCK_SIZE * BLOCK_COUNT == PARTITION_SIZE as usize);
const _: () = assert!(PAGE_SIZE % BLOCK_SIZE == 0);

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
    /// The region does not mount and is neither erased nor an older layout:
    /// it is left untouched (never formatted) so its data can be saved.
    Unmountable(oximesh_store::nrf_migration::KeepReason),
}

impl StorageError {
    /// Plain words for faults and logs (`{:?}` prints nothing in release
    /// nRF builds).
    pub fn text(&self) -> &'static str {
        use oximesh_store::nrf_migration::KeepReason;
        match self {
            Self::Filesystem(error) => match error {
                LfsError::Corrupt => "filesystem corrupt",
                LfsError::Io => "flash I/O error",
                LfsError::NoSpace => "filesystem full",
                LfsError::NotFound => "file not found",
                LfsError::InvalidConfig => "filesystem geometry mismatch",
                _ => "filesystem error",
            },
            Self::Encode => "encode failed",
            Self::Decode => "decode failed",
            Self::BadPath => "bad path",
            Self::Verify => "read-back differs",
            Self::Unmountable(KeepReason::Unknown) => "does not mount, unknown contents",
            Self::Unmountable(KeepReason::Damaged(_)) => "does not mount, old layout damaged",
        }
    }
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

/// Set after S140 is enabled. From then on flash is programmed/erased through
/// the SoftDevice; direct NVMC access would fault.
#[cfg(feature = "ble-s140")]
static SD_FLASH_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Switches the preference store to SoftDevice flash operations.
#[cfg(feature = "ble-s140")]
pub(crate) fn enable_softdevice_flash() {
    SD_FLASH_ACTIVE.store(true, Ordering::Relaxed);
}

/// The flash controller, shared by the filesystem and the Oxi Backup page.
/// Taken out only for the length of one operation.
static FLASH: critical_section::Mutex<RefCell<Option<Nvmc<'static>>>> =
    critical_section::Mutex::new(RefCell::new(None));

/// Hands the flash controller to the store (once, at boot).
fn install_flash(flash: Nvmc<'static>) {
    critical_section::with(|cs| *FLASH.borrow(cs).borrow_mut() = Some(flash));
}

/// Runs `op` with the flash controller; an I/O error if it is missing.
fn with_nvmc(op: impl FnOnce(&mut Nvmc<'static>) -> bool) -> littlefs_rust::Result<()> {
    crate::feed_watchdog();
    let taken = critical_section::with(|cs| FLASH.borrow(cs).borrow_mut().take());
    let Some(mut flash) = taken else {
        return Err(LfsError::Io);
    };
    let ok = op(&mut flash);
    critical_section::with(|cs| *FLASH.borrow(cs).borrow_mut() = Some(flash));
    if ok {
        Ok(())
    } else {
        Err(LfsError::Io)
    }
}

/// Times a SoftDevice flash operation is retried when the SoftDevice is busy
/// or its completion does not come in time (BLE traffic delays it). Erase
/// and NOR programming are idempotent, so a retry is safe; giving up half
/// way through a page rewrite is what loses data.
#[cfg(feature = "ble-s140")]
const SD_FLASH_ATTEMPTS: u32 = 40;

/// Runs one SoftDevice flash operation to completion, retrying as above.
#[cfg(feature = "ble-s140")]
fn sd_flash(op: impl Fn() -> u32) -> littlefs_rust::Result<()> {
    for _ in 0..SD_FLASH_ATTEMPTS {
        // Each attempt is bounded (`wait_softdevice_flash`), so a stuck
        // flash still ends in an error, never in a silent hang.
        crate::feed_watchdog();
        match op() {
            raw::NRF_SUCCESS => {
                if wait_softdevice_flash().is_ok() {
                    return Ok(());
                }
            }
            raw::NRF_ERROR_BUSY => {}
            _ => return Err(LfsError::Io),
        }
        cortex_m::asm::delay(64_000);
    }
    Err(LfsError::Io)
}

/// Internal flash is memory-mapped. Reading it directly also avoids touching
/// the NVMC register block after S140 has taken it over.
fn mapped(address: u32, len: usize) -> &'static [u8] {
    // SAFETY: callers pass ranges inside internal flash, which is always mapped and
    // readable. The bytes can change under a later erase or write, so every
    // caller copies or compares them before the storage task writes again.
    unsafe { core::slice::from_raw_parts(address as *const u8, len) }
}

/// Writes whole words (at most `WORDS_MAX`), through S140 once it owns the
/// flash.
fn flash_write_words(address: u32, bytes: &[u8]) -> littlefs_rust::Result<()> {
    #[cfg(feature = "ble-s140")]
    if SD_FLASH_ACTIVE.load(Ordering::Relaxed) {
        // S140 reads the words until the write completes; we wait for that,
        // so a stack buffer is enough.
        let mut words = [0u32; WORDS_MAX];
        let count = bytes.len() / 4;
        let words = words.get_mut(..count).ok_or(LfsError::OutOfBounds)?;
        for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(4)) {
            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        // SAFETY: SoftDevice flash calls (SVC); `words` outlives the operation
        // because `sd_flash` waits for its completion event before returning.
        return sd_flash(|| unsafe {
            raw::sd_flash_write(address as *mut u32, words.as_ptr(), count as u32)
        });
    }
    with_nvmc(|flash| flash.write(address, bytes).is_ok())
}

/// Erases one 4 KiB page, through S140 once it owns the flash.
fn flash_erase_page(address: u32) -> littlefs_rust::Result<()> {
    #[cfg(feature = "ble-s140")]
    if SD_FLASH_ACTIVE.load(Ordering::Relaxed) {
        // SAFETY: a SoftDevice flash call on a page inside our storage region.
        return sd_flash(|| unsafe { raw::sd_flash_page_erase(address / PAGE_SIZE as u32) });
    }
    with_nvmc(|flash| flash.erase(address, address + PAGE_SIZE as u32).is_ok())
}

/// A LittleFS block device over the internal flash region.
pub struct PartitionDevice {
    config: LfsConfig,
}

impl PartitionDevice {
    fn new(flash: Nvmc<'static>) -> Self {
        install_flash(flash);
        Self { config: LFS_CONFIG }
    }

    fn address(&self, block: u32, off: usize) -> u32 {
        PARTITION_OFFSET + block * BLOCK_SIZE as u32 + off as u32
    }

    fn mapped(address: u32, len: usize) -> &'static [u8] {
        mapped(address, len)
    }

    /// Programs `data` at any address. LittleFS may program partial words;
    /// the flash takes whole words, so the surrounding bytes are kept.
    fn program(&mut self, start: u32, data: &[u8]) -> littlefs_rust::Result<()> {
        let aligned_start = start & !3;
        let aligned_end = (start + data.len() as u32 + 3) & !3;
        let len = (aligned_end - aligned_start) as usize;
        // littlefs programs within one block: a block plus word padding.
        let mut words = [0u8; WORDS_MAX * 4];
        let words = words.get_mut(..len).ok_or(LfsError::OutOfBounds)?;
        words.copy_from_slice(Self::mapped(aligned_start, len));
        let offset = (start - aligned_start) as usize;
        words[offset..offset + data.len()].copy_from_slice(data);
        flash_write_words(aligned_start, words)
    }

    fn erase_with(
        &mut self,
        page_start: u32,
        start: u32,
        page: &mut [u8; PAGE_SIZE],
    ) -> littlefs_rust::Result<()> {
        let offset = (start - page_start) as usize;
        page[offset..offset + BLOCK_SIZE].fill(0xFF);
        flash_erase_page(page_start)?;
        // Every kept block is written back even if one fails, so a failure
        // costs at most that block, never the rest of the page.
        let mut result = Ok(());
        for (index, kept) in page.chunks(BLOCK_SIZE).enumerate() {
            if kept.iter().any(|&byte| byte != 0xFF) {
                if let Err(error) =
                    flash_write_words(page_start + (index * BLOCK_SIZE) as u32, kept)
                {
                    result = Err(error);
                }
            }
        }
        result
    }

    /// Erases every page of the region.
    fn erase_region(&mut self) -> littlefs_rust::Result<()> {
        for page in (PARTITION_OFFSET..PARTITION_OFFSET + PARTITION_SIZE).step_by(PAGE_SIZE) {
            flash_erase_page(page)?;
        }
        Ok(())
    }
}

/// Where the Oxi Backup lives: the 4 KiB page the linker leaves free below
/// the filesystem (`memory.x`: the app ends at 0xEA000, as in C++).
pub const BACKUP_PAGE: u32 = 0x000E_C000;

/// `OXIBACKUP`'s summary of the Oxi Backup in flash, read in place from
/// the mapped page, or why there is none.
pub fn backup_status(
) -> Result<oximesh_node::oxi_backup::Status, oximesh_store::oxi_backup::BackupError> {
    oximesh_node::oxi_backup::Status::of_page(mapped(
        BACKUP_PAGE,
        oximesh_store::oxi_backup::PAGE_LEN,
    ))
}

/// Only the settings of the Oxi Backup ([`Settings::decode`]): for a restore
/// at boot and the sequence, without the bonds and vaults on the stack.
///
/// [`Settings::decode`]: oximesh_store::oxi_backup::Settings::decode
pub fn read_backup_settings(
) -> Result<oximesh_store::oxi_backup::Settings, oximesh_store::oxi_backup::BackupError> {
    oximesh_store::oxi_backup::Settings::decode(mapped(
        BACKUP_PAGE,
        oximesh_store::oxi_backup::PAGE_LEN,
    ))
}

/// Only the bonds and vaults of the Oxi Backup, borrowed from the mapped
/// page ([`Backup::decode_extras`]). The slices are flash: use them before
/// the storage task starts (it may rewrite the page).
///
/// [`Backup::decode_extras`]: oximesh_store::oxi_backup::Backup::decode_extras
pub fn read_backup_extras(
) -> Result<oximesh_store::oxi_backup::Extras<'static>, oximesh_store::oxi_backup::BackupError> {
    oximesh_store::oxi_backup::Backup::decode_extras(mapped(
        BACKUP_PAGE,
        oximesh_store::oxi_backup::PAGE_LEN,
    ))
}

/// Writes `page` as the Oxi Backup unless the flash already holds it.
/// Returns whether it wrote. Only the storage task calls this.
pub fn write_backup_page(page: &[u8; PAGE_SIZE]) -> littlefs_rust::Result<bool> {
    if mapped(BACKUP_PAGE, PAGE_SIZE) == page.as_slice() {
        return Ok(false);
    }
    flash_erase_page(BACKUP_PAGE)?;
    for (index, chunk) in page.chunks(BLOCK_SIZE).enumerate() {
        if chunk.iter().any(|&byte| byte != 0xFF) {
            flash_write_words(BACKUP_PAGE + (index * BLOCK_SIZE) as u32, chunk)?;
        }
    }
    if mapped(BACKUP_PAGE, PAGE_SIZE) == page.as_slice() {
        Ok(true)
    } else {
        Err(LfsError::Io)
    }
}

impl BlockDevice for PartitionDevice {
    fn config(&self) -> LfsConfig {
        self.config
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        if block as usize >= BLOCK_COUNT || off + out.len() > BLOCK_SIZE {
            return Err(LfsError::OutOfBounds);
        }
        out.copy_from_slice(Self::mapped(self.address(block, off), out.len()));
        Ok(())
    }

    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
        if block as usize >= BLOCK_COUNT || off + data.len() > BLOCK_SIZE {
            return Err(LfsError::OutOfBounds);
        }
        if data.is_empty() {
            return Ok(());
        }
        self.program(self.address(block, off), data)
    }

    /// Erases one 128-byte block. The flash only erases whole 4 KiB pages
    /// (32 blocks), so:
    /// - a block that already reads as erased needs nothing;
    /// - otherwise the page is copied to RAM, erased, and its other blocks
    ///   written back, as the Adafruit InternalFS does for C++. A power cut
    ///   inside that window loses the page's other blocks.
    fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
        if block as usize >= BLOCK_COUNT {
            return Err(LfsError::OutOfBounds);
        }
        let start = self.address(block, 0);
        if Self::mapped(start, BLOCK_SIZE)
            .iter()
            .all(|&byte| byte == 0xFF)
        {
            return Ok(());
        }

        let page_start = start & !(PAGE_SIZE as u32 - 1);
        // One static page buffer: only the storage task erases, one page at
        // a time (the guard turns a second, overlapping use into an error).
        if ERASE_PAGE_BUSY.swap(true, Ordering::Acquire) {
            return Err(LfsError::Io);
        }
        // SAFETY: ERASE_PAGE_BUSY was false and is now true, so this is the only live
        // reference until it is cleared below.
        let page = unsafe { &mut *core::ptr::addr_of_mut!(ERASE_PAGE) };
        page.copy_from_slice(Self::mapped(page_start, PAGE_SIZE));
        let result = self.erase_with(page_start, start, page);
        ERASE_PAGE_BUSY.store(false, Ordering::Release);
        result
    }

    fn sync(&mut self) -> littlefs_rust::Result<()> {
        Ok(())
    }
}

/// Waits for the SoftDevice flash operation completion event.
///
/// This runs in the storage task and deliberately blocks the executor until
/// the operation finishes. The alternative is an async LittleFS worker; the
/// blocking adapter keeps the existing synchronous block-device API.
#[cfg(feature = "ble-s140")]
fn wait_softdevice_flash() -> littlefs_rust::Result<()> {
    let mut spins = 0u32;
    loop {
        let mut event = 0u32;
        // SAFETY: a SoftDevice call (SVC) writing one word to a local.
        let result = unsafe { raw::sd_evt_get(&mut event) };
        if result == raw::NRF_SUCCESS {
            match event {
                raw::NRF_SOC_EVTS_NRF_EVT_FLASH_OPERATION_SUCCESS => return Ok(()),
                raw::NRF_SOC_EVTS_NRF_EVT_FLASH_OPERATION_ERROR => return Err(LfsError::Io),
                _ => {}
            }
        } else if result == raw::NRF_ERROR_NOT_FOUND {
            spins = spins.wrapping_add(1);
            if spins > 10_000_000 {
                return Err(LfsError::Io);
            }
            cortex_m::asm::nop();
        } else {
            return Err(LfsError::Io);
        }
    }
}

/// The mounted preference store.
pub struct Storage {
    fs: FilesystemMut<DynDevice<'static>>,
    formatted: bool,
    /// Settings files missing (a fresh filesystem): the Oxi Backup goes
    /// over their defaults if it has them.
    missing: Parts,
    /// Settings files broken or lost in a rescue: the Oxi Backup if it has
    /// them, else defaults, written over them either way.
    damaged: Parts,
    /// What `load` had to do to get a writable filesystem, for the fault.
    repair: Repair,
}

/// What `Storage::load` had to do to the filesystem.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repair {
    /// Nothing.
    #[default]
    None,
    /// It mounted only read-only: the files that read (`kept`) were written
    /// onto a fresh filesystem, `lost` did not read (always done).
    Rescued {
        /// Files carried over.
        kept: u16,
        /// Files that did not read.
        lost: u16,
    },
    /// It did not mount at all and was formatted (AUTOFORMAT).
    Formatted,
}

impl PartitionDevice {
    /// Another handle on the region (the flash controller is installed
    /// once, by `new`).
    fn installed() -> Self {
        Self { config: LFS_CONFIG }
    }
}

/// Whether AUTOFORMAT is on: from `/oximesh.bin` if the region still reads,
/// else from the Oxi Backup's copy of it, else on (the default).
fn autoformat_enabled(region: &[u8]) -> bool {
    if let Some(file) = Filesystem::mount(region, LFS_CONFIG)
        .ok()
        .and_then(|fs| fs.read_file(oximesh_store::oxi_vault::PATH).ok())
    {
        return oximesh_store::oxi_vault::autoformat_on(Some(&file));
    }
    match read_backup_extras() {
        Ok(extras) if !extras.oxi_vault.is_empty() => {
            oximesh_store::oxi_vault::autoformat_on(Some(extras.oxi_vault))
        }
        _ => true,
    }
}

/// The settings file a path is, for the backup.
fn part_of(path: &str) -> Parts {
    Parts {
        config: path == paths::CONFIG,
        channels: path == paths::CHANNELS,
        device: path == paths::DEVICE_STATE,
    }
}

fn add(parts: &mut Parts, more: Parts) {
    parts.config |= more.config;
    parts.channels |= more.channels;
    parts.device |= more.device;
}

impl Storage {
    /// Mounts the internal filesystem, formatting a fresh v2 image when the
    /// region does not contain one.
    pub fn load(
        flash: Nvmc<'static>,
        hw_model: HardwareModel,
        erase_first: bool,
    ) -> Result<(Self, Loaded), StorageError> {
        let mut device = PartitionDevice::new(flash);
        if erase_first {
            // FSFORMAT CONFIRM: the user chose to give up the old contents.
            logln!("storage: erasing and formatting on request");
            device.erase_region()?;
            Filesystem::format_device(&mut DynDevice::new(Borrowed(&mut device)))?;
        }

        let region = PartitionDevice::mapped(PARTITION_OFFSET, PARTITION_SIZE as usize);
        let mut carried = alloc::vec::Vec::new();
        let mut missing = Parts::default();
        let mut damaged = Parts::default();
        let mut repair = Repair::None;
        // littlefs runs on DynDevice only: one compiled copy, shared with
        // the QSPI flash (Wio).
        let mounted = Filesystem::mount_device(&DynDevice::new(Borrowed(&mut device))).map(|_| ());
        let mut formatted = match mounted {
            Ok(_) => false,
            Err(error) => {
                logln!("storage: LittleFS mount failed ({error:?})");
                use oximesh_store::nrf_migration::{mount_recovery, Recovery};
                match mount_recovery(region) {
                    Recovery::Format => logln!("storage: region erased, formatting"),
                    Recovery::Migrate(source, files) => {
                        logln!(
                            "storage: found {source:?} layout with {} file(s), migrating",
                            files.len()
                        );
                        carried = files;
                    }
                    Recovery::Keep(reason) => {
                        if !autoformat_enabled(region) {
                            // Never wipe what we cannot read unless asked to:
                            // the caller runs on RAM defaults and the flash
                            // keeps every byte (FSFORMAT CONFIRM formats).
                            logln!(
                                "storage: unknown contents ({reason:?}), AUTOFORMAT OFF, left untouched"
                            );
                            return Err(StorageError::Unmountable(reason));
                        }
                        logln!("storage: unknown contents ({reason:?}), AUTOFORMAT: formatting");
                        repair = Repair::Formatted;
                        damaged = Parts::ALL;
                    }
                }
                // Blank the whole region first (7 page erases). Otherwise
                // every block littlefs takes still holds old data and costs
                // a copy-erase-rewrite of its 4 KiB page: with a full C++
                // image that outlasts the 8 s watchdog.
                device.erase_region()?;
                Filesystem::format_device(&mut DynDevice::new(Borrowed(&mut device)))?;
                true
            }
        };

        // Mounting for writing checks the whole filesystem: one broken file
        // fails it even though everything else still reads (the X1,
        // 2026-11-30: only config.proto was lost). What still reads is then
        // always rescued onto a fresh filesystem (Jenny, 2026-11-30);
        // `rescue::open_or_rescue` is the same code the host tests run on
        // the X1's real image.
        drop(device);
        use oximesh_store::rescue::{open_or_rescue, Opened, RescueError};
        let opened = open_or_rescue(
            || DynDevice::new(PartitionDevice::installed()),
            |_| PartitionDevice::installed().erase_region(),
        );
        let mut fs = match opened {
            Ok(Opened::Mounted(fs)) => fs,
            Ok(Opened::Rescued { fs, kept, lost }) => {
                for path in &lost {
                    logln!("storage: {path} does not read, lost");
                    add(&mut damaged, part_of(path));
                }
                logln!("storage: rescued {kept} file(s) onto a fresh filesystem");
                repair = Repair::Rescued {
                    kept: kept as u16,
                    lost: lost.len() as u16,
                };
                formatted = true;
                fs
            }
            Err(RescueError::Unreadable(error)) => return Err(error.into()),
            Err(RescueError::Write(error)) => return Err(error.into()),
        };
        if !carried.is_empty() {
            nrf_migration::write_files(&mut fs, &carried)?;
            logln!(
                "storage: migrated {} file(s) into the new layout",
                carried.len()
            );
        }
        let _ = fs.create_dir("/prefs");

        let mut created_defaults = false;
        for (path, part) in [
            (paths::CONFIG, part_of(paths::CONFIG)),
            (paths::CHANNELS, part_of(paths::CHANNELS)),
            (paths::DEVICE_STATE, part_of(paths::DEVICE_STATE)),
        ] {
            if matches!(fs.read_file(path), Err(LfsError::NotFound)) {
                add(&mut missing, part);
            }
        }
        let mut config = Default::default();
        let config_invalid = load_or_default(
            &mut fs,
            paths::CONFIG,
            prefs::decode_config,
            || defaults::default_config(crate::board::HAS_SCREEN),
            &mut created_defaults,
            &mut config,
        )?;
        let mut channels = Default::default();
        let channels_invalid = load_or_default(
            &mut fs,
            paths::CHANNELS,
            prefs::decode_channels,
            defaults::default_channels,
            &mut created_defaults,
            &mut channels,
        )?;
        let mut device_state = Default::default();
        let device_invalid = load_or_default(
            &mut fs,
            paths::DEVICE_STATE,
            prefs::decode_device_state,
            || defaults::default_device_state(hw_model, state::DEFAULT_NODE_NUM),
            &mut created_defaults,
            &mut device_state,
        )?;
        let mut module_config = Default::default();
        load_or_default(
            &mut fs,
            paths::MODULE_CONFIG,
            prefs::decode_module_config,
            defaults::default_module_config,
            &mut created_defaults,
            &mut module_config,
        )?;
        let mut ui_config = Default::default();
        load_or_default(
            &mut fs,
            paths::UI_CONFIG,
            prefs::decode_ui_config,
            defaults::default_ui_config,
            &mut created_defaults,
            &mut ui_config,
        )?;

        let (canned_messages, ringtone) = admin_state::load(
            fs.read_file(paths::CANNED_MESSAGES).ok().as_deref(),
            fs.read_file(paths::RINGTONE).ok().as_deref(),
            fs.read_file(admin_state::LEGACY_PATH).ok().as_deref(),
        );

        fs.sync()?;
        logln!("storage: mounted LittleFS (formatted={formatted}, defaults={created_defaults})");

        Ok((
            Self {
                fs,
                formatted,
                missing,
                damaged: {
                    add(
                        &mut damaged,
                        Parts {
                            config: config_invalid,
                            channels: channels_invalid,
                            device: device_invalid,
                        },
                    );
                    damaged
                },
                repair,
            },
            Loaded {
                config,
                config_invalid,
                channels,
                device: device_state,
                module_config,
                ui_config,
                canned_messages,
                ringtone,
            },
        ))
    }

    /// The settings files [`Self::load`] found missing or broken (or lost
    /// in a rescue): the Oxi Backup goes over them if it has them, and they
    /// are written over either way.
    pub fn broken_parts(&self) -> Parts {
        let mut parts = self.missing;
        add(&mut parts, self.damaged);
        parts
    }

    /// The settings files that were broken or lost (not merely missing).
    pub fn damaged_parts(&self) -> Parts {
        self.damaged
    }

    /// What [`Self::load`] had to do to the filesystem.
    pub fn repair(&self) -> Repair {
        self.repair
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
    pub fn save_channels(&mut self, channels: &ChannelFile) -> Result<(), StorageError> {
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

    /// Reads the Rust-only BLE bond cache.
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
            Ok(Ok(count)) => logln!("storage: {count} nodes loaded"),
            Ok(Err(_)) => logln!(
                "storage: {} is corrupt, keeping it and starting with no nodes",
                paths::NODES
            ),
            Err(LfsError::NotFound) => {
                match oximesh_store::lfs::write_message_streamed(
                    &mut self.fs,
                    paths::NODES,
                    &oximesh_node::state::LiveNodes,
                ) {
                    Ok(()) => logln!("storage: created default {}", paths::NODES),
                    Err(error) => logln!("storage: could not create {} ({error:?})", paths::NODES),
                }
            }
            Err(error) => logln!(
                "storage: cannot read {} ({error:?}), starting with no nodes",
                paths::NODES
            ),
        }
    }

    /// Writes `/prefs/nodes.proto` from the live node table, streamed: no
    /// 29 KB snapshot and no buffer the size of the file (together they were
    /// most of the Wio's 64 KB heap).
    #[inline(never)]
    pub fn save_nodes(&mut self) -> Result<(), StorageError> {
        Ok(oximesh_store::lfs::write_message_streamed(
            &mut self.fs,
            paths::NODES,
            &oximesh_node::state::LiveNodes,
        )?)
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
    pub fn files(&mut self) -> oximesh_store::lfs::LfsFiles<'_, DynDevice<'static>> {
        oximesh_store::lfs::LfsFiles {
            fs: &mut self.fs,
            nrf52: true,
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

/// Whether the stored file was unusable. The value goes straight into `out`:
/// returned by value, its copies were under the write at the first boot.
#[inline(never)]
fn load_or_default<M, D, F>(
    fs: &mut FilesystemMut<DynDevice<'static>>,
    path: &str,
    decode: D,
    default: F,
    created_defaults: &mut bool,
    out: &mut M,
) -> Result<bool, StorageError>
where
    M: Default + oximesh_proto::Codec,
    D: Fn(&[u8], &mut M) -> Result<(), prefs::PrefsDecodeError>,
    F: Fn() -> M,
{
    match fs.read_file(path) {
        Ok(bytes) => {
            *out = M::default();
            match decode(&bytes, out) {
                Ok(()) => Ok(false),
                Err(error) => {
                    logln!("storage: {path} is corrupt ({error:?}), using the backup or defaults");
                    *out = default();
                    Ok(true)
                }
            }
        }
        Err(LfsError::NotFound) => {
            *out = default();
            oximesh_store::lfs::write_message(fs, path, out)?;
            *created_defaults = true;
            logln!("storage: created default {path}");
            Ok(false)
        }
        Err(error) => {
            logln!("storage: cannot read {path} ({error:?}), using defaults");
            *out = default();
            Ok(true)
        }
    }
}

/// Serialised `/prefs` writer.
#[embassy_executor::task]
pub async fn storage_task(mut storage: Storage) {
    oximesh_node::hop_scaling::load(&mut storage.files());
    oximesh_node::jencore::load(&mut storage.files());
    #[cfg(feature = "jenwan")]
    oximesh_node::jenwan::load(&mut storage.files());
    oximesh_node::jc_companion::load(&mut storage.files());
    oximesh_node::mc_companion::load(&mut storage.files());
    state::note_storage_usage(&mut storage.files());
    loop {
        oximesh_node::breadcrumb::mark(oximesh_node::breadcrumb::Spot::StorageDone);
        let request = state::next_save().await;
        oximesh_node::breadcrumb::mark(oximesh_node::breadcrumb::Spot::StorageSave);
        let started = embassy_time::Instant::now();
        let result = match request {
            SaveRequest::Config => storage.save_config(&state::config()),
            SaveRequest::Channels => storage.save_channels(&state::channels()),
            SaveRequest::Device => storage.save_device(&state::device()),
            SaveRequest::ModuleConfig => storage.save_module_config(&state::module_config()),
            SaveRequest::UiConfig => storage.save_ui_config(&state::device_ui_config()),
            SaveRequest::AdminStrings => {
                storage.save_admin_strings(&state::canned_messages(), &state::ringtone())
            }
            SaveRequest::FactoryResetConfig => {
                let result = storage.factory_reset_config();
                if result.is_ok() {
                    state::request_reset(1);
                }
                result
            }
            SaveRequest::FactoryResetDevice => {
                let result = storage.factory_reset_device();
                if result.is_ok() {
                    state::request_reset(1);
                }
                result
            }
            SaveRequest::NodedbReset => {
                let result = storage.factory_reset_nodes();
                if result.is_ok() {
                    state::request_reset(1);
                }
                result
            }
            SaveRequest::DeleteFile => {
                let path = state::take_pending_delete_file();
                if path.is_empty() {
                    Ok(())
                } else {
                    storage.delete_file(path.as_str())
                }
            }
            SaveRequest::BackupPreferences => storage.backup_preferences(),
            SaveRequest::RestorePreferences => storage.restore_preferences(),
            SaveRequest::RemoveBackupPreferences => storage.remove_backup_preferences(),
            SaveRequest::Nodes => storage.save_nodes(),
            SaveRequest::Nexus => storage.save_nexus_vault(),
            SaveRequest::HopScaling => {
                if !oximesh_node::hop_scaling::save(&mut storage.files()) {
                    logln!("storage: HopScaling state save failed");
                }
                Ok(())
            }
            #[cfg(feature = "jenwan")]
            SaveRequest::JenWan => {
                if !oximesh_node::jenwan::save(&mut storage.files()) {
                    crate::logln!("storage: /jenwan.bin save failed");
                }
                Ok(())
            }
            SaveRequest::JenCorePolicy => {
                if !oximesh_node::jencore::save_policy(&mut storage.files()) {
                    logln!("storage: /jencore.bin save failed");
                }
                Ok(())
            }
            SaveRequest::JenCoreContacts => {
                if !oximesh_node::jc_companion::save(&mut storage.files()) {
                    logln!("storage: OxiCore contacts save failed");
                }
                Ok(())
            }
            #[cfg(feature = "oxicore-repeater-admin")]
            SaveRequest::JenCoreAdmin => {
                if !oximesh_node::jc_admin::save(&mut storage.files()) {
                    logln!("storage: remote admin passwords save failed");
                }
                Ok(())
            }
            SaveRequest::MeshCoreAppChannels => {
                if !oximesh_node::mc_companion::save(&mut storage.files()) {
                    logln!("storage: MeshCore app channels save failed");
                }
                Ok(())
            }
            SaveRequest::JenCoreIdentity => {
                oximesh_node::jencore::ensure_identity(&mut storage.files());
                Ok(())
            }
            SaveRequest::NexusFiles => {
                oximesh_node::nexus::deferred::run_file_jobs(&mut storage.files());
                Ok(())
            }
            #[cfg(feature = "xmodem")]
            SaveRequest::Xmodem => {
                state::run_xmodem(&mut storage.files());
                Ok(())
            }
            #[cfg(feature = "ble-s140")]
            SaveRequest::BleBonds => storage.save_ble_bonds(&state::ble_bonds()),
            SaveRequest::OxiBackup => write_oxi_backup(),
        };

        state::save_done();
        match &result {
            Ok(()) => {
                logln!(
                    "storage: saved {request:?} in {} ms",
                    started.elapsed().as_millis()
                );
                state::note_storage_usage(&mut storage.files());
                // Saving works again.
                oximesh_node::faults::clear(oximesh_node::faults::Subsystem::Saves);
            }
            Err(error) => {
                logln!(
                    "storage: save {request:?} failed after {} ms: {error:?}",
                    started.elapsed().as_millis()
                );
                // Never silent: the change would be lost at the next reboot.
                oximesh_node::faults::report(
                    oximesh_node::faults::Subsystem::Saves,
                    oximesh_node::faults::Health::Degraded,
                    format_args!("{request:?} not saved ({error:?})"),
                );
            }
        }
        oximesh_node::nexus::deferred::save_finished(&request, result.is_ok());
    }
}

/// One page buffer for encoding the backup, used only by the storage task.
/// Zeros, so it lives in `.bss`; `Backup::encode` fills it with 0xFF first.
static mut BACKUP_BUF: [u8; PAGE_SIZE] = [0; PAGE_SIZE];

/// Rewrites the Oxi Backup from the live settings if it changed. Out of
/// line: the ~4 KiB backup lives on this frame only, not in the task.
#[inline(never)]
fn write_oxi_backup() -> Result<(), StorageError> {
    // SAFETY: only the storage task (this function) touches the buffer.
    let page = unsafe { &mut *core::ptr::addr_of_mut!(BACKUP_BUF) };
    let previous = read_backup_settings()
        .ok()
        .map(|settings| settings.sequence);
    // Unchanged settings: the record with the same sequence matches flash.
    if let Some(sequence) = previous {
        if oximesh_node::oxi_backup::encode_state(sequence, page).is_ok()
            && mapped(BACKUP_PAGE, PAGE_SIZE) == page.as_slice()
        {
            return Ok(());
        }
    }
    let sequence = previous.map_or(1, |sequence| sequence.wrapping_add(1));
    let bytes =
        oximesh_node::oxi_backup::encode_state(sequence, page).map_err(|_| StorageError::Encode)?;
    write_backup_page(page)?;
    logln!("storage: Oxi Backup #{sequence} written ({bytes} bytes)");
    Ok(())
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
