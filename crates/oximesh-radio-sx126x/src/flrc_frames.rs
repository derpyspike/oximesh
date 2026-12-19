//! FLRC framing, after C++ Nexus (`LR20x0Interface.cpp`
//! `startTransmitFrame`/`readFrame`, constants in `LR20x0Interface.h`),
//! with longer frames.
//!
//! An FLRC frame holds at most [`MAX_FRAME`] bytes. Byte 0 is a header:
//! `0x00` for a whole packet, otherwise
//! `1 | index (2 bits) | count - 1 (2 bits) | tag (3 bits)`. A longer packet
//! is cut into equal shares, so no fragment falls under FLRC's 6-byte
//! minimum, and the fragments go out [`GAP_MS`] apart.

/// Largest FLRC frame, header included. C++ `FLRC_MAX_FRAME` is 127, the
/// SX1280's limit; the LR2021 takes 511 and buffers 256 (datasheet 18.2,
/// 6.1.1), and lora-phy passes lengths as a byte: 255, so every packet up
/// to 254 bytes goes whole (Jenny, 2026-12-19: no SX1280 compatibility).
/// C++ Nexus drops frames over 127 bytes until it does the same.
pub const MAX_FRAME: usize = 255;
/// Pause between the fragments of one packet (C++ `FRAG_GAP_MSEC`).
pub const GAP_MS: u32 = 10;
/// Largest packet the fragments rebuild (C++ `sizeof(RadioBuffer)`).
pub const MAX_PACKET: usize = 256;

/// Fragments a packet of `len` bytes takes (C++ `fragmentCount`).
pub const fn fragment_count(len: usize) -> usize {
    (len + MAX_FRAME - 2) / (MAX_FRAME - 1)
}

/// The fragments of one packet, header byte first, in sending order.
pub struct Fragments<'a> {
    packet: &'a [u8],
    count: usize,
    next: usize,
    tag: u8,
}

impl<'a> Fragments<'a> {
    /// Cuts `packet`; `tag` tells this packet's fragments from the last
    /// one's (3 bits).
    pub fn new(packet: &'a [u8], tag: u8) -> Self {
        Self {
            packet,
            count: fragment_count(packet.len()).max(1),
            next: 0,
            tag: tag & 0x07,
        }
    }

    /// The next fragment into `frame`, its length; `None` when all are out.
    pub fn next_into(&mut self, frame: &mut [u8; MAX_FRAME]) -> Option<usize> {
        if self.next >= self.count {
            return None;
        }
        let per = self.packet.len().div_ceil(self.count);
        let start = self.next * per;
        let end = (start + per).min(self.packet.len());
        frame[0] = if self.count == 1 {
            0
        } else {
            0x80 | (self.next as u8) << 5 | ((self.count - 1) as u8) << 3 | self.tag
        };
        let len = end - start;
        frame[1..=len].copy_from_slice(&self.packet[start..end]);
        self.next += 1;
        Some(len + 1)
    }
}

/// What one received FLRC frame did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Received {
    /// A whole packet of this many bytes is in the reassembly buffer.
    Packet(usize),
    /// A fragment was kept, or dropped as out of order; more to come.
    Partial,
    /// Too short or too long to be one of ours.
    Invalid,
}

/// Rebuilds packets from fragments (C++ `readFrame`).
pub struct Reassembly {
    buffer: [u8; MAX_PACKET],
    len: usize,
    tag: u8,
    count: u8,
    /// The index expected next; `None` before a first fragment.
    next: Option<u8>,
}

impl Default for Reassembly {
    fn default() -> Self {
        Self {
            buffer: [0; MAX_PACKET],
            len: 0,
            tag: 0,
            count: 0,
            next: None,
        }
    }
}

impl Reassembly {
    /// Takes one received frame.
    pub fn push(&mut self, frame: &[u8]) -> Received {
        if frame.len() < 2 || frame.len() > MAX_FRAME {
            return Received::Invalid;
        }
        let header = frame[0];
        let body = &frame[1..];
        if header & 0x80 == 0 {
            self.buffer[..body.len()].copy_from_slice(body);
            self.next = None;
            return Received::Packet(body.len());
        }
        let index = (header >> 5) & 0x03;
        let count = ((header >> 3) & 0x03) + 1;
        let tag = header & 0x07;
        if index == 0 {
            self.tag = tag;
            self.count = count;
            self.len = 0;
            self.next = Some(0);
        }
        if self.next != Some(index)
            || tag != self.tag
            || count != self.count
            || self.len + body.len() > MAX_PACKET
        {
            self.next = None;
            return Received::Partial;
        }
        self.buffer[self.len..self.len + body.len()].copy_from_slice(body);
        self.len += body.len();
        if index + 1 < count {
            self.next = Some(index + 1);
            return Received::Partial;
        }
        self.next = None;
        Received::Packet(self.len)
    }

