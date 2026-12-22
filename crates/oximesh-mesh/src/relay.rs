// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Relay decisions of the C++ router (`FloodingRouter`, `NextHopRouter`,
//! `PacketHistory`, `RadioInterface` delays), as plain functions.
//!
//! The firmware owns the radio, the TX queue and the NodeDB; it asks this
//! module what C++ would decide. Line references are to Nexus v2.8.202
//! `src/mesh/`.

use oximesh_proto::meshtastic::Config_::DeviceConfig_::{RebroadcastMode, Role};
use oximesh_proto::meshtastic::PortNum;
use oximesh_time::Millis;

use crate::packet::PacketHeader;

/// Relayers remembered per packet (`NUM_RELAYERS`).
pub const RELAYERS: usize = 6;
/// `CWmin` / `CWmax` (`RadioInterface.h`).
pub const CW_MIN: u8 = 3;
/// See [`CW_MIN`].
pub const CW_MAX: u8 = 8;

/// The low byte C++ uses for `relay_node` / `next_hop` (`getLastByteOfNodeNum`).
pub const fn node_byte(num: u32) -> u8 {
    match (num & 0xff) as u8 {
        0 => 0xff,
        byte => byte,
    }
}

/// `getHopsAway`: hops the packet has travelled, `None` when unknown.
pub fn hops_away(header: &PacketHeader) -> Option<u8> {
    let (start, limit) = (header.hop_start.as_u8(), header.hop_limit.as_u8());
    (start != 0 && start >= limit).then(|| start - limit)
}

/// `isRebroadcaster`: every role but CLIENT_MUTE, every mode but NONE.
pub fn is_rebroadcaster(role: Role, mode: RebroadcastMode) -> bool {
    role != Role::ClientMute && mode != RebroadcastMode::None
}

/// `perhapsRebroadcast` gate for a decoded packet (`NextHopRouter.cpp:282-290`).
pub fn may_relay(header: &PacketHeader, our_num: u32, rebroadcaster: bool) -> bool {
    let our_byte = node_byte(our_num);
    let (from, to) = (header.from.as_u32(), header.to.as_u32());
    rebroadcaster
        && to != our_num
        && from != our_num
        && from != 0
        && header.hop_limit.as_u8() > 0
        && header.id.as_u32() != 0
        && (header.next_hop == 0 || header.next_hop == our_byte)
}

/// The core port list of `CORE_PORTNUMS_ONLY` (`Router.cpp:1645-1660`).
pub fn is_core_port(port: PortNum) -> bool {
    [
        PortNum::TextMessageApp,
        PortNum::TextMessageCompressedApp,
        PortNum::PositionApp,
        PortNum::NodeinfoApp,
        PortNum::RoutingApp,
        PortNum::TelemetryApp,
        PortNum::AdminApp,
        PortNum::AlertApp,
        PortNum::KeyVerificationApp,
        PortNum::WaypointApp,
        PortNum::StoreForwardApp,
        PortNum::TracerouteApp,
        PortNum::StoreForwardPlusplusApp,
    ]
    .contains(&port)
}

/// Roles that keep a favourite infrastructure node's hop count and never
/// cancel (ROUTER, ROUTER_LATE) or cancel only for non-favourites (CLIENT_BASE).
pub fn is_infrastructure(role: Role) -> bool {
    matches!(role, Role::Router | Role::RouterLate | Role::ClientBase)
}

/// What keeps a relay from decrementing the hop limit
/// (`Router::shouldDecrementHopLimit`, `Router.cpp:257-321`).
#[derive(Clone, Copy, Debug, Default)]
pub struct HopKeep {
    /// Nexus Zero-Hop matched the previous relayer (with its port exceptions).
    pub zero_hop: bool,
    /// The previous relayer resolves uniquely to a favourite node with a User
    /// and role ROUTER, ROUTER_LATE or CLIENT_BASE.
    pub favourite_infrastructure: bool,
}

/// True when the relayed copy gets `hop_limit - 1`.
pub fn decrements_hop_limit(header: &PacketHeader, role: Role, keep: HopKeep) -> bool {
    if hops_away(header) == Some(0) || !is_infrastructure(role) {
        return true;
    }
    !(keep.zero_hop || keep.favourite_infrastructure)
}

