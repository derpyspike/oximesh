// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Traffic management (C++ `TrafficManagementModule`): packets this node
//! neither shows nor relays, to keep a busy mesh quiet.
//!
//! - **Positions** on a public preset channel that stay in the same grid
//!   cell are dropped for `position_min_interval_secs` (6 h unless
//!   configured, 0: off). Trackers may repeat hourly, lost-and-found nodes
//!   every 15 minutes.
//! - **Rate limit**: more than `rate_limit_max_packets` of a node within
//!   `rate_limit_window_secs` (either 0: off). Routing and admin packets do
//!   not count.
//! - **Unknown packets**: more than `unknown_packet_threshold` packets of a
//!   node that we cannot decode within 5 minutes (0: off).
//!
//! Left out: the NodeInfo answers on behalf of other nodes (C++ compiles
//! them out too) and the next-hop overflow cache (our NodeDB on a board with
//! PSRAM keeps far more nodes than C++'s). Times are kept in seconds, not in
//! C++'s 1 to 6 minute ticks.

use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_mesh::PacketHeader;
use oximesh_proto::meshtastic::{Config_::DeviceConfig_::Role, Data, PortNum};

use crate::{position, state};

/// Nodes followed at once with PSRAM (C++ `TRAFFIC_MANAGEMENT_CACHE_SIZE`).
const SLOTS: usize = 2048;
/// The same on an nRF52840, where the table is on the heap (6 KB).
const HEAP_SLOTS: usize = 250;
/// C++ `default_traffic_mgmt_position_precision_bits`: cells of about 90 m.
const POSITION_PRECISION: u32 = 19;
const TRACKER_INTERVAL_SECS: u32 = 60 * 60;
const LOST_AND_FOUND_INTERVAL_SECS: u32 = 15 * 60;
const UNKNOWN_WINDOW_SECS: u32 = 5 * 60;
/// C++ counts in 6 bits and caps both thresholds.
const MAX_THRESHOLD: u32 = 60;

/// What is remembered of one node; all zero is a free slot.
#[derive(Clone, Copy, Default)]
struct Entry {
    node: u32,
    position_at: u32,
    rate_since: u32,
    unknown_since: u32,
    last_used: u32,
    /// 0: no position seen.
    fingerprint: u8,
    rate_count: u8,
    unknown_count: u8,
    /// The last role heard, for a node the NodeDB has forgotten.
    role: u8,
}

/// Packets dropped since boot, for `/nexus TM`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Positions of nodes that have not moved.
    pub positions: u32,
    /// Packets over the rate limit.
    pub rate_limited: u32,
    /// Packets we cannot decode.
    pub unknown: u32,
}

/// Why a packet is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drop {
    /// The node has not moved since its last position.
    Position,
    /// The node sends too much.
    RateLimit,
}

struct Traffic {
    entries: &'static mut [Entry],
    stats: Stats,
}

static TRAFFIC: Mutex<RefCell<Option<Traffic>>> = Mutex::new(RefCell::new(None));

/// Takes the node table from PSRAM at boot; without PSRAM nothing is dropped.
pub fn place() {
    // SAFETY: an all-zero `Entry` is a free slot.
    if let Some(entries) = unsafe { state::psram_zeroed::<Entry>(SLOTS) } {
        start(entries);
    }
}

/// Takes the smaller node table from the heap at boot, for boards without
/// PSRAM whose heap has the room (nRF52840).
pub fn place_on_heap() {
    start(alloc::vec![Entry::default(); HEAP_SLOTS].leak());
}

fn start(entries: &'static mut [Entry]) {
    critical_section::with(|cs| {
        *TRAFFIC.borrow(cs).borrow_mut() = Some(Traffic {
            entries,
            stats: Stats::default(),
        });
    });
}

/// Seconds since boot.
fn now_secs() -> u32 {
    state::now_ms() / 1000
}

fn with<R>(f: impl FnOnce(&mut Traffic) -> R) -> Option<R> {
    critical_section::with(|cs| TRAFFIC.borrow(cs).borrow_mut().as_mut().map(f))
}

/// The counters; `None` while the module does not run.
pub fn stats() -> Option<Stats> {
    with(|traffic| traffic.stats)
}

/// Sets the counters back to zero.
pub fn reset_stats() {
    with(|traffic| traffic.stats = Stats::default());
}

