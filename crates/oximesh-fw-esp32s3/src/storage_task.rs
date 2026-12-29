// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Serialised `/prefs` writer.

use crate::state::{self, SaveRequest};
use crate::storage::{Storage, StorageError};

/// Owns the mounted filesystem and applies save requests from the phone/admin
/// path. Flash operations are blocking; keeping them in one task keeps the
/// radio and UI from touching the flash concurrently.
#[embassy_executor::task]
pub async fn run(mut storage: Storage) {
    oximesh_node::hop_scaling::load(&mut storage.files());
    #[cfg(feature = "module-waypoint")]
    oximesh_node::waypoints::load(&mut storage.files());
    #[cfg(feature = "module-message-history")]
    oximesh_node::message_history::load(&mut storage.files());
    oximesh_node::jencore::load(&mut storage.files());
    #[cfg(feature = "jenwan")]
    oximesh_node::jenwan::load(&mut storage.files());
    oximesh_node::jc_companion::load(&mut storage.files());
    oximesh_node::mc_companion::load(&mut storage.files());
    state::note_storage_usage(&mut storage.files());
    loop {
        let request = state::next_save().await;
        // The update engine gives its heap back for the save.
        #[cfg(feature = "radio-ota")]
        oximesh_node::ota_update::make_room().await;
        // A save that cannot get its memory panics inside LittleFS and
        // reboots the node: wait for room, else report and skip it.
        if !wait_for_heap_room().await {
            state::save_done();
            crate::logln!("storage: save {request:?} skipped, heap too low");
            oximesh_node::faults::report(
                oximesh_node::faults::Subsystem::Saves,
                oximesh_node::faults::Health::Degraded,
                format_args!("{request:?} not saved (heap too low)"),
            );
            oximesh_node::nexus::deferred::save_finished(&request, false);
            continue;
        }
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
                    crate::logln!("storage: HopScaling state save failed");
                }
                Ok(())
            }
            #[cfg(feature = "module-waypoint")]
            SaveRequest::Waypoints => {
                if !oximesh_node::waypoints::save(&mut storage.files()) {
                    crate::logln!("storage: waypoints save failed");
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
            #[cfg(feature = "module-message-history")]
            SaveRequest::Messages => {
                if !oximesh_node::message_history::save(&mut storage.files()) {
                    crate::logln!("storage: messages save failed");
                }
                Ok(())
            }
            SaveRequest::JenCorePolicy => {
                if !oximesh_node::jencore::save_policy(&mut storage.files()) {
                    crate::logln!("storage: /jencore.bin save failed");
                }
                Ok(())
            }
            SaveRequest::JenCoreContacts => {
                if !oximesh_node::jc_companion::save(&mut storage.files()) {
                    crate::logln!("storage: OxiCore contacts save failed");
                }
                Ok(())
            }
            #[cfg(feature = "oxicore-repeater-admin")]
            SaveRequest::JenCoreAdmin => {
                if !oximesh_node::jc_admin::save(&mut storage.files()) {
                    crate::logln!("storage: remote admin passwords save failed");
                }
                Ok(())
            }
            #[cfg(feature = "oxicore-room-server")]
            SaveRequest::OxiCoreRoom => {
                if !oximesh_node::jc_room::save_settings(&mut storage.files()) {
                    crate::logln!("storage: room settings save failed");
                }
                Ok(())
            }
            #[cfg(feature = "oxicore-room-server")]
            SaveRequest::OxiCoreRoomData => {
                if !oximesh_node::jc_room::save_data(&mut storage.files()) {
                    crate::logln!("storage: room members and posts save failed");
                }
                Ok(())
            }
            SaveRequest::MeshCoreAppChannels => {
                if !oximesh_node::mc_companion::save(&mut storage.files()) {
                    crate::logln!("storage: MeshCore app channels save failed");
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
            #[cfg(feature = "ble")]
            SaveRequest::BleBonds => storage.save_ble_bonds(&state::ble_bonds()),
            SaveRequest::OxiBackup => {
                crate::oxi_backup::write_from_state().map_err(StorageError::Backup)
            }
        };

        state::save_done();
        match &result {
            Ok(()) => {
                crate::logln!("storage: saved {request:?}");
                state::note_storage_usage(&mut storage.files());
                // Saving works again.
                oximesh_node::faults::clear(oximesh_node::faults::Subsystem::Saves);
            }
            Err(error) => {
                crate::logln!("storage: save {request:?} failed: {error:?}");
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

/// The big part of a LittleFS save's memory: four 4 KiB block buffers at
/// once (measured on a V3 image, 2026-12-03: up to 28 KiB in all, made of
/// such blocks and small ones).
const SAVE_BLOCKS: usize = 4;
const SAVE_BLOCK_LEN: usize = 4096;

/// Whether the heap can give a save its block buffers now: they are taken
/// with `try_reserve` (which fails instead of panicking) and freed again.
fn heap_has_room() -> bool {
    let mut blocks: heapless::Vec<alloc::vec::Vec<u8>, SAVE_BLOCKS> = heapless::Vec::new();
    for _ in 0..SAVE_BLOCKS {
        let mut block = alloc::vec::Vec::new();
        if block.try_reserve_exact(SAVE_BLOCK_LEN).is_err() {
            return false;
        }
        let _ = blocks.push(block);
    }
    true
}

/// Waits up to a minute for [`heap_has_room`] (memory comes back as
/// sessions and packets finish).
async fn wait_for_heap_room() -> bool {
    for attempt in 0..7 {
        if heap_has_room() {
            return true;
        }
        if attempt == 0 {
            crate::logln!("storage: heap too low for a save, waiting");
        }
        embassy_time::Timer::after(embassy_time::Duration::from_secs(10)).await;
    }
    false
}
