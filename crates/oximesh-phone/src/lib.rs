// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! StreamAPI framing for the Meshtastic phone protocol.
//!
//! Serial and TCP transports wrap every protobuf message in a four-byte
//! header:
//!
//! ```text
//! 0x94 0xC3  length_hi  length_lo  payload[length]
//! ```
//!
//! The marker can be used to resynchronise after corrupted input. The decoder
//! deliberately mirrors that behaviour: a stray `0x94` that is not followed by
//! `0xC3` does not throw away a following valid marker.
//!
//! This module only handles framing. Protobuf parsing lives in `oximesh-proto` and
//! the message flow lives in the phone task.

#![forbid(unsafe_code)]
#![no_std]

pub mod api;

#[cfg(feature = "key-verification")]
pub use api::KeyNotice;
pub use api::{
    encode_from_radio, encode_from_radio_raw, Notification, NotificationKind, PhoneApi,
    PhoneDataSource, PhoneError, ToRadioEvent, PHONE_CHANNELS, PHONE_CONFIGS, PHONE_MODULE_CONFIGS,
    PHONE_PACKET_QUEUE, SPECIAL_NONCE_ONLY_CONFIG, SPECIAL_NONCE_ONLY_NODES,
};

use oximesh_proto::MAX_PHONE_MESSAGE;

/// First byte of a StreamAPI frame.
pub const START_1: u8 = 0x94;

/// Second byte of a StreamAPI frame.
pub const START_2: u8 = 0xC3;

/// Size of the framing header in bytes.
pub const HEADER_LEN: usize = 4;

/// Largest payload accepted by the decoder.
pub const MAX_PAYLOAD: usize = MAX_PHONE_MESSAGE;

/// Errors that can occur while encoding or decoding a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The caller's output buffer cannot hold the whole frame.
    BufferTooSmall,
    /// The length field is larger than [`MAX_PAYLOAD`].
    PayloadTooLarge,
}

/// Encodes one payload into `out`.
///
/// Returns the number of bytes written. `out` must be at least
/// `payload.len() + HEADER_LEN` bytes long.
pub fn encode(payload: &[u8], out: &mut [u8]) -> Result<usize, FrameError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(FrameError::PayloadTooLarge);
    }

    let frame_len = payload.len() + HEADER_LEN;
    if out.len() < frame_len {
        return Err(FrameError::BufferTooSmall);
    }

    out[0] = START_1;
    out[1] = START_2;
    out[2] = (payload.len() >> 8) as u8;
    out[3] = payload.len() as u8;
    out[HEADER_LEN..frame_len].copy_from_slice(payload);

    Ok(frame_len)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Start2,
    LengthHigh,
    LengthLow,
    Payload,
}

/// A frame that stops halfway for this long is given up (`Decoder::reset`):
/// an app that left in the middle would else take the start of the next app
/// with it.
pub const FRAME_STALLED_MS: u64 = 1_000;

/// Incremental StreamAPI decoder.
///
/// Feed bytes one at a time. When a complete frame is available, [`push`]
/// returns a slice into the decoder's internal buffer. Consume or copy that
/// slice before the next call, because the buffer is reused on the next frame.
///
/// The decoder is fixed-size and allocation-free. An oversized length is
/// reported as [`FrameError::PayloadTooLarge`] and resets the state machine.
///
/// [`push`]: Decoder::push
pub struct Decoder {
    state: State,
    expected_len: usize,
    written: usize,
    payload: [u8; MAX_PAYLOAD],
}