    /// The packet [`Received::Packet`] announced.
    pub fn packet(&self, len: usize) -> &[u8] {
        &self.buffer[..len]
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    fn frames(packet: &[u8], tag: u8) -> Vec<Vec<u8>> {
        let mut fragments = Fragments::new(packet, tag);
        let mut frame = [0u8; MAX_FRAME];
        let mut out = Vec::new();
        while let Some(len) = fragments.next_into(&mut frame) {
            out.push(frame[..len].to_vec());
        }
        out
    }

    #[test]
    fn counts_follow_cpp_with_longer_frames() {
        assert_eq!(fragment_count(1), 1);
        assert_eq!(fragment_count(126), 1);
        assert_eq!(fragment_count(127), 1);
        assert_eq!(fragment_count(254), 1);
        assert_eq!(fragment_count(255), 2);
        assert_eq!(fragment_count(256), 2);
    }

    #[test]
    fn a_short_packet_goes_whole_behind_a_zero() {
        assert_eq!(frames(&[1, 2, 3], 5), [[0, 1, 2, 3]]);
    }

    #[test]
    fn a_long_packet_goes_in_equal_shares() {
        let packet: Vec<u8> = (0..256).map(|i| i as u8).collect();
        let out = frames(&packet, 3);
        // 256 bytes in 2 shares of 128: header 1 | index | count-1 = 1 | tag 3
        assert_eq!(out.len(), 2);
        assert_eq!(out[0][0], 0x80 | 1 << 3 | 3);
        assert_eq!(out[1][0], 0x80 | 1 << 5 | 1 << 3 | 3);
        assert!(out.iter().all(|frame| frame.len() == 129));

        let mut rx = Reassembly::default();
        assert_eq!(rx.push(&out[0]), Received::Partial);
        assert_eq!(rx.push(&out[1]), Received::Packet(256));
        assert_eq!(rx.packet(256), &packet[..]);
        // 254 bytes go whole, in one full frame
        let packet: Vec<u8> = (0..254).map(|i| i as u8).collect();
        let out = frames(&packet, 3);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), MAX_FRAME);
        assert_eq!(rx.push(&out[0]), Received::Packet(254));
        // a C++ fragment pair (127-byte frames) still rebuilds
        let packet: Vec<u8> = (0..200).map(|i| i as u8).collect();
        let mut first = std::vec![0x80 | 1 << 3 | 5];
        first.extend_from_slice(&packet[..100]);
        let mut second = std::vec![0x80 | 1 << 5 | 1 << 3 | 5];
        second.extend_from_slice(&packet[100..]);
        assert_eq!(rx.push(&first), Received::Partial);
        assert_eq!(rx.push(&second), Received::Packet(200));
        assert_eq!(rx.packet(200), &packet[..]);
    }

    #[test]
    fn the_last_share_can_be_shorter() {
        // 255 bytes: 128, 127
        let packet: Vec<u8> = (0..255).map(|i| i as u8).collect();
        let out = frames(&packet, 0);
        assert_eq!(out.iter().map(Vec::len).collect::<Vec<_>>(), [129, 128]);
        let mut rx = Reassembly::default();
        out.iter().for_each(|frame| {
            rx.push(frame);
        });
        assert_eq!(rx.packet(255), &packet[..]);
    }

    #[test]
    fn a_lost_or_foreign_fragment_drops_the_packet() {
        let packet: Vec<u8> = (0..256).map(|i| i as u8).collect();
        let a = frames(&packet, 1);
        let b = frames(&packet, 2);
        let mut rx = Reassembly::default();
        // the second fragment alone
        assert_eq!(rx.push(&a[1]), Received::Partial);
        // a first fragment, then another packet's second
        assert_eq!(rx.push(&a[0]), Received::Partial);
        assert_eq!(rx.push(&b[1]), Received::Partial);
        // and the right second one is now too late
        assert_eq!(rx.push(&a[1]), Received::Partial);
        // a whole packet in between still gets through
        assert_eq!(rx.push(&[0, 9, 9]), Received::Packet(2));
        // a fresh start works
        assert_eq!(rx.push(&b[0]), Received::Partial);
        assert_eq!(rx.push(&b[1]), Received::Packet(256));
        assert_eq!(rx.push(&[0x80]), Received::Invalid);
        assert_eq!(rx.push(&[0; MAX_FRAME + 1]), Received::Invalid);
    }
}