/// Inputs of `roleAllowsCancelingDupe` (`FloodingRouter.cpp:158-198`).
#[derive(Clone, Copy, Debug, Default)]
pub struct CancelInputs {
    /// Nexus CLIENTALWAYS.
    pub client_always: bool,
    /// The dupe's `relay_node` is in the Nexus IDR mask.
    pub ignore_dupe_relay: bool,
    /// Nexus BASETEXTS is on and the packet is a text message.
    pub base_text: bool,
    /// The packet is from (or, for unicast, to) a favourite node.
    pub favourite_party: bool,
}

/// May hearing a dupe cancel our queued relay? IDR wins over the role.
pub fn allows_cancel(role: Role, inputs: CancelInputs) -> bool {
    if inputs.client_always || inputs.ignore_dupe_relay || inputs.base_text {
        return false;
    }
    match role {
        Role::Router | Role::RouterLate => false,
        Role::ClientBase => !inputs.favourite_party,
        _ => true,
    }
}

/// Which contention window a relay uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    /// `random(0, 2*CW)` slots (ROUTER).
    Router,
    /// `16 + random(0, 2^CW)` slots (everyone else).
    Client,
}

/// `shouldRebroadcastEarlyLikeRouter`, with the Nexus `t_m` override
/// (1 always router, 2 never). `base_early`: BASEEARLY applies to the packet.
pub fn window(role: Role, t_m: u8, base_early: bool) -> Window {
    match t_m {
        1 => Window::Router,
        2 => Window::Client,
        _ if role == Role::Router || base_early => Window::Router,
        _ => Window::Client,
    }
}

/// Arduino `map()` on integers, as C++ uses it for the CW: the input is
/// truncated toward zero, the result is not clamped.
fn map(x: i32, in_min: i32, in_max: i32, out_min: i32, out_max: i32) -> i32 {
    (x - in_min) * (out_max - out_min) / (in_max - in_min) + out_min
}

/// `getCWsize(snr)`: a better SNR waits longer, so far nodes relay first.
pub fn cw_for_snr(snr_db: f32) -> u8 {
    map(snr_db as i32, -20, 10, CW_MIN.into(), CW_MAX.into()).clamp(0, 15) as u8
}

/// Duplicates of a packet we must hear before they cancel our queued relay
/// (C++ `RepeatScalingModule`): two for a text, which has no other retry, on
/// a mesh with air to spare, else one.
pub fn dupes_to_cancel(port: PortNum, mesh_busy: bool) -> u8 {
    let text = matches!(
        port,
        PortNum::TextMessageApp | PortNum::TextMessageCompressedApp
    );
    if text && !mesh_busy {
        2
    } else {
        1
    }
}

/// C++ `meshTooBusy`: no air for extra repeats, by channel and TX
/// utilisation (percent) and the estimated number of active direct
/// neighbours.
pub fn mesh_too_busy(channel_percent: f32, tx_percent: f32, direct_nodes: u32) -> bool {
    channel_percent > 10.0 || tx_percent > 4.0 || direct_nodes > 10
}

/// CW from channel utilisation, for our own packets.
pub fn cw_for_utilisation(percent: f32) -> u8 {
    map(percent as i32, 0, 100, CW_MIN.into(), CW_MAX.into()).clamp(0, 15) as u8
}

/// Relay delay in ms (`getTxDelayMsecWeighted`). `random` is any u32.
pub fn relay_delay_ms(window: Window, cw: u8, slot_ms: u32, random: u32) -> u32 {
    match window {
        Window::Router => random % (2 * u32::from(cw)).max(1) * slot_ms,
        Window::Client => (2 * u32::from(CW_MAX) + random % (1u32 << cw)) * slot_ms,
    }
}

/// Delay of our own packets (`getTxDelayMsec`).
pub fn local_delay_ms(cw: u8, slot_ms: u32, random: u32) -> u32 {
    random % (1u32 << cw) * slot_ms
}

/// ROUTER_LATE's late window (`getTxDelayMsecWeightedWorst`).
pub fn late_window_ms(cw: u8, slot_ms: u32) -> u32 {
    (2 * u32::from(CW_MAX) + (1u32 << cw)) * slot_ms
}

/// C++ `fixPriority` values (`MeshPacket.Priority`): higher goes first.
pub mod priority {
    /// Plain traffic.
    pub const DEFAULT: u8 = 64;
    /// want_ack or want_response.
    pub const RELIABLE: u8 = 70;
    /// A reply (`request_id` set).
    pub const RESPONSE: u8 = 80;
    /// Text and admin.
    pub const HIGH: u8 = 100;
    /// Routing (ACK/NAK).
    pub const ACK: u8 = 120;
}

