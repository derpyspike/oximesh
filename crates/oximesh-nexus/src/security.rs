// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus command security, as C++ `nexus_security_bitmask`, the replay
//! ring and the trusted keys (admin keys, `SKEY` slots, build-time master
//! keys).

/// Vault `NEXUS_SECURITY_BITMASK` bits (C++ `NEXUS_SECURITY_*`).
pub mod bit {
    /// Commands on Nexus channels need a trusted signature.
    pub const REQUIRE_SIG: u32 = 1 << 0;
    /// Commands sent as DMs are accepted from trusted keys.
    pub const ALLOW_DM: u32 = 1 << 1;
    /// Rejected commands get no "rejected" reply.
    pub const SILENT_LOG: u32 = 1 << 2;
    /// Senders on Nexus channels become favourites.
    pub const AUTO_FAV_NEXUS: u32 = 1 << 3;
    /// Senders with a trusted signature on Nexus channels become favourites.
    pub const AUTO_FAV_TRUSTED: u32 = 1 << 4;
    /// Replay protection off.
    pub const BYPASS_RP: u32 = 1 << 5;
    /// Senders on the extra channel become favourites.
    pub const AUTO_FAV_EXTRA: u32 = 1 << 6;
    /// The extra channel's slot sits in bits 7-9.
    pub const AUTO_FAV_EXTRA_CH_SHIFT: u32 = 7;
    /// Mask of the extra channel's slot.
    pub const AUTO_FAV_EXTRA_CH_MASK: u32 = 0x7 << 7;
}

/// C++ `REPLAY_RING_SIZE`.
pub const REPLAY_RING_SIZE: usize = 256;

/// The last command packet ids (C++ `nexus::ReplayRing`).
#[derive(Clone, Debug)]
pub struct ReplayRing {
    ids: [u32; REPLAY_RING_SIZE],
    next: usize,
    count: usize,
}

impl Default for ReplayRing {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayRing {
    /// An empty ring.
    pub const fn new() -> Self {
        Self {
            ids: [0; REPLAY_RING_SIZE],
            next: 0,
            count: 0,
        }
    }

    /// True when `id` was seen; otherwise remembers it.
    pub fn check(&mut self, id: u32) -> bool {
        if self.ids[..self.count].contains(&id) {
            return true;
        }
        self.ids[self.next] = id;
        self.next = (self.next + 1) % REPLAY_RING_SIZE;
        self.count = (self.count + 1).min(REPLAY_RING_SIZE);
        false
    }

    /// Ids remembered.
    pub fn len(&self) -> usize {
        self.count
    }

    /// True before the first id.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// A master key as `build-nexus.sh` writes it (a C++ byte array such as
/// `{0x1a, 0x2b, ...}`) or as 64 hex digits. `None` unless 32 bytes.
pub fn parse_master_key(text: &str) -> Option<[u8; 32]> {
    let mut key = [0u8; 32];
    let text = text.trim();
    if text.contains("0x") || text.contains("0X") {
        let mut count = 0;
        for item in text
            .trim_start_matches('{')
            .trim_end_matches('}')
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            let digits = item
                .strip_prefix("0x")
                .or_else(|| item.strip_prefix("0X"))?;
            *key.get_mut(count)? = u8::from_str_radix(digits, 16).ok()?;
            count += 1;
        }
        return (count == 32).then_some(key);
    }
    if text.len() != 64 {
        return None;
    }
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(key)
}

/// `SKEY` hex: exactly 64 hex digits. (C++ reads each pair with
/// `strtoul` and so takes a typo as a different key.)
pub fn skey_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(key)
}

/// `SKEY` base64 as C++ `nexus_base64_decode`: characters outside the
/// standard alphabet are skipped; exactly 32 bytes must come out.
pub fn skey_base64(text: &str) -> Option<[u8; 32]> {
    let mut key = [0u8; 32];
    (crate::zero_hop::base64_decode(text, &mut key)? == 32).then_some(key)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    #[test]
    fn replay_ring_remembers_256() {
        let mut ring = ReplayRing::new();
        assert!(!ring.check(7));
        assert!(ring.check(7));
        for id in 100..356 {
            assert!(!ring.check(id));
        }
        // 7 was pushed out by the 256 newer ids.
        assert_eq!(ring.len(), 256);
        assert!(!ring.check(7));
    }

    #[test]
    fn keys() {
        let mut array = std::string::String::from("{");
        for byte in 0..32u8 {
            array.push_str(&std::format!("0x{byte:02x}, "));
        }
        array.push('}');
        let expected: [u8; 32] = core::array::from_fn(|index| index as u8);
        assert_eq!(parse_master_key(&array), Some(expected));
        let hex: std::string::String = expected.iter().map(|b| std::format!("{b:02X}")).collect();
        assert_eq!(parse_master_key(&hex), Some(expected));
        assert_eq!(skey_hex(&hex), Some(expected));
        assert_eq!(parse_master_key("{0x01, 0x02}"), None);
        // 32 bytes in base64, with padding C++ skips.
        assert_eq!(
            skey_base64("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="),
            Some(expected)
        );
        assert_eq!(skey_base64("AAEC"), None);
    }
}
