// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! RNode's over-the-air format (RNode_Firmware 1.85, `transmit` and
//! `receive_callback`).
//!
//! Every LoRa frame starts with one header byte: a random sequence number in
//! the high nibble and [`FLAG_SPLIT`] in bit 0. A packet over
//! [`SINGLE_PAYLOAD`] bytes goes out as two frames with the same header: the
//! first 254 bytes, then the rest.

/// Largest packet between host and air (2 x 254).
pub const MTU: usize = 508;
/// Packet bytes in one LoRa frame after the header.
pub const SINGLE_PAYLOAD: usize = 254;
/// Largest LoRa frame: header plus [`SINGLE_PAYLOAD`].
pub const MAX_FRAME: usize = 1 + SINGLE_PAYLOAD;
/// Header bit 0: the packet is split over two frames.
pub const FLAG_SPLIT: u8 = 0x01;
/// Reticulum's smallest packet (RNS `HEADER_MINSIZE`): 2 header bytes and a
/// 16-byte destination hash, plus one context byte.
pub const MIN_PACKET: usize = 19;
/// Reticulum's largest hop count (RNS `Transport.PATHFINDER_M`).
pub const MAX_HOPS: u8 = 128;

/// RNode's LoRa sync word on SX126x (registers `0x14 0x24`; SX127x `0x12`).
pub const SYNC_WORD: u16 = 0x1424;

/// RNode's preamble length in symbols (`updateBitrate`): what lasts 24 ms
/// (6 ms above 30 kbit/s), rounded up, at least 18.
pub const fn preamble_symbols(spreading_factor: u8, bandwidth_hz: u32, coding_rate: u8) -> u16 {
    let chips = 1u64 << spreading_factor;
    let bandwidth = bandwidth_hz as u64;
    // sf * (4/cr) / (2^sf / bw), in bit/s.
    let bitrate = spreading_factor as u64 * 4 * bandwidth / (coding_rate as u64 * chips);
    let target_us: u64 = if bitrate > 30_000 { 6_000 } else { 24_000 };
    // target / symbol time, symbol time = 2^sf / bw.
    let symbols = (target_us * bandwidth).div_ceil(chips * 1_000_000);
    if symbols < 18 {
        18
    } else {
        symbols as u16
    }
}

/// The bandwidth RNode runs for a requested one (`sx126x.cpp`
/// `setSignalBandwidth`): the first of its steps at or above the request,
/// 500 kHz above 250 kHz. Hosts send these step values (41700, not 41670);
/// LDRO and the preamble are computed from the step, as RNode does.
pub const fn bandwidth_step(bandwidth_hz: u32) -> u32 {
    const STEPS: [u32; 9] = [
        7_800, 10_400, 15_600, 20_800, 31_250, 41_700, 62_500, 125_000, 250_000,
    ];
    let mut index = 0;
    while index < STEPS.len() {
        if bandwidth_hz <= STEPS[index] {
            return STEPS[index];
        }
        index += 1;
    }
    500_000
}

/// RNode's low data rate optimisation rule (`sx126x.cpp`
/// `handleLowDataRate`): on when `2^sf / (bw / 1000)`, both divisions in
/// whole numbers, is above 16. Semtech's rule (symbols of 16 ms or more)
/// differs at several pairs, among them SF11/125 kHz, SF12/250 kHz and
/// SF10/62.5 kHz, where RNode leaves it off; both ends must agree or every
/// payload fails its CRC.
pub const fn low_data_rate_optimize(spreading_factor: u8, bandwidth_hz: u32) -> bool {
    let khz = bandwidth_hz / 1000;
    if khz == 0 || spreading_factor > 31 {
        return false;
    }
    (1u32 << spreading_factor) / khz > 16
}

/// Number of LoRa frames a packet of `len` bytes takes (1 or 2).
pub const fn frame_count(len: usize) -> usize {
    if len > SINGLE_PAYLOAD {
        2
    } else {
        1
    }
}

/// The header for a packet of `len` bytes; `random` supplies the sequence.
pub const fn header(len: usize, random: u8) -> u8 {
    let sequence = random & 0xF0;
    if len > SINGLE_PAYLOAD {
        sequence | FLAG_SPLIT
    } else {
        sequence
    }
}