/// `fixPriority` for a packet whose port and flags are known.
pub fn priority_for(
    port: Option<PortNum>,
    request_id: bool,
    want_response: bool,
    want_ack: bool,
) -> u8 {
    match port {
        Some(PortNum::RoutingApp) => priority::ACK,
        Some(PortNum::TextMessageApp | PortNum::AdminApp) => priority::HIGH,
        _ if request_id => priority::RESPONSE,
        _ if want_response || want_ack => priority::RELIABLE,
        _ => priority::DEFAULT,
    }
}

/// One packet in the history (`PacketHistory::PacketRecord`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Record {
    sender: u32,
    id: u32,
    at: Millis,
    /// `next_hop` of the first copy seen.
    next_hop: u8,
    /// Highest `hop_limit` seen on air.
    highest_hop_limit: u8,
    /// Our relay's `hop_limit`, when we sent or relayed it.
    our_tx_hop_limit: Option<u8>,
    /// Relayer bytes heard (0 = empty).
    relayed_by: [u8; RELAYERS],
    /// A copy came straight from its sender (no hop used yet).
    heard_from_sender: bool,
}

impl Record {
    fn relayed(&self, byte: u8) -> bool {
        byte != 0 && self.relayed_by.contains(&byte)
    }
}

/// What the history says about a received copy (`wasSeenRecently`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sighting {
    /// `(from, id)` was already known: a duplicate.
    pub seen: bool,
    /// This copy has a higher hop limit than any copy before.
    pub upgraded: bool,
    /// A packet first sent directed to another node now comes flooded, and
    /// neither we nor that next hop relayed it.
    pub fallback: bool,
    /// The first copy named us as its next hop.
    pub we_were_next_hop: bool,
}

/// C++ `PacketHistory`: duplicate detection plus who relayed what. No time
/// expiry; a full history overwrites its least recently updated record.
#[derive(Clone, Debug)]
pub struct PacketHistory<const N: usize> {
    records: [Record; N],
}

