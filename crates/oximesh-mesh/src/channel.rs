// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Channel keys and the one-byte hash placed in the packet header.
//!
//! The rules mirror `Channels::getKey()` and `Channels::hashFor()` in the C++
//! firmware:
//!
//! - an empty PSK means no encryption;
//! - a one-byte PSK of zero disables encryption, 1 means the public default
//!   key, and 2..255 bump the last byte of that key;
//! - PSKs shorter than 16 bytes are zero-padded to AES-128;
//! - PSKs shorter than 32 but not exactly 16 are zero-padded to AES-256;
//! - the channel hash is XOR of the name bytes, the resolved key bytes and
//!   `0xAE` for AEAD channels.
//!
//! A zero-length PSK on a secondary channel borrows the primary channel's key
//! in the C++ firmware. That needs the channel table, so it is handled by the
//! caller rather than by [`expand_psk`].

use oximesh_crypto::{ChannelKey, CryptoError};

use crate::packet::ChannelHash;

/// The well-known Meshtastic default PSK.
///
/// A one-byte PSK of `1` resolves to this key. Indices `2..=255` add that
/// offset to the final byte.
pub const DEFAULT_PSK: [u8; 16] = [
    0xD4, 0xF1, 0xBB, 0x3A, 0x20, 0x29, 0x07, 0x59, 0xF0, 0xBC, 0xFF, 0xAB, 0xCF, 0x4E, 0x69, 0x01,
];

/// XOR of every byte in the slice.
pub fn xor_hash(bytes: &[u8]) -> u8 {
    let mut hash = 0u8;
    for &byte in bytes {
        hash ^= byte;
    }
    hash
}

/// Expands a channel PSK using the C++ firmware's rules.
///
/// Returns [`CryptoError::InvalidPskLength`] for a PSK longer than 32 bytes.
pub fn expand_psk(psk: &[u8]) -> Result<ChannelKey, CryptoError> {
    match psk.len() {
        0 => Ok(ChannelKey::None),
        1 => {
            let index = psk[0];
            if index == 0 {
                Ok(ChannelKey::None)
            } else {
                let mut key = DEFAULT_PSK;
                // Index 1 means unchanged; index 2 adds one to the last byte.
                key[15] = key[15].wrapping_add(index - 1);
                Ok(ChannelKey::Aes128(key))
            }
        }
        2..=15 => {
            let mut key = [0u8; 16];
            key[..psk.len()].copy_from_slice(psk);
            Ok(ChannelKey::Aes128(key))
        }
        16 => {
            let mut key = [0u8; 16];
            key.copy_from_slice(psk);
            Ok(ChannelKey::Aes128(key))
        }
        17..=31 => {
            let mut key = [0u8; 32];
            key[..psk.len()].copy_from_slice(psk);
            Ok(ChannelKey::Aes256(key))
        }
        32 => {
            let mut key = [0u8; 32];
            key.copy_from_slice(psk);
            Ok(ChannelKey::Aes256(key))
        }
        other => Err(CryptoError::InvalidPskLength(other)),
    }
}

/// Computes the channel hash used in the packet header.
pub fn channel_hash(name: &str, psk: &[u8], use_aead: bool) -> Result<ChannelHash, CryptoError> {
    let key = expand_psk(psk)?;
    let mut hash = xor_hash(name.as_bytes());

    hash ^= xor_hash(key.as_bytes());

    // C++ `Channels::generateHash`: AEAD channels get their own hash, so a
    // CTR and an AEAD channel with the same PSK differ. A channel without a
    // key is never AEAD (`fixupChannel` clears the flag).
    if use_aead && !key.as_bytes().is_empty() {
        hash ^= 0xAE;
    }

    Ok(ChannelHash::from_u8(hash))
}

#[cfg(test)]
mod tests {
    use oximesh_crypto::ChannelKey;

    use super::{channel_hash, expand_psk, xor_hash, DEFAULT_PSK};

    #[test]
    fn xor_hash_is_a_plain_xor_of_the_bytes() {
        assert_eq!(xor_hash(b"LongFast"), 0x0A);
        assert_eq!(xor_hash(&[]), 0);
    }

    #[test]
    fn short_psk_indices_expand_to_the_default_family() {
        let one = expand_psk(&[1]).unwrap();
        let ChannelKey::Aes128(one_key) = one else {
            panic!("index 1 must expand to AES-128");
        };
        assert_eq!(one_key, DEFAULT_PSK);

        let two = expand_psk(&[2]).unwrap();
        let ChannelKey::Aes128(two_key) = two else {
            panic!("index 2 must expand to AES-128");
        };
        let mut expected = DEFAULT_PSK;
        expected[15] = expected[15].wrapping_add(1);
        assert_eq!(two_key, expected);

        assert!(matches!(expand_psk(&[0]), Ok(ChannelKey::None)));
    }

    #[test]
    fn short_keys_are_zero_padded_to_the_next_aes_size() {
        let short = [0xAA, 0xBB];
        let ChannelKey::Aes128(key) = expand_psk(&short).unwrap() else {
            panic!("two-byte PSK must pad to AES-128");
        };
        assert_eq!(&key[..2], &short);
        assert!(key[2..].iter().all(|&byte| byte == 0));

        let long = [0xAA; 17];
        let ChannelKey::Aes256(key) = expand_psk(&long).unwrap() else {
            panic!("17-byte PSK must pad to AES-256");
        };
        assert_eq!(&key[..17], &long);
        assert!(key[17..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn channel_hash_matches_the_cpp_xor_rule() {
        // "LongFast" XOR default PSK = 0x08; AEAD adds 0xAE.
        assert_eq!(channel_hash("LongFast", &[1], false).unwrap().as_u8(), 0x08);
        assert_eq!(channel_hash("LongFast", &[1], true).unwrap().as_u8(), 0xA6);
    }

    #[test]
    fn overlong_psk_is_rejected() {
        assert!(expand_psk(&[0u8; 33]).is_err());
    }
}
