// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! OxiRNode settings in the Nexus vault: `jen_config` bytes 0-3, as C++
//! saves them (mode, TCP on, BLE on, tier SF). The vault in RAM is the live
//! copy; `SAVE` writes it.

use oximesh_store::nexus_vault::{fields, NexusVault};

const MODE: usize = 0;
const TCP: usize = 1;
const BLE: usize = 2;
const TIER_SF: usize = 3;

/// How OxiRNode shares the radio (C++ `RNodeMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Not running.
    Off,
    /// Next to Meshtastic and OxiCore; the host's radio settings are echoed
    /// but the radio keeps OxiMesh's.
    Bridge,
    /// The radio is the host's.
    Standalone,
}

impl Mode {
    /// From the stored byte. C++'s MICRORETICULUM (3) is not built here and
    /// counts as OFF.
    pub const fn from_byte(byte: u8) -> Self {
        match byte {
            1 => Self::Bridge,
            2 => Self::Standalone,
            _ => Self::Off,
        }
    }

    /// The stored byte.
    pub const fn as_byte(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Bridge => 1,
            Self::Standalone => 2,
        }
    }

    /// The name `JRNODE` prints.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Bridge => "BRIDGE",
            Self::Standalone => "STANDALONE",
        }
    }
}

/// The stored settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The mode.
    pub mode: Mode,
    /// The TCP host port (ESP32) is on.
    pub tcp: bool,
    /// The BLE host link (nRF) is on.
    pub ble: bool,
    /// The SF of the RNode tier (C++ `JRNODE TIER`).
    pub tier_sf: u8,
}

/// The settings in `vault`.
pub fn settings(vault: &NexusVault) -> Settings {
    let jen = vault.bytes(fields::JEN_CONFIG);
    Settings {
        mode: Mode::from_byte(jen[MODE]),
        tcp: jen[TCP] != 0,
        ble: jen[BLE] != 0,
        tier_sf: jen[TIER_SF],
    }
}

/// Stores `settings`, leaving the JenCore bytes alone.
pub fn set_settings(vault: &mut NexusVault, settings: &Settings) {
    let mut jen = [0u8; 8];
    jen.copy_from_slice(vault.bytes(fields::JEN_CONFIG));
    jen[MODE] = settings.mode.as_byte();
    jen[TCP] = u8::from(settings.tcp);
    jen[BLE] = u8::from(settings.ble);
    jen[TIER_SF] = settings.tier_sf;
    vault.set_bytes(fields::JEN_CONFIG, &jen);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_cpp_and_jencore_bytes_stay() {
        let mut vault = NexusVault::default();
        let stored = settings(&vault);
        assert_eq!(
            stored,
            Settings {
                mode: Mode::Off,
                tcp: true,
                ble: true,
                tier_sf: 5
            }
        );
        let mut jencore = [0u8; 4];
        jencore.copy_from_slice(&vault.bytes(fields::JEN_CONFIG)[4..]);
        set_settings(
            &mut vault,
            &Settings {
                mode: Mode::Standalone,
                tcp: false,
                ..stored
            },
        );
        assert_eq!(&vault.bytes(fields::JEN_CONFIG)[..4], &[2, 0, 1, 5]);
        assert_eq!(vault.bytes(fields::JEN_CONFIG)[4..], jencore);
        // C++ MICRORETICULUM reads as OFF.
        vault.set_bytes(fields::JEN_CONFIG, &[3, 1, 1, 5, 0, 1, 3, 0]);
        assert_eq!(settings(&vault).mode, Mode::Off);
    }
}
