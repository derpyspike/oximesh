// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Firmware updates in checked blocks (see `docs/ota-plan.md` and
//! `docs/ota-protocol.md`).
//!
//! An update is described by a signed [`Manifest`]. The image travels in
//! 4 KiB blocks; a table with one hash per block travels first, so a block
//! is checked before it is written. Nothing here knows about radios, flash
//! chips or timers: the firmware hands in the messages it receives and a
//! [`Slot`] to store into, and sends the messages it gets back.

#![no_std]

#[cfg(test)]
extern crate std;

mod manifest;
mod receiver;
mod slot;
mod wire;

pub use manifest::{block_hash, name, Manifest, Refusal, HASH_LEN, MANIFEST_LEN, NAME_LEN};
pub use receiver::{Event, Receiver};
pub use slot::{read_chunk, stored_manifest, verify_stored, Slot, TRAILER_LEN};
pub use wire::{Message, Stream, MAX_MESSAGE_LEN};

/// The image and the block table travel in blocks of this size: a flash
/// sector.
pub const BLOCK_LEN: usize = 4096;

/// A block travels in chunks of at most this size, one per frame.
pub const CHUNK_LEN: usize = 200;

/// Chunks of a full block.
pub const CHUNKS_PER_BLOCK: usize = BLOCK_LEN.div_ceil(CHUNK_LEN);

/// The chunks of a block of `len` bytes, as a bitmap with one bit each.
pub const fn all_chunks(len: usize) -> u32 {
    (1u32 << len.div_ceil(CHUNK_LEN)) - 1
}
