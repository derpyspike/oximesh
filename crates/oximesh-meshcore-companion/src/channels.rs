// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The MeshCore channel list the app manages (`GET_CHANNEL`/`SET_CHANNEL`):
//! fixed slots of name and 128-bit secret, slot 0 preset to upstream's
//! `Public`. Separate from the node's `JC:` Meshtastic channels.

use crate::name_from;

/// Slots (upstream `MAX_GROUP_CHANNELS`, which varies by board).
pub const SLOTS: usize = 8;

/// Upstream `PUBLIC_GROUP_PSK` (`izOH6cXN6mrJ5e26oRXNcg==`).
pub const PUBLIC_SECRET: [u8; 16] = [
    0x8b, 0x33, 0x87, 0xe9, 0xc5, 0xcd, 0xea, 0x6a, 0xc9, 0xe5, 0xed, 0xba, 0xa1, 0x15, 0xcd, 0x72,
];

/// Bytes [`Channels::encode`] writes: a version byte, then per slot 32 for
/// the name and 16 for the secret.
pub const SAVED_LEN: usize = 1 + SLOTS * (32 + 16);
const SAVED_VERSION: u8 = 1;

/// One slot. An all-zero secret is an empty slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Channel {
    /// Name, at most 31 bytes.
    pub name: heapless::String<31>,
    /// Secret.
    pub secret: [u8; 16],
}

impl Channel {
    /// The slot holds a channel.
    pub fn is_set(&self) -> bool {
        self.secret != [0; 16]
    }
}

/// The list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channels {
    slots: [Channel; SLOTS],
}

impl Default for Channels {
    fn default() -> Self {
        Self::new()
    }
}

impl Channels {
    /// Upstream's start: `Public` in slot 0.
    pub fn new() -> Self {
        let mut slots: [Channel; SLOTS] = Default::default();
        slots[0] = Channel {
            name: name_from(b"Public"),
            secret: PUBLIC_SECRET,
        };
        Self { slots }
    }

    /// A slot (upstream `getChannel`: any index below [`SLOTS`], set or not).
    pub fn get(&self, index: u8) -> Option<&Channel> {
        self.slots.get(usize::from(index))
    }

    /// Upstream `setChannel`; false for an index out of range.
    pub fn set(&mut self, index: u8, name: &[u8], secret: [u8; 16]) -> bool {
        let Some(slot) = self.slots.get_mut(usize::from(index)) else {
            return false;
        };
        *slot = Channel {
            name: name_from(name),
            secret,
        };
        true
    }

    /// Upstream `findChannelIdx`: the slot with this secret.
    pub fn index_of(&self, secret: &[u8]) -> Option<u8> {
        self.slots
            .iter()
            .position(|slot| slot.is_set() && slot.secret.as_slice() == secret)
            .map(|index| index as u8)
    }

    /// The set slots as (index, secret), for decoding channel texts.
    pub fn secrets(&self) -> impl Iterator<Item = (u8, &[u8; 16])> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.is_set())
            .map(|(index, slot)| (index as u8, &slot.secret))
    }

    /// For the file.
    pub fn encode(&self) -> [u8; SAVED_LEN] {
        let mut out = [0u8; SAVED_LEN];
        out[0] = SAVED_VERSION;
        for (slot, chunk) in self.slots.iter().zip(out[1..].chunks_exact_mut(48)) {
            chunk[..slot.name.len()].copy_from_slice(slot.name.as_bytes());
            chunk[32..].copy_from_slice(&slot.secret);
        }
        out
    }

    /// From the file; `None` for another layout.
    pub fn decode(saved: &[u8]) -> Option<Self> {
        if saved.len() != SAVED_LEN || saved[0] != SAVED_VERSION {
            return None;
        }
        let mut channels = Self {
            slots: Default::default(),
        };
        for (slot, chunk) in channels.slots.iter_mut().zip(saved[1..].chunks_exact(48)) {
            slot.name = name_from(&chunk[..32]);
            slot.secret.copy_from_slice(&chunk[32..]);
        }
        Some(channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_comes_preset_in_slot_0() {
        let channels = Channels::new();
        assert_eq!(channels.get(0).unwrap().name.as_str(), "Public");
        assert_eq!(channels.index_of(&PUBLIC_SECRET), Some(0));
        assert!(!channels.get(1).unwrap().is_set());
        assert!(channels.get(SLOTS as u8).is_none());
        assert_eq!(channels.secrets().count(), 1);
    }

    #[test]
    fn set_find_and_survive_the_file() {
        let mut channels = Channels::new();
        assert!(channels.set(3, b"Madrid\0\0", [7; 16]));
        assert!(!channels.set(SLOTS as u8, b"x", [1; 16]));
        assert_eq!(channels.index_of(&[7; 16]), Some(3));
        let back = Channels::decode(&channels.encode()).unwrap();
        assert_eq!(back, channels);
        assert_eq!(back.get(3).unwrap().name.as_str(), "Madrid");
        assert!(Channels::decode(&[2; SAVED_LEN]).is_none());
        // Clearing a slot: a zero secret.
        channels.set(3, b"", [0; 16]);
        assert_eq!(channels.index_of(&[0; 16]), None);
    }
}
