// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `/nexus.bin`, the C++ Nexus settings vault.
//!
//! C++ stores the vault as one packed little-endian `NexusVault` struct
//! followed by a CRC-32. Each version from 65 to 77 appended fields at the
//! end. OxiMesh keeps the whole v77 image as bytes and reads or writes single
//! fields at their C++ offsets, so every field it does not use yet survives a
//! load and save unchanged.
//!
//! Loading follows C++ `decodeVault`: the magic must be `JenT`, the version
//! 65..=77 but not 76, the size must match that version, and the CRC must
//! match. Fields newer than the file's version read as zero, except the v77
//! per-SF relay overrides, which read as unset (C++ `loadVault`). Saving
//! writes v77, as C++ `saveVault` does, or v78 with a tier split set.
//!
//! Version 76 is never read or written (Nexus 2.8.301): another firmware
//! saves its own v76 layout with the same magic and CRC, so its bytes would
//! otherwise be read as ours.

/// Vault version OxiMesh writes (C++ `saveVault`)
/// while no [`fields::TIER_SPLIT`] is set, so firmware that knows only v77
/// still reads it.
pub const VERSION: u32 = 77;
/// Vault version OxiMesh writes with a tier split set.
pub const VERSION_SPLIT: u32 = 78;
/// The oldest vault version read (C++ `NEXUS_VAULT_MIN_VERSION`).
pub const MIN_VERSION: u32 = 65;
/// The newest vault version read. A newer vault may not be compatible, so
/// it is ignored, never guessed at (C++ does the same).
pub const MAX_VERSION: u32 = VERSION_SPLIT;

/// Bytes of a v78 vault before its CRC.
pub const PAYLOAD_LEN: usize = 2739;

/// Bytes of a v78 vault file, CRC included; a v77 one is 16 shorter.
pub const FILE_LEN: usize = PAYLOAD_LEN + 4;

const MAGIC: &[u8; 4] = b"JenT";

/// An unset per-SF relay override (C++ `SfRelayPolicy::UNSET`).
pub const SF_UNSET: u8 = 0xFF;

/// Where a field sits in the vault: byte offset and length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// Offset from the start of the vault.
    pub offset: usize,
    /// Length in bytes.
    pub len: usize,
}

const fn field(offset: usize, len: usize) -> Field {
    Field { offset, len }
}

/// Every `NexusVault` field, at the offsets g++ computes for the C++ struct
/// in `NexusModule.h` (v2.8.202). Each constant is the C++ field of the same
/// name; see the C++ comments there for what the field means.
#[allow(missing_docs)]
pub mod fields {
    use super::{field, Field};