impl<const N: usize> Default for PacketHistory<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> PacketHistory<N> {
    /// An empty history.
    pub const fn new() -> Self {
        Self {
            records: [Record {
                sender: 0,
                id: 0,
                at: Millis::ZERO,
                next_hop: 0,
                highest_hop_limit: 0,
                our_tx_hop_limit: None,
                relayed_by: [0; RELAYERS],
                heard_from_sender: false,
            }; N],
        }
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    fn find(&self, sender: u32, id: u32) -> Option<usize> {
        if sender == 0 || id == 0 {
            return None;
        }
        self.records
            .iter()
            .position(|record| record.sender == sender && record.id == id)
    }

    /// The record's own slot, a free one, or the oldest. Age is measured
    /// from `now` with a wrapping subtraction, so the choice survives the
    /// 49.7-day `u32` clock wrap (review CR-03).
    fn slot_for(&self, sender: u32, id: u32, now: Millis) -> usize {
        self.find(sender, id)
            .or_else(|| self.records.iter().position(|record| record.id == 0))
            .unwrap_or_else(|| {
                let oldest = self
                    .records
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, record)| now.elapsed_since(record.at));
                oldest.map_or(0, |(index, _)| index)
            })
    }

    /// True when `(from, id)` is known.
    pub fn contains(&self, from: u32, id: u32) -> bool {
        self.find(from, id).is_some()
    }

    /// Records a copy and reports what C++ would derive from it. When
    /// `header.relay_node` is our byte the copy is our own transmission.
    pub fn sighting(&mut self, header: &PacketHeader, our_byte: u8, now: Millis) -> Sighting {
        let (sender, id) = (header.from.as_u32(), header.id.as_u32());
        if id == 0 {
            return Sighting::default();
        }
        let hop_limit = header.hop_limit.as_u8();
        let found = self.find(sender, id).map(|index| self.records[index]);
        let mut sighting = Sighting {
            seen: found.is_some(),
            ..Sighting::default()
        };
        if let Some(record) = found {
            sighting.upgraded = record.highest_hop_limit < hop_limit;
            sighting.fallback = record.next_hop != 0
                && record.next_hop != our_byte
                && header.next_hop == 0
                && record.relayed(header.relay_node)
                && !record.relayed(our_byte)
                && !record.relayed(record.next_hop);
            sighting.we_were_next_hop = record.next_hop == our_byte;
        }

        let we_will_relay = header.relay_node == our_byte;
        let mut record = found.unwrap_or(Record {
            sender,
            id,
            next_hop: header.next_hop,
            ..Record::default()
        });
        record.at = now;
        record.highest_hop_limit = record.highest_hop_limit.max(hop_limit);
        record.heard_from_sender |= !we_will_relay && hops_away(header) == Some(0);
        if we_will_relay {
            record.our_tx_hop_limit = Some(hop_limit);
            add_relayer(&mut record.relayed_by, our_byte, true);
        } else if let Some(ours) = record.our_tx_hop_limit {
            // We heard the node that heard us.
            if hop_limit == ours || hop_limit + 1 == ours {
                add_relayer(&mut record.relayed_by, header.relay_node, true);
            } else {
                add_relayer(&mut record.relayed_by, header.relay_node, false);
            }
        } else {
            add_relayer(&mut record.relayed_by, header.relay_node, false);
        }
        let slot = self.slot_for(sender, id, now);
        self.records[slot] = record;
        sighting
    }

    /// A copy of `(from, id)` came straight from its sender (C++
    /// `wasHeardFromSender`).
    pub fn heard_from_sender(&self, from: u32, id: u32) -> bool {
        self.find(from, id)
            .is_some_and(|index| self.records[index].heard_from_sender)
    }

    /// Our queued relay was cancelled: we no longer count as a relayer.
    pub fn forget_relayer(&mut self, from: u32, id: u32, our_byte: u8) {
        if let Some(index) = self.find(from, id) {
            for byte in &mut self.records[index].relayed_by {
                if *byte == our_byte {
                    *byte = 0;
                }
            }
        }
    }

    /// `checkRelayers` for next-hop learning: did `relayer` relay the
    /// original `(from, id)`, did we, and were we its only relayer?
    pub fn relayers(&self, from: u32, id: u32, relayer: u8, our_byte: u8) -> RelayerCheck {
        let Some(index) = self.find(from, id) else {
            return RelayerCheck::default();
        };
        let record = &self.records[index];
        let we = record.relayed(our_byte);
        RelayerCheck {
            we_relayed: we,
            relayer_relayed: record.relayed(relayer),
            we_were_sole_relayer: we
                && record
                    .relayed_by
                    .iter()
                    .all(|&byte| byte == 0 || byte == our_byte),
        }
    }
}

/// Result of [`PacketHistory::relayers`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayerCheck {
    /// We relayed the original.
    pub we_relayed: bool,
    /// The node that relayed the ACK also relayed the original.
    pub relayer_relayed: bool,
    /// Nobody but us relayed the original.
    pub we_were_sole_relayer: bool,
}

