// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Oxi Backup: a node's identity and settings in one fixed-layout record,
//! kept in its own reserved 4 KiB flash page (on nRF, 0xEC000) outside the
//! preference filesystem, so they survive a filesystem that breaks.
//!
//! Like the Nexus vault, every section is packed little-endian at a fixed
//! place; there is no protobuf to parse on restore. The page holds:
//!
//! | Section  | Content                                                     | Bytes |
//! |----------|-------------------------------------------------------------|------:|
//! | header   | magic `OXBK`, version, flags, payload length, sequence, CRC |    16 |
//! | identity | node number, public key, private key, admin keys (≤ 3)       |   165 |
//! | owner    | long name, short name, licensed, role, rebroadcast mode     |    48 |
//! | LoRa     | every `LoRaConfig` field                                     |    38 |
//! | security | managed/serial/debug/admin-channel bits, signature policy   |     2 |
//! | channels | count, then 8 × 56-byte records                              |   449 |
//! | bonds    | length, then the BLE bond file as is (≤ 276)                 |   278 |
//! | Nexus    | length, then the Nexus vault file as is                      |  2 + n |
//! | Oxi      | length, then the Oxi vault file as is                        |  2 + n |
//!
//! The fixed sections take 980 bytes, leaving 3096 for the two vaults
//! (today 2727 + 8). Both vaults grow by appending fields (their own
//! version says which), so the record does not pin their size: they fill
//! the rest of the page, Nexus first. A vault that no longer fits is left
//! out and flagged in the header (`flags`), never cut and never silently;
//! the identity and settings always fit. A vault longer than this firmware
//! keeps is skipped on restore, the rest still restores. The CRC-32 (IEEE,
//! the Nexus vault's) covers the payload after the header.

use heapless::{String, Vec};
use oximesh_proto::meshtastic::{
    Channel, ChannelFile, ChannelSettings, Channel_, Config_, LocalConfig, ModuleSettings, User,
};

/// The flash page size the record lives in.
pub const PAGE_LEN: usize = 4096;
/// The format version written.
pub const VERSION: u8 = 1;
/// The header length.
pub const HEADER_LEN: usize = 16;
/// The largest BLE bond file (magic + 8 records of 34 bytes).
pub const BONDS_MAX: usize = 276;
/// Bytes of the fixed sections (identity to bonds).
pub const FIXED_LEN: usize = 980;
/// Bytes left in the page for the two vaults, their length fields aside.
pub const VAULT_SPACE: usize = PAGE_LEN - HEADER_LEN - FIXED_LEN - 4;
/// The largest Nexus vault kept (all of the vault space).
pub const NEXUS_MAX: usize = VAULT_SPACE;
/// The largest Oxi vault this firmware keeps (today's is 8 bytes).
pub const OXI_MAX: usize = 512;

/// Header `flags`: the Nexus vault did not fit and was left out.
pub const FLAG_NEXUS_LEFT_OUT: u8 = 1;
/// Header `flags`: the Oxi vault did not fit and was left out.
pub const FLAG_OXI_LEFT_OUT: u8 = 2;
/// Header `flags`: there were more BLE bonds than the record keeps; none
/// were kept (phones pair again).
pub const FLAG_BONDS_LEFT_OUT: u8 = 4;
/// Header `flags`: a setting's value did not fit its byte; it restores as
/// its default.
pub const FLAG_FIELDS_DEFAULTED: u8 = 8;

/// The byte a value that does not fit is stored as.
const UNKNOWN: u8 = 0xFF;

const MAGIC: &[u8; 4] = b"OXBK";
const CHANNELS: usize = 8;
const CHANNEL_RECORD: usize = 56;
const ADMIN_KEYS: usize = 3;

/// Why a page holds no usable backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupError {
    /// No `OXBK` magic: erased, or something else lives there.
    NoBackup,
    /// A version this firmware does not read.
    Version(u8),
    /// The payload length does not fit the page or its sections.
    Length,
    /// The CRC does not match: the record is damaged.
    Crc,
    /// A count, length or name is out of range.
    Corrupt,
    /// A value does not fit its field when writing.
    TooLarge,
}

/// The BLE bonds and the two vault files of a backup, as stored (each may
/// be empty).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extras<'a> {
    /// The BLE bond file.
    pub bonds: &'a [u8],
    /// The Nexus vault file.
    pub nexus_vault: &'a [u8],
    /// The Oxi vault file.
    pub oxi_vault: &'a [u8],
}

/// The header of a valid record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Increases with each write.
    pub sequence: u32,
    /// Bytes the record takes in the page, header included.
    pub len: usize,
    /// `FLAG_*` bits.
    pub flags: u8,
}

/// Where the bonds section starts in the payload: the fixed sections before
/// it (identity, owner, LoRa, security, channels).
const EXTRAS_AT: usize = FIXED_LEN - 2 - BONDS_MAX;

/// The settings a backup restores (its fixed sections): what a restore at
/// boot needs, without the bonds and vaults. Fields are `Default` when
/// absent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// Increases with each write.
    pub sequence: u32,
    /// Our node number.
    pub node_num: u32,
    /// Owner names, licensed flag, role and public key (`User`).
    pub owner: User,
    /// LoRa settings.
    pub lora: Config_::LoRaConfig,
    /// Keys and security flags.
    pub security: Config_::SecurityConfig,
    /// Device role and rebroadcast mode.
    pub device: Config_::DeviceConfig,
    /// The channels.
    pub channels: ChannelFile,
    /// Some setting did not fit its field and restores as its default.
    pub fields_defaulted: bool,
}