    pub const MAGIC: Field = field(0, 4);
    pub const VERSION: Field = field(4, 4);
    pub const DROP_MASK: Field = field(8, 8);
    pub const PING_MASK: Field = field(16, 2);
    pub const JENTAG_ENABLED: Field = field(18, 1);
    pub const JENTAG_KEY: Field = field(19, 28);
    /// 4 group names, 8 bytes each.
    pub const GROUPS: Field = field(47, 32);
    pub const HOP_MASK_ACTIVE: Field = field(79, 1);
    pub const HOP_MASK_START: Field = field(80, 1);
    pub const HOP_MASK_LIMIT: Field = field(81, 1);
    pub const M_S: Field = field(82, 1);
    pub const CLIENT_ALWAYS: Field = field(83, 1);
    pub const BASE_TEXTS: Field = field(84, 1);
    pub const R_S_MODE: Field = field(85, 1);
    pub const R_S_ID: Field = field(86, 1);
    /// 4 secondary admin keys, 32 bytes each.
    pub const SECONDARY_KEYS: Field = field(87, 128);
    /// 16 node numbers.
    pub const CH_WHITELIST: Field = field(215, 64);
    /// 16 node numbers.
    pub const CH_BLACKLIST: Field = field(279, 64);
    pub const DM_FORWARD: Field = field(343, 1);
    pub const V11_ID: Field = field(344, 4);
    pub const V11_MODE: Field = field(348, 1);
    pub const T_S_MODE: Field = field(349, 1);
    pub const T_S_ID: Field = field(350, 4);
    /// 8 cron entries of 74 bytes (active, mode, value, last_run, command[64]).
    pub const CRON_TABLE: Field = field(354, 592);
    pub const CUSTOM_PPING_ACTIVE: Field = field(946, 1);
    pub const PPING_HEADER: Field = field(947, 64);
    pub const TRACE_ALERT: Field = field(1011, 1);
    pub const TRACE_ALERT_MODE: Field = field(1012, 1);
    pub const TRUSTED_CH_ACTIVE: Field = field(1013, 2);
    /// 2 trusted channel names, 16 bytes each.
    pub const TRUSTED_CH_NAMES: Field = field(1015, 32);
    pub const META_ALERT: Field = field(1047, 1);
    pub const META_ALERT_MODE: Field = field(1048, 1);
    pub const SKIP_SKIP_HANDLE: Field = field(1049, 1);
    pub const OUT_DROP_MASK: Field = field(1050, 8);
    pub const NEXUS_IGNORE_COUNT: Field = field(1058, 2);
    /// 64 node numbers.
    pub const NEXUS_IGNORE_LIST: Field = field(1060, 256);
    pub const ZERO_HOP_CONFIG: Field = field(1316, 1);
    pub const ZERO_HOP_MASK: Field = field(1317, 32);
    pub const RELAY_DROP_MASK: Field = field(1349, 32);
    pub const IGNORE_DUPE_RELAY_MASK: Field = field(1381, 32);
    pub const MQTT_OVERRIDE_MODE: Field = field(1413, 1);
    pub const INA_LEGACY_MATH: Field = field(1414, 1);
    pub const B_S_ACTIVE: Field = field(1415, 1);
    pub const B_S_OFFSET: Field = field(1416, 4);
    pub const RL_TEXT_LIMIT: Field = field(1420, 2);
    pub const RL_TRACE_LIMIT: Field = field(1422, 2);
    pub const RL_OTHER_LIMIT: Field = field(1424, 2);
    pub const RL_NODEINFO_LIMIT: Field = field(1426, 2);
    pub const RL_POSITION_LIMIT: Field = field(1428, 2);
    pub const RL_TELEMETRY_LIMIT: Field = field(1430, 2);
    pub const RL_PRIVATE_LIMIT: Field = field(1432, 2);
    pub const INVALID_MASK: Field = field(1434, 4);
    /// 16 aliases of 9 bytes (node number, name[5]).
    pub const ALIASES: Field = field(1438, 144);
    /// 4 macros of 140 bytes (name[12], command[128]).
    pub const MACROS: Field = field(1582, 560);
    /// 8 hop masks of 3 bytes (active, start, limit).
    pub const PER_CH_HOPMASK: Field = field(2142, 24);
    /// 5 hop masks of 3 bytes: NI, TL, PO, TR, TX.
    pub const PER_PORT_HOPMASK: Field = field(2166, 15);
    pub const T_M: Field = field(2181, 1);
    pub const S_O_ACTIVE: Field = field(2182, 1);
    pub const S_O_VALUE: Field = field(2183, 4);
    pub const PREAMBLE_OVERRIDE: Field = field(2187, 2);
    pub const GPIO_WATCH_MASK: Field = field(2189, 8);
    /// 8 signatures of 18 bytes (bytes[16], len, type).
    pub const SIGNATURES: Field = field(2197, 144);
    pub const SYNCWORD_OVERRIDE: Field = field(2341, 1);
    pub const PING_EMOJI_MODE: Field = field(2342, 1);
    pub const FREEZE_FLAGS: Field = field(2343, 1);
    pub const BROADCAST_DELAY_MAX_S: Field = field(2344, 2);
    /// v65.
    pub const NEXUS_SECURITY_BITMASK: Field = field(2346, 4);
    /// v66.
    pub const FEATURES_MASK: Field = field(2350, 8);
    /// v67.
    pub const NEXUS_VARIANT_BITS: Field = field(2358, 8);
    /// v68: 4 rules of 38 bytes.
    pub const VOLT_RULES: Field = field(2366, 152);
    /// v69.
    pub const SPLIT_CONFIG: Field = field(2518, 12);
    /// v70: `nexus::MultiSFConfig`.
    pub const MULTI_SF: Field = field(2530, 25);
    /// v71.
    pub const JEN_CONFIG: Field = field(2555, 8);
    /// v72.
    pub const JEN_REGIONS: Field = field(2563, 100);
    /// v73.
    pub const TIER_CHANNELS: Field = field(2663, 36);
    /// v74.
    pub const JEN_ADVERT: Field = field(2699, 4);
    /// v75.
    pub const JEN_FLOOD: Field = field(2703, 4);
    /// v77: relay role per SF (index 0 = SF5 .. 7 = SF12; 0xFF = the
    /// general role), then the rebroadcast mode per SF the same way.
    pub const SF_RELAY: Field = field(2707, 16);
    /// v78 (OxiMesh, Jenny 2026-12-23): relays between TIER tiers,
    /// `oximesh_hybrid::multi_sf::TierSplits`; all zero is off.
    pub const TIER_SPLIT: Field = field(2723, 16);
}

