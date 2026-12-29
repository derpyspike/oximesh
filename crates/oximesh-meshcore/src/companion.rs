// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The JenCore companion (C++ `JenCoreCompanion`): channel texts and direct
//! messages between the phone and MeshCore.
//!
//! - Group texts (`GRP_TXT`) on `JC:` channels: `timestamp | type | "name: text"`,
//!   AES-128-ECB, 2-byte HMAC-SHA256 under the channel secret.
//! - Direct texts (`TXT_MSG`) with contacts learned from signed ADVERTs:
//!   the same sealing under an X25519 secret derived from the Ed25519 keys,
//!   answered with an `ACK` (or a `PATH` carrying it).
//!
//! This module holds the protocol state; the node turns its results into
//! Meshtastic packets for the phone.

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use heapless::String;
use sha2::{Digest, Sha256};

use crate::repeater::{
    self, hash_frame, ADV_TYPE_CHAT, ADV_TYPE_REPEATER, ADV_TYPE_ROOM, ADV_TYPE_SENSOR,
};
use crate::{FrameInfo, PayloadType};

/// The node all bridged JenCore texts without a sender come from.
pub const PSEUDO_NODE_NUM: u32 = 0x4D43_0001;
/// JenCore `MAX_TEXT_LEN`, the `"name: "` prefix included.
pub const MAX_TEXT_LEN: usize = 160;
/// Largest ciphertext: 5-byte header plus the text, padded to a block.
pub const MAX_CIPHER_LEN: usize = 176;
/// Meshtastic `hop_start` of a bridged packet.
pub const HOP_START: u8 = 7;
/// How long a sent text waits for its ACK (or echo).
pub const ACK_TIMEOUT_MS: u32 = 30_000;
/// Contact table size.
pub const CONTACTS_MAX: usize = 32;
/// Secrets [`Companion::frame_secrets_needed`] names for one frame.
pub const FRAME_SECRETS: usize = 4;
/// Contacts saved to flash.
pub const SAVED_MAX: usize = 16;
/// `meshtastic_User.long_name` size: a contact name holds one byte less.
pub const NAME_LEN: usize = 40;
/// Version 1 (C++): key and name.
const SAVED_RECORD_LEN: usize = 32 + NAME_LEN;
/// The longest ADVERT payload kept per contact: key, timestamp, signature
/// and up to 32 bytes of app data.
pub const SAVED_ADVERT_MAX: usize = 32 + 4 + 64 + 32;
/// Most of a version-3 record after the version-1 part: flags, kind, path
/// length, path, ADVERT length and ADVERT.
const SAVED_EXTRA_MAX: usize = 3 + crate::MAX_PATH_BYTES + 1 + SAVED_ADVERT_MAX;
/// Largest `/prefs/jencore_contacts.bin` (version 3).
pub const SAVED_IMAGE_MAX: usize = 5 + SAVED_MAX * (SAVED_RECORD_LEN + SAVED_EXTRA_MAX);
const SAVED_MAGIC: &[u8; 3] = b"MCC";
/// Version 1 is C++'s; version 2 (OxiMesh, 2026-12-02) adds the MeshCore
/// app's contact flags and the contact's last ADVERT to each record;
/// version 3 (2026-12-11) its `ADV_TYPE_*` and learned path.
const SAVED_VERSION: u8 = 3;
/// A record's path length when no path is known.
const NO_PATH: u8 = 0xFF;
/// MeshCore contact flag: a favourite (upstream `ContactInfo.flags` bit 0).
pub const FLAG_FAVOURITE: u8 = 0x01;
const DEDUP_ENTRIES: usize = 64;
const RECENT_TEXTS: usize = 32;
const PENDING_ACKS: usize = 8;
/// `TXT_MSG` flags of a plain text.
pub const TXT_FLAGS_PLAIN: u8 = 0;
/// Upstream `REQ_TYPE_GET_STATUS`.
pub const REQ_GET_STATUS: u8 = 0x01;
/// Upstream `REQ_TYPE_KEEP_ALIVE`.
pub const REQ_KEEP_ALIVE: u8 = 0x02;
/// Upstream `REQ_TYPE_GET_TELEMETRY_DATA`.
pub const REQ_GET_TELEMETRY: u8 = 0x03;
/// Upstream `TXT_TYPE_CLI_DATA`: a command line or its reply (no ACK).
pub const TXT_FLAGS_CLI_DATA: u8 = 1;
/// Upstream `TXT_TYPE_SIGNED_PLAIN`: a room server's post, with its
/// author's key prefix.
pub const TXT_FLAGS_SIGNED: u8 = 2;

/// A contact or sender name.
pub type Name = String<{ NAME_LEN - 1 }>;
/// A decrypted text.
pub type Text = String<MAX_TEXT_LEN>;

/// C++ `utf8PrefixLen`: at most `max` bytes, never splitting a character.
fn utf8_prefix_len(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    let mut n = max;
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}

fn cut(s: &str, max: usize) -> &str {
    &s[..utf8_prefix_len(s, max)]
}

/// C++ `sanitizeUtf8` into a string: text up to the first NUL, each byte
/// that does not start a valid character replaced by `?`.
fn sanitized<const N: usize>(bytes: &[u8]) -> String<N> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let mut rest = &bytes[..end.min(N)];
    let mut out = String::new();
    while !rest.is_empty() {
        match core::str::from_utf8(rest) {
            Ok(valid) => {
                let _ = out.push_str(valid);
                break;
            }
            Err(error) => {
                let good = error.valid_up_to();
                let _ = out.push_str(core::str::from_utf8(&rest[..good]).unwrap_or(""));
                let _ = out.push('?');
                rest = &rest[good + 1..];
            }
        }
    }
    out
}

/// C++ `jencorePublicPsk`, `jencoreTestPsk`, `jencoreBotPsk`: the
/// `CHANNELS` defaults.
pub const DEFAULT_CHANNELS: [(&str, [u8; 16]); 3] = [
    (
        "JC:Public",
        [
            0x8b, 0x33, 0x87, 0xe9, 0xc5, 0xcd, 0xea, 0x6a, 0xc9, 0xe5, 0xed, 0xba, 0xa1, 0x15,
            0xcd, 0x72,
        ],
    ),
    (
        "JC:#test",
        [
            0x9c, 0xd8, 0xfc, 0xf2, 0x2a, 0x47, 0x33, 0x3b, 0x59, 0x1d, 0x96, 0xa2, 0xb8, 0x48,
            0xb7, 0x3f,
        ],
    ),
    (
        "JC:#bot",
        [
            0xeb, 0x50, 0xa1, 0xbc, 0xb3, 0xe4, 0xe5, 0xd7, 0xbf, 0x69, 0xa5, 0x7c, 0x9d, 0xad,
            0xa2, 0x11,
        ],
    ),
];

/// MeshCore hashtag channels: the key is SHA-256(`#name`)[..16].
pub fn hashtag_key(hashtag: &str) -> [u8; 16] {
    let digest = Sha256::digest(hashtag.as_bytes());
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    key
}

/// C++ `normalizedKeyLen`: 16 or 32, a 32-byte key with a zero second half
/// counting as 16.
pub fn normalized_key_len(key: &[u8]) -> Option<usize> {
    match key.len() {
        16 => Some(16),
        32 if key[16..].iter().all(|&b| b == 0) => Some(16),
        32 => Some(32),
        _ => None,
    }
}

/// C++ `channelHash`: the first byte of SHA-256 over the effective secret.
pub fn channel_hash(key: &[u8]) -> Option<u8> {
    let len = normalized_key_len(key)?;
    Some(Sha256::digest(&key[..len])[0])
}

fn secret_of(key: &[u8]) -> Option<[u8; 32]> {
    let len = normalized_key_len(key)?;
    let mut secret = [0u8; 32];
    secret[..len].copy_from_slice(&key[..len]);
    Some(secret)
}

pub(crate) fn hmac2(secret: &[u8; 32], data: &[u8]) -> [u8; 2] {
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(secret);
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    inner.update(data);
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    let mac = outer.finalize();
    [mac[0], mac[1]]
}

/// AES-128-ECB with the first half of `secret`, the last block zero padded.
/// Returns 0 when the padded text does not fit `out` (review H-17a).
pub(crate) fn aes_encrypt(secret: &[u8; 32], plain: &[u8], out: &mut [u8]) -> usize {
    let len = plain.len().div_ceil(16) * 16;
    if len > out.len() {
        return 0;
    }
    let Ok(aes) = Aes128::new_from_slice(&secret[..16]) else {
        return 0;
    };
    for (i, chunk) in plain.chunks(16).enumerate() {
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        let mut block = aes::Block::from(block);
        aes.encrypt_block(&mut block);
        out[i * 16..i * 16 + 16].copy_from_slice(&block);
    }
    len
}

pub(crate) fn aes_decrypt(secret: &[u8; 32], cipher: &[u8], out: &mut [u8]) -> usize {
    if cipher.is_empty() || !cipher.len().is_multiple_of(16) {
        return 0;
    }
    let Ok(aes) = Aes128::new_from_slice(&secret[..16]) else {
        return 0;
    };
    for (i, chunk) in cipher.chunks(16).enumerate() {
        let mut block = aes::Block::from(<[u8; 16]>::try_from(chunk).unwrap_or([0; 16]));
        aes.decrypt_block(&mut block);
        out[i * 16..i * 16 + 16].copy_from_slice(&block);
    }
    cipher.len()
}

/// C++ `encodeGroupText`: a `GRP_TXT` flood, `"sender: text"` with the text
/// cut to fit. The frame length and whether the text lost its tail.
pub fn encode_group_text(
    key: &[u8],
    sender: &str,
    timestamp: u32,
    text: &str,
    path_len_byte: u8,
    out: &mut [u8; repeater::MAX_FRAME_LEN],
) -> Option<(usize, bool)> {
    let secret = secret_of(key)?;
    let sender = cut(sender, MAX_TEXT_LEN - 2);
    let body = cut(text, MAX_TEXT_LEN - sender.len() - 2);
    let mut plain = [0u8; 5 + MAX_TEXT_LEN];
    plain[..4].copy_from_slice(&timestamp.to_le_bytes());
    let mut at = 5;
    for part in [sender.as_bytes(), b": ", body.as_bytes()] {
        plain[at..at + part.len()].copy_from_slice(part);
        at += part.len();
    }
    let mut cipher = [0u8; MAX_CIPHER_LEN];
    let cipher_len = aes_encrypt(&secret, &plain[..at], &mut cipher);
    if cipher_len == 0 || 5 + cipher_len > out.len() {
        return None;
    }
    out[0] = (0x05 << 2) | 0x01;
    out[1] = path_len_byte;
    out[2] = channel_hash(key)?;
    out[3..5].copy_from_slice(&hmac2(&secret, &cipher[..cipher_len]));
    out[5..5 + cipher_len].copy_from_slice(&cipher[..cipher_len]);
    Some((5 + cipher_len, body.len() < text.len()))
}

/// Upstream `MAX_GROUP_DATA_LENGTH`: 184 - 16 - 3.
pub const MAX_GROUP_DATA_LEN: usize = 165;
/// Upstream `OUT_PATH_UNKNOWN`: no path, flood.
pub const FLOOD_PATH: u8 = 0xFF;
/// Upstream `MAX_PACKET_PAYLOAD`.
pub(crate) const MAX_PAYLOAD: usize = 184;

/// Upstream `Packet::isValidPathLen`: hash size 1-3, at most 64 path bytes.
pub fn valid_path_len(path_len: u8) -> bool {
    let size = usize::from(path_len >> 6) + 1;
    size != 4 && usize::from(path_len & 63) * size <= crate::MAX_PATH_BYTES
}

/// The path bytes a valid `path_len` byte names.
pub fn path_bytes(path_len: u8) -> usize {
    usize::from(path_len & 63) * (usize::from(path_len >> 6) + 1)
}

/// Upstream `sendDirect` / `sendZeroHop` of a raw payload
/// (`createRawData`, `createControlData`): a DIRECT frame along `path`
/// (`path_len` 0: zero hop). `None` when it does not fit.
pub fn encode_direct(
    payload_type: u8,
    path_len: u8,
    path: &[u8],
    payload: &[u8],
    out: &mut [u8; repeater::MAX_FRAME_LEN],
) -> Option<usize> {
    let path = path.get(..path_bytes(path_len))?;
    let total = 2 + path.len() + payload.len();
    if !valid_path_len(path_len) || payload.len() > MAX_PAYLOAD || total > out.len() {
        return None;
    }
    out[0] = (payload_type << 2) | 0x02;
    out[1] = path_len;
    out[2..2 + path.len()].copy_from_slice(path);
    out[2 + path.len()..total].copy_from_slice(payload);
    Some(total)
}

/// Upstream `sendGroupData` (`createGroupDatagram` of `GRP_DATA`):
/// `data_type | len | data` sealed with the channel key, flooded with our
/// path hash size (`route` `None`) or sent DIRECT along a path.
pub fn encode_group_data(
    key: &[u8],
    data_type: u16,
    data: &[u8],
    route: Option<(u8, &[u8])>,
    flood_path_len: u8,
    out: &mut [u8; repeater::MAX_FRAME_LEN],
) -> Option<usize> {
    if data.len() > MAX_GROUP_DATA_LEN {
        return None;
    }
    let secret = secret_of(key)?;
    let mut plain = [0u8; 3 + MAX_GROUP_DATA_LEN];
    plain[..2].copy_from_slice(&data_type.to_le_bytes());
    plain[2] = data.len() as u8;
    plain[3..3 + data.len()].copy_from_slice(data);
    let mut cipher = [0u8; MAX_CIPHER_LEN];
    let cipher_len = aes_encrypt(&secret, &plain[..3 + data.len()], &mut cipher);
    if cipher_len == 0 {
        return None;
    }
    let mut payload = [0u8; 3 + MAX_CIPHER_LEN];
    payload[0] = channel_hash(key)?;
    payload[1..3].copy_from_slice(&hmac2(&secret, &cipher[..cipher_len]));
    payload[3..3 + cipher_len].copy_from_slice(&cipher[..cipher_len]);
    let payload = &payload[..3 + cipher_len];
    match route {
        Some((path_len, path)) => encode_direct(0x06, path_len, path, payload, out),
        None => {
            let total = 2 + payload.len();
            if total > out.len() {
                return None;
            }
            out[0] = (0x06 << 2) | 0x01;
            out[1] = flood_path_len & 0xC0;
            out[2..total].copy_from_slice(payload);
            Some(total)
        }
    }
}