/// A whole backup: the settings, the BLE bonds and the two vaults.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Backup {
    /// The fixed sections.
    pub settings: Settings,
    /// The BLE bond file as stored.
    pub bonds: Vec<u8, BONDS_MAX>,
    /// The Nexus vault file as stored, or empty.
    pub nexus_vault: Vec<u8, NEXUS_MAX>,
    /// The Oxi vault file as stored, or empty.
    pub oxi_vault: Vec<u8, OXI_MAX>,
    /// The Nexus vault was too large and is not in the record.
    pub nexus_left_out: bool,
    /// The Oxi vault was too large and is not in the record.
    pub oxi_left_out: bool,
    /// The BLE bonds were too many and are not in the record.
    pub bonds_left_out: bool,
}

impl Backup {
    /// Collects a backup from the node's settings.
    #[allow(clippy::too_many_arguments)]
    pub fn from_settings(
        sequence: u32,
        node_num: u32,
        owner: &User,
        config: &LocalConfig,
        channels: &ChannelFile,
        bonds: &[u8],
        oxi_vault: &[u8],
        nexus_vault: &[u8],
    ) -> Result<Self, BackupError> {
        Ok(Self {
            settings: Settings::from_config(sequence, node_num, owner, config, channels),
            bonds: Vec::from_slice(bonds).unwrap_or_default(),
            bonds_left_out: bonds.len() > BONDS_MAX,
            nexus_vault: Vec::from_slice(nexus_vault).unwrap_or_default(),
            oxi_vault: Vec::from_slice(oxi_vault).unwrap_or_default(),
            nexus_left_out: nexus_vault.len() > NEXUS_MAX,
            oxi_left_out: oxi_vault.len() > OXI_MAX,
        })
    }

    /// Writes the record into `page` (erased bytes after it stay 0xFF) and
    /// returns its length.
    pub fn encode(&self, page: &mut [u8; PAGE_LEN]) -> Result<usize, BackupError> {
        let left_out = LeftOut {
            bonds: self.bonds_left_out,
            nexus: self.nexus_left_out,
            oxi: self.oxi_left_out,
        };
        encode_page(&self.settings, self.extras(), left_out, page)
    }

    /// Reads a record from a page; checks magic, version, length and CRC.
    pub fn decode(page: &[u8]) -> Result<Self, BackupError> {
        let payload = payload(page)?;
        let flags = page[5];
        let mut backup = Backup {
            settings: Settings::from_payload(page, payload)?,
            nexus_left_out: flags & FLAG_NEXUS_LEFT_OUT != 0,
            oxi_left_out: flags & FLAG_OXI_LEFT_OUT != 0,
            bonds_left_out: flags & FLAG_BONDS_LEFT_OUT != 0,
            ..Backup::default()
        };
        let extras = extras(&mut Reader {
            buf: payload,
            at: EXTRAS_AT,
        })?;
        let _ = backup.bonds.extend_from_slice(extras.bonds);
        // A vault longer than this firmware keeps (written by a newer one)
        // is skipped; everything else still restores.
        if backup
            .nexus_vault
            .extend_from_slice(extras.nexus_vault)
            .is_err()
        {
            backup.nexus_left_out = true;
        }
        if backup
            .oxi_vault
            .extend_from_slice(extras.oxi_vault)
            .is_err()
        {
            backup.oxi_left_out = true;
        }
        Ok(backup)
    }

    /// Only the bonds and the two vaults of a backup page, borrowed from
    /// it: no copy and no `Backup` (about 8 KB) built on the stack. The
    /// header, CRC and these sections are checked as [`Backup::decode`]
    /// does; the fixed sections before them are not read. A vault longer
    /// than this firmware keeps comes back empty, as `decode` leaves it out.
    pub fn decode_extras(page: &[u8]) -> Result<Extras<'_>, BackupError> {
        let mut extras = Self::decode_stored_extras(page)?;
        if extras.nexus_vault.len() > NEXUS_MAX {
            extras.nexus_vault = &[];
        }
        if extras.oxi_vault.len() > OXI_MAX {
            extras.oxi_vault = &[];
        }
        Ok(extras)
    }

    /// The bonds and vaults of a backup page exactly as stored, however
    /// long (a vault written by a newer firmware too), checked as
    /// [`Backup::decode_extras`] does.
    pub fn decode_stored_extras(page: &[u8]) -> Result<Extras<'_>, BackupError> {
        extras(&mut Reader {
            buf: payload(page)?,
            at: EXTRAS_AT,
        })
    }

    /// The header of a valid record (magic, version, length and CRC
    /// checked).
    pub fn decode_header(page: &[u8]) -> Result<Header, BackupError> {
        let payload = payload(page)?;
        Ok(Header {
            sequence: u32::from_le_bytes([page[8], page[9], page[10], page[11]]),
            len: HEADER_LEN + payload.len(),
            flags: page[5],
        })
    }

    /// The bonds and vaults of this backup, as [`Backup::decode_extras`]
    /// gives them.
    pub fn extras(&self) -> Extras<'_> {
        Extras {
            bonds: &self.bonds,
            nexus_vault: &self.nexus_vault,
            oxi_vault: &self.oxi_vault,
        }
    }

    /// The version of the Nexus vault in this backup, when there is one
    /// with the `JenT` magic.
    pub fn nexus_vault_version(&self) -> Option<u32> {
        nexus_vault_version(&self.nexus_vault)
    }

    /// The version of the Oxi vault in this backup, when there is one with
    /// the `OXIV` magic.
    pub fn oxi_vault_version(&self) -> Option<u16> {
        oxi_vault_version(&self.oxi_vault)
    }
}