/// Whether to drop a decoded packet that is neither from nor to us.
pub fn check(header: &PacketHeader, data: &Data, channel: Option<usize>) -> Option<Drop> {
    let config = state::traffic_management_config();
    let from = header.from.as_u32();
    let now = now_secs();
    let role = state::node_brief(from).map(|node| node.role.0 as u8);

    if data.portnum == PortNum::PositionApp && config.position_min_interval_secs > 0 {
        let cell = channel
            .filter(|&index| state::is_preset_channel(index))
            .and_then(|index| fingerprint_of(data, index));
        if let Some(cell) = cell {
            let interval = config.position_min_interval_secs;
            let same = with(|traffic| traffic.same_position(from, role, cell, interval, now));
            if same == Some(true) {
                return Some(Drop::Position);
            }
        }
    }
    let exempt = matches!(data.portnum, PortNum::RoutingApp | PortNum::AdminApp);
    let (window, max) = (config.rate_limit_window_secs, config.rate_limit_max_packets);
    if !exempt && window > 0 && max > 0 {
        let limited = with(|traffic| traffic.over_rate(from, role, window, max, now));
        if limited == Some(true) {
            return Some(Drop::RateLimit);
        }
    }
    None
}

/// Whether to drop a packet we cannot decode.
pub fn drop_unknown(header: &PacketHeader) -> bool {
    let threshold = state::traffic_management_config().unknown_packet_threshold;
    let (from, now) = (header.from.as_u32(), now_secs());
    threshold > 0 && with(|traffic| traffic.over_unknown(from, threshold, now)) == Some(true)
}

/// The grid cell of a position packet, at the channel's own precision.
fn fingerprint_of(data: &Data, channel: usize) -> Option<u8> {
    let position = oximesh_mesh::payload::decode_position(data).ok()?;
    let (latitude, longitude) = (*position.latitude_i()?, *position.longitude_i()?);
    let precision = match position::precision_for_channel(&state::channels().channels, channel) {
        precision @ 1..=32 => precision,
        _ => POSITION_PRECISION,
    };
    Some(fingerprint(latitude, longitude, precision))
}

/// C++ `computePositionFingerprint`: the low four bits of each coordinate's
/// cell number, so neighbouring cells always differ. Never 0.
fn fingerprint(latitude: i32, longitude: i32, precision: u32) -> u8 {
    let mask = (1u32 << precision.min(4)) - 1;
    let cell = |coordinate: i32| ((coordinate as u32 >> (32 - precision)) & mask) as u8;
    match (cell(latitude) << 4) | cell(longitude) {
        0 => 0xFF,
        value => value,
    }
}

impl Traffic {
    /// The node's entry: its own, a free one or the one unused for longest.
    fn entry(&mut self, node: u32, role: Option<u8>, now: u32) -> &mut Entry {
        let mut slot = 0;
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.node == node {
                slot = index;
                break;
            }
            let best = &self.entries[slot];
            if best.node != 0 && (entry.node == 0 || entry.last_used < best.last_used) {
                slot = index;
            }
        }
        let entry = &mut self.entries[slot];
        if entry.node != node {
            *entry = Entry {
                node,
                position_at: 0,
                rate_since: 0,
                unknown_since: 0,
                last_used: now,
                fingerprint: 0,
                rate_count: 0,
                unknown_count: 0,
                role: Role::Client.0 as u8,
            };
        }
        entry.last_used = now;
        entry.role = role.unwrap_or(entry.role);
        entry
    }

    /// The same cell again within the interval. Only a position that passes
    /// starts a new interval, or a node that repeats often stays silent.
    fn same_position(
        &mut self,
        node: u32,
        role: Option<u8>,
        cell: u8,
        interval: u32,
        now: u32,
    ) -> bool {
        let entry = self.entry(node, role, now);
        let interval = match Role(i32::from(entry.role)) {
            Role::LostAndFound => interval.min(LOST_AND_FOUND_INTERVAL_SECS),
            Role::Tracker | Role::TakTracker => interval.min(TRACKER_INTERVAL_SECS),
            _ => interval,
        };
        let repeated = entry.fingerprint == cell && now.wrapping_sub(entry.position_at) < interval;
        if repeated {
            self.stats.positions += 1;
        } else {
            entry.fingerprint = cell;
            entry.position_at = now;
        }
        repeated
    }

    fn over_rate(&mut self, node: u32, role: Option<u8>, window: u32, max: u32, now: u32) -> bool {
        let entry = self.entry(node, role, now);
        let over = count(&mut entry.rate_count, &mut entry.rate_since, window, now)
            > max.min(MAX_THRESHOLD);
        self.stats.rate_limited += u32::from(over);
        over
    }

    fn over_unknown(&mut self, node: u32, threshold: u32, now: u32) -> bool {
        let entry = self.entry(node, None, now);
        let seen = count(
            &mut entry.unknown_count,
            &mut entry.unknown_since,
            UNKNOWN_WINDOW_SECS,
            now,
        );
        let over = seen > threshold.min(MAX_THRESHOLD);
        self.stats.unknown += u32::from(over);
        over
    }
}

