// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Oxi Backup on the node side (format: `oximesh_store::oxi_backup`).
//!
//! The firmware keeps the record in a reserved flash page and installs
//! [`Hooks`]; this module builds a backup from the live settings, puts one
//! back onto loaded settings, and answers Nexus `OXIBACKUP`.
//!
//! When it restores:
//! - automatically at boot, when storage is unreadable, `config.proto` is
//!   corrupt, or the filesystem came up without one (fresh or `FSFORMAT`);
//! - on `OXIBACKUP RESTORE CONFIRM`, at the next boot.
//!
//! With no usable storage and no valid backup the node runs on its built-in
//! defaults (OxiMesh's user prefs), as before.

use oximesh_store::oxi_backup::{Backup, BackupError, Extras, Settings, PAGE_LEN};

use crate::defaults::Loaded;
use crate::state;

/// What `OXIBACKUP` shows about the record in flash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Write counter.
    pub sequence: u32,
    /// Bytes used in the page.
    pub bytes: usize,
    /// The backed-up node number.
    pub node_num: u32,
    /// Whether that number is the CRC-32 of the backed-up public key.
    pub node_matches_key: bool,
    /// The backed-up short name.
    pub short_name: heapless::String<5>,
    /// Channels in it.
    pub channels: usize,
    /// BLE bonds in it.
    pub bonds: usize,
    /// Bytes of Nexus vault in it (0 = none).
    pub nexus_bytes: usize,
    /// Bytes of Oxi vault in it (0 = none).
    pub oxi_bytes: usize,
    /// The Nexus vault did not fit and is not in it.
    pub nexus_left_out: bool,
    /// The Oxi vault did not fit and is not in it.
    pub oxi_left_out: bool,
    /// The Nexus vault in it is newer than this firmware reads: that
    /// version, which a restore ignores (everything else restores).
    pub nexus_newer: Option<u32>,
    /// The same for the Oxi vault.
    pub oxi_newer: Option<u32>,
    /// More BLE bonds than it keeps: none are in it.
    pub bonds_left_out: bool,
    /// A setting did not fit and restores as its default.
    pub fields_defaulted: bool,
}

impl Status {
    /// Summarises the record in a backup page, read in place: no `Backup`
    /// (and no page to re-encode it into) on the stack. `OXIBACKUP` runs on
    /// the phone path, where a whole `Backup` overflowed the V3 + RNode
    /// stack (2026-12-08).
    pub fn of_page(page: &[u8]) -> Result<Self, BackupError> {
        use oximesh_store::oxi_backup::{
            nexus_vault_version, oxi_vault_version, FLAG_BONDS_LEFT_OUT, FLAG_NEXUS_LEFT_OUT,
            FLAG_OXI_LEFT_OUT, NEXUS_MAX, OXI_MAX,
        };
        let header = Backup::decode_header(page)?;
        let settings = Settings::decode(page)?;
        let stored = Backup::decode_stored_extras(page)?;
        // A vault longer than this firmware keeps counts as left out, as a
        // restore leaves it out.
        let nexus = (stored.nexus_vault.len() <= NEXUS_MAX).then_some(stored.nexus_vault);
        let oxi = (stored.oxi_vault.len() <= OXI_MAX).then_some(stored.oxi_vault);
        Ok(Self {
            sequence: header.sequence,
            bytes: header.len,
            node_num: settings.node_num,
            node_matches_key: settings.node_matches_key(),
            short_name: settings.owner.short_name.clone(),
            // Channels in use; a saved file has all eight slots.
            channels: settings
                .channels
                .channels
                .iter()
                .filter(|channel| {
                    channel.role != oximesh_proto::meshtastic::Channel_::Role::Disabled
                })
                .count(),
            bonds: bond_count(stored.bonds),
            nexus_bytes: nexus.map_or(0, <[u8]>::len),
            oxi_bytes: oxi.map_or(0, <[u8]>::len),
            nexus_left_out: header.flags & FLAG_NEXUS_LEFT_OUT != 0 || nexus.is_none(),
            oxi_left_out: header.flags & FLAG_OXI_LEFT_OUT != 0 || oxi.is_none(),
            nexus_newer: nexus
                .and_then(nexus_vault_version)
                .filter(|&version| version > oximesh_store::nexus_vault::MAX_VERSION),
            oxi_newer: oxi
                .and_then(oxi_vault_version)
                .filter(|&version| version > oximesh_store::oxi_vault::MAX_VERSION)
                .map(u32::from),
            bonds_left_out: header.flags & FLAG_BONDS_LEFT_OUT != 0,
            fields_defaulted: settings.fields_defaulted,
        })
    }
}