impl Settings {
    /// The settings of a node's live configuration.
    pub fn from_config(
        sequence: u32,
        node_num: u32,
        owner: &User,
        config: &LocalConfig,
        channels: &ChannelFile,
    ) -> Self {
        Settings {
            sequence,
            node_num,
            owner: owner.clone(),
            lora: config.lora().cloned().unwrap_or_default(),
            security: config.security().cloned().unwrap_or_default(),
            device: config.device().cloned().unwrap_or_default(),
            channels: channels.clone(),
            fields_defaulted: false,
        }
    }

    /// Writes a record of these settings and `extras` into `page`, as
    /// [`Backup::from_settings`] then [`Backup::encode`] would, without a
    /// `Backup` (and copies of the vaults) on the stack. A section larger
    /// than the record keeps is left out and flagged.
    pub fn encode_with(
        &self,
        extras: Extras<'_>,
        page: &mut [u8; PAGE_LEN],
    ) -> Result<usize, BackupError> {
        let left_out = LeftOut {
            bonds: extras.bonds.len() > BONDS_MAX,
            nexus: extras.nexus_vault.len() > NEXUS_MAX,
            oxi: extras.oxi_vault.len() > OXI_MAX,
        };
        fn kept(slice: &[u8], out: bool) -> &[u8] {
            if out {
                &[]
            } else {
                slice
            }
        }
        let extras = Extras {
            bonds: kept(extras.bonds, left_out.bonds),
            nexus_vault: kept(extras.nexus_vault, left_out.nexus),
            oxi_vault: kept(extras.oxi_vault, left_out.oxi),
        };
        encode_page(self, extras, left_out, page)
    }

    /// Only the settings of a backup page: what a restore at boot needs,
    /// without the bonds and vaults (a whole [`Backup`] is about 6 KB more
    /// on the stack). Checks the header and CRC as [`Backup::decode`] does.
    pub fn decode(page: &[u8]) -> Result<Self, BackupError> {
        Self::from_payload(page, payload(page)?)
    }

    /// The fixed sections of a checked `payload`, the header's sequence and
    /// flags from `page`.
    fn from_payload(page: &[u8], payload: &[u8]) -> Result<Self, BackupError> {
        let mut settings = Settings {
            sequence: u32::from_le_bytes([page[8], page[9], page[10], page[11]]),
            fields_defaulted: page[5] & FLAG_FIELDS_DEFAULTED != 0,
            ..Settings::default()
        };
        let mut r = Reader {
            buf: payload,
            at: 0,
        };
        // Identity.
        settings.node_num = r.u32()?;
        settings.security.public_key = key(r.take(32)?);
        settings.security.private_key = key(r.take(32)?);
        let admin_count = usize::from(r.u8()?);
        if admin_count > ADMIN_KEYS {
            return Err(BackupError::Corrupt);
        }
        for slot in 0..ADMIN_KEYS {
            let bytes = r.take(32)?;
            if slot < admin_count {
                let mut admin = Vec::new();
                let _ = admin.extend_from_slice(bytes);
                let _ = settings.security.admin_key.push(admin);
            }
        }
        // Owner.
        settings.owner.long_name = text(r.take(40)?)?;
        settings.owner.short_name = text(r.take(5)?)?;
        settings.owner.is_licensed = r.u8()? != 0;
        settings.device.role = enum_value(r.u8()?).into();
        settings.owner.role = settings.device.role;
        settings.device.rebroadcast_mode = enum_value(r.u8()?).into();
        settings.owner.public_key = settings.security.public_key.clone();
        // LoRa.
        let lora = &mut settings.lora;
        lora.use_preset = r.u8()? != 0;
        lora.modem_preset = enum_value(r.u8()?).into();
        lora.bandwidth = r.u16()?;
        lora.spread_factor = u32::from(r.u8()?);
        lora.coding_rate = r.u8()?;
        lora.frequency_offset = f32::from_bits(r.u32()?);
        lora.region = enum_value(r.u8()?).into();
        lora.hop_limit = u32::from(r.u8()?);
        lora.tx_enabled = r.u8()? != 0;
        lora.tx_power = r.u8()? as i8;
        lora.channel_num = r.u16()?;
        lora.override_duty_cycle = r.u8()? != 0;
        lora.override_frequency = f32::from_bits(r.u32()?);
        lora.pa_fan_disabled = r.u8()? != 0;
        lora.ignore_mqtt = r.u8()? != 0;
        lora.config_ok_to_mqtt = r.u8()? != 0;
        lora.fem_lna_mode = enum_value(r.u8()?).into();
        let ignored = usize::from(r.u8()?);
        if ignored > 3 {
            return Err(BackupError::Corrupt);
        }
        for slot in 0..3 {
            let num = r.u32()?;
            if slot < ignored {
                let _ = lora.ignore_incoming.push(num);
            }
        }
        // Security flags.
        let flags = r.u8()?;
        settings.security.is_managed = flags & 1 != 0;
        settings.security.serial_enabled = flags & 2 != 0;
        settings.security.debug_log_api_enabled = flags & 4 != 0;
        settings.security.admin_channel_enabled = flags & 8 != 0;
        settings.security.packet_signature_policy = enum_value(r.u8()?).into();
        // Channels.
        let count = usize::from(r.u8()?);
        if count > CHANNELS {
            return Err(BackupError::Corrupt);
        }
        for slot in 0..CHANNELS {
            let record = r.take(CHANNEL_RECORD)?;
            if slot >= count {
                continue;
            }
            let mut c = Reader { buf: record, at: 0 };
            let index = c.u8()? as i8;
            let role: Channel_::Role = enum_value(c.u8()?).into();
            let psk_len = usize::from(c.u8()?);
            if psk_len > 32 {
                return Err(BackupError::Corrupt);
            }
            let psk = c.take(32)?;
            let mut channel_settings = ChannelSettings::default();
            let _ = channel_settings.psk.extend_from_slice(&psk[..psk_len]);
            channel_settings.name = text(c.take(12)?)?;
            channel_settings.id = c.u32()?;
            let flags = c.u8()?;
            channel_settings.uplink_enabled = flags & 1 != 0;
            channel_settings.downlink_enabled = flags & 2 != 0;
            channel_settings.use_aead = flags & 4 != 0;
            let precision = c.u32()?;
            if flags & 16 != 0 {
                channel_settings.set_module_settings(ModuleSettings {
                    position_precision: precision,
                    is_muted: flags & 8 != 0,
                });
            }
            let mut channel = Channel::default();
            channel
                .set_index(index)
                .set_settings(channel_settings)
                .set_role(role);
            settings
                .channels
                .channels
                .push(channel)
                .map_err(|_| BackupError::Corrupt)?;
        }
        settings.channels.set_version(1);
        debug_assert_eq!(r.at, EXTRAS_AT);
        Ok(settings)
    }

