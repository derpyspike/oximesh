// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Role and rebroadcast mode per spreading factor (Nexus 2.8.301
//! `SETROLESF` / `SETREBROADCASTSF`, C++ `NexusSfRelay.h`).
//!
//! They apply only to other nodes' packets this node relays, by the SF the
//! packet was received on (`rx_sf_tier`). Our own traffic, duty cycle,
//! telemetry and power keep the general role and mode. [`UNSET`] means "use
//! the general setting".
//!
//! The values live in RAM ([`RamOverrides`]); the commands and routing use
//! only those and never the Nexus vault (Jenny, 2026-12-08). The vault's v77
//! `sf_relay` field is read into them when the vault is loaded (boot,
//! `/nexus LOAD`, a backup restore) and written from them by `/nexus SAVE`,
//! nowhere else.

use oximesh_store::nexus_vault::{fields, NexusVault, SF_UNSET};

/// Lowest SF with an override.
pub const SF_MIN: u8 = 5;
/// Highest SF with an override.
pub const SF_MAX: u8 = 12;
/// SFs with an override (SF5..=SF12).
pub const COUNT: usize = (SF_MAX - SF_MIN + 1) as usize;
/// No override: the general role or mode.
pub const UNSET: u8 = SF_UNSET;

/// `Config.DeviceConfig.Role` values SETROLESF offers.
pub mod role {
    #![allow(missing_docs)]
    pub const CLIENT: u8 = 0;
    pub const CLIENT_MUTE: u8 = 1;
    pub const ROUTER: u8 = 2;
    pub const ROUTER_LATE: u8 = 11;
    pub const CLIENT_BASE: u8 = 12;
}

/// `Config.DeviceConfig.RebroadcastMode`'s highest value (CORE_PORTNUMS_ONLY).
const MODE_MAX: u8 = 5;

/// An SF that can carry an override.
pub const fn valid_sf(sf: u8) -> bool {
    sf >= SF_MIN && sf <= SF_MAX
}

/// What SETROLESF offers (and a vault may hold), or [`UNSET`].
pub const fn valid_role(value: u8) -> bool {
    matches!(
        value,
        UNSET
            | role::CLIENT
            | role::CLIENT_MUTE
            | role::ROUTER
            | role::ROUTER_LATE
            | role::CLIENT_BASE
    )
}

/// A rebroadcast mode, or [`UNSET`].
pub const fn valid_mode(value: u8) -> bool {
    value == UNSET || value <= MODE_MAX
}

/// The per-SF role and rebroadcast mode in effect, in RAM (index 0 = SF5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RamOverrides {
    /// Role per SF (index 0 = SF5).
    pub role: [u8; COUNT],
    /// Rebroadcast mode per SF.
    pub mode: [u8; COUNT],
}

impl RamOverrides {
    /// No override anywhere.
    pub const NONE: Self = Self {
        role: [UNSET; COUNT],
        mode: [UNSET; COUNT],
    };

    /// The values in a vault's `sf_relay` field: only when the vault is
    /// loaded. A value the commands cannot set (a damaged vault) reads as
    /// [`UNSET`], as C++ `loadVault`.
    pub fn from_vault(vault: &NexusVault) -> Self {
        let bytes = vault.bytes(fields::SF_RELAY);
        let mut values = Self::NONE;
        for kind in [Kind::Role, Kind::Mode] {
            for (index, value) in kind.values_mut(&mut values).iter_mut().enumerate() {
                let stored = bytes[kind.vault_index(index)];
                if kind.valid(stored) {
                    *value = stored;
                }
            }
        }
        values
    }

    /// Writes these values into a vault's `sf_relay` field: only for
    /// `/nexus SAVE`.
    pub fn to_vault(&self, vault: &mut NexusVault) {
        let mut bytes = [UNSET; 2 * COUNT];
        bytes[..COUNT].copy_from_slice(&self.role);
        bytes[COUNT..].copy_from_slice(&self.mode);
        vault.set_bytes(fields::SF_RELAY, &bytes);
    }

    /// The override for `sf`, or [`UNSET`] (also for an SF outside 5..=12,
    /// and for 0: not received over LoRa, or our own packet).
    pub fn get(&self, kind: Kind, sf: u8) -> u8 {
        if !valid_sf(sf) {
            return UNSET;
        }
        let value = kind.values(self)[usize::from(sf - SF_MIN)];
        if kind.valid(value) {
            value
        } else {
            UNSET
        }
    }

    /// Sets `sf`'s override; [`UNSET`] is OFF.
    pub fn set(&mut self, kind: Kind, sf: u8, value: u8) {
        if valid_sf(sf) {
            kind.values_mut(self)[usize::from(sf - SF_MIN)] = value;
        }
    }
}