/// Why a vault file was rejected; the texts are C++ `decodeVault`'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultError {
    /// Empty, too short or longer than a v78 vault.
    InvalidSize,
    /// Does not start with `JenT`.
    BadMagic,
    /// A version older than [`MIN_VERSION`].
    UnsupportedVersion,
    /// A version newer than [`MAX_VERSION`] (it is ignored, not read).
    NewerVersion(u32),
    /// Version 76, another firmware's layout (C++ rejects it too).
    ForeignV76,
    /// The size does not match the version.
    SizeMismatch,
    /// The stored CRC does not match the contents.
    CrcMismatch,
}

impl VaultError {
    /// The reason C++ prints for this rejection.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::InvalidSize => "invalid size or short read",
            Self::BadMagic => "bad magic",
            Self::UnsupportedVersion => "unsupported version",
            Self::NewerVersion(_) => "newer than this firmware",
            Self::ForeignV76 => "v76 is another firmware's format",
            Self::SizeMismatch => "size does not match version",
            Self::CrcMismatch => "CRC mismatch",
        }
    }
}

/// A Nexus vault in the v78 layout.
#[derive(Clone, PartialEq, Eq)]
pub struct NexusVault {
    bytes: [u8; PAYLOAD_LEN],
}

impl Default for NexusVault {
    /// The vault C++ Nexus saves before any Nexus setting is changed: its RAM
    /// defaults. Every field not set here is zero. Checked against a vault a
    /// freshly flashed C++ Wio saved (`tests/golden_vault.rs`).
    fn default() -> Self {
        let mut vault = Self::ZEROED;
        vault.set_defaults();
        vault
    }
}

impl NexusVault {
    /// Every byte zero: not a valid vault until [`NexusVault::set_defaults`]
    /// or [`NexusVault::load`]. Lets a caller build the vault in place.
    pub const ZEROED: Self = Self {
        bytes: [0; PAYLOAD_LEN],
    };

    /// [`NexusVault::default`] in place, over a zeroed vault.
    pub fn set_defaults(&mut self) {
        let vault = self;
        vault.set_bytes(fields::MAGIC, MAGIC);
        vault.set_u32(fields::VERSION, VERSION);
        // Public ping answered on channel 0 (bit 1), with the bitmask (bit 12).
        vault.set_u16(fields::PING_MASK, (1 << 1) | (1 << 12));
        vault.set_u8(fields::HOP_MASK_START, 3);
        vault.set_u8(fields::HOP_MASK_LIMIT, 3);
        vault.set_u8(fields::M_S, 0xFF); // int8 -1
        vault.set_u8(fields::TRACE_ALERT_MODE, 2);
        vault.set_u8(fields::META_ALERT_MODE, 2);
        vault.set_u16(fields::BROADCAST_DELAY_MAX_S, 5);
        // rnode_mode OFF, TCP on, BLE on, SF5, JenCore off, relay on, 3-byte path hash.
        vault.set_bytes(fields::JEN_CONFIG, &[0, 1, 1, 5, 0, 1, 3, 0]);
        // jen_regions.allow_unscoped.
        vault.bytes[fields::JEN_REGIONS.offset + 2] = 1;
        // MeshCore flood limits: max hops, max unscoped, max advert.
        vault.set_bytes(fields::JEN_FLOOD, &[64, 64, 8, 0]);
        // No per-SF relay overrides.
        vault.set_bytes(fields::SF_RELAY, &[SF_UNSET; 16]);
    }
}

