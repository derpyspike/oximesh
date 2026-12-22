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

/// Turns it on (8 or 9) or off (0); the radio takes it at once, as C++
/// reconfigures on the spot.
pub fn set(raw: u8) {
    RAW.store(raw, Ordering::Relaxed);
    let _ = crate::state::RADIO_COMMANDS.try_send(crate::state::RadioCommand::ReloadLink);
}
