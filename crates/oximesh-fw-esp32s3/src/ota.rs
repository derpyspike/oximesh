// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! ESP32 firmware updates, in two modes.
//!
//! - **Meshtastic (loader)**: as C++. The admin OTA request writes the Wi-Fi
//!   credentials, method and image hash into the NVS namespace
//!   `MeshtasticOTA`, makes the OTA loader in `app1` boot next and reboots.
//!   The loader takes the upload and writes it into `app0`.
//! - **A/B**: this firmware takes the upload itself (same TCP 3232 protocol as
//!   the loader, so `meshtastic --ota-update` works unchanged), writes it into
//!   the other app slot and boots it. The previous firmware stays in its slot
//!   for `ROLLBACK`, and the bootloader rolls back on its own if the new one
//!   never confirms itself (see [`confirm_boot`]).
//!
//! The mode is A/B when the user chose it (`OTAMODE AB`, kept in NVS) or when
//! `app1` holds no loader. Uploading the loader in A/B mode puts it into
//! `app1` and switches back to the loader mode.

use core::cell::Cell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use critical_section::Mutex;
use embedded_storage::nor_flash::{
    ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use esp_bootloader_esp_idf::ota::{Ota, OtaImageState};
use esp_bootloader_esp_idf::partitions::{
    self, AppPartitionSubType, DataPartitionSubType, PartitionType,
};
use oximesh_node::state::{AppDescriptor, AppSlot, OtaHooks, OtaMode, OtaStart, OtaStatus};

use crate::state;

const NVS_OFFSET: usize = 0x9000;
const NVS_SIZE: usize = 0x5000;
/// Namespace the C++ firmware and the loader share.
const OTA_NS: &str = "MeshtasticOTA";
/// Our own namespace; `ota_ab` = 1 when the user chose A/B.
const OXIMESH_NS: &str = "oximesh";
const AB_KEY: &str = "ota_ab";
const SECTOR: u32 = 4096;

/// The platform hooks for `oximesh_node::state::set_ota_hooks`.
pub const HOOKS: OtaHooks = OtaHooks {
    start,
    status,
    set_mode,
    rollback,
    confirm_boot,
};

/// Flash capacity measured by the boot-time storage instance.
static FLASH_CAPACITY: AtomicUsize = AtomicUsize::new(0);
/// Set once LittleFS mounted; part of the health check.
pub static STORAGE_MOUNTED: AtomicBool = AtomicBool::new(false);
/// Hash of the image an A/B upload must have (C++ keeps it in NVS for the
/// loader; we keep it in RAM, since we take the upload ourselves).
static EXPECTED_HASH: Mutex<Cell<Option<[u8; 32]>>> = Mutex::new(Cell::new(None));

/// Records the flash capacity measured at boot.
pub fn set_flash_capacity(capacity: usize) {
    FLASH_CAPACITY.store(capacity, Ordering::Relaxed);
}

/// A handle on the flash (the peripheral is shared: every operation runs in
/// esp-storage's own critical section).
pub(crate) fn flash() -> esp_storage::FlashStorage<'static> {
    let capacity = match FLASH_CAPACITY.load(Ordering::Relaxed) {
        0 => 8 * 1024 * 1024,
        capacity => capacity,
    };
    // SAFETY: the flash peripheral is shared on purpose: esp-storage runs every
    // operation in its own critical section with the other core parked.
    unsafe {
        esp_storage::FlashStorage::new_with_capacity(esp_hal::peripherals::FLASH::steal(), capacity)
    }
    .multicore_auto_park()
}

fn log(text: &str) {
    esp_println::println!("{text}");
    state::queue_log(text);
}

/// Where the app slots are, and which one runs.
#[derive(Clone, Copy)]
struct Layout {
    app0: (u32, u32),
    app1: (u32, u32),
    booted_app1: bool,
}

impl Layout {
    fn read() -> Option<Self> {
        let mut table = [0u8; partitions::PARTITION_TABLE_MAX_LEN];
        let mut flash = flash();
        let table = partitions::read_partition_table(&mut flash, &mut table).ok()?;
        let find = |kind| table.find_partition(kind).ok().flatten();
        let app0 = find(PartitionType::App(AppPartitionSubType::Ota0))?;
        let app1 = find(PartitionType::App(AppPartitionSubType::Ota1))?;
        let booted = table.booted_partition().ok().flatten();
        Some(Self {
            app0: (app0.offset(), app0.len()),
            app1: (app1.offset(), app1.len()),
            booted_app1: booted.is_some_and(|entry| entry.offset() == app1.offset()),
        })
    }

