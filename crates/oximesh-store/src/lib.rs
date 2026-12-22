// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Storage abstraction for device state.
//!
//! The firmware has to do two jobs that look similar but are not:
//!
//! 1. keep its own state in a predictable, power-fail-safe way;
//! 2. read and write the files the C++ firmware already left behind.
//!
//! [`FileStore`] is the small interface both jobs use. Concrete backends live
//! in the firmware crates: littlefs v2 on ESP32-S3 and a compatible reader for
//! the nRF52840's legacy littlefs v1.
//!
//! Path constants live in [`paths`] so the compatibility layer and the tests
//! cannot drift from the C++ names.

#![forbid(unsafe_code)]
#![no_std]

extern crate alloc;

pub mod ext_storage;
pub mod lfs;
pub mod lfs_v1;
pub mod nexus_vault;
pub mod nrf_migration;
pub mod oxi_backup;
pub mod oxi_vault;
pub mod prefs;
pub mod rescue;

/// Maximum path length supported by the firmware's file APIs.
///
/// The longest current path is `/prefs/event-channels.proto` (28 bytes). A
/// small fixed limit keeps stacks predictable and catches accidental path
/// construction before it reaches the filesystem.
pub const MAX_PATH_LEN: usize = 48;

/// Paths used by the C++ firmware and therefore by migration.
///
/// These are the stable names. Do not add a Rust-only name here; put new
/// firmware state under a new module instead.
pub mod paths {
    /// `LocalConfig`: device, display, LoRa, position, power, network,
    /// Bluetooth and security configuration.
    pub const CONFIG: &str = "/prefs/config.proto";

    /// `ChannelFile`: the eight channel slots.
    pub const CHANNELS: &str = "/prefs/channels.proto";

    /// `LocalModuleConfig`: module settings.
    pub const MODULE_CONFIG: &str = "/prefs/module.proto";

    /// `DeviceState`: owner identity, node number and device-level state.
    pub const DEVICE_STATE: &str = "/prefs/device.proto";

    /// `NodeDatabase`: the peer table.
    pub const NODES: &str = "/prefs/nodes.proto";

    /// `DeviceUIConfig`: display and menu state.
    pub const UI_CONFIG: &str = "/prefs/uiconfig.proto";

    /// `CannedMessageModuleConfig`: the canned message texts.
    pub const CANNED_MESSAGES: &str = "/prefs/cannedConf.proto";

    /// `RTTTLConfig`: the external-notification ringtone.
    pub const RINGTONE: &str = "/prefs/ringtone.proto";

    /// Nexus vault image.
    pub const NEXUS_VAULT: &str = "/nexus.bin";

    /// JenCore vault image.
    pub const JENCORE_VAULT: &str = "/jencore.bin";

    /// JenWAN keys and session state.
    pub const JENWAN_VAULT: &str = "/jenwan.bin";

    /// Directory holding the configuration files.
    pub const PREFS_DIR: &str = "/prefs";
}

/// A small file interface with an atomic write operation.
///
/// Implementations may be blocking: flash erase and program are slow, and the
/// firmware runs storage work in its own task or on an explicit flush path.
/// A blocking trait keeps the first implementation simple and makes the
/// power-fail behaviour of a write explicit.
pub trait FileStore {
    /// Backend-specific error type.
    type Error;

    /// Reads a whole file into `out` and returns its length.
    ///
    /// Returns an error if the file is missing or larger than `out`. The
    /// caller must provide a buffer sized for the expected file; migration
    /// code does this deliberately so a corrupt length cannot exhaust RAM.
    fn read(&mut self, path: &str, out: &mut [u8]) -> Result<usize, Self::Error>;

    /// Writes `data` to `path` atomically.
    ///
    /// Implementations should write a temporary file, flush it, rename it over
    /// the destination and verify the result. A power cut must leave either
    /// the old file or the new file, never a half-written file.
    fn write_atomic(&mut self, path: &str, data: &[u8]) -> Result<(), Self::Error>;

    /// Returns whether `path` exists.
    fn exists(&mut self, path: &str) -> Result<bool, Self::Error>;

    /// Removes `path`.
    ///
    /// Migration never calls this on the original `/prefs` files during first
    /// boot. It is for explicit cleanup and factory reset only.
    fn remove(&mut self, path: &str) -> Result<(), Self::Error>;
}

/// Returns the temporary sibling path used by an atomic write.
///
/// The suffix is short and deterministic so a crash can leave at most one
/// known stale file per destination. `out` must be large enough for the path
/// plus `".tmp"`.
pub fn temp_path<'a>(path: &str, out: &'a mut [u8]) -> Option<&'a str> {
    let needed = path.len() + 4;
    if needed > out.len() {
        return None;
    }

    out[..path.len()].copy_from_slice(path.as_bytes());
    out[path.len()..needed].copy_from_slice(b".tmp");

    core::str::from_utf8(&out[..needed]).ok()
}

#[cfg(test)]
mod tests {
    use super::{paths, temp_path, MAX_PATH_LEN};

    #[test]
    fn the_longest_known_path_fits_the_limit() {
        for path in [
            paths::CONFIG,
            paths::CHANNELS,
            paths::MODULE_CONFIG,
            paths::DEVICE_STATE,
            paths::NODES,
            paths::UI_CONFIG,
            paths::CANNED_MESSAGES,
            paths::RINGTONE,
            paths::NEXUS_VAULT,
            paths::JENCORE_VAULT,
            paths::JENWAN_VAULT,
        ] {
            assert!(
                path.len() <= MAX_PATH_LEN,
                "path {path} exceeds the storage limit"
            );
        }
    }

    #[test]
    fn temp_path_appends_a_tmp_suffix() {
        let mut buffer = [0u8; 32];
        let path = temp_path("/prefs/config.proto", &mut buffer).unwrap();

        assert_eq!(path, "/prefs/config.proto.tmp");
    }

    #[test]
    fn temp_path_rejects_a_short_buffer() {
        let mut buffer = [0u8; 4];
        assert!(temp_path("/prefs/config.proto", &mut buffer).is_none());
    }
}