/// Counts one packet in a window that starts with its first packet.
fn count(counter: &mut u8, since: &mut u32, window: u32, now: u32) -> u32 {
    if *counter == 0 || now.wrapping_sub(*since) >= window {
        *counter = 0;
        *since = now;
    }
    *counter = counter.saturating_add(1);
    u32::from(*counter)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u32 = 60 * 60;

    fn traffic(slots: usize) -> Traffic {
        Traffic {
            entries: std::vec![Entry::default(); slots].leak(),
            stats: Stats::default(),
        }
    }

    #[test]
    fn a_node_that_stays_put_is_heard_once_per_interval() {
        let mut traffic = traffic(4);
        assert!(!traffic.same_position(1, None, 7, 6 * HOUR, 100));
        assert!(traffic.same_position(1, None, 7, 6 * HOUR, 200));
        // The dropped copies do not push the interval forward.
        assert!(traffic.same_position(1, None, 7, 6 * HOUR, 99 + 6 * HOUR));
        assert!(!traffic.same_position(1, None, 7, 6 * HOUR, 100 + 6 * HOUR));
        // Moving passes at once.
        assert!(!traffic.same_position(1, None, 8, 6 * HOUR, 101 + 6 * HOUR));
        assert_eq!(traffic.stats.positions, 2);
    }

    #[test]
    fn trackers_and_lost_nodes_repeat_sooner() {
        for (role, interval) in [
            (Role::Tracker, HOUR),
            (Role::TakTracker, HOUR),
            (Role::LostAndFound, HOUR / 4),
        ] {
            let mut traffic = traffic(4);
            assert!(!traffic.same_position(1, Some(role.0 as u8), 7, 6 * HOUR, 0));
            // The role is kept once the NodeDB forgets the node.
            assert!(traffic.same_position(1, None, 7, 6 * HOUR, interval - 1));
            assert!(!traffic.same_position(1, None, 7, 6 * HOUR, interval));
        }
        // A shorter configured interval is never made longer.
        let mut traffic = traffic(4);
        assert!(!traffic.same_position(1, Some(Role::Tracker.0 as u8), 7, 60, 0));
        assert!(!traffic.same_position(1, None, 7, 60, 60));
    }

    #[test]
    fn the_rate_limit_starts_over_with_each_window() {
        let mut traffic = traffic(4);
        for _ in 0..3 {
            assert!(!traffic.over_rate(1, None, 300, 3, 10));
        }
        assert!(traffic.over_rate(1, None, 300, 3, 11));
        assert!(!traffic.over_rate(2, None, 300, 3, 11), "other node");
        assert!(!traffic.over_rate(1, None, 300, 3, 310));
        assert_eq!(traffic.stats.rate_limited, 1);
    }

    #[test]
    fn thresholds_stop_at_sixty() {
        let mut traffic = traffic(4);
        let passed = (0..100)
            .filter(|_| !traffic.over_unknown(1, 1000, 5))
            .count();
        assert_eq!(passed, 60);
    }

    #[test]
    fn a_full_table_forgets_the_node_unused_for_longest() {
        let mut traffic = traffic(2);
        traffic.same_position(1, None, 7, HOUR, 1);
        traffic.same_position(2, None, 7, HOUR, 2);
        traffic.same_position(1, None, 7, HOUR, 3);
        traffic.same_position(3, None, 7, HOUR, 4);
        assert!(traffic.same_position(1, None, 7, HOUR, 5), "still known");
        assert!(!traffic.same_position(2, None, 7, HOUR, 6), "forgotten");
    }

    #[test]
    fn neighbouring_cells_differ_and_none_is_zero() {
        let cell = 1 << (32 - 19);
        let here = fingerprint(404_000_000, -37_000_000, 19);
        assert_eq!(here, fingerprint(404_000_000 + 1, -37_000_000, 19));
        assert_ne!(here, fingerprint(404_000_000 + cell, -37_000_000, 19));
        assert_ne!(here, fingerprint(404_000_000, -37_000_000 + cell, 19));
        assert_eq!(fingerprint(0, 0, 19), 0xFF);
        // Precisions with fewer than four bits, and full precision.
        assert_ne!(fingerprint(i32::MIN, 0, 1), 0);
        assert_ne!(fingerprint(5, 6, 32), 0);
    }
}