    /// The slot an A/B update writes: the one not running.
    fn other(&self) -> (AppPartitionSubType, u32, u32) {
        if self.booted_app1 {
            (AppPartitionSubType::Ota0, self.app0.0, self.app0.1)
        } else {
            (AppPartitionSubType::Ota1, self.app1.0, self.app1.1)
        }
    }

    fn slot(&self, (address, size): (u32, u32), booted: bool) -> AppSlot {
        AppSlot {
            address,
            size,
            booted,
            app: descriptor(address),
        }
    }
}

/// Reads the `esp_app_desc_t` of the image at `address`.
fn descriptor(address: u32) -> Option<AppDescriptor> {
    let mut image = [0u8; 0xd0];
    flash().read_nor(address, &mut image).ok()?;
    let magic = u32::from_le_bytes(image[0x20..0x24].try_into().ok()?);
    if image[0] != 0xe9 || magic != 0xabcd_5432 {
        return None;
    }
    let text = |range: core::ops::Range<usize>| {
        let field = &image[range];
        let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        core::str::from_utf8(&field[..end]).unwrap_or("")
    };
    let mut app = AppDescriptor::default();
    let _ = app.version.push_str(text(0x30..0x50));
    let _ = app.project.push_str(text(0x50..0x70));
    let _ = app.time.push_str(text(0x70..0x80));
    let _ = app.idf.push_str(text(0x90..0xb0));
    app.elf_sha256.copy_from_slice(&image[0xb0..0xd0]);
    Some(app)
}

fn status() -> OtaStatus {
    let Some(layout) = Layout::read() else {
        return OtaStatus {
            mode: OtaMode::AB,
            app0: AppSlot::default(),
            app1: AppSlot::default(),
        };
    };
    let app1 = layout.slot(layout.app1, layout.booted_app1);
    let loader_in_app1 = app1.app.as_ref().is_some_and(AppDescriptor::is_ota_loader);
    OtaStatus {
        mode: if ab_chosen() || !loader_in_app1 {
            OtaMode::AB
        } else {
            OtaMode::Loader
        },
        app0: layout.slot(layout.app0, !layout.booted_app1),
        app1,
    }
}

fn nvs() -> Option<esp_nvs::Nvs<NvsFlash>> {
    esp_nvs::Nvs::new(NVS_OFFSET, NVS_SIZE, NvsFlash(flash())).ok()
}

fn ab_chosen() -> bool {
    let Some(mut nvs) = nvs() else {
        return false;
    };
    nvs.get::<u8>(
        &esp_nvs::Key::from_str(OXIMESH_NS),
        &esp_nvs::Key::from_str(AB_KEY),
    )
    .is_ok_and(|value| value == 1)
}

fn choose_ab(on: bool) -> Result<(), &'static str> {
    let mut nvs = nvs().ok_or("NVS unavailable")?;
    nvs.set(
        &esp_nvs::Key::from_str(OXIMESH_NS),
        &esp_nvs::Key::from_str(AB_KEY),
        u8::from(on),
    )
    .map_err(|_| "NVS write failed")
}

fn set_mode(mode: OtaMode) -> Result<(), &'static str> {
    if mode == OtaMode::Loader {
        let status = status();
        if !status
            .app1
            .app
            .as_ref()
            .is_some_and(AppDescriptor::is_ota_loader)
        {
            return Err("No OTA loader in app1; upload it in A/B mode first");
        }
        if status.app1.booted {
            return Err("Running from app1; the loader needs it, ROLLBACK first");
        }
    }
    choose_ab(mode == OtaMode::AB)
}

/// Admin OTA request. `method` is the Meshtastic `OTAMode`: 1 BLE, 2 Wi-Fi.
fn start(hash: &[u8; 32], method: u8) -> OtaStart {
    if status().mode == OtaMode::Loader {
        return start_loader(hash, method);
    }
    if !cfg!(feature = "wifi") || method != 2 {
        log("ota: A/B mode takes Wi-Fi uploads only");
        return OtaStart::Refused("OTA Loader does not support BLE");
    }
    critical_section::with(|cs| EXPECTED_HASH.borrow(cs).set(Some(*hash)));
    log("ota: A/B upload armed on TCP 3232");
    OtaStart::Listen
}

