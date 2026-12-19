//! IP modem (Jenny, 2026-12-19): IPv4/IPv6 packets between one TCP client
//! (`tools/oxitun`, which runs a TUN interface) and the radio. The node only
//! carries them: no addresses, no relaying, one hop.
//!
//! On air a frame is [`MARKER`], a CRC-32 of the packet (big-endian), then
//! the IP packet, at most [`MTU`] bytes, on any modulation: on LoRa the link OxiRNode frames take (sync word 0x12,
//! or the RNode tier with TIER on), where Meshtastic nodes, which relay
//! packets they cannot decrypt, do not hear it and MeshCore drops it (0x40
//! reads as packet version 1); on FLRC the FLRC link. A frame counts as IP
//! only when its CRC-32 and the IP header's own length (and an IPv4
//! header's checksum) match, so a frame of another protocol that starts
//! with 0x40 is not taken. The CRC-32 (Jenny, 2026-12-19) backs up the
//! radio's own CRC-16, which misses 1 in 65,536 damaged frames.
//!
//! Received IP frames go to the client, or are dropped without one.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;

/// First byte of an IP frame.
pub const MARKER: u8 = 0x40;
/// Bytes of the CRC-32 after the marker.
pub const CRC_LEN: usize = 4;
/// Largest IP packet: marker, CRC-32 and packet fit one 254-byte FLRC
/// packet (one frame).
pub const MTU: usize = 254 - 1 - CRC_LEN;
/// The client's TCP port.
pub const TCP_PORT: u16 = 4430;

/// An IP packet.
pub type Packet = heapless::Vec<u8, MTU>;
/// A frame for the air: [`MARKER`], the CRC-32, then the packet.
pub type Frame = heapless::Vec<u8, 255>;

/// Packets heard, for the client.
pub static RECEIVED: Channel<CriticalSectionRawMutex, Packet, 4> = Channel::new();

static CLIENT: AtomicBool = AtomicBool::new(false);
/// IP frames queued for the air.
pub static SENT: AtomicU32 = AtomicU32::new(0);
/// IP frames heard and handed to the client.
pub static HEARD: AtomicU32 = AtomicU32::new(0);
/// IP frames dropped: no client, client too slow, or radio queue full.
pub static DROPPED: AtomicU32 = AtomicU32::new(0);
/// Frames that looked like IP but failed the CRC-32: damaged on air.
pub static CRC_FAILED: AtomicU32 = AtomicU32::new(0);

/// IP frames handed to the radio and not yet sent or given up. The TCP
/// server waits while [`MAX_IN_FLIGHT`] are, so the client's TCP slows down
/// instead of losing packets in a full queue (as the RNode host waits for
/// READY).
pub static IN_FLIGHT: AtomicU8 = AtomicU8::new(0);
/// See [`IN_FLIGHT`]: a few frames, so the radio never waits for the next.
pub const MAX_IN_FLIGHT: u8 = 6;

/// `count` IP frames left the radio queue (sent, or given up).
pub fn left_queue(count: usize) {
    let count = u8::try_from(count).unwrap_or(u8::MAX);
    let _ = IN_FLIGHT.fetch_update(Relaxed, Relaxed, |now| Some(now.saturating_sub(count)));
}

/// A client connected (true) or left.
pub fn set_client(connected: bool) {
    CLIENT.store(connected, Relaxed);
    // Nothing heard before this client is for it.
    while RECEIVED.try_receive().is_ok() {}
}

/// True for a whole IPv4 or IPv6 packet: its header's length matches, and
/// an IPv4 header's checksum.
pub fn is_ip_packet(packet: &[u8]) -> bool {
    match packet.first().map(|byte| byte >> 4) {
        Some(4) => {
            let header = usize::from(packet[0] & 0x0F) * 4;
            header >= 20
                && packet.len() >= header
                && usize::from(u16::from_be_bytes([packet[2], packet[3]])) == packet.len()
                && ipv4_checksum(&packet[..header]) == 0
        }
        Some(6) => {
            packet.len() >= 40
                && 40 + usize::from(u16::from_be_bytes([packet[4], packet[5]])) == packet.len()
        }
        _ => false,
    }
}

/// The one's-complement sum of an IPv4 header: 0 when its checksum is right.
fn ipv4_checksum(header: &[u8]) -> u16 {
    let mut sum = 0u32;
    for pair in header.chunks(2) {
        sum += u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]));
    }
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// The air frame for an IP packet from the client; `None` for anything else.
pub fn frame_for(packet: &[u8]) -> Option<Frame> {
    if packet.len() > MTU || !is_ip_packet(packet) {
        return None;
    }
    let mut frame = Frame::new();
    frame.push(MARKER).ok()?;
    frame
        .extend_from_slice(&oximesh_crypto::crc32(packet).to_be_bytes())
        .ok()?;
    frame.extend_from_slice(packet).ok()?;
    Some(frame)
}

