// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Joining a network over the air (OTAA).

use crate::crypto::{encrypt, mic, Key};
use crate::region::Region;
use crate::session::{read_frequency, Session};

/// Seconds from the end of a join request to its first receive window; the
/// second is one later.
pub const JOIN_DELAY_SECS: u8 = 5;

const HEADER_REQUEST: u8 = 0x00;
const HEADER_ACCEPT: u8 = 0x20;

/// What the network knows this device by, in the order it prints them.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    /// JoinEUI (AppEUI).
    pub join_eui: [u8; 8],
    /// DevEUI.
    pub dev_eui: [u8; 8],
    /// AppKey.
    pub app_key: Key,
}

/// The join request with `nonce`, which must never go out twice.
pub fn join_request(credentials: &Credentials, nonce: u16) -> [u8; 23] {
    let mut frame = [HEADER_REQUEST; 23];
    // On the air the last byte goes first.
    let join = u64::from_be_bytes(credentials.join_eui);
    let device = u64::from_be_bytes(credentials.dev_eui);
    frame[1..9].copy_from_slice(&join.to_le_bytes());
    frame[9..17].copy_from_slice(&device.to_le_bytes());
    frame[17..19].copy_from_slice(&nonce.to_le_bytes());
    let mic = mic(&credentials.app_key, &[&frame[..19]]);
    frame[19..].copy_from_slice(&mic);
    frame
}

/// The session a network answers the request with `nonce` with, and its own
/// nonce; `None` when the frame is not for us.
pub fn join_accept(
    credentials: &Credentials,
    region: Region,
    nonce: u16,
    frame: &[u8],
) -> Option<(Session, u32)> {
    let key = &credentials.app_key;
    let (&HEADER_ACCEPT, sealed) = frame.split_first()? else {
        return None;
    };
    // The network decrypted it, so that a device only ever encrypts.
    let mut bytes = [0; 32];
    let bytes = match sealed.len() {
        16 | 32 => &mut bytes[..sealed.len()],
        _ => return None,
    };
    for (out, block) in bytes.chunks_exact_mut(16).zip(sealed.chunks_exact(16)) {
        out.copy_from_slice(&encrypt(key, block.try_into().ok()?));
    }
    let (body, sent_mic) = bytes.split_last_chunk::<4>()?;
    if mic(key, &[&[HEADER_ACCEPT], body]) != *sent_mic {
        return None;
    }

    let derive = |kind: u8| {
        let mut block = [0; 16];
        block[0] = kind;
        block[1..7].copy_from_slice(&body[..6]);
        block[7..9].copy_from_slice(&nonce.to_le_bytes());
        encrypt(key, block)
    };
    let address = u32::from_le_bytes([body[6], body[7], body[8], body[9]]);
    let mut session = Session::new(region, address, derive(1), derive(2));
    session.set_windows(body[10], body[11]);
    // A list of more channels: five frequencies and the type 0.
    if let Some((list, [0])) = body[12..].split_last_chunk::<1>() {
        for (index, frequency) in list.chunks_exact(3).enumerate() {
            session.add_channel(region.channels().len() + index, read_frequency(frequency));
        }
    }
    let join_nonce = u32::from_le_bytes([body[0], body[1], body[2], 0]);
    Some((session, join_nonce))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockDecrypt, KeyInit};

    fn credentials() -> Credentials {
        Credentials {
            join_eui: [1, 2, 3, 4, 5, 6, 7, 8],
            dev_eui: [0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18],
            app_key: *b"0123456789abcdef",
        }
    }

    /// What a network sends for `body`.
    fn seal(key: &Key, body: &[u8]) -> std::vec::Vec<u8> {
        let mut bytes = body.to_vec();
        bytes.extend(mic(key, &[&[HEADER_ACCEPT], body]));
        for block in bytes.chunks_exact_mut(16) {
            aes::Aes128::new(key.into()).decrypt_block(block.into());
        }
        bytes.insert(0, HEADER_ACCEPT);
        bytes
    }

    #[test]
    fn a_request_has_the_euis_backwards() {
        let frame = join_request(&credentials(), 0x0102);
        assert_eq!(frame[..3], [0, 8, 7]);
        assert_eq!(frame[9], 0x18);
        assert_eq!(frame[17..19], [2, 1]);
    }

    #[test]
    fn an_accept_brings_address_windows_and_channels() {
        let mut body = std::vec![0xAA, 0xBB, 0xCC, 1, 2, 3, 0x78, 0x56, 0x34, 0x12, 0x13, 5];
        for frequency in [8_671_000u32, 8_673_000, 8_675_000, 8_677_000, 8_679_000] {
            body.extend(&frequency.to_le_bytes()[..3]);
        }
        body.push(0);
        let frame = seal(&credentials().app_key, &body);
        assert_eq!(frame.len(), 33);
        let (session, nonce) = join_accept(&credentials(), Region::Eu868, 7, &frame).unwrap();
        assert_eq!(nonce, 0xCC_BBAA);
        assert_eq!(session.address(), 0x1234_5678);
        assert_eq!(session.rx_delay_secs(), 5);
        assert_eq!(session.rx2_link().unwrap().spreading_factor, 9);
        assert_eq!(session.channel_count(), 8);
    }

    #[test]
    fn a_wrong_key_or_a_changed_byte_is_no_accept() {
        let body = [0xAA, 0xBB, 0xCC, 1, 2, 3, 4, 5, 6, 7, 0, 1];
        let mut frame = seal(&credentials().app_key, &body);
        assert!(join_accept(&credentials(), Region::Eu868, 7, &frame).is_some());
        let mut other = credentials();
        other.app_key[0] ^= 1;
        assert!(join_accept(&other, Region::Eu868, 7, &frame).is_none());
        frame[5] ^= 1;
        assert!(join_accept(&credentials(), Region::Eu868, 7, &frame).is_none());
        assert!(join_accept(&credentials(), Region::Eu868, 7, &frame[..9]).is_none());
        assert!(join_accept(&credentials(), Region::Eu868, 7, &[]).is_none());
    }
}