/// The C++ path: NVS record for the loader, then `app1` boots next.
fn start_loader(hash: &[u8; 32], method: u8) -> OtaStart {
    if Layout::read().is_some_and(|layout| layout.booted_app1) {
        log("ota: running from app1, the loader cannot run");
        return OtaStart::Refused(state::OTA_LOADER_INVALID);
    }
    let network = state::config().network().cloned().unwrap_or_default();
    let Some(mut nvs) = nvs() else {
        log("ota: NVS init failed");
        return OtaStart::Refused(state::OTA_SWITCH_FAILED);
    };
    let namespace = esp_nvs::Key::from_str(OTA_NS);
    let key = esp_nvs::Key::from_str;
    let written = nvs.set(&namespace, &key("method"), method).is_ok()
        && nvs
            .set(&namespace, &key("ota_hash"), hash.as_slice())
            .is_ok()
        && nvs
            .set(&namespace, &key("ssid"), network.wifi_ssid.as_str())
            .is_ok()
        && nvs
            .set(&namespace, &key("psk"), network.wifi_psk.as_str())
            .is_ok()
        && nvs.set(&namespace, &key("updated"), false).is_ok();
    if !written {
        log("ota: NVS write failed");
        return OtaStart::Refused(state::OTA_SWITCH_FAILED);
    }
    if boot_next(AppPartitionSubType::Ota1, OtaImageState::New).is_none() {
        log("ota: activate app1 failed");
        return OtaStart::Refused(state::OTA_SWITCH_FAILED);
    }
    OtaStart::Reboot
}

/// Slot access for `oximesh_node::ota_update`.
#[cfg(feature = "radio-ota")]
pub const SLOT_HOOKS: oximesh_node::ota_update::SlotHooks = oximesh_node::ota_update::SlotHooks {
    capacity: |which| slot_span(which).map_or(0, |(_, len)| len),
    read: |which, offset, out| {
        slot_span(which).is_some_and(|(address, len)| {
            offset as usize + out.len() <= len as usize
                && flash().read(address + offset, out).is_ok()
        })
    },
    erase_block: |offset| {
        slot_span(oximesh_node::ota_update::Which::Other).is_some_and(|(address, len)| {
            let at = address + offset;
            offset % SECTOR == 0 && offset + SECTOR <= len && flash().erase(at, at + SECTOR).is_ok()
        })
    },
    write: |offset, bytes| {
        // The flash takes whole 4-byte words; the fill is erased flash.
        let mut words = [0xFFu8; 200];
        let padded = bytes.len().next_multiple_of(4);
        let Some(room) = words.get_mut(..padded) else {
            return false;
        };
        room[..bytes.len()].copy_from_slice(bytes);
        slot_span(oximesh_node::ota_update::Which::Other).is_some_and(|(address, len)| {
            offset % 4 == 0
                && offset as usize + padded <= len as usize
                && flash()
                    .write_nor(address + offset, &words[..padded])
                    .is_ok()
        })
    },
    ab_mode: || status().mode == OtaMode::AB,
    boot_other: || {
        Layout::read()
            .is_some_and(|layout| boot_next(layout.other().0, OtaImageState::New).is_some())
    },
};

/// Address and size of an app slot. The partition table is read once.
#[cfg(feature = "radio-ota")]
fn slot_span(which: oximesh_node::ota_update::Which) -> Option<(u32, u32)> {
    static LAYOUT: Mutex<Cell<Option<Layout>>> = Mutex::new(Cell::new(None));
    let layout = match critical_section::with(|cs| LAYOUT.borrow(cs).get()) {
        Some(layout) => layout,
        None => {
            let layout = Layout::read()?;
            critical_section::with(|cs| LAYOUT.borrow(cs).set(Some(layout)));
            layout
        }
    };
    let (_, address, len) = layout.other();
    let other = (address, len);
    let running = if other == layout.app0 {
        layout.app1
    } else {
        layout.app0
    };
    Some(match which {
        oximesh_node::ota_update::Which::Running => running,
        oximesh_node::ota_update::Which::Other => other,
    })
}

