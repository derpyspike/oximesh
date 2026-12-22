// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! APRS on a LoRa tier shared with Meshtastic, MeshCore and RNode: the
//! content check has to take every APRS frame and nothing else.
//!
//! The random experiments use a fixed-seed xorshift64 generator, so their
//! counts are the same on every run; `cargo test -p oximesh-aprs --test
//! shared_tier -- --nocapture` prints them.

use oximesh_aprs::frame::PREFIX;
use oximesh_aprs::{is_aprs, RawFrame};
use oximesh_meshcore::FrameInfo;

/// xorshift64 (Marsaglia 2003): small, deterministic, good enough here.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: u64) -> u64 {
        (self.next() >> 11) % limit
    }

    fn fill(&mut self, bytes: &mut [u8]) {
        for chunk in bytes.chunks_mut(8) {
            let word = self.next().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
}

fn lora(text: &[u8]) -> Vec<u8> {
    [&PREFIX[..], text].concat()
}

/// A Meshtastic frame: the 16-byte header (`to`, `from`, `id` little-endian,
/// flags, channel hash, next hop, relay node) and an encrypted payload.
fn meshtastic(to: u32, from: u32, id: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    frame.extend(to.to_le_bytes());
    frame.extend(from.to_le_bytes());
    frame.extend(id.to_le_bytes());
    frame.extend([flags, 0x08, 0x00, 0x00]);
    frame.extend(payload);
    frame
}

#[test]
fn real_aprs_frames_are_accepted() {
    // Formats: CA2RXU tracker and iGate beacons (compressed, APRSPacketLib
    // generateBase91GPSBeaconPacket), status, message, ack, an iGate
    // third-party packet (aprs_is_utils.cpp buildPacketToTx), a repeated
    // frame (digi_utils.cpp), APRS101 uncompressed/object/Mic-E examples.
    let frames: [&[u8]; 10] = [
        b"ED4OXI-7>APLRT1,WIDE1-1:=/6/Y`QG2.[8NG",
        b"ED4OXI-10>APLRG1,WIDE1-1:=L6/Y`QG2.a !GLoRa APRS iGate",
        b"ED4OXI-10>APLRG1:>https://example.invalid",
        b"ED4OXI-7>APLRT1,WIDE1-1::EA4AAA-7 :hola, que tal?{17",
        b"EA4AAA-7>APLRT1,WIDE1-1::ED4OXI-7 :ack17",
        b"EA4GGG-10>APLRG1,WIDE1-1:}EB1ZZZ>APRS,TCPIP,EA4GGG-10*::ED4OXI-7 :hi{5",
        b"EA4AAA-7>APLRT1,ED4OXI-10*,WIDE2-1:=/6/Y`QG2.[8NG",
        b"N0CALL>APRS:!4903.50N/07201.75W-Test 001234",
        b"N0CALL>APRS:;LEADER   *092345z4903.50N/07201.75W>088/036",
        b"N0CALL>T7SVUW:`(_fn\"Oj/]",
    ];
    for text in frames {
        assert!(is_aprs(&lora(text)), "{}", String::from_utf8_lossy(text));
    }
}

#[test]
fn meshcore_would_claim_aprs_frames_so_aprs_goes_first() {
    // 0x3C is a MeshCore header (TransportFlood, RawCustom, version 0); the
    // four bytes after it are transport codes and the next one a path
    // length. With a source like "ED4..." that byte is '4' (0x34): 52 path
    // bytes, which any APRS frame of 59 bytes or more provides.
    let frame = lora(b"ED4OXI-10>APLRG1,WIDE1-1:=L6/Y`QG2.a !GLoRa APRS iGate 433.775");
    assert!(frame.len() >= 59);
    assert!(FrameInfo::parse(&frame).is_some());
    assert!(is_aprs(&frame));
}

#[test]
fn meshtastic_frames_are_rejected() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut payload = [0u8; 237];
    let (mut accepted, mut lenient) = (0, 0);
    for round in 0..200_000u32 {
        let len = random.below(238) as usize;
        random.fill(&mut payload);
        // Half of them are direct messages to a node whose number ends in
        // 0x01FF3C, so the frame starts with the APRS prefix.
        let to = if round % 2 == 0 {
            ((random.next() as u32) << 24) | 0x0001_FF3C
        } else {
            random.next() as u32
        };
        let (from, id) = (random.next() as u32, random.next() as u32);
        let frame = meshtastic(to, from, id, 0x63, &payload[..len]);
        if round % 2 == 0 {
            assert_eq!(&frame[..3], &PREFIX);
        }
        accepted += usize::from(is_aprs(&frame));
        lenient += usize::from(RawFrame::parse(&frame).is_ok());
    }
    println!("meshtastic frames accepted as APRS: {accepted} of 200000");
    println!("  by the lenient parser:            {lenient} of 200000");
    assert_eq!(accepted, 0);
    // Measured on 2026-12-07: 8192, all among the 100000 that start with
    // the prefix. The lenient parser is not for a shared tier.
    assert!(lenient > 1_000);

    // The broadcast and a plain DM, spelled out.
    let broadcast = meshtastic(0xFFFF_FFFF, 0x4201_FF3C, 7, 0x63, b"\x12\x34\x56");
    let direct = meshtastic(0x4201_FF3C, 0x0A0B_0C0D, 0x1234_5678, 0x63, &[0xA5; 40]);
    assert!(!is_aprs(&broadcast));
    assert!(!is_aprs(&direct));
}