/// Takes a received frame when it is an IP frame: to the client, or
/// dropped without one. False for any other frame.
pub fn received(frame: &[u8]) -> bool {
    let Some((&MARKER, rest)) = frame.split_first() else {
        return false;
    };
    let Some((crc, packet)) = rest.split_first_chunk::<CRC_LEN>() else {
        return false;
    };
    if !is_ip_packet(packet) {
        return false;
    }
    if oximesh_crypto::crc32(packet) != u32::from_be_bytes(*crc) {
        CRC_FAILED.fetch_add(1, Relaxed);
        return false;
    }
    let delivered = CLIENT.load(Relaxed)
        && Packet::from_slice(packet).is_ok_and(|packet| RECEIVED.try_send(packet).is_ok());
    if delivered {
        HEARD.fetch_add(1, Relaxed);
    } else {
        DROPPED.fetch_add(1, Relaxed);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that switch the one client on and off run one at a time.
    static CLIENT_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// An IPv4 UDP packet with a right header checksum.
    fn ipv4(payload: usize) -> std::vec::Vec<u8> {
        let total = 28 + payload;
        let mut packet = std::vec![
            0x45,
            0,
            (total >> 8) as u8,
            total as u8,
            0x12,
            0x34,
            0,
            0,
            64,
            17,
            0,
            0,
            10,
            0,
            0,
            1,
            10,
            0,
            0,
            2,
        ];
        let sum = ipv4_checksum(&packet);
        packet[10..12].copy_from_slice(&sum.to_be_bytes());
        packet.extend_from_slice(&[0x13, 0x88, 0x13, 0x88, 0, (8 + payload) as u8, 0, 0]);
        packet.extend(core::iter::repeat_n(0xAB, payload));
        packet
    }

    fn ipv6(payload: usize) -> std::vec::Vec<u8> {
        let mut packet = std::vec![0x60, 0, 0, 0, (payload >> 8) as u8, payload as u8, 17, 64];
        packet.extend_from_slice(&[0xFD; 32]);
        packet.extend(core::iter::repeat_n(0xCD, payload));
        packet
    }

    #[test]
    fn whole_ip_packets_are_ip_and_others_are_not() {
        assert!(is_ip_packet(&ipv4(10)));
        assert!(is_ip_packet(&ipv6(12)));
        // a byte more or less than the header says
        let mut long = ipv4(10);
        long.push(0);
        assert!(!is_ip_packet(&long));
        assert!(!is_ip_packet(&ipv6(12)[..51]));
        // a broken IPv4 checksum
        let mut bad = ipv4(10);
        bad[10] ^= 1;
        assert!(!is_ip_packet(&bad));
        // a Meshtastic-looking frame, too short, empty
        assert!(!is_ip_packet(&[0xFF; 30]));
        assert!(!is_ip_packet(&[0x45, 0, 0, 20]));
        assert!(!is_ip_packet(&[]));
    }

    #[test]
    fn a_frame_is_the_marker_then_the_packet_up_to_the_mtu() {
        let packet = ipv4(MTU - 28);
        let frame = frame_for(&packet).unwrap();
        assert_eq!(frame[0], MARKER);
        let crc = oximesh_crypto::crc32(&packet).to_be_bytes();
        assert_eq!(frame[1..5], crc);
        assert_eq!(&frame[5..], &packet[..]);
        assert_eq!(frame.len(), 254);
        assert!(frame_for(&ipv4(MTU - 27)).is_none());
        assert!(frame_for(&[1, 2, 3]).is_none());
    }

    #[test]
    fn heard_ip_goes_to_the_client_or_is_dropped() {
        let _serial = CLIENT_TESTS.lock();
        let frame = frame_for(&ipv6(20)).unwrap();
        set_client(false);
        let dropped = DROPPED.load(Relaxed);
        assert!(received(&frame));
        assert_eq!(DROPPED.load(Relaxed), dropped + 1);
        assert!(RECEIVED.try_receive().is_err());
        set_client(true);
        assert!(received(&frame));
        assert_eq!(&RECEIVED.try_receive().unwrap()[..], &frame[1 + CRC_LEN..]);
        set_client(false);
        // another protocol's frame that starts with the marker stays theirs
        assert!(!received(&[MARKER, 0x45, 0, 0, 9]));
        assert!(!received(&[0x00, 0x45]));
    }

    #[test]
    fn a_damaged_ip_frame_fails_the_crc_32() {
        let _serial = CLIENT_TESTS.lock();
        set_client(true);
        let good = frame_for(&ipv4(40)).unwrap();
        let failed = CRC_FAILED.load(Relaxed);
        // a payload byte the IP checks don't cover
        let mut damaged = good.clone();
        damaged[1 + CRC_LEN + 30] ^= 0x01;
        assert!(!received(&damaged));
        // the CRC itself
        let mut damaged = good.clone();
        damaged[2] ^= 0x80;
        assert!(!received(&damaged));
        assert_eq!(CRC_FAILED.load(Relaxed), failed + 2);
        assert!(RECEIVED.try_receive().is_err());
        // a frame without the CRC (the format before it) is not IP either
        let mut old = Frame::new();
        old.push(MARKER).unwrap();
        old.extend_from_slice(&ipv4(40)).unwrap();
        assert!(!received(&old));
        set_client(false);
    }
}