/// Makes `slot` boot next with `state`, as IDF `esp_ota_set_boot_partition`
/// does ("new" on a rollback-enabled bootloader). Setting the state matters:
/// a reused `otadata` entry may still say "aborted" from an earlier image.
fn boot_next(slot: AppPartitionSubType, image_state: OtaImageState) -> Option<()> {
    with_otadata(|ota| {
        ota.set_current_app_partition(slot)?;
        ota.set_current_ota_state(image_state)
    })
}

fn rollback() -> Result<(), &'static str> {
    let layout = Layout::read().ok_or("Partition table unreadable")?;
    let (slot, address, _) = layout.other();
    match descriptor(address) {
        None => Err("The other slot holds no firmware"),
        Some(app) if app.is_ota_loader() => Err("The other slot holds the OTA loader"),
        // The user picked a firmware that already ran here.
        Some(_) => boot_next(slot, OtaImageState::Valid).ok_or("otadata write failed"),
    }
}

/// Health check passed (the radio loop ran for a minute): tell a
/// rollback-enabled bootloader to keep this firmware, as the Arduino core
/// does for C++ at boot.
fn confirm_boot() {
    if !STORAGE_MOUNTED.load(Ordering::Relaxed) {
        log("ota: storage not mounted, firmware not confirmed");
        return;
    }
    let Some(layout) = Layout::read() else {
        return;
    };
    let running = if layout.booted_app1 {
        AppPartitionSubType::Ota1
    } else {
        AppPartitionSubType::Ota0
    };
    let confirmed = with_otadata(|ota| {
        if ota.current_app_partition()? != running {
            return Ok(false);
        }
        match ota.current_ota_state()? {
            OtaImageState::New | OtaImageState::PendingVerify => {
                ota.set_current_ota_state(OtaImageState::Valid)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    });
    if confirmed == Some(true) {
        log("ota: firmware confirmed, no rollback");
    }
}

/// Runs `f` on the `otadata` partition. `None` when it fails.
fn with_otadata<R>(f: impl FnOnce(&mut Ota<'_, '_>) -> Result<R, partitions::Error>) -> Option<R> {
    let mut table = [0u8; partitions::PARTITION_TABLE_MAX_LEN];
    let mut flash = flash();
    let table = partitions::read_partition_table(&mut flash, &mut table).ok()?;
    let otadata = table
        .find_partition(PartitionType::Data(DataPartitionSubType::Ota))
        .ok()??;
    let mut ota = Ota::new(otadata.as_flash_region(&mut flash), 2).ok()?;
    f(&mut ota).ok()
}

/// What a finished A/B upload did.
#[cfg(feature = "wifi")]
pub enum Finished {
    /// A firmware: it boots after the reset the caller schedules.
    Switched,
    /// The OTA loader, stored in `app1`; the mode is back to the loader.
    LoaderStored,
}

/// One A/B upload in progress, streamed into the other app slot one flash
/// sector at a time. Error strings are the loader's protocol replies.
#[cfg(feature = "wifi")]
pub struct Upload {
    slot: AppPartitionSubType,
    address: u32,
    size: u32,
    received: u32,
    written: u32,
    expected: [u8; 32],
    hasher: sha2::Sha256,
    sector: alloc::vec::Vec<u8>,
}

#[cfg(feature = "wifi")]
impl Upload {
    /// Handles `OTA <size> <sha256 hex>`.
    pub fn begin(args: &str) -> Result<Self, &'static str> {
        use sha2::Digest as _;

        let mut parts = args.split_ascii_whitespace();
        let size: u32 = parts
            .next()
            .and_then(|size| size.parse().ok())
            .ok_or("ERR Invalid Format")?;
        let hash = parse_hash(parts.next().unwrap_or("")).ok_or("ERR Invalid Format")?;
        let expected = critical_section::with(|cs| EXPECTED_HASH.borrow(cs).get())
            .ok_or("ERR No Hash (NVS hash missing)")?;
        if hash != expected {
            return Err("ERR Hash Rejected (NVS Mismatch)");
        }
        let layout = Layout::read().ok_or("ERR No Partition")?;
        let (slot, address, capacity) = layout.other();
        if size == 0 || size > capacity {
            return Err("ERR Size Mismatch");
        }
        Ok(Self {
            slot,
            address,
            size,
            received: 0,
            written: 0,
            expected,
            hasher: sha2::Sha256::new(),
            sector: alloc::vec::Vec::with_capacity(SECTOR as usize),
        })
    }

    /// Bytes still expected.
    pub fn remaining(&self) -> usize {
        (self.size - self.received) as usize
    }

    /// Takes the next bytes of the image.
    pub fn push(&mut self, mut data: &[u8]) -> Result<(), &'static str> {
        use sha2::Digest as _;

        if data.len() > self.remaining() {
            return Err("ERR Size Mismatch");
        }
        self.hasher.update(data);
        self.received += data.len() as u32;
        while !data.is_empty() {
            let take = data.len().min(SECTOR as usize - self.sector.len());
            self.sector.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.sector.len() == SECTOR as usize {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), &'static str> {
        // Pad the last sector to the 4-byte write size.
        while self.sector.len() % 4 != 0 {
            self.sector.push(0xff);
        }
        let at = self.address + self.written;
        let mut flash = flash();
        flash
            .erase(at, at + SECTOR)
            .map_err(|_| "ERR Flash Write")?;
        crate::storage::write_through_internal(&mut flash, at, &self.sector)
            .map_err(|_| "ERR Flash Write")?;
        self.written += SECTOR;
        self.sector.clear();
        Ok(())
    }

    /// Checks the hash and makes the new image boot next. A bad image has its
    /// first sector erased so it can never boot, as the loader does.
    pub fn finish(mut self) -> Result<Finished, &'static str> {
        use sha2::Digest as _;

        if !self.sector.is_empty() {
            self.flush()?;
        }
        let hash: [u8; 32] = self.hasher.clone().finalize().into();
        let result = if hash != self.expected {
            Err("ERR Hash Mismatch")
        } else {
            match descriptor(self.address) {
                None => Err("ERR Not an app image"),
                Some(app) if app.is_ota_loader() => {
                    if self.slot == AppPartitionSubType::Ota1 {
                        choose_ab(false)
                            .map(|()| Finished::LoaderStored)
                            .map_err(|_| "ERR Set Boot")
                    } else {
                        Err("ERR The loader needs app1")
                    }
                }
                Some(_) => boot_next(self.slot, OtaImageState::New)
                    .map(|()| Finished::Switched)
                    .ok_or("ERR Set Boot"),
            }
        };
        if result.is_err() {
            let _ = flash().erase(self.address, self.address + SECTOR);
        } else {
            critical_section::with(|cs| EXPECTED_HASH.borrow(cs).set(None));
        }
        result
    }
}

