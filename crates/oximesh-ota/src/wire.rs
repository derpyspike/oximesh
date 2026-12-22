// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The messages, one per frame.
//!
//! Every message starts with its type; all but [`Message::Query`] go on
//! with the update's id. Numbers are little-endian.

use crate::{Manifest, CHUNK_LEN, MANIFEST_LEN};

/// The longest message: a full data chunk.
pub const MAX_MESSAGE_LEN: usize = 9 + CHUNK_LEN;

/// What a block belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// The firmware image.
    Image,
    /// The block table: one hash per image block.
    Table,
}

impl Stream {
    fn number(self) -> u8 {
        match self {
            Self::Image => 0,
            Self::Table => 1,
        }
    }

    fn from_number(number: u8) -> Option<Self> {
        match number {
            0 => Some(Self::Image),
            1 => Some(Self::Table),
            _ => None,
        }
    }
}

/// One message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    /// "I can serve this update."
    Offer(Manifest),
    /// "Send me these chunks of this block."
    Get {
        /// The update.
        id: u32,
        /// Image or table.
        stream: Stream,
        /// Block number in the stream.
        block: u16,
        /// One bit per wanted chunk, bit 0 the first.
        chunks: u32,
    },
    /// One chunk.
    Data {
        /// The update.
        id: u32,
        /// Image or table.
        stream: Stream,
        /// Block number in the stream.
        block: u16,
        /// Chunk number in the block.
        chunk: u8,
        /// The chunk's bytes.
        bytes: &'a [u8],
    },
    /// What became of an update on the sender of this message.
    Result {
        /// The update.
        id: u32,
        /// 0 installed; other values say why not (see the protocol doc).
        code: u8,
    },
    /// "What do you serve?" The answer is an [`Message::Offer`].
    Query,
}

const OFFER: u8 = 1;
const GET: u8 = 2;
const DATA: u8 = 3;
const RESULT: u8 = 4;
const QUERY: u8 = 5;

impl Message<'_> {
    /// Writes the message; returns its length.
    pub fn encode(&self, out: &mut [u8; MAX_MESSAGE_LEN]) -> usize {
        match self {
            Self::Offer(manifest) => {
                out[0] = OFFER;
                out[1..5].copy_from_slice(&manifest.id().to_le_bytes());
                out[5..5 + MANIFEST_LEN].copy_from_slice(&manifest.to_bytes());
                5 + MANIFEST_LEN
            }
            Self::Get {
                id,
                stream,
                block,
                chunks,
            } => {
                out[0] = GET;
                out[1..5].copy_from_slice(&id.to_le_bytes());
                out[5] = stream.number();
                out[6..8].copy_from_slice(&block.to_le_bytes());
                out[8..12].copy_from_slice(&chunks.to_le_bytes());
                12
            }
            Self::Data {
                id,
                stream,
                block,
                chunk,
                bytes,
            } => {
                let bytes = &bytes[..bytes.len().min(CHUNK_LEN)];
                out[0] = DATA;
                out[1..5].copy_from_slice(&id.to_le_bytes());
                out[5] = stream.number();
                out[6..8].copy_from_slice(&block.to_le_bytes());
                out[8] = *chunk;
                out[9..9 + bytes.len()].copy_from_slice(bytes);
                9 + bytes.len()
            }
            Self::Result { id, code } => {
                out[0] = RESULT;
                out[1..5].copy_from_slice(&id.to_le_bytes());
                out[5] = *code;
                6
            }
            Self::Query => {
                out[0] = QUERY;
                1
            }
        }
    }
}

impl<'a> Message<'a> {
    /// Reads a message. `None` for an unknown type or a wrong length; an
    /// offer whose id is not its manifest's is refused too.
    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (&kind, rest) = bytes.split_first()?;
        if kind == QUERY {
            return rest.is_empty().then_some(Self::Query);
        }
        let id = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
        let rest = &rest[4..];
        match kind {
            OFFER if rest.len() == MANIFEST_LEN => {
                let manifest = Manifest::from_bytes(rest)?;
                (manifest.id() == id).then_some(Self::Offer(manifest))
            }
            GET if rest.len() == 7 => Some(Self::Get {
                id,
                stream: Stream::from_number(rest[0])?,
                block: u16::from_le_bytes([rest[1], rest[2]]),
                chunks: u32::from_le_bytes([rest[3], rest[4], rest[5], rest[6]]),
            }),
            DATA if (5..=4 + CHUNK_LEN).contains(&rest.len()) => Some(Self::Data {
                id,
                stream: Stream::from_number(rest[0])?,
                block: u16::from_le_bytes([rest[1], rest[2]]),
                chunk: rest[3],
                bytes: &rest[4..],
            }),
            RESULT if rest.len() == 1 => Some(Self::Result { id, code: rest[0] }),
            _ => None,
        }
    }
}
