// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! AES-CMAC (RFC 4493) and the payload cipher of LoRaWAN 1.0.

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::Aes128;

pub type Key = [u8; 16];

/// Which way a frame goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up = 0,
    Down = 1,
}

/// One AES block.
pub fn encrypt(key: &Key, mut block: [u8; 16]) -> [u8; 16] {
    Aes128::new(key.into()).encrypt_block((&mut block).into());
    block
}

/// The first four bytes of the CMAC over `parts`, one after the other.
pub fn mic(key: &Key, parts: &[&[u8]]) -> [u8; 4] {
    let mac = cmac(key, parts);
    [mac[0], mac[1], mac[2], mac[3]]
}

fn cmac(key: &Key, parts: &[&[u8]]) -> [u8; 16] {
    let cipher = Aes128::new(key.into());
    let mut subkey = [0; 16];
    cipher.encrypt_block((&mut subkey).into());
    subkey = double(subkey);

    let total: usize = parts.iter().map(|part| part.len()).sum();
    let bytes = parts.iter().flat_map(|part| part.iter());
    let mut state = [0; 16];
    let mut used = 0;
    for byte in bytes {
        if used == 16 {
            cipher.encrypt_block((&mut state).into());
            used = 0;
        }
        state[used] ^= byte;
        used += 1;
    }
    // The last block is whole, or padded and with the other subkey.
    if total == 0 || used < 16 {
        state[used] ^= 0x80;
        subkey = double(subkey);
    }
    for (byte, key) in state.iter_mut().zip(subkey) {
        *byte ^= key;
    }
    cipher.encrypt_block((&mut state).into());
    state
}

/// Doubling in GF(2^128).
fn double(block: [u8; 16]) -> [u8; 16] {
    let value = u128::from_be_bytes(block);
    let carry = if value >> 127 == 1 { 0x87 } else { 0 };
    ((value << 1) ^ carry).to_be_bytes()
}

/// The block both the MIC and the cipher of a data frame start from.
fn frame_block(first: u8, direction: Direction, address: u32, counter: u32, last: u8) -> [u8; 16] {
    let mut block = [0; 16];
    block[0] = first;
    block[5] = direction as u8;
    block[6..10].copy_from_slice(&address.to_le_bytes());
    block[10..14].copy_from_slice(&counter.to_le_bytes());
    block[15] = last;
    block
}

/// The MIC of a data frame without its own four bytes.
pub fn frame_mic(
    key: &Key,
    direction: Direction,
    address: u32,
    counter: u32,
    frame: &[u8],
) -> [u8; 4] {
    let start = frame_block(0x49, direction, address, counter, frame.len() as u8);
    mic(key, &[&start, frame])
}

/// Encrypts or decrypts the payload of a data frame.
pub fn apply(key: &Key, direction: Direction, address: u32, counter: u32, payload: &mut [u8]) {
    for (index, chunk) in payload.chunks_mut(16).enumerate() {
        let block = frame_block(0x01, direction, address, counter, index as u8 + 1);
        for (byte, key) in chunk.iter_mut().zip(encrypt(key, block)) {
            *byte ^= key;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cmac_vectors_of_rfc_4493() {
        let key: Key = 0x2b7e1516_28aed2a6_abf71588_09cf4f3c_u128.to_be_bytes();
        let message: [u8; 40] = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a, 0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac,
            0x45, 0xaf, 0x8e, 0x51, 0x30, 0xc8, 0x1c, 0x46, 0xa3, 0x5c, 0xe4, 0x11,
        ];
        let expect = |parts: &[&[u8]], mac: u128| assert_eq!(cmac(&key, parts), mac.to_be_bytes());
        expect(&[], 0xbb1d6929_e9593728_7fa37d12_9b756746);
        expect(&[&message[..16]], 0x070a16b4_6b4d4144_f79bdd9d_d04a287c);
        expect(&[&message], 0xdfa66747_de9ae630_30ca3261_1497c827);
        expect(
            &[&message[..7], &[], &message[7..]],
            0xdfa66747_de9ae630_30ca3261_1497c827,
        );
    }
}
