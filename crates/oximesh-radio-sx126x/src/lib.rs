// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! SX126x-family radio driver.
//!
//! Phase 0 implements the SPI command layer and the async TX/RX loop. This
//! file currently pins the constants that the Meshtastic and MeshCore personas
//! share, because they are easy to get subtly wrong.
//!
//! The SX126x syncword register is two bytes. RadioLib, which the C++ firmware
//! uses, turns the one-byte LoRa syncword into a register value:
//!
//! ```text
//! Meshtastic 0x2B -> register 0x24B4
//! MeshCore   0x12 -> register 0x1424
//! Hybrid      -   -> register 0x14B4 (hears both)
//! ```
//!
//! The hybrid value only exists on SX126x parts with the correlator behaviour
//! Nexus relies on. It is not a standard Semtech setting.

#![forbid(unsafe_code)]
#![no_std]

#[cfg(test)]
extern crate std;

pub mod any;
pub mod board_io;
pub mod driver;
pub mod flrc_frames;
pub mod lora_support;

pub use board_io::{BoundedBusy, FrontendKind, HeltecV4Frontend};
pub use driver::MeshtasticRadio;

/// SX126x register value for the Meshtastic syncword.
pub const SYNCWORD_MESHTASTIC: u16 = 0x24B4;

/// SX126x register value for the MeshCore/RNode syncword.
pub const SYNCWORD_MESHCORE: u16 = 0x1424;

/// SX126x register value that receives both Meshtastic and MeshCore frames on
/// the same spreading factor.
pub const SYNCWORD_HYBRID: u16 = 0x14B4;

/// Largest frame the SX126x can transmit or receive in one packet.
pub const MAX_FRAME_LEN: usize = 255;

/// SX126x-family chips supported by the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// 150-960 MHz, the common Meshtastic part.
    Sx1262,
    /// 150-960 MHz variant with a different matching network.
    Sx1268,
    /// Lower-cost SX126x-compatible part.
    Llcc68,
}

/// A persona's syncword choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// Meshtastic on-air traffic.
    Meshtastic,
    /// MeshCore/JenCore and Reticulum RNode traffic.
    MeshCore,
}

/// Returns the register value for a single-protocol link.
pub const fn syncword_for(protocol: Protocol) -> u16 {
    match protocol {
        Protocol::Meshtastic => SYNCWORD_MESHTASTIC,
        Protocol::MeshCore => SYNCWORD_MESHCORE,
    }
}

/// Returns whether a chip can use the Nexus hybrid syncword.
///
/// The hybrid correlator is a property of the SX126x receive path used by the
/// tested boards. LLCC68 is deliberately excluded until it is measured.
pub const fn supports_hybrid_sync(variant: Variant) -> bool {
    matches!(variant, Variant::Sx1262 | Variant::Sx1268)
}

#[cfg(test)]
mod tests {
    use super::{
        supports_hybrid_sync, syncword_for, Protocol, Variant, SYNCWORD_HYBRID, SYNCWORD_MESHCORE,
        SYNCWORD_MESHTASTIC,
    };

    #[test]
    fn protocol_syncwords_match_the_oracle() {
        assert_eq!(syncword_for(Protocol::Meshtastic), 0x24B4);
        assert_eq!(syncword_for(Protocol::MeshCore), 0x1424);
        assert_eq!(SYNCWORD_MESHTASTIC, 0x24B4);
        assert_eq!(SYNCWORD_MESHCORE, 0x1424);
        assert_eq!(SYNCWORD_HYBRID, 0x14B4);
    }

    #[test]
    fn hybrid_sync_is_limited_to_measured_parts() {
        assert!(supports_hybrid_sync(Variant::Sx1262));
        assert!(supports_hybrid_sync(Variant::Sx1268));
        assert!(!supports_hybrid_sync(Variant::Llcc68));
    }
}