/// BLE bonds in a bond file: a 4-byte magic, then fixed-size records
/// (S140 `OXS1`: 34 bytes; trouble `OXB1`, ESP32 and nRF: 42 bytes).
fn bond_count(file: &[u8]) -> usize {
    let record = match file.get(..4) {
        Some(b"OXB1") => 42,
        Some(b"OXS1") => 34,
        _ => return 0,
    };
    (file.len() - 4) / record
}

/// The platform's access to the backup page.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// Summarises the record in flash ([`Status::of_page`] on the page).
    pub status: fn() -> Result<Status, BackupError>,
    /// Asks for the record to be rewritten now (through the storage task).
    pub write_now: fn(),
    /// Marks a restore for the next boot and reboots.
    pub restore_on_boot: fn(),
}

static HOOKS: critical_section::Mutex<core::cell::Cell<Option<&'static Hooks>>> =
    critical_section::Mutex::new(core::cell::Cell::new(None));

/// Installs the platform hooks (boards with a backup page).
pub fn install(hooks: &'static Hooks) {
    critical_section::with(|cs| HOOKS.borrow(cs).set(Some(hooks)));
}

fn hooks() -> Option<&'static Hooks> {
    critical_section::with(|cs| HOOKS.borrow(cs).get())
}

/// Why an `OXIBACKUP` request did nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// This board keeps no backup page.
    Unsupported,
    /// There is no valid record to restore.
    NoBackup(BackupError),
    /// `/nexus FREEZE` is on: only `/nexus SAVE` and `DBFLUSH` write then.
    Frozen,
}

/// The record in flash.
pub fn status() -> Result<Status, Refused> {
    let hooks = hooks().ok_or(Refused::Unsupported)?;
    (hooks.status)().map_err(Refused::NoBackup)
}

/// Writes the record now (`OXIBACKUP NOW`).
pub fn write_now() -> Result<(), Refused> {
    let hooks = hooks().ok_or(Refused::Unsupported)?;
    if state::freeze_flags() != 0 {
        return Err(Refused::Frozen);
    }
    (hooks.write_now)();
    Ok(())
}

/// Restores the record at the next boot and reboots (`OXIBACKUP RESTORE
/// CONFIRM`). Refused without a valid record.
pub fn restore() -> Result<(), Refused> {
    let hooks = hooks().ok_or(Refused::Unsupported)?;
    (hooks.status)().map_err(Refused::NoBackup)?;
    (hooks.restore_on_boot)();
    Ok(())
}

/// The live settings as a backup record numbered `sequence`, written into
/// `page`; returns its length. No `Backup` is built: the settings, then
/// the vault files, go straight into the page (a whole `Backup` and its
/// copies made the Oxi Backup write the deepest point of the ESP32-S3
/// storage task, 2026-12-08).
pub fn encode_state(sequence: u32, page: &mut [u8; PAGE_LEN]) -> Result<usize, BackupError> {
    let settings = settings_from_state(sequence);
    #[cfg(feature = "ble")]
    let bonds = state::ble_bonds();
    #[cfg(not(feature = "ble"))]
    let bonds: heapless::Vec<u8, 1> = heapless::Vec::new();
    let oxi = state::oxi_vault_file();
    let nexus = state::nexus_vault_file();
    settings.encode_with(
        Extras {
            bonds: &bonds,
            nexus_vault: &nexus,
            oxi_vault: &oxi,
        },
        page,
    )
}

/// The settings section of [`encode_state`]. Out of line: the copies of the
/// config, owner and channels it is built from stay in this frame.
#[inline(never)]
fn settings_from_state(sequence: u32) -> Settings {
    let mut settings = Settings::from_config(
        sequence,
        state::our_num(),
        &state::our_user(),
        &state::config(),
        &state::channels(),
    );
    // The User's own copies follow the config's.
    settings.owner.role = settings.device.role;
    settings
}