#[cfg(feature = "wifi")]
fn parse_hash(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let mut hash = [0u8; 32];
    for (byte, pair) in hash.iter_mut().zip(hex.chunks(2)) {
        let pair = core::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(hash)
}

/// The `VERSION` reply: `OK <hw> <fw> <reboots> v<version>`.
#[cfg(feature = "wifi")]
pub fn version_line(out: &mut heapless::String<96>) {
    let _ = write!(
        out,
        "OK 0 {} 0 v{}",
        oximesh_node::FIRMWARE_VERSION,
        env!("CARGO_PKG_VERSION")
    );
}

/// `esp_storage::FlashStorage` wrapper implementing the CRC trait esp-nvs needs.
pub struct NvsFlash(esp_storage::FlashStorage<'static>);

#[derive(Debug)]
/// Flash error forwarded to the embedded-storage NOR trait.
pub struct NvsError(esp_storage::FlashStorageError);

impl NorFlashError for NvsError {
    fn kind(&self) -> NorFlashErrorKind {
        self.0.kind()
    }
}

impl ErrorType for NvsFlash {
    type Error = NvsError;
}

impl ReadNorFlash for NvsFlash {
    const READ_SIZE: usize = esp_storage::FlashStorage::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        self.0.read_nor(offset, bytes).map_err(NvsError)
    }

    fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl NorFlash for NvsFlash {
    const WRITE_SIZE: usize = esp_storage::FlashStorage::WRITE_SIZE;
    const ERASE_SIZE: usize = esp_storage::FlashStorage::ERASE_SIZE;

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        self.0.write_nor(offset, bytes).map_err(NvsError)
    }

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        self.0.erase(from, to).map_err(NvsError)
    }
}

impl esp_nvs::platform::Crc for NvsFlash {
    fn crc32(init: u32, data: &[u8]) -> u32 {
        esp_hal::rom::crc::crc32_le(init, data)
    }
}
