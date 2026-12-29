// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The nodes we hear directly (C++ `NeighborInfoModule`).
//!
//! Any packet that took no hops, and any NeighborInfo whose last
//! transmitter we can name, makes that transmitter a neighbour. One not
//! heard for twice its broadcast interval is forgotten, and a full list
//! forgets the one heard longest ago.

use core::cell::RefCell;

use critical_section::Mutex;
use heapless::Vec;
use oximesh_mesh::{relay, PacketHeader};
use oximesh_proto::meshtastic::{Data, Neighbor, NeighborInfo, PortNum};

use crate::state;

/// C++ `MAX_NUM_NEIGHBORS`.
const MAX_NEIGHBORS: usize = 10;

struct Heard {
    node: u32,
    snr_q4: i16,
    at_secs: u32,
    /// How often it sends its NeighborInfo; ours until it tells.
    interval_secs: u32,
}

/// Oldest first.
struct Neighbors(Vec<Heard, MAX_NEIGHBORS>);

static NEIGHBORS: Mutex<RefCell<Neighbors>> = Mutex::new(RefCell::new(Neighbors(Vec::new())));

/// Learns from a packet heard over our radio.
pub fn on_packet(header: &PacketHeader, data: &Data, snr_q4: i16) {
    let Some((our_interval, _)) = state::neighbor_info_settings() else {
        return;
    };
    let info = (data.portnum == PortNum::NeighborinfoApp)
        .then(|| oximesh_mesh::payload::decode_neighbor_info(data).ok())
        .flatten();
    let (node, interval) = match &info {
        // C++ skips a list that only holds node 0: a test packet.
        Some(info) if is_dummy(info) => return,
        Some(info) => (
            last_transmitter(header, info),
            info.node_broadcast_interval_secs,
        ),
        None => (
            (relay::hops_away(header) == Some(0)).then(|| header.from.as_u32()),
            0,
        ),
    };
    let Some(node) = node.filter(|&node| node != 0 && node != state::our_num()) else {
        return;
    };
    // The interval is the sender's: worth nothing for a node that relayed it.
    let interval = (node == header.from.as_u32() && interval != 0).then_some(interval);
    let now = state::now_ms() / 1000;
    critical_section::with(|cs| {
        NEIGHBORS
            .borrow(cs)
            .borrow_mut()
            .heard(node, snr_q4, interval, our_interval, now)
    });
}

/// Our NeighborInfo.
pub fn build(interval_secs: u32) -> NeighborInfo {
    let mut info = NeighborInfo::default();
    info.set_node_id(state::our_num())
        .set_node_broadcast_interval_secs(interval_secs);
    let now = state::now_ms() / 1000;
    critical_section::with(|cs| {
        let mut neighbors = NEIGHBORS.borrow(cs).borrow_mut();
        neighbors.forget_silent(now);
        for heard in &neighbors.0 {
            let mut neighbor = Neighbor::default();
            neighbor
                .set_node_id(heard.node)
                .set_snr(f32::from(heard.snr_q4) / 4.0);
            let _ = info.neighbors.push(neighbor);
        }
    });
    info
}

fn is_dummy(info: &NeighborInfo) -> bool {
    matches!(info.neighbors.as_slice(), [only] if only.node_id == 0 && only.snr == 0.0)
}

/// Whose transmission of this NeighborInfo we heard. Relays leave the
/// payload as it is, so the header's relay byte tells; the payload's own
/// field counts only where it agrees, or without hop information.
fn last_transmitter(header: &PacketHeader, info: &NeighborInfo) -> Option<u32> {
    let claimed = info.last_sent_by_id;
    match relay::hops_away(header) {
        Some(0) => Some(header.from.as_u32()),
        None => Some(claimed),
        Some(_)
            if claimed != 0
                && claimed != info.node_id
                && relay::node_byte(claimed) == header.relay_node =>
        {
            Some(claimed)
        }
        Some(_) => state::resolve_neighbour(header.relay_node),
    }
}