impl Default for RamOverrides {
    fn default() -> Self {
        Self::NONE
    }
}

/// Role or mode: which half of the policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `SETROLESF`.
    Role,
    /// `SETREBROADCASTSF`.
    Mode,
}

impl Kind {
    fn valid(self, value: u8) -> bool {
        match self {
            Self::Role => valid_role(value),
            Self::Mode => valid_mode(value),
        }
    }

    /// Where the value for the SF at `index` sits in the vault field: the
    /// roles, then the modes.
    fn vault_index(self, index: usize) -> usize {
        match self {
            Self::Role => index,
            Self::Mode => COUNT + index,
        }
    }

    fn values(self, values: &RamOverrides) -> &[u8; COUNT] {
        match self {
            Self::Role => &values.role,
            Self::Mode => &values.mode,
        }
    }

    fn values_mut(self, values: &mut RamOverrides) -> &mut [u8; COUNT] {
        match self {
            Self::Role => &mut values.role,
            Self::Mode => &mut values.mode,
        }
    }
}

/// The SF of a received packet for the policy: its `rx_sf_tier` SF, or 0
/// for our own packets and anything not received over LoRa (C++
/// `relaySf`).
pub fn relay_sf(rx_sf_tier: u8, from: u32, our_num: u32) -> u8 {
    if rx_sf_tier == 0 || from == 0 || from == our_num {
        0
    } else {
        rx_sf_tier & 0x0F
    }
}

/// The role for relaying a packet heard on `sf`: the override, else
/// `general` (C++ `relayRoleFor`).
pub fn role_for(values: &RamOverrides, sf: u8, general: u8) -> u8 {
    match values.get(Kind::Role, sf) {
        UNSET => general,
        value => value,
    }
}

/// The rebroadcast mode likewise (C++ `relayModeFor`).
pub fn mode_for(values: &RamOverrides, sf: u8, general: u8) -> u8 {
    match values.get(Kind::Mode, sf) {
        UNSET => general,
        value => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_override_applies_to_its_sf_only() {
        let mut values = RamOverrides::NONE;
        assert_eq!(role_for(&values, 7, role::CLIENT), role::CLIENT);
        values.set(Kind::Role, 7, role::ROUTER);
        assert_eq!(role_for(&values, 7, role::CLIENT), role::ROUTER);
        assert_eq!(role_for(&values, 8, role::CLIENT), role::CLIENT);
        values.set(Kind::Role, 7, UNSET);
        assert_eq!(role_for(&values, 7, role::CLIENT), role::CLIENT);
        // Our own packets and SFs outside 5..=12 keep the general setting.
        values.set(Kind::Mode, 12, 4);
        assert_eq!(mode_for(&values, 12, 0), 4);
        assert_eq!(values.get(Kind::Role, 0), UNSET);
        assert_eq!(values.get(Kind::Role, 13), UNSET);
    }

    #[test]
    fn the_vault_field_holds_the_roles_then_the_modes() {
        let mut values = RamOverrides::NONE;
        values.set(Kind::Mode, 12, 4);
        values.set(Kind::Role, 5, role::ROUTER_LATE);
        let mut vault = NexusVault::default();
        values.to_vault(&mut vault);
        let bytes = vault.bytes(fields::SF_RELAY);
        assert_eq!(bytes[0], role::ROUTER_LATE);
        assert_eq!(bytes[15], 4);
        assert_eq!(RamOverrides::from_vault(&vault), values);
        assert_eq!(
            RamOverrides::from_vault(&NexusVault::default()),
            RamOverrides::NONE
        );
    }

    #[test]
    fn a_damaged_vault_value_loads_as_the_general_setting() {
        let mut vault = NexusVault::default();
        let mut bytes = [UNSET; 16];
        bytes[0] = 7; // ROUTER_CLIENT: not something SETROLESF sets
        bytes[8] = 9; // no such mode
        bytes[1] = role::ROUTER;
        vault.set_bytes(fields::SF_RELAY, &bytes);
        let values = RamOverrides::from_vault(&vault);
        assert_eq!(role_for(&values, 5, role::CLIENT), role::CLIENT);
        assert_eq!(mode_for(&values, 5, 0), 0);
        assert_eq!(role_for(&values, 6, role::CLIENT), role::ROUTER);
    }

    #[test]
    fn our_own_and_non_lora_packets_have_no_relay_sf() {
        assert_eq!(relay_sf(0x07, 0x1234, 0x9999), 7);
        assert_eq!(relay_sf(0x27, 0x1234, 0x9999), 7);
        assert_eq!(relay_sf(0x07, 0x9999, 0x9999), 0);
        assert_eq!(relay_sf(0x07, 0, 0x9999), 0);
        assert_eq!(relay_sf(0, 0x1234, 0x9999), 0);
    }
}