/// Writes frame `index` of `packet` into `out` and returns its length.
///
/// The reference sends a third frame holding only the header for a packet
/// of exactly 508 bytes; receivers ignore it, so it is not sent here.
pub fn write_frame(header: u8, packet: &[u8], index: usize, out: &mut [u8; MAX_FRAME]) -> usize {
    let start = (index * SINGLE_PAYLOAD).min(packet.len());
    let end = (start + SINGLE_PAYLOAD).min(packet.len());
    let chunk = &packet[start..end];
    out[0] = header;
    out[1..1 + chunk.len()].copy_from_slice(chunk);
    1 + chunk.len()
}

/// Joins split frames back into packets.
pub struct Reassembler {
    buffer: [u8; MTU],
    len: usize,
    /// Sequence of the first half waiting for its second.
    pending: Option<u8>,
}

impl Reassembler {
    /// Nothing pending.
    pub const fn new() -> Self {
        Self {
            buffer: [0; MTU],
            len: 0,
            pending: None,
        }
    }

    /// Takes one received frame; returns a whole packet when one is ready.
    ///
    /// As the reference: a first half waits (with no timeout) until its
    /// second half or any other frame comes, and a split frame with another
    /// sequence starts over.
    pub fn push(&mut self, frame: &[u8]) -> Option<&[u8]> {
        let (&header, data) = frame.split_first()?;
        let sequence = header >> 4;
        if header & FLAG_SPLIT == 0 {
            self.pending = None;
            if data.is_empty() {
                return None;
            }
            self.len = data.len().min(MTU);
            self.buffer[..self.len].copy_from_slice(&data[..self.len]);
            return Some(&self.buffer[..self.len]);
        }
        if self.pending == Some(sequence) {
            self.pending = None;
            let end = self.len + data.len();
            // Two bare split headers carry no packet: nothing to hand on.
            if end == 0 || end > MTU {
                return None;
            }
            self.buffer[self.len..end].copy_from_slice(data);
            self.len = end;
            return Some(&self.buffer[..self.len]);
        }
        let len = data.len().min(MTU);
        self.buffer[..len].copy_from_slice(&data[..len]);
        self.len = len;
        self.pending = Some(sequence);
        None
    }

    /// True for the second half of the packet waiting here.
    pub fn continues(&self, frame: &[u8]) -> bool {
        frame.first().is_some_and(|&header| {
            header & 0x0E == 0 && header & FLAG_SPLIT != 0 && self.pending == Some(header >> 4)
        })
    }
}

impl Reassembler {
    /// True when `frame` is the second half of a packet that is certainly
    /// Reticulum's.
    pub fn continues_certainly(&self, frame: &[u8]) -> bool {
        self.continues(frame) && is_reticulum(&self.buffer[..self.len])
    }
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

/// True when `frame` has the shape of a single or first RNode frame: the
/// header's bits 1..3 clear, room for a Reticulum packet, and a hop count
/// Reticulum allows. Used where the sync word does not tell RNode from
/// Meshtastic (the SX1262 hybrid word).
///
/// With an interface access code (IFAC, Reticulum header bit 7 kept clear
/// of the mask) Reticulum masks the rest of the packet, the hop count
/// included, so the hop test is skipped for those packets (review RN-03).
pub fn looks_like_rnode(frame: &[u8]) -> bool {
    frame.len() > MIN_PACKET
        && frame[0] & 0x0E == 0
        && (frame[1] & IFAC_FLAG != 0 || frame[2] <= MAX_HOPS)
}

/// True when `frame` also keeps the rules of Reticulum's own header, so it is
/// all but certainly RNode's (about 1 foreign Meshtastic DM in 1,600
/// passes, no broadcast): a transport ID exactly when the packet is in
/// transport, a context byte Reticulum knows, and data behind it. A packet
/// with an access code is masked and never certain.
pub fn is_certainly_rnode(frame: &[u8]) -> bool {
    // The first of two frames is always a full one.
    looks_like_rnode(frame)
        && (frame[0] & FLAG_SPLIT == 0 || frame.len() == MAX_FRAME)
        && is_reticulum(&frame[1..])
}

fn is_reticulum(packet: &[u8]) -> bool {
    const HASH: usize = 16;
    let Some(&flags) = packet.first() else {
        return false;
    };
    let two_addresses = flags & 0x40 != 0;
    let in_transport = flags & 0x10 != 0;
    let context = 2 + if two_addresses { 2 * HASH } else { HASH };
    flags & IFAC_FLAG == 0
        && two_addresses == in_transport
        && packet.len() > context + 1
        && matches!(packet[context], 0x00..=0x0E | 0xFA..=0xFF)
}

/// Reticulum header byte 0, bit 7: the packet carries an interface access
/// code.
pub const IFAC_FLAG: u8 = 0x80;

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(packet: &[u8], random: u8) -> ([[u8; MAX_FRAME]; 2], [usize; 2], usize) {
        let header = header(packet.len(), random);
        let mut out = [[0u8; MAX_FRAME]; 2];
        let mut lens = [0; 2];
        let count = frame_count(packet.len());
        for index in 0..count {
            lens[index] = write_frame(header, packet, index, &mut out[index]);
        }
        (out, lens, count)
    }