/// Puts a backup onto settings just loaded (or defaults), before
/// `state::init`: config (LoRa, keys, role), channels, owner and node
/// number. Everything else keeps what was loaded.
pub fn apply_to_loaded(backup: &Settings, loaded: &mut Loaded) {
    apply_parts(backup, loaded, Parts::ALL);
}

/// Which settings files a restore replaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parts {
    /// `config.proto`: LoRa, security (keys), device role.
    pub config: bool,
    /// `channels.proto`.
    pub channels: bool,
    /// `device.proto`: owner and node number.
    pub device: bool,
}

impl Parts {
    /// All three.
    pub const ALL: Parts = Parts {
        config: true,
        channels: true,
        device: true,
    };

    /// Whether any part is asked for.
    pub fn any(self) -> bool {
        self.config || self.channels || self.device
    }
}

/// Puts the backup's sections for `parts` over `loaded`, leaving the
/// others as they were read (a broken `channels.proto` takes the backup's
/// channels, not its LoRa settings over a good config).
pub fn apply_parts(backup: &Settings, loaded: &mut Loaded, parts: Parts) {
    if parts.config {
        backup.apply_to(&mut loaded.config);
        loaded.config_invalid = false;
    }
    if parts.channels {
        loaded.channels = backup.channels.clone();
    }
    if !parts.device {
        return;
    }
    let owner = &mut loaded.device.owner;
    owner.long_name = backup.owner.long_name.clone();
    owner.short_name = backup.owner.short_name.clone();
    owner.is_licensed = backup.owner.is_licensed;
    owner.role = backup.device.role;
    owner.public_key = backup.security.public_key.clone();
    let mut my_node = loaded.device.my_node().cloned().unwrap_or_default();
    my_node.my_node_num = backup.node_num;
    loaded.device.set_my_node(my_node);
}