/// Adds a relayer byte once; `first` puts it in front.
fn add_relayer(relayed_by: &mut [u8; RELAYERS], byte: u8, first: bool) {
    if byte == 0 || relayed_by.contains(&byte) {
        return;
    }
    if first {
        relayed_by.copy_within(0..RELAYERS - 1, 1);
        relayed_by[0] = byte;
    } else if let Some(free) = relayed_by.iter_mut().find(|slot| **slot == 0) {
        *free = byte;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{HopLimit, HopStart, NodeNum, PacketId};

    const US: u32 = 0x1b2c_3de4;

    fn header(from: u32, id: u32, hop_limit: u8, relay: u8) -> PacketHeader {
        PacketHeader {
            to: NodeNum::BROADCAST,
            from: NodeNum::from_u32(from),
            id: PacketId::from_u32(id),
            hop_limit: HopLimit::new(hop_limit).unwrap(),
            hop_start: HopStart::new(3).unwrap(),
            relay_node: relay,
            ..PacketHeader::default()
        }
    }

    #[test]
    fn client_mute_and_mode_none_never_relay() {
        assert!(!is_rebroadcaster(Role::ClientMute, RebroadcastMode::All));
        assert!(!is_rebroadcaster(Role::Router, RebroadcastMode::None));
        assert!(is_rebroadcaster(Role::Tracker, RebroadcastMode::LocalOnly));
        assert!(is_rebroadcaster(Role::Sensor, RebroadcastMode::All));
    }

    #[test]
    fn relays_only_for_others_with_hops_left_and_a_matching_next_hop() {
        let mut packet = header(0x1234, 7, 2, 0x11);
        assert!(may_relay(&packet, US, true));
        assert!(!may_relay(&packet, US, false));
        packet.next_hop = 0x55;
        assert!(!may_relay(&packet, US, true));
        packet.next_hop = 0xe4;
        assert!(may_relay(&packet, US, true));
        packet.hop_limit = HopLimit::new(0).unwrap();
        assert!(!may_relay(&packet, US, true));
        let mut to_us = header(0x1234, 8, 2, 0x11);
        to_us.to = NodeNum::from_u32(US);
        assert!(!may_relay(&to_us, US, true));
    }

    #[test]
    fn cancel_rules_per_role() {
        let plain = CancelInputs::default();
        assert!(allows_cancel(Role::Client, plain));
        assert!(allows_cancel(Role::Tracker, plain));
        assert!(!allows_cancel(Role::Router, plain));
        assert!(!allows_cancel(Role::RouterLate, plain));
        assert!(allows_cancel(Role::ClientBase, plain));
        let favourite = CancelInputs {
            favourite_party: true,
            ..plain
        };
        assert!(!allows_cancel(Role::ClientBase, favourite));
        let idr = CancelInputs {
            ignore_dupe_relay: true,
            ..plain
        };
        assert!(!allows_cancel(Role::Client, idr));
        let text = CancelInputs {
            base_text: true,
            ..plain
        };
        assert!(!allows_cancel(Role::Client, text));
    }

    #[test]
    fn hop_limit_is_kept_only_by_infrastructure_after_the_first_hop() {
        let favourite = HopKeep {
            favourite_infrastructure: true,
            ..HopKeep::default()
        };
        let second_hop = header(0x1234, 7, 2, 0x11);
        assert!(!decrements_hop_limit(&second_hop, Role::Router, favourite));
        assert!(decrements_hop_limit(&second_hop, Role::Client, favourite));
        assert!(decrements_hop_limit(
            &second_hop,
            Role::Router,
            HopKeep::default()
        ));
        let first_hop = header(0x1234, 7, 3, 0);
        assert!(decrements_hop_limit(&first_hop, Role::Router, favourite));
    }

    #[test]
    fn windows_and_delays_match_cpp() {
        assert_eq!(window(Role::Router, 0, false), Window::Router);
        assert_eq!(window(Role::RouterLate, 0, false), Window::Client);
        assert_eq!(window(Role::ClientBase, 0, false), Window::Client);
        assert_eq!(window(Role::Client, 1, false), Window::Router);
        assert_eq!(window(Role::Router, 2, false), Window::Client);
        // LongFast slot 44 ms.
        assert_eq!(cw_for_snr(-20.0), 3);
        assert_eq!(cw_for_snr(-5.0), 5);
        assert_eq!(cw_for_snr(10.0), 8);
        assert_eq!(cw_for_utilisation(19.9), 3);
        assert_eq!(cw_for_utilisation(20.0), 4);
        assert_eq!(relay_delay_ms(Window::Router, 8, 44, 15), 15 * 44);
        assert_eq!(relay_delay_ms(Window::Router, 8, 44, 16), 0);
        assert_eq!(relay_delay_ms(Window::Client, 8, 44, 0), 704);
        assert_eq!(relay_delay_ms(Window::Client, 8, 44, 255), 704 + 255 * 44);
        assert_eq!(late_window_ms(8, 44), (16 + 256) * 44);
    }

    #[test]
    fn history_finds_dupes_upgrades_and_our_relays() {
        let mut history = PacketHistory::<4>::new();
        let our = node_byte(US);
        let first = header(0x1234, 7, 2, 0x11);
        assert_eq!(
            history.sighting(&first, our, Millis::from_millis(1)),
            Sighting::default()
        );
        // Our relay of it.
        let mut ours = first;
        ours.hop_limit = HopLimit::new(1).unwrap();
        ours.relay_node = our;
        assert!(history.sighting(&ours, our, Millis::from_millis(2)).seen);
        // Another node relays the same copy.
        let other = header(0x1234, 7, 1, 0x22);
        let seen = history.sighting(&other, our, Millis::from_millis(3));
        assert!(seen.seen && !seen.upgraded);
        // A copy with more hops left than any before.
        let better = header(0x1234, 7, 3, 0x33);
        assert!(
            history
                .sighting(&better, our, Millis::from_millis(4))
                .upgraded
        );
        let check = history.relayers(0x1234, 7, 0x22, our);
        assert!(check.we_relayed && check.relayer_relayed && !check.we_were_sole_relayer);
        history.forget_relayer(0x1234, 7, our);
        assert!(!history.relayers(0x1234, 7, 0x22, our).we_relayed);
    }

    #[test]
    fn a_relayed_copy_is_not_heard_from_its_sender() {
        let mut history = PacketHistory::<4>::new();
        let our = node_byte(US);
        // Relayed by a favourite router that kept the hop limit elsewhere:
        // one hop used.
        history.sighting(&header(0x1234, 7, 2, 0x11), our, Millis::from_millis(1));
        assert!(!history.heard_from_sender(0x1234, 7));
        // The direct copy after it counts, and stays noted.
        history.sighting(&header(0x1234, 7, 3, 0x34), our, Millis::from_millis(2));
        history.sighting(&header(0x1234, 7, 1, 0x22), our, Millis::from_millis(3));
        assert!(history.heard_from_sender(0x1234, 7));
        // Our own transmission never does.
        history.sighting(&header(0x1234, 8, 3, our), our, Millis::from_millis(4));
        assert!(!history.heard_from_sender(0x1234, 8));
    }

    #[test]
    fn base_early_uses_the_router_window_unless_timing_says_client() {
        assert_eq!(window(Role::ClientBase, 0, true), Window::Router);
        assert_eq!(window(Role::ClientBase, 2, true), Window::Client);
    }

    #[test]
    fn texts_get_an_extra_repeat_on_a_quiet_mesh_only() {
        assert_eq!(dupes_to_cancel(PortNum::TextMessageApp, false), 2);
        assert_eq!(dupes_to_cancel(PortNum::TextMessageApp, true), 1);
        assert_eq!(dupes_to_cancel(PortNum::PositionApp, false), 1);
        assert!(!mesh_too_busy(10.0, 4.0, 10));
        assert!(mesh_too_busy(10.1, 0.0, 0));
        assert!(mesh_too_busy(0.0, 4.1, 0));
        assert!(mesh_too_busy(0.0, 0.0, 11));
    }

    #[test]
    fn a_full_history_overwrites_the_least_recently_updated_record() {
        let mut history = PacketHistory::<2>::new();
        history.sighting(&header(1, 1, 3, 0), 0xe4, Millis::from_millis(10));
        history.sighting(&header(2, 2, 3, 0), 0xe4, Millis::from_millis(20));
        history.sighting(&header(1, 1, 2, 0x11), 0xe4, Millis::from_millis(30));
        history.sighting(&header(3, 3, 3, 0), 0xe4, Millis::from_millis(40));
        assert!(history.contains(1, 1));
        assert!(!history.contains(2, 2));
        assert!(history.contains(3, 3));
    }

    /// Review CR-03: across the u32 wrap the record stored just before it
    /// is the oldest, not the one stored just after it.
    #[test]
    fn eviction_survives_the_clock_wrap() {
        let mut history = PacketHistory::<2>::new();
        history.sighting(
            &header(1, 1, 3, 0),
            0xe4,
            Millis::from_millis(u32::MAX - 20),
        );
        history.sighting(&header(2, 2, 3, 0), 0xe4, Millis::from_millis(5));
        history.sighting(&header(3, 3, 3, 0), 0xe4, Millis::from_millis(10));
        assert!(!history.contains(1, 1));
        assert!(history.contains(2, 2));
        assert!(history.contains(3, 3));
        history.sighting(&header(4, 4, 3, 0), 0xe4, Millis::from_millis(15));
        assert!(!history.contains(2, 2));
        assert!(history.contains(3, 3) && history.contains(4, 4));
    }

    #[test]
    fn a_flooded_copy_of_a_directed_packet_is_a_fallback() {
        let mut history = PacketHistory::<4>::new();
        let our = node_byte(US);
        let mut directed = header(0x1234, 9, 3, 0x11);
        directed.to = NodeNum::from_u32(0x5678);
        directed.next_hop = 0x22;
        history.sighting(&directed, our, Millis::from_millis(1));
        let mut flooded = directed;
        flooded.next_hop = 0;
        let sighting = history.sighting(&flooded, our, Millis::from_millis(2));
        assert!(sighting.seen && sighting.fallback && !sighting.we_were_next_hop);
    }
}