impl Neighbors {
    fn heard(
        &mut self,
        node: u32,
        snr_q4: i16,
        interval: Option<u32>,
        our_interval: u32,
        now: u32,
    ) {
        let known = self.0.iter().position(|heard| heard.node == node);
        let interval_known = known.map(|index| self.0.remove(index).interval_secs);
        if self.0.is_full() {
            self.0.remove(0);
        }
        let _ = self.0.push(Heard {
            node,
            snr_q4,
            at_secs: now,
            interval_secs: interval.or(interval_known).unwrap_or(our_interval),
        });
    }

    fn forget_silent(&mut self, now: u32) {
        self.0.retain(|heard| {
            now.wrapping_sub(heard.at_secs) <= heard.interval_secs.saturating_mul(2)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u32 = 60 * 60;

    fn nodes(neighbors: &Neighbors) -> std::vec::Vec<u32> {
        neighbors.0.iter().map(|heard| heard.node).collect()
    }

    #[test]
    fn a_neighbour_lasts_twice_its_interval() {
        let mut neighbors = Neighbors(Vec::new());
        neighbors.heard(1, 20, Some(HOUR), 4 * HOUR, 0);
        neighbors.heard(2, 20, None, 4 * HOUR, 0);
        // A plain packet keeps the interval the node told before.
        neighbors.heard(1, 24, None, 4 * HOUR, 10);
        neighbors.forget_silent(10 + 2 * HOUR);
        assert_eq!(nodes(&neighbors), [2, 1]);
        assert_eq!(neighbors.0[1].snr_q4, 24);
        neighbors.forget_silent(11 + 2 * HOUR);
        assert_eq!(nodes(&neighbors), [2]);
        neighbors.forget_silent(8 * HOUR + 1);
        assert!(neighbors.0.is_empty());
    }

    #[test]
    fn a_full_list_forgets_the_oldest() {
        let mut neighbors = Neighbors(Vec::new());
        for node in 1..=10 {
            neighbors.heard(node, 0, None, HOUR, node);
        }
        neighbors.heard(1, 0, None, HOUR, 11);
        neighbors.heard(11, 0, None, HOUR, 12);
        assert_eq!(nodes(&neighbors), [3, 4, 5, 6, 7, 8, 9, 10, 1, 11]);
    }

    #[test]
    fn the_last_transmitter_is_the_sender_or_the_named_relay() {
        use oximesh_mesh::{HopLimit, HopStart, NodeNum};
        let mut header = PacketHeader::decode(&[0; 32]).unwrap();
        header.from = NodeNum::from_u32(0x1111_1122);
        header.hop_start = HopStart::new(3).unwrap();
        header.hop_limit = HopLimit::new(3).unwrap();
        let mut info = NeighborInfo::default();
        info.set_node_id(0x1111_1122)
            .set_last_sent_by_id(0x2222_2233);
        assert_eq!(last_transmitter(&header, &info), Some(0x1111_1122));
        header.hop_limit = HopLimit::new(2).unwrap();
        header.relay_node = 0x33;
        assert_eq!(last_transmitter(&header, &info), Some(0x2222_2233));
        // Another byte: the payload's claim is old, and no neighbour has it.
        header.relay_node = 0x44;
        assert_eq!(last_transmitter(&header, &info), None);
        header.hop_start = HopStart::new(0).unwrap();
        assert_eq!(last_transmitter(&header, &info), Some(0x2222_2233));
    }

    #[test]
    fn a_list_with_only_node_zero_is_a_dummy() {
        let mut info = NeighborInfo::default();
        assert!(!is_dummy(&info));
        let _ = info.neighbors.push(Neighbor::default());
        assert!(is_dummy(&info));
        info.neighbors[0].set_snr(1.0);
        assert!(!is_dummy(&info));
    }
}