impl NexusVault {
    /// Reads a vault file, accepting [`MIN_VERSION`] to [`MAX_VERSION`] like
    /// C++; a newer one is [`VaultError::NewerVersion`].
    pub fn decode(file: &[u8]) -> Result<Self, VaultError> {
        let mut vault = Self::ZEROED;
        vault.load(file)?;
        Ok(vault)
    }

    /// [`NexusVault::decode`] into this vault, in place: no 2.7 KB vault on
    /// the stack. Every check runs before anything is written, so on an
    /// error this vault is unchanged.
    pub fn load(&mut self, file: &[u8]) -> Result<(), VaultError> {
        if file.len() < 12 {
            return Err(VaultError::InvalidSize);
        }
        if &file[..4] != MAGIC {
            return Err(VaultError::BadMagic);
        }
        let version = u32::from_le_bytes(file[4..8].try_into().expect("4 bytes"));
        if version > MAX_VERSION {
            return Err(VaultError::NewerVersion(version));
        }
        if file.len() > FILE_LEN {
            return Err(VaultError::InvalidSize);
        }
        if version == 76 {
            return Err(VaultError::ForeignV76);
        }
        let payload_len = payload_len(version).ok_or(VaultError::UnsupportedVersion)?;
        if file.len() != payload_len + 4 {
            return Err(VaultError::SizeMismatch);
        }
        let (payload, stored) = file.split_at(payload_len);
        if crc32(payload) != u32::from_le_bytes(stored.try_into().expect("4 bytes")) {
            return Err(VaultError::CrcMismatch);
        }
        // Fields added after this version stay zero, as in C++.
        self.bytes[..payload_len].copy_from_slice(payload);
        self.bytes[payload_len..].fill(0);
        // Before v77 there were no per-SF overrides: unset, not role 0.
        if version < 77 {
            self.set_bytes(fields::SF_RELAY, &[SF_UNSET; 16]);
        }
        Ok(())
    }

    /// The version the vault is saved as.
    pub fn save_version(&self) -> u32 {
        if self.bytes(fields::TIER_SPLIT).iter().any(|&byte| byte != 0) {
            VERSION_SPLIT
        } else {
            VERSION
        }
    }

    /// Bytes of the file [`Self::encode`] makes.
    pub fn save_len(&self) -> usize {
        payload_len(self.save_version()).unwrap_or(PAYLOAD_LEN) + 4
    }

    /// The vault as a file with its CRC: v78 with a tier split set, else v77.
    pub fn encode(&self) -> heapless::Vec<u8, FILE_LEN> {
        let version = self.save_version();
        let len = self.save_len() - 4;
        let mut file = heapless::Vec::new();
        // Never too long: FILE_LEN is the longest version's.
        let _ = file.extend_from_slice(&self.bytes[..len]);
        file[4..8].copy_from_slice(&version.to_le_bytes());
        let crc = crc32(&file);
        let _ = file.extend_from_slice(&crc.to_le_bytes());
        file
    }

    /// The version the vault was read as (77 or 78 once saved).
    pub fn version(&self) -> u32 {
        self.u32(fields::VERSION)
    }

    /// A field's raw bytes.
    pub fn bytes(&self, field: Field) -> &[u8] {
        &self.bytes[field.offset..field.offset + field.len]
    }

    /// Overwrites a field. `value` must be exactly the field's length.
    pub fn set_bytes(&mut self, field: Field, value: &[u8]) {
        self.bytes[field.offset..field.offset + field.len].copy_from_slice(value);
    }

    /// A one-byte field.
    pub fn u8(&self, field: Field) -> u8 {
        self.bytes(field)[0]
    }

    /// A little-endian two-byte field.
    pub fn u16(&self, field: Field) -> u16 {
        u16::from_le_bytes(self.bytes(field).try_into().expect("2-byte field"))
    }

    /// A little-endian four-byte field.
    pub fn u32(&self, field: Field) -> u32 {
        u32::from_le_bytes(self.bytes(field).try_into().expect("4-byte field"))
    }

    /// A little-endian eight-byte field.
    pub fn u64(&self, field: Field) -> u64 {
        u64::from_le_bytes(self.bytes(field).try_into().expect("8-byte field"))
    }

    /// Sets a one-byte field.
    pub fn set_u8(&mut self, field: Field, value: u8) {
        self.set_bytes(field, &[value]);
    }

