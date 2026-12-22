// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Hybrid radio primitives: the C++ multi-SF TIER table and the frame
//! classifier.
//!
//! [`multi_sf`] is the TIER table exactly as the C++ Nexus vault stores it
//! (LR2021 same-carrier detectors). [`Classifier`] tells protocols apart on a
//! shared syncword, and [`FrameEnvelope`] carries a classified frame to the
//! personas.

#![forbid(unsafe_code)]
#![no_std]

pub mod multi_sf;

use oximesh_meshcore::FrameInfo;
use oximesh_policy::Protocol;
use oximesh_radio::{RxInfo, SyncWord};

/// A received frame with its classified protocol and radio metadata.
#[derive(Clone, Copy, Debug)]
pub struct FrameEnvelope<'a> {
    /// Raw radio bytes.
    pub bytes: &'a [u8],
    /// Protocol selected by the classifier.
    pub protocol: Protocol,
    /// Radio metadata for the frame.
    pub info: RxInfo,
}

/// Classifies raw frames by the sync word and a conservativeness check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Classifier {
    /// SX126x Meshtastic sync word register value.
    pub meshtastic_sync: u16,
    /// SX126x MeshCore/RNode sync word register value.
    pub meshcore_sync: u16,
    /// SX126x hybrid receive word.
    pub hybrid_sync: u16,
}

impl Classifier {
    /// Default Meshtastic/MeshCore sync words.
    pub const fn new() -> Self {
        Self {
            meshtastic_sync: 0x24B4,
            meshcore_sync: 0x1424,
            hybrid_sync: 0x14B4,
        }
    }

    /// Classifies one frame.
    ///
    /// `0x14B4` is the SX126x hybrid receive word. Frames on it are
    /// Meshtastic here: whether one is JenCore is decided before, as C++ does
    /// it (JenCore on, JenCore-shaped, and not decoding on our channels), since
    /// a header check alone would take some Meshtastic frames. On the pure
    /// `0x1424` word a non-MeshCore frame is treated as an RNode/Reticulum
    /// payload.
    pub fn classify(&self, info: &RxInfo, frame: &[u8]) -> Protocol {
        let SyncWord::Lora(sync) = info.sync_word else {
            return Protocol::Unknown;
        };

        if sync == self.meshtastic_sync || sync == self.hybrid_sync {
            Protocol::Meshtastic
        } else if sync == self.meshcore_sync {
            if FrameInfo::parse(frame).is_some() {
                Protocol::MeshCore
            } else {
                Protocol::RNode
            }
        } else {
            Protocol::Unknown
        }
    }
}

impl Default for Classifier {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use oximesh_policy::Protocol;
    use oximesh_radio::{RxInfo, SyncWord};

    use super::Classifier;

    fn rx_info(sync: u16) -> RxInfo {
        RxInfo {
            len: 0,
            rssi_dbm: -70,
            snr_q4: Some(24),
            frequency_error_hz: None,
            coding_rate: None,
            bitrate_bps: None,
            sync_word: SyncWord::Lora(sync),
            frequency_hz: 869_618_000,
            spreading_factor: Some(6),
            detector: 0,
            no_crc: false,
        }
    }

    #[test]
    fn classifier_uses_syncword_and_meshcore_shape() {
        let classifier = Classifier::new();
        let meshcore_frame = [0x15, 0x00, 0xAA, 0xBB];
        let not_meshcore = [0xFF, 0xFF, 0xFF, 0xFF];

        assert_eq!(
            classifier.classify(&rx_info(0x24B4), &not_meshcore),
            Protocol::Meshtastic
        );
        assert_eq!(
            classifier.classify(&rx_info(0x1424), &meshcore_frame),
            Protocol::MeshCore
        );
        assert_eq!(
            classifier.classify(&rx_info(0x1424), &not_meshcore),
            Protocol::RNode
        );
        assert_eq!(
            classifier.classify(&rx_info(0x14B4), &meshcore_frame),
            Protocol::Meshtastic
        );
        assert_eq!(
            classifier.classify(&rx_info(0x14B4), &not_meshcore),
            Protocol::Meshtastic
        );
        assert_eq!(
            classifier.classify(&rx_info(0x0000), &not_meshcore),
            Protocol::Unknown
        );
    }
}
