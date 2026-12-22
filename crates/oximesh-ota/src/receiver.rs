// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The receiving side: asks for one block at a time, writes its chunks as
//! they come, and counts the block only when its hash is right.

use crate::manifest::HASH_LEN;
use crate::slot::{manifest_offset, offset, stored_block_hash, stored_manifest, stream_hash, Slot};
use crate::{all_chunks, Manifest, Message, Stream, CHUNK_LEN};

/// What a message did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Not a chunk this receiver waits for.
    Ignored,
    /// A chunk was written; its block is not complete yet.
    Stored,
    /// A block is complete and right: ask for the next one.
    Next,
    /// A block did not match its hash: ask for it again.
    BlockRejected,
    /// The table did not match the manifest: it starts over.
    TableRejected,
    /// The whole image is stored and matches the manifest.
    Complete,
    /// The flash failed, or the image does not match its manifest.
    Failed,
}

/// One update being received into a slot.
///
/// Nothing of the update is kept in RAM: a chunk goes straight into the
/// flash sector of its block, which is erased when the block's first chunk
/// arrives. A block that turns out wrong is erased and fetched again. What
/// counts is always what the slot holds, so a reboot loses at most the
/// block that was on its way.
#[derive(Debug)]
pub struct Receiver {
    manifest: Manifest,
    id: u32,
    stream: Stream,
    block: u16,
    /// Chunks of the current block that are written.
    have: u32,
    /// The current block's sector is erased and takes chunks.
    erased: bool,
    done: bool,
}

impl Receiver {
    /// Starts or resumes `manifest` in `slot`. Blocks the slot already
    /// holds are not asked for again, whether from an interrupted transfer
    /// or from an older image with the same content.
    ///
    /// `None` when the image does not fit or the flash failed. The caller
    /// has checked the signature and [`Manifest::refusal`].
    pub fn start(manifest: Manifest, slot: &mut impl Slot) -> Option<Self> {
        let last_image = manifest.blocks(Stream::Image).checked_sub(1)?;
        let last_table = manifest.blocks(Stream::Table).checked_sub(1)?;
        offset(slot, &manifest, Stream::Image, last_image)?;
        offset(slot, &manifest, Stream::Table, last_table)?;

        let mut receiver = Self {
            id: manifest.id(),
            manifest,
            stream: Stream::Table,
            block: 0,
            have: 0,
            erased: false,
            done: false,
        };
        if stored_manifest(slot).as_ref() != Some(&receiver.manifest) {
            let at = manifest_offset(slot)?;
            if !slot.erase_block(at) || !slot.write(at, &receiver.manifest.to_bytes()) {
                return None;
            }
        }
        if stream_hash(slot, &receiver.manifest, Stream::Table)
            == Some(receiver.manifest.table_hash)
        {
            receiver.stream = Stream::Image;
            if receiver.skip_stored(slot) == Event::Failed {
                return None;
            }
        }
        Some(receiver)
    }

    /// The update being received.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// True once the whole image is stored and checked.
    pub fn is_complete(&self) -> bool {
        self.done
    }

    /// Image blocks stored so far, and how many the image has.
    pub fn progress(&self) -> (u16, u16) {
        let total = self.manifest.blocks(Stream::Image);
        match (self.done, self.stream) {
            (true, _) => (total, total),
            (false, Stream::Table) => (0, total),
            (false, Stream::Image) => (self.block, total),
        }
    }

    /// What to ask the sender now: the missing chunks of the current block.
    /// Send it again when nothing came for a while. `None` when complete.
    ///
    /// Before a block is asked for the first time its sector is erased
    /// here, not when its first chunk arrives: an erase stops the chip for
    /// tens of milliseconds, and the bytes of the next chunk, already on
    /// their way over a serial line, would be lost.
    pub fn request(&mut self, slot: &mut impl Slot) -> Option<Message<'static>> {
        if self.done {
            return None;
        }
        if !self.erased {
            // A failed erase is found again, and reported, by `handle`.
            self.erased = offset(slot, &self.manifest, self.stream, self.block)
                .is_some_and(|at| slot.erase_block(at));
        }
        let len = self.manifest.block_len(self.stream, self.block);
        Some(Message::Get {
            id: self.id,
            stream: self.stream,
            block: self.block,
            chunks: all_chunks(len) & !self.have,
        })
    }

    /// Takes a message from the sender.
    pub fn handle(&mut self, message: &Message<'_>, slot: &mut impl Slot) -> Event {
        let &Message::Data {
            id,
            stream,
            block,
            chunk,
            bytes,
        } = message
        else {
            return Event::Ignored;
        };
        if self.done || id != self.id || stream != self.stream || block != self.block {
            return Event::Ignored;
        }
        let len = self.manifest.block_len(stream, block);
        let start = usize::from(chunk) * CHUNK_LEN;
        let bit = 1u32.checked_shl(u32::from(chunk)).unwrap_or(0);
        if all_chunks(len) & bit == 0
            || self.have & bit != 0
            || bytes.len() != (len - start).min(CHUNK_LEN)
        {
            return Event::Ignored;
        }
        let Some(at) = offset(slot, &self.manifest, stream, block) else {
            return self.fail();
        };
        if !self.erased {
            // A chunk nobody asked for with `request`: whatever the sector
            // held, a half block from before a reboot or a wrong one, goes.
            if !slot.erase_block(at) {
                return self.fail();
            }
            self.erased = true;
        }
        if !slot.write(at + start as u32, bytes) {
            return self.fail();
        }
        self.have |= bit;
        if self.have != all_chunks(len) {
            return Event::Stored;
        }

        self.have = 0;
        self.erased = false;
        match stream {
            Stream::Table => {
                self.block += 1;
                if self.block < self.manifest.blocks(Stream::Table) {
                    return Event::Next;
                }
                self.block = 0;
                if stream_hash(slot, &self.manifest, Stream::Table)
                    != Some(self.manifest.table_hash)
                {
                    return Event::TableRejected;
                }
                self.stream = Stream::Image;
                self.skip_stored(slot)
            }
            Stream::Image => {
                if stored_block_hash(slot, &self.manifest, block) != self.table_entry(slot, block) {
                    return Event::BlockRejected;
                }
                self.block += 1;
                self.skip_stored(slot)
            }
        }
    }

    fn fail(&mut self) -> Event {
        self.done = true;
        Event::Failed
    }

    fn table_entry(&self, slot: &mut impl Slot, block: u16) -> Option<[u8; HASH_LEN]> {
        let table = offset(slot, &self.manifest, Stream::Table, 0)?;
        let mut entry = [0u8; HASH_LEN];
        slot.read(table + u32::from(block) * HASH_LEN as u32, &mut entry)
            .then_some(entry)
    }

    /// Moves past the image blocks the slot already holds. After the last
    /// one the whole image is checked against the manifest.
    fn skip_stored(&mut self, slot: &mut impl Slot) -> Event {
        let blocks = self.manifest.blocks(Stream::Image);
        while self.block < blocks {
            let held = stored_block_hash(slot, &self.manifest, self.block);
            if held.is_none() || held != self.table_entry(slot, self.block) {
                return Event::Next;
            }
            self.block += 1;
        }
        self.done = true;
        if stream_hash(slot, &self.manifest, Stream::Image) == Some(self.manifest.image_hash) {
            Event::Complete
        } else {
            Event::Failed
        }
    }
}
