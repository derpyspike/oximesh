// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Relaying packets this node cannot decode (C++ `relayOpaquePacket`).
//!
//! Another mesh's channel, or a DM between two other nodes, is relayed from
//! its plain header only. It never reaches the NodeDB, modules, phone or ACK
//! handling, and has its own duplicate list so it cannot affect routing.

use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_mesh::PacketHeader;
use oximesh_proto::meshtastic::Config_::DeviceConfig_::{RebroadcastMode, Role};

use crate::state;

/// Opaque packets remembered for duplicate suppression (C++ `OPAQUE_SEEN_MAX`).
const SEEN_SLOTS: usize = 32;

/// (sender, packet id) of recently relayed opaque packets, oldest overwritten.
struct Seen {
    entries: [(u32, u32); SEEN_SLOTS],
    next: usize,
}

static SEEN: Mutex<RefCell<Seen>> = Mutex::new(RefCell::new(Seen {
    entries: [(0, 0); SEEN_SLOTS],
    next: 0,
}));

/// True when (from, id) was relayed recently; otherwise remembers it.
fn seen_recently(from: u32, id: u32) -> bool {
    critical_section::with(|cs| {
        let mut seen = SEEN.borrow(cs).borrow_mut();
        if seen.entries.contains(&(from, id)) {
            return true;
        }
        let next = seen.next;
        seen.entries[next] = (from, id);
        seen.next = (next + 1) % SEEN_SLOTS;
        false
    })
}

/// Whether to relay an undecodable packet, following C++ `relayOpaquePacket`.
pub fn should_relay(header: &PacketHeader) -> bool {
    let our_num = state::our_num();
    let (from, to, id) = (header.from.as_u32(), header.to.as_u32(), header.id.as_u32());
    // Role and mode by the SF it came in on (SETROLESF, SETREBROADCASTSF).
    let mode = crate::routing::relay_mode(header);
    let relaying_mode = [
        RebroadcastMode::All,
        RebroadcastMode::AllSkipDecoding,
        RebroadcastMode::CorePortnumsOnly,
        RebroadcastMode::LocalOnly,
        RebroadcastMode::KnownOnly,
    ]
    .contains(&mode);
    // C++ `getLastByteOfNodeNum`: a node ending in 0x00 is 0xff.
    let our_byte = state::our_byte();
    if to == our_num
        || from == our_num
        || id == 0
        || header.hop_limit.as_u8() == 0
        || crate::routing::relay_role(header) == Role::ClientMute
        || !relaying_mode
        || state::our_user().is_licensed
        || (header.next_hop != 0 && header.next_hop != our_byte)
    {
        return false;
    }
    // LOCAL_ONLY and KNOWN_ONLY: only a PKI DM with a known party.
    if matches!(
        mode,
        RebroadcastMode::LocalOnly | RebroadcastMode::KnownOnly
    ) {
        let pki_dm = header.channel.as_u8() == 0 && !header.to.is_broadcast();
        if !(pki_dm && (state::is_known_node(from) || state::is_known_node(to))) {
            return false;
        }
    }
    // The original sender's own retransmissions always go out.
    let from_originator =
        header.hop_start.as_u8() > 0 && header.hop_start.as_u8() == header.hop_limit.as_u8();
    !seen_recently(from, id) || from_originator
}