/// C++ `decodeGroupText`: the `"name: text"` body and its timestamp, `None`
/// for another channel, a bad MAC or a non-plain text.
pub fn decode_group_text(key: &[u8], frame: &[u8], info: &FrameInfo) -> Option<(Text, u32)> {
    let secret = secret_of(key)?;
    if info.payload_type != PayloadType::GroupText || info.payload_len < 1 + 2 + 16 {
        return None;
    }
    let payload = &frame[info.header_len..];
    if payload[0] != channel_hash(key)? {
        return None;
    }
    let cipher = &payload[3..];
    if !cipher.len().is_multiple_of(16) || cipher.len() > MAX_CIPHER_LEN {
        return None;
    }
    if hmac2(&secret, cipher) != payload[1..3] {
        return None;
    }
    let mut plain = [0u8; MAX_CIPHER_LEN];
    let len = aes_decrypt(&secret, cipher, &mut plain);
    if len < 5 || plain[4] >> 2 != 0 {
        return None;
    }
    let timestamp = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
    Some((sanitized(&plain[5..len]), timestamp))
}

/// C++ `sharedSecret` (orlp `ed25519_key_exchange`): X25519 of our private
/// key's scalar (clamped) and the peer key's Montgomery u. `None` for a
/// malformed or weak key.
pub fn shared_secret(private: &[u8; 64], peer: &[u8; 32]) -> Option<[u8; 32]> {
    let point = curve25519_dalek::edwards::CompressedEdwardsY(*peer).decompress()?;
    let u = point.to_montgomery();
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&private[..32]);
    scalar[0] &= 248;
    scalar[31] &= 63;
    scalar[31] |= 64;
    let shared = curve25519_dalek::montgomery::MontgomeryPoint(u.to_bytes()).mul_clamped(scalar);
    let bytes = shared.to_bytes();
    (bytes != [0; 32]).then_some(bytes)
}

/// C++ `sealDatagram`: `dest | src | MAC | AES blocks`, flooded.
#[allow(clippy::too_many_arguments)]
fn seal_datagram(
    secret: &[u8; 32],
    payload_type: u8,
    dest: u8,
    src: u8,
    plain: &[u8],
    path_len_byte: u8,
    out: &mut [u8; repeater::MAX_FRAME_LEN],
) -> Option<usize> {
    if plain.len() > MAX_CIPHER_LEN {
        return None;
    }
    let mut cipher = [0u8; MAX_CIPHER_LEN];
    let len = aes_encrypt(secret, plain, &mut cipher);
    if len == 0 || 6 + len > out.len() {
        return None;
    }
    out[0] = (payload_type << 2) | 0x01;
    out[1] = path_len_byte;
    out[2] = dest;
    out[3] = src;
    out[4..6].copy_from_slice(&hmac2(secret, &cipher[..len]));
    out[6..6 + len].copy_from_slice(&cipher[..len]);
    Some(6 + len)
}

/// C++ `openDatagram`: checks the MAC and decrypts.
pub(crate) fn open_datagram(
    secret: &[u8; 32],
    payload_type: PayloadType,
    frame: &[u8],
    info: &FrameInfo,
    plain: &mut [u8; MAX_CIPHER_LEN],
) -> Option<usize> {
    if info.payload_type != payload_type || info.payload_len < 1 + 1 + 2 + 16 {
        return None;
    }
    let payload = &frame[info.header_len..];
    let cipher = &payload[4..];
    if !cipher.len().is_multiple_of(16) || cipher.len() > MAX_CIPHER_LEN {
        return None;
    }
    if hmac2(secret, cipher) != payload[2..4] {
        return None;
    }
    let len = aes_decrypt(secret, cipher, plain);
    (len != 0).then_some(len)
}

/// C++ `encodeDirectText`.
#[allow(clippy::too_many_arguments)]
pub fn encode_direct_text(
    secret: &[u8; 32],
    dest: u8,
    src: u8,
    timestamp: u32,
    flags: u8,
    attempt: u8,
    text: &str,
    path_len_byte: u8,
    out: &mut [u8; repeater::MAX_FRAME_LEN],
) -> Option<usize> {
    let text = cut(text, MAX_TEXT_LEN);
    let mut plain = [0u8; 5 + MAX_TEXT_LEN + 2];
    plain[..4].copy_from_slice(&timestamp.to_le_bytes());
    plain[4] = flags;
    plain[5..5 + text.len()].copy_from_slice(text.as_bytes());
    let mut len = 5 + text.len();
    // Upstream `composeMsgPacket`: an attempt above 3 hides at the tail,
    // after a NUL, so each retry has its own packet hash.
    if attempt > 3 {
        plain[len] = 0;
        plain[len + 1] = attempt;
        len += 2;
    }
    seal_datagram(secret, 0x02, dest, src, &plain[..len], path_len_byte, out)
}

/// Upstream `isValidUtf8TextAndPadding` (v1.19): a decrypted text is UTF-8
/// without control characters (tab and line ends pass), then zeros; the
/// byte right after the first zero may be an attempt number (above 3).
/// Anything else is a forged or garbled frame.
pub(crate) fn valid_text(data: &[u8]) -> bool {
    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let (text, padding) = data.split_at(end);
    let clean = text
        .iter()
        .all(|&b| b >= b' ' || matches!(b, b'\t' | b'\n' | b'\r'));
    clean
        && core::str::from_utf8(text).is_ok()
        && padding
            .iter()
            .enumerate()
            .all(|(at, &b)| b == 0 || (at == 1 && b > 3 && b != 0xFF))
}

/// What [`decode_direct_text`] finds in a direct text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectTextIn {
    /// The text.
    pub text: Text,
    /// The sender's timestamp.
    pub timestamp: u32,
    /// `TXT_FLAGS_*` (the flags byte's upper bits).
    pub txt_type: u8,
    /// The ACK hash to send (`None` for CLI data).
    pub ack: Option<u32>,
    /// A signed post's author key prefix.
    pub author: [u8; 4],
}

/// C++ `decodeDirectText` and upstream's other text types: a plain text
/// (ACK hashed with the `writer`'s key), CLI data (no ACK) or a room
/// server's signed post (ACK hashed with `our_key`).
pub fn decode_direct_text(
    secret: &[u8; 32],
    frame: &[u8],
    info: &FrameInfo,
    writer: &[u8; 32],
    our_key: &[u8; 32],
) -> Option<DirectTextIn> {
    let mut plain = [0u8; MAX_CIPHER_LEN];
    let len = open_datagram(secret, PayloadType::TextMessage, frame, info, &mut plain)?;
    if len < 5 {
        return None;
    }
    let txt_type = plain[4] >> 2;
    let start = match txt_type {
        TXT_FLAGS_PLAIN | TXT_FLAGS_CLI_DATA => 5,
        TXT_FLAGS_SIGNED if len >= 9 => 9,
        _ => return None,
    };
    if !valid_text(&plain[start..len]) {
        return None;
    }
    let timestamp = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
    let raw = &plain[start..len];
    let raw = &raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())];
    let text = core::str::from_utf8(raw).ok()?;
    let mut author = [0u8; 4];
    let ack = match txt_type {
        TXT_FLAGS_PLAIN => Some(ack_hash(timestamp, plain[4], text, writer)),
        TXT_FLAGS_SIGNED => {
            author.copy_from_slice(&plain[5..9]);
            let mut sha = Sha256::new();
            sha.update(&plain[..start + raw.len()]);
            sha.update(our_key);
            let digest = sha.finalize();
            Some(u32::from_le_bytes([
                digest[0], digest[1], digest[2], digest[3],
            ]))
        }
        _ => None,
    };
    Some(DirectTextIn {
        text: Text::try_from(cut(text, MAX_TEXT_LEN)).ok()?,
        timestamp,
        txt_type,
        ack,
        author,
    })
}

/// Upstream `composeMsgPacket`: the longest direct text, in bytes (two
/// fewer when the attempt number rides at the tail).
pub const fn max_direct_text_len(attempt: u8) -> usize {
    if attempt > 3 {
        MAX_TEXT_LEN - 2
    } else {
        MAX_TEXT_LEN
    }
}

/// C++ `encodePathAck`: a `PATH` with no hops and the ACK as its extra.
pub fn encode_path_ack(
    secret: &[u8; 32],
    dest: u8,
    src: u8,
    hash: u32,
    path_len_byte: u8,
    out: &mut [u8; repeater::MAX_FRAME_LEN],
) -> Option<usize> {
    let mut plain = [0u8, 0x03, 0, 0, 0, 0];
    plain[2..].copy_from_slice(&hash.to_le_bytes());
    seal_datagram(secret, 0x08, dest, src, &plain, path_len_byte, out)
}

/// C++ `decodePathAck`: the ACK hash inside a `PATH`.
pub fn decode_path_ack(secret: &[u8; 32], frame: &[u8], info: &FrameInfo) -> Option<u32> {
    let mut plain = [0u8; MAX_CIPHER_LEN];
    let len = open_datagram(secret, PayloadType::Path, frame, info, &mut plain)?;
    let path_len = plain[0];
    let at = 1 + usize::from((path_len >> 6) + 1) * usize::from(path_len & 0x3F);
    if at >= len || plain[at] & 0x0F != 0x03 || len - at - 1 < 4 {
        return None;
    }
    Some(u32::from_le_bytes([
        plain[at + 1],
        plain[at + 2],
        plain[at + 3],
        plain[at + 4],
    ]))
}

/// C++ `ackHash`: SHA-256(timestamp | flags | text | writer's key)[..4].
pub fn ack_hash(timestamp: u32, flags: u8, text: &str, writer: &[u8; 32]) -> u32 {
    let mut sha = Sha256::new();
    sha.update(timestamp.to_le_bytes());
    sha.update([flags]);
    sha.update(text.as_bytes());
    sha.update(writer);
    let digest = sha.finalize();
    u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
}

/// C++ `encodeAck`: an `ACK` flood.
pub fn encode_ack(hash: u32, path_len_byte: u8) -> [u8; 6] {
    let mut out = [(0x03 << 2) | 0x01, path_len_byte, 0, 0, 0, 0];
    out[2..].copy_from_slice(&hash.to_le_bytes());
    out
}

/// C++ `hopFields`: `hop_start` 7, one hop per repeater, capped.
pub const fn hop_fields(path_count: u8) -> (u8, u8) {
    let hops = if path_count < HOP_START {
        path_count
    } else {
        HOP_START
    };
    (HOP_START, HOP_START - hops)
}

/// C++ `splitSender`: `"name: body"` into the name (cut to a node name) and
/// the body; `None` without a usable name.
pub fn split_sender(text: &str) -> Option<(&str, &str)> {
    let at = text.find(": ")?;
    (at > 0).then(|| (cut(&text[..at], NAME_LEN - 1), &text[at + 2..]))
}

fn fnv(bytes: impl IntoIterator<Item = u8>) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for b in bytes {
        h = (h ^ u32::from(b)).wrapping_mul(16_777_619);
    }
    0x4D00_0000 | ((h ^ (h >> 24)) & 0x00FF_FFFF)
}

/// C++ `nodeNumFor`: `M` in the top byte, 24 bits hashed from the name.
pub fn node_num_for(name: &str) -> u32 {
    fnv(name.bytes())
}

/// C++ `nodeNumForKey`: a repeater's number, from its key.
pub fn node_num_for_key(key: &[u8; 32]) -> u32 {
    match fnv(key.iter().copied()) {
        PSEUDO_NODE_NUM => PSEUDO_NODE_NUM + 1,
        num => num,
    }
}

/// C++ `senderNodeNum`: a channel sender's number.
pub fn sender_node_num(name: &str) -> u32 {
    match node_num_for(name) {
        PSEUDO_NODE_NUM => PSEUDO_NODE_NUM + 1,
        num => num,
    }
}

/// A peer learned from its signed ADVERT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    /// Its Ed25519 key.
    pub public_key: [u8; 32],
    /// Its advertised name.
    pub name: Name,
    /// The node the phone sees it as.
    pub node_num: u32,
    /// The timestamp in its last ADVERT (0 until one is heard after boot).
    pub last_advert: u32,
    /// Its advertised position, 1e-6 degrees.
    pub position: Option<(i32, i32)>,
    /// When it last changed (epoch seconds, 0 unknown), for the MeshCore
    /// app's `GET_CONTACTS` with `since`.
    pub lastmod: u32,
    /// The MeshCore app's contact flags ([`FLAG_FAVOURITE`]); OxiCore
    /// itself only reads the favourite bit.
    pub app_flags: u8,
    /// `ADV_TYPE_*` from its ADVERT (chat until one says otherwise). Only
    /// chat contacts take texts from the Meshtastic side.
    pub kind: u8,
    /// A room server's newest post we have (upstream `sync_since`; RAM
    /// only): sent with a login and keep-alives.
    pub sync_since: u32,
    secret: Option<[u8; 32]>,
    last_used: u32,
}

impl Contact {
    /// A contact as kept outside the table (no secret: it is derived again
    /// when needed).
    #[allow(clippy::too_many_arguments)]
    pub fn kept(
        public_key: [u8; 32],
        name: Name,
        node_num: u32,
        last_advert: u32,
        position: Option<(i32, i32)>,
        lastmod: u32,
        app_flags: u8,
    ) -> Self {
        Self {
            public_key,
            name,
            node_num,
            last_advert,
            position,
            lastmod,
            app_flags,
            kind: ADV_TYPE_CHAT,
            sync_since: 0,
            secret: None,
            last_used: 0,
        }
    }

    /// The MeshCore app marked it a favourite.
    pub fn is_favourite(&self) -> bool {
        self.app_flags & FLAG_FAVOURITE != 0
    }
}

/// What became of an ADVERT's node (upstream's auto-add rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// A contact (already one, or added).
    Contact,
    /// Added in place of this contact (the oldest non-favourite).
    Replaced([u8; 32]),
    /// Not added: manual add, its type or the hop limit.
    NotAdded,
    /// Not added: the list is full and overwriting is off.
    Full,
}

/// The MeshCore app's auto-add settings (upstream `manual_add_contacts`,
/// `autoadd_config`, `autoadd_max_hops`). The default is what OxiCore
/// always did: chat nodes added at any hop count, the oldest giving way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoAdd {
    /// Upstream `manual_add_contacts` bit 0: only the types in `types`.
    pub manual: bool,
    /// `AUTO_ADD_*` bits: 0x01 overwrite oldest, 0x02 chat, 0x04 repeater,
    /// 0x08 room server, 0x10 sensor.
    pub types: u8,
    /// 0: no limit; N: up to N-1 hops.
    pub max_hops: u8,
}