/// Puts the backup's vaults and BLE bonds into the state, after
/// `state::init`. A vault newer than this firmware reads is ignored (and
/// reported) by its own decoder; the rest of the backup still applies.
pub fn apply_extras(extras: Extras<'_>) {
    if !extras.nexus_vault.is_empty() {
        state::apply_nexus_vault(extras.nexus_vault);
    }
    if !extras.oxi_vault.is_empty() {
        state::apply_oxi_vault(extras.oxi_vault);
    }
    #[cfg(feature = "ble")]
    state::set_ble_bonds(extras.bonds);
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_proto::meshtastic::{ChannelFile, Config_, LocalConfig, User};

    #[test]
    fn the_status_is_read_from_the_page_alone() {
        let owner = User {
            short_name: heapless::String::try_from("Mach").unwrap(),
            ..User::default()
        };
        let mut config = LocalConfig::default();
        config.set_security(Config_::SecurityConfig {
            public_key: heapless::Vec::from_slice(&[7; 32]).unwrap(),
            ..Config_::SecurityConfig::default()
        });
        let mut channels = ChannelFile::default();
        let mut primary = oximesh_proto::meshtastic::Channel::default();
        primary.set_role(oximesh_proto::meshtastic::Channel_::Role::Primary);
        channels.channels.push(primary).unwrap();
        // Two trouble bonds (OXB1, 42 bytes each), a v77 Nexus vault and
        // an 8-byte Oxi vault.
        let mut bonds = std::vec::Vec::from(*b"OXB1");
        bonds.extend([1u8; 84]);
        let nexus = oximesh_store::nexus_vault::NexusVault::default().encode();
        let oxi = [b'O', b'X', b'I', b'V', 1, 0, 0, 0];
        let backup = Backup::from_settings(
            12,
            0x3D4E_5F9F,
            &owner,
            &config,
            &channels,
            &bonds,
            &oxi,
            &nexus,
        )
        .unwrap();
        let mut page = [0u8; PAGE_LEN];
        let len = backup.encode(&mut page).unwrap();
        let status = Status::of_page(&page).unwrap();
        assert_eq!(
            status,
            Status {
                sequence: 12,
                bytes: len,
                node_num: 0x3D4E_5F9F,
                node_matches_key: false,
                short_name: heapless::String::try_from("Mach").unwrap(),
                channels: 1,
                bonds: 2,
                nexus_bytes: nexus.len(),
                oxi_bytes: 8,
                nexus_left_out: false,
                oxi_left_out: false,
                nexus_newer: None,
                oxi_newer: None,
                bonds_left_out: false,
                fields_defaulted: false,
            }
        );
        assert_eq!(
            Status::of_page(&[0xFF; PAGE_LEN]),
            Err(BackupError::NoBackup)
        );
    }

    #[test]
    fn a_backup_restores_identity_onto_defaults() {
        let owner = User {
            long_name: heapless::String::try_from("Gastly").unwrap(),
            short_name: heapless::String::try_from("Gast").unwrap(),
            ..User::default()
        };
        let mut config = LocalConfig::default();
        config.set_security(Config_::SecurityConfig {
            public_key: heapless::Vec::from_slice(&[7; 32]).unwrap(),
            private_key: heapless::Vec::from_slice(&[9; 32]).unwrap(),
            ..Config_::SecurityConfig::default()
        });
        config.set_lora(Config_::LoRaConfig {
            tx_power: 20,
            ..Config_::LoRaConfig::default()
        });
        let mut channels = ChannelFile::default();
        channels
            .channels
            .push(oximesh_proto::meshtastic::Channel::default())
            .unwrap();
        let backup =
            Backup::from_settings(3, 0x3D4E_5F9F, &owner, &config, &channels, &[], &[], &[])
                .unwrap();

        let mut loaded = crate::defaults::default_loaded(
            oximesh_proto::meshtastic::HardwareModel::TrackerT1000E,
            0x1234,
            false,
        );
        loaded.config_invalid = true;
        apply_to_loaded(&backup.settings, &mut loaded);
        assert!(!loaded.config_invalid);
        assert_eq!(loaded.device.my_node().unwrap().my_node_num, 0x3D4E_5F9F);
        assert_eq!(loaded.device.owner.short_name.as_str(), "Gast");
        assert_eq!(loaded.device.owner.public_key.as_slice(), &[7; 32]);
        let security = loaded.config.security().unwrap();
        assert_eq!(security.private_key.as_slice(), &[9; 32]);
        assert_eq!(loaded.config.lora().unwrap().tx_power, 20);
        assert_eq!(loaded.channels.channels.len(), 1);
    }

    #[test]
    fn bonds_are_counted_in_either_bond_file_layout() {
        let mut trouble = std::vec::Vec::from(*b"OXB1");
        trouble.extend_from_slice(&[0; 42 * 6]);
        assert_eq!(bond_count(&trouble), 6);
        let mut s140 = std::vec::Vec::from(*b"OXS1");
        s140.extend_from_slice(&[0; 34 * 3]);
        assert_eq!(bond_count(&s140), 3);
        assert_eq!(bond_count(&[]), 0);
    }

    #[test]
    fn without_a_backup_page_requests_are_refused() {
        assert_eq!(status(), Err(Refused::Unsupported));
        assert_eq!(write_now(), Err(Refused::Unsupported));
        assert_eq!(restore(), Err(Refused::Unsupported));
    }

    #[test]
    fn a_newer_vault_in_a_backup_is_flagged_and_the_rest_still_applies() {
        let mut nexus =
            std::vec::Vec::from(&*oximesh_store::nexus_vault::NexusVault::default().encode());
        nexus[4..8].copy_from_slice(&79u32.to_le_bytes());
        let mut config = LocalConfig::default();
        config.set_lora(Config_::LoRaConfig {
            tx_power: 11,
            ..Config_::LoRaConfig::default()
        });
        let backup = Backup::from_settings(
            5,
            9,
            &User::default(),
            &config,
            &ChannelFile::default(),
            &[],
            &[],
            &nexus,
        )
        .unwrap();
        let mut page = [0u8; PAGE_LEN];
        backup.encode(&mut page).unwrap();
        let status = Status::of_page(&page).unwrap();
        assert_eq!(status.nexus_newer, Some(79));
        assert_eq!(status.oxi_newer, None);

        let mut loaded = crate::defaults::default_loaded(
            oximesh_proto::meshtastic::HardwareModel::TrackerT1000E,
            1,
            false,
        );
        apply_to_loaded(&backup.settings, &mut loaded);
        assert_eq!(loaded.config.lora().unwrap().tx_power, 11);
        assert_eq!(loaded.device.my_node().unwrap().my_node_num, 9);
    }
}
