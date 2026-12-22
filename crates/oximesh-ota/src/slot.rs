// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Where an update is stored: an app slot, with the manifest and the block
//! table at its end.
//!
//! ```text
//! | image ........ | unused | block table (4 sectors) | manifest (1 sector) |
//! 0                          capacity - 20480           capacity - 4096
//! ```
//!
//! The image is where the bootloader expects it. The trailer travels with
//! it: a node that installed an update can serve the same update from the
//! slot it now runs from.

use sha2::{Digest, Sha256};

use crate::manifest::HASH_LEN;
use crate::{Manifest, Stream, BLOCK_LEN, CHUNK_LEN, MANIFEST_LEN};

/// Table area: 4 sectors hold 1024 entries, an image of up to 4 MiB.
const TABLE_AREA: u32 = 4 * BLOCK_LEN as u32;

/// The end of a slot that is not the image's.
pub const TRAILER_LEN: u32 = TABLE_AREA + BLOCK_LEN as u32;

/// An app slot.
pub trait Slot {
    /// Slot size in bytes, a multiple of [`BLOCK_LEN`].
    fn capacity(&self) -> u32;
    /// Reads `out.len()` bytes at `offset`. False when the flash failed.
    fn read(&mut self, offset: u32, out: &mut [u8]) -> bool;
    /// Erases the sector at `offset` (a multiple of [`BLOCK_LEN`]). False
    /// when the flash failed.
    fn erase_block(&mut self, offset: u32) -> bool;
    /// Writes into an erased part of a sector: at most [`MANIFEST_LEN`]
    /// bytes, at an offset that is a multiple of 4. False when the flash
    /// failed.
    fn write(&mut self, offset: u32, bytes: &[u8]) -> bool;
}

/// Flash is read in pieces of this size: nothing here holds a whole block
/// in RAM.
const PIECE: usize = 256;

/// Feeds `len` bytes of the slot at `offset` into `hash`.
fn hash_range(slot: &mut impl Slot, hash: &mut Sha256, mut offset: u32, mut len: usize) -> bool {
    let mut piece = [0u8; PIECE];
    while len > 0 {
        let take = len.min(PIECE);
        if !slot.read(offset, &mut piece[..take]) {
            return false;
        }
        hash.update(&piece[..take]);
        offset += take as u32;
        len -= take;
    }
    true
}

/// The table entry the slot's content gives for an image block; `None`
/// when the flash failed or the block is outside the slot.
pub(crate) fn stored_block_hash(
    slot: &mut impl Slot,
    manifest: &Manifest,
    block: u16,
) -> Option<[u8; HASH_LEN]> {
    let at = offset(slot, manifest, Stream::Image, block)?;
    let mut hash = Sha256::new();
    if !hash_range(
        slot,
        &mut hash,
        at,
        manifest.block_len(Stream::Image, block),
    ) {
        return None;
    }
    let digest = hash.finalize();
    let mut entry = [0u8; HASH_LEN];
    entry.copy_from_slice(&digest[..HASH_LEN]);
    Some(entry)
}

/// Where a block of a stream is in the slot; `None` when it is outside.
pub(crate) fn offset(
    slot: &impl Slot,
    manifest: &Manifest,
    stream: Stream,
    block: u16,
) -> Option<u32> {
    let trailer = slot.capacity().checked_sub(TRAILER_LEN)?;
    let at = u32::from(block) * BLOCK_LEN as u32;
    let len = manifest.block_len(stream, block) as u32;
    match stream {
        Stream::Image => (len != 0 && at + len <= trailer).then_some(at),
        Stream::Table => (len != 0 && at + len <= TABLE_AREA).then_some(trailer + at),
    }
}

pub(crate) fn manifest_offset(slot: &impl Slot) -> Option<u32> {
    slot.capacity().checked_sub(BLOCK_LEN as u32)
}

/// The manifest a slot holds, if any. It says nothing about how much of
/// the update is there: see [`verify_stored`].
pub fn stored_manifest(slot: &mut impl Slot) -> Option<Manifest> {
    let mut bytes = [0u8; MANIFEST_LEN];
    let at = manifest_offset(slot)?;
    if !slot.read(at, &mut bytes) {
        return None;
    }
    let manifest = Manifest::from_bytes(&bytes)?;
    // An image that reaches into the trailer is not one this code stored.
    offset(
        slot,
        &manifest,
        Stream::Image,
        manifest.blocks(Stream::Image).checked_sub(1)?,
    )?;
    Some(manifest)
}

/// SHA-256 of a stream as the slot holds it.
pub(crate) fn stream_hash(
    slot: &mut impl Slot,
    manifest: &Manifest,
    stream: Stream,
) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    for block in 0..manifest.blocks(stream) {
        let at = offset(slot, manifest, stream, block)?;
        if !hash_range(slot, &mut hash, at, manifest.block_len(stream, block)) {
            return None;
        }
    }
    Some(hash.finalize().into())
}

/// True when the slot holds the whole update of `manifest`: table and
/// image hash as the manifest says.
pub fn verify_stored(slot: &mut impl Slot, manifest: &Manifest) -> bool {
    stream_hash(slot, manifest, Stream::Table) == Some(manifest.table_hash)
        && stream_hash(slot, manifest, Stream::Image) == Some(manifest.image_hash)
}

/// Reads one chunk for a [`crate::Message::Data`]; returns its length.
/// `None` when the update has no such chunk.
pub fn read_chunk(
    slot: &mut impl Slot,
    manifest: &Manifest,
    stream: Stream,
    block: u16,
    chunk: u8,
    out: &mut [u8; CHUNK_LEN],
) -> Option<usize> {
    let block_len = manifest.block_len(stream, block);
    let start = usize::from(chunk) * CHUNK_LEN;
    let len = block_len.checked_sub(start)?.min(CHUNK_LEN);
    if len == 0 {
        return None;
    }
    let at = offset(slot, manifest, stream, block)? + start as u32;
    slot.read(at, &mut out[..len]).then_some(len)
}