impl Default for AutoAdd {
    fn default() -> Self {
        Self {
            manual: false,
            types: 0x03,
            max_hops: 0,
        }
    }
}

impl AutoAdd {
    /// Upstream `shouldAutoAddContactType` and the hop limit: a node of
    /// this `ADV_TYPE_*` heard `hops` away may be added. Without manual add
    /// every type is.
    pub fn allows(&self, kind: u8, hops: u8) -> bool {
        let bit = match kind {
            ADV_TYPE_CHAT => 0x02,
            ADV_TYPE_REPEATER => 0x04,
            ADV_TYPE_ROOM => 0x08,
            ADV_TYPE_SENSOR => 0x10,
            _ => 0,
        };
        (!self.manual || self.types & bit != 0) && (self.max_hops == 0 || hops < self.max_hops)
    }

    /// A full list gives up its oldest non-favourite.
    pub fn overwrite_oldest(&self) -> bool {
        self.types & 0x01 != 0
    }
}

/// C++ `JenCoreContacts`: 32 contacts, the least recently used one evicted.
#[derive(Default)]
pub struct Contacts {
    entries: heapless::Vec<Contact, CONTACTS_MAX>,
    clock: u32,
    /// Contacts pushed out of the table, for the node to keep elsewhere
    /// (external flash) or drop; taken with [`Self::take_spilled`].
    spilled: heapless::Vec<Contact, 4>,
    /// The node keeps pushed-out contacts (external flash with room): a full
    /// table then always takes a new contact, as if it were bigger.
    pub spill: bool,
}

impl Contacts {
    /// Contacts held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// No contacts.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every contact.
    pub fn iter(&self) -> impl Iterator<Item = &Contact> {
        self.entries.iter()
    }

    fn touch_index(&mut self, index: usize) {
        self.clock = self.clock.wrapping_add(1).max(1);
        self.entries[index].last_used = self.clock;
    }

    fn free_node_num(&self, name: &str) -> u32 {
        let mut num = node_num_for(name);
        while num == PSEUDO_NODE_NUM || self.entries.iter().any(|c| c.node_num == num) {
            num = 0x4D00_0000 | (num.wrapping_add(1) & 0x00FF_FFFF);
        }
        num
    }

    /// Upstream `allocateContactSlot` for a new contact: its index and the
    /// key it replaced, `None` when the list is full and `overwrite` is off
    /// (or every contact is a favourite).
    pub fn try_add(
        &mut self,
        key: &[u8; 32],
        name: &str,
        overwrite: bool,
    ) -> Option<(usize, Option<[u8; 32]>)> {
        if self.by_key(key).is_some() || !self.entries.is_full() || self.spill {
            return Some((self.upsert(key, name), None));
        }
        let victim = (0..self.entries.len())
            .filter(|&i| !self.entries[i].is_favourite())
            .min_by_key(|&i| self.entries[i].last_used)
            .filter(|_| overwrite)?;
        let replaced = self.entries[victim].public_key;
        Some((self.upsert(key, name), Some(replaced)))
    }

    /// C++ `upsert`: adds the contact (evicting the least recently used) or
    /// refreshes its name. Its index.
    pub fn upsert(&mut self, key: &[u8; 32], name: &str) -> usize {
        let index = match self.entries.iter().position(|c| &c.public_key == key) {
            Some(index) => index,
            None => {
                let contact = Contact {
                    public_key: *key,
                    name: Name::new(),
                    node_num: self.free_node_num(name),
                    last_advert: 0,
                    position: None,
                    lastmod: 0,
                    app_flags: 0,
                    kind: ADV_TYPE_CHAT,
                    sync_since: 0,
                    secret: None,
                    last_used: 0,
                };
                if self.entries.is_full() {
                    // The least recently used non-favourite, as upstream's
                    // overwrite-oldest; only all favourites give up one.
                    let victim = (0..self.entries.len())
                        .min_by_key(|&i| {
                            let entry = &self.entries[i];
                            (entry.is_favourite(), entry.last_used)
                        })
                        .unwrap_or(0);
                    let old = core::mem::replace(&mut self.entries[victim], contact);
                    self.keep_spilled(old);
                    victim
                } else {
                    let _ = self.entries.push(contact);
                    self.entries.len() - 1
                }
            }
        };
        self.entries[index].name = Name::try_from(cut(name, NAME_LEN - 1)).unwrap_or_default();
        self.touch_index(index);
        index
    }

    fn keep_spilled(&mut self, contact: Contact) {
        if !self.spill {
            return;
        }
        if self.spilled.is_full() {
            self.spilled.remove(0);
        }
        let _ = self.spilled.push(contact);
    }

    /// The contacts pushed out since the last call.
    pub fn take_spilled(&mut self) -> heapless::Vec<Contact, 4> {
        core::mem::take(&mut self.spilled)
    }

    /// Takes a contact kept elsewhere back in, as it was (node number,
    /// flags, ADVERT time), pushing out the least recently used if full.
    /// Its index.
    pub fn restore(&mut self, contact: Contact) -> usize {
        let index = self.upsert(&contact.public_key, contact.name.as_str());
        let num_taken = self
            .entries
            .iter()
            .enumerate()
            .any(|(i, c)| i != index && c.node_num == contact.node_num);
        let entry = &mut self.entries[index];
        if !num_taken && contact.node_num != 0 {
            entry.node_num = contact.node_num;
        }
        entry.last_advert = contact.last_advert;
        entry.position = contact.position;
        entry.lastmod = contact.lastmod;
        entry.app_flags = contact.app_flags;
        entry.kind = contact.kind;
        index
    }

    /// By key.
    pub fn by_key(&self, key: &[u8; 32]) -> Option<&Contact> {
        self.entries.iter().find(|c| &c.public_key == key)
    }

    /// By the first bytes of its key (the MeshCore app sends 6).
    pub fn by_prefix(&self, prefix: &[u8]) -> Option<&Contact> {
        self.entries
            .iter()
            .find(|c| c.public_key.starts_with(prefix))
    }

    /// The contact with this key, to change.
    pub fn by_key_mut(&mut self, key: &[u8; 32]) -> Option<&mut Contact> {
        self.entries.iter_mut().find(|c| &c.public_key == key)
    }

    /// Forgets the contact with this key; false when there was none.
    pub fn remove(&mut self, key: &[u8; 32]) -> bool {
        match self.entries.iter().position(|c| &c.public_key == key) {
            Some(index) => {
                self.entries.remove(index);
                true
            }
            None => false,
        }
    }

    /// By node number.
    pub fn by_node_num(&self, num: u32) -> Option<&Contact> {
        self.entries.iter().find(|c| c.node_num == num)
    }

    /// C++ `findUniqueByName`: `None` when several share it.
    pub fn unique_by_name(&self, name: &str) -> Option<&Contact> {
        let mut found = self.entries.iter().filter(|c| c.name == name);
        let first = found.next()?;
        found.next().is_none().then_some(first)
    }
}

#[derive(Clone, Copy, Default)]
struct Pending {
    ack_hash: u32,
    packet_id: u32,
    contact: u32,
    sent_ms: u32,
    group: bool,
    used: bool,
}

/// Counters for `JC CONTACTS`/`STATS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Group texts seen.
    pub rx_seen: u32,
    /// Group texts decoded.
    pub rx_decoded: u32,
    /// Duplicates.
    pub rx_dup: u32,
    /// Group texts for none of our channels.
    pub rx_ignored: u32,
    /// Frames we sent.
    pub tx_sent: u32,
    /// Contacts learned.
    pub contacts_learned: u32,
    /// Direct texts received.
    pub dm_rx: u32,
    /// Direct texts sent.
    pub dm_tx: u32,
    /// Direct texts acknowledged.
    pub dm_acked: u32,
    /// Direct texts never acknowledged.
    pub dm_timed_out: u32,
    /// Channel texts heard re-flooded.
    pub group_echoed: u32,
    /// Channel texts nobody re-flooded.
    pub group_timed_out: u32,
}

/// What a received frame means for the phone.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// A channel text: `from` on channel slot `channel`.
    GroupText {
        /// Channel slot.
        channel: u8,
        /// Sender node (the pseudo node without a name).
        from: u32,
        /// Sender name, when the text had one.
        sender: Option<Name>,
        /// The sender is a contact (messagable, with its key).
        contact_key: Option<[u8; 32]>,
        /// Body.
        text: Text,
        /// Repeaters crossed.
        hops: u8,
        /// The sender's timestamp.
        timestamp: u32,
    },
    /// A direct text for us from a contact, and the ACK to send back.
    DirectText {
        /// Contact node.
        from: u32,
        /// Contact name.
        name: Name,
        /// Contact key.
        key: [u8; 32],
        /// Text.
        text: Text,
        /// Repeaters crossed.
        hops: u8,
        /// The sender's timestamp.
        timestamp: u32,
        /// The ACK frame (none for CLI data).
        ack: Option<[u8; 6]>,
        /// `TXT_FLAGS_*`: plain texts reach both apps, the others the
        /// MeshCore app only.
        txt_type: u8,
        /// A signed post's author key prefix.
        author: [u8; 4],
    },
    /// A named node from an ADVERT to show the phone.
    Node {
        /// Its node number (a non-chat node's is its key's).
        num: u32,
        /// Its name.
        name: Name,
        /// Its key.
        key: [u8; 32],
        /// `ADV_TYPE_*`: only chat nodes take texts.
        kind: u8,
        /// Latitude/longitude in 1e-6 degrees, when advertised.
        position: Option<(i32, i32)>,
        /// Nodes to drop: an earlier group-text node and a key-numbered one.
        retire: [u32; 2],
        /// The ADVERT's timestamp (0 for a restored contact).
        advert_timestamp: u32,
        /// A contact learned from this ADVERT (not one we had).
        new_contact: bool,
        /// What the auto-add rules made of it.
        kept: Kept,
    },
    /// A sent text was delivered (`ok`) or timed out.
    Delivery {
        /// The node the report comes from.
        from: u32,
        /// The phone's packet id.
        packet_id: u32,
        /// Delivered.
        ok: bool,
    },
}

/// A route a contact sent us in a PATH packet (upstream
/// `onContactPathRecv`): its path to reach it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearnedPath {
    /// The contact.
    pub key: [u8; 32],
    /// The path length byte (hash size and count).
    pub path_len: u8,
    /// The path's hashes.
    pub path: heapless::Vec<u8, { crate::MAX_PATH_BYTES }>,
}

/// A server's answer to one of our requests (upstream
/// `onContactResponse`), from a RESPONSE or inside a PATH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// The contact that answered.
    pub key: [u8; 32],
    /// The decrypted data: the request's tag, then the answer (padded to
    /// the cipher block, as upstream hands it on).
    pub data: heapless::Vec<u8, MAX_CIPHER_LEN>,
    /// In a PATH: the contact's route to it (length byte and hashes).
    pub route: Option<(u8, heapless::Vec<u8, { crate::MAX_PATH_BYTES }>)>,
    /// The path the packet itself came along (length byte and hashes).
    pub came_along: (u8, heapless::Vec<u8, { crate::MAX_PATH_BYTES }>),
    /// A RESPONSE that was flooded: the server has no path to us.
    pub flooded: bool,
}

/// The path a received frame came along: its length byte and hashes.
pub(crate) fn path_of(
    frame: &[u8],
    info: &FrameInfo,
) -> (u8, heapless::Vec<u8, { crate::MAX_PATH_BYTES }>) {
    let n = usize::from(info.path_hash_count) * usize::from(info.path_hash_size);
    let path = &frame[info.header_len - n..info.header_len];
    let path_len = (info.path_hash_size.saturating_sub(1) << 6) | info.path_hash_count;
    (
        path_len,
        heapless::Vec::from_slice(path).unwrap_or_default(),
    )
}

/// `payload` as a frame of `payload_type`: DIRECT along `route`, or a
/// flood with our path hash size.
pub(crate) fn routed(
    payload_type: u8,
    payload: &[u8],
    route: Option<(u8, &[u8])>,
    flood_path_len: u8,
    out: &mut [u8; repeater::MAX_FRAME_LEN],
) -> Option<usize> {
    if let Some((path_len, path)) = route {
        return encode_direct(payload_type, path_len, path, payload, out);
    }
    let total = 2 + payload.len();
    if payload.len() > MAX_PAYLOAD || total > out.len() {
        return None;
    }
    out[0] = (payload_type << 2) | 0x01;
    out[1] = flood_path_len & 0xC0;
    out[2..total].copy_from_slice(payload);
    Some(total)
}

/// One saved record's length at `at` (`None` when it cannot be one).
fn saved_record_len(image: &[u8], at: usize, version: u8) -> Option<usize> {
    if version == 1 {
        return Some(SAVED_RECORD_LEN);
    }
    let mut len = SAVED_RECORD_LEN + 1;
    if version == 3 {
        let path_len = *image.get(at + len + 1)?;
        if path_len != NO_PATH && !valid_path_len(path_len) {
            return None;
        }
        len += 2 + if path_len == NO_PATH {
            0
        } else {
            path_bytes(path_len)
        };
    }
    let advert_len = usize::from(*image.get(at + len)?);
    (advert_len <= SAVED_ADVERT_MAX).then_some(len + 1 + advert_len)
}

struct Recent {
    packet_id: u32,
    sender: Name,
}

/// The companion state.
pub struct Companion {
    /// The MeshCore app's auto-add settings.
    pub auto_add: AutoAdd,
    /// Contacts.
    pub contacts: Contacts,
    /// Counters.
    pub counters: Counters,
    identity: Option<([u8; 64], [u8; 32])>,
    dedup: [u32; DEDUP_ENTRIES],
    dedup_next: usize,
    recent: heapless::Deque<Recent, RECENT_TEXTS>,
    pending: [Pending; PENDING_ACKS],
    last_tx_timestamp: u32,
    for_us: bool,
    /// [`Self::advert_is_verified`] for the next frame.
    verified: bool,
    learned: Option<LearnedPath>,
    response: Option<Response>,
}

impl Default for Companion {
    fn default() -> Self {
        Self::new()
    }
}

