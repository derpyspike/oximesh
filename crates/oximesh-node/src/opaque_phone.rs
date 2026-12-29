// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Packets we cannot decrypt, shown to the phone (Nexus `FEATURES`
//! `FORWARD_OPAQUE_TO_PHONE`, or only the DMs between two other nodes with
//! `FORWARD_FOREIGN_PKI_TO_PHONE`). Whether they are relayed does not matter.

use core::sync::atomic::{AtomicU32, Ordering};

use oximesh_mesh::PacketHeader;
use oximesh_store::nexus_vault::fields;

use crate::state;

const FEATURE_OPAQUE: u64 = 1 << 0;
const FEATURE_FOREIGN_PKI: u64 = 1 << 1;

static OPAQUE: AtomicU32 = AtomicU32::new(0);
static FOREIGN_PKI: AtomicU32 = AtomicU32::new(0);

/// Packets forwarded since boot: all, and the DMs between other nodes.
pub fn counts() -> (u32, u32) {
    (
        OPAQUE.load(Ordering::Relaxed),
        FOREIGN_PKI.load(Ordering::Relaxed),
    )
}

/// Starts the counters at zero.
pub fn clear_counts() {
    OPAQUE.store(0, Ordering::Relaxed);
    FOREIGN_PKI.store(0, Ordering::Relaxed);
}

/// Whether the phone gets this packet; counts it when it does.
pub fn wanted(header: &PacketHeader) -> bool {
    let features = state::with_nexus_vault(|vault| vault.u64(fields::FEATURES_MASK));
    let foreign_pki = looks_like_foreign_pki(header, state::our_num());
    if !allowed(features, foreign_pki) {
        return false;
    }
    OPAQUE.fetch_add(1, Ordering::Relaxed);
    if foreign_pki {
        FOREIGN_PKI.fetch_add(1, Ordering::Relaxed);
    }
    true
}

fn allowed(features: u64, foreign_pki: bool) -> bool {
    features & FEATURE_OPAQUE != 0 || (features & FEATURE_FOREIGN_PKI != 0 && foreign_pki)
}

/// C++ `looksLikeForeignPKI`: a PKI DM between two other nodes.
fn looks_like_foreign_pki(header: &PacketHeader, our_num: u32) -> bool {
    header.channel.as_u8() == 0 && !header.to.is_broadcast() && header.to.as_u32() != our_num
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_switch_lets_its_packets_through() {
        assert!(!allowed(0, true));
        assert!(allowed(FEATURE_OPAQUE, false));
        assert!(allowed(FEATURE_OPAQUE, true));
        assert!(allowed(FEATURE_FOREIGN_PKI, true));
        assert!(!allowed(FEATURE_FOREIGN_PKI, false));
        // The other FEATURES bits do not matter.
        assert!(!allowed(!(FEATURE_OPAQUE | FEATURE_FOREIGN_PKI), true));
    }
}
