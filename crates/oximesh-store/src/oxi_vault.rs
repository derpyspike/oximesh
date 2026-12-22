// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `/oximesh.bin`: settings only OxiMesh has, next to the C++ `/nexus.bin`.
//!
//! Laid out like the Nexus vault: a magic, a version, then fixed fields at
//! fixed offsets. New fields go at the end and bump [`VERSION`]; an older,
//! shorter file reads its fields and leaves the new ones at their defaults.
//! From v4 the file ends in a CRC-32 over everything before it; a file whose
//! CRC does not match is not loaded (v1-v3 files have none and still load).
//! The C++ firmware ignores this file, so it survives a trip to C++ and back.

/// File path.
pub const PATH: &str = "/oximesh.bin";
/// Current layout version.
pub const VERSION: u16 = 4;
/// The oldest layout read.
pub const MIN_VERSION: u16 = 1;
/// The newest layout read. A newer file may not be compatible, so it is
/// ignored, never guessed at.
pub const MAX_VERSION: u16 = VERSION;
/// Bytes of the current layout's fields (everything before the CRC).
pub const BODY_LEN: usize = 15;
/// Bytes of the current file: the fields, then the CRC.
pub const LEN: usize = BODY_LEN + CRC_LEN;
/// The trailing CRC-32 (IEEE, little endian) over all bytes before it (v4).
pub const CRC_LEN: usize = 4;
/// The first layout ending in a CRC.
pub const FIRST_CRC_VERSION: u16 = 4;

const MAGIC: &[u8; 4] = b"OXIV";

/// Field offsets.
pub mod fields {
    /// `b"OXIV"`.
    pub const MAGIC: usize = 0;
    /// Layout version, `u16` little endian.
    pub const VERSION: usize = 4;
    /// MQTT RAW uplink: 0 off, 1 uncovered, 2 all (v1).
    pub const MQTT_RAW_MODE: usize = 6;
    /// `AUTOFORMAT OFF`: 1 keeps an unreadable filesystem untouched, 0 (the
    /// default, and what every v1 file holds here) formats it at boot (v1).
    pub const AUTOFORMAT_OFF: usize = 7;
    /// CPU clock in MHz set with `CPU` (80, 160 or 240); 0, the default and
    /// what every v1 file reads as, keeps the board's boot clock (v2).
    pub const CPU_MHZ: usize = 8;
    /// `BATSLEEP`: 1 sends the node to super deep sleep on a flat battery
    /// (C++ low-battery SDS); 0, the default, never (v3).
    pub const BAT_SLEEP: usize = 9;
    /// `WINTER`: 1 sleeps through the daily window below (v3).
    pub const WINTER_ON: usize = 10;
    /// Window start, minutes after local midnight, `u16` little endian (v3).
    pub const WINTER_START: usize = 11;
    /// Window end, minutes after local midnight, `u16` little endian (v3).
    pub const WINTER_END: usize = 13;
}

/// Whether a vault file (absent: the default) asks for AUTOFORMAT.
pub fn autoformat_on(file: Option<&[u8]>) -> bool {
    file.and_then(|file| OxiVault::decode(file).ok())
        .is_none_or(|vault| vault.u8(fields::AUTOFORMAT_OFF) == 0)
}

/// Why a file was not loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Shorter than the header.
    TooShort,
    /// Not an OxiMesh vault.
    BadMagic,
    /// A layout older than [`MIN_VERSION`].
    OlderVersion(u16),
    /// A layout newer than [`MAX_VERSION`] (ignored, not read).
    NewerVersion(u16),
    /// The trailing CRC does not match: the file is damaged.
    BadCrc,
}

/// The vault in RAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OxiVault {
    bytes: [u8; BODY_LEN],
}

impl Default for OxiVault {
    fn default() -> Self {
        let mut bytes = [0u8; BODY_LEN];
        bytes[..4].copy_from_slice(MAGIC);
        bytes[fields::VERSION..fields::VERSION + 2].copy_from_slice(&VERSION.to_le_bytes());
        Self { bytes }
    }
}