    /// Whether the node number is the CRC-32 of the public key, as 2.8
    /// derives it. False with no public key.
    pub fn node_matches_key(&self) -> bool {
        self.security.public_key.len() == 32
            && crate::nexus_vault::crc32_ieee(&self.security.public_key) == self.node_num
    }

    /// Puts the backed-up settings into `config`, keeping its other parts
    /// (position, power, display...) as they are.
    pub fn apply_to(&self, config: &mut LocalConfig) {
        config.set_lora(self.lora.clone());
        config.set_security(self.security.clone());
        let mut device = config.device().cloned().unwrap_or_default();
        device.role = self.device.role;
        device.rebroadcast_mode = self.device.rebroadcast_mode;
        config.set_device(device);
    }
}

/// The sections that were left out of a record (too large).
#[derive(Clone, Copy)]
struct LeftOut {
    bonds: bool,
    nexus: bool,
    oxi: bool,
}

/// [`Backup::encode`] from its parts.
fn encode_page(
    settings: &Settings,
    extras: Extras<'_>,
    left_out: LeftOut,
    page: &mut [u8; PAGE_LEN],
) -> Result<usize, BackupError> {
    page.fill(0xFF);

    let mut w = Writer {
        buf: &mut page[HEADER_LEN..],
        at: 0,
        defaulted: false,
    };
    // Identity.
    w.u32(settings.node_num)?;
    w.fixed(&settings.security.public_key, 32)?;
    w.fixed(&settings.security.private_key, 32)?;
    let admin = &settings.security.admin_key;
    w.u8(u8::try_from(admin.len()).map_err(|_| BackupError::TooLarge)?)?;
    for slot in 0..ADMIN_KEYS {
        w.fixed(admin.get(slot).map_or(&[][..], |key| key.as_slice()), 32)?;
    }
    // Owner.
    w.fixed(settings.owner.long_name.as_bytes(), 40)?;
    w.fixed(settings.owner.short_name.as_bytes(), 5)?;
    w.u8(u8::from(settings.owner.is_licensed))?;
    w.enum_u8(settings.device.role.0)?;
    w.enum_u8(settings.device.rebroadcast_mode.0)?;
    // LoRa.
    let lora = &settings.lora;
    w.u8(u8::from(lora.use_preset))?;
    w.enum_u8(lora.modem_preset.0)?;
    w.u16(lora.bandwidth)?;
    w.u8(u8::try_from(lora.spread_factor).unwrap_or(0))?;
    w.u8(lora.coding_rate)?;
    w.u32(lora.frequency_offset.to_bits())?;
    w.enum_u8(lora.region.0)?;
    w.u8(u8::try_from(lora.hop_limit).unwrap_or(7))?;
    w.u8(u8::from(lora.tx_enabled))?;
    w.u8(lora.tx_power as u8)?;
    w.u16(lora.channel_num)?;
    w.u8(u8::from(lora.override_duty_cycle))?;
    w.u32(lora.override_frequency.to_bits())?;
    w.u8(u8::from(lora.pa_fan_disabled))?;
    w.u8(u8::from(lora.ignore_mqtt))?;
    w.u8(u8::from(lora.config_ok_to_mqtt))?;
    w.enum_u8(lora.fem_lna_mode.0)?;
    w.u8(lora.ignore_incoming.len() as u8)?;
    for slot in 0..3 {
        w.u32(lora.ignore_incoming.get(slot).copied().unwrap_or(0))?;
    }
    // Security flags.
    let security = &settings.security;
    w.u8(u8::from(security.is_managed)
        | u8::from(security.serial_enabled) << 1
        | u8::from(security.debug_log_api_enabled) << 2
        | u8::from(security.admin_channel_enabled) << 3)?;
    w.enum_u8(security.packet_signature_policy.0)?;
    // Channels.
    w.u8(settings.channels.channels.len() as u8)?;
    for slot in 0..CHANNELS {
        let start = w.at;
        if let Some(channel) = settings.channels.channels.get(slot) {
            let settings = channel.settings().cloned().unwrap_or_default();
            let module = settings.module_settings().cloned().unwrap_or_default();
            w.u8(channel.index as u8)?;
            w.enum_u8(channel.role.0)?;
            w.u8(settings.psk.len() as u8)?;
            w.fixed(&settings.psk, 32)?;
            w.fixed(settings.name.as_bytes(), 12)?;
            w.u32(settings.id)?;
            w.u8(u8::from(settings.uplink_enabled)
                | u8::from(settings.downlink_enabled) << 1
                | u8::from(settings.use_aead) << 2
                | u8::from(module.is_muted) << 3
                | u8::from(settings.module_settings().is_some()) << 4)?;
            w.u32(module.position_precision)?;
        } else {
            w.fixed(&[], CHANNEL_RECORD)?;
        }
        debug_assert_eq!(w.at - start, CHANNEL_RECORD);
    }
    // Bonds, Oxi vault, Nexus vault.
    w.u16(extras.bonds.len() as u16)?;
    w.fixed(extras.bonds, BONDS_MAX)?;
    debug_assert_eq!(w.at, FIXED_LEN);
    // The vaults fill what is left, Nexus first; one that does not fit
    // is left out and flagged.
    let mut flags = 0u8;
    if left_out.bonds {
        flags |= FLAG_BONDS_LEFT_OUT;
    }
    let room = |w: &Writer<'_>| PAGE_LEN - HEADER_LEN - w.at;
    let nexus_fits = !left_out.nexus && extras.nexus_vault.len() + 4 <= room(&w);
    if nexus_fits {
        w.u16(extras.nexus_vault.len() as u16)?;
        w.bytes(extras.nexus_vault)?;
    } else {
        flags |= FLAG_NEXUS_LEFT_OUT;
        w.u16(0)?;
    }
    if !left_out.oxi && extras.oxi_vault.len() + 2 <= room(&w) {
        w.u16(extras.oxi_vault.len() as u16)?;
        w.bytes(extras.oxi_vault)?;
    } else {
        flags |= FLAG_OXI_LEFT_OUT;
        w.u16(0)?;
    }

    if w.defaulted {
        flags |= FLAG_FIELDS_DEFAULTED;
    }
    let payload_len = w.at;
    let crc = crate::nexus_vault::crc32_ieee(&page[HEADER_LEN..HEADER_LEN + payload_len]);
    page[..4].copy_from_slice(MAGIC);
    page[4] = VERSION;
    page[5] = flags;
    page[6..8].copy_from_slice(&(payload_len as u16).to_le_bytes());
    page[8..12].copy_from_slice(&settings.sequence.to_le_bytes());
    page[12..16].copy_from_slice(&crc.to_le_bytes());
    Ok(HEADER_LEN + payload_len)
}

