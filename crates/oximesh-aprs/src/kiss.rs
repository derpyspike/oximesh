// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! KISS framing for the link to an APRS app (APRSdroid, aprs.fi).
//!
//! `FEND <type> <escaped data> FEND`, where the type byte is the TNC port in
//! the high nibble and the command in the low one (the KISS protocol of
//! Chepponis and Karn, 1987). The data of a [`CMD_DATA`] frame is an AX.25
//! frame without flags and checksum; see [`crate::ax25`].
//!
//! CA2RXU does the same in `kiss_utils.cpp` (`encapsulateKISS`,
//! `decapsulateKISS`; constants in `include/kiss_protocol.h`).
//! `oximesh-rnode` has its own KISS: RNode uses the whole type byte as a
//! command and has no ports.

use crate::text::Writer;
use crate::Error;

/// Frame delimiter.
pub const FEND: u8 = 0xC0;
/// Escape byte.
pub const FESC: u8 = 0xDB;
/// Escaped FEND (`FESC TFEND`).
pub const TFEND: u8 = 0xDC;
/// Escaped FESC (`FESC TFESC`).
pub const TFESC: u8 = 0xDD;

/// Command 0: a data frame, both ways.
pub const CMD_DATA: u8 = 0x00;

/// One KISS frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KissFrame<'a> {
    /// TNC port, the high nibble of the type byte.
    pub port: u8,
    /// Command, the low nibble of the type byte.
    pub command: u8,
    /// The unescaped data.
    pub data: &'a [u8],
}

/// Writes one frame into `out`; returns the length.
pub fn encode(port: u8, command: u8, data: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    let mut writer = Writer::new(out);
    writer.push(FEND)?;
    writer.push((port & 0x0F) << 4 | (command & 0x0F))?;
    for &byte in data {
        match byte {
            FEND => writer.extend(&[FESC, TFEND])?,
            FESC => writer.extend(&[FESC, TFESC])?,
            other => writer.push(other)?,
        }
    }
    writer.push(FEND)?;
    Ok(writer.len())
}

/// The largest encoded size of a frame with `data_len` bytes of data.
pub const fn max_encoded_len(data_len: usize) -> usize {
    3 + 2 * data_len
}

/// Collects frames from a byte stream, with room for `N` bytes of one frame
/// (type byte included).
///
/// Bytes before the first FEND, empty frames, frames longer than `N` and
/// frames with a broken escape are dropped without a word, as KISS asks.
#[derive(Clone, Debug)]
pub struct Decoder<const N: usize> {
    buffer: [u8; N],
    len: usize,
    /// A FEND has been seen: bytes belong to a frame.
    in_frame: bool,
    /// The previous byte was FESC.
    escaped: bool,
    /// The current frame is too long or has a broken escape.
    spoiled: bool,
}

impl<const N: usize> Decoder<N> {
    /// A decoder waiting for the first FEND.
    pub const fn new() -> Self {
        Self {
            buffer: [0; N],
            len: 0,
            in_frame: false,
            escaped: false,
            spoiled: false,
        }
    }

    /// Takes one byte from the stream; returns a frame when it completes one.
    pub fn push(&mut self, byte: u8) -> Option<KissFrame<'_>> {
        if byte == FEND {
            let len = if self.spoiled || self.escaped {
                0
            } else {
                self.len
            };
            self.in_frame = true;
            self.len = 0;
            self.escaped = false;
            self.spoiled = false;
            let (&kind, data) = self.buffer.get(..len)?.split_first()?;
            return Some(KissFrame {
                port: kind >> 4,
                command: kind & 0x0F,
                data,
            });
        }
        if !self.in_frame || self.spoiled {
            return None;
        }
        let byte = match (self.escaped, byte) {
            (false, FESC) => {
                self.escaped = true;
                return None;
            }
            (false, other) => other,
            (true, TFEND) => FEND,
            (true, TFESC) => FESC,
            (true, _) => {
                self.spoiled = true;
                return None;
            }
        };
        self.escaped = false;
        match self.buffer.get_mut(self.len) {
            Some(slot) => {
                *slot = byte;
                self.len += 1;
            }
            None => self.spoiled = true,
        }
        None
    }
}

impl<const N: usize> Default for Decoder<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    /// Every frame in `stream` as (port, command, data).
    fn frames<const N: usize>(decoder: &mut Decoder<N>, stream: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
        let mut found = Vec::new();
        for &byte in stream {
            if let Some(frame) = decoder.push(byte) {
                found.push((frame.port, frame.command, frame.data.to_vec()));
            }
        }
        found
    }

    #[test]
    fn escapes_fend_and_fesc_only() {
        let mut out = [0u8; 16];
        let len = encode(0, CMD_DATA, &[0x01, FEND, FESC, 0x02, TFEND], &mut out).unwrap();
        assert_eq!(
            &out[..len],
            &[FEND, 0x00, 0x01, FESC, TFEND, FESC, TFESC, 0x02, TFEND, FEND]
        );
        assert_eq!(
            encode(0, CMD_DATA, &[FEND; 4], &mut [0u8; 10]),
            Err(Error::NoSpace)
        );
        assert_eq!(encode(0, CMD_DATA, &[FEND; 4], &mut [0u8; 11]), Ok(11));
        assert_eq!(max_encoded_len(4), 11);
    }

    #[test]
    fn type_byte_carries_port_and_command() {
        let mut out = [0u8; 8];
        let len = encode(2, 6, b"x", &mut out).unwrap();
        assert_eq!(&out[..len], &[FEND, 0x26, b'x', FEND]);
        let mut decoder: Decoder<8> = Decoder::new();
        assert_eq!(frames(&mut decoder, &out[..len]), [(2, 6, b"x".to_vec())]);
    }

    #[test]
    fn decodes_what_it_encodes() {
        let data: Vec<u8> = (0..=255).collect();
        let mut out = [0u8; 600];
        let len = encode(0, CMD_DATA, &data, &mut out).unwrap();
        assert_eq!(len, 3 + 256 + 2);
        let mut decoder: Decoder<300> = Decoder::new();
        assert_eq!(frames(&mut decoder, &out[..len]), [(0, 0, data)]);
    }

    #[test]
    fn stream_with_noise_and_shared_delimiters() {
        let mut decoder: Decoder<8> = Decoder::default();
        let stream = [
            // Noise before the first FEND, then repeated FENDs.
            0x11, 0x22, FEND, FEND, FEND, 0x00, b'a', FEND,
            // The closing FEND of one frame opens the next.
            0x00, b'b', b'c', FEND, // A type byte alone is a frame with no data.
            0x00, FEND,
        ];
        assert_eq!(
            frames(&mut decoder, &stream),
            [
                (0, 0, b"a".to_vec()),
                (0, 0, b"bc".to_vec()),
                (0, 0, Vec::new())
            ]
        );
    }

    #[test]
    fn spoiled_frames_are_dropped_and_the_next_one_is_fine() {
        let mut decoder: Decoder<4> = Decoder::new();
        let stream = [
            // Too long for the buffer (type byte and four bytes of data).
            FEND, 0x00, 1, 2, 3, 4, FEND, // FESC followed by something else.
            0x00, FESC, 0x55, 9, FEND, // FESC cut off by the end of the frame.
            0x00, 7, FESC, FEND, // Exactly fits.
            0x00, 1, 2, 3, FEND,
        ];
        assert_eq!(frames(&mut decoder, &stream), [(0, 0, [1, 2, 3].to_vec())]);
    }
}
