// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Nexus raw tunnel (C++ `NexusRawTunnel`, feature `RAW_TUNNEL_TO_PHONE`):
//! raw MeshCore frames and RNode payloads to and from the phone, inside
//! `MeshPacket`s with the encrypted payload variant, so upstream apps see
//! opaque traffic and ignore it while a custom app can read and inject.
//!
//! `MeshPacket.encrypted`:
//!
//! ```text
//! 0..3  "JRAW"
//! 4     version (1)
//! 5     type (1 = MeshCore frame, 2 = RNode payload, 3 = ADS-B frames)
//! 6     seq (1..255; groups the chunks of one frame)
//! 7     chunk index (0..count-1)
//! 8     chunk count (1..2)
//! 9..   chunk bytes
//! ```
//!
//! Type 3 is OxiMesh's, node to phone only: a batch of aircraft frames
//! (layout in [`crate::adsb`]). Apps that don't know it drop it.

use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_proto::meshtastic::{MeshPacket, MeshPacket_};
use oximesh_store::nexus_vault::fields;

use crate::rx_meta::RxMeta;
use crate::state;

/// Wire format version.
pub const VERSION: u8 = 1;
/// Magic at the start of every tunnel packet.
pub const MAGIC: [u8; 4] = *b"JRAW";
/// Header bytes before the chunk.
pub const HEADER_LEN: usize = 9;
/// Chunks per frame at most.
pub const MAX_CHUNKS: usize = 2;
/// Chunk bytes per packet (`MeshPacket.encrypted` holds 256).
pub const CHUNK_SIZE: usize = 256 - HEADER_LEN;
/// Largest frame the tunnel carries.
pub const MAX_FRAME: usize = CHUNK_SIZE * MAX_CHUNKS;

const FEATURE_RAW_TUNNEL_TO_PHONE: u64 = 1 << 4;
const REASSEMBLY_TIMEOUT_MS: u64 = 5000;

/// What a tunnel frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// A whole MeshCore (JenCore) frame, as heard on air.
    MeshCore = 1,
    /// An RNode payload.
    RNode = 2,
    /// A batch of ADS-B frames (node to phone only).
    Adsb = 3,
}

impl Kind {
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::MeshCore),
            2 => Some(Self::RNode),
            3 => Some(Self::Adsb),
            _ => None,
        }
    }
}

/// Whether `RAW_TUNNEL_TO_PHONE` is on.
pub fn enabled() -> bool {
    state::with_nexus_vault(|vault| vault.u64(fields::FEATURES_MASK)) & FEATURE_RAW_TUNNEL_TO_PHONE
        != 0
}

/// A frame being put back together from its chunks.
struct Reassembly {
    active: bool,
    kind: u8,
    seq: u8,
    count: u8,
    got: u8,
    len: usize,
    last_ms: u64,
    data: [u8; MAX_FRAME],
}

impl Reassembly {
    const fn new() -> Self {
        Self {
            active: false,
            kind: 0,
            seq: 0,
            count: 0,
            got: 0,
            len: 0,
            last_ms: 0,
            data: [0; MAX_FRAME],
        }
    }

    fn reset(&mut self) {
        self.active = false;
        self.count = 0;
        self.got = 0;
        self.len = 0;
    }

    /// Adds one chunk; the whole frame once every chunk is in.
    fn add(
        &mut self,
        kind: u8,
        seq: u8,
        index: u8,
        count: u8,
        payload: &[u8],
        now_ms: u64,
    ) -> Option<(u8, &[u8])> {
        if self.active
            && self.last_ms != 0
            && now_ms.saturating_sub(self.last_ms) >= REASSEMBLY_TIMEOUT_MS
        {
            self.reset();
        }
        if !self.active || self.kind != kind || self.seq != seq || self.count != count {
            self.reset();
            self.active = true;
            self.kind = kind;
            self.seq = seq;
            self.count = count;
        }
        let offset = usize::from(index) * CHUNK_SIZE;
        if offset + payload.len() > MAX_FRAME {
            state::log(format_args!("raw tunnel: reassembly overflow"));
            self.reset();
            return None;
        }
        self.data[offset..offset + payload.len()].copy_from_slice(payload);
        self.len = self.len.max(offset + payload.len());
        self.got |= 1 << index;
        self.last_ms = now_ms;
        if self.got != (1u8 << count) - 1 {
            return None;
        }
        let len = self.len;
        self.reset();
        Some((kind, &self.data[..len]))
    }
}