/// The version of a Nexus vault file, when it has the `JenT` magic.
pub fn nexus_vault_version(file: &[u8]) -> Option<u32> {
    (file.len() >= 8 && &file[..4] == b"JenT")
        .then(|| u32::from_le_bytes([file[4], file[5], file[6], file[7]]))
}

/// The version of an Oxi vault file, when it has the `OXIV` magic.
pub fn oxi_vault_version(file: &[u8]) -> Option<u16> {
    (file.len() >= 6 && &file[..4] == b"OXIV").then(|| u16::from_le_bytes([file[4], file[5]]))
}

/// A stored enum byte; [`UNKNOWN`] (did not fit when written) reads as the
/// default, 0.
fn enum_value(byte: u8) -> i32 {
    if byte == UNKNOWN {
        0
    } else {
        i32::from(byte)
    }
}

fn key(bytes: &[u8]) -> Vec<u8, 32> {
    // An all-zero key slot means "no key".
    if bytes.iter().all(|&byte| byte == 0) {
        return Vec::new();
    }
    let mut key = Vec::new();
    let _ = key.extend_from_slice(bytes);
    key
}

fn text<const N: usize>(bytes: &[u8]) -> Result<String<N>, BackupError> {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    let text = core::str::from_utf8(&bytes[..end]).map_err(|_| BackupError::Corrupt)?;
    String::try_from(text).map_err(|_| BackupError::Corrupt)
}

struct Writer<'a> {
    buf: &'a mut [u8],
    at: usize,
    /// A value did not fit and was written as [`UNKNOWN`].
    defaulted: bool,
}