    /// Sets a two-byte field.
    pub fn set_u16(&mut self, field: Field, value: u16) {
        self.set_bytes(field, &value.to_le_bytes());
    }

    /// Sets a four-byte field.
    pub fn set_u32(&mut self, field: Field, value: u32) {
        self.set_bytes(field, &value.to_le_bytes());
    }

    /// Sets an eight-byte field.
    pub fn set_u64(&mut self, field: Field, value: u64) {
        self.set_bytes(field, &value.to_le_bytes());
    }
}

impl core::fmt::Debug for NexusVault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // The vault holds keys; print only what identifies it.
        f.debug_struct("NexusVault")
            .field("version", &self.version())
            .finish_non_exhaustive()
    }
}

/// Payload bytes (before the CRC) of each version C++ accepts.
fn payload_len(version: u32) -> Option<usize> {
    let end_of = |field: Field| field.offset;
    Some(match version {
        65 => end_of(fields::FEATURES_MASK),
        66 => end_of(fields::NEXUS_VARIANT_BITS),
        67 => end_of(fields::VOLT_RULES),
        68 => end_of(fields::SPLIT_CONFIG),
        69 => end_of(fields::MULTI_SF),
        70 => end_of(fields::JEN_CONFIG),
        71 => end_of(fields::JEN_REGIONS),
        72 => end_of(fields::TIER_CHANNELS),
        73 => end_of(fields::JEN_ADVERT),
        74 => end_of(fields::JEN_FLOOD),
        75 => end_of(fields::SF_RELAY),
        77 => end_of(fields::TIER_SPLIT),
        78 => PAYLOAD_LEN,
        _ => return None,
    })
}

/// CRC-32 (IEEE, reflected), as C++ `meshtastic::nexus::crc32`; also the
/// Oxi Backup's and 2.8's node number from a public key.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    crc32(data)
}

