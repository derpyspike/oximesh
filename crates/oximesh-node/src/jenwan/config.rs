// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `/jenwan.bin` (C++ `JenWANVault`). The settings, keys and join nonces
//! are read and written as C++ does. The session is our own: C++ sees one it
//! does not know and joins again, and so do we with one of its.

use heapless::Vec;
use oximesh_crypto::crc32;
use oximesh_lorawan::{Credentials, Region, Session, SESSION_LEN};

const MAGIC: [u8; 4] = *b"JWan";
const VERSION: u32 = 1;
const NONCES_MAX: usize = 32;
const SESSION_MAX: usize = 320;
/// Header, settings, keys, the two buffers and the CRC.
pub const FILE_LEN: usize = 8 + 28 + 88 + 4 + NONCES_MAX + SESSION_MAX + 4;
/// RadioLib's nonces buffer.
const NONCES_LEN: usize = 14;
const NONCES_VERSION: u16 = 3;

/// The sources of an uplink, by their bit and place in `intervals`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Device = 0,
    Power = 1,
    Environment = 2,
    Position = 3,
    /// How the radio and the node are doing. Not in C++, which ignores its bit.
    Radio = 4,
}

impl Source {
    pub const ALL: [Self; 5] = [
        Self::Device,
        Self::Power,
        Self::Environment,
        Self::Position,
        Self::Radio,
    ];

    pub const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// How the node gets into the network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinMode {
    #[default]
    None,
    /// Over the air.
    Otaa,
    /// With a session typed in.
    Abp,
}

/// What happens to a downlink.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DownlinkMode {
    #[default]
    Off,
    Store,
    /// Printable text also goes to a mesh channel.
    Text,
    /// As `Store`, and the command port runs Nexus commands. Not in C++,
    /// which reads it as `Store`.
    Command,
}

/// Everything in the file.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub enabled: bool,
    /// The region byte of C++, kept when we do not have that region.
    pub band: u8,
    pub sub_band: u8,
    pub join_mode: JoinMode,
    pub confirmed: bool,
    pub duty: bool,
    pub adr: bool,
    /// [`Source::bit`]s.
    pub sources: u8,
    pub downlink: DownlinkMode,
    pub downlink_channel: u8,
    pub port: u8,
    /// Seconds for each [`Source`]; 0 is off.
    pub intervals: [u32; 5],
    pub credentials: Credentials,
    pub nwk_key: [u8; 16],
    pub dev_addr: [u8; 4],
    pub nwk_s_key: [u8; 16],
    pub app_s_key: [u8; 16],
    pub key_flags: u8,
    /// The nonce of the next join request.
    pub dev_nonce: u16,
    /// The network's nonce of the last join.
    pub join_nonce: u32,
}

impl Config {
    pub const fn new() -> Self {
        Self {
            enabled: false,
            band: 0,
            sub_band: 0,
            join_mode: JoinMode::None,
            confirmed: false,
            duty: true,
            adr: true,
            sources: 0,
            downlink: DownlinkMode::Off,
            downlink_channel: 0,
            port: 1,
            intervals: [0; 5],
            credentials: Credentials {
                join_eui: [0; 8],
                dev_eui: [0; 8],
                app_key: [0; 16],
            },
            nwk_key: [0; 16],
            dev_addr: [0; 4],
            nwk_s_key: [0; 16],
            app_s_key: [0; 16],
            key_flags: 0,
            dev_nonce: 0,
            join_nonce: 0,
        }
    }

    pub fn region(&self) -> Option<Region> {
        match self.band {
            1 => Some(Region::Eu868),
            3 => Some(Region::Eu433),
            8 => Some(Region::In865),
            9 => Some(Region::Esp915),
            _ => None,
        }
    }

