// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The resolved channel table.
//!
//! `/prefs/channels.proto` stores up to eight channel slots. This type turns
//! those slots into the values the router and radio need: resolved key, role,
//! header hash and primary selection.
//!
//! The borrow rules mirror `Channels::getKey()` and `Channels::hashFor()`:
//! a disabled slot is ignored; a secondary with no PSK borrows the primary
//! key but keeps its own name for the hash.

use oximesh_crypto::{ChannelKey, CryptoError};
use oximesh_proto::meshtastic::{ChannelFile, ChannelSettings, Channel_};

use crate::channel::{channel_hash, expand_psk};
use crate::packet::ChannelHash;

/// Number of channel slots stored by the firmware.
pub const MAX_CHANNELS: usize = 8;

/// A resolved channel slot.
#[derive(Clone, Debug)]
pub struct ChannelEntry {
    /// Slot index, 0 through [`MAX_CHANNELS`].
    pub index: usize,
    /// Primary, secondary or disabled.
    pub role: Channel_::Role,
    /// The original settings, including the name and PSK bytes.
    pub settings: ChannelSettings,
    /// Header hash for this channel.
    pub hash: ChannelHash,
    /// Resolved encryption key.
    pub key: ChannelKey,
}

/// Errors from channel-table loading.
#[derive(Debug, PartialEq, Eq)]
pub enum ChannelTableError {
    /// The slot index was outside 0..8.
    InvalidIndex(i8),
    /// Two channels claimed the same slot.
    DuplicateIndex(usize),
    /// More than one channel claimed the primary role.
    DuplicatePrimary,
    /// A secondary with no PSK cannot borrow a primary that is not present.
    MissingPrimaryForSecondary,
    /// The PSK could not be expanded.
    Crypto(CryptoError),
}

/// The resolved channel table.
#[derive(Clone, Debug)]
pub struct ChannelTable {
    slots: [Option<ChannelEntry>; MAX_CHANNELS],
    primary: Option<usize>,
}

/// Puts a channel file in C++ order: all [`MAX_CHANNELS`] slots, slot `i` at
/// position `i` with `index == i`, unused slots disabled (C++
/// `Channels::initDefaults` + `fixupChannel`). A channel whose index is out of
/// range keeps its position, as [`ChannelTable::from_file`] reads it; a second
/// channel for a taken slot is dropped. Code that walks the list can then use
/// the position as the channel index.
// In place, without a second list of channels: a Channel is large, and the
// copies cost flash on the nRF (2026-12-20).
pub fn normalize(file: &mut ChannelFile) {
    // Each channel to its slot; a second one for a taken slot goes.
    let mut taken = 0u32;
    let mut position = 0;
    file.channels.retain_mut(|channel| {
        let index = if (0..MAX_CHANNELS as i8).contains(&channel.index) {
            channel.index as usize
        } else {
            position
        };
        position += 1;
        if index >= MAX_CHANNELS || taken & (1 << index) != 0 {
            return false;
        }
        taken |= 1 << index;
        channel.index = index as i8;
        true
    });
    // The free slots, disabled.
    for index in 0..MAX_CHANNELS {
        if taken & (1 << index) == 0 {
            let channel = oximesh_proto::meshtastic::Channel {
                index: index as i8,
                role: Channel_::Role::Disabled,
                ..Default::default()
            };
            let _ = file.channels.push(channel);
        }
    }
    // The indexes are now 0..8 once each: swap each channel to its place.
    for place in 0..file.channels.len() {
        while file.channels[place].index as usize != place {
            let index = file.channels[place].index as usize;
            file.channels.swap(place, index);
        }
    }
}

