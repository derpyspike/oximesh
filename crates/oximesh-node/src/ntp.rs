// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! SNTP (RFC 4330): the request a Wi-Fi node sends to its NTP server and
//! what it takes from the answer.
//!
//! C++ uses the Arduino `NTPClient`, which takes the seconds of any 48-byte
//! answer. Here an answer also has to be a server's, from a synchronised
//! clock, and to the request that was sent.

/// The NTP port.
pub const PORT: u16 = 123;

/// The length of a request, and the shortest answer.
pub const PACKET_LEN: usize = 48;

/// Seconds between 1900 (NTP) and 1970 (Unix).
const UNIX_OFFSET: u64 = 2_208_988_800;

/// A client request. `nonce` goes out as the transmit timestamp, which the
/// server echoes; a random one tells nothing about this node's clock and
/// lets [`epoch_seconds`] refuse an answer to another request.
pub fn request(nonce: u64) -> [u8; PACKET_LEN] {
    let mut packet = [0u8; PACKET_LEN];
    // No leap warning, version 4, mode 3 (client).
    packet[0] = (4 << 3) | 3;
    packet[40..48].copy_from_slice(&nonce.to_be_bytes());
    packet
}

/// The Unix time of a server's answer to the request with `nonce`, or
/// `None` for anything else: another mode, a clock that is not synchronised
/// (leap indicator 3, stratum 0 or above 15), another request's answer.
pub fn epoch_seconds(answer: &[u8], nonce: u64) -> Option<u32> {
    if answer.len() < PACKET_LEN {
        return None;
    }
    let leap = answer[0] >> 6;
    let mode = answer[0] & 0x07;
    let stratum = answer[1];
    if mode != 4 || leap == 3 || !(1..=15).contains(&stratum) {
        return None;
    }
    if answer[24..32] != nonce.to_be_bytes() {
        return None;
    }
    let seconds = u32::from_be_bytes([answer[40], answer[41], answer[42], answer[43]]);
    if seconds == 0 {
        return None;
    }
    // NTP seconds wrap in 2036. A value without its top bit is after that
    // wrap (RFC 4330 section 3): the top bit is set from 1968 to 2036.
    let since_1900 = if seconds & 0x8000_0000 == 0 {
        u64::from(seconds) + (1 << 32)
    } else {
        u64::from(seconds)
    };
    u32::try_from(since_1900 - UNIX_OFFSET).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: u64 = 0x0123_4567_89AB_CDEF;

    /// A server's answer to the request with [`NONCE`].
    fn answer(ntp_seconds: u32) -> [u8; PACKET_LEN] {
        let mut packet = [0u8; PACKET_LEN];
        // No leap warning, version 4, mode 4 (server).
        packet[0] = (4 << 3) | 4;
        packet[1] = 2;
        packet[24..32].copy_from_slice(&NONCE.to_be_bytes());
        packet[40..44].copy_from_slice(&ntp_seconds.to_be_bytes());
        packet
    }

    #[test]
    fn a_request_is_a_version_4_client_packet_with_the_nonce() {
        let packet = request(NONCE);
        assert_eq!(packet[0], 0x23);
        assert_eq!(packet[1..40], [0u8; 39]);
        assert_eq!(packet[40..48], NONCE.to_be_bytes());
    }

    #[test]
    fn an_answer_gives_unix_seconds() {
        // 2026-12-13 13:00:00 UTC is 1 797 166 800 in Unix time.
        let ntp = 1_797_166_800 + 2_208_988_800u64;
        assert_eq!(
            epoch_seconds(&answer(ntp as u32), NONCE),
            Some(1_797_166_800)
        );
    }

    #[test]
    fn an_answer_after_the_2036_wrap_gives_unix_seconds() {
        // 2040-01-01 00:00:00 UTC is 2 208 988 800 in Unix time; its NTP
        // seconds no longer fit in 32 bits.
        let ntp = 2_208_988_800u64 + 2_208_988_800;
        assert!(ntp > u64::from(u32::MAX));
        assert_eq!(
            epoch_seconds(&answer(ntp as u32), NONCE),
            Some(2_208_988_800)
        );
    }

    #[test]
    fn an_answer_to_another_request_is_refused() {
        assert_eq!(epoch_seconds(&answer(0xEC00_0000), NONCE + 1), None);
    }

    #[test]
    fn a_short_answer_is_refused() {
        assert_eq!(epoch_seconds(&answer(0xEC00_0000)[..47], NONCE), None);
    }

    #[test]
    fn only_a_server_answer_counts() {
        let mut packet = answer(0xEC00_0000);
        packet[0] = (4 << 3) | 3;
        assert_eq!(epoch_seconds(&packet, NONCE), None);
    }

    #[test]
    fn an_unsynchronised_server_is_refused() {
        // Stratum 0 is a kiss-of-death packet, 16 an unsynchronised clock.
        for stratum in [0, 16] {
            let mut packet = answer(0xEC00_0000);
            packet[1] = stratum;
            assert_eq!(epoch_seconds(&packet, NONCE), None);
        }
        let mut packet = answer(0xEC00_0000);
        packet[0] |= 3 << 6;
        assert_eq!(epoch_seconds(&packet, NONCE), None);
    }

    #[test]
    fn an_answer_without_a_time_is_refused() {
        assert_eq!(epoch_seconds(&answer(0), NONCE), None);
    }
}