impl Writer<'_> {
    fn bytes(&mut self, data: &[u8]) -> Result<(), BackupError> {
        let end = self.at + data.len();
        self.buf
            .get_mut(self.at..end)
            .ok_or(BackupError::TooLarge)?
            .copy_from_slice(data);
        self.at = end;
        Ok(())
    }

    /// `data` zero-padded to `len`; longer data is an error, never cut.
    fn fixed(&mut self, data: &[u8], len: usize) -> Result<(), BackupError> {
        if data.len() > len {
            return Err(BackupError::TooLarge);
        }
        let end = self.at + len;
        let field = self
            .buf
            .get_mut(self.at..end)
            .ok_or(BackupError::TooLarge)?;
        field.fill(0);
        field[..data.len()].copy_from_slice(data);
        self.at = end;
        Ok(())
    }

    fn u8(&mut self, value: u8) -> Result<(), BackupError> {
        self.bytes(&[value])
    }

    /// An enum value; one that does not fit a byte (or is 0xFF) is written
    /// as [`UNKNOWN`] and flagged, never failing the record.
    fn enum_u8(&mut self, value: i32) -> Result<(), BackupError> {
        match u8::try_from(value) {
            Ok(byte) if byte != UNKNOWN => self.u8(byte),
            _ => {
                self.defaulted = true;
                self.u8(UNKNOWN)
            }
        }
    }

    fn u16(&mut self, value: u16) -> Result<(), BackupError> {
        self.bytes(&value.to_le_bytes())
    }

    fn u32(&mut self, value: u32) -> Result<(), BackupError> {
        self.bytes(&value.to_le_bytes())
    }
}

/// The payload of a backup page, once its magic, version, length and CRC
/// check out.
fn payload(page: &[u8]) -> Result<&[u8], BackupError> {
    if page.len() < HEADER_LEN || &page[..4] != MAGIC {
        return Err(BackupError::NoBackup);
    }
    if page[4] != VERSION {
        return Err(BackupError::Version(page[4]));
    }
    let payload_len = usize::from(u16::from_le_bytes([page[6], page[7]]));
    let end = HEADER_LEN + payload_len;
    if end > page.len().min(PAGE_LEN) {
        return Err(BackupError::Length);
    }
    let payload = &page[HEADER_LEN..end];
    let crc = u32::from_le_bytes([page[12], page[13], page[14], page[15]]);
    if crate::nexus_vault::crc32_ieee(payload) != crc {
        return Err(BackupError::Crc);
    }
    Ok(payload)
}

/// The bonds and vault sections, the payload's last, from `r` (at the bonds
/// section) to the payload's end.
fn extras<'a>(r: &mut Reader<'a>) -> Result<Extras<'a>, BackupError> {
    let bonds_len = usize::from(r.u16()?);
    let bonds = r.take(BONDS_MAX)?;
    if bonds_len > BONDS_MAX {
        return Err(BackupError::Corrupt);
    }
    let nexus_len = usize::from(r.u16()?);
    let nexus_vault = r.take(nexus_len)?;
    let oxi_len = usize::from(r.u16()?);
    let oxi_vault = r.take(oxi_len)?;
    if r.at != r.buf.len() {
        return Err(BackupError::Length);
    }
    Ok(Extras {
        bonds: &bonds[..bonds_len],
        nexus_vault,
        oxi_vault,
    })
}

struct Reader<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], BackupError> {
        let end = self.at + len;
        let bytes = self.buf.get(self.at..end).ok_or(BackupError::Length)?;
        self.at = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, BackupError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, BackupError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, BackupError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> Backup {
        let owner = User {
            long_name: String::try_from("Gastly😺 the tracker longname ok").unwrap(),
            short_name: String::try_from("Gast").unwrap(),
            is_licensed: true,
            ..User::default()
        };
        let mut config = LocalConfig::default();
        let mut security = Config_::SecurityConfig {
            public_key: Vec::from_slice(&[0x11; 32]).unwrap(),
            private_key: Vec::from_slice(&[0x22; 32]).unwrap(),
            admin_channel_enabled: true,
            serial_enabled: true,
            ..Config_::SecurityConfig::default()
        };
        for byte in [0x33, 0x44, 0x55] {
            security
                .admin_key
                .push(Vec::from_slice(&[byte; 32]).unwrap())
                .unwrap();
        }
        config.set_security(security);
        config.set_lora(Config_::LoRaConfig {
            use_preset: false,
            bandwidth: 62,
            spread_factor: 7,
            coding_rate: 5,
            region: 3.into(),
            hop_limit: 7,
            tx_enabled: true,
            tx_power: -8,
            override_frequency: 869.618,
            frequency_offset: -1.5,
            ignore_incoming: Vec::from_slice(&[1, 2, 3]).unwrap(),
            ..Config_::LoRaConfig::default()
        });
        config.set_device(Config_::DeviceConfig {
            role: 1.into(),
            rebroadcast_mode: 2.into(),
            ..Config_::DeviceConfig::default()
        });
        let mut channels = ChannelFile::default();
        for index in 0..8i8 {
            let mut settings = ChannelSettings {
                name: String::try_from("JC:#channel1").unwrap(),
                psk: Vec::from_slice(&[index as u8; 32]).unwrap(),
                id: 1000 + index as u32,
                uplink_enabled: index % 2 == 0,
                ..ChannelSettings::default()
            };
            settings.set_module_settings(ModuleSettings {
                position_precision: 32,
                is_muted: index == 3,
            });
            let mut channel = Channel::default();
            channel
                .set_index(index)
                .set_settings(settings)
                .set_role(if index == 0 { 1.into() } else { 2.into() });
            channels.channels.push(channel).unwrap();
        }
        channels.set_version(1);
        let nexus: std::vec::Vec<u8> = (0..2711).map(|i| (i * 13) as u8).collect();
        let mut b = Backup::from_settings(
            7,
            0x3D4E_5F9F,
            &owner,
            &config,
            &channels,
            &[0xAB; BONDS_MAX],
            &[1, 2, 3, 4, 5, 6, 7, 8],
            &nexus,
        )
        .unwrap();
        b.settings.owner.role = b.settings.device.role;
        b.settings.owner.public_key = b.settings.security.public_key.clone();
        b
    }