impl ChannelTable {
    /// Resolves a decoded `/prefs/channels.proto` file. `unnamed` is the
    /// name a channel without one goes by (C++ `Channels::getName`: the
    /// modem preset's display name, e.g. "LongFast"); its hash uses it.
    pub fn from_file(file: &ChannelFile, unnamed: &str) -> Result<Self, ChannelTableError> {
        let mut table = Self {
            slots: core::array::from_fn(|_| None),
            primary: None,
        };
        let mut pending_secondary = [false; MAX_CHANNELS];

        for (position, channel) in file.channels.iter().enumerate() {
            let Some(settings) = channel.r#settings() else {
                continue;
            };

            if channel.role == Channel_::Role::Disabled {
                continue;
            }

            let index = if (0..MAX_CHANNELS as i8).contains(&channel.index) {
                channel.index as usize
            } else if position < MAX_CHANNELS {
                position
            } else {
                return Err(ChannelTableError::InvalidIndex(channel.index));
            };

            if table.slots[index].is_some() {
                return Err(ChannelTableError::DuplicateIndex(index));
            }

            if channel.role == Channel_::Role::Primary {
                if table.primary.is_some() {
                    return Err(ChannelTableError::DuplicatePrimary);
                }
                table.primary = Some(index);
            }

            let psk = settings.psk.as_slice();
            let empty_secondary = psk.is_empty() && channel.role == Channel_::Role::Secondary;

            let key = if empty_secondary {
                // Resolved after the primary is known.
                ChannelKey::None
            } else {
                expand_psk(psk)
                    .map_err(ChannelTableError::Crypto)?
                    .with_aead(settings.use_aead)
            };

            let hash = if empty_secondary {
                ChannelHash::from_u8(0)
            } else {
                let name = match settings.name.as_str() {
                    "" => unnamed,
                    name => name,
                };
                channel_hash(name, psk, settings.use_aead).map_err(ChannelTableError::Crypto)?
            };

            if empty_secondary {
                pending_secondary[index] = true;
            }

            table.slots[index] = Some(ChannelEntry {
                index,
                role: channel.role,
                settings: settings.clone(),
                hash,
                key,
            });
        }

