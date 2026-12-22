// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! FLRC framing, after C++ Nexus (`LR20x0Interface.cpp`
//! `startTransmitFrame`/`readFrame`): byte 0 is a header, `0x00` for a
//! whole packet, and the packet follows.
//!
//! Every packet goes whole, in one frame of up to [`MAX_FRAME`] bytes: 511
//! on the LR2021 (FIFO streaming, `long-frames`), so a packet up to 510
//! bytes. Nexus takes 511-byte frames as OxiMesh does, so there are no
//! fragments and no shorter frame limit to meet (Jenny, 2026-12-19). A
//! fragment header (bit 7 set, C++ `FRAG_FLAG`) is dropped.

/// Largest FLRC frame, header included (`oximesh_radio::MAX_FRAME`).
pub const MAX_FRAME: usize = oximesh_radio::MAX_FRAME;
/// Largest packet one frame carries.
pub const MAX_PACKET: usize = MAX_FRAME - 1;
/// The header of a whole packet.
const WHOLE: u8 = 0x00;

/// Puts `packet` into `frame` behind its header: the frame's length, or
/// `None` when the packet is too long.
pub fn frame(packet: &[u8], frame: &mut [u8; MAX_FRAME]) -> Option<usize> {
    if packet.len() > MAX_PACKET {
        return None;
    }
    frame[0] = WHOLE;
    frame[1..=packet.len()].copy_from_slice(packet);
    Some(packet.len() + 1)
}

/// The length of the packet in a received frame (it starts at byte 1), or
/// `None` for an empty, oversized or fragment frame.
pub fn packet_len(frame: &[u8]) -> Option<usize> {
    (frame.len() >= 2 && frame.len() <= MAX_FRAME && frame[0] == WHOLE).then(|| frame.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_goes_whole_behind_a_zero() {
        let mut out = [0xFFu8; MAX_FRAME];
        assert_eq!(frame(&[1, 2, 3], &mut out), Some(4));
        assert_eq!(out[..4], [0, 1, 2, 3]);
        assert_eq!(packet_len(&out[..4]), Some(3));
    }

    #[test]
    fn the_largest_packet_fills_one_frame() {
        let packet = [7u8; MAX_PACKET];
        let mut out = [0u8; MAX_FRAME];
        assert_eq!(frame(&packet, &mut out), Some(MAX_FRAME));
        assert_eq!(packet_len(&out), Some(MAX_PACKET));
        let too_long = [7u8; MAX_PACKET + 1];
        assert_eq!(frame(&too_long, &mut out), None);
    }

    #[cfg(feature = "long-frames")]
    #[test]
    fn long_frames_carry_510_bytes() {
        assert_eq!(MAX_FRAME, 511);
        assert_eq!(MAX_PACKET, 510);
        // a 255-byte Meshtastic packet goes whole too
        let packet = [1u8; 255];
        let mut out = [0u8; MAX_FRAME];
        assert_eq!(frame(&packet, &mut out), Some(256));
    }

    #[test]
    fn fragments_empty_and_oversized_frames_are_dropped() {
        // a C++ fragment header: 1 | index 0 | count-1 = 1 | tag 5
        assert_eq!(packet_len(&[0x80 | 1 << 3 | 5, 1, 2, 3]), None);
        assert_eq!(packet_len(&[0]), None);
        assert_eq!(packet_len(&[]), None);
        assert_eq!(packet_len(&[0; MAX_FRAME + 1]), None);
    }
}