    #[test]
    fn a_short_packet_is_one_frame_with_a_plain_header() {
        let packet = [7u8; 254];
        let (out, lens, count) = frames(&packet, 0xA7);
        assert_eq!(count, 1);
        assert_eq!(lens[0], 255);
        assert_eq!(out[0][0], 0xA0);
        let mut joiner = Reassembler::new();
        assert_eq!(joiner.push(&out[0][..lens[0]]), Some(&packet[..]));
    }

    #[test]
    fn a_long_packet_splits_in_two_and_joins_again() {
        let packet: [u8; 508] = core::array::from_fn(|i| i as u8);
        let (out, lens, count) = frames(&packet, 0x30);
        assert_eq!(count, 2);
        assert_eq!((lens[0], lens[1]), (255, 255));
        assert_eq!((out[0][0], out[1][0]), (0x31, 0x31));
        let mut joiner = Reassembler::new();
        assert_eq!(joiner.push(&out[0][..lens[0]]), None);
        assert!(joiner.continues(&out[1][..lens[1]]));
        assert_eq!(joiner.push(&out[1][..lens[1]]), Some(&packet[..]));
        assert!(!joiner.continues(&out[1][..lens[1]]));

        let packet = [9u8; 300];
        let (out, lens, _) = frames(&packet, 0x50);
        assert_eq!((lens[0], lens[1]), (255, 47));
        assert_eq!(joiner.push(&out[0][..lens[0]]), None);
        assert_eq!(joiner.push(&out[1][..lens[1]]), Some(&packet[..]));
    }

    #[test]
    fn reassembly_starts_over_like_the_reference() {
        let mut joiner = Reassembler::new();
        // A first half, then one with another sequence: the new one waits.
        assert_eq!(joiner.push(&[0x11, 1, 2]), None);
        assert_eq!(joiner.push(&[0x21, 3, 4]), None);
        assert_eq!(joiner.push(&[0x21, 5]), Some(&[3, 4, 5][..]));
        // A single frame drops a waiting half.
        assert_eq!(joiner.push(&[0x41, 1]), None);
        assert_eq!(joiner.push(&[0x40, 6]), Some(&[6][..]));
        assert_eq!(joiner.push(&[0x41, 7]), None);
        assert_eq!(joiner.push(&[0x41, 8]), Some(&[7, 8][..]));
        // A lone header (the reference's third frame) yields nothing.
        assert_eq!(joiner.push(&[0x40]), None);
        assert_eq!(joiner.push(&[]), None);
    }

    /// Review LOW-3: two split frames with the same sequence and no data
    /// are not an empty packet.
    #[test]
    fn two_bare_split_headers_are_no_packet() {
        let mut joiner = Reassembler::new();
        assert_eq!(joiner.push(&[0x31]), None);
        assert_eq!(joiner.push(&[0x31]), None);
        // The joiner still works afterwards.
        assert_eq!(joiner.push(&[0x51, 1]), None);
        assert_eq!(joiner.push(&[0x51, 2]), Some(&[1, 2][..]));
    }

    #[test]
    fn the_preamble_follows_the_reference() {
        // device-spec 4.5: SF8/125k 18 symbols; SF5/500k (fast) 94.
        assert_eq!(preamble_symbols(8, 125_000, 5), 18);
        assert_eq!(preamble_symbols(5, 500_000, 5), 94);
        // SF7/250k: 9766 bit/s, 0.512 ms symbols: 24 ms is 46.875 -> 47.
        assert_eq!(preamble_symbols(7, 250_000, 5), 47);
        assert_eq!(preamble_symbols(12, 125_000, 5), 18);
    }