        table.resolve_borrowed_secondaries(&pending_secondary, unnamed)?;
        Ok(table)
    }

    fn resolve_borrowed_secondaries(
        &mut self,
        pending: &[bool; MAX_CHANNELS],
        unnamed: &str,
    ) -> Result<(), ChannelTableError> {
        if !pending.iter().any(|&value| value) {
            return Ok(());
        }

        let primary_index = self
            .primary
            .ok_or(ChannelTableError::MissingPrimaryForSecondary)?;
        let primary = self.slots[primary_index]
            .as_ref()
            .ok_or(ChannelTableError::MissingPrimaryForSecondary)?;
        let primary_key = primary.key.clone();
        let primary_psk = primary.settings.psk.clone();

        for (index, &is_pending) in pending.iter().enumerate() {
            if !is_pending {
                continue;
            }

            let entry = self.slots[index]
                .as_mut()
                .ok_or(ChannelTableError::MissingPrimaryForSecondary)?;
            // The primary's key bytes, on this channel's own AEAD setting
            // (C++ `getKey` borrows the key, `isAEADEnabled` reads the
            // channel's flag).
            entry.key = primary_key.clone().with_aead(entry.settings.use_aead);
            // C++ `getName`: an empty name is the preset's, here too
            // (review CR-07).
            let name = match entry.settings.name.as_str() {
                "" => unnamed,
                name => name,
            };
            entry.hash = channel_hash(name, primary_psk.as_slice(), entry.settings.use_aead)
                .map_err(ChannelTableError::Crypto)?;
        }

        Ok(())
    }

    /// Returns one slot, if enabled.
    pub fn get(&self, index: usize) -> Option<&ChannelEntry> {
        self.slots.get(index).and_then(Option::as_ref)
    }

    /// Returns the primary channel, if one is configured.
    pub fn primary(&self) -> Option<&ChannelEntry> {
        self.primary.and_then(|index| self.get(index))
    }

    /// Finds a channel by its header hash.
    pub fn by_hash(&self, hash: ChannelHash) -> Option<&ChannelEntry> {
        self.slots.iter().flatten().find(|entry| entry.hash == hash)
    }

    /// Returns the key for a slot.
    pub fn key_for(&self, index: usize) -> Option<&ChannelKey> {
        self.get(index).map(|entry| &entry.key)
    }

    /// Number of enabled channels.
    pub fn len(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    /// True when every slot is disabled.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use heapless::{String, Vec};
    use oximesh_crypto::ChannelKey;
    use oximesh_proto::meshtastic::{Channel, ChannelFile, ChannelSettings, Channel_};

    use super::{ChannelTable, ChannelTableError};
    use crate::channel::{channel_hash, expand_psk};

    #[test]
    fn normalize_puts_every_channel_at_its_index() {
        // A fresh node given channel 3 first, then channel 1.
        let mut file = ChannelFile::default();
        for channel in [
            channel(0, "", &[1], Channel_::Role::Primary),
            channel(3, "three", &[1], Channel_::Role::Secondary),
            channel(1, "one", &[1], Channel_::Role::Secondary),
        ] {
            file.channels.push(channel).unwrap();
        }
        super::normalize(&mut file);
        assert_eq!(file.channels.len(), 8);
        for (position, channel) in file.channels.iter().enumerate() {
            assert_eq!(channel.index as usize, position);
        }
        assert_eq!(file.channels[1].settings().unwrap().name.as_str(), "one");
        assert_eq!(file.channels[3].settings().unwrap().name.as_str(), "three");
        assert_eq!(file.channels[2].role, Channel_::Role::Disabled);
        // The table reads the same channels before and after.
        assert!(ChannelTable::from_file(&file, "LongFast").is_ok());
    }

    fn channel(index: i8, name: &str, psk: &[u8], role: Channel_::Role) -> Channel {
        let mut settings = ChannelSettings::default();
        settings
            .set_name(String::try_from(name).expect("test name fits"))
            .set_psk(Vec::from_slice(psk).expect("test PSK fits"));

        let mut channel = Channel::default();
        channel
            .set_index(index)
            .set_settings(settings)
            .set_role(role);
        channel
    }

    #[test]
    fn table_resolves_primary_and_borrowed_secondary_keys() {
        let primary = channel(0, "Primary", &[1], Channel_::Role::Primary);
        let borrowed = channel(1, "Second", &[], Channel_::Role::Secondary);
        let mut explicit = channel(2, "Third", &[2], Channel_::Role::Secondary);
        explicit.mut_settings().unwrap().set_use_aead(true);

        let mut file = ChannelFile::default();
        file.channels.push(primary).unwrap();
        file.channels.push(borrowed).unwrap();
        file.channels.push(explicit).unwrap();

        let table = ChannelTable::from_file(&file, "LongFast").unwrap();

        assert_eq!(table.len(), 3);
        assert_eq!(table.primary().unwrap().index, 0);

        let borrowed_entry = table.get(1).unwrap();
        assert_eq!(
            borrowed_entry.key.as_bytes(),
            expand_psk(&[1]).unwrap().as_bytes()
        );
        assert_eq!(
            borrowed_entry.hash,
            channel_hash("Second", &[1], false).unwrap()
        );

        let explicit_entry = table.get(2).unwrap();
        // use_aead: the same AES-128 key, sealed with AES-CCM.
        assert!(matches!(explicit_entry.key, ChannelKey::Aes128Ccm(_)));
        assert!(!borrowed_entry.key.is_aead());
        assert_eq!(
            explicit_entry.hash,
            channel_hash("Third", &[2], true).unwrap()
        );
        assert_eq!(table.by_hash(explicit_entry.hash).unwrap().index, 2);
    }

    /// Review CR-07: an unnamed secondary that borrows the primary's key is
    /// hashed with the preset name, as C++ `getName`.
    #[test]
    fn an_unnamed_borrowed_secondary_hashes_with_the_preset_name() {
        let mut file = ChannelFile::default();
        file.channels
            .push(channel(0, "Primary", &[1], Channel_::Role::Primary))
            .unwrap();
        file.channels
            .push(channel(1, "", &[], Channel_::Role::Secondary))
            .unwrap();
        let table = ChannelTable::from_file(&file, "LongFast").unwrap();
        assert_eq!(
            table.get(1).unwrap().hash,
            channel_hash("LongFast", &[1], false).unwrap()
        );
    }

    #[test]
    fn duplicate_primary_is_rejected() {
        let first = channel(0, "One", &[1], Channel_::Role::Primary);
        let second = channel(1, "Two", &[2], Channel_::Role::Primary);

        let mut file = ChannelFile::default();
        file.channels.push(first).unwrap();
        file.channels.push(second).unwrap();

        assert_eq!(
            ChannelTable::from_file(&file, "LongFast").unwrap_err(),
            ChannelTableError::DuplicatePrimary
        );
    }

    #[test]
    fn a_secondary_without_a_primary_is_rejected() {
        let secondary = channel(1, "Secondary", &[], Channel_::Role::Secondary);

        let mut file = ChannelFile::default();
        file.channels.push(secondary).unwrap();

        assert_eq!(
            ChannelTable::from_file(&file, "LongFast").unwrap_err(),
            ChannelTableError::MissingPrimaryForSecondary
        );
    }
}
