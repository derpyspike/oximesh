// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Oxi Backup on ESP32-S3 (format: `oximesh_store::oxi_backup`).
//!
//! The record lives in the first 4 KiB sector of the `coredump` partition
//! (Jenny, 2026-12-01). Both C++ layouts our boards use reserve it
//! (`default_8MB.csv` at 0x7F0000, `default_16MB.csv` at 0xFF0000) and
//! nothing writes it: C++ builds with `CONFIG_ESP_COREDUMP_ENABLE=n`
//! (`variants/esp32/esp32-common.ini`) and esp-hal has no coredump. It is
//! outside `spiffs`, so a broken or reformatted filesystem does not take
//! the backup with it. A sector is the flash's erase unit: one `OXIBACKUP
//! NOW` is one erase and one write, nothing else in it is rewritten.
//!
//! Written only on `OXIBACKUP NOW`, never automatically; restored at boot
//! in the same cases as on nRF (see `boot_storage` in the firmware).

use core::sync::atomic::{AtomicU32, Ordering};

use oximesh_store::oxi_backup::{Backup, BackupError, Settings, PAGE_LEN};

/// ESP-IDF's data subtype for `coredump`.
const COREDUMP: u8 = 0x03;

/// Where the record is; 0 until [`locate`] finds the partition.
static SECTOR: AtomicU32 = AtomicU32::new(0);

/// Finds the `coredump` partition. False when the table has none (or it is
/// smaller than a sector): the board then keeps no backup and `OXIBACKUP`
/// answers that, as before.
pub fn locate() -> bool {
    match crate::storage::data_partition(&mut crate::ota::flash(), COREDUMP) {
        Some((offset, size)) if size as usize >= PAGE_LEN && offset != 0 => {
            SECTOR.store(offset, Ordering::Relaxed);
            crate::logln!("backup: Oxi Backup in coredump at 0x{offset:X}");
            true
        }
        _ => {
            crate::logln!("backup: no coredump partition, no Oxi Backup");
            false
        }
    }
}

fn sector() -> Option<u32> {
    match SECTOR.load(Ordering::Relaxed) {
        0 => None,
        offset => Some(offset),
    }
}

/// `OXIBACKUP`'s summary of the record in flash, or why there is none. The
/// page is read into a short-lived heap buffer.
#[inline(never)]
pub fn status() -> Result<oximesh_node::oxi_backup::Status, BackupError> {
    oximesh_node::oxi_backup::Status::of_page(&read_page()?)
}

/// Only the record's settings ([`Settings::decode`]): for a restore at
/// boot and the sequence, without the bonds and vaults on the stack.
#[inline(never)]
pub fn read_settings() -> Result<Settings, BackupError> {
    Settings::decode(&read_page()?)
}

/// Puts the record's vaults and BLE bonds into the state
/// ([`Backup::decode_extras`]: borrowed from the page, no `Backup` on the
/// stack). After `state::init`.
#[inline(never)]
pub fn apply_extras() {
    if let Ok(page) = read_page() {
        if let Ok(extras) = Backup::decode_extras(&page) {
            oximesh_node::oxi_backup::apply_extras(extras);
        }
    }
}

fn read_page() -> Result<alloc::vec::Vec<u8>, BackupError> {
    let offset = sector().ok_or(BackupError::NoBackup)?;
    let mut page = alloc::vec![0u8; PAGE_LEN];
    if let Err(error) = crate::ota::flash().read(offset, &mut page) {
        crate::logln!("backup: flash read failed ({error:?})");
        return Err(BackupError::NoBackup);
    }
    Ok(page)
}

/// Whether the sector holds exactly `page`, compared a chunk at a time.
fn holds(offset: u32, page: &[u8]) -> Result<bool, esp_storage::FlashStorageError> {
    let mut flash = crate::ota::flash();
    let mut chunk = [0u8; 256];
    for (index, expected) in page.chunks(chunk.len()).enumerate() {
        flash.read(offset + (index * chunk.len()) as u32, &mut chunk)?;
        if chunk[..expected.len()] != *expected {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Why the record was not written.
#[derive(Debug)]
pub enum WriteError {
    /// The board has no `coredump` partition.
    NoSector,
    /// The live settings did not encode.
    Encode,
    /// The flash refused, or read back different.
    Flash,
}

/// Rewrites the record from the live settings if they changed (the storage
/// task's `SaveRequest::OxiBackup`). Out of line: what the record is
/// encoded from lives on this frame only.
#[inline(never)]
pub fn write_from_state() -> Result<(), WriteError> {
    let offset = sector().ok_or(WriteError::NoSector)?;
    let mut buffer = alloc::vec![0u8; PAGE_LEN];
    let page: &mut [u8; PAGE_LEN] = buffer
        .as_mut_slice()
        .try_into()
        .map_err(|_| WriteError::Encode)?;
    let previous = read_settings().ok().map(|settings| settings.sequence);
    // Unchanged settings: the record with the same sequence matches flash.
    if let Some(sequence) = previous {
        if oximesh_node::oxi_backup::encode_state(sequence, page).is_ok()
            && holds(offset, page.as_slice()).unwrap_or(false)
        {
            crate::logln!("storage: Oxi Backup #{sequence} unchanged");
            return Ok(());
        }
    }
    let sequence = previous.map_or(1, |sequence| sequence.wrapping_add(1));
    let bytes =
        oximesh_node::oxi_backup::encode_state(sequence, page).map_err(|_| WriteError::Encode)?;
    let mut flash = crate::ota::flash();
    flash
        .erase(offset, offset + PAGE_LEN as u32)
        .map_err(|_| WriteError::Flash)?;
    crate::storage::write_through_internal(&mut flash, offset, page.as_slice())
        .map_err(|_| WriteError::Flash)?;
    if !holds(offset, page.as_slice()).unwrap_or(false) {
        return Err(WriteError::Flash);
    }
    crate::logln!("storage: Oxi Backup #{sequence} written ({bytes} bytes)");
    Ok(())
}

/// Marks the restore request (RTC RAM holds garbage after power-on).
const RESTORE_MAGIC: u32 = 0x5253_544F;

#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut RESTORE_REQUEST: u32 = 0;

/// `OXIBACKUP RESTORE CONFIRM`: the next boot puts the whole backup back.
pub fn restore_on_next_boot() {
    // SAFETY: a plain u32, written here and read once at boot.
    unsafe { core::ptr::write_volatile(&raw mut RESTORE_REQUEST, RESTORE_MAGIC) };
    crate::state::request_reset(1);
}

/// Whether the previous boot asked for a restore; clears the request.
pub fn take_restore_request() -> bool {
    // SAFETY: see `restore_on_next_boot`.
    let requested =
        unsafe { core::ptr::read_volatile(&raw const RESTORE_REQUEST) } == RESTORE_MAGIC;
    unsafe { core::ptr::write_volatile(&raw mut RESTORE_REQUEST, 0) };
    requested
}

/// The hooks `OXIBACKUP` uses, installed when [`locate`] finds the sector.
pub static HOOKS: oximesh_node::oxi_backup::Hooks = oximesh_node::oxi_backup::Hooks {
    status,
    write_now: || crate::state::request_save(crate::state::SaveRequest::OxiBackup),
    restore_on_boot: restore_on_next_boot,
};