    /// Review RN-01: the pairs where RNode and Semtech's rule part ways
    /// are off here, and the clear cases agree.
    #[test]
    fn ldro_follows_the_rnode_rule() {
        for (sf, bw) in [
            (11, 125_000),
            (12, 250_000),
            (10, 62_500),
            (9, 41_700),
            (9, 31_250),
            (8, 20_800),
        ] {
            assert!(!low_data_rate_optimize(sf, bw), "SF{sf}/{bw}");
        }
        for (sf, bw) in [(12, 125_000), (11, 62_500), (10, 31_250), (12, 7_800)] {
            assert!(low_data_rate_optimize(sf, bw), "SF{sf}/{bw}");
        }
        for (sf, bw) in [(7, 125_000), (12, 500_000), (5, 7_800)] {
            assert!(!low_data_rate_optimize(sf, bw), "SF{sf}/{bw}");
        }
    }

    /// Review RN-02: any request lands on one of RNode's steps.
    #[test]
    fn bandwidth_rounds_up_to_rnodes_steps() {
        for (asked, step) in [
            (7_800, 7_800),
            (7_810, 10_400),
            (10_400, 10_400),
            (15_600, 15_600),
            (20_800, 20_800),
            (20_830, 31_250),
            (31_250, 31_250),
            (41_670, 41_700),
            (41_700, 41_700),
            (62_500, 62_500),
            (100_000, 125_000),
            (125_000, 125_000),
            (250_000, 250_000),
            (300_000, 500_000),
            (500_000, 500_000),
            (1_000_000, 500_000),
        ] {
            assert_eq!(bandwidth_step(asked), step, "{asked}");
        }
    }

    #[test]
    fn the_shape_check_needs_a_clean_header_a_packet_and_sane_hops() {
        let mut frame = [0u8; 20];
        frame[0] = 0xB0;
        frame[2] = 3;
        assert!(looks_like_rnode(&frame));
        assert!(!looks_like_rnode(&frame[..19]));
        frame[0] = 0xB2;
        assert!(!looks_like_rnode(&frame));
        // A Meshtastic broadcast: destination 0xFFFFFFFF.
        assert!(!looks_like_rnode(&[0xFF; 32]));
        frame[0] = 0xB1;
        frame[2] = 129;
        assert!(!looks_like_rnode(&frame));
        // IFAC: the masked hop byte may be anything.
        frame[1] = 0x80 | 0x15;
        frame[2] = 0xE7;
        assert!(looks_like_rnode(&frame));
    }

    #[test]
    fn only_reticulums_header_is_certain() {
        // RNode header, flags, hops, one address, context, data.
        let mut frame = [0u8; 40];
        frame[0] = 0xB0;
        assert!(is_certainly_rnode(&frame));
        assert!(!is_certainly_rnode(&frame[..20]), "no data");
        frame[19] = 0x40;
        assert!(!is_certainly_rnode(&frame), "unknown context");
        frame[19] = 0xFE;
        assert!(is_certainly_rnode(&frame));
        // In transport: both bits, and the context after two addresses.
        frame[1] = 0x10;
        assert!(!is_certainly_rnode(&frame));
        frame[1] = 0x50;
        assert!(is_certainly_rnode(&frame));
        frame[35] = 0x77;
        assert!(!is_certainly_rnode(&frame));
        // An access code masks the header.
        frame[1] = 0x80;
        assert!(looks_like_rnode(&frame) && !is_certainly_rnode(&frame));
    }

    #[test]
    fn a_split_packet_is_certain_in_both_halves() {
        let packet = [0u8; 300];
        let mut joiner = Reassembler::new();
        let mut out = [0u8; MAX_FRAME];
        let first = write_frame(0x51, &packet, 0, &mut out);
        assert!(is_certainly_rnode(&out[..first]));
        assert!(!is_certainly_rnode(&out[..100]), "a short first half");
        assert!(joiner.push(&out[..first]).is_none());
        let second = write_frame(0x51, &packet, 1, &mut out);
        assert!(joiner.continues_certainly(&out[..second]));
        out[0] = 0x61;
        assert!(!joiner.continues_certainly(&out[..second]));
    }
}