    /// The region's name; `None` when none is set.
    pub fn band_name(&self) -> &'static str {
        BANDS
            .iter()
            .find(|(band, _)| *band == self.band)
            .map_or("UNSET", |(_, name)| name)
    }

    /// Keys for the chosen way in.
    pub fn has_keys(&self) -> bool {
        match self.join_mode {
            JoinMode::None => false,
            JoinMode::Otaa => self.key_flags & 1 != 0,
            JoinMode::Abp => self.key_flags & 2 != 0,
        }
    }

    /// RadioLib's buffer, with `ahead` nonces taken already.
    fn nonces(&self, ahead: u16) -> [u8; NONCES_LEN] {
        let (mode, mut keys) = match self.join_mode {
            JoinMode::Otaa => {
                let little = |eui: [u8; 8]| u64::from_be_bytes(eui).to_le_bytes();
                let keys = checksum(&little(self.credentials.join_eui))
                    ^ checksum(&little(self.credentials.dev_eui))
                    ^ checksum(&self.credentials.app_key)
                    ^ checksum(&self.nwk_key);
                (0x07AAu16, keys)
            }
            _ => {
                let address = u32::from_be_bytes(self.dev_addr).to_le_bytes();
                // The network key counts three times there.
                let keys = checksum(&address) ^ checksum(&self.nwk_s_key);
                (0x0AB9, keys ^ checksum(&self.app_s_key))
            }
        };
        if self.join_mode == JoinMode::None {
            keys = 0;
        }
        // RadioLib counts EU868, US915, EU433, AU915, CN470, four AS923s,
        // KR920 and IN865 from 0.
        let plan = match self.band {
            7 => 9,
            8 => 10,
            // Not in RadioLib.
            9 => 11,
            band => band.saturating_sub(1),
        };
        let mut out = [0; NONCES_LEN];
        out[..2].copy_from_slice(&NONCES_VERSION.to_le_bytes());
        out[2..4].copy_from_slice(&mode.to_le_bytes());
        out[4] = plan;
        out[5..7].copy_from_slice(&keys.to_le_bytes());
        out[7..9].copy_from_slice(&self.dev_nonce.wrapping_add(ahead).to_le_bytes());
        out[9..12].copy_from_slice(&self.join_nonce.to_le_bytes()[..3]);
        let signature = checksum(&out[..12]);
        out[12..].copy_from_slice(&signature.to_le_bytes());
        out
    }

    fn read_nonces(&mut self, bytes: &[u8]) {
        if let Some((body, signature)) = bytes.split_last_chunk::<2>() {
            if bytes.len() == NONCES_LEN && checksum(body) == u16::from_le_bytes(*signature) {
                self.dev_nonce = u16::from_le_bytes([body[7], body[8]]);
                self.join_nonce = u32::from_le_bytes([body[9], body[10], body[11], 0]);
            }
        }
    }

    /// The file, with `nonces_ahead` join nonces taken already.
    pub fn to_file(&self, session: Option<&Session>, nonces_ahead: u16) -> Vec<u8, FILE_LEN> {
        let mut out = Vec::new();
        // The parts add up to FILE_LEN.
        let mut add = |bytes: &[u8]| {
            let _ = out.extend_from_slice(bytes);
        };
        add(&MAGIC);
        add(&VERSION.to_le_bytes());
        let position = self.sources & Source::Position.bit() != 0;
        let flags = u8::from(self.confirmed)
            | u8::from(self.duty) << 1
            | u8::from(self.adr) << 2
            | u8::from(position) << 3;
        add(&[
            self.enabled.into(),
            self.band,
            self.sub_band,
            self.join_mode as u8,
            flags,
            self.sources,
            0,
            self.downlink as u8,
            self.downlink_channel,
            self.port,
            0,
            0,
        ]);
        let (intervals, radio) = self.intervals.split_at(4);
        for interval in intervals {
            add(&interval.to_le_bytes());
        }
        // C++ has four; the fifth is in spare bytes, and 604800 fits those.
        let [radio_0, radio_1, radio_2, _] = radio[0].to_le_bytes();
        add(&self.credentials.join_eui);
        add(&self.credentials.dev_eui);
        add(&self.credentials.app_key);
        add(&self.nwk_key);
        add(&self.dev_addr);
        add(&self.nwk_s_key);
        add(&self.app_s_key);
        add(&[self.key_flags, radio_0, radio_1, radio_2]);
        let session_len = if session.is_some() { SESSION_LEN } else { 0 };
        add(&(NONCES_LEN as u16).to_le_bytes());
        add(&(session_len as u16).to_le_bytes());
        let mut nonces = [0; NONCES_MAX];
        nonces[..NONCES_LEN].copy_from_slice(&self.nonces(nonces_ahead));
        add(&nonces);
        let mut buffer = [0; SESSION_MAX];
        if let Some(session) = session {
            buffer[..SESSION_LEN].copy_from_slice(&session.to_bytes());
        }
        add(&buffer);
        let crc = crc32(&out);
        let _ = out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    /// Reads the file; `None` when it is damaged or not one.
    pub fn from_file(bytes: &[u8]) -> Option<(Self, Option<Session>)> {
        fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
            let (head, rest) = bytes.split_first_chunk::<N>()?;
            *bytes = rest;
            Some(*head)
        }
        let (body, crc) = bytes.split_last_chunk::<4>()?;
        if bytes.len() != FILE_LEN || crc32(body) != u32::from_le_bytes(*crc) {
            return None;
        }
        let rest = &mut &*body;
        if take(rest)? != MAGIC || take(rest)? != VERSION.to_le_bytes() {
            return None;
        }
        let mut config = Self::new();
        let [enabled, band, sub_band, join_mode, flags, sources, _format, downlink, channel, port, _, _] =
            take(rest)?;
        config.enabled = enabled != 0;
        config.band = band;
        config.sub_band = sub_band;
        config.join_mode = match join_mode {
            1 => JoinMode::Otaa,
            2 => JoinMode::Abp,
            _ => JoinMode::None,
        };
        config.confirmed = flags & 1 != 0;
        config.duty = flags & 2 != 0;
        config.adr = flags & 4 != 0;
        config.sources = sources & 0x1F;
        if flags & 8 == 0 {
            // C++ wants both before it sends where we are.
            config.sources &= !Source::Position.bit();
        }
        config.downlink = match downlink {
            1 => DownlinkMode::Store,
            2 => DownlinkMode::Text,
            3 => DownlinkMode::Command,
            _ => DownlinkMode::Off,
        };
        config.downlink_channel = channel;
        config.port = if (1..=223).contains(&port) { port } else { 1 };
        for interval in &mut config.intervals[..4] {
            *interval = u32::from_le_bytes(take(rest)?);
        }
        config.credentials.join_eui = take(rest)?;
        config.credentials.dev_eui = take(rest)?;
        config.credentials.app_key = take(rest)?;
        config.nwk_key = take(rest)?;
        config.dev_addr = take(rest)?;
        config.nwk_s_key = take(rest)?;
        config.app_s_key = take(rest)?;
        let [key_flags, radio_0, radio_1, radio_2] = take(rest)?;
        config.key_flags = key_flags;
        config.intervals[4] = u32::from_le_bytes([radio_0, radio_1, radio_2, 0]);
        let nonces_len = usize::from(u16::from_le_bytes(take(rest)?));
        let session_len = usize::from(u16::from_le_bytes(take(rest)?));
        let nonces: [u8; NONCES_MAX] = take(rest)?;
        config.read_nonces(nonces.get(..nonces_len).unwrap_or(&[]));
        let region = config.region();
        let session = region
            .zip(rest.get(..session_len))
            .and_then(|(region, bytes)| Session::from_bytes(region, bytes));
        Some((config, session))
    }
}