#[test]
fn meshcore_frames_are_rejected() {
    let mut random = Random(0x0123_4567_89AB_CDEF);
    let mut frame = [0u8; 255];
    let (mut generated, mut accepted, mut lenient) = (0, 0, 0);
    while generated < 200_000 {
        let len = 2 + random.below(254) as usize;
        random.fill(&mut frame);
        // Every other one is the worst case: header 0x3C and transport
        // codes that spell the rest of the APRS prefix.
        if generated % 2 == 0 {
            frame[..3].copy_from_slice(&PREFIX);
        }
        frame[0] &= 0x3F; // payload version 0
        if FrameInfo::parse(&frame[..len]).is_none() {
            continue;
        }
        generated += 1;
        accepted += usize::from(is_aprs(&frame[..len]));
        lenient += usize::from(RawFrame::parse(&frame[..len]).is_ok());
    }
    println!("meshcore frames accepted as APRS: {accepted} of {generated}");
    println!("  by the lenient parser:          {lenient} of {generated}");
    assert_eq!(accepted, 0);
    assert!(lenient > 1_000);
}

/// Counts how many of `rounds` random frames pass as APRS: by the strict
/// check (`is_aprs`) and by the lenient parser (`RawFrame`, what CA2RXU's
/// receiver takes). `shape` prepares each frame of random bytes.
fn false_positives(seed: u64, rounds: u32, shape: impl Fn(&mut [u8])) -> (u32, u32) {
    let mut random = Random(seed);
    let mut frame = [0u8; 255];
    let (mut strict, mut lenient) = (0, 0);
    for _ in 0..rounds {
        let len = 4 + random.below(252) as usize;
        random.fill(&mut frame);
        shape(&mut frame);
        strict += u32::from(is_aprs(&frame[..len]));
        lenient += u32::from(RawFrame::parse(&frame[..len]).is_ok());
    }
    (strict, lenient)
}

#[test]
fn random_binary_false_positive_experiment() {
    const ROUNDS: u32 = 2_000_000;

    // RNode/Reticulum and anything else: uniformly random bytes.
    let random = false_positives(1, ROUNDS, |_| {});
    // The same behind the APRS prefix: only the header rules stand guard.
    let prefixed = false_positives(2, ROUNDS, |frame| {
        frame[..3].copy_from_slice(&PREFIX);
    });
    // Prefix and random printable ASCII: text that is not APRS.
    let printable = false_positives(3, ROUNDS, |frame| {
        frame[..3].copy_from_slice(&PREFIX);
        for byte in &mut frame[3..] {
            *byte = 0x20 + *byte % 95;
        }
    });
    // Prefix and random characters of the header alphabet: the hardest
    // random input there is.
    let header_like = false_positives(4, ROUNDS, |frame| {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-,*>:";
        frame[..3].copy_from_slice(&PREFIX);
        for byte in &mut frame[3..] {
            *byte = ALPHABET[usize::from(*byte) % ALPHABET.len()];
        }
    });
    println!("false positives in {ROUNDS} frames each (strict, lenient):");
    println!("  random bytes:                  {random:?}");
    println!("  prefix + random bytes:         {prefixed:?}");
    println!("  prefix + random printable:     {printable:?}");
    println!("  prefix + random header chars:  {header_like:?}");
    assert_eq!(random, (0, 0));
    assert_eq!(prefixed.0, 0);
    // Measured on 2026-12-07: 141 and 18725. Random text in the header
    // alphabet is, now and then, a well-formed header; that is what the
    // check is for, and no other protocol on the tier sends such text.
    assert!(printable.0 < 500);
    assert!(header_like.0 < 40_000);
    // The lenient parser only asks for the prefix, a '>' and a later ':'.
    // Behind the prefix it takes random bytes by the ten thousand, which is
    // why a shared tier uses `is_aprs`.
    assert!(prefixed.1 > 10_000);
    assert!(printable.1 > prefixed.1);
}
