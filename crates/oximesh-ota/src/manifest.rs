// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The manifest: what an update is, and who signed it.

use oximesh_crypto::{xeddsa_sign, xeddsa_verify, XEDDSA_SIGNATURE_LEN};
use sha2::{Digest, Sha256};

use crate::{Stream, BLOCK_LEN};

/// The manifest on the wire and in flash.
pub const MANIFEST_LEN: usize = 192;

/// The part the signature covers.
const SIGNED_LEN: usize = MANIFEST_LEN - XEDDSA_SIGNATURE_LEN;

/// A block table entry: the first bytes of the block's SHA-256.
pub const HASH_LEN: usize = 16;

/// Board name and version text, zero padded.
pub const NAME_LEN: usize = 24;

const MAGIC: [u8; 4] = *b"OXOT";
const FORMAT: u8 = 1;
const FLAG_DOWNGRADE: u8 = 0x01;

/// The table entry of a block.
pub fn block_hash(block: &[u8]) -> [u8; HASH_LEN] {
    let digest = Sha256::digest(block);
    let mut hash = [0u8; HASH_LEN];
    hash.copy_from_slice(&digest[..HASH_LEN]);
    hash
}

/// Why a node does not take an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The image is for another board.
    OtherBoard,
    /// The node already runs this build or a newer one.
    NotNewer,
}

/// One update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// May replace a newer build.
    pub downgrade: bool,
    /// The build number: only a higher one replaces a firmware.
    pub build: u32,
    /// Image length in bytes.
    pub image_size: u32,
    /// SHA-256 of the image.
    pub image_hash: [u8; 32],
    /// SHA-256 of the block table.
    pub table_hash: [u8; 32],
    /// The board the image is for, zero padded.
    pub board: [u8; NAME_LEN],
    /// The firmware version, zero padded.
    pub version: [u8; NAME_LEN],
    /// XEdDSA signature over the fields above; zeroes when unsigned.
    pub signature: [u8; XEDDSA_SIGNATURE_LEN],
}

/// `text` as a zero-padded name; `None` when it does not fit.
pub fn name(text: &str) -> Option<[u8; NAME_LEN]> {
    let mut out = [0u8; NAME_LEN];
    out.get_mut(..text.len())?.copy_from_slice(text.as_bytes());
    Some(out)
}

fn text(name: &[u8; NAME_LEN]) -> &str {
    let len = name.iter().position(|&byte| byte == 0).unwrap_or(NAME_LEN);
    core::str::from_utf8(&name[..len]).unwrap_or("")
}

impl Manifest {
    /// The manifest of `image`, unsigned, and its block table through
    /// `table` (called once per block, in order).
    pub fn describe(
        image: &[u8],
        board: [u8; NAME_LEN],
        version: [u8; NAME_LEN],
        build: u32,
        mut table: impl FnMut([u8; HASH_LEN]),
    ) -> Self {
        let mut table_hash = Sha256::new();
        for block in image.chunks(BLOCK_LEN) {
            let hash = block_hash(block);
            table_hash.update(hash);
            table(hash);
        }
        Self {
            downgrade: false,
            build,
            image_size: image.len() as u32,
            image_hash: Sha256::digest(image).into(),
            table_hash: table_hash.finalize().into(),
            board,
            version,
            signature: [0; XEDDSA_SIGNATURE_LEN],
        }
    }

    /// The board name.
    pub fn board(&self) -> &str {
        text(&self.board)
    }

    /// The firmware version.
    pub fn version(&self) -> &str {
        text(&self.version)
    }

    /// The wire and flash form.
    pub fn to_bytes(&self) -> [u8; MANIFEST_LEN] {
        let mut out = [0u8; MANIFEST_LEN];
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = FORMAT;
        out[5] = if self.downgrade { FLAG_DOWNGRADE } else { 0 };
        // 6..8 reserved, zero.
        out[8..12].copy_from_slice(&self.build.to_le_bytes());
        out[12..16].copy_from_slice(&self.image_size.to_le_bytes());
        out[16..48].copy_from_slice(&self.image_hash);
        out[48..80].copy_from_slice(&self.table_hash);
        out[80..104].copy_from_slice(&self.board);
        out[104..128].copy_from_slice(&self.version);
        out[SIGNED_LEN..].copy_from_slice(&self.signature);
        out
    }

    /// Reads the wire form. `None` for another format or an empty image.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; MANIFEST_LEN] = bytes.get(..MANIFEST_LEN)?.try_into().ok()?;
        if bytes[0..4] != MAGIC || bytes[4] != FORMAT || bytes[6..8] != [0, 0] {
            return None;
        }
        let word = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let manifest = Self {
            downgrade: bytes[5] & FLAG_DOWNGRADE != 0,
            build: word(8),
            image_size: word(12),
            image_hash: bytes[16..48].try_into().ok()?,
            table_hash: bytes[48..80].try_into().ok()?,
            board: bytes[80..104].try_into().ok()?,
            version: bytes[104..128].try_into().ok()?,
            signature: bytes[SIGNED_LEN..].try_into().ok()?,
        };
        // Unknown flag bits would not survive `to_bytes`, and the
        // signature covers them.
        (manifest.image_size != 0 && bytes[5] & !FLAG_DOWNGRADE == 0).then_some(manifest)
    }

    /// What names this update in every message: the first bytes of the
    /// SHA-256 of the wire form.
    pub fn id(&self) -> u32 {
        let digest = Sha256::digest(self.to_bytes());
        u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
    }

    /// Signs with a Curve25519 private key; `random` is the XEdDSA hedge.
    pub fn sign(&mut self, private: &[u8; 32], random: [u8; 32]) {
        self.signature = xeddsa_sign(private, &self.to_bytes()[..SIGNED_LEN], random);
    }

    /// True when `key` signed this manifest.
    pub fn signed_by(&self, key: &[u8; 32]) -> bool {
        xeddsa_verify(key, &self.to_bytes()[..SIGNED_LEN], &self.signature)
    }

    /// Why a node of `board` running `build` does not install this.
    pub fn refusal(&self, board: &str, build: u32) -> Option<Refusal> {
        if self.board() != board {
            Some(Refusal::OtherBoard)
        } else if self.build <= build && !self.downgrade {
            Some(Refusal::NotNewer)
        } else {
            None
        }
    }

    /// Length of a stream in bytes.
    pub fn stream_len(&self, stream: Stream) -> u32 {
        match stream {
            Stream::Image => self.image_size,
            Stream::Table => self.image_size.div_ceil(BLOCK_LEN as u32) * HASH_LEN as u32,
        }
    }

    /// Blocks of a stream.
    pub fn blocks(&self, stream: Stream) -> u16 {
        self.stream_len(stream).div_ceil(BLOCK_LEN as u32) as u16
    }

    /// Length of one block of a stream; 0 past its end.
    pub fn block_len(&self, stream: Stream, block: u16) -> usize {
        let start = u32::from(block) * BLOCK_LEN as u32;
        self.stream_len(stream)
            .saturating_sub(start)
            .min(BLOCK_LEN as u32) as usize
    }
}
