// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Frames on the wire, and which protocol a client speaks.
//!
//! - BLE (Nordic UART service): one frame per write or notification, no
//!   header. RNode apps use the same service, so the first write tells them
//!   apart ([`on_nordic_uart`]).
//! - TCP and serial: `<` + length (16-bit little-endian) + frame from the
//!   app, `>` + length + frame from the node (upstream
//!   `ArduinoSerialInterface` / `SerialWifiInterface`).

use crate::{code, Frame, MAX_FRAME_SIZE};

/// Who is on the other end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    /// A Meshtastic app (stream frames `0x94 0xC3`, woken with `0xC3`s).
    Meshtastic,
    /// An RNode host (KISS frames, `0xC0` first).
    RNode,
    /// A MeshCore app.
    MeshCore,
}

/// The client behind the first write on the shared Nordic UART service:
/// KISS starts with `FEND` (`0xC0`), MeshCore with a command code (1..=66).
pub fn on_nordic_uart(first: u8) -> Option<Client> {
    match first {
        0xC0 => Some(Client::RNode),
        1..=code::CMD_MAX => Some(Client::MeshCore),
        _ => None,
    }
}

/// The client behind the first byte on a stream (serial, or one TCP port
/// shared by all three).
pub fn on_stream(first: u8) -> Option<Client> {
    match first {
        0x94 | 0xC3 => Some(Client::Meshtastic),
        0xC0 => Some(Client::RNode),
        b'<' => Some(Client::MeshCore),
        _ => None,
    }
}

/// The Nordic UART service UUID `6e400001-b5a3-f393-e0a9-e50e24dcca9e`, in
/// BLE (little-endian) byte order, for advertising.
pub const NORDIC_UART_SERVICE: [u8; 16] = [
    0x9e, 0xca, 0xdc, 0x24, 0x0e, 0xe5, 0xa9, 0xe0, 0x93, 0xf3, 0xa3, 0xb5, 0x01, 0x00, 0x40, 0x6e,
];

/// Name bytes left in a 31-byte scan response that also carries
/// [`NORDIC_UART_SERVICE`] (2 + 16 bytes) and the name's own 2-byte header.
pub const SCAN_RESPONSE_NAME_MAX: usize = 31 - 18 - 2;

