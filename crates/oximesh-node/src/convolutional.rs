// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `CONVOLUTIONAL` (C++ `93ee8a325`): an LR2021 sends every LoRa
//! packet with the long interleaver and convolutional coding, raw coding
//! rate 8 (4/6) or 9 (4/8). Only LR20xx chips decode those; receiving is
//! unchanged, as the header carries the rate. RAM only, off after a reboot.
//!
//! As in C++ it applies to everything the chip sends on LoRa, on any SF,
//! and stays set (but unused) while SETFLRC runs.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use oximesh_radio::TxCoding;

static RAW: AtomicU8 = AtomicU8::new(0);
static SUPPORTED: AtomicBool = AtomicBool::new(false);

/// The radio task found a radio with the convolutional rates (an LR2021).
pub fn set_supported(supported: bool) {
    SUPPORTED.store(supported, Ordering::Relaxed);
}

/// Whether the radio has the convolutional rates.
pub fn supported() -> bool {
    SUPPORTED.load(Ordering::Relaxed)
}

/// The raw coding rate every LoRa packet goes out with, 8 or 9; 0 when off.
pub fn raw() -> u8 {
    RAW.load(Ordering::Relaxed)
}

/// The same as a coding rate, `None` when off.
pub fn coding() -> Option<TxCoding> {
    match raw() {
        8 => TxCoding::new(13),
        9 => TxCoding::new(14),
        _ => None,
    }
}

/// Turns it on (8 or 9) or off (0); the radio takes it at once, as C++
/// reconfigures on the spot.
pub fn set(raw: u8) {
    RAW.store(raw, Ordering::Relaxed);
    let _ = crate::state::RADIO_COMMANDS.try_send(crate::state::RadioCommand::ReloadLink);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::airtime::{max_rx_frame_ms, packet_time_ms};

    #[test]
    fn is_timed_as_sent_and_never_shortens_the_receive_hold() {
        let link = oximesh_radio::LinkConfig::lora(
            869_525_000,
            oximesh_radio::LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 250_000,
                coding_rate: 5,
            },
            0x2B,
            16,
        );
        let hold = max_rx_frame_ms(&link);
        for (raw, number) in [(8, 13), (9, 14)] {
            RAW.store(raw, Ordering::Relaxed);
            let mut same = link;
            same.packet.tx_coding = TxCoding::new(number);
            let (timed, held) = (packet_time_ms(100, &link), max_rx_frame_ms(&link));
            RAW.store(0, Ordering::Relaxed);
            assert_eq!(timed, packet_time_ms(100, &same), "raw {raw}");
            assert!(timed > packet_time_ms(100, &link), "raw {raw}");
            assert_eq!(held, hold, "raw {raw}");
        }
    }
}