    extern crate std;

    #[test]
    fn the_largest_backup_fits_the_page_and_round_trips() {
        let backup = full();
        let mut page = [0u8; PAGE_LEN];
        let len = backup.encode(&mut page).unwrap();
        assert_eq!(
            len,
            HEADER_LEN + FIXED_LEN + 2 + 2711 + 2 + 8,
            "layout size"
        );
        assert!(page[len..].iter().all(|&byte| byte == 0xFF));
        assert_eq!(Backup::decode(&page).unwrap(), backup);
    }

    #[test]
    fn damage_is_detected_not_restored() {
        let mut page = [0u8; PAGE_LEN];
        let len = full().encode(&mut page).unwrap();
        // One flipped bit anywhere in the record: CRC.
        for at in [HEADER_LEN, 200, len - 1] {
            let mut bad = page;
            bad[at] ^= 0x01;
            assert_eq!(Backup::decode(&bad), Err(BackupError::Crc), "at {at}");
        }
        // Erased flash, another magic, another version.
        assert_eq!(
            Backup::decode(&[0xFF; PAGE_LEN]),
            Err(BackupError::NoBackup)
        );
        let mut other = page;
        other[4] = 9;
        assert_eq!(Backup::decode(&other), Err(BackupError::Version(9)));
        // A length past the page.
        let mut long = page;
        long[6..8].copy_from_slice(&(PAGE_LEN as u16).to_le_bytes());
        assert_eq!(Backup::decode(&long), Err(BackupError::Length));
    }

    #[test]
    fn a_minimal_node_round_trips_and_applies() {
        let owner = User::default();
        let config = LocalConfig::default();
        let channels = ChannelFile::default();
        let backup =
            Backup::from_settings(1, 42, &owner, &config, &channels, &[], &[], &[]).unwrap();
        let mut page = [0u8; PAGE_LEN];
        backup.encode(&mut page).unwrap();
        let read = Backup::decode(&page).unwrap();
        assert_eq!(read.settings.node_num, 42);
        assert!(read.nexus_vault.is_empty());
        assert!(!read.settings.node_matches_key());

        // Applying keeps the parts of the config a backup does not hold.
        let mut target = LocalConfig::default();
        target.set_display(Config_::DisplayConfig {
            screen_on_secs: 300,
            ..Config_::DisplayConfig::default()
        });
        full().settings.apply_to(&mut target);
        assert_eq!(target.display().unwrap().screen_on_secs, 300);
        assert_eq!(target.lora().unwrap().tx_power, -8);
        assert_eq!(
            target.security().unwrap().private_key.as_slice(),
            &[0x22; 32]
        );
    }

    #[test]
    fn the_node_number_check_uses_crc32_of_the_key() {
        let mut backup = full();
        backup.settings.node_num =
            crate::nexus_vault::crc32_ieee(&backup.settings.security.public_key);
        assert!(backup.settings.node_matches_key());
        backup.settings.node_num ^= 1;
        assert!(!backup.settings.node_matches_key());
    }

    #[test]
    fn growing_vaults_use_the_free_space_and_never_cut() {
        let base = full();
        let nexus = base.nexus_vault.clone();
        let with_oxi = |len: usize| {
            let oxi: std::vec::Vec<u8> = (0..len).map(|i| i as u8).collect();
            Backup {
                oxi_vault: Vec::from_slice(&oxi).unwrap(),
                ..base.clone()
            }
        };
        // Today's Nexus vault leaves 3096 - 2711 = 385 bytes for Oxi.
        let mut page = [0u8; PAGE_LEN];
        let fits = with_oxi(385);
        assert_eq!(fits.encode(&mut page).unwrap(), PAGE_LEN);
        let read = Backup::decode(&page).unwrap();
        assert_eq!(read, fits);
        assert!(!read.oxi_left_out && !read.nexus_left_out);

        // One byte more: the Oxi vault is left out and flagged, not cut.
        let too_big = with_oxi(386);
        too_big.encode(&mut page).unwrap();
        let read = Backup::decode(&page).unwrap();
        assert!(read.oxi_left_out);
        assert!(read.oxi_vault.is_empty());
        assert_eq!(read.nexus_vault, nexus);
        assert_eq!(read.settings.channels, base.settings.channels);
        assert_eq!(read.settings.security, base.settings.security);

        // A Nexus vault grown into all the space: it is kept, Oxi left out.
        let big: std::vec::Vec<u8> = (0..VAULT_SPACE).map(|i| i as u8).collect();
        let grown = Backup {
            nexus_vault: Vec::from_slice(&big).unwrap(),
            ..base.clone()
        };
        grown.encode(&mut page).unwrap();
        let read = Backup::decode(&page).unwrap();
        assert_eq!(read.nexus_vault.len(), VAULT_SPACE);
        assert!(read.oxi_left_out && !read.nexus_left_out);
    }