impl OxiVault {
    /// Reads a file; fields it does not have keep their defaults.
    pub fn decode(file: &[u8]) -> Result<Self, Error> {
        if file.len() < 6 {
            return Err(Error::TooShort);
        }
        if &file[..4] != MAGIC {
            return Err(Error::BadMagic);
        }
        let version = u16::from_le_bytes([file[4], file[5]]);
        if version > MAX_VERSION {
            return Err(Error::NewerVersion(version));
        }
        if version < MIN_VERSION {
            return Err(Error::OlderVersion(version));
        }
        let body = if version >= FIRST_CRC_VERSION {
            let Some(body_len) = file.len().checked_sub(CRC_LEN).filter(|&len| len >= 6) else {
                return Err(Error::TooShort);
            };
            let (body, crc) = file.split_at(body_len);
            if crate::nexus_vault::crc32_ieee(body).to_le_bytes() != crc {
                return Err(Error::BadCrc);
            }
            body
        } else {
            file
        };
        let mut vault = Self::default();
        let known = body.len().min(BODY_LEN);
        vault.bytes[6..known].copy_from_slice(&body[6..known]);
        Ok(vault)
    }

    /// The file for SAVE, in the current layout: the fields, then the CRC.
    pub fn encode(&self) -> [u8; LEN] {
        let mut file = [0u8; LEN];
        file[..BODY_LEN].copy_from_slice(&self.bytes);
        file[BODY_LEN..]
            .copy_from_slice(&crate::nexus_vault::crc32_ieee(&self.bytes).to_le_bytes());
        file
    }

    /// One byte field.
    pub fn u8(&self, offset: usize) -> u8 {
        self.bytes[offset]
    }

    /// Sets one byte field.
    pub fn set_u8(&mut self, offset: usize, value: u8) {
        self.bytes[offset] = value;
    }

    /// One `u16` field.
    pub fn u16(&self, offset: usize) -> u16 {
        u16::from_le_bytes([self.bytes[offset], self.bytes[offset + 1]])
    }

    /// Sets one `u16` field.
    pub fn set_u16(&mut self, offset: usize, value: u16) {
        self.bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `vault` as an older, CRC-less file: its first `len` bytes with the
    /// version set to `version`.
    fn old_file(vault: &OxiVault, version: u16, len: usize) -> alloc::vec::Vec<u8> {
        let mut file = vault.encode()[..len].to_vec();
        file[fields::VERSION..fields::VERSION + 2].copy_from_slice(&version.to_le_bytes());
        file
    }

    #[test]
    fn round_trips_and_reads_older_shorter_files() {
        let mut vault = OxiVault::default();
        assert_eq!(vault.u8(fields::MQTT_RAW_MODE), 0);
        vault.set_u8(fields::MQTT_RAW_MODE, 2);
        let file = vault.encode();
        assert_eq!(&file[..4], b"OXIV");
        assert_eq!(OxiVault::decode(&file).unwrap(), vault);
        // A header-only file (an older layout) keeps the defaults.
        assert_eq!(
            OxiVault::decode(&old_file(&vault, 1, 6)).unwrap(),
            OxiVault::default()
        );
        // A v1 file (8 bytes) reads with the v2 CPU field at its default.
        let mut v1 = vault.clone();
        v1.set_u8(fields::CPU_MHZ, 80);
        let v1_file = &old_file(&v1, 1, 8);
        assert_eq!(OxiVault::decode(v1_file).unwrap().u8(fields::CPU_MHZ), 0);
        assert_eq!(
            OxiVault::decode(v1_file).unwrap().u8(fields::MQTT_RAW_MODE),
            2
        );
        // u16 fields round-trip; a v2 file (9 bytes) leaves winter off.
        let mut v3 = vault.clone();
        v3.set_u8(fields::WINTER_ON, 1);
        v3.set_u16(fields::WINTER_START, 22 * 60);
        v3.set_u16(fields::WINTER_END, 7 * 60);
        let decoded = OxiVault::decode(&v3.encode()).unwrap();
        assert_eq!(decoded.u16(fields::WINTER_START), 1320);
        assert_eq!(decoded.u16(fields::WINTER_END), 420);
        let v2_file = &old_file(&v3, 2, 9);
        assert_eq!(OxiVault::decode(v2_file).unwrap().u8(fields::WINTER_ON), 0);
        assert_eq!(OxiVault::decode(b"JenT00"), Err(Error::BadMagic));
        assert_eq!(OxiVault::decode(b"OX"), Err(Error::TooShort));
    }

    #[test]
    fn autoformat_is_on_unless_a_vault_turns_it_off() {
        assert!(autoformat_on(None));
        assert!(autoformat_on(Some(b"garbage")));
        let mut vault = OxiVault::default();
        assert!(autoformat_on(Some(&vault.encode())));
        // A header-only (older) file keeps the default.
        assert!(autoformat_on(Some(&old_file(&vault, 1, 6))));
        vault.set_u8(fields::AUTOFORMAT_OFF, 1);
        assert!(!autoformat_on(Some(&vault.encode())));
    }

    #[test]
    fn a_newer_layout_is_ignored_an_older_one_is_not_read() {
        let current = OxiVault::default().encode();
        assert!(OxiVault::decode(&current).is_ok());
        let mut newer = [0u8; LEN + 4];
        newer[..LEN].copy_from_slice(&current);
        newer[fields::VERSION..fields::VERSION + 2]
            .copy_from_slice(&(MAX_VERSION + 1).to_le_bytes());
        assert_eq!(
            OxiVault::decode(&newer),
            Err(Error::NewerVersion(MAX_VERSION + 1))
        );
        let mut older = current;
        older[fields::VERSION..fields::VERSION + 2].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(OxiVault::decode(&older), Err(Error::OlderVersion(0)));
    }
}

#[cfg(test)]
mod crc_tests {
    use super::*;