impl Companion {
    /// Empty, without an identity.
    pub fn new() -> Self {
        Self {
            auto_add: AutoAdd::default(),
            contacts: Contacts::default(),
            counters: Counters::default(),
            identity: None,
            dedup: [0; DEDUP_ENTRIES],
            dedup_next: 0,
            recent: heapless::Deque::new(),
            pending: [Pending::default(); PENDING_ACKS],
            last_tx_timestamp: 0,
            for_us: false,
            verified: false,
            learned: None,
            response: None,
        }
    }

    /// C++ `setIdentity`: secrets derived for another key are dropped.
    /// `private` is the 64-byte MeshCore private key.
    pub fn set_identity(&mut self, private: [u8; 64], key: [u8; 32]) {
        self.identity = Some((private, key));
        for contact in &mut self.contacts.entries {
            contact.secret = None;
        }
    }

    /// Our identity is installed.
    pub fn has_identity(&self) -> bool {
        self.identity.is_some()
    }

    /// The public key of the installed identity.
    pub fn identity_key(&self) -> Option<[u8; 32]> {
        self.identity.map(|(_, key)| key)
    }

    fn seen(&self, hash: u32) -> bool {
        self.dedup.contains(&hash)
    }

    fn remember(&mut self, hash: u32) {
        self.dedup[self.dedup_next] = hash;
        self.dedup_next = (self.dedup_next + 1) % DEDUP_ENTRIES;
    }

    /// The key of the first contact `which` picks when its secret is not
    /// made yet: the caller makes it outside its lock and hands it in with
    /// [`Self::install_secret`] (review H-14b: an X25519 is ~43 ms on the
    /// ESP32-S3).
    pub fn secret_needed(&self, which: impl Fn(&Contact) -> bool) -> Option<[u8; 32]> {
        self.identity?;
        self.contacts
            .entries
            .iter()
            .find(|contact| which(contact))
            .filter(|contact| contact.secret.is_none())
            .map(|contact| contact.public_key)
    }

    /// The keys whose secrets reading `frame` would make: the contacts
    /// with its sender's byte, for a DM, PATH or RESPONSE to us (at most
    /// [`FRAME_SECRETS`]; any further ones are still made when read).
    pub fn frame_secrets_needed(&self, frame: &[u8]) -> heapless::Vec<[u8; 32], FRAME_SECRETS> {
        let mut keys = heapless::Vec::new();
        let (Some((_, our_key)), Some(info)) = (self.identity, FrameInfo::parse(frame)) else {
            return keys;
        };
        let payload = &frame[info.header_len..];
        if !matches!(
            info.payload_type,
            PayloadType::TextMessage | PayloadType::Path | PayloadType::Response
        ) || payload.len() < 2
            || payload[0] != our_key[0]
        {
            return keys;
        }
        for contact in &self.contacts.entries {
            if contact.public_key[0] == payload[1]
                && contact.secret.is_none()
                && keys.push(contact.public_key).is_err()
            {
                break;
            }
        }
        keys
    }

    /// The secret we share with `key`: one X25519 (~43 ms on the ESP32-S3),
    /// so never under a lock that masks interrupts (review H-14b).
    pub fn make_secret(&self, key: &[u8; 32]) -> Option<[u8; 32]> {
        let (private, _) = self.identity?;
        shared_secret(&private, key)
    }

    /// A secret made outside the lock, for the contact with `key`.
    pub fn install_secret(&mut self, key: &[u8; 32], secret: [u8; 32]) {
        if let Some(contact) = self
            .contacts
            .entries
            .iter_mut()
            .find(|contact| &contact.public_key == key)
        {
            contact.secret.get_or_insert(secret);
        }
    }

    fn secret(&mut self, index: usize) -> Option<[u8; 32]> {
        let (private, _) = self.identity?;
        let contact = &mut self.contacts.entries[index];
        if contact.secret.is_none() {
            contact.secret = shared_secret(&private, &contact.public_key);
        }
        contact.secret
    }

    /// A DM, PATH or RESPONSE frame to us opens (its MAC checks) with the secret we
    /// share with the peer (`secret`, made by the caller outside any lock).
    /// Used before a contact comes back from flash, so a forged frame cannot
    /// shuffle contacts.
    pub fn opens_with(secret: &[u8; 32], frame: &[u8]) -> bool {
        let Some(info) = FrameInfo::parse(frame) else {
            return false;
        };
        let mut plain = [0u8; MAX_CIPHER_LEN];
        matches!(
            info.payload_type,
            PayloadType::TextMessage | PayloadType::Path | PayloadType::Response
        ) && open_datagram(secret, info.payload_type, frame, &info, &mut plain).is_some()
    }

    /// C++ `noteRecentText`: who wrote the text the phone sees as `packet_id`.
    pub fn note_recent(&mut self, packet_id: u32, sender: &str) {
        if self.recent.is_full() {
            self.recent.pop_front();
        }
        let _ = self.recent.push_back(Recent {
            packet_id,
            sender: Name::try_from(cut(sender, NAME_LEN - 1)).unwrap_or_default(),
        });
    }

    fn recent_sender(&self, packet_id: u32) -> Option<&str> {
        self.recent
            .iter()
            .find(|r| r.packet_id == packet_id && !r.sender.is_empty())
            .map(|r| r.sender.as_str())
    }

