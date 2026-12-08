//! `/oximesh.bin`: settings only OxiMesh has, next to the C++ `/nexus.bin`.
//!
//! Laid out like the Nexus vault: a magic, a version, then fixed fields at
//! fixed offsets. New fields go at the end and bump [`VERSION`]; an older,
//! shorter file reads its fields and leaves the new ones at their defaults.
//! The C++ firmware ignores this file, so it survives a trip to C++ and back.

/// File path.
pub const PATH: &str = "/oximesh.bin";
/// Current layout version.
pub const VERSION: u16 = 3;
/// The oldest layout read.
pub const MIN_VERSION: u16 = 1;
/// The newest layout read. A newer file may not be compatible, so it is
/// ignored, never guessed at.
pub const MAX_VERSION: u16 = VERSION;
/// Bytes of the current layout.
pub const LEN: usize = 15;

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
}

/// The vault in RAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OxiVault {
    bytes: [u8; LEN],
}

impl Default for OxiVault {
    fn default() -> Self {
        let mut bytes = [0u8; LEN];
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
        let mut vault = Self::default();
        let known = file.len().min(LEN);
        vault.bytes[6..known].copy_from_slice(&file[6..known]);
        Ok(vault)
    }

    /// The file for SAVE, in the current layout.
    pub fn encode(&self) -> [u8; LEN] {
        self.bytes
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

    #[test]
    fn round_trips_and_reads_older_shorter_files() {
        let mut vault = OxiVault::default();
        assert_eq!(vault.u8(fields::MQTT_RAW_MODE), 0);
        vault.set_u8(fields::MQTT_RAW_MODE, 2);
        let file = vault.encode();
        assert_eq!(&file[..4], b"OXIV");
        assert_eq!(OxiVault::decode(&file).unwrap(), vault);
        // A header-only file (an older layout) keeps the defaults.
        assert_eq!(OxiVault::decode(&file[..6]).unwrap(), OxiVault::default());
        // A v1 file (8 bytes) reads with the v2 CPU field at its default.
        let mut v1 = vault.clone();
        v1.set_u8(fields::CPU_MHZ, 80);
        let v1_file = &v1.encode()[..8];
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
        let v2_file = &v3.encode()[..9];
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
        assert!(autoformat_on(Some(&vault.encode()[..6])));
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