    #[test]
    fn settings_with_extras_encode_the_same_page_as_a_whole_backup() {
        let backup = full();
        let mut whole = [0u8; PAGE_LEN];
        let mut parts = [0u8; PAGE_LEN];
        let len = backup.encode(&mut whole).unwrap();
        assert_eq!(
            backup.settings.encode_with(backup.extras(), &mut parts),
            Ok(len)
        );
        assert_eq!(whole, parts);

        // Sections too large to keep: left out and flagged the same way.
        let bonds = [1u8; BONDS_MAX + 1];
        let nexus = [2u8; NEXUS_MAX + 1];
        let oxi = [3u8; OXI_MAX + 1];
        let left_out = Backup {
            settings: backup.settings.clone(),
            bonds_left_out: true,
            nexus_left_out: true,
            oxi_left_out: true,
            ..Backup::default()
        };
        let len = left_out.encode(&mut whole).unwrap();
        let extras = Extras {
            bonds: &bonds,
            nexus_vault: &nexus,
            oxi_vault: &oxi,
        };
        assert_eq!(backup.settings.encode_with(extras, &mut parts), Ok(len));
        assert_eq!(whole, parts);
    }

    #[test]
    fn the_settings_and_extras_read_from_the_page_match_a_full_decode() {
        let mut page = [0u8; PAGE_LEN];
        let minimal = Backup {
            settings: Settings {
                node_num: 7,
                ..Settings::default()
            },
            ..Backup::default()
        };
        for backup in [full(), minimal] {
            page.fill(0xFF);
            backup.encode(&mut page).unwrap();
            let decoded = Backup::decode(&page).unwrap();
            assert_eq!(Backup::decode_extras(&page).unwrap(), decoded.extras());
            assert_eq!(Settings::decode(&page).unwrap(), decoded.settings);
        }
        // Damage is caught the same way.
        let mut damaged = page;
        damaged[HEADER_LEN + EXTRAS_AT] ^= 1;
        assert_eq!(Backup::decode_extras(&damaged), Err(BackupError::Crc));
        assert_eq!(Settings::decode(&damaged), Err(BackupError::Crc));
        assert_eq!(
            Backup::decode_extras(&[0xFF; PAGE_LEN]),
            Err(BackupError::NoBackup)
        );
    }

    #[test]
    fn an_oxi_vault_longer_than_this_firmware_keeps_comes_back_empty() {
        // Written by a newer firmware: no Nexus vault and a 608-byte Oxi
        // vault (OXI_MAX is 512). Built from a 600-byte Nexus vault and the
        // 8-byte Oxi one by turning both into one Oxi vault.
        let base = Backup {
            nexus_vault: Vec::from_slice(&[9u8; 600]).unwrap(),
            ..full()
        };
        assert_eq!(base.oxi_vault.len(), 8);
        let mut page = [0xFFu8; PAGE_LEN];
        let len = base.encode(&mut page).unwrap();
        let nexus_len_at = HEADER_LEN + EXTRAS_AT + 2 + BONDS_MAX;
        page[nexus_len_at..nexus_len_at + 2].copy_from_slice(&0u16.to_le_bytes());
        page[nexus_len_at + 2..nexus_len_at + 4].copy_from_slice(&608u16.to_le_bytes());
        page[nexus_len_at + 4..nexus_len_at + 612].fill(9);
        assert_eq!(nexus_len_at + 612, len);
        let crc = crate::nexus_vault::crc32_ieee(&page[HEADER_LEN..len]);
        page[12..16].copy_from_slice(&crc.to_le_bytes());

        let decoded = Backup::decode(&page).unwrap();
        assert!(decoded.oxi_left_out && decoded.oxi_vault.is_empty());
        let extras = Backup::decode_extras(&page).unwrap();
        assert_eq!(extras, decoded.extras());
        assert!(extras.nexus_vault.is_empty() && extras.oxi_vault.is_empty());
    }

    #[test]
    fn a_vault_from_settings_too_large_for_this_firmware_is_flagged() {
        let huge = [7u8; OXI_MAX + 1];
        let backup = Backup::from_settings(
            1,
            2,
            &User::default(),
            &LocalConfig::default(),
            &ChannelFile::default(),
            &[],
            &huge,
            &[],
        )
        .unwrap();
        assert!(backup.oxi_left_out && backup.oxi_vault.is_empty());
        let mut page = [0u8; PAGE_LEN];
        backup.encode(&mut page).unwrap();
        assert!(Backup::decode(&page).unwrap().oxi_left_out);
    }

    #[test]
    fn too_many_bonds_or_an_odd_enum_never_fail_the_backup() {
        let too_many = [0x5Au8; BONDS_MAX + 34];
        let mut config = LocalConfig::default();
        config.set_device(Config_::DeviceConfig {
            role: (-3).into(),
            ..Config_::DeviceConfig::default()
        });
        let backup = Backup::from_settings(
            1,
            77,
            &User::default(),
            &config,
            &ChannelFile::default(),
            &too_many,
            &[],
            &[],
        )
        .unwrap();
        let mut page = [0u8; PAGE_LEN];
        backup.encode(&mut page).unwrap();
        let read = Backup::decode(&page).unwrap();
        assert_eq!(read.settings.node_num, 77);
        assert!(read.bonds_left_out && read.bonds.is_empty());
        assert!(read.settings.fields_defaulted);
        assert_eq!(read.settings.device.role.0, 0);
    }
}