impl Decoder {
    /// Creates a decoder waiting for the first start byte.
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            expected_len: 0,
            written: 0,
            payload: [0; MAX_PAYLOAD],
        }
    }

    /// Discards any partial frame and returns to the idle state.
    pub fn reset(&mut self) {
        self.state = State::Idle;
        self.expected_len = 0;
        self.written = 0;
    }

    /// True while a frame has started and is not complete.
    pub fn mid_frame(&self) -> bool {
        self.state != State::Idle
    }

    /// Pushes one byte and returns a completed payload when the frame ends.
    ///
    /// Returns `Ok(None)` while more bytes are needed. The returned slice is
    /// valid until the next `push` call.
    pub fn push(&mut self, byte: u8) -> Result<Option<&[u8]>, FrameError> {
        match self.state {
            State::Idle => {
                if byte == START_1 {
                    self.state = State::Start2;
                }
            }
            State::Start2 => {
                if byte == START_2 {
                    self.state = State::LengthHigh;
                } else if byte != START_1 {
                    // A second 0x94 can be the start of the real frame, so
                    // only a non-marker byte drops us back to idle.
                    self.state = State::Idle;
                }
            }
            State::LengthHigh => {
                self.expected_len = usize::from(byte) << 8;
                self.state = State::LengthLow;
            }
            State::LengthLow => {
                self.expected_len |= usize::from(byte);

                if self.expected_len > MAX_PAYLOAD {
                    self.reset();
                    return Err(FrameError::PayloadTooLarge);
                }

                self.written = 0;

                if self.expected_len == 0 {
                    self.state = State::Idle;
                    return Ok(Some(&self.payload[..0]));
                }

                self.state = State::Payload;
            }
            State::Payload => {
                self.payload[self.written] = byte;
                self.written += 1;

                if self.written == self.expected_len {
                    self.state = State::Idle;
                    return Ok(Some(&self.payload[..self.written]));
                }
            }
        }

        Ok(None)
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_cut_frame_is_seen_and_given_up() {
        let mut decoder = Decoder::new();
        assert!(!decoder.mid_frame());
        for byte in [super::START_1, super::START_2, 0, 9, 1, 2] {
            assert_eq!(decoder.push(byte), Ok(None));
            assert!(decoder.mid_frame());
        }
        decoder.reset();
        assert!(!decoder.mid_frame());
        let mut frame = [0u8; 8];
        let len = encode(&[0x18, 42], &mut frame).unwrap();
        for &byte in &frame[..len - 1] {
            assert_eq!(decoder.push(byte), Ok(None));
        }
        assert_eq!(decoder.push(42), Ok(Some(&[0x18, 42][..])));
        assert!(!decoder.mid_frame());
    }

    use super::{encode, Decoder, FrameError, HEADER_LEN, MAX_PAYLOAD};

    #[test]
    fn encode_adds_the_stream_header() {
        let mut out = [0u8; 8];
        let written = encode(&[0xAA, 0xBB], &mut out).unwrap();

        assert_eq!(written, HEADER_LEN + 2);
        assert_eq!(&out[..written], &[0x94, 0xC3, 0x00, 0x02, 0xAA, 0xBB]);
    }

    #[test]
    fn encode_rejects_an_oversized_payload() {
        let payload = [0u8; MAX_PAYLOAD + 1];
        let mut out = [0u8; MAX_PAYLOAD + HEADER_LEN + 1];

        assert_eq!(encode(&payload, &mut out), Err(FrameError::PayloadTooLarge));
    }

    #[test]
    fn encode_rejects_an_output_buffer_that_is_too_small() {
        let mut out = [0u8; HEADER_LEN];

        assert_eq!(encode(&[0xAA], &mut out), Err(FrameError::BufferTooSmall));
    }

    #[test]
    fn decoder_handles_a_frame_split_across_calls() {
        let mut decoder = Decoder::new();

        assert_eq!(decoder.push(0x94), Ok(None));
        assert_eq!(decoder.push(0xC3), Ok(None));
        assert_eq!(decoder.push(0x00), Ok(None));
        assert_eq!(decoder.push(0x03), Ok(None));
        assert_eq!(decoder.push(0x10), Ok(None));
        assert_eq!(decoder.push(0x20), Ok(None));

        let frame = decoder.push(0x30).unwrap().unwrap();
        assert_eq!(frame, &[0x10, 0x20, 0x30]);
    }

    #[test]
    fn decoder_resynchronises_after_a_stray_marker() {
        let mut decoder = Decoder::new();

        // A stray 0x94 followed by the real 0x94 0xC3 frame.
        for byte in [0x94, 0x94, 0xC3, 0x00, 0x01, 0xAA] {
            if let Some(frame) = decoder.push(byte).unwrap() {
                assert_eq!(frame, &[0xAA]);
                return;
            }
        }

        panic!("decoder did not produce a frame");
    }

    #[test]
    fn decoder_reports_an_oversized_length() {
        let mut decoder = Decoder::new();

        assert_eq!(decoder.push(0x94), Ok(None));
        assert_eq!(decoder.push(0xC3), Ok(None));
        assert_eq!(decoder.push(0xFF), Ok(None));

        assert_eq!(decoder.push(0xFF), Err(FrameError::PayloadTooLarge));
    }

    #[test]
    fn decoder_accepts_an_empty_payload() {
        let mut decoder = Decoder::new();

        for byte in [0x94, 0xC3, 0x00, 0x00] {
            if let Some(frame) = decoder.push(byte).unwrap() {
                assert!(frame.is_empty());
                return;
            }
        }

        panic!("decoder did not produce an empty frame");
    }
}