    #[test]
    fn a_v4_file_ends_in_a_crc_and_a_damaged_one_is_not_loaded() {
        let mut vault = OxiVault::default();
        vault.set_u8(fields::BAT_SLEEP, 1);
        let file = vault.encode();
        assert_eq!(file.len(), 19);
        assert_eq!(u16::from_le_bytes([file[4], file[5]]), 4);
        assert_eq!(
            file[BODY_LEN..],
            crate::nexus_vault::crc32_ieee(&file[..BODY_LEN]).to_le_bytes()
        );
        assert_eq!(OxiVault::decode(&file).unwrap(), vault);
        // Any flipped bit, in a field or in the CRC, is caught.
        for at in 6..LEN {
            let mut bad = file;
            bad[at] ^= 0x10;
            assert_eq!(OxiVault::decode(&bad), Err(Error::BadCrc), "byte {at}");
            assert!(autoformat_on(Some(&bad)));
        }
        // Cut short: the last 4 bytes are no longer the CRC.
        assert_eq!(OxiVault::decode(&file[..LEN - 1]), Err(Error::BadCrc));
        assert_eq!(OxiVault::decode(&file[..9]), Err(Error::TooShort));
    }

    #[test]
    fn a_v3_file_without_a_crc_still_loads() {
        let mut v3 = [0u8; 15];
        v3[..4].copy_from_slice(b"OXIV");
        v3[4..6].copy_from_slice(&3u16.to_le_bytes());
        v3[fields::CPU_MHZ] = 80;
        v3[fields::WINTER_ON] = 1;
        v3[fields::WINTER_START..fields::WINTER_START + 2].copy_from_slice(&1320u16.to_le_bytes());
        let vault = OxiVault::decode(&v3).unwrap();
        assert_eq!(vault.u8(fields::CPU_MHZ), 80);
        assert_eq!(vault.u16(fields::WINTER_START), 1320);
        // SAVE writes it back as v4 with the CRC.
        let saved = vault.encode();
        assert_eq!(u16::from_le_bytes([saved[4], saved[5]]), 4);
        assert_eq!(saved[6..BODY_LEN], v3[6..]);
        assert_eq!(OxiVault::decode(&saved).unwrap(), vault);
    }

    #[test]
    fn a_later_longer_layout_reads_a_v4_body_without_its_crc() {
        // What a v5 reader does with a v4 file: the body is all but the last
        // four bytes, so the old CRC never lands in a new field.
        let file = OxiVault::default().encode();
        let body = &file[..file.len() - CRC_LEN];
        assert_eq!(body.len(), BODY_LEN);
    }
}