    /// C++ `prepareGroupText`: `"@[name] "` before a reply, and `@name` as
    /// `@[name]` (a known name whole, longest first; else the next word).
    /// `known` adds the bridged-node names from the node DB.
    pub fn prepare_group_text<'a>(
        &self,
        text: &str,
        reply_id: u32,
        known: impl Iterator<Item = &'a str> + Clone,
    ) -> String<{ MAX_TEXT_LEN + 64 }> {
        let mut out: String<{ MAX_TEXT_LEN + 64 }> = String::new();
        let mut put = |s: &str| {
            let room = out.capacity() - out.len();
            let _ = out.push_str(cut(s, room));
        };
        if let Some(sender) = (reply_id != 0)
            .then(|| self.recent_sender(reply_id))
            .flatten()
        {
            put("@[");
            put(sender);
            put("] ");
        }
        let bytes = text.as_bytes();
        let mut p = 0;
        while p < bytes.len() {
            let word_start = p == 0 || bytes[p - 1] == b' ' || bytes[p - 1] == b'\n';
            let next = bytes.get(p + 1).copied().unwrap_or(0);
            if bytes[p] == b'@' && next != b'[' && next != b' ' && next != 0 && word_start {
                let rest = &text[p + 1..];
                let mut best: Name = Name::new();
                let mut consider = |name: &str| {
                    if !name.is_empty()
                        && name.len() < NAME_LEN
                        && mention_len(rest, name) > best.len()
                    {
                        best = Name::try_from(name).unwrap_or_default();
                    }
                };
                self.contacts.iter().for_each(|c| consider(&c.name));
                self.recent.iter().for_each(|r| consider(&r.sender));
                known.clone().for_each(&mut consider);
                if !best.is_empty() {
                    put("@[");
                    put(&best);
                    put("]");
                    p += 1 + best.len();
                    continue;
                }
                let mut word = rest.find([' ', '\n']).unwrap_or(rest.len());
                while word > 0 && ".,;:!?)".contains(rest.as_bytes()[word - 1] as char) {
                    word -= 1;
                }
                if word > 0 && rest.is_char_boundary(word) {
                    put("@[");
                    put(&rest[..word]);
                    put("]");
                    p += 1 + word;
                    continue;
                }
            }
            let ch_len = text[p..].chars().next().map_or(1, char::len_utf8);
            put(&text[p..p + ch_len]);
            p += ch_len;
        }
        out
    }

    /// C++ `nextTxTimestamp`: strictly increasing.
    pub fn next_tx_timestamp(&mut self, now: u32) -> u32 {
        self.last_tx_timestamp = if now > self.last_tx_timestamp {
            now
        } else {
            self.last_tx_timestamp + 1
        };
        self.last_tx_timestamp
    }

    /// Remembers one of our own frames sent elsewhere (the MeshCore app's
    /// channel text), so a repeater's echo is not taken as incoming.
    pub fn remember_own(&mut self, frame: &[u8]) {
        if let Some(info) = FrameInfo::parse(frame) {
            self.remember(hash_frame(frame, &info));
        }
    }

    /// Forgets a delivery that never went out (its frame could not be
    /// queued), so it does not time out into a failure report later.
    pub fn cancel_pending(&mut self, ack_hash: u32) {
        if let Some(p) = self
            .pending
            .iter_mut()
            .find(|p| p.used && !p.group && p.ack_hash == ack_hash)
        {
            p.used = false;
        }
    }

    /// [`Self::cancel_pending`] for a phone packet's direct text.
    pub fn cancel_pending_packet(&mut self, packet_id: u32) {
        if let Some(p) = self
            .pending
            .iter_mut()
            .find(|p| p.used && !p.group && p.packet_id == packet_id)
        {
            p.used = false;
        }
    }

    fn add_pending(
        &mut self,
        ack_hash: u32,
        packet_id: u32,
        contact: u32,
        group: bool,
        now: u32,
    ) -> Option<Event> {
        let slot = self
            .pending
            .iter()
            .position(|p| !p.used)
            .unwrap_or_else(|| {
                (0..PENDING_ACKS)
                    .max_by_key(|&i| now.wrapping_sub(self.pending[i].sent_ms))
                    .unwrap_or(0)
            });
        let old = self.pending[slot];
        self.pending[slot] = Pending {
            ack_hash,
            packet_id,
            contact,
            sent_ms: now,
            group,
            used: true,
        };
        old.used.then_some(Event::Delivery {
            from: old.contact,
            packet_id: old.packet_id,
            ok: false,
        })
    }

    /// C++ `trackGroupText`: wait for a repeater to re-flood our channel text.
    pub fn track_group_text(&mut self, frame: &[u8], packet_id: u32, now: u32) -> Option<Event> {
        let info = FrameInfo::parse(frame)?;
        self.counters.tx_sent += 1;
        self.remember(hash_frame(frame, &info));
        self.add_pending(
            hash_frame(frame, &info),
            packet_id,
            PSEUDO_NODE_NUM,
            true,
            now,
        )
    }

    /// C++ `sendDirectText`: the `TXT_MSG` for the contact behind `node_num`,
    /// waiting for its ACK; `None` when it cannot be built. The frame and an
    /// older delivery the pending table had to give up.
    #[allow(clippy::too_many_arguments)]
    pub fn direct_text(
        &mut self,
        node_num: u32,
        packet_id: u32,
        text: &str,
        now_s: u32,
        now_ms: u32,
        path_len_byte: u8,
        out: &mut [u8; repeater::MAX_FRAME_LEN],
    ) -> Option<(usize, Option<Event>)> {
        let (_, our_key) = self.identity?;
        let index = self
            .contacts
            .entries
            .iter()
            .position(|c| c.node_num == node_num && c.kind == ADV_TYPE_CHAT)?;
        if now_s == 0 {
            return None;
        }
        let secret = self.secret(index)?;
        let text = cut(text, MAX_TEXT_LEN);
        let timestamp = self.next_tx_timestamp(now_s);
        let dest = self.contacts.entries[index].public_key[0];
        let len = encode_direct_text(
            &secret,
            dest,
            our_key[0],
            timestamp,
            TXT_FLAGS_PLAIN,
            0,
            text,
            path_len_byte,
            out,
        )?;
        let given_up = self.add_pending(
            ack_hash(timestamp, TXT_FLAGS_PLAIN, text, &our_key),
            packet_id,
            node_num,
            false,
            now_ms,
        );
        self.contacts.touch_index(index);
        self.counters.dm_tx += 1;
        self.counters.tx_sent += 1;
        if let Some(info) = FrameInfo::parse(&out[..len]) {
            self.remember(hash_frame(&out[..len], &info));
        }
        Some((len, given_up))
    }

    /// A direct text from the MeshCore app (upstream `composeMsgPacket`):
    /// to the contact whose key starts with `key_prefix`, with the app's
    /// `timestamp` and `attempt` (both in the ACK). Tracked as `packet_id`
    /// = the expected ACK. The frame, the ACK, the contact's node and an
    /// older delivery the pending table had to give up; `None` without
    /// such a contact or identity.
    #[allow(clippy::too_many_arguments)]
    pub fn app_direct_text(
        &mut self,
        key_prefix: &[u8],
        timestamp: u32,
        attempt: u8,
        text: &str,
        now_ms: u32,
        path_len_byte: u8,
        out: &mut [u8; repeater::MAX_FRAME_LEN],
    ) -> Option<(usize, u32, u32, Option<Event>)> {
        let (_, our_key) = self.identity?;
        let index = self
            .contacts
            .entries
            .iter()
            .position(|c| c.public_key.starts_with(key_prefix))?;
        // Upstream `composeMsgPacket` fails (never truncates) a text that
        // is too long; the caller checks first and answers the error.
        if text.len() > max_direct_text_len(attempt) {
            return None;
        }
        let secret = self.secret(index)?;
        let flags = attempt & 3;
        let contact = &self.contacts.entries[index];
        let (dest, node_num) = (contact.public_key[0], contact.node_num);
        let len = encode_direct_text(
            &secret,
            dest,
            our_key[0],
            timestamp,
            flags,
            attempt,
            text,
            path_len_byte,
            out,
        )?;
        let ack = ack_hash(timestamp, flags, text, &our_key);
        let given_up = self.add_pending(ack, ack, node_num, false, now_ms);
        self.contacts.touch_index(index);
        self.counters.dm_tx += 1;
        self.counters.tx_sent += 1;
        if let Some(info) = FrameInfo::parse(&out[..len]) {
            self.remember(hash_frame(&out[..len], &info));
        }
        Some((len, ack, node_num, given_up))
    }

    fn settle(&mut self, hash: u32, group: bool) -> Option<Event> {
        let pending = self
            .pending
            .iter_mut()
            .find(|p| p.used && p.group == group && p.ack_hash == hash)?;
        pending.used = false;
        if group {
            self.counters.group_echoed += 1;
        } else {
            self.counters.dm_acked += 1;
        }
        Some(Event::Delivery {
            from: pending.contact,
            packet_id: pending.packet_id,
            ok: true,
        })
    }

    /// C++ `service`: deliveries whose ACK (or echo) never came.
    pub fn service(&mut self, now: u32, mut report: impl FnMut(Event)) {
        for i in 0..PENDING_ACKS {
            let p = self.pending[i];
            if p.used && now.wrapping_sub(p.sent_ms) >= ACK_TIMEOUT_MS {
                self.pending[i].used = false;
                if p.group {
                    self.counters.group_timed_out += 1;
                } else {
                    self.counters.dm_timed_out += 1;
                }
                report(Event::Delivery {
                    from: p.contact,
                    packet_id: p.packet_id,
                    ok: false,
                });
            }
        }
    }

    /// The last [`Self::handle_frame`] decrypted a frame addressed to us
    /// (upstream marks such a frame do-not-retransmit).
    pub fn addressed_to_us(&self) -> bool {
        self.for_us
    }

    /// The next frame is an ADVERT whose signature is good: checked before the
    /// lock around the companion was taken, as it takes tens of milliseconds.
    pub fn advert_is_verified(&mut self) {
        self.verified = true;
    }

    /// C++ `handleFrame`: one received JenCore frame. `channel_keys` are our
    /// `JC:` channels (slot, key).
    pub fn handle_frame<'k>(
        &mut self,
        frame: &[u8],
        channel_keys: impl Iterator<Item = (u8, &'k [u8])>,
        path_len_byte: u8,
    ) -> Option<Event> {
        self.for_us = false;
        self.learned = None;
        self.response = None;
        let verified = core::mem::take(&mut self.verified);
        let info = FrameInfo::parse(frame)?;
        match info.payload_type {
            PayloadType::GroupText => self.group_text(frame, &info, channel_keys),
            PayloadType::Advert => self.advert(frame, &info, verified),
            PayloadType::TextMessage => self.direct(frame, &info, path_len_byte),
            PayloadType::Ack if info.payload_len >= 4 => {
                let p = &frame[info.header_len..];
                self.settle(u32::from_le_bytes([p[0], p[1], p[2], p[3]]), false)
            }
            PayloadType::Path => self.path_ack(frame, &info),
            PayloadType::Response => self.response_datagram(frame, &info),
            _ => None,
        }
    }

    fn group_text<'k>(
        &mut self,
        frame: &[u8],
        info: &FrameInfo,
        channel_keys: impl Iterator<Item = (u8, &'k [u8])>,
    ) -> Option<Event> {
        self.counters.rx_seen += 1;
        if info.payload_len < 1 + 2 + 16 {
            self.counters.rx_ignored += 1;
            return None;
        }
        let hash = hash_frame(frame, info);
        // A repeater re-flooding our text (it put its hash on the path) is the
        // proof it left the room.
        if info.path_hash_count > 0 {
            if let Some(event) = self.settle(hash, true) {
                return Some(event);
            }
        }
        if self.seen(hash) {
            self.counters.rx_dup += 1;
            return None;
        }
        let wanted = frame[info.header_len];
        for (channel, key) in channel_keys {
            if channel_hash(key) != Some(wanted) {
                continue;
            }
            let Some((text, timestamp)) = decode_group_text(key, frame, info) else {
                continue;
            };
            self.remember(hash);
            self.counters.rx_decoded += 1;
            let (from, sender, contact_key, body) = match split_sender(&text) {
                Some((name, body)) => match self.contacts.unique_by_name(name) {
                    Some(contact) => (
                        contact.node_num,
                        Some(contact.name.clone()),
                        Some(contact.public_key),
                        body,
                    ),
                    None => (sender_node_num(name), Name::try_from(name).ok(), None, body),
                },
                None => (PSEUDO_NODE_NUM, None, None, text.as_str()),
            };
            return Some(Event::GroupText {
                channel,
                from,
                sender,
                contact_key,
                text: Text::try_from(body).unwrap_or_default(),
                hops: info.path_hash_count,
                timestamp,
            });
        }
        self.counters.rx_ignored += 1;
        None
    }

    fn advert(&mut self, frame: &[u8], info: &FrameInfo, verified: bool) -> Option<Event> {
        const APP_AT: usize = 32 + 4 + 64;
        const MAX_ADVERT_APP_DATA: usize = 32;
        let (_, our_key) = self.identity?;
        if info.payload_len <= APP_AT {
            return None;
        }
        let payload = &frame[info.header_len..];
        // Upstream clips the app data to the 32 signed bytes before parsing;
        // anything after them is unsigned.
        let end = info.payload_len.min(APP_AT + MAX_ADVERT_APP_DATA);
        let key: [u8; 32] = payload[..32].try_into().ok()?;
        if key == our_key {
            return None;
        }
        let advert_timestamp = u32::from_le_bytes(payload[32..36].try_into().ok()?);
        let flags = payload[APP_AT];
        let kind = flags & 0x0F;
        if !(ADV_TYPE_CHAT..=ADV_TYPE_SENSOR).contains(&kind) || flags & 0x80 == 0 {
            return None;
        }
        let mut at = APP_AT + 1;
        let mut position = None;
        if flags & 0x10 != 0 {
            if at + 8 > end {
                return None;
            }
            let lat = i32::from_le_bytes(payload[at..at + 4].try_into().ok()?);
            let lon = i32::from_le_bytes(payload[at + 4..at + 8].try_into().ok()?);
            position = (lat != 0 || lon != 0).then_some((lat, lon));
            at += 8;
        }
        if flags & 0x20 != 0 {
            at += 2;
        }
        if flags & 0x40 != 0 {
            at += 2;
        }
        if at >= end {
            return None;
        }
        let name: Name = sanitized(&payload[at..end]);
        if name.is_empty() {
            return None;
        }
        // Upstream verifies every ADVERT before anything uses it.
        if !verified && !repeater::verify_advert(&payload[..end]) {
            return None;
        }
        // Upstream's replay check: a contact's ADVERT must be newer than the
        // last one (0 = none since boot, e.g. restored from the file).
        if let Some(contact) = self.contacts.by_key(&key) {
            if contact.last_advert != 0 && advert_timestamp <= contact.last_advert {
                return None;
            }
        }
        // Other kinds are shown to the Meshtastic side (repeaters) by their
        // key's number, as before they could be contacts.
        let chat = kind == ADV_TYPE_CHAT;
        if let Some(index) = self
            .contacts
            .entries
            .iter()
            .position(|c| c.public_key == key)
        {
            if self.contacts.entries[index].name == name {
                self.contacts.touch_index(index);
                let contact = &mut self.contacts.entries[index];
                contact.last_advert = advert_timestamp;
                contact.position = position.or(contact.position);
                contact.kind = kind;
                return Some(Event::Node {
                    num: if chat {
                        contact.node_num
                    } else {
                        node_num_for_key(&key)
                    },
                    name,
                    key,
                    kind,
                    position,
                    retire: [0, 0],
                    advert_timestamp,
                    new_contact: false,
                    kept: Kept::Contact,
                });
            }
        }
        let known = self.contacts.by_key(&key).is_some();
        let mut kept = Kept::Contact;
        let index = if known {
            self.contacts.upsert(&key, &name)
        } else {
            // Upstream `onAdvertRecv`: a node it does not add is still
            // shown (the app can add it by hand).
            let not_added = |kept| {
                Some(Event::Node {
                    num: node_num_for_key(&key),
                    name: name.clone(),
                    key,
                    kind,
                    position,
                    retire: [0, 0],
                    advert_timestamp,
                    new_contact: false,
                    kept,
                })
            };
            if !self.auto_add.allows(kind, info.path_hash_count) {
                return not_added(Kept::NotAdded);
            }
            let overwrite = self.auto_add.overwrite_oldest();
            let Some((index, replaced)) = self.contacts.try_add(&key, &name, overwrite) else {
                return not_added(Kept::Full);
            };
            if let Some(replaced) = replaced {
                kept = Kept::Replaced(replaced);
            }
            self.counters.contacts_learned += 1;
            index
        };
        let contact = &mut self.contacts.entries[index];
        contact.last_advert = advert_timestamp;
        contact.position = position.or(contact.position);
        contact.kind = kind;
        let contact = &self.contacts.entries[index];
        if !chat {
            return Some(Event::Node {
                num: node_num_for_key(&key),
                name: contact.name.clone(),
                key,
                kind,
                position,
                advert_timestamp,
                new_contact: !known,
                kept,
                retire: [0, 0],
            });
        }
        let group_node = sender_node_num(&contact.name);
        let keyed = node_num_for_key(&key);
        Some(Event::Node {
            num: contact.node_num,
            name: contact.name.clone(),
            key,
            kind,
            position,
            advert_timestamp,
            new_contact: !known,
            kept,
            retire: [
                if self.contacts.by_node_num(group_node).is_some() {
                    0
                } else {
                    group_node
                },
                if keyed == contact.node_num { 0 } else { keyed },
            ],
        })
    }

    fn direct(&mut self, frame: &[u8], info: &FrameInfo, path_len_byte: u8) -> Option<Event> {
        let (_, our_key) = self.identity?;
        if info.payload_len < 1 + 1 + 2 + 16 {
            return None;
        }
        let payload = &frame[info.header_len..];
        if payload[0] != our_key[0] {
            return None;
        }
        let hash = hash_frame(frame, info);
        if self.seen(hash) {
            self.counters.rx_dup += 1;
            return None;
        }
        let src = payload[1];
        for index in 0..self.contacts.entries.len() {
            if self.contacts.entries[index].public_key[0] != src {
                continue;
            }
            let Some(secret) = self.secret(index) else {
                continue;
            };
            let writer = self.contacts.entries[index].public_key;
            let Some(got) = decode_direct_text(&secret, frame, info, &writer, &our_key) else {
                continue;
            };
            self.remember(hash);
            self.for_us = true;
            self.contacts.touch_index(index);
            self.counters.dm_rx += 1;
            let contact = &mut self.contacts.entries[index];
            // Upstream: a room server's posts move the contact's sync point.
            if got.txt_type == TXT_FLAGS_SIGNED && got.timestamp > contact.sync_since {
                contact.sync_since = got.timestamp;
            }
            return Some(Event::DirectText {
                from: contact.node_num,
                name: contact.name.clone(),
                key: contact.public_key,
                text: got.text,
                hops: info.path_hash_count,
                timestamp: got.timestamp,
                ack: got.ack.map(|ack| encode_ack(ack, path_len_byte)),
                txt_type: got.txt_type,
                author: got.author,
            });
        }
        None
    }

    /// A PATH from a contact: its route to it (kept for
    /// [`Self::take_learned_path`]) and the ACK it may carry.
    fn path_ack(&mut self, frame: &[u8], info: &FrameInfo) -> Option<Event> {
        let (_, our_key) = self.identity?;
        if info.payload_len < 1 + 1 + 2 + 16 {
            return None;
        }
        let payload = &frame[info.header_len..];
        if payload[0] != our_key[0] {
            return None;
        }
        let src = payload[1];
        for index in 0..self.contacts.entries.len() {
            if self.contacts.entries[index].public_key[0] != src {
                continue;
            }
            let Some(secret) = self.secret(index) else {
                continue;
            };
            let mut plain = [0u8; MAX_CIPHER_LEN];
            let Some(len) = open_datagram(&secret, PayloadType::Path, frame, info, &mut plain)
            else {
                continue;
            };
            self.for_us = true;
            let path_len = plain[0];
            let path_end = 1 + path_bytes(path_len);
            if !valid_path_len(path_len) || path_end >= len {
                return None;
            }
            self.learned = Some(LearnedPath {
                key: self.contacts.entries[index].public_key,
                path_len,
                path: heapless::Vec::from_slice(&plain[1..path_end]).unwrap_or_default(),
            });
            let extra = &plain[path_end..len];
            if extra[0] & 0x0F == 0x03 && extra.len() > 4 {
                let hash = u32::from_le_bytes([extra[1], extra[2], extra[3], extra[4]]);
                return self.settle(hash, false);
            }
            if extra[0] & 0x0F == 0x01 && extra.len() > 1 {
                let route = self
                    .learned
                    .as_ref()
                    .map(|learned| (learned.path_len, learned.path.clone()));
                self.response = Some(Response {
                    key: self.contacts.entries[index].public_key,
                    data: heapless::Vec::from_slice(&extra[1..]).unwrap_or_default(),
                    route,
                    came_along: path_of(frame, info),
                    flooded: false,
                });
            }
            return None;
        }
        None
    }

    /// The route the last frame taught (a PATH from a contact).
    pub fn take_learned_path(&mut self) -> Option<LearnedPath> {
        self.learned.take()
    }

    /// The last frame taught a path or carried a server's answer.
    pub fn has_server_news(&self) -> bool {
        self.learned.is_some() || self.response.is_some()
    }

    /// The server answer the last frame carried.
    pub fn take_response(&mut self) -> Option<Response> {
        self.response.take()
    }

    /// Upstream `onPeerDataRecv` for `PAYLOAD_TYPE_RESPONSE`.
    fn response_datagram(&mut self, frame: &[u8], info: &FrameInfo) -> Option<Event> {
        let (_, our_key) = self.identity?;
        if info.payload_len < 1 + 1 + 2 + 16 {
            return None;
        }
        let payload = &frame[info.header_len..];
        if payload[0] != our_key[0] {
            return None;
        }
        let hash = hash_frame(frame, info);
        if self.seen(hash) {
            return None;
        }
        let src = payload[1];
        for index in 0..self.contacts.entries.len() {
            if self.contacts.entries[index].public_key[0] != src {
                continue;
            }
            let Some(secret) = self.secret(index) else {
                continue;
            };
            let mut plain = [0u8; MAX_CIPHER_LEN];
            let Some(len) = open_datagram(&secret, PayloadType::Response, frame, info, &mut plain)
            else {
                continue;
            };
            self.remember(hash);
            self.for_us = true;
            self.response = Some(Response {
                key: self.contacts.entries[index].public_key,
                data: heapless::Vec::from_slice(&plain[..len]).unwrap_or_default(),
                route: None,
                came_along: path_of(frame, info),
                flooded: crate::admin::is_flood(info),
            });
            return None;
        }
        None
    }

    /// Upstream `createDatagram` for a contact (a request, a keep-alive):
    /// `plain` sealed as `payload_type`, along `route` (path length byte
    /// and hashes) or flooded with `flood_path_len`. `None` for an unknown
    /// contact or when it does not fit.
    pub fn contact_datagram(
        &mut self,
        key: &[u8; 32],
        payload_type: u8,
        plain: &[u8],
        route: Option<(u8, &[u8])>,
        flood_path_len: u8,
        out: &mut [u8; repeater::MAX_FRAME_LEN],
    ) -> Option<usize> {
        let (_, our_key) = self.identity?;
        let index = self
            .contacts
            .entries
            .iter()
            .position(|c| &c.public_key == key)?;
        let secret = self.secret(index)?;
        let mut sealed = [0u8; repeater::MAX_FRAME_LEN];
        let len = seal_datagram(
            &secret,
            payload_type,
            key[0],
            our_key[0],
            plain,
            flood_path_len & 0xC0,
            &mut sealed,
        )?;
        self.contacts.touch_index(index);
        self.counters.tx_sent += 1;
        routed(payload_type, &sealed[2..len], route, flood_path_len, out)
    }

    /// Upstream `checkConnections`: a `KEEP_ALIVE` request to a server we
    /// are logged in to, along `route`, and the ACK hash it answers with
    /// (SHA-256 of the request and our key).
    pub fn keep_alive(
        &mut self,
        key: &[u8; 32],
        now_s: u32,
        route: (u8, &[u8]),
        out: &mut [u8; repeater::MAX_FRAME_LEN],
    ) -> Option<(usize, u32)> {
        let (_, our_key) = self.identity?;
        let sync_since = self.contacts.by_key(key)?.sync_since;
        let mut data = [0u8; 9];
        data[..4].copy_from_slice(&self.next_tx_timestamp(now_s).to_le_bytes());
        data[4] = REQ_KEEP_ALIVE;
        data[5..].copy_from_slice(&sync_since.to_le_bytes());
        let mut sha = Sha256::new();
        sha.update(data);
        sha.update(our_key);
        let digest = sha.finalize();
        let ack = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let len = self.contact_datagram(key, 0x00, &data, Some(route), 0, out)?;
        Some((len, ack))
    }

    /// Upstream `createAnonDatagram` (`ANON_REQ`: a login, an anonymous
    /// request): our key in clear, `plain` sealed with `secret`, the one we
    /// share with `key` (made by the caller outside any lock, review H-14b),
    /// along `route` or flooded.
    pub fn anon_datagram(
        &self,
        key: &[u8; 32],
        secret: &[u8; 32],
        plain: &[u8],
        route: Option<(u8, &[u8])>,
        flood_path_len: u8,
        out: &mut [u8; repeater::MAX_FRAME_LEN],
    ) -> Option<usize> {
        let (_, our_key) = self.identity?;
        let mut cipher = [0u8; MAX_CIPHER_LEN];
        let cipher_len = aes_encrypt(secret, plain, &mut cipher);
        if cipher_len == 0 || 1 + 32 + 2 + cipher_len > MAX_PAYLOAD {
            return None;
        }
        let mut payload = [0u8; MAX_PAYLOAD];
        payload[0] = key[0];
        payload[1..33].copy_from_slice(&our_key);
        payload[33..35].copy_from_slice(&hmac2(secret, &cipher[..cipher_len]));
        payload[35..35 + cipher_len].copy_from_slice(&cipher[..cipher_len]);
        routed(
            0x07,
            &payload[..35 + cipher_len],
            route,
            flood_path_len,
            out,
        )
    }

    /// C++ `exportContacts`, version 3: 16 contacts, favourites first,
    /// then the most recently used, newest first. `advert` copies a
    /// contact's last ADVERT payload into its buffer and returns its length
    /// (0 for none); `route` its learned path, returning the path length
    /// byte (`0xFF` for none).
    pub fn export_contacts(
        &self,
        out: &mut [u8],
        mut advert: impl FnMut(&[u8; 32], &mut [u8]) -> usize,
        mut route: impl FnMut(&[u8; 32], &mut [u8]) -> u8,
    ) -> usize {
        let mut order: heapless::Vec<&Contact, SAVED_MAX> = heapless::Vec::new();
        // C++ picks the newest remaining one each time (no sort code).
        while !order.is_full() {
            let next = self
                .contacts
                .entries
                .iter()
                .filter(|c| !order.iter().any(|o| core::ptr::eq(*o, *c)))
                .max_by_key(|c| (c.is_favourite(), c.last_used));
            match next {
                Some(contact) => {
                    let _ = order.push(contact);
                }
                None => break,
            }
        }
        if out.len() < 5 {
            return 0;
        }
        out[..3].copy_from_slice(SAVED_MAGIC);
        out[3] = SAVED_VERSION;
        out[4] = 0;
        let mut at = 5;
        for contact in order {
            let record_max = SAVED_RECORD_LEN + SAVED_EXTRA_MAX;
            if at + record_max > out.len() {
                break;
            }
            let record = &mut out[at..at + record_max];
            record.fill(0);
            record[..32].copy_from_slice(&contact.public_key);
            record[32..32 + contact.name.len()].copy_from_slice(contact.name.as_bytes());
            let mut i = SAVED_RECORD_LEN;
            record[i] = contact.app_flags;
            record[i + 1] = contact.kind;
            let mut path = [0u8; crate::MAX_PATH_BYTES];
            let path_len = route(&contact.public_key, &mut path);
            let path_len = if path_len != NO_PATH && valid_path_len(path_len) {
                path_len
            } else {
                NO_PATH
            };
            record[i + 2] = path_len;
            i += 3;
            if path_len != NO_PATH {
                let n = path_bytes(path_len);
                record[i..i + n].copy_from_slice(&path[..n]);
                i += n;
            }
            let len = advert(&contact.public_key, &mut record[i + 1..]).min(SAVED_ADVERT_MAX);
            record[i] = len as u8;
            at += i + 1 + len;
            out[4] += 1;
        }
        at
    }

    /// C++ `importContacts` (version 1, C++'s, 2 or 3): oldest first, so
    /// the newest ends up the most recent. The contacts loaded, as node
    /// events for the phone; `advert` gets each saved ADVERT payload,
    /// `route` each saved path (length byte and hashes).
    pub fn import_contacts(
        &mut self,
        image: &[u8],
        mut each: impl FnMut(Event),
        mut advert: impl FnMut(&[u8; 32], &[u8]),
        mut route: impl FnMut(&[u8; 32], u8, &[u8]),
    ) -> usize {
        if image.len() < 5 || &image[..3] != SAVED_MAGIC || !matches!(image[3], 1..=3) {
            return 0;
        }
        let version = image[3];
        let count = usize::from(image[4]);
        if count > SAVED_MAX {
            return 0;
        }
        // Record boundaries first: a short or overlong image loads nothing.
        let mut records: heapless::Vec<(usize, usize), SAVED_MAX> = heapless::Vec::new();
        let mut at = 5;
        for _ in 0..count {
            let Some(len) = saved_record_len(image, at, version) else {
                return 0;
            };
            if at + len > image.len() {
                return 0;
            }
            let _ = records.push((at, len));
            at += len;
        }
        if at != image.len() {
            return 0;
        }
        let our_key = self.identity.map(|(_, key)| key);
        let mut loaded = 0;
        for &(at, len) in records.iter().rev() {
            let record = &image[at..at + len];
            let key: [u8; 32] = record[..32].try_into().unwrap_or([0; 32]);
            if our_key == Some(key) {
                continue;
            }
            let name: Name = sanitized(&record[32..32 + NAME_LEN - 1]);
            let index = self.contacts.upsert(&key, &name);
            if version >= 2 {
                self.contacts.entries[index].app_flags = record[SAVED_RECORD_LEN];
                // Version 3: kind, path length and path before the ADVERT.
                let mut i = SAVED_RECORD_LEN + 1;
                if version == 3 {
                    self.contacts.entries[index].kind = record[i];
                    let path_len = record[i + 1];
                    i += 2;
                    if path_len != NO_PATH {
                        let n = path_bytes(path_len);
                        route(&key, path_len, &record[i..i + n]);
                        i += n;
                    }
                }
                let payload = &record[i + 1..];
                if !payload.is_empty() {
                    advert(&key, payload);
                }
            }
            let contact = &self.contacts.entries[index];
            let group_node = sender_node_num(&contact.name);
            let keyed = node_num_for_key(&key);
            if contact.kind != ADV_TYPE_CHAT {
                each(Event::Node {
                    num: keyed,
                    name: contact.name.clone(),
                    key,
                    kind: contact.kind,
                    position: None,
                    advert_timestamp: 0,
                    new_contact: false,
                    kept: Kept::Contact,
                    retire: [0, 0],
                });
                loaded += 1;
                continue;
            }
            each(Event::Node {
                num: contact.node_num,
                name: contact.name.clone(),
                key,
                kind: ADV_TYPE_CHAT,
                position: None,
                advert_timestamp: 0,
                new_contact: false,
                kept: Kept::Contact,
                retire: [
                    if group_node == contact.node_num {
                        0
                    } else {
                        group_node
                    },
                    if keyed == contact.node_num { 0 } else { keyed },
                ],
            });
            loaded += 1;
        }
        loaded
    }

    /// C++ `contactsFingerprint`: keys and names, order independent.
    pub fn contacts_fingerprint(&self) -> u32 {
        let mut sum: u32 = 0;
        let mut count: u32 = 0;
        for contact in self.contacts.iter() {
            let mut h: u32 = 2_166_136_261;
            let flags = [contact.app_flags, contact.kind];
            for &b in contact
                .public_key
                .iter()
                .chain(contact.name.as_bytes())
                .chain(&flags)
            {
                h = (h ^ u32::from(b)).wrapping_mul(16_777_619);
            }
            sum = sum.wrapping_add(h);
            count += 1;
        }
        let mut h: u32 = 2_166_136_261;
        for b in sum.to_le_bytes().into_iter().chain(count.to_le_bytes()) {
            h = (h ^ u32::from(b)).wrapping_mul(16_777_619);
        }
        h
    }
}