/// The regions of C++ and their numbers, and Spain's, which is only here.
pub const BANDS: [(u8, &str); 9] = [
    (1, "EU868"),
    (2, "US915"),
    (3, "EU433"),
    (4, "AU915"),
    (5, "CN470"),
    (6, "AS923"),
    (7, "KR920"),
    (8, "IN865"),
    (9, "ESP915"),
];

/// RadioLib's `checkSum16`.
fn checksum(bytes: &[u8]) -> u16 {
    bytes
        .chunks(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]))
        .fold(0, |sum, word| sum ^ word)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let mut config = Config::new();
        config.enabled = true;
        config.band = 1;
        config.join_mode = JoinMode::Otaa;
        config.key_flags = 1;
        config.credentials.dev_eui = [1, 2, 3, 4, 5, 6, 7, 8];
        config.credentials.app_key = [9; 16];
        config.nwk_key = [9; 16];
        config.sources = Source::Position.bit() | Source::Device.bit() | Source::Radio.bit();
        config.intervals = [900, 0, 0, 3600, 604_800];
        config.downlink = DownlinkMode::Text;
        config.port = 7;
        config.dev_nonce = 300;
        config.join_nonce = 0x01_0203;
        config
    }

    #[test]
    fn the_file_has_the_size_and_places_of_cpp() {
        let file = config().to_file(None, 8);
        assert_eq!(file.len(), 484);
        assert_eq!(file[..12], *b"JWan\x01\0\0\0\x01\x01\0\x01");
        // Duty cycle, ADR and position.
        assert_eq!(file[12..14], [0b1110, 0b1_1001]);
        // The nonces: version 3, OTAA, EU868, nonce 308.
        assert_eq!(file[128..133], [3, 0, 0xAA, 0x07, 0]);
        assert_eq!(file[135..140], [0x34, 0x01, 3, 2, 1]);
    }

    #[test]
    fn what_is_written_is_read_again() {
        let session = Session::new(Region::Eu868, 7, [1; 16], [2; 16]);
        let file = config().to_file(Some(&session), 8);
        let (read, restored) = Config::from_file(&file).unwrap();
        let mut expected = config();
        expected.dev_nonce += 8;
        assert!(read == expected);
        assert_eq!(restored.unwrap().address(), 7);
        let mut bad = file.clone();
        bad[20] ^= 1;
        assert!(Config::from_file(&bad).is_none());
        assert!(Config::from_file(&file[..100]).is_none());
        assert!(Config::from_file(&[]).is_none());
    }
}
