// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! JenCore policy (C++ `jen_core_policy::Policy`, kept in `/jencore.bin`):
//! the ADVERT name override, trace/ping/discovery blocking and the relay's
//! burner path aliases.

/// Phone-only text on every heard TRACE.
pub const FEATURE_TRACE_ALERT: u64 = 1 << 0;
/// `name` overrides the ADVERT name.
pub const FEATURE_NAME_SET: u64 = 1 << 1;
/// Do not take part in multi-hop traces.
pub const FEATURE_BLOCK_TRACE: u64 = 1 << 2;
/// Do not take part in one-entry traces (pings).
pub const FEATURE_BLOCK_PING: u64 = 1 << 3;
/// Do not answer neighbour discovery.
pub const FEATURE_BLOCK_DISC: u64 = 1 << 4;
/// Stamp a burner alias instead of our real path hash.
pub const FEATURE_BURNER_ON: u64 = 1 << 5;
/// Claim direct next hops that carry any burner alias.
pub const FEATURE_ROUTE_INTERVENE: u64 = 1 << 6;
/// Every bit this build understands (C++ `ALL_FEATURES_MASK`).
pub const ALL_FEATURES: u64 = (1 << 9) - 1;

/// ADVERT app data is 32 bytes: type plus 31 name bytes.
pub const NAME_LEN: usize = 32;
/// Burner alias slots.
pub const BURNER_SLOTS: usize = 8;
/// Stored alias width (three are used, the fourth stays zero).
pub const BURNER_LEN: usize = 4;
/// Encoded size (C++ `static_assert(sizeof(Policy) == 108)`).
pub const ENCODED_LEN: usize = 108;

/// The policy fields the relay and the commands use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// `FEATURE_*` bits.
    pub features: u64,
    /// NUL-padded ADVERT name override.
    pub name: [u8; NAME_LEN],
    /// Configured aliases (0..=8).
    pub burner_count: u8,
    /// Reserved C++ fields, kept so a file round-trips.
    pub fake_hops: u8,
    /// See `fake_hops`.
    pub fake_fixed_count: u8,
    /// Alias bytes.
    pub burners: [[u8; BURNER_LEN]; BURNER_SLOTS],
    /// Reserved.
    pub fake_fixed: [[u8; BURNER_LEN]; BURNER_SLOTS],
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            features: 0,
            name: [0; NAME_LEN],
            burner_count: 0,
            fake_hops: 0,
            fake_fixed_count: 0,
            burners: [[0; BURNER_LEN]; BURNER_SLOTS],
            fake_fixed: [[0; BURNER_LEN]; BURNER_SLOTS],
        }
    }
}

impl Policy {
    /// True when `bit` is set.
    pub const fn has(&self, bit: u64) -> bool {
        self.features & bit != 0
    }

    /// Sets or clears `bit`.
    pub fn set(&mut self, bit: u64, on: bool) {
        if on {
            self.features |= bit;
        } else {
            self.features &= !bit;
        }
    }

    /// C++ `sanitize`: keep a loaded policy inside what this build knows.
    pub fn sanitize(&mut self) {
        self.features &= ALL_FEATURES;
        self.name[NAME_LEN - 1] = 0;
        self.burner_count = self.burner_count.min(BURNER_SLOTS as u8);
        self.fake_fixed_count = self.fake_fixed_count.min(BURNER_SLOTS as u8);
        self.fake_hops = self.fake_hops.min(8);
    }

    /// C++ `blocksTrace`: a one-entry TRACE is a ping.
    pub const fn blocks_trace(&self, entries: u8) -> bool {
        if entries <= 1 {
            self.has(FEATURE_BLOCK_PING)
        } else {
            self.has(FEATURE_BLOCK_TRACE)
        }
    }

    fn is_burner_entry(&self, entry: &[u8]) -> bool {
        if self.burner_count == 0 || entry.is_empty() || entry.len() > BURNER_LEN {
            return false;
        }
        self.burners[..usize::from(self.burner_count)]
            .iter()
            .any(|alias| &alias[..entry.len()] == entry)
    }

    /// C++ `stampEntry`: our path hash, or burner `index` with BURNER on.
    pub fn stamp_entry(&self, identity_pub: &[u8; 32], index: u8, out: &mut [u8]) {
        if self.has(FEATURE_BURNER_ON) && self.burner_count > 0 {
            let alias = &self.burners[usize::from(index) % BURNER_SLOTS];
            for (i, byte) in out.iter_mut().enumerate() {
                *byte = alias.get(i).copied().unwrap_or(0);
            }
        } else {
            out.copy_from_slice(&identity_pub[..out.len()]);
        }
    }

    /// C++ `matchesNextHop`: our key prefix, or (ROUTE on) any burner alias.
    pub fn matches_next_hop(&self, entry: &[u8], identity_pub: &[u8; 32]) -> bool {
        if entry.is_empty() || entry.len() > 32 {
            return false;
        }
        entry == &identity_pub[..entry.len()]
            || (self.has(FEATURE_ROUTE_INTERVENE) && self.is_burner_entry(entry))
    }

    /// C++ `advertName`: the override when set, else `fallback`.
    pub fn advert_name<'a>(&'a self, fallback: &'a str) -> &'a str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
        match core::str::from_utf8(&self.name[..len]) {
            Ok(name) if self.has(FEATURE_NAME_SET) && !name.is_empty() => name,
            _ => fallback,
        }
    }

    /// The packed C++ layout.
    pub fn encode(&self) -> [u8; ENCODED_LEN] {
        let mut out = [0u8; ENCODED_LEN];
        out[..8].copy_from_slice(&self.features.to_le_bytes());
        out[8..40].copy_from_slice(&self.name);
        out[40] = self.burner_count;
        out[41] = self.fake_hops;
        out[42] = self.fake_fixed_count;
        for (i, alias) in self.burners.iter().enumerate() {
            out[44 + i * BURNER_LEN..48 + i * BURNER_LEN].copy_from_slice(alias);
        }
        for (i, alias) in self.fake_fixed.iter().enumerate() {
            out[76 + i * BURNER_LEN..80 + i * BURNER_LEN].copy_from_slice(alias);
        }
        out
    }

    /// Reads the packed C++ layout (sanitized).
    pub fn decode(bytes: &[u8; ENCODED_LEN]) -> Self {
        let mut policy = Self {
            features: u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default()),
            burner_count: bytes[40],
            fake_hops: bytes[41],
            fake_fixed_count: bytes[42],
            ..Self::default()
        };
        policy.name.copy_from_slice(&bytes[8..40]);
        for i in 0..BURNER_SLOTS {
            policy.burners[i].copy_from_slice(&bytes[44 + i * BURNER_LEN..48 + i * BURNER_LEN]);
            policy.fake_fixed[i].copy_from_slice(&bytes[76 + i * BURNER_LEN..80 + i * BURNER_LEN]);
        }
        policy.sanitize();
        policy
    }
}