/// C++ `mentionMatchLen`: `name` starts `text` (ASCII case-insensitive) and
/// ends at a non-word character.
fn mention_len(text: &str, name: &str) -> usize {
    let Some(head) = text.get(..name.len()) else {
        return 0;
    };
    if !head.eq_ignore_ascii_case(name) {
        return 0;
    }
    let next = text.as_bytes().get(name.len()).copied().unwrap_or(0);
    if next.is_ascii_alphanumeric() || next == b'_' {
        0
    } else {
        name.len()
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn raw_and_group_data_frames_are_laid_out_as_upstream() {
        assert!(valid_path_len(0));
        assert!(valid_path_len(64)); // 2-byte hashes, no hops
        assert!(!valid_path_len(0xC0)); // hash size 4: reserved
        assert!(!valid_path_len(FLOOD_PATH));
        assert!(!valid_path_len(0x41 + 32)); // 33 two-byte hashes: 66 bytes
        let mut out = [0u8; repeater::MAX_FRAME_LEN];
        // RAW_CUSTOM along a 2-hop, 1-byte path.
        let len = encode_direct(0x0F, 2, &[0xAA, 0xBB], b"data", &mut out).unwrap();
        assert_eq!(
            &out[..len],
            &[0x0F << 2 | 0x02, 2, 0xAA, 0xBB, b'd', b'a', b't', b'a']
        );
        // CONTROL zero hop.
        let len = encode_direct(0x0B, 0, &[], &[0x81, 1], &mut out).unwrap();
        assert_eq!(&out[..len], &[0x0B << 2 | 0x02, 0, 0x81, 1]);
        // A path shorter than its length byte says: refused.
        assert!(encode_direct(0x0F, 3, &[1, 2], b"x", &mut out).is_none());
        // GRP_DATA flood: header, our hash size with no hops, the channel
        // hash, then a MAC and whole AES blocks.
        let key = hashtag_key("#test");
        let len = encode_group_data(&key, 0x1234, b"hello", None, 0x41, &mut out).unwrap();
        assert_eq!(out[0], 0x06 << 2 | 0x01);
        assert_eq!(out[1], 0x40);
        assert_eq!(out[2], channel_hash(&key).unwrap());
        assert_eq!((len - 5) % 16, 0);
        let info = FrameInfo::parse(&out[..len]).unwrap();
        assert_eq!(info.payload_type, PayloadType::GroupData);
        // Too long for a group datagram.
        assert!(
            encode_group_data(&key, 1, &[0; MAX_GROUP_DATA_LEN + 1], None, 0, &mut out).is_none()
        );
    }
    use super::*;
    use crate::repeater::{Identity, Repeater};

    fn identity(byte: u8) -> Identity {
        (byte..=255)
            .find_map(|b| Identity::from_seed(&[b; 32]))
            .unwrap()
    }

    #[test]
    fn group_texts_round_trip_with_the_cpp_prefix_and_cut() {
        let key = [0x42u8; 16];
        let mut frame = [0u8; repeater::MAX_FRAME_LEN];
        let long = "x".repeat(200);
        let (len, truncated) =
            encode_group_text(&key, "Jenny", 7, &long, 0x80, &mut frame).unwrap();
        assert!(truncated);
        assert_eq!(frame[1], 0x80, "our path width");
        let info = FrameInfo::parse(&frame[..len]).unwrap();
        let (text, timestamp) = decode_group_text(&key, &frame[..len], &info).unwrap();
        assert_eq!(timestamp, 7);
        assert_eq!(text.len(), MAX_TEXT_LEN);
        assert!(text.starts_with("Jenny: xxx"));
        // An empty sender still writes ": " like C++.
        let (len, _) = encode_group_text(&key, "", 1, "hi", 0x40, &mut frame).unwrap();
        let info = FrameInfo::parse(&frame[..len]).unwrap();
        assert_eq!(
            decode_group_text(&key, &frame[..len], &info).unwrap().0,
            ": hi"
        );
        assert!(decode_group_text(&[0x43; 16], &frame[..len], &info).is_none());
    }

    #[test]
    fn secrets_are_made_before_the_frame_is_read() {
        // Review H-14b: the node makes the X25519 outside its lock and hands
        // it in; reading the frame then needs no further secret.
        let (alice, bob) = (identity(1), identity(90));
        let mut a = Companion::new();
        a.set_identity(alice.private_key(), alice.public_key);
        let mut b = Companion::new();
        b.set_identity(bob.private_key(), bob.public_key);
        let advert = |id: &Identity, name: &str| {
            let mut r = Repeater::new();
            r.identity = Some(id.clone());
            r.node_type = ADV_TYPE_CHAT;
            let mut frame = [0u8; repeater::MAX_FRAME_LEN];
            let len = r.build_advert(&mut frame, name, 1000, false).unwrap();
            heapless::Vec::<u8, 255>::from_slice(&frame[..len]).unwrap()
        };
        let Some(Event::Node { num: bob_num, .. }) =
            a.handle_frame(&advert(&bob, "Bob"), core::iter::empty(), 0)
        else {
            panic!("contact");
        };
        b.handle_frame(&advert(&alice, "Alice"), core::iter::empty(), 0);

        // Sending: the contact's secret is named, made and installed first.
        let to_bob = |c: &Contact| c.node_num == bob_num;
        assert_eq!(a.secret_needed(to_bob), Some(bob.public_key));
        let secret = a.make_secret(&bob.public_key).unwrap();
        a.install_secret(&bob.public_key, secret);
        assert_eq!(a.secret_needed(to_bob), None);
        let mut frame = [0u8; repeater::MAX_FRAME_LEN];
        let (len, _) = a
            .direct_text(bob_num, 7, "hola", 1_700_000_000, 0, 0, &mut frame)
            .unwrap();

        // Receiving: the frame names the sender's key; once its secret is
        // in, the DM reads and nothing more is wanted.
        let wanted = b.frame_secrets_needed(&frame[..len]);
        assert_eq!(wanted.as_slice(), &[alice.public_key]);
        for key in &wanted {
            let secret = b.make_secret(key).unwrap();
            b.install_secret(key, secret);
        }
        assert!(b.frame_secrets_needed(&frame[..len]).is_empty());
        assert!(matches!(
            b.handle_frame(&frame[..len], core::iter::empty(), 0),
            Some(Event::DirectText { .. })
        ));
        // A flooded channel text or an advert wants none.
        assert!(b.frame_secrets_needed(&advert(&alice, "Alice")).is_empty());

        // A spilled contact is checked with a secret made by the caller.
        assert!(Companion::opens_with(&secret, &frame[..len]));
        assert!(!Companion::opens_with(&[7; 32], &frame[..len]));
    }

    #[test]
    fn both_sides_derive_the_same_secret_and_dms_get_acked() {
        let (alice, bob) = (identity(1), identity(90));
        let ab = shared_secret(&alice.private_key(), &bob.public_key).unwrap();
        assert_eq!(
            ab,
            shared_secret(&bob.private_key(), &alice.public_key).unwrap()
        );

        let mut a = Companion::new();
        a.set_identity(alice.private_key(), alice.public_key);
        let mut b = Companion::new();
        b.set_identity(bob.private_key(), bob.public_key);
        // Each learns the other from a signed ADVERT.
        let advert = |id: &Identity, name: &str| {
            let mut r = Repeater::new();
            r.identity = Some(id.clone());
            r.node_type = ADV_TYPE_CHAT;
            let mut frame = [0u8; repeater::MAX_FRAME_LEN];
            let len = r.build_advert(&mut frame, name, 1000, false).unwrap();
            heapless::Vec::<u8, 255>::from_slice(&frame[..len]).unwrap()
        };
        let Some(Event::Node {
            num: bob_num,
            kind: ADV_TYPE_CHAT,
            ..
        }) = a.handle_frame(&advert(&bob, "Bob"), core::iter::empty(), 0)
        else {
            panic!("contact");
        };
        b.handle_frame(&advert(&alice, "Alice"), core::iter::empty(), 0);
        assert_eq!(a.contacts.len(), 1);

        let mut frame = [0u8; repeater::MAX_FRAME_LEN];
        let (len, _) = a
            .direct_text(bob_num, 77, "hola 👋", 1_700_000_000, 0, 0, &mut frame)
            .unwrap();
        let Some(Event::DirectText {
            text, ack, name, ..
        }) = b.handle_frame(&frame[..len], core::iter::empty(), 0)
        else {
            panic!("dm");
        };
        assert_eq!((text.as_str(), name.as_str()), ("hola 👋", "Alice"));
        assert_eq!(
            a.handle_frame(&ack.unwrap(), core::iter::empty(), 0),
            Some(Event::Delivery {
                from: bob_num,
                packet_id: 77,
                ok: true
            })
        );
        // A second DM times out.
        a.direct_text(bob_num, 78, "?", 1_700_000_001, 0, 0, &mut frame)
            .unwrap();
        let mut events = heapless::Vec::<Event, 2>::new();
        a.service(ACK_TIMEOUT_MS, |e| {
            let _ = events.push(e);
        });
        assert_eq!(
            events[0],
            Event::Delivery {
                from: bob_num,
                packet_id: 78,
                ok: false
            }
        );
        // One that never went out is forgotten, not timed out (M-13c).
        a.direct_text(bob_num, 79, "!", 1_700_000_002, 0, 0, &mut frame)
            .unwrap();
        a.cancel_pending_packet(79);
        let mut late = 0;
        a.service(ACK_TIMEOUT_MS, |_| late += 1);
        assert_eq!(late, 0);

        // From the MeshCore app: Bob by key prefix, the app's timestamp and
        // attempt. Bob's ACK settles it under the ACK the app was told.
        let (len, ack_expected, to, _) = a
            .app_direct_text(
                &bob.public_key[..6],
                1_700_000_100,
                2,
                "app",
                0,
                0,
                &mut frame,
            )
            .unwrap();
        assert_eq!(to, bob_num);
        assert_eq!(
            ack_expected,
            ack_hash(1_700_000_100, 2, "app", &alice.public_key)
        );
        let Some(Event::DirectText {
            text,
            ack,
            timestamp,
            ..
        }) = b.handle_frame(&frame[..len], core::iter::empty(), 0)
        else {
            panic!("dm");
        };
        assert_eq!((text.as_str(), timestamp), ("app", 1_700_000_100));
        assert_eq!(
            a.handle_frame(&ack.unwrap(), core::iter::empty(), 0),
            Some(Event::Delivery {
                from: bob_num,
                packet_id: ack_expected,
                ok: true
            })
        );
        assert!(a
            .app_direct_text(&[0xEE; 6], 1, 0, "x", 0, 0, &mut frame)
            .is_none());
        // The ADVERT filled in the contact's time; removing forgets it.
        assert_eq!(
            a.contacts
                .by_prefix(&bob.public_key[..6])
                .unwrap()
                .last_advert,
            1000
        );
        assert!(a.contacts.remove(&bob.public_key));
        assert!(!a.contacts.remove(&bob.public_key));
    }

    fn advert_at(id: &Identity, name: &str, timestamp: u32) -> heapless::Vec<u8, 255> {
        let mut r = Repeater::new();
        r.identity = Some(id.clone());
        r.node_type = ADV_TYPE_CHAT;
        let mut frame = [0u8; repeater::MAX_FRAME_LEN];
        let len = r.build_advert(&mut frame, name, timestamp, false).unwrap();
        heapless::Vec::from_slice(&frame[..len]).unwrap()
    }

    /// Review WF-01/02/03: every ADVERT is verified (also a known
    /// contact's with the same name), an older one is a replay, and the
    /// name ends with the 32 signed bytes.
    #[test]
    fn adverts_are_verified_newer_and_signed_to_the_end() {
        let (alice, bob) = (identity(1), identity(90));
        let mut a = Companion::new();
        a.set_identity(alice.private_key(), alice.public_key);
        assert!(a
            .handle_frame(&advert_at(&bob, "Bob", 1000), core::iter::empty(), 0)
            .is_some());
        let last = |a: &Companion| a.contacts.by_key(&bob.public_key).unwrap().last_advert;

        // Forged: Bob's key and name, a new timestamp, the old signature.
        let mut forged = advert_at(&bob, "Bob", 1000);
        forged[2 + 32..2 + 36].copy_from_slice(&2000u32.to_le_bytes());
        assert!(a.handle_frame(&forged, core::iter::empty(), 0).is_none());
        assert_eq!(last(&a), 1000);

        // A validly signed older ADVERT is a replay.
        assert!(a
            .handle_frame(&advert_at(&bob, "Bob", 999), core::iter::empty(), 0)
            .is_none());
        assert!(a
            .handle_frame(&advert_at(&bob, "Bob", 1001), core::iter::empty(), 0)
            .is_some());
        assert_eq!(last(&a), 1001);

        // Exactly 32 signed app bytes (flags, the firmware tag and 29 name
        // bytes), then unsigned bytes: they never reach the name.
        let name = "N".repeat(29);
        let mut padded = advert_at(&bob, &name, 1002);
        padded.extend_from_slice(b"EVIL").unwrap();
        let Some(Event::Node { name: got, .. }) = a.handle_frame(&padded, core::iter::empty(), 0)
        else {
            panic!("signed part accepted");
        };
        assert_eq!(got.as_str(), name);
        assert!(!a.addressed_to_us());
    }

    /// Review WF-04/05: 6-byte ACKs (upstream's) settle a delivery, and an
    /// attempt above 3 rides at the tail so each retry differs on air.
    #[test]
    fn long_acks_settle_and_late_attempts_are_encoded() {
        let (alice, bob) = (identity(1), identity(90));
        let mut a = Companion::new();
        a.set_identity(alice.private_key(), alice.public_key);
        let mut b = Companion::new();
        b.set_identity(bob.private_key(), bob.public_key);
        a.handle_frame(&advert_at(&bob, "Bob", 1000), core::iter::empty(), 0);
        b.handle_frame(&advert_at(&alice, "Alice", 1000), core::iter::empty(), 0);

        let mut frame = [0u8; repeater::MAX_FRAME_LEN];
        let (len, expected, _, _) = a
            .app_direct_text(&bob.public_key[..6], 5000, 5, "retry", 0, 0, &mut frame)
            .unwrap();
        let fifth = heapless::Vec::<u8, 255>::from_slice(&frame[..len]).unwrap();
        let (len1, _, _, _) = a
            .app_direct_text(&bob.public_key[..6], 5000, 1, "retry", 0, 0, &mut frame)
            .unwrap();
        assert_ne!(
            &frame[..len1],
            &fifth[..],
            "attempt 5 is not attempt 1 on air"
        );
        assert_eq!(expected, ack_hash(5000, 1, "retry", &alice.public_key));

        let Some(Event::DirectText { text, ack, .. }) =
            b.handle_frame(&fifth, core::iter::empty(), 0)
        else {
            panic!("dm");
        };
        assert!(b.addressed_to_us());
        assert_eq!(text.as_str(), "retry");
        let mut long_ack = heapless::Vec::<u8, 8>::from_slice(&ack.unwrap()).unwrap();
        long_ack.extend_from_slice(&[5, 0x77]).unwrap();
        assert!(matches!(
            a.handle_frame(&long_ack, core::iter::empty(), 0),
            Some(Event::Delivery { ok: true, .. })
        ));

        // Too long is refused, never cut (upstream `composeMsgPacket`).
        let long = "x".repeat(MAX_TEXT_LEN - 1);
        assert!(a
            .app_direct_text(&bob.public_key[..6], 1, 4, &long, 0, 0, &mut frame)
            .is_none());
    }

    #[test]
    fn room_servers_and_repeaters_are_contacts_and_paths_are_learned() {
        let (me, room) = (identity(1), identity(60));
        let mut c = Companion::new();
        c.set_identity(me.private_key(), me.public_key);
        let advert = |id: &Identity, kind: u8, name: &str| {
            let mut r = Repeater::new();
            r.identity = Some(id.clone());
            r.node_type = kind;
            let mut frame = [0u8; repeater::MAX_FRAME_LEN];
            let len = r.build_advert(&mut frame, name, 1000, false).unwrap();
            heapless::Vec::<u8, 255>::from_slice(&frame[..len]).unwrap()
        };
        // Without manual add every kind is added, as upstream; a room
        // server goes to the phone by its key's number.
        let Some(Event::Node {
            num, kind, kept, ..
        }) = c.handle_frame(
            &advert(&room, ADV_TYPE_ROOM, "Salon"),
            core::iter::empty(),
            0,
        )
        else {
            panic!("no node");
        };
        assert_eq!(
            (num, kind, kept),
            (
                node_num_for_key(&room.public_key),
                ADV_TYPE_ROOM,
                Kept::Contact
            )
        );
        let stored = c.contacts.by_key(&room.public_key).unwrap();
        assert_eq!(stored.kind, ADV_TYPE_ROOM);
        // The Meshtastic side cannot text it.
        let mut out = [0u8; repeater::MAX_FRAME_LEN];
        assert!(c
            .direct_text(stored.node_num, 1, "hi", 1000, 0, 0, &mut out)
            .is_none());
        // Manual add with the chat bit only: a repeater is shown, not added.
        c.auto_add = AutoAdd {
            manual: true,
            types: 0x03,
            max_hops: 0,
        };
        let relay = identity(61);
        let Some(Event::Node { kept, kind, .. }) = c.handle_frame(
            &advert(&relay, ADV_TYPE_REPEATER, "Relay"),
            core::iter::empty(),
            0,
        ) else {
            panic!("no node");
        };
        assert_eq!((kept, kind), (Kept::NotAdded, ADV_TYPE_REPEATER));
        assert!(c.contacts.by_key(&relay.public_key).is_none());

        // A PATH from the room server: its route is learned.
        let secret = shared_secret(&room.private_key(), &me.public_key).unwrap();
        let plain = [2, 0xA1, 0xB2, 0x00, 0, 0, 0, 0];
        let mut frame = [0u8; repeater::MAX_FRAME_LEN];
        let len = seal_datagram(
            &secret,
            0x08,
            me.public_key[0],
            room.public_key[0],
            &plain,
            0,
            &mut frame,
        )
        .unwrap();
        assert!(c
            .handle_frame(&frame[..len], core::iter::empty(), 0)
            .is_none());
        assert!(c.addressed_to_us());
        let learned = c.take_learned_path().unwrap();
        assert_eq!((learned.key, learned.path_len), (room.public_key, 2));
        assert_eq!(learned.path.as_slice(), &[0xA1, 0xB2]);
        assert!(c.take_learned_path().is_none());
    }

    #[test]
    fn requests_responses_logins_and_room_posts_as_upstream() {
        let (me, room) = (identity(1), identity(60));
        let mut c = Companion::new();
        c.set_identity(me.private_key(), me.public_key);
        c.contacts.upsert(&room.public_key, "Salon");
        let secret = shared_secret(&room.private_key(), &me.public_key).unwrap();

        // A request, flooded and along a path: the server opens it.
        let mut out = [0u8; repeater::MAX_FRAME_LEN];
        let plain = [1, 2, 3, 4, 0x01, 0, 0, 0, 0];
        let len = c
            .contact_datagram(&room.public_key, 0x00, &plain, None, 0x40, &mut out)
            .unwrap();
        assert_eq!((out[0], out[1]), (0x01, 0x40));
        let info = FrameInfo::parse(&out[..len]).unwrap();
        let mut opened = [0u8; MAX_CIPHER_LEN];
        let n = open_datagram(
            &secret,
            PayloadType::Request,
            &out[..len],
            &info,
            &mut opened,
        )
        .unwrap();
        assert_eq!(&opened[..9], &plain);
        assert!(n >= 9);
        let len = c
            .contact_datagram(
                &room.public_key,
                0x00,
                &plain,
                Some((2, &[7, 8])),
                0,
                &mut out,
            )
            .unwrap();
        assert_eq!(&out[..4], &[0x02, 2, 7, 8]);
        assert!(len > 4);
        assert!(c
            .contact_datagram(&[9; 32], 0x00, &plain, None, 0, &mut out)
            .is_none());

        // Its RESPONSE comes back as the server's answer.
        let answer = [1, 2, 3, 4, b'o', b'k'];
        let len = seal_datagram(
            &secret,
            0x01,
            me.public_key[0],
            room.public_key[0],
            &answer,
            0,
            &mut out,
        )
        .unwrap();
        assert!(c
            .handle_frame(&out[..len], core::iter::empty(), 0)
            .is_none());
        assert!(c.addressed_to_us());
        let response = c.take_response().unwrap();
        assert_eq!(response.key, room.public_key);
        assert_eq!(&response.data[..6], &answer);
        assert!(response.route.is_none());

        // A PATH carrying a response (a path discovery's answer): both the
        // route and the answer, with the path it came along.
        let in_path = [1, 0x55, 0x01, 1, 2, 3, 4, 0xEE];
        let len = seal_datagram(
            &secret,
            0x08,
            me.public_key[0],
            room.public_key[0],
            &in_path,
            0,
            &mut out,
        )
        .unwrap();
        assert!(c
            .handle_frame(&out[..len], core::iter::empty(), 0)
            .is_none());
        let response = c.take_response().unwrap();
        assert_eq!(
            response.route.as_ref().map(|(l, p)| (*l, p.as_slice())),
            Some((1, &[0x55][..]))
        );
        assert_eq!(&response.data[..5], &[1, 2, 3, 4, 0xEE]);
        assert_eq!(response.came_along.0, 0);
        assert!(c.take_learned_path().is_some());

        // A login (ANON_REQ): our key in clear, sealed with the shared secret.
        let login = [9, 9, 9, 9, b'p', b'w'];
        let len = c
            .anon_datagram(
                &room.public_key,
                &c.make_secret(&room.public_key).unwrap(),
                &login,
                None,
                0,
                &mut out,
            )
            .unwrap();
        assert_eq!(out[0], (0x07 << 2) | 0x01);
        assert_eq!(out[2], room.public_key[0]);
        assert_eq!(&out[3..35], &me.public_key);
        let mac = hmac2(&secret, &out[37..len]);
        assert_eq!(&out[35..37], &mac);
        // Review H-17a: a request too long for one frame is refused, not a
        // panic.
        assert!(c
            .anon_datagram(&room.public_key, &secret, &[0; 177], None, 0, &mut out)
            .is_none());

        // A room server's signed post: its author, an ACK hashed with our key,
        // and the contact's sync point moves.
        let mut post = heapless::Vec::<u8, 64>::new();
        post.extend_from_slice(&500u32.to_le_bytes()).unwrap();
        post.push(TXT_FLAGS_SIGNED << 2).unwrap();
        post.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]).unwrap();
        post.extend_from_slice(b"hi room").unwrap();
        let len = seal_datagram(
            &secret,
            0x02,
            me.public_key[0],
            room.public_key[0],
            &post,
            0,
            &mut out,
        )
        .unwrap();
        let Some(Event::DirectText {
            text,
            txt_type,
            author,
            ack,
            ..
        }) = c.handle_frame(&out[..len], core::iter::empty(), 0)
        else {
            panic!("no post");
        };
        assert_eq!(
            (text.as_str(), txt_type, author),
            ("hi room", TXT_FLAGS_SIGNED, [0xAA, 0xBB, 0xCC, 0xDD])
        );
        let mut sha = Sha256::new();
        sha.update(&post);
        sha.update(me.public_key);
        let digest = sha.finalize();
        assert_eq!(
            &ack.unwrap()[2..6],
            &digest[..4],
            "the ACK frame carries it"
        );
        assert_eq!(c.contacts.by_key(&room.public_key).unwrap().sync_since, 500);
        // A CLI reply: no ACK.
        let mut reply = heapless::Vec::<u8, 64>::new();
        reply.extend_from_slice(&501u32.to_le_bytes()).unwrap();
        reply.push(TXT_FLAGS_CLI_DATA << 2).unwrap();
        reply.extend_from_slice(b"> OK").unwrap();
        let len = seal_datagram(
            &secret,
            0x02,
            me.public_key[0],
            room.public_key[0],
            &reply,
            0,
            &mut out,
        )
        .unwrap();
        let Some(Event::DirectText { txt_type, ack, .. }) =
            c.handle_frame(&out[..len], core::iter::empty(), 0)
        else {
            panic!("no reply");
        };
        assert_eq!((txt_type, ack), (TXT_FLAGS_CLI_DATA, None));
    }

    #[test]
    fn the_apps_auto_add_rules() {
        let me = Identity::from_seed(&[1; 32]).unwrap();
        let advert = |seed: u8, path: &[u8]| {
            let mut r = Repeater::new();
            r.identity = Identity::from_seed(&[seed; 32]);
            r.node_type = ADV_TYPE_CHAT;
            let mut frame = [0u8; repeater::MAX_FRAME_LEN];
            let len = r.build_advert(&mut frame, "Eevee", 1000, true).unwrap();
            // Rebuilt with `path` (one byte per hop).
            let mut out = heapless::Vec::<u8, 255>::new();
            out.extend_from_slice(&[frame[0], path.len() as u8])
                .unwrap();
            out.extend_from_slice(path).unwrap();
            out.extend_from_slice(&frame[2..len]).unwrap();
            out
        };
        let kept =
            |c: &mut Companion, frame: &[u8]| match c.handle_frame(frame, core::iter::empty(), 0) {
                Some(Event::Node { kept, .. }) => kept,
                other => panic!("{other:?}"),
            };
        let mut c = Companion::new();
        c.set_identity(me.private_key(), me.public_key);

        // Manual add without the chat bit: shown, not added.
        c.auto_add = AutoAdd {
            manual: true,
            types: 0x01,
            max_hops: 0,
        };
        assert_eq!(kept(&mut c, &advert(2, &[])), Kept::NotAdded);
        assert_eq!(c.contacts.len(), 0);
        // With it, but over the hop limit (3: up to 2 hops).
        c.auto_add = AutoAdd {
            manual: true,
            types: 0x03,
            max_hops: 3,
        };
        assert_eq!(kept(&mut c, &advert(3, &[9, 9, 9])), Kept::NotAdded);
        assert_eq!(kept(&mut c, &advert(4, &[9, 9])), Kept::Contact);
        assert_eq!(c.contacts.len(), 1);

        // Full: overwrite off keeps the list, on replaces the oldest.
        c.auto_add = AutoAdd {
            manual: false,
            types: 0x00,
            max_hops: 0,
        };
        for i in 0..CONTACTS_MAX as u8 - 1 {
            c.contacts.upsert(&[100 + i; 32], "x");
        }
        assert_eq!(kept(&mut c, &advert(5, &[])), Kept::Full);
        c.auto_add.types = 0x01;
        assert_eq!(
            kept(&mut c, &advert(6, &[])),
            Kept::Replaced(Identity::from_seed(&[4; 32]).unwrap().public_key)
        );
    }

    #[test]
    fn pushed_out_contacts_are_handed_over_and_come_back_as_they_were() {
        let mut c = Companion::new();
        for i in 0..CONTACTS_MAX as u8 {
            c.contacts.upsert(&[i; 32], "x");
        }
        let num = c.contacts.by_key(&[0; 32]).unwrap().node_num;
        c.contacts.by_key_mut(&[0; 32]).unwrap().app_flags = 0;
        assert!(c.contacts.take_spilled().is_empty());
        // Full, no overwrite: refused, unless the node keeps spilled ones.
        assert!(c.contacts.try_add(&[200; 32], "new", false).is_none());
        c.contacts.spill = true;
        assert_eq!(
            c.contacts.try_add(&[200; 32], "new", false).unwrap().1,
            None
        );
        let out = c.contacts.take_spilled();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].public_key, [0; 32]);
        // Back in: same node number and fields; another one goes out.
        let mut back = out[0].clone();
        back.app_flags = FLAG_FAVOURITE;
        back.lastmod = 77;
        let index = c.contacts.restore(back);
        let restored = c.contacts.by_key(&[0; 32]).unwrap();
        assert_eq!(restored.node_num, num);
        assert!(restored.is_favourite());
        assert_eq!(restored.lastmod, 77);
        assert!(index < CONTACTS_MAX);
        assert_eq!(c.contacts.take_spilled().len(), 1);
    }

    #[test]
    fn a_full_table_evicts_the_oldest_non_favourite() {
        let mut c = Companion::new();
        for i in 0..CONTACTS_MAX as u8 {
            c.contacts.upsert(&[i; 32], "x");
        }
        c.contacts.by_key_mut(&[0; 32]).unwrap().app_flags = FLAG_FAVOURITE;
        c.contacts.upsert(&[200; 32], "new");
        assert!(c.contacts.by_key(&[0; 32]).is_some(), "the favourite stays");
        assert!(
            c.contacts.by_key(&[1; 32]).is_none(),
            "the oldest other goes"
        );
    }

    #[test]
    fn contacts_survive_the_flash_image_and_mentions_are_bracketed() {
        let mut c = Companion::new();
        c.contacts.upsert(&[3; 32], "Bob Builder");
        c.contacts.upsert(&[4; 32], "Bob");
        c.contacts.by_key_mut(&[4; 32]).unwrap().app_flags = FLAG_FAVOURITE;
        c.contacts.by_key_mut(&[4; 32]).unwrap().kind = ADV_TYPE_ROOM;
        let mut image = [0u8; SAVED_IMAGE_MAX];
        // Bob (a favourite room server) has a saved ADVERT and a two-hop
        // path, Bob Builder neither.
        let len = c.export_contacts(
            &mut image,
            |key, out| {
                if key == &[4; 32] {
                    out[..3].copy_from_slice(b"adv");
                    3
                } else {
                    0
                }
            },
            |key, out| {
                if key == &[4; 32] {
                    out[..2].copy_from_slice(&[0xA1, 0xB2]);
                    2
                } else {
                    0xFF
                }
            },
        );
        assert_eq!(len, 5 + (72 + 4 + 2 + 3) + (72 + 4));
        assert_eq!(&image[..5], b"MCC\x03\x02");
        // Favourite first: flags, kind, path, then its ADVERT.
        assert_eq!(&image[5..37], &[4; 32]);
        assert_eq!(
            &image[5 + 72..5 + 72 + 9],
            &[
                FLAG_FAVOURITE,
                ADV_TYPE_ROOM,
                2,
                0xA1,
                0xB2,
                3,
                b'a',
                b'd',
                b'v'
            ]
        );
        let mut d = Companion::new();
        let mut adverts = heapless::Vec::<([u8; 32], heapless::Vec<u8, 8>), 2>::new();
        let mut routes = heapless::Vec::<([u8; 32], u8, heapless::Vec<u8, 8>), 2>::new();
        let mut events = heapless::Vec::<(u32, u8), 2>::new();
        let loaded = d.import_contacts(
            &image[..len],
            |event| {
                if let Event::Node { num, kind, .. } = event {
                    let _ = events.push((num, kind));
                }
            },
            |key, payload| {
                let _ = adverts.push((*key, heapless::Vec::from_slice(payload).unwrap()));
            },
            |key, path_len, path| {
                let _ = routes.push((*key, path_len, heapless::Vec::from_slice(path).unwrap()));
            },
        );
        assert_eq!(loaded, 2);
        assert_eq!(adverts.len(), 1);
        assert_eq!(adverts[0].0, [4; 32]);
        assert_eq!(adverts[0].1.as_slice(), b"adv");
        assert_eq!(routes.len(), 1);
        assert_eq!((routes[0].0, routes[0].1), ([4; 32], 2));
        assert_eq!(routes[0].2.as_slice(), &[0xA1, 0xB2]);
        assert_eq!(d.contacts_fingerprint(), c.contacts_fingerprint());
        assert_eq!(d.contacts.by_key(&[3; 32]).unwrap().name, "Bob Builder");
        assert!(d.contacts.by_key(&[4; 32]).unwrap().is_favourite());
        assert_eq!(d.contacts.by_key(&[4; 32]).unwrap().kind, ADV_TYPE_ROOM);
        // The room server goes to the phone by its key's number.
        assert!(events.contains(&(node_num_for_key(&[4; 32]), ADV_TYPE_ROOM)));
        // A cut image loads nothing.
        assert_eq!(
            d.import_contacts(&image[..len - 1], |_| {}, |_, _| {}, |_, _, _| {}),
            0
        );

        // Version 2 still loads: flags and ADVERT, a chat contact.
        let mut v2 = [0u8; 5 + 72 + 2];
        v2[..5].copy_from_slice(b"MCC\x02\x01");
        v2[5..37].copy_from_slice(&[8; 32]);
        v2[37..40].copy_from_slice(b"Eva");
        v2[5 + 72] = FLAG_FAVOURITE;
        let mut f = Companion::new();
        assert_eq!(f.import_contacts(&v2, |_| {}, |_, _| {}, |_, _, _| {}), 1);
        let eva = f.contacts.by_key(&[8; 32]).unwrap();
        assert!(eva.is_favourite() && eva.kind == ADV_TYPE_CHAT);

        // C++'s version 1 still loads: key and name only.
        let mut v1 = [0u8; 5 + 72];
        v1[..5].copy_from_slice(b"MCC\x01\x01");
        v1[5..37].copy_from_slice(&[7; 32]);
        v1[37..40].copy_from_slice(b"Ana");
        let mut e = Companion::new();
        assert_eq!(e.import_contacts(&v1, |_| {}, |_, _| {}, |_, _, _| {}), 1);
        assert_eq!(e.contacts.by_key(&[7; 32]).unwrap().name, "Ana");
        assert!(!e.contacts.by_key(&[7; 32]).unwrap().is_favourite());

        d.note_recent(9, "Ana");
        let out = d.prepare_group_text("hi @bob builder and @carl!", 9, core::iter::empty());
        assert_eq!(out, "@[Ana] hi @[Bob Builder] and @[carl]!");
    }
}
