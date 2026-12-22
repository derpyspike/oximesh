// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The MeshCore companion protocol: what the MeshCore phone apps speak to a
//! companion radio, as upstream MeshCore v1.18.0 implements it in
//! `examples/companion_radio` (`MyMesh.cpp`).
//!
//! Every exchange is a frame of at most [`MAX_FRAME_SIZE`] bytes whose first
//! byte is a code: a command from the app ([`code`] `CMD_*`), an answer from
//! the node (`RESP_CODE_*`), or something the node pushes unasked
//! (`PUSH_CODE_*`). Over BLE each write or notification is one frame; over
//! TCP and serial frames carry a 3-byte header ([`transport`]).
//!
//! This crate is the protocol only: [`transport`] framing and telling the
//! client apart from Meshtastic and RNode, [`command`] parsing, [`reply`]
//! frames, the offline message [`queue`] and the [`channels`] list. The node
//! connects it to OxiCore (contacts, sending, the radio).

#![forbid(unsafe_code)]
#![no_std]

pub mod channels;
pub mod code;
pub mod command;
pub mod queue;
pub mod reply;
pub mod transport;

/// Upstream `MAX_FRAME_SIZE`: the largest frame either way.
pub const MAX_FRAME_SIZE: usize = 176;

/// One frame.
pub type Frame = heapless::Vec<u8, MAX_FRAME_SIZE>;

/// Upstream `FIRMWARE_VER_CODE` of the layouts this crate speaks (v1.18.0).
/// The app reads it from `DEVICE_INFO` to know which frames to expect.
pub const FIRMWARE_VER_CODE: u8 = 14;

/// Upstream `PUB_KEY_SIZE`.
pub const PUB_KEY_SIZE: usize = 32;

/// Upstream `MAX_PATH_SIZE`: a contact's stored route.
pub const MAX_PATH_SIZE: usize = 64;

/// A contact's `out_path_len` when no route is known: messages flood.
pub const OUT_PATH_UNKNOWN: u8 = 0xFF;

/// Upstream `ADV_TYPE_CHAT`: a person's companion.
pub const ADV_TYPE_CHAT: u8 = 1;
/// Upstream `ADV_TYPE_REPEATER`.
pub const ADV_TYPE_REPEATER: u8 = 2;
/// Upstream `ADV_TYPE_ROOM`: a room server.
pub const ADV_TYPE_ROOM: u8 = 3;

/// A contact as the protocol carries it (upstream `ContactInfo`, the fields
/// `writeContactRespFrame` and `updateContactFromFrame` use).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContactRecord {
    /// Its Ed25519 public key.
    pub public_key: [u8; PUB_KEY_SIZE],
    /// `ADV_TYPE_*`.
    pub kind: u8,
    /// Upstream contact flags (favourite and so on), kept for the app.
    pub flags: u8,
    /// Length byte of the stored route, [`OUT_PATH_UNKNOWN`] for none.
    pub out_path_len: u8,
    /// The stored route.
    pub out_path: [u8; MAX_PATH_SIZE],
    /// Its name, at most 31 bytes.
    pub name: heapless::String<31>,
    /// The timestamp in its last ADVERT.
    pub last_advert: u32,
    /// Latitude in 1e-6 degrees, 0 when unknown.
    pub lat: i32,
    /// Longitude in 1e-6 degrees, 0 when unknown.
    pub lon: i32,
    /// When the node last changed this record (our clock), for `GET_CONTACTS`
    /// with `since`.
    pub lastmod: u32,
}

impl ContactRecord {
    /// A record with only a key and a name: a chat contact without a route.
    pub fn new(public_key: [u8; PUB_KEY_SIZE], name: &str) -> Self {
        Self {
            public_key,
            kind: ADV_TYPE_CHAT,
            flags: 0,
            out_path_len: OUT_PATH_UNKNOWN,
            out_path: [0; MAX_PATH_SIZE],
            name: name_from(name.as_bytes()),
            last_advert: 0,
            lat: 0,
            lon: 0,
            lastmod: 0,
        }
    }
}

/// The text before the first NUL of `bytes`, cut to whole UTF-8 characters
/// within `N` bytes (upstream copies C strings into fixed fields).
pub fn name_from<const N: usize>(bytes: &[u8]) -> heapless::String<N> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = match core::str::from_utf8(&bytes[..end]) {
        Ok(text) => text,
        Err(error) => core::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
    };
    let mut cut = text.len().min(N);
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    heapless::String::try_from(&text[..cut]).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stop_at_the_nul_and_fit_whole_characters() {
        assert_eq!(name_from::<31>(b"Jenny\0junk").as_str(), "Jenny");
        // "ñ" is two bytes: a 4-byte field keeps "añ", not half of the next one.
        assert_eq!(name_from::<4>("añña".as_bytes()).as_str(), "añ");
        assert_eq!(name_from::<31>(b"").as_str(), "");
    }
}