/// The name for a scan response next to [`NORDIC_UART_SERVICE`]: all of it
/// when it fits (`true`: a complete name), else shortened (`false`). The
/// Meshtastic Android app only lists bonded devices whose name ends in `_`
/// and four hex digits, so a name like that keeps its ending and loses
/// characters before it (`OxiMesh_1a2b` → `OxiMes_1a2b`); any other name is
/// cut at the end. Never inside a UTF-8 character. The full name is still
/// the GAP device name, read after connecting.
pub fn scan_response_name(name: &str) -> (heapless::String<SCAN_RESPONSE_NAME_MAX>, bool) {
    let mut out = heapless::String::new();
    if name.len() <= SCAN_RESPONSE_NAME_MAX {
        let _ = out.push_str(name);
        return (out, true);
    }
    let tail = name
        .get(name.len() - 5..)
        .filter(|suffix| {
            suffix.starts_with('_') && suffix[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .unwrap_or("");
    let mut end = SCAN_RESPONSE_NAME_MAX - tail.len();
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let _ = out.push_str(&name[..end]);
    let _ = out.push_str(tail);
    (out, false)
}

/// The header in front of a frame the node sends on a stream.
pub fn header(len: usize) -> [u8; 3] {
    [b'>', len as u8, (len >> 8) as u8]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Start,
    Length1,
    Body,
}

/// Upstream `checkRecvFrame`: frames out of the app's stream. Bytes before
/// a `<` are skipped; a frame longer than [`MAX_FRAME_SIZE`] is cut.
#[derive(Debug)]
pub struct StreamDecoder {
    state: State,
    len: usize,
    got: usize,
    frame: Frame,
}

impl Default for StreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamDecoder {
    /// Waiting for a frame.
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            len: 0,
            got: 0,
            frame: Frame::new(),
        }
    }

    /// One byte; the frame it completes.
    pub fn push(&mut self, byte: u8) -> Option<Frame> {
        match self.state {
            State::Idle => {
                if byte == b'<' {
                    self.state = State::Start;
                }
            }
            State::Start => {
                self.len = usize::from(byte);
                self.state = State::Length1;
            }
            State::Length1 => {
                self.len |= usize::from(byte) << 8;
                self.got = 0;
                self.frame.clear();
                self.state = if self.len > 0 {
                    State::Body
                } else {
                    State::Idle
                };
            }
            State::Body => {
                if self.got < MAX_FRAME_SIZE {
                    let _ = self.frame.push(byte);
                }
                self.got += 1;
                if self.got >= self.len {
                    self.state = State::Idle;
                    // As upstream `SerialWifiInterface`: a frame longer than
                    // MAX_FRAME_SIZE is skipped, never run cut short
                    // (review TC-06).
                    if self.len > MAX_FRAME_SIZE {
                        self.frame.clear();
                        return None;
                    }
                    return Some(core::mem::take(&mut self.frame));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nordic_uart_uuid_is_little_endian() {
        let mut uuid = NORDIC_UART_SERVICE;
        uuid.reverse();
        assert_eq!(
            uuid,
            [
                0x6e, 0x40, 0x00, 0x01, 0xb5, 0xa3, 0xf3, 0x93, 0xe0, 0xa9, 0xe5, 0x0e, 0x24, 0xdc,
                0xca, 0x9e
            ]
        );
    }

    #[test]
    fn a_long_name_keeps_the_meshtastic_ending() {
        let check = |text, expected: &str, complete| {
            let (name, whole) = scan_response_name(text);
            assert_eq!((name.as_str(), whole), (expected, complete), "{text}");
        };
        check("Jeny_1a2b", "Jeny_1a2b", true);
        check("OxiMesh_1a2", "OxiMesh_1a2", true);
        // The Meshtastic app's `_XXXX` ending survives.
        check("OxiMesh_1a2b", "OxiMes_1a2b", false);
        check("🦀🦀_1a2b", "🦀_1a2b", false);
        // Anything else is cut at the end. "🦀🦀🦀" is 12 bytes: two crabs
        // fit, the third is not cut.
        check("🦀🦀🦀", "🦀🦀", false);
        check("OxiMesh_node", "OxiMesh_nod", false);
    }

    #[test]
    fn the_first_byte_on_nordic_uart_tells_rnode_from_meshcore() {
        assert_eq!(on_nordic_uart(0xC0), Some(Client::RNode));
        assert_eq!(
            on_nordic_uart(code::CMD_DEVICE_QUERY),
            Some(Client::MeshCore)
        );
        assert_eq!(on_nordic_uart(code::CMD_APP_START), Some(Client::MeshCore));
        assert_eq!(
            on_nordic_uart(code::CMD_RUN_CLI_COMMAND),
            Some(Client::MeshCore)
        );
        assert_eq!(on_nordic_uart(0), None);
        assert_eq!(on_nordic_uart(67), None);
    }

    #[test]
    fn the_first_byte_on_a_stream_tells_all_three_apart() {
        assert_eq!(on_stream(0x94), Some(Client::Meshtastic));
        assert_eq!(on_stream(0xC3), Some(Client::Meshtastic));
        assert_eq!(on_stream(0xC0), Some(Client::RNode));
        assert_eq!(on_stream(b'<'), Some(Client::MeshCore));
        assert_eq!(on_stream(b'x'), None);
    }

    #[test]
    fn stream_frames_have_a_little_endian_length() {
        assert_eq!(header(300), [b'>', 0x2C, 0x01]);
        let mut decoder = StreamDecoder::new();
        let mut frames = heapless::Vec::<Frame, 2>::new();
        // Noise first, then two frames back to back.
        for &byte in b"zz<\x02\x00\x16\x03<\x01\x00\x0a" {
            if let Some(frame) = decoder.push(byte) {
                frames.push(frame).unwrap();
            }
        }
        assert_eq!(frames[0].as_slice(), &[0x16, 0x03]);
        assert_eq!(frames[1].as_slice(), &[0x0A]);
    }

    #[test]
    fn empty_and_long_frames_are_skipped() {
        let mut decoder = StreamDecoder::new();
        assert_eq!(decoder.push(b'<'), None);
        assert_eq!(decoder.push(0), None);
        assert_eq!(decoder.push(0), None);
        // 200 bytes announced: all of them skipped, as upstream, not the
        // first 176 run as a command.
        for &byte in &[b'<', 200, 0] {
            assert_eq!(decoder.push(byte), None);
        }
        for i in 0..200u32 {
            assert_eq!(decoder.push(i as u8), None);
        }
        // The stream stays in step: the next frame decodes whole.
        let mut last = None;
        for &byte in b"<\x02\x00\x16\x03" {
            last = decoder.push(byte);
        }
        assert_eq!(last.expect("complete").as_slice(), &[0x16, 0x03]);
        // Exactly MAX_FRAME_SIZE is still a frame.
        let [lo, hi] = (MAX_FRAME_SIZE as u16).to_le_bytes();
        for &byte in &[b'<', lo, hi] {
            assert_eq!(decoder.push(byte), None);
        }
        let mut last = None;
        for i in 0..MAX_FRAME_SIZE {
            last = decoder.push(i as u8);
        }
        assert_eq!(last.expect("complete").len(), MAX_FRAME_SIZE);
    }
}