static RX: Mutex<RefCell<Reassembly>> = Mutex::new(RefCell::new(Reassembly::new()));
static SEQ: Mutex<core::cell::Cell<u8>> = Mutex::new(core::cell::Cell::new(0));

/// 1..=255, never 0.
fn next_seq() -> u8 {
    critical_section::with(|cs| {
        let seq = SEQ.borrow(cs);
        let mut next = seq.get().wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        seq.set(next);
        next
    })
}

/// C++ `forward`: a frame heard on air to the phone as one or two opaque
/// packets; nothing when `RAW_TUNNEL_TO_PHONE` is off.
pub fn forward(kind: Kind, data: &[u8], rx: RxMeta) {
    if !enabled() || data.is_empty() {
        return;
    }
    let seq = next_seq();
    for packet in packets(kind, data, seq, rx) {
        // C++ `sendOpaqueToPhone`: straight to the phone, never decoded.
        state::queue_phone_packet(packet);
    }
}

/// The packets carrying `data` (none when it is too long).
fn packets(kind: Kind, data: &[u8], seq: u8, rx: RxMeta) -> impl Iterator<Item = MeshPacket> + '_ {
    let fits = data.len() <= MAX_FRAME;
    if !fits {
        state::log(format_args!(
            "raw tunnel: dropping {}-byte frame (max {MAX_FRAME})",
            data.len()
        ));
    }
    let chunks = data[..if fits { data.len() } else { 0 }].chunks(CHUNK_SIZE);
    let count = chunks.len() as u8;
    chunks.enumerate().map(move |(index, chunk)| {
        let mut bytes = heapless::Vec::<u8, 256>::new();
        let _ = bytes.extend_from_slice(&MAGIC);
        let _ = bytes.extend_from_slice(&[VERSION, kind as u8, seq, index as u8, count]);
        let _ = bytes.extend_from_slice(chunk);
        let mut packet = MeshPacket {
            r#from: state::our_num(),
            r#to: u32::MAX,
            r#id: state::next_packet_id(),
            r#channel: 0,
            r#rx_time: state::epoch_now().unwrap_or(0),
            r#payload_variant: Some(MeshPacket_::PayloadVariant::Encrypted(bytes)),
            ..MeshPacket::default()
        };
        rx.apply(&mut packet);
        // C++ marks the RSSI present even when it is 0.
        packet.set_rx_rssi(i32::from(rx.rssi_dbm));
        packet
    })
}

/// C++ `handleFromPhone`: true when `packet` is a tunnel packet (taken, also
/// when the feature is off or it is malformed); false for anything else.
pub fn from_phone(packet: &MeshPacket) -> bool {
    let Some(MeshPacket_::PayloadVariant::Encrypted(bytes)) = &packet.payload_variant else {
        return false;
    };
    if bytes.len() < HEADER_LEN || bytes[..4] != MAGIC {
        return false;
    }
    if !enabled() {
        state::log(format_args!(
            "raw tunnel: packet dropped (RAW_TUNNEL_TO_PHONE is off)"
        ));
        return true;
    }
    if bytes[4] != VERSION {
        state::log(format_args!("raw tunnel: unsupported version {}", bytes[4]));
        return true;
    }
    let (kind, seq, index, count) = (bytes[5], bytes[6], bytes[7], bytes[8]);
    if count == 0 || usize::from(count) > MAX_CHUNKS || index >= count {
        state::log(format_args!(
            "raw tunnel: bad chunk header (index={index} count={count})"
        ));
        return true;
    }
    let payload = &bytes[HEADER_LEN..];
    if payload.is_empty() {
        return true;
    }
    if count == 1 {
        dispatch(kind, payload);
        return true;
    }
    let now = state::now_ms64();
    let mut frame = heapless::Vec::<u8, MAX_FRAME>::new();
    let mut whole_kind = None;
    critical_section::with(|cs| {
        if let Some((kind, data)) = RX
            .borrow(cs)
            .borrow_mut()
            .add(kind, seq, index, count, payload, now)
        {
            let _ = frame.extend_from_slice(data);
            whole_kind = Some(kind);
        }
    });
    if let Some(kind) = whole_kind {
        dispatch(kind, &frame);
    }
    true
}