/// CRC-32 (IEEE, reflected), as C++ `meshtastic::nexus::crc32`.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_tile_the_vault_without_gaps() {
        let all = [
            fields::MAGIC,
            fields::VERSION,
            fields::DROP_MASK,
            fields::PING_MASK,
            fields::JENTAG_ENABLED,
            fields::JENTAG_KEY,
            fields::GROUPS,
            fields::HOP_MASK_ACTIVE,
            fields::HOP_MASK_START,
            fields::HOP_MASK_LIMIT,
            fields::M_S,
            fields::CLIENT_ALWAYS,
            fields::BASE_TEXTS,
            fields::R_S_MODE,
            fields::R_S_ID,
            fields::SECONDARY_KEYS,
            fields::CH_WHITELIST,
            fields::CH_BLACKLIST,
            fields::DM_FORWARD,
            fields::V11_ID,
            fields::V11_MODE,
            fields::T_S_MODE,
            fields::T_S_ID,
            fields::CRON_TABLE,
            fields::CUSTOM_PPING_ACTIVE,
            fields::PPING_HEADER,
            fields::TRACE_ALERT,
            fields::TRACE_ALERT_MODE,
            fields::TRUSTED_CH_ACTIVE,
            fields::TRUSTED_CH_NAMES,
            fields::META_ALERT,
            fields::META_ALERT_MODE,
            fields::SKIP_SKIP_HANDLE,
            fields::OUT_DROP_MASK,
            fields::NEXUS_IGNORE_COUNT,
            fields::NEXUS_IGNORE_LIST,
            fields::ZERO_HOP_CONFIG,
            fields::ZERO_HOP_MASK,
            fields::RELAY_DROP_MASK,
            fields::IGNORE_DUPE_RELAY_MASK,
            fields::MQTT_OVERRIDE_MODE,
            fields::INA_LEGACY_MATH,
            fields::B_S_ACTIVE,
            fields::B_S_OFFSET,
            fields::RL_TEXT_LIMIT,
            fields::RL_TRACE_LIMIT,
            fields::RL_OTHER_LIMIT,
            fields::RL_NODEINFO_LIMIT,
            fields::RL_POSITION_LIMIT,
            fields::RL_TELEMETRY_LIMIT,
            fields::RL_PRIVATE_LIMIT,
            fields::INVALID_MASK,
            fields::ALIASES,
            fields::MACROS,
            fields::PER_CH_HOPMASK,
            fields::PER_PORT_HOPMASK,
            fields::T_M,
            fields::S_O_ACTIVE,
            fields::S_O_VALUE,
            fields::PREAMBLE_OVERRIDE,
            fields::GPIO_WATCH_MASK,
            fields::SIGNATURES,
            fields::SYNCWORD_OVERRIDE,
            fields::PING_EMOJI_MODE,
            fields::FREEZE_FLAGS,
            fields::BROADCAST_DELAY_MAX_S,
            fields::NEXUS_SECURITY_BITMASK,
            fields::FEATURES_MASK,
            fields::NEXUS_VARIANT_BITS,
            fields::VOLT_RULES,
            fields::SPLIT_CONFIG,
            fields::MULTI_SF,
            fields::JEN_CONFIG,
            fields::JEN_REGIONS,
            fields::TIER_CHANNELS,
            fields::JEN_ADVERT,
            fields::JEN_FLOOD,
            fields::SF_RELAY,
            fields::TIER_SPLIT,
        ];
        let mut next = 0;
        for field in all {
            assert_eq!(
                field.offset, next,
                "gap or overlap before offset {}",
                field.offset
            );
            next += field.len;
        }
        assert_eq!(next, PAYLOAD_LEN);
    }

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn a_saved_vault_reads_back_unchanged() {
        let mut vault = NexusVault::default();
        vault.set_u64(fields::DROP_MASK, 0x0123_4567_89AB_CDEF);
        vault.set_u16(fields::BROADCAST_DELAY_MAX_S, 5);
        let file = vault.encode();
        let read = NexusVault::decode(&file).unwrap();
        assert_eq!(read, vault);
        assert_eq!(read.u64(fields::DROP_MASK), 0x0123_4567_89AB_CDEF);
        assert_eq!(read.version(), 77);
    }

    fn end_of_v75() -> usize {
        payload_len(75).unwrap()
    }

    /// A vault of an older version, as C++ of that version wrote it.
    fn older_file(version: u32) -> heapless::Vec<u8, FILE_LEN> {
        let mut vault = NexusVault::default();
        vault.set_u32(fields::VERSION, version);
        vault.set_u64(fields::FEATURES_MASK, 0x55);
        vault.set_bytes(fields::JEN_FLOOD, &[64, 64, 8, 0]);
        let len = payload_len(version).unwrap();
        let mut file = heapless::Vec::new();
        file.extend_from_slice(&vault.bytes[..len]).unwrap();
        file.extend_from_slice(&crc32(&vault.bytes[..len]).to_le_bytes())
            .unwrap();
        file
    }

    #[test]
    fn an_older_vault_loads_with_newer_fields_zero() {
        let read = NexusVault::decode(&older_file(74)).unwrap();
        assert_eq!(read.version(), 74);
        assert_eq!(read.u64(fields::FEATURES_MASK), 0x55);
        assert_eq!(read.bytes(fields::JEN_FLOOD), &[0, 0, 0, 0]);
        // No per-SF override yet: unset, not role CLIENT (0).
        assert_eq!(read.bytes(fields::SF_RELAY), &[SF_UNSET; 16]);
        // Saving upgrades it to v77.
        let upgraded = NexusVault::decode(&read.encode()).unwrap();
        assert_eq!(upgraded.version(), 77);
        assert_eq!(upgraded.u64(fields::FEATURES_MASK), 0x55);
        assert_eq!(upgraded.bytes(fields::SF_RELAY), &[SF_UNSET; 16]);

        // A v75 vault (Nexus 2.8.202) keeps its MeshCore flood limits.
        let read = NexusVault::decode(&older_file(75)).unwrap();
        assert_eq!(read.bytes(fields::JEN_FLOOD), &[64, 64, 8, 0]);
        assert_eq!(read.bytes(fields::SF_RELAY), &[SF_UNSET; 16]);

        let read = NexusVault::decode(&older_file(65)).unwrap();
        assert_eq!(read.u64(fields::FEATURES_MASK), 0);
    }

    #[test]
    fn load_replaces_the_whole_vault_or_leaves_it_alone() {
        let mut changed = NexusVault::default();
        changed.set_u64(fields::FEATURES_MASK, 0x55);
        let file = changed.encode();

        // A v65 file over a changed vault: as decode, nothing left behind.
        let mut vault = changed.clone();
        vault.load(&older_file(65)).unwrap();
        assert_eq!(vault, NexusVault::decode(&older_file(65)).unwrap());

        // A bad file changes nothing.
        let mut bad = file.clone();
        bad[0] = b'X';
        assert_eq!(vault.load(&bad), Err(VaultError::BadMagic));
        assert_eq!(vault, NexusVault::decode(&older_file(65)).unwrap());

        vault.load(&file).unwrap();
        assert_eq!(vault, changed);
    }

    #[test]
    fn bad_files_are_rejected_with_the_cpp_reasons() {
        let good = NexusVault::default().encode();

        assert_eq!(NexusVault::decode(&good[..8]), Err(VaultError::InvalidSize));

        let mut bad = good.clone();
        bad[0] = b'X';
        assert_eq!(NexusVault::decode(&bad), Err(VaultError::BadMagic));

        let mut bad = good.clone();
        bad[4] = 64;
        assert_eq!(
            NexusVault::decode(&bad),
            Err(VaultError::UnsupportedVersion)
        );

        assert_eq!(
            NexusVault::decode(&older_file(74)[..payload_len(74).unwrap() + 2]),
            Err(VaultError::SizeMismatch)
        );

        let mut bad = good.clone();
        bad[100] ^= 1;
        assert_eq!(NexusVault::decode(&bad), Err(VaultError::CrcMismatch));
        assert_eq!(VaultError::CrcMismatch.reason(), "CRC mismatch");
    }

    #[test]
    fn only_versions_min_to_max_are_read_a_newer_one_is_ignored() {
        let current = NexusVault::default().encode();
        assert!(NexusVault::decode(&current).is_ok());

        // A v79 vault, longer than v78 and with a valid CRC: newer, ignored,
        // never guessed at.
        let mut newer = alloc::vec::Vec::from(&current[..current.len() - 4]);
        newer[4..8].copy_from_slice(&79u32.to_le_bytes());
        newer.extend_from_slice(&[0xAB; 40]);
        let crc = crc32(&newer);
        newer.extend_from_slice(&crc.to_le_bytes());
        assert_eq!(
            NexusVault::decode(&newer),
            Err(VaultError::NewerVersion(79))
        );
        // Even one as short as v77.
        let mut same_size = current.clone();
        same_size[4..8].copy_from_slice(&79u32.to_le_bytes());
        assert_eq!(
            NexusVault::decode(&same_size),
            Err(VaultError::NewerVersion(79))
        );
        // v76 is another firmware's layout: rejected whatever its size and
        // CRC, with C++'s reason.
        for len in [end_of_v75(), current.len() - 4] {
            let mut foreign = alloc::vec::Vec::from(&current[..len]);
            foreign[4..8].copy_from_slice(&76u32.to_le_bytes());
            let crc = crc32(&foreign);
            foreign.extend_from_slice(&crc.to_le_bytes());
            assert_eq!(NexusVault::decode(&foreign), Err(VaultError::ForeignV76));
        }
        assert_eq!(
            VaultError::ForeignV76.reason(),
            "v76 is another firmware's format"
        );
        // Older than the oldest known: not read either.
        let mut older = current;
        older[4..8].copy_from_slice(&(MIN_VERSION - 1).to_le_bytes());
        assert_eq!(
            NexusVault::decode(&older),
            Err(VaultError::UnsupportedVersion)
        );
    }

    #[test]
    fn a_tier_split_makes_it_v78_and_clearing_it_v77_again() {
        let mut vault = NexusVault::default();
        assert_eq!(vault.encode().len(), FILE_LEN - 16);
        vault.set_bytes(
            fields::TIER_SPLIT,
            &[1, 0x76, 1, 0x85, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        let file = vault.encode();
        assert_eq!((file.len(), file[4]), (FILE_LEN, 78));
        let mut read = NexusVault::decode(&file).unwrap();
        assert_eq!(read.version(), 78);
        assert_eq!(&read.bytes(fields::TIER_SPLIT)[..4], &[1, 0x76, 1, 0x85]);
        read.set_bytes(fields::TIER_SPLIT, &[0; 16]);
        assert_eq!(read.encode(), NexusVault::default().encode());
        // A v77 file over a split vault leaves no split behind.
        vault.load(&NexusVault::default().encode()).unwrap();
        assert_eq!(vault.bytes(fields::TIER_SPLIT), &[0; 16]);
    }
}