/// C++ `dispatch`: a whole frame from the phone onto the air.
fn dispatch(kind: u8, data: &[u8]) {
    match Kind::from_byte(kind) {
        Some(Kind::MeshCore) => {
            if !crate::jencore::queue_own(data) {
                state::log(format_args!(
                    "raw tunnel: MeshCore TX rejected (len={})",
                    data.len()
                ));
            }
        }
        Some(Kind::RNode) => {
            let sent = heapless::Vec::from_slice(data).is_ok_and(|payload| {
                state::RADIO_COMMANDS
                    .try_send(state::RadioCommand::RNodeTx(payload))
                    .is_ok()
            });
            if !sent {
                state::log(format_args!(
                    "raw tunnel: RNode TX rejected (len={})",
                    data.len()
                ));
            }
        }
        Some(Kind::Adsb) => state::log(format_args!("raw tunnel: ADS-B is node to phone only")),
        None => state::log(format_args!("raw tunnel: unknown type {kind}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes_of(packet: &MeshPacket) -> &[u8] {
        match &packet.payload_variant {
            Some(MeshPacket_::PayloadVariant::Encrypted(bytes)) => bytes,
            _ => panic!("not encrypted"),
        }
    }

    #[test]
    fn a_long_frame_goes_in_two_chunks_and_comes_back_whole() {
        let frame: heapless::Vec<u8, 300> = (0..300).map(|i| i as u8).collect();
        let rx = RxMeta {
            snr_q4: -22,
            rssi_dbm: -101,
            sf_tier: 0x0B,
            frequency_error_hz: 812.0,
            coding_rate: 1,
        };
        let out: heapless::Vec<MeshPacket, 2> = packets(Kind::MeshCore, &frame, 7, rx).collect();
        assert_eq!(out.len(), 2);
        let first = bytes_of(&out[0]);
        assert_eq!(&first[..HEADER_LEN], b"JRAW\x01\x01\x07\x00\x02");
        assert_eq!(first.len(), 256);
        assert_eq!(
            &bytes_of(&out[1])[..HEADER_LEN],
            b"JRAW\x01\x01\x07\x01\x02"
        );
        assert_eq!(out[0].to, u32::MAX);
        assert_eq!(out[0].rx_snr, -5.5);
        assert_eq!(out[0].rx_rssi(), Some(&-101));
        assert_eq!(out[0].rx_frequency_error, 812.0);
        assert_eq!(out[0].rx_sf_tier, 0x0B);

        // Chunks out of order still make the frame.
        let mut rx = Reassembly::new();
        let second = bytes_of(&out[1]);
        assert!(rx.add(1, 7, 1, 2, &second[HEADER_LEN..], 10).is_none());
        let (kind, whole) = rx.add(1, 7, 0, 2, &first[HEADER_LEN..], 20).unwrap();
        assert_eq!(kind, 1);
        assert_eq!(whole, frame.as_slice());
    }

    #[test]
    fn a_frame_too_long_is_not_sent() {
        let frame = [0u8; MAX_FRAME + 1];
        assert_eq!(
            packets(Kind::RNode, &frame, 1, RxMeta::default()).count(),
            0
        );
        assert_eq!(
            packets(Kind::RNode, &frame[..MAX_FRAME], 1, RxMeta::default()).count(),
            2
        );
    }

    #[test]
    fn a_stale_or_different_frame_restarts_the_reassembly() {
        let mut rx = Reassembly::new();
        assert!(rx.add(1, 3, 0, 2, &[1; CHUNK_SIZE], 1000).is_none());
        // 5 s later the first chunk is gone.
        assert!(rx.add(1, 3, 1, 2, &[2; 10], 6000).is_none());
        let (_, whole) = rx.add(1, 3, 0, 2, &[1; CHUNK_SIZE], 6100).unwrap();
        assert_eq!(whole.len(), CHUNK_SIZE + 10);
        // Another seq replaces a half frame.
        assert!(rx.add(1, 4, 0, 2, &[1; CHUNK_SIZE], 7000).is_none());
        assert!(rx.add(1, 5, 1, 2, &[2; 10], 7001).is_none());
    }

    #[test]
    fn ordinary_phone_packets_are_not_the_tunnels() {
        let mut packet = MeshPacket::default();
        assert!(!from_phone(&packet));
        packet.payload_variant = Some(MeshPacket_::PayloadVariant::Encrypted(
            heapless::Vec::from_slice(b"NOTRAW\x01\x01\x01\x00\x01x").unwrap(),
        ));
        assert!(!from_phone(&packet));
        // With the magic it is taken, even with the feature off.
        packet.payload_variant = Some(MeshPacket_::PayloadVariant::Encrypted(
            heapless::Vec::from_slice(b"JRAW\x01\x01\x01\x00\x01x").unwrap(),
        ));
        assert!(from_phone(&packet));
    }
}
