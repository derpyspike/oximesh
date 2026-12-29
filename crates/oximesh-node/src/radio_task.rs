// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Radio owner task.
//!
//! One task owns the SX1262 and is the only code allowed to transmit. The
//! phone task and the periodic NodeInfo task send commands over a channel; the
//! radio task either receives a frame, sends a queued command, or relays and
//! acknowledges what it just heard.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embassy_futures::select::{select4, Either4};
use embassy_time::{Duration, Timer};
use oximesh_hybrid::FrameEnvelope;
use oximesh_mesh::frame::{
    decode_frame, decode_frame_pki, encode_frame, encode_frame_pki, replace_header,
};
#[cfg(feature = "module-neighbor-info")]
use oximesh_mesh::payload::encode_neighbor_info;
#[cfg(feature = "module-status-message")]
use oximesh_mesh::payload::encode_status_message;
use oximesh_mesh::payload::{
    add_trace_hop, decode_position, decode_route_discovery, decode_routing, decode_telemetry,
    decode_user, encode_position, encode_route_discovery, encode_routing, encode_telemetry,
    encode_user, is_signable_portnum, nak_data, sign_data, verify_data_signature,
};
use oximesh_mesh::relay;
use oximesh_mesh::{HopLimit, HopStart, NodeNum, PacketHeader, PacketId};
use oximesh_module::{Ingress, ModuleBus, ModuleSink};
use oximesh_persona::{ActionQueue, OxiCorePersona, PersonaAction, PersonaId, PersonaSet};
use oximesh_policy::Protocol;
use oximesh_proto::meshtastic::Config_::DeviceConfig_::RebroadcastMode;
use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;
#[cfg(all(
    feature = "module-neighbor-info",
    not(feature = "module-neighbor-info-rx")
))]
use oximesh_proto::meshtastic::Neighbor;
#[cfg(feature = "module-neighbor-info")]
use oximesh_proto::meshtastic::NeighborInfo;
#[cfg(feature = "module-status-message")]
use oximesh_proto::meshtastic::StatusMessage;
use oximesh_proto::meshtastic::{
    Data, MeshPacket, MeshPacket_, PortNum, Position, PositionLite, Routing_, Telemetry_,
};
use oximesh_radio::{LinkConfig, Radio, RadioError, TxRequest};

use crate::state::{self, RadioCommand, PACKETS_RX, PACKETS_TX, RADIO_COMMANDS};
use crate::{airtime, routing};

macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// How many unacknowledged transmissions we keep in RAM.
const PENDING_SLOTS: usize = 8;
/// Total unicast attempts, including the first transmission (`NUM_RELIABLE_UNICAST_ATTEMPTS`).
const MAX_UNICAST_ATTEMPTS: u8 = 5;
/// Total broadcast attempts (`NUM_RELIABLE_RETX`).
const MAX_BROADCAST_ATTEMPTS: u8 = 3;
/// Total attempts of a directed hop: a designated next hop forwarding, or
/// our own directed packet without want_ack (`NUM_INTERMEDIATE_RETX`).
const MAX_HOP_ATTEMPTS: u8 = 3;
/// Frames waiting for channel access (`MAX_TX_QUEUE`).
const TX_QUEUE_SLOTS: usize = 16;
/// Modules registered in one firmware build.
pub const MODULE_SLOTS: usize = 4;

/// Last broadcast Nexus command handled, for the C++ 5 s command rate limit.
static NEXUS_LAST_BROADCAST_MS: AtomicU32 = AtomicU32::new(0);

/// Last on-demand NeighborInfo reply, throttled like the C++ module.
#[cfg(feature = "module-neighbor-info")]
static NEIGHBOR_INFO_LAST_REPLY_MS: AtomicU32 = AtomicU32::new(0);

/// The frame `handle_received` works on came from MQTT, not LoRa (C++
/// `transport_mechanism`): it cannot cancel relays or stop retries, and its
/// relay uses the local delay.
static RX_FROM_MQTT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn rx_from_mqtt() -> bool {
    RX_FROM_MQTT.load(Ordering::Relaxed)
}

/// Air time of a received frame, at the SF it came in on (C++ `timingSf`:
/// a side detector's frame is timed at its SF).
fn log_rx_frame(info: &oximesh_radio::RxInfo, len: usize) {
    let link = state::link_config();
    let sf = info
        .spreading_factor
        .unwrap_or_else(|| link.spreading_factor().unwrap_or(0));
    let at_sf = crate::tier_radio::at_sf(link, sf);
    airtime::log_rx(airtime::packet_time_ms(len, &at_sf), sf);
}

/// A sync word for the log: the LoRa register value (0 for other modems).
fn sync_value(sync: oximesh_radio::SyncWord) -> u16 {
    match sync {
        oximesh_radio::SyncWord::Lora(value) => value,
        _ => 0,
    }
}

/// SF and detector of the LoRa frame being handled.
static RX_TIER: critical_section::Mutex<core::cell::Cell<(u8, u8)>> =
    critical_section::Mutex::new(core::cell::Cell::new((0, 0)));

/// Notes the SF and detector of a frame off the air, before anything
/// handles it.
fn note_rx_tier(info: &oximesh_radio::RxInfo) {
    let sf = info
        .spreading_factor
        .unwrap_or_else(|| state::link_config().spreading_factor().unwrap_or(0));
    critical_section::with(|cs| RX_TIER.borrow(cs).set((sf, info.detector)));
}

/// `MeshPacket.rx_sf_tier` of the frame being handled (C++ `rxSfTierFor`):
/// its SF, and with TIER on its detector as the tier; 0 when it came from
/// MQTT (C++ sets it only in the LoRa receive path).
pub(crate) fn rx_sf_tier() -> u8 {
    if rx_from_mqtt() {
        return 0;
    }
    let (sf, detector) = critical_section::with(|cs| RX_TIER.borrow(cs).get());
    crate::tier_radio::sf_tier(sf, detector)
}

/// Relay source of the frame being handled.
fn relay_source(snr_q4: i16) -> TxSource {
    if rx_from_mqtt() {
        TxSource::Local
    } else {
        TxSource::Relay {
            snr_q4,
            sf: rx_sf_tier() & 0x0F,
        }
    }
}

/// Last on-demand Position reply, throttled like the C++ module.
static POSITION_LAST_REPLY_MS: AtomicU32 = AtomicU32::new(0);

struct PendingTx {
    /// Original sender: us, or the node whose packet we forward as next hop.
    from: u32,
    to: u32,
    id: u32,
    frame: heapless::Vec<u8, 255>,
    attempts: u8,
    max_attempts: u8,
    implicit: bool,
    next_at: oximesh_time::Millis,
    /// The SF a forwarded packet was heard on (0 for ours): a retry goes out
    /// on the same tier (`TIER SPLIT`).
    heard_sf: u8,
}

/// Where a queued frame came from, which selects the C++ backoff rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxSource {
    /// Our own protocol traffic or a reply: channel-utilisation CW.
    Local,
    /// A relayed packet: SNR-weighted CW, with the router early window.
    /// `sf` is the SF it was heard on (SETROLESF picks the window).
    Relay { snr_q4: i16, sf: u8 },
}

/// A frame on the radio path: up to 511 bytes in `long-frames` builds (IP
/// frames on FLRC), 255 otherwise.
type Frame = heapless::Vec<u8, { oximesh_radio::MAX_FRAME }>;

struct QueuedFrame {
    frame: Frame,
    due: Option<oximesh_time::Millis>,
    source: TxSource,
    /// C++ `MeshPacket.priority` after `fixPriority`; higher goes first.
    priority: u8,
    /// Persona-specific link, or `None` to use the configured link at TX time.
    link: Option<LinkConfig>,
    /// SPLIT/APC power, or `None` for the configured power.
    power_dbm: Option<i8>,
    /// `(from, id)` of a Meshtastic frame, for cancelling.
    key: Option<(u32, u32)>,
    /// `hop_limit` of the queued copy.
    hop_limit: u8,
    /// Our own packet (sorts after relays of equal priority).
    from_us: bool,
    /// Moved into ROUTER_LATE's late window; sorts after every other frame.
    late: bool,
    /// Duplicates heard while queued (extra repeats).
    dupes: u8,
    /// Relayed across tiers (`TIER SPLIT`): only a copy heard on the SF it
    /// goes out on shows that someone else relayed it there.
    tier_split: bool,
    /// An OxiRNode frame (the only kind sent while STANDALONE has the radio).
    rnode: bool,
    /// The last frame of a packet from the RNode host: the host gets its
    /// `READY` once this frame has left the queue.
    rnode_ready: bool,
    /// An IP modem frame: counted in `ip_modem::IN_FLIGHT` until it leaves.
    #[cfg(feature = "ip-modem")]
    ip: bool,
    /// One of our directed packets with `want_ack` built outside the phone
    /// path (a Nexus reply): retried until acknowledged from the moment it
    /// leaves the queue (see [`track_sent`]).
    track_ack: bool,
}

impl QueuedFrame {
    fn new(frame: Frame, source: TxSource, priority: u8) -> Self {
        let header = oximesh_mesh::PacketHeader::decode(&frame).ok();
        Self {
            key: header.map(|h| (h.from.as_u32(), h.id.as_u32())),
            hop_limit: header.map_or(0, |h| h.hop_limit.as_u8()),
            from_us: header.is_none_or(|h| h.from.as_u32() == state::our_num()),
            frame,
            due: None,
            source,
            priority,
            link: None,
            power_dbm: None,
            late: false,
            dupes: 0,
            tier_split: false,
            rnode: false,
            rnode_ready: false,
            #[cfg(feature = "ip-modem")]
            ip: false,
            track_ack: false,
        }
    }

    /// A copy heard at `sf` covers the nodes this frame is for.
    fn covered_at(&self, sf: u8) -> bool {
        !self.tier_split || self.link.and_then(|link| link.spreading_factor()) == Some(sf)
    }

    /// C++ queue order (`MeshPacketQueue.cpp:17-31`): true when `self`
    /// goes before `other`.
    fn before(&self, other: &Self) -> bool {
        if self.late != other.late {
            return !self.late;
        }
        if self.priority != other.priority {
            return self.priority > other.priority;
        }
        !self.from_us && other.from_us
    }
}

struct TxQueue {
    entries: heapless::Vec<QueuedFrame, TX_QUEUE_SLOTS>,
}

impl TxQueue {
    const fn new() -> Self {
        Self {
            entries: heapless::Vec::new(),
        }
    }

    /// Our queued packet `id` gets retries when `header` asks for an ACK
    /// from one node (C++ `ReliableRouter::send` tracks every such packet
    /// we originate, replies included).
    fn track_ack(&mut self, header: &PacketHeader) {
        let us = state::our_num();
        if !header.want_ack || header.to.is_broadcast() || header.to.as_u32() == us {
            return;
        }
        let key = Some((us, header.id.as_u32()));
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            entry.track_ack = true;
        }
    }

    /// Queues one of our own frames (or a relay) with `priority`.
    fn push(&mut self, frame: &[u8], source: TxSource, priority: u8) {
        self.push_after(frame, source, 0, priority);
    }

    /// Queues a frame no earlier than `delay_ms` from now.
    fn push_after(&mut self, frame: &[u8], source: TxSource, delay_ms: u32, priority: u8) {
        let heard_sf = match source {
            TxSource::Relay { sf, .. } => sf,
            TxSource::Local => 0,
        };
        self.push_heard(frame, source, delay_ms, priority, heard_sf);
    }

    /// [`Self::push_after`] for a packet heard at `heard_sf` (0: ours).
    fn push_heard(
        &mut self,
        frame: &[u8],
        source: TxSource,
        delay_ms: u32,
        priority: u8,
        heard_sf: u8,
    ) {
        // `no-meshtastic`: nothing Meshtastic goes on the air.
        if !crate::MESHTASTIC {
            return;
        }
        let Ok(frame) = heapless::Vec::from_slice(frame) else {
            logln!("txq: frame too large");
            return;
        };
        let mut entry = QueuedFrame::new(frame, source, priority);
        entry.due = (delay_ms != 0)
            .then(|| oximesh_time::Millis::from_millis(state::now_ms()).wrapping_add(delay_ms));
        // Nexus SPLIT/APC: this frame's link and power, and an echo copy.
        let mut echo = None;
        if let Ok(header) = oximesh_mesh::PacketHeader::decode(&entry.frame) {
            let tier_sfs = crate::tier_radio::split_targets(
                oximesh_hybrid::multi_sf::protocol::MESHTASTIC,
                heard_sf,
            );
            entry.tier_split = tier_sfs != 0;
            let (main, copy) = crate::split_tx::plan(&header, &state::link_config(), tier_sfs);
            if let Some(main) = main {
                entry.link = Some(main.link);
                entry.power_dbm = Some(main.power_dbm);
            }
            echo = copy.map(|copy| {
                let mut echoed = QueuedFrame::new(entry.frame.clone(), source, priority);
                echoed.due = entry.due;
                echoed.link = Some(copy.link);
                echoed.power_dbm = Some(copy.power_dbm);
                echoed.tier_split = tier_sfs != 0;
                echoed
            });
        }
        // Like C++ `send`, our own frames go into the packet history, so
        // their echoes count as duplicates.
        if let (Some((from, _)), Ok(header)) =
            (entry.key, oximesh_mesh::PacketHeader::decode(&entry.frame))
        {
            if from == state::our_num() {
                state::history_sighting(&header);
                crate::mqtt::uplink_own(&entry.frame);
            }
        }
        self.insert(entry);
        if let Some(echoed) = echo {
            self.insert(echoed);
        }
    }

    /// An OxiRNode frame, at the host's power in STANDALONE. `ready`: the
    /// last frame of a host packet. Returns whether it was queued.
    fn push_rnode(
        &mut self,
        frame: &[u8],
        link: LinkConfig,
        power_dbm: Option<i8>,
        ready: bool,
    ) -> bool {
        let Ok(frame) = heapless::Vec::from_slice(frame) else {
            return false;
        };
        let mut entry = QueuedFrame::new(frame, TxSource::Local, relay::priority::DEFAULT);
        entry.key = None;
        entry.from_us = true;
        entry.link = Some(link);
        entry.power_dbm = power_dbm;
        entry.rnode = true;
        entry.rnode_ready = ready;
        self.insert(entry)
    }

    /// Queues an IP modem frame on `link`, like any frame of ours but not
    /// Meshtastic (no key, no SPLIT copy, no history).
    #[cfg(feature = "ip-modem")]
    fn push_ip(&mut self, frame: &[u8], link: LinkConfig) -> bool {
        // Over 255 bytes only FLRC carries it (an LR2021's long frame).
        if frame.len() > 255 && !matches!(link.modulation, oximesh_radio::Modulation::Flrc(_)) {
            return false;
        }
        let Ok(frame) = heapless::Vec::from_slice(frame) else {
            return false;
        };
        let mut entry = QueuedFrame::new(frame, TxSource::Local, relay::priority::DEFAULT);
        entry.key = None;
        entry.from_us = true;
        entry.link = Some(link);
        entry.ip = true;
        self.insert(entry)
    }

    /// IP modem frames still queued.
    #[cfg(feature = "ip-modem")]
    fn ip_waiting(&self) -> usize {
        self.entries.iter().filter(|queued| queued.ip).count()
    }

    /// Host packets whose last frame is still queued.
    fn rnode_waiting(&self) -> usize {
        self.entries
            .iter()
            .filter(|queued| queued.rnode_ready)
            .count()
    }

    /// Queues one of our Meshtastic frames on its own link and power (a
    /// MeshBeacon copy for another preset): no SPLIT copy; into the
    /// history and MQTT like any frame of ours.
    fn push_on(&mut self, frame: &[u8], priority: u8, link: LinkConfig, power_dbm: i8) {
        if !crate::MESHTASTIC {
            return;
        }
        let Ok(frame) = heapless::Vec::from_slice(frame) else {
            logln!("txq: frame too large");
            return;
        };
        let mut entry = QueuedFrame::new(frame, TxSource::Local, priority);
        entry.link = Some(link);
        entry.power_dbm = Some(power_dbm);
        if let Ok(header) = oximesh_mesh::PacketHeader::decode(&entry.frame) {
            state::history_sighting(&header);
            crate::mqtt::uplink_own(&entry.frame);
        }
        self.insert(entry);
    }

    /// Queues a persona frame with its own link configuration.
    fn push_persona(&mut self, frame: &[u8], link: LinkConfig) {
        let Ok(frame) = heapless::Vec::from_slice(frame) else {
            logln!("txq: persona frame too large");
            return;
        };
        let mut entry = QueuedFrame::new(frame, TxSource::Local, relay::priority::DEFAULT);
        entry.key = None;
        entry.from_us = true;
        entry.link = Some(link);
        self.insert(entry);
    }

    /// Queues `entry` in C++ order; false when it was dropped.
    fn insert(&mut self, entry: QueuedFrame) -> bool {
        if self.entries.is_full() {
            // C++ evicts the most overdue late frame (another node already
            // relayed it), else a late one of lower priority, else the last
            // other one of lower priority, else drops the new frame.
            let now = oximesh_time::Millis::from_millis(state::now_ms());
            let overdue = |queued: &QueuedFrame| {
                queued
                    .due
                    .filter(|due| queued.late && now.deadline_passed(*due))
                    .map(|due| now.elapsed_since(due))
            };
            let victim = self
                .entries
                .iter()
                .enumerate()
                .filter_map(|(index, queued)| Some((overdue(queued)?, index)))
                .max()
                .filter(|&(elapsed, _)| {
                    !entry.late || overdue(&entry).is_some_and(|ours| elapsed > ours)
                })
                .map(|(_, index)| index)
                .or_else(|| {
                    let lower = |late: bool| {
                        self.entries.iter().rposition(|queued| {
                            queued.late == late && queued.priority < entry.priority
                        })
                    };
                    lower(true).or_else(|| lower(false))
                });
            match victim {
                Some(index) => {
                    self.entries.remove(index);
                }
                None => {
                    state::PACKETS_TX_DROP.fetch_add(1, Ordering::Relaxed);
                    crate::mc_companion::note_error(crate::mc_companion::ERR_EVENT_FULL);
                    logln!("txq: full, dropping frame");
                    return false;
                }
            }
        }
        let index = self
            .entries
            .iter()
            .position(|queued| entry.before(queued))
            .unwrap_or(self.entries.len());
        self.entries.insert(index, entry).is_ok()
    }

    fn position(&self, from: u32, id: u32) -> Option<usize> {
        self.entries
            .iter()
            .position(|queued| queued.key == Some((from, id)))
    }

    fn contains(&self, from: u32, id: u32) -> bool {
        self.position(from, id).is_some()
    }

    /// The queued relay of `(from, id)` that a copy heard at `sf` covers.
    fn covered(&self, from: u32, id: u32, sf: u8) -> Option<usize> {
        self.entries
            .iter()
            .position(|queued| queued.key == Some((from, id)) && queued.covered_at(sf))
    }

    /// A duplicate heard at `sf` of a queued relay: drops the relay once
    /// `enough` were heard. True when it was dropped.
    fn note_dupe(&mut self, from: u32, id: u32, sf: u8, enough: u8) -> bool {
        let Some(index) = self.covered(from, id, sf) else {
            return false;
        };
        let entry = &mut self.entries[index];
        entry.dupes = entry.dupes.saturating_add(1);
        let drop = entry.dupes >= enough;
        if drop {
            self.entries.remove(index);
        }
        drop
    }

    /// `cancelSending`: drops every queued copy of `(from, id)`.
    fn cancel(&mut self, from: u32, id: u32) -> bool {
        // No packet has that many hops left.
        self.cancel_lower_hop(from, id, u8::MAX)
    }

    /// `removePendingTXPacket(hop_limit_lt)`: drops a queued copy with fewer
    /// hops left than `hop_limit`.
    fn cancel_lower_hop(&mut self, from: u32, id: u32, hop_limit: u8) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|queued| queued.key != Some((from, id)) || queued.hop_limit >= hop_limit);
        self.entries.len() != before
    }

    /// `clampToLateRebroadcastWindow`: a queued copy not yet late waits
    /// for the late window instead.
    fn move_to_late_window(
        &mut self,
        from: u32,
        id: u32,
        sf: u8,
        delay_ms: impl FnOnce(TxSource) -> u32,
    ) {
        let Some(index) = self.covered(from, id, sf) else {
            return;
        };
        if self.entries[index].late {
            return;
        }
        let mut entry = self.entries.remove(index);
        let now = oximesh_time::Millis::from_millis(state::now_ms());
        let delay = delay_ms(entry.source);
        entry.due = Some(now.wrapping_add(delay));
        entry.late = true;
        logln!(
            "relay: id=0x{:08X} heard a relay, late window {}ms",
            id,
            delay
        );
        self.insert(entry);
    }

    fn front(&self) -> Option<&QueuedFrame> {
        self.entries.first()
    }

    fn front_mut(&mut self) -> Option<&mut QueuedFrame> {
        self.entries.first_mut()
    }

    fn pop_front(&mut self) -> Option<QueuedFrame> {
        (!self.entries.is_empty()).then(|| self.entries.remove(0))
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// C++-style preamble/CAD hold.
///
/// A CAD hit can be a frame whose header we cannot read yet. Hold the TX path
/// for one worst-case frame so we do not key up over it. Once the header grace
/// has passed, let the next CAD settle a bare preamble/noise case. With the
/// header read it is a real frame: hold until it ends (a CAD would cut it off).
struct PreambleHold {
    start: Option<oximesh_time::Millis>,
    header_seen: bool,
}

impl PreambleHold {
    const fn new() -> Self {
        Self {
            start: None,
            header_seen: false,
        }
    }

    fn active(&mut self, now: oximesh_time::Millis, link: &oximesh_radio::LinkConfig) -> bool {
        let Some(start) = self.start else {
            return false;
        };
        if now.has_elapsed(start, airtime::max_rx_frame_ms(link)) {
            self.start = None;
            false
        } else {
            true
        }
    }

    fn hold(&mut self, now: oximesh_time::Millis, link: &oximesh_radio::LinkConfig) {
        if !self.active(now, link) {
            self.start = Some(now);
            self.header_seen = false;
        }
    }

    /// The frame's header was read: it ends within one worst-case frame.
    fn header(&mut self, now: oximesh_time::Millis) {
        self.start = Some(now);
        self.header_seen = true;
    }

    fn clear(&mut self) {
        self.start = None;
    }

    fn peekable(&mut self, now: oximesh_time::Millis, link: &oximesh_radio::LinkConfig) -> bool {
        let Some(start) = self.start else {
            return false;
        };
        self.active(now, link)
            && !self.header_seen
            && now.has_elapsed(start, airtime::preamble_header_grace_ms(link))
    }

    fn delay_to_peekable_ms(
        &self,
        now: oximesh_time::Millis,
        link: &oximesh_radio::LinkConfig,
    ) -> u32 {
        self.start
            .map(|start| {
                airtime::preamble_header_grace_ms(link).saturating_sub(now.elapsed_since(start))
            })
            .unwrap_or(0)
    }
}

/// C++ `getRetransmissionMsec`: airtime + CW slots + processing time.
fn retry_interval_ms(frame_len: usize) -> u32 {
    let link = state::link_config();
    let airtime = airtime::packet_time_ms(frame_len, &link);
    let cw = relay::cw_for_utilisation(airtime::channel_utilization_percent());
    let slots = (1u32 << cw) + 2 * u32::from(relay::CW_MAX) + (1u32 << 5);
    let processing = if crate::alt_modem::is_alt(&link) {
        crate::alt_modem::PROCESSING_TIME_MS
    } else {
        airtime::PROCESSING_TIME_MSEC
    };
    2 * airtime + slots * airtime::slot_time_ms(&link) + processing
}

/// How long the FSK or FLRC receiver listens before each of our sends: two frames
/// of the largest size; before an IP frame one frame of its own size (Jenny,
/// 2026-12-20), so a burst of IP frames leaves the channel to others less.
fn alt_listen_ms(front: Option<&QueuedFrame>, link: &LinkConfig) -> u32 {
    match front.filter(|front| is_ip(front)) {
        Some(front) => crate::alt_modem::packet_time_ms(front.frame.len(), link),
        None => 2 * crate::alt_modem::packet_time_ms(crate::alt_modem::max_packet(link), link),
    }
}

/// An IP modem frame.
fn is_ip(_queued: &QueuedFrame) -> bool {
    #[cfg(feature = "ip-modem")]
    return _queued.ip;
    #[cfg(not(feature = "ip-modem"))]
    false
}

/// C++ `getTxDelayMsec` / `getTxDelayMsecWeighted`.
fn channel_access_delay_ms(source: TxSource, key: Option<(u32, u32)>) -> u32 {
    match source {
        TxSource::Local => crate::routing::local_delay_ms(),
        TxSource::Relay { snr_q4, sf } => crate::routing::relay_delay_ms(snr_q4, sf, key),
    }
}

/// Gives the queue front its C++ contention-window deadline.
fn arm_front_due(queue: &mut TxQueue, now: oximesh_time::Millis) {
    if let Some(front) = queue.front_mut() {
        if front.due.is_none() {
            // IP frames on FLRC go out without the contention window and
            // C++'s 10 ms gap (Jenny, 2026-12-20): the listen before each
            // send still lets others in.
            let delay = if is_ip(front) && crate::alt_modem::active() {
                0
            } else {
                channel_access_delay_ms(front.source, front.key)
            };
            front.due = Some(now.wrapping_add(delay));
            logln!("tx: backoff {}ms", delay);
        }
    }
}

/// Uptime after which a freshly updated firmware counts as working.
const BOOT_CONFIRM_MS: u32 = 60_000;

/// Milliseconds until the next radio-loop wake-up, capped at the retry tick.
fn next_wake_ms(queue: &TxQueue, now: oximesh_time::Millis) -> u64 {
    let Some(due) = queue.front().and_then(|front| front.due) else {
        return 500;
    };
    if now.deadline_passed(due) {
        return 1;
    }
    u64::from(due.elapsed_since(now)).min(500)
}

/// A request we refused with a NAK: a retransmission of it gets the same
/// NAK, not an ACK (C++ `rememberRefusal`).
struct Refusal {
    from: u32,
    id: u32,
    at: oximesh_time::Millis,
    error: Routing_::Error,
}

/// How many refusals are kept, and for how long.
const REFUSALS: usize = 8;
const REFUSAL_TTL_MS: u32 = 5 * 60 * 1000;

struct PendingAcks {
    entries: [Option<PendingTx>; PENDING_SLOTS],
    refusals: heapless::Vec<Refusal, REFUSALS>,
}

impl PendingAcks {
    const fn new() -> Self {
        Self {
            entries: [const { None }; PENDING_SLOTS],
            refusals: heapless::Vec::new(),
        }
    }

    /// Notes the outcome of request `(from, id)`: refused with `error`, or
    /// accepted (`None`), which forgets an older refusal.
    fn note_outcome(&mut self, from: u32, id: u32, error: Option<Routing_::Error>) {
        self.refusals
            .retain(|refusal| (refusal.from, refusal.id) != (from, id));
        let Some(error) = error else {
            return;
        };
        if self.refusals.is_full() {
            self.refusals.remove(0);
        }
        let at = oximesh_time::Millis::from_millis(state::now_ms());
        let _ = self.refusals.push(Refusal {
            from,
            id,
            at,
            error,
        });
    }

    /// What a repeated request `(from, id)` is answered with.
    fn outcome(&self, from: u32, id: u32) -> Routing_::Error {
        let now = oximesh_time::Millis::from_millis(state::now_ms());
        self.refusals
            .iter()
            .find(|refusal| {
                (refusal.from, refusal.id) == (from, id)
                    && now.elapsed_since(refusal.at) < REFUSAL_TTL_MS
            })
            .map_or(Routing_::Error::None, |refusal| refusal.error)
    }

    /// Tracks our own packet for retransmission until it is acknowledged.
    fn add(&mut self, to: u32, id: u32, frame: &[u8], implicit: bool) {
        let attempts = if implicit {
            MAX_BROADCAST_ATTEMPTS
        } else {
            MAX_UNICAST_ATTEMPTS
        };
        self.track(state::our_num(), to, id, frame, attempts, implicit, 0);
    }

    /// Tracks a directed hop (`startRetransmission(NUM_INTERMEDIATE_RETX)`).
    /// `heard_sf`: the SF it was heard on, 0 for our own.
    fn add_hop(&mut self, from: u32, to: u32, id: u32, frame: &[u8], heard_sf: u8) {
        self.track(from, to, id, frame, MAX_HOP_ATTEMPTS, false, heard_sf);
    }

    #[allow(clippy::too_many_arguments)]
    fn track(
        &mut self,
        from: u32,
        to: u32,
        id: u32,
        frame: &[u8],
        max: u8,
        implicit: bool,
        heard_sf: u8,
    ) {
        let now = oximesh_time::Millis::from_millis(state::now_ms());
        let entry = PendingTx {
            from,
            to,
            id,
            frame: heapless::Vec::from_slice(frame).expect("frame fits"),
            attempts: 1,
            max_attempts: max,
            implicit,
            next_at: now.wrapping_add(retry_interval_ms(frame.len())),
            heard_sf,
        };
        self.stop(from, id);
        if let Some(slot) = self.entries.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(entry);
            return;
        }
        self.entries[0] = Some(entry);
    }

    /// `stopRetransmission(from, id)`: any copy heard on air, or an ACK.
    fn stop(&mut self, from: u32, id: u32) {
        for slot in &mut self.entries {
            if slot
                .as_ref()
                .is_some_and(|entry| entry.from == from && entry.id == id)
            {
                *slot = None;
            }
        }
    }

    fn contains(&self, to: u32, id: u32) -> bool {
        self.entries
            .iter()
            .flatten()
            .any(|entry| entry.to == to && entry.id == id)
    }

    fn ack(&mut self, from: u32, id: u32) {
        for slot in &mut self.entries {
            if slot
                .as_ref()
                .is_some_and(|entry| entry.to == from && entry.id == id)
            {
                *slot = None;
                logln!("radio: ack 0x{:08X} id=0x{:08X}", from, id);
                return;
            }
        }
    }

    /// Cancels a broadcast retry after another node rebroadcasts our frame.
    fn nak(&mut self, from: u32, id: u32) {
        for slot in &mut self.entries {
            if slot
                .as_ref()
                .is_some_and(|entry| entry.to == from && entry.id == id)
            {
                *slot = None;
                logln!("radio: nak 0x{:08X} id=0x{:08X}", from, id);
                return;
            }
        }
    }

    /// Clears our retry once another node relays our frame (`implicit ACK`)
    /// and returns the cleared entry, so the caller can tell the phone.
    fn implicit_ack(&mut self, id: u32) -> Option<PendingTx> {
        let us = state::our_num();
        for slot in &mut self.entries {
            if slot
                .as_ref()
                .is_some_and(|entry| entry.from == us && entry.id == id)
            {
                logln!("radio: implicit ack id=0x{:08X}", id);
                return slot.take();
            }
        }
        None
    }
}

/// Extra time allowed on top of a transmission's airtime before the chip
/// counts as stuck (the driver bounds its own interrupt waits with it).
const RADIO_STUCK_SLACK_MS: u32 = 2_000;

/// Radio operations that found the chip stuck since boot.
pub static RADIO_STUCK_RESETS: AtomicU32 = AtomicU32::new(0);
/// Hardware re-inits of the chip since boot.
pub static RADIO_REINITS: AtomicU32 = AtomicU32::new(0);

/// Receive interrupts within one second without a frame before the chip
/// counts as stuck (a frame takes 2-3: preamble, header, done).
const MAX_IDLE_WAKES: u32 = 64;

/// The radio loop's tick (staged settings, modules, our sends) runs at
/// least this often, however busy the interrupt line is: the longest
/// `wait` the loop otherwise sleeps.
const TICK_MAX_MS: u32 = 500;

/// A receiver that would not arm is tried again after this long.
const RX_RETRY_MS: u32 = 1_000;

/// C++ `maybeRecoverChipStateLoss`: one re-init per 30 s window...
const RECOVERY_THROTTLE_MS: u32 = 30_000;
/// ...and a reboot after this many re-inits that never got RX armed again
/// (C++ `MAX_CHIP_RECOVERY_FAILURES`)...
const MAX_RECOVERY_FAILURES: u32 = 5;
/// ...in C++ `DEFAULT_REBOOT_SECONDS`.
const RECOVERY_REBOOT_SECONDS: i32 = 7;

static LAST_RECOVERY_MS: AtomicU32 = AtomicU32::new(0);
static RECOVERY_FAILURES: AtomicU32 = AtomicU32::new(0);
static RECOVERY_REBOOT: AtomicBool = AtomicBool::new(false);

/// True for the errors that mean the chip stopped answering.
fn chip_lost(error: RadioError) -> bool {
    matches!(error, RadioError::Stuck | RadioError::Bus)
}

/// The look before a send: LoRa CAD, which hands over to RX when it finds a
/// frame; on FSK and FLRC, which have no CAD, the instant RSSI against C++'s busy
/// threshold, read while still receiving (standby would read the floor).
/// A busy one is `Err(Timeout)`, as a CAD whose frame never came.
async fn channel_check<R>(
    radio: &mut R,
    frame: &mut [u8],
    window_ms: u32,
) -> Result<Option<oximesh_radio::RxInfo>, RadioError>
where
    R: Radio<Error = RadioError>,
{
    let link = state::link_config();
    let setting = crate::alt_modem::setting().filter(|_| crate::alt_modem::is_alt(&link));
    let Some(setting) = setting else {
        return radio.receive_after_cad(frame, window_ms).await;
    };
    if !radio.receiving() {
        radio.set_link(&link).await?;
        radio.start_receive().await?;
    }
    let rssi = radio.instant_rssi().await?.unwrap_or(i16::MIN);
    if crate::alt_modem::busy(
        &setting,
        link.frequency_hz,
        i32::from(rssi),
        crate::radio_stats::noise_floor(),
    ) {
        logln!("tx: channel busy ({rssi} dBm)");
        return Err(RadioError::Timeout);
    }
    Ok(None)
}

/// Transmits, the driver waiting at most the frame's airtime plus slack.
async fn transmit_bounded<R>(
    radio: &mut R,
    frame: &[u8],
    request: &TxRequest,
    airtime_ms: u32,
    link: &LinkConfig,
) -> Result<(), RadioError>
where
    R: Radio<Error = RadioError>,
{
    crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioTx);
    let start_ms = state::now_ms();
    crate::status_led::transmitting(true);
    let sent = radio
        .transmit(frame, request, airtime_ms + RADIO_STUCK_SLACK_MS)
        .await;
    crate::status_led::transmitting(false);
    crate::radio_stats::transmitted(start_ms, state::now_ms());
    if let Err(error) = sent {
        if chip_lost(error) {
            recover_radio(radio, link, "TX", error).await;
            return sent;
        }
    }
    // The driver keeps the last TX link for receiving: after a frame on
    // another link (persona, SPLIT), listen on ours again.
    if request.link != *link {
        if let Err(error) = radio.set_link(link).await {
            logln!("radio: restoring the link after TX failed: {error:?}");
        }
    }
    sent
}

/// C++ `maybeRecoverChipStateLoss`: a chip that stopped answering gets a
/// hardware reset and a full re-init, at most once per 30 s; after 5 that
/// never got the receiver armed again, the node reboots.
async fn recover_radio<R>(radio: &mut R, link: &LinkConfig, stage: &str, error: RadioError)
where
    R: Radio<Error = RadioError>,
{
    crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioRecover);
    let count = RADIO_STUCK_RESETS.fetch_add(1, Ordering::Relaxed) + 1;
    let (what, detail) = oximesh_radio::health::last_driver_error().unwrap_or(("-", 0));
    logln!(
        "radio: {stage} {error:?} (#{count}; driver: {what} 0x{detail:X}; BUSY timeouts {})",
        oximesh_radio::health::busy_timeouts()
    );
    let now = state::now_ms().max(1);
    let last = LAST_RECOVERY_MS.load(Ordering::Relaxed);
    if last != 0 && now.wrapping_sub(last) < RECOVERY_THROTTLE_MS {
        logln!(
            "radio: re-init suppressed, {}s since the last",
            now.wrapping_sub(last) / 1000
        );
        return;
    }
    let failures = RECOVERY_FAILURES.fetch_add(1, Ordering::Relaxed);
    if failures >= MAX_RECOVERY_FAILURES && !RECOVERY_REBOOT.swap(true, Ordering::Relaxed) {
        logln!("radio: still deaf after {failures} re-inits, rebooting");
        crate::faults::report(
            crate::faults::Subsystem::Radio,
            crate::faults::Health::Failed,
            format_args!("deaf after {failures} re-inits; rebooting"),
        );
        state::request_reset(RECOVERY_REBOOT_SECONDS);
    }
    LAST_RECOVERY_MS.store(now, Ordering::Relaxed);
    let reinits = RADIO_REINITS.fetch_add(1, Ordering::Relaxed) + 1;
    if !crate::radio_stats::deaf() {
        crate::faults::report(
            crate::faults::Subsystem::Radio,
            crate::faults::Health::Degraded,
            format_args!("{stage} {error:?}; re-init #{reinits}"),
        );
    }
    logln!("radio: chip state lost, hardware reset and re-init #{reinits}");
    let result = match radio.recover().await {
        Ok(()) => radio.set_link(link).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => logln!("radio: re-init done, re-arming the receiver"),
        Err(error) => logln!("radio: re-init failed: {error:?}"),
    }
}

/// How often the radio loop logs its health line.
const RADIO_HEALTH_LOG_MS: u32 = 60_000;

/// One line of radio health for the USB log: traffic, and every sign of a
/// chip or transport in trouble.
/// Preamble or header interrupts that did not (yet) end in a frame: the
/// chip heard something. With `rx` at 0 this tells a deaf receiver from a
/// sync word or decode problem.
static RX_WAKES: AtomicU32 = AtomicU32::new(0);

/// Frames waiting in the TX queue (relays, ACKs, our own), as of the last
/// radio loop turn. Light sleep waits for it to drain: a queued frame's
/// delay is a timer, and a sleeping CPU fires timers late.
static TX_QUEUED: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// True while frames wait to be sent.
pub fn tx_queued() -> bool {
    TX_QUEUED.load(Ordering::Relaxed) != 0
}

fn log_radio_health(receiving: bool) {
    logln!(
        "radio: health rx={} bad={} wakes={} tx={} armed={} stuck={} reinit={} busyTO={}",
        state::PACKETS_RX.load(Ordering::Relaxed),
        state::PACKETS_RX_BAD.load(Ordering::Relaxed),
        RX_WAKES.load(Ordering::Relaxed),
        state::PACKETS_TX.load(Ordering::Relaxed),
        receiving,
        RADIO_STUCK_RESETS.load(Ordering::Relaxed),
        RADIO_REINITS.load(Ordering::Relaxed),
        oximesh_radio::health::busy_timeouts(),
    );
}

/// Arms the continuous receive. Once it arms, the recovery ladder starts
/// over (C++ clears it only when RX really armed).
async fn arm_receiver<R>(radio: &mut R, link: &LinkConfig) -> bool
where
    R: Radio<Error = RadioError>,
{
    crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioArm);
    match radio.start_receive().await {
        Ok(()) => {
            if RECOVERY_FAILURES.swap(0, Ordering::Relaxed) > 0 {
                // A deaf chip arms too; `radio_stats` clears that one.
                if !crate::radio_stats::deaf() {
                    logln!("radio: receiving again");
                    crate::faults::clear(crate::faults::Subsystem::Radio);
                }
            }
            true
        }
        Err(error) => {
            crate::mc_companion::note_error(crate::mc_companion::ERR_EVENT_STARTRX_TIMEOUT);
            if error == RadioError::InvalidConfiguration {
                // The driver refused the settings and the chip is fine: no
                // reset or reboot helps, other settings do. Tried again
                // every second, so said once.
                if RECOVERY_FAILURES.fetch_max(1, Ordering::Relaxed) == 0 {
                    crate::faults::report(
                        crate::faults::Subsystem::Radio,
                        crate::faults::Health::Degraded,
                        format_args!("cannot run these LoRa settings; change them"),
                    );
                }
                return false;
            }
            logln!("radio: RX arm failed: {error:?}");
            recover_radio(radio, link, "RX arm", error).await;
            false
        }
    }
}

/// C++ `NOISE`: 100 instant-RSSI readings 10 ms apart while the receiver
/// idles (15 s or 300 bad readings at most).
async fn run_noise_job<R>(radio: &mut R, job: crate::nexus::scan::NoiseJob)
where
    R: Radio<Error = RadioError>,
{
    let link = crate::tier_radio::rx_link(state::link_config());
    if !radio.receiving() {
        // NOISE samples the listening receiver (a fresh re-arm reads -128
        // for its first milliseconds, hence the settle).
        if let Err(error) = radio.start_receive().await {
            logln!("radio: NOISE could not listen: {error:?}");
        }
        Timer::after(Duration::from_millis(50)).await;
    }
    let started = state::now_ms();
    let mut samples: heapless::Vec<i16, 100> = heapless::Vec::new();
    let mut retries = 0u32;
    while !samples.is_full() && retries <= 300 && state::now_ms().wrapping_sub(started) <= 15_000 {
        match radio.instant_rssi().await {
            Ok(Some(rssi)) if rssi < -5 && rssi > -160 => {
                let _ = samples.push(rssi);
            }
            _ => retries += 1,
        }
        Timer::after(Duration::from_millis(10)).await;
    }
    let mhz = link.frequency_hz as f32 / 1_000_000.0;
    let khz = link.bandwidth_hz().unwrap_or(0) / 1000;
    let result = samples.is_full().then_some(samples.as_slice());
    crate::nexus::scan::finish_noise(job, result, retries, mhz, khz);
}

/// Counts a transmitted frame for `STATS`.
fn count_tx(queued: &QueuedFrame) {
    PACKETS_TX.fetch_add(1, Ordering::Relaxed);
    if matches!(queued.source, TxSource::Relay { .. }) {
        state::PACKETS_TX_RELAY.fetch_add(1, Ordering::Relaxed);
    }
}

fn queue_phone_nak(entry: &PendingTx) {
    state::queue_phone_packet(phone_routing(entry, Routing_::Error::MaxRetransmit, 0));
    logln!("radio: NAK queued for id=0x{:08X}", entry.id);
}

/// Tells the phone that our broadcast was relayed (C++
/// `perhapsGenerateImplicitAckForOwnOverheard`): a Routing ACK with
/// `request_id` = our packet, carrying the relaying node's low byte and how
/// we heard that copy (C++ `MeshModule::allocAckNak` with `relaySource`).
fn queue_phone_implicit_ack(entry: &PendingTx, relay_node: u8, rssi_dbm: i16, snr_q4: i16) {
    let mut packet = phone_routing(entry, Routing_::Error::None, relay_node);
    rx_meta(snr_q4, rssi_dbm).apply(&mut packet);
    packet.set_transport_mechanism(if rx_from_mqtt() {
        MeshPacket_::TransportMechanism::TransportMqtt
    } else {
        MeshPacket_::TransportMechanism::TransportLora
    });
    state::queue_phone_packet(packet);
    logln!(
        "radio: ACK queued for id=0x{:08X} (relay 0x{:02X})",
        entry.id,
        relay_node
    );
}

/// A Routing ACK/NAK for one of our own packets to the phone, as C++
/// `sendAckNak(reason, getFrom(p), p->id, p->channel)` does for packets from
/// us: from and to are our node, on the original packet's channel.
fn phone_routing(entry: &PendingTx, reason: Routing_::Error, relay_node: u8) -> MeshPacket {
    let channel = PacketHeader::decode(&entry.frame)
        .ok()
        .and_then(|header| state::channel_index_for_hash(header.channel))
        .unwrap_or(0) as u8;
    MeshPacket {
        r#from: state::our_num(),
        to: state::our_num(),
        channel,
        r#id: state::next_packet_id(),
        r#hop_limit: 0,
        r#hop_start: 0,
        r#want_ack: false,
        r#relay_node,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(nak_data(
            entry.id, reason,
        ))),
        ..MeshPacket::default()
    }
}

/// A frame left the queue for the radio: one marked by
/// [`TxQueue::track_ack`] is retried from now on until acknowledged.
fn track_sent(queued: &QueuedFrame, pending: &mut PendingAcks) {
    if !queued.track_ack {
        return;
    }
    if let Ok(header) = oximesh_mesh::PacketHeader::decode(&queued.frame) {
        pending.add(header.to.as_u32(), header.id.as_u32(), &queued.frame, false);
    }
}

fn service_retries(queue: &mut TxQueue, pending: &mut PendingAcks) {
    // `no-meshtastic`: nothing Meshtastic to do.
    if !crate::MESHTASTIC {
        return;
    }
    let now = oximesh_time::Millis::from_millis(state::now_ms());
    let us = state::our_num();
    for slot in &mut pending.entries {
        let Some(entry) = slot else { continue };
        if !now.deadline_passed(entry.next_at) {
            continue;
        }
        if entry.attempts >= entry.max_attempts {
            logln!(
                "radio: no ack from 0x{:08X} id=0x{:08X}, giving up",
                entry.to,
                entry.id
            );
            // C++ NAKs every packet from us that runs out of retries;
            // a forwarded hop is dropped silently.
            if entry.from == us {
                queue_phone_nak(entry);
            }
            *slot = None;
            continue;
        }
        entry.attempts += 1;
        entry.next_at = now.wrapping_add(retry_interval_ms(entry.frame.len()));
        if !entry.implicit {
            // `doRetransmissions`: the last try of a directed packet floods
            // and forgets the route; earlier tries pick the next hop again.
            let next_hop = if entry.attempts == entry.max_attempts {
                state::drop_next_hop(entry.to);
                0
            } else {
                state::next_hop_for(entry.to).unwrap_or(0)
            };
            retarget(&mut entry.frame, next_hop);
        }
        queue.push_heard(
            &entry.frame,
            TxSource::Local,
            0,
            relay::priority::RELIABLE,
            entry.heard_sf,
        );
        logln!(
            "radio: retry {}/{} to 0x{:08X} id=0x{:08X}",
            entry.attempts,
            entry.max_attempts,
            entry.to,
            entry.id
        );
    }
}

/// Rewrites the `next_hop` byte of a queued frame (header byte 14).
fn retarget(frame: &mut [u8], next_hop: u8) {
    if let Ok(mut header) = PacketHeader::decode(frame) {
        header.next_hop = next_hop;
        let _ = header.encode(&mut frame[..oximesh_mesh::packet::HEADER_LEN]);
    }
}

/// Runs the radio forever with the modules every board has: the external
/// notification on its configured GPIO pins (ESP32-S3; nRF52 boards
/// register their own outputs and call [`run_with_modules`]).
pub async fn run<R>(radio: R) -> !
where
    R: Radio<Error = RadioError>,
{
    let mut modules = ModuleBus::<MODULE_SLOTS>::new();
    #[cfg(feature = "module-external-notification")]
    if let Some(module) = crate::notification_pins::module() {
        static NOTIFICATION: static_cell::StaticCell<oximesh_module::ExternalNotification> =
            static_cell::StaticCell::new();
        modules.register(NOTIFICATION.init(module));
    }
    run_with_modules(radio, &mut modules).await
}

/// Runs the radio forever with a pre-registered ingress module bus.
pub async fn run_with_modules<R>(mut radio: R, modules: &mut ModuleBus<MODULE_SLOTS>) -> !
where
    R: Radio<Error = RadioError>,
{
    // The receive buffer and the TX queue are statics, filled in at build
    // time: in the task's future they made it so big that spawning it,
    // which builds the future on the stack first, took 18 KB at boot (X1).
    static FRAME: static_cell::ConstStaticCell<[u8; oximesh_radio::MAX_FRAME]> =
        static_cell::ConstStaticCell::new([0; oximesh_radio::MAX_FRAME]);
    static QUEUE: static_cell::ConstStaticCell<TxQueue> =
        static_cell::ConstStaticCell::new(TxQueue::new());
    let frame = FRAME.take();
    crate::alt_modem::set_supported(radio.capabilities());
    crate::adsb::set_supported(radio.capabilities().adsb);
    crate::convolutional::set_supported(radio.capabilities().convolutional);
    let link = state::link_config();

    if let Err(error) = radio.set_link(&crate::tier_radio::rx_link(link)).await {
        logln!("radio: set link failed: {error:?}");
    } else {
        logln!(
            "radio: {} Hz SF{} BW{}",
            link.frequency_hz,
            link.spreading_factor().unwrap_or(0),
            link.bandwidth_hz().unwrap_or(0) / 1000
        );
        crate::tier_radio::apply(&mut radio, &link).await;
    }

    logln!(
        "radio: tx channel hash 0x{:02X}",
        state::channel_hash_value().as_u8()
    );

    state::trace("radio: node init");
    let queue = QUEUE.take();
    let mut pending = PendingAcks::new();
    let mut preamble_hold = PreambleHold::new();
    let classifier = oximesh_hybrid::Classifier::new();
    let mut rnode = crate::rnode::Engine::new();
    let mut core_persona = OxiCorePersona::new(link);
    if let Err(error) = send_node_info(queue, &state::channel_key()) {
        logln!("radio: boot NodeInfo failed: {error:?}");
    }
    state::trace("radio: node loop");
    let mut last_metrics = oximesh_time::Millis::ZERO;
    let mut last_health = oximesh_time::Millis::ZERO;
    let mut boot_confirmed = false;
    let mut receiver_off = false;
    // JenCore busy-channel backoff in progress (C++ relay thread interval).
    let mut core_retry_at: Option<u32> = None;
    let mut rnode_waiting = 0usize;
    #[cfg(feature = "ip-modem")]
    let mut ip_waiting = 0usize;
    // When to try arming a receiver that would not arm again.
    let mut rx_retry_at: Option<u32> = None;
    // When the receiver was last armed (FLRC listen window).
    let mut rx_armed_at = now_millis();
    // Receive interrupts within a second that brought no frame or error.
    let mut idle_wakes = 0u32;
    let mut idle_wake_start = oximesh_time::Millis::ZERO;
    // When the tick last ran: see TICK_MAX_MS.
    let mut last_tick = now_millis();

    loop {
        // Every turn gives the other tasks (USB, BLE, storage) the CPU: a pin
        // wait or a short SPI transfer can complete without yielding, so a
        // radio that keeps its IRQ line up must not starve the node.
        embassy_futures::yield_now().await;
        let now = now_millis();
        // Host packets that left the queue since the last turn (sent, or
        // given up): the RNode host gets a READY for each.
        let waiting = queue.rnode_waiting();
        for _ in waiting..rnode_waiting {
            crate::rnode::transmitted();
        }
        rnode_waiting = waiting;
        // IP frames that left likewise free the TCP server to read on.
        #[cfg(feature = "ip-modem")]
        {
            let waiting = queue.ip_waiting();
            crate::ip_modem::left_queue(ip_waiting.saturating_sub(waiting));
            ip_waiting = waiting;
        }
        crate::rnode::retry_reload();
        arm_front_due(queue, now);
        TX_QUEUED.store(queue.len() as u8, Ordering::Relaxed);
        let wait = next_wake_ms(queue, now);
        // While ADS-B has the radio no relay is due, and its own deadline
        // keeps the tick running between the frames.
        let wait = if crate::adsb::active() {
            crate::adsb::wake_in_ms(now.as_millis(), wait)
        } else if crate::rnode::standalone() {
            // The host has the radio and no JenCore frame goes out: a due
            // one must not wake the loop every millisecond (review RT-14).
            // The switch back is a link reload, which wakes the loop.
            wait
        } else {
            crate::jencore::wake_in_ms(now.as_millis(), core_retry_at, wait)
        };

        // VOLT hibernation where the platform cannot deep sleep (nRF52):
        // the receiver sleeps until a rule wakes the node.
        let power_down = crate::deep_sleep::powering_down();
        let idle = power_down || (state::hibernating() && !state::deep_sleep_supported());
        if idle != receiver_off {
            receiver_off = idle;
            if idle {
                let _ = radio.sleep().await;
                if power_down {
                    logln!("radio: asleep for deep sleep");
                    crate::deep_sleep::set_radio_asleep();
                } else {
                    logln!("radio: hibernating, receiver off");
                }
            } else {
                logln!("radio: awake, receiver on");
            }
        }
        // Interrupt driven, as C++: the receiver stays armed across loop
        // turns and only its IRQ line is raced against the other events,
        // so no radio operation is ever cut off mid-SPI.
        if !idle && !radio.receiving() {
            let now_ms = state::now_ms();
            if rx_retry_at.is_none_or(|at| now_ms.wrapping_sub(at) < 0x8000_0000) {
                let rx = crate::tier_radio::rx_link(state::link_config());
                rx_retry_at = if arm_receiver(&mut radio, &rx).await {
                    rx_armed_at = now_millis();
                    None
                } else {
                    Some(now_ms.wrapping_add(RX_RETRY_MS))
                };
            }
        }
        let listening = !idle && radio.receiving();
        // A receiver that would not arm is retried within a second.
        let wait = if listening {
            wait
        } else {
            wait.min(u64::from(RX_RETRY_MS))
        };
        let irq = async {
            if listening {
                radio.wait_irq().await
            } else {
                core::future::pending().await
            }
        };

        // Packets from the RNode host (OxiRNode).
        #[cfg(feature = "persona-rnode")]
        let host_tx = crate::rnode::TX.receive();
        #[cfg(not(feature = "persona-rnode"))]
        let host_tx = core::future::pending::<crate::rnode::Packet>();

        crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioWait);
        // The timer is new every turn, so interrupts closer together than
        // `wait` would keep it from ever firing (an FLRC preamble storm did:
        // no staged SETLORA/SETFLRC, no sends). An overdue tick runs now.
        let event = if now_millis().has_elapsed(last_tick, TICK_MAX_MS) {
            // Never polled: their borrow of the radio ends here.
            drop(irq);
            drop(host_tx);
            Either4::Third(())
        } else {
            select4(
                irq,
                RADIO_COMMANDS.receive(),
                Timer::after(Duration::from_millis(wait)),
                host_tx,
            )
            .await
        };
        match &event {
            Either4::First(Ok(())) => crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioRx),
            Either4::Second(_) => crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioCommand),
            _ => {}
        }
        match event {
            Either4::Fourth(packet) => send_rnode(&packet, true, queue),
            Either4::First(Ok(())) => match radio.service_receive(&mut frame[..]).await {
                // An aircraft, for the phone: nothing on the mesh hears it.
                Ok(Some(info)) if crate::adsb::is_adsb(&info) => {
                    idle_wakes = 0;
                    let len = info.len.min(frame.len());
                    crate::adsb::received(&frame[..len], info.rssi_dbm, state::now_ms());
                }
                Err(RadioError::Corrupt) if crate::adsb::active() => crate::adsb::bad_frame(),
                // PRESETSCAN: counted, and nothing on the mesh hears it.
                heard @ (Ok(Some(_)) | Err(RadioError::Corrupt))
                    if crate::preset_scan::listening() =>
                {
                    idle_wakes = 0;
                    preamble_hold.clear();
                    let info = heard.ok().flatten();
                    let len = info.map_or(0, |info| info.len.min(frame.len()));
                    let frame = &frame[..len];
                    crate::preset_scan::received(
                        info.as_ref(),
                        frame,
                        decodes_on_our_channels(frame),
                    );
                }
                Ok(Some(info)) => {
                    idle_wakes = 0;
                    preamble_hold.clear();
                    PACKETS_RX.fetch_add(1, Ordering::Relaxed);
                    crate::status_led::received();
                    let len = info.len.min(frame.len());
                    if info.detector != 0 {
                        logln!(
                            "radio: rx on side detector {} SF{} sync 0x{:04X} len={len} rssi={}",
                            info.detector,
                            info.spreading_factor.unwrap_or(0),
                            sync_value(info.sync_word),
                            info.rssi_dbm
                        );
                    }
                    log_rx_frame(&info, len);
                    if !dispatch_persona(
                        &classifier,
                        &mut rnode,
                        &mut core_persona,
                        &info,
                        &frame[..len],
                        &mut pending,
                        queue,
                        modules,
                    ) {
                        logln!("radio: no persona for protocol");
                    }
                }
                // A preamble or header: a frame is arriving. Hold the TX
                // path until it ends (C++ isActivelyReceiving).
                Ok(None) => {
                    RX_WAKES.fetch_add(1, Ordering::Relaxed);
                    let heard_on = crate::tier_radio::slowest_rx_link(state::link_config());
                    crate::preset_scan::frame_arriving();
                    if radio.header_seen() {
                        preamble_hold.header(now_millis());
                    } else {
                        preamble_hold.hold(now_millis(), &heard_on);
                    }
                    // A line that stays high with nothing to clear would wake
                    // us forever: that many wakes inside a second is a chip in
                    // trouble (stray preambles spread over hours are not).
                    let now = now_millis();
                    if idle_wakes == 0 || now.has_elapsed(idle_wake_start, 1_000) {
                        idle_wakes = 0;
                        idle_wake_start = now;
                    }
                    idle_wakes += 1;
                    if idle_wakes >= MAX_IDLE_WAKES {
                        idle_wakes = 0;
                        logln!("radio: IRQ line keeps firing with no frame");
                        let rx = crate::tier_radio::rx_link(state::link_config());
                        recover_radio(&mut radio, &rx, "IRQ", RadioError::Stuck).await;
                    }
                }
                Err(RadioError::Corrupt) => {
                    idle_wakes = 0;
                    state::PACKETS_RX_BAD.fetch_add(1, Ordering::Relaxed);
                    let link = state::link_config();
                    airtime::log_rx(airtime::max_rx_frame_ms(&link), 0);
                    preamble_hold.clear();
                    logln!("radio: rx corrupt");
                }
                Err(error) => {
                    idle_wakes = 0;
                    logln!("radio: receive failed: {error:?}");
                    if chip_lost(error) {
                        let rx = crate::tier_radio::rx_link(state::link_config());
                        recover_radio(&mut radio, &rx, "RX", error).await;
                    }
                }
            },
            Either4::First(Err(error)) => {
                logln!("radio: IRQ wait failed: {error:?}");
                Timer::after(Duration::from_millis(100)).await;
            }
            Either4::Second(RadioCommand::MqttDownlink(frame)) => {
                handle_mqtt_frame(&frame, &mut pending, queue, modules);
            }
            #[cfg(feature = "ip-modem")]
            Either4::Second(RadioCommand::IpTx(frame)) => {
                // Counted where it can be told apart from frames leaving.
                if queue.push_ip(&frame, ip_link()) {
                    ip_waiting += 1;
                    crate::ip_modem::SENT.fetch_add(1, Ordering::Relaxed);
                } else {
                    crate::ip_modem::left_queue(1);
                    crate::ip_modem::DROPPED.fetch_add(1, Ordering::Relaxed);
                }
            }
            Either4::Second(RadioCommand::RNodeTx(payload)) => {
                // C++ `sendReticulumPayload`: as from the RNode host, while
                // OxiRNode runs.
                if crate::rnode::mode() != crate::rnode::Mode::Off {
                    send_rnode(&payload, false, queue);
                }
            }
            // The loop top looks at the power state.
            Either4::Second(RadioCommand::CheckPower) => {}
            Either4::Second(RadioCommand::SendDeferredReplies) => {
                send_deferred_replies(queue);
            }
            Either4::Second(RadioCommand::SendNodeInfo) => {
                if !airtime::channel_util_allows(false) {
                    logln!("radio: NodeInfo skipped, channel busy");
                } else if let Err(error) = send_node_info(queue, &state::channel_key()) {
                    logln!("radio: NodeInfo failed: {error:?}");
                }
            }
            Either4::Second(RadioCommand::SendPacket(packet)) => {
                if let Err(error) = send_phone_packet(packet, &mut pending, queue) {
                    logln!("radio: phone packet failed: {error:?}");
                }
            }
            Either4::Second(RadioCommand::SendInjected(packet)) => {
                if let Err(error) = send_local_packet(packet, true, &mut pending, queue) {
                    logln!("radio: injected packet failed: {error:?}");
                }
            }
            Either4::Second(RadioCommand::SendBroadcast(data)) => {
                if !airtime::channel_util_allows(true) {
                    logln!("radio: module broadcast skipped, channel busy");
                } else if let Err(error) = send_broadcast(queue, &state::channel_key(), &data) {
                    logln!("radio: broadcast failed: {error:?}");
                }
            }
            Either4::Second(RadioCommand::SendOnChannel(data, channel)) => {
                match state::channel_entry_for_index(usize::from(channel)) {
                    Some(entry) => {
                        let header = own_header(NodeNum::BROADCAST, entry.hash, false);
                        if let Err(error) = send_data(queue, &entry.key, &header, &data, true) {
                            logln!("radio: broadcast on channel {channel} failed: {error:?}");
                        }
                    }
                    None => logln!("radio: no channel {channel}"),
                }
            }
            #[cfg(feature = "module-mesh-beacon")]
            Either4::Second(RadioCommand::SendMeshBeacon) => send_mesh_beacon(queue),
            #[cfg(feature = "radio-ota")]
            Either4::Second(RadioCommand::SendOta {
                to,
                channel,
                payload,
            }) => send_ota(queue, to, channel, payload),
            Either4::Second(RadioCommand::ReloadLink) => {
                let link = state::link_config();
                // PRESETSCAN listens to plain LoRa.
                let scanning = crate::preset_scan::listening();
                let convolutional = if scanning {
                    0
                } else {
                    crate::convolutional::raw()
                };
                if let Err(error) = radio.set_convolutional(convolutional).await {
                    logln!("radio: convolutional coding failed: {error:?}");
                }
                if scanning || crate::adsb::active() || crate::rnode::standalone() {
                    // Not on our mesh: one detector, on the scan's preset,
                    // 1090 MHz or the RNode host's link.
                    let away = crate::tier_radio::rx_link(link);
                    preamble_hold.clear();
                    let _ = radio.set_side_detectors(&[]).await;
                    let taken = radio.set_link(&away).await;
                    crate::preset_scan::arrived(taken.is_ok());
                    match taken {
                        Ok(()) => logln!(
                            "radio: away on {} Hz SF{} BW{}",
                            away.frequency_hz,
                            away.spreading_factor().unwrap_or(0),
                            away.bandwidth_hz().unwrap_or(0) / 1000
                        ),
                        Err(error) => logln!("radio: away link failed: {error:?}"),
                    }
                } else if let Err(error) = radio.set_link(&crate::tier_radio::rx_link(link)).await {
                    logln!("radio: reload link failed: {error:?}");
                } else {
                    core_persona.set_link(link);
                    logln!(
                        "radio: reloaded link {} Hz SF{}",
                        link.frequency_hz,
                        link.spreading_factor().unwrap_or(0)
                    );
                    crate::tier_radio::apply(&mut radio, &link).await;
                }
            }
            Either4::Third(()) => {
                crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioTick);
                last_tick = now_millis();
                if crate::MESHTASTIC {
                    modules.tick(state::now_ms());
                }
                crate::jencore::tick();
                crate::nexus::jctrace::tick(state::now_ms());
                crate::jc_companion::tick(state::now_ms());
                #[cfg(feature = "oxicore-repeater-admin")]
                crate::jc_admin::tick(state::now_ms());
                #[cfg(feature = "oxicore-room-server")]
                crate::jc_room::tick(state::now_ms());
                service_retries(queue, &mut pending);
                if crate::MESHTASTIC {
                    crate::mqtt::tick_map_report(state::now_ms());
                }
                state::apply_staged_lora(state::now_ms());
                crate::alt_modem::apply_staged(state::now_ms());
                crate::adsb::apply_staged(state::now_ms());
                crate::adsb::tick(state::now_ms());
                crate::nexus::paging::tick(state::now_ms());
                crate::nexus::automation::tick(state::now_ms());
                crate::nexus::trace::tick(state::now_ms());
                crate::nexus::ping::tick(state::now_ms());
                crate::hop_scaling::tick(state::now_ms());
                crate::nexus::scan::tick(state::now_ms());
                if let Some(job) = crate::nexus::scan::take_noise() {
                    if crate::adsb::active() {
                        logln!("radio: noise scan skipped, ADS-B has the radio");
                        crate::nexus::scan::finish_noise(job, None, 0, 0.0, 0);
                    } else {
                        run_noise_job(&mut radio, job).await;
                    }
                }
                crate::preset_scan::tick(state::now_ms());
                let tick_now = now_millis();
                let link = state::link_config();
                let heard_on = crate::tier_radio::slowest_rx_link(link);
                #[cfg(feature = "jenwan")]
                if !idle
                    && !crate::adsb::active()
                    && !crate::preset_scan::listening()
                    && !preamble_hold.active(tick_now, &heard_on)
                {
                    let home = crate::tier_radio::rx_link(link);
                    crate::jenwan::run_due(&mut radio, &home).await;
                }
                // Not on 1090 MHz: the mesh's noise floor stays the mesh's.
                if !crate::adsb::active() {
                    crate::radio_stats::sample(
                        &mut radio,
                        state::now_ms(),
                        !preamble_hold.active(tick_now, &heard_on),
                        receiver_off,
                    )
                    .await;
                }

                // Health check after an update: the radio loop has run for a
                // minute, so tell the bootloader to keep this firmware.
                if !boot_confirmed && state::now_ms() >= BOOT_CONFIRM_MS {
                    boot_confirmed = true;
                    if let Some(hooks) = state::ota_hooks() {
                        (hooks.confirm_boot)();
                    }
                }

                let now = now_millis();
                if now.elapsed_since(last_metrics) >= 10_000 {
                    state::set_airtime(
                        airtime::channel_utilization_percent(),
                        airtime::tx_utilization_percent(),
                    );
                    last_metrics = now;
                }
                if now.elapsed_since(last_health) >= RADIO_HEALTH_LOG_MS {
                    last_health = now;
                    log_radio_health(radio.receiving());
                }
                arm_front_due(queue, now);

                let due = queue
                    .front()
                    .and_then(|front| front.due)
                    .is_some_and(|due| now.deadline_passed(due));
                if !due {
                    let now_ms = now.as_millis();
                    let ready =
                        core_retry_at.is_none_or(|at| now_ms.wrapping_sub(at) < 0x8000_0000);
                    // No JenCore relaying while STANDALONE or ADS-B has the
                    // radio.
                    if ready
                        && !crate::rnode::standalone()
                        && !crate::adsb::active()
                        && crate::jencore::relay_due(now_ms)
                    {
                        core_retry_at = send_jencore(
                            &mut radio,
                            frame,
                            &mut preamble_hold,
                            &classifier,
                            &mut rnode,
                            &mut core_persona,
                            &mut pending,
                            queue,
                            modules,
                        )
                        .await
                        .map(|backoff| now_ms.wrapping_add(backoff));
                    }
                    continue;
                }

                let link = state::link_config();
                // Never anything out while ADS-B has the radio.
                if crate::adsb::active() {
                    logln!("tx: ADS-B receive, frame dropped");
                    queue.pop_front();
                    continue;
                }
                // Meshtastic frames go out on our word; we listen on `rx`.
                let rx = crate::tier_radio::rx_link(link);
                // FSK and FLRC have no CAD that hands a send over to RX: the receiver
                // listens for two whole frames before our next one, or a
                // node sending back to back hears nothing (0 of 12 frames
                // while bursting, 2026-12-19).
                if crate::alt_modem::is_alt(&link) {
                    let listen = alt_listen_ms(queue.front(), &link);
                    if !now.has_elapsed(rx_armed_at, listen) {
                        if let Some(front) = queue.front_mut() {
                            front.due = Some(rx_armed_at.wrapping_add(listen));
                        }
                        continue;
                    }
                }
                if preamble_hold.active(now, &heard_on) && !preamble_hold.peekable(now, &heard_on) {
                    let wait = preamble_hold.delay_to_peekable_ms(now, &heard_on).max(1);
                    if let Some(front) = queue.front_mut() {
                        // A frame we can read is coming in: a new contention
                        // window (C++ setTransmitDelay).
                        front.due = (!preamble_hold.header_seen).then(|| now.wrapping_add(wait));
                    }
                    continue;
                }

                if !state::tx_enabled() {
                    logln!("tx: disabled by config");
                    queue.pop_front();
                    continue;
                }
                if crate::rnode::standalone() && !queue.front().is_some_and(|front| front.rnode) {
                    logln!("tx: radio is the RNode host's (STANDALONE), frame dropped");
                    queue.pop_front();
                    continue;
                }
                if !airtime::tx_allowed() {
                    // RNode frames wait for the duty cycle, as on the
                    // reference (review RN-05): a dropped half would lose
                    // the whole split packet. Until the TX window moves on.
                    if let Some(front) = queue.front_mut().filter(|front| front.rnode) {
                        let wait = airtime::tx_allowed_again_in_ms();
                        logln!("tx: duty cycle, RNode frame waits {wait} ms");
                        front.due = Some(now.wrapping_add(wait));
                        continue;
                    }
                    logln!("tx: duty cycle abort");
                    queue.pop_front();
                    continue;
                }

                #[cfg(feature = "no-cad")]
                {
                    if let Some(queued) = queue.pop_front() {
                        track_sent(&queued, &mut pending);
                        let tx_link = queued.link.unwrap_or(crate::tier_radio::tx_home(link));
                        let airtime_ms = airtime::packet_time_ms(queued.frame.len(), &tx_link);
                        let request = TxRequest {
                            link: tx_link,
                            power_dbm: queued
                                .power_dbm
                                .unwrap_or_else(|| crate::tier_radio::tx_power(&tx_link)),
                        };
                        match transmit_bounded(&mut radio, &queued.frame, &request, airtime_ms, &rx)
                            .await
                        {
                            Ok(()) => {
                                airtime::log_tx(
                                    airtime_ms,
                                    tx_link.spreading_factor().unwrap_or(0),
                                );
                                count_tx(&queued);
                                state::MESHTASTIC_TX_AIRTIME_MS
                                    .fetch_add(airtime_ms, Ordering::Relaxed);
                                crate::jencore::after_transmit(airtime::slot_time_ms(&link));
                                logln!(
                                    "tx: {} bytes at {} dBm SF{} sync 0x{:04X}, {} in queue",
                                    queued.frame.len(),
                                    request.power_dbm,
                                    tx_link.spreading_factor().unwrap_or(0),
                                    sync_value(tx_link.sync_word),
                                    queue.len()
                                );
                            }
                            Err(error) => logln!("tx: failed: {error:?}"),
                        }
                    }
                    continue;
                }

                logln!("tx: CAD arm");
                preamble_hold.hold(now, &heard_on);
                let rx_window_ms = airtime::max_rx_frame_ms(&heard_on);
                crate::breadcrumb::mark(crate::breadcrumb::Spot::RadioCad);
                let cad = channel_check(&mut radio, &mut frame[..], rx_window_ms).await;
                if let Err(error) = cad {
                    if chip_lost(error) {
                        preamble_hold.clear();
                        recover_radio(&mut radio, &rx, "CAD", error).await;
                        continue;
                    }
                }
                match cad {
                    Ok(None) => {
                        preamble_hold.clear();
                        logln!("tx: CAD free");
                        if let Some(queued) = queue.pop_front() {
                            track_sent(&queued, &mut pending);
                            let tx_link = queued.link.unwrap_or(crate::tier_radio::tx_home(link));
                            let airtime_ms = airtime::packet_time_ms(queued.frame.len(), &tx_link);
                            let request = TxRequest {
                                link: tx_link,
                                power_dbm: queued
                                    .power_dbm
                                    .unwrap_or_else(|| crate::tier_radio::tx_power(&tx_link)),
                            };
                            match transmit_bounded(
                                &mut radio,
                                &queued.frame,
                                &request,
                                airtime_ms,
                                &rx,
                            )
                            .await
                            {
                                Ok(()) => {
                                    airtime::log_tx(
                                        airtime_ms,
                                        tx_link.spreading_factor().unwrap_or(0),
                                    );
                                    count_tx(&queued);
                                    state::MESHTASTIC_TX_AIRTIME_MS
                                        .fetch_add(airtime_ms, Ordering::Relaxed);
                                    crate::jencore::after_transmit(airtime::slot_time_ms(&link));
                                    logln!(
                                        "tx: {} bytes at {} dBm SF{} sync 0x{:04X}, {} in queue",
                                        queued.frame.len(),
                                        request.power_dbm,
                                        tx_link.spreading_factor().unwrap_or(0),
                                        sync_value(tx_link.sync_word),
                                        queue.len()
                                    );
                                }
                                Err(error) => logln!("tx: failed: {error:?}"),
                            }
                        }
                    }
                    Ok(Some(info)) => {
                        preamble_hold.clear();
                        logln!("tx: CAD>RX pkt");
                        state::MESHTASTIC_CAD_BUSY.fetch_add(1, Ordering::Relaxed);
                        PACKETS_RX.fetch_add(1, Ordering::Relaxed);
                        crate::status_led::received();
                        let len = info.len.min(frame.len());
                        log_rx_frame(&info, len);
                        if !dispatch_persona(
                            &classifier,
                            &mut rnode,
                            &mut core_persona,
                            &info,
                            &frame[..len],
                            &mut pending,
                            queue,
                            modules,
                        ) {
                            logln!("radio: no persona for protocol");
                        }
                        // A new contention window before the next try, as
                        // after every other busy CAD (C++ setTransmitDelay;
                        // review M-11).
                        if let Some(front) = queue.front_mut() {
                            front.due = None;
                        }
                    }
                    Err(RadioError::Timeout) => {
                        logln!("tx: CAD>RX empty");
                        state::MESHTASTIC_CAD_BUSY.fetch_add(1, Ordering::Relaxed);
                        if let Some(front) = queue.front_mut() {
                            front.due = None;
                        }
                    }
                    Err(RadioError::Corrupt) => {
                        airtime::log_rx(airtime::max_rx_frame_ms(&link), 0);
                        preamble_hold.clear();
                        logln!("tx: CAD>RX damaged");
                        if let Some(front) = queue.front_mut() {
                            front.due = None;
                        }
                    }
                    Err(error) => {
                        logln!("tx: CAD>RX failed: {error:?}");
                        if let Some(front) = queue.front_mut() {
                            front.due = None;
                        }
                    }
                }
            }
        }
    }
}

/// An RNode packet onto the air: its frames (one, or two for a split
/// packet) one after the other. `from_host`: the RNode host sent it, so it
/// gets a `READY` once the packet has left the queue.
fn send_rnode(packet: &[u8], from_host: bool, queue: &mut TxQueue) {
    // STANDALONE: on the host's settings. Else on the tier that carries
    // RNode with TIER on, or on our link with RNode's sync word.
    let link = crate::rnode::standalone_link().unwrap_or_else(|| {
        let link = state::link_config();
        let link = crate::tier_radio::raw_link(link, oximesh_hybrid::multi_sf::protocol::RNODE)
            .unwrap_or_else(|| {
                let mut link = link;
                // FSK and FLRC keep their own word.
                if !crate::alt_modem::is_alt(&link) {
                    link.sync_word = oximesh_radio::SyncWord::Lora(oximesh_rnode::ota::SYNC_WORD);
                }
                link
            });
        crate::rnode::tx_link(link)
    });
    let power = crate::rnode::standalone_power();
    crate::rnode::send(packet, |frame, last| {
        state::note_persona_tx(PersonaId::OxiRNode);
        let ready = from_host && last;
        // A packet that never made it into the queue is done with now.
        if !queue.push_rnode(frame, link, power, ready) && ready {
            crate::rnode::transmitted();
        }
    });
}

/// The link IP modem frames go out on: OxiRNode's (the RNode tier with
/// TIER on, else sync word 0x12), where Meshtastic nodes do not hear them;
/// FSK and FLRC keep their own word.
#[cfg(feature = "ip-modem")]
fn ip_link() -> LinkConfig {
    let link = state::link_config();
    crate::tier_radio::raw_link(link, oximesh_hybrid::multi_sf::protocol::RNODE).unwrap_or_else(
        || {
            let mut link = link;
            if !crate::alt_modem::is_alt(&link) {
                link.sync_word = oximesh_radio::SyncWord::Lora(oximesh_rnode::ota::SYNC_WORD);
            }
            link
        },
    )
}

/// Dispatches one classified frame to its persona.
///
/// Meshtastic queues its replies itself, so it is called directly: the
/// alternate personas' 8 KiB action queue must not sit on the stack through
/// the whole Meshtastic receive path, which every packet takes.
#[allow(clippy::too_many_arguments)]
fn dispatch_persona(
    classifier: &oximesh_hybrid::Classifier,
    rnode: &mut crate::rnode::Engine,
    core: &mut OxiCorePersona,
    info: &oximesh_radio::RxInfo,
    frame: &[u8],
    pending: &mut PendingAcks,
    queue: &mut TxQueue,
    modules: &mut ModuleBus<MODULE_SLOTS>,
) -> bool {
    // FSK and FLRC have no SNR: relays weigh their delay by one taken from the RSSI,
    // as C++ does.
    let filled;
    let info = if info.snr_q4.is_none() && crate::alt_modem::is_alt_word(info.sync_word) {
        filled = oximesh_radio::RxInfo {
            snr_q4: Some(crate::alt_modem::pseudo_snr_q4(info.rssi_dbm)),
            ..*info
        };
        &filled
    } else {
        info
    };
    // OxiRNode STANDALONE: everything heard is the host's.
    if crate::rnode::standalone() {
        state::note_persona_rx(PersonaId::OxiRNode, frame.len());
        return rnode.on_air(frame, info.rssi_dbm, info.snr_q4.unwrap_or(0));
    }
    note_rx_tier(info);
    let sf = info
        .spreading_factor
        .unwrap_or_else(|| state::link_config().spreading_factor().unwrap_or(0));
    let link = crate::tier_radio::at_sf(state::link_config(), sf);
    let heard = crate::nexus::jctrace::Heard {
        snr: f32::from(info.snr_q4.unwrap_or(0)) / 4.0,
        rssi: i32::from(info.rssi_dbm),
        frequency_error: info.frequency_error_hz.unwrap_or(0) as f32,
        coding_rate: info.coding_rate,
        no_crc: info.no_crc,
    };
    let airtime_ms = airtime::packet_time_ms(frame.len(), &link);
    // C++ RadioLibInterface: "lora rx disabled: Region unset". Its air time
    // still counts.
    if state::region_unset() {
        airtime::log_rx(airtime_ms, 0);
        logln!("radio: rx dropped, region unset");
        return true;
    }
    // An IP frame, on whatever detector it came: the IP modem's client.
    #[cfg(feature = "ip-modem")]
    if crate::ip_modem::received(frame) {
        return true;
    }
    let meshtastic =
        |pending: &mut PendingAcks, queue: &mut TxQueue, modules: &mut ModuleBus<MODULE_SLOTS>| {
            // `no-meshtastic`: a Meshtastic frame is dropped, as handled.
            if !crate::MESHTASTIC {
                return true;
            }
            let snr_q4 = info.snr_q4.unwrap_or(0);
            handle_received(info, frame, info.rssi_dbm, snr_q4, pending, queue, modules).is_ok()
        };
    // TIER on (C++ multi-SF branch of `handleReceiveInterrupt`): the
    // detector says which protocol the frame carries. FSK and FLRC carry
    // all three, sorted by content as on a TRIPLESHARED detector.
    let tier = if crate::alt_modem::is_alt_word(info.sync_word) {
        Some(oximesh_hybrid::multi_sf::protocol::TRIPLESHARED)
    } else {
        crate::tier_radio::protocol_for_detector(info.detector)
    };
    if let Some(tier) = tier {
        use oximesh_hybrid::multi_sf::{is_shared, protocol};
        if is_shared(tier) {
            // Several protocols on one SF and sync word: by content.
            if crate::jencore::handle_frame(frame, &heard, airtime_ms, || {
                decodes_on_our_channels(frame)
            }) {
                return true;
            }
            if !is_our_mesh_packet(frame)
                && rnode.claims_shared(frame)
                && dispatch_alternate_persona(Protocol::RNode, rnode, core, info, frame, queue)
            {
                return true;
            }
            // DOUBLESHARED carries no Meshtastic; TRIPLESHARED parses it.
            if tier == protocol::DOUBLESHARED {
                return true;
            }
            state::MESHTASTIC_RX_AIRTIME_MS.fetch_add(airtime_ms, Ordering::Relaxed);
            return meshtastic(pending, queue, modules);
        }
        return match tier {
            protocol::MESHTASTIC => {
                state::MESHTASTIC_RX_AIRTIME_MS.fetch_add(airtime_ms, Ordering::Relaxed);
                meshtastic(pending, queue, modules)
            }
            protocol::RNODE => {
                dispatch_alternate_persona(Protocol::RNode, rnode, core, info, frame, queue)
            }
            protocol::MESHCORE => crate::jencore::handle_frame(frame, &heard, airtime_ms, || false),
            other => {
                logln!(
                    "radio: TIER detector {} has unknown protocol {other}",
                    info.detector
                );
                false
            }
        };
    }
    // On the SX1262 hybrid word nothing tells RNode from Meshtastic or
    // JenCore but the frame itself: one shaped like RNode's goes to OxiRNode
    // too, before the others, which then carry on as before (Jenny,
    // 2026-12-03). An RNode header byte can pass as a MeshCore one.
    // Without Meshtastic the same holds on the plain 0x12 word, where an
    // RNode frame could otherwise pass as MeshCore.
    let hybrid = info.sync_word == oximesh_radio::SyncWord::Lora(classifier.hybrid_sync);
    let plain = !crate::MESHTASTIC
        && info.sync_word == oximesh_radio::SyncWord::Lora(classifier.meshcore_sync);
    let mut rnode_only = false;
    if (hybrid || plain) && rnode.claims(frame) {
        rnode_only = is_only_rnodes(rnode, frame);
        state::note_persona_rx(PersonaId::OxiRNode, frame.len());
        rnode.on_air(frame, info.rssi_dbm, info.snr_q4.unwrap_or(0));
    }
    if crate::jencore::handle_frame(frame, &heard, airtime_ms, || decodes_on_our_channels(frame)) {
        return true;
    }
    // Certainly RNode's: Meshtastic must not repeat it (Jenny, 2026-12-25).
    if rnode_only {
        return true;
    }
    state::MESHTASTIC_RX_AIRTIME_MS.fetch_add(airtime_ms, Ordering::Relaxed);
    let protocol = classifier.classify(info, frame);
    if protocol == Protocol::Meshtastic {
        return meshtastic(pending, queue, modules);
    }
    dispatch_alternate_persona(protocol, rnode, core, info, frame, queue)
}

/// C++ shared-tier check before RNode: a Meshtastic frame to or from us, or
/// one that decodes on our channels, is not RNode's.
fn is_our_mesh_packet(frame: &[u8]) -> bool {
    let ours = oximesh_mesh::PacketHeader::decode(frame).is_ok_and(|header| {
        let our_num = state::our_num();
        header.to.as_u32() == our_num || header.from.as_u32() == our_num
    });
    ours || decodes_on_our_channels(frame)
}

/// A frame Reticulum's header rules, our node number, our channels and the
/// NodeDB all agree on: RNode's, and nothing for Meshtastic.
fn is_only_rnodes(rnode: &crate::rnode::Engine, frame: &[u8]) -> bool {
    let from_known = || {
        oximesh_mesh::PacketHeader::decode(frame)
            .is_ok_and(|header| state::is_known_node(header.from.as_u32()))
    };
    rnode.is_certain(frame) && !is_our_mesh_packet(frame) && !from_known()
}

/// C++ `maybeSendJenCoreFrame`: the relay's due frame, after the same
/// listen-before-talk as ours. Returns a backoff when the radio or the
/// channel was busy (the frame stays queued).
#[allow(clippy::too_many_arguments)]
async fn send_jencore<R>(
    radio: &mut R,
    frame: &mut [u8; oximesh_radio::MAX_FRAME],
    preamble_hold: &mut PreambleHold,
    classifier: &oximesh_hybrid::Classifier,
    rnode: &mut crate::rnode::Engine,
    core: &mut OxiCorePersona,
    pending: &mut PendingAcks,
    queue: &mut TxQueue,
    modules: &mut ModuleBus<MODULE_SLOTS>,
) -> Option<u32>
where
    R: Radio<Error = RadioError>,
{
    let now = now_millis();
    let link = state::link_config();
    let rx = crate::tier_radio::rx_link(link);
    let heard_on = crate::tier_radio::slowest_rx_link(link);
    let slot = airtime::slot_time_ms(&link);
    if preamble_hold.active(now, &heard_on) {
        return Some(crate::jencore::deferred(false, slot));
    }
    // Duty cycle used up: the frame stays queued until the TX window moves
    // on, as upstream's Dispatcher holds its queue (review RT-09). Its hash
    // stays in the dedup table either way.
    if !airtime::tx_allowed() {
        return Some(airtime::tx_allowed_again_in_ms());
    }
    let mut out = [0u8; oximesh_meshcore::repeater::MAX_FRAME_LEN];
    let (len, own) = crate::jencore::take_due(&mut out)?;
    if !state::tx_enabled() {
        crate::jencore::refused();
        return None;
    }
    preamble_hold.hold(now, &heard_on);
    let rx_window_ms = airtime::max_rx_frame_ms(&heard_on);
    crate::breadcrumb::mark(crate::breadcrumb::Spot::JenCoreTx);
    let cad = channel_check(radio, frame, rx_window_ms).await;
    preamble_hold.clear();
    if let Err(error) = cad {
        if chip_lost(error) {
            recover_radio(radio, &rx, "CAD", error).await;
            return Some(crate::jencore::deferred(false, slot));
        }
    }
    match cad {
        Ok(None) => {
            // TIER: on the tier that carries MeshCore (C++ `sendRawFrame`),
            // with JenCore's preamble for that SF.
            let tier = crate::tier_radio::meshcore_link(link, crate::jencore::taken_sf());
            let mut tx_link = crate::jencore::tx_link(tier.unwrap_or(link));
            if let Some(tier) = tier {
                tx_link.sync_word = tier.sync_word;
            }
            let airtime_ms = airtime::packet_time_ms(len, &tx_link);
            let request = TxRequest {
                link: tx_link,
                power_dbm: crate::tier_radio::tx_power(&tx_link),
            };
            match transmit_bounded(radio, &out[..len], &request, airtime_ms, &rx).await {
                Ok(()) => {
                    airtime::log_tx(airtime_ms, tx_link.spreading_factor().unwrap_or(0));
                    crate::jencore::sent(own, airtime_ms, out[0]);
                    crate::jencore::after_transmit(slot);
                    logln!(
                        "jencore: tx {} {} bytes header=0x{:02x}",
                        if own { "own" } else { "relay" },
                        len,
                        out[0]
                    );
                    None
                }
                Err(error) => {
                    logln!("jencore: tx failed: {error:?}");
                    Some(crate::jencore::deferred(false, slot))
                }
            }
        }
        Ok(Some(info)) => {
            PACKETS_RX.fetch_add(1, Ordering::Relaxed);
            crate::status_led::received();
            let rx_len = info.len.min(frame.len());
            log_rx_frame(&info, rx_len);
            let _ = dispatch_persona(
                classifier,
                rnode,
                core,
                &info,
                &frame[..rx_len],
                pending,
                queue,
                modules,
            );
            Some(crate::jencore::deferred(true, slot))
        }
        Err(_) => Some(crate::jencore::deferred(true, slot)),
    }
}

/// C++ `decodesOnOurChannels`: the frame decrypts on one of our channels to
/// a Data with a port.
fn decodes_on_our_channels(frame: &[u8]) -> bool {
    let Ok(header) = oximesh_mesh::PacketHeader::decode(frame) else {
        return false;
    };
    state::channel_entry_for_hash(header.channel).is_some_and(|entry| {
        decode_frame(frame, &entry.key).is_ok_and(|(_, data)| data.portnum.0 != 0)
    })
}

/// Dispatches a non-Meshtastic frame to the RNode and MeshCore personas and
/// applies the actions they return.
#[inline(never)]
fn dispatch_alternate_persona(
    protocol: Protocol,
    rnode: &mut crate::rnode::Engine,
    core: &mut OxiCorePersona,
    info: &oximesh_radio::RxInfo,
    frame: &[u8],
    queue: &mut TxQueue,
) -> bool {
    match protocol {
        Protocol::MeshCore => state::note_persona_rx(PersonaId::OxiCore, frame.len()),
        Protocol::RNode => {
            state::note_persona_rx(PersonaId::OxiRNode, frame.len());
            return rnode.on_air(frame, info.rssi_dbm, info.snr_q4.unwrap_or(0));
        }
        _ => {}
    }
    let envelope = FrameEnvelope {
        bytes: frame,
        protocol,
        info: *info,
    };
    let mut actions = ActionQueue::new();
    let mut set = PersonaSet::<1>::new();
    let _ = set.add(core);
    let accepted = set.dispatch(&envelope, &mut actions).unwrap_or(false);
    apply_persona_actions(&actions, queue);
    accepted
}

/// Queues a persona's frame, on the TIER tier that carries its protocol.
fn transmit_persona(persona: PersonaId, link: LinkConfig, bytes: &[u8], queue: &mut TxQueue) {
    state::note_persona_tx(persona);
    let wanted = match persona {
        PersonaId::OxiRNode => Some(oximesh_hybrid::multi_sf::protocol::RNODE),
        PersonaId::OxiCore => Some(oximesh_hybrid::multi_sf::protocol::MESHCORE),
        _ => None,
    };
    let link = wanted
        .and_then(|wanted| crate::tier_radio::raw_link(link, wanted))
        .unwrap_or(link);
    queue.push_persona(bytes, link);
    logln!("persona: tx {} bytes", bytes.len());
}

fn apply_persona_actions(actions: &ActionQueue, queue: &mut TxQueue) {
    for action in actions.iter() {
        match action {
            PersonaAction::Transmit(tx) => transmit_persona(tx.persona, tx.link, &tx.bytes, queue),
            PersonaAction::Log(text) => logln!("persona: {}", text),
        }
    }
}

fn now_millis() -> oximesh_time::Millis {
    oximesh_time::Millis::from_millis(state::now_ms())
}

/// Carries out reboots, shutdowns and DFU entry once due (admin, Nexus
/// `REBOOT`, `FSFORMAT`). Its own task, so they work even when the radio
/// is down.
#[embassy_executor::task]
pub async fn power_task() {
    loop {
        if let Some(action) = state::power_action_due() {
            // C++ `playShutdownMelody` (OxiMesh's own), heard to the end
            // before the power goes off; the saves below run meanwhile.
            let started = state::now_ms();
            let sound_ms = if action == state::PowerAction::Shutdown
                && crate::system_sound::play(crate::system_sound::Sound::Shutdown)
            {
                crate::system_sound::Sound::Shutdown.length_ms()
            } else {
                0
            };
            // C++ onReboot: a graceful reboot writes a changed NodeDB first
            // (the hourly save would otherwise lose up to an hour), waiting
            // at most 10 s for the storage task.
            // Everything kept in RAM between its rare saves goes out now.
            if state::flush_nodes_if_dirty() {
                logln!("power: saving the NodeDB first");
            }
            #[cfg(feature = "module-waypoint")]
            if crate::waypoints::flush_if_dirty() {
                logln!("power: saving the waypoints first");
            }
            #[cfg(feature = "module-message-history")]
            if crate::message_history::flush_if_dirty() {
                logln!("power: saving the messages first");
            }
            if crate::hop_scaling::flush_if_dirty() {
                logln!("power: saving HopScaling first");
            }
            if crate::jc_companion::flush_if_dirty() {
                logln!("power: saving OxiCore contacts first");
            }
            #[cfg(feature = "oxicore-room-server")]
            if crate::jc_room::flush_if_dirty() {
                logln!("power: saving the room's members and posts first");
            }
            for _ in 0..50 {
                if !state::saves_pending() {
                    break;
                }
                Timer::after(Duration::from_millis(200)).await;
            }
            let played = state::now_ms().wrapping_sub(started);
            if played < sound_ms {
                Timer::after(Duration::from_millis(u64::from(sound_ms - played))).await;
            }
            match action {
                state::PowerAction::Reset => state::platform_reset(),
                state::PowerAction::Shutdown => state::platform_shutdown(),
                state::PowerAction::Dfu => state::platform_dfu(),
                state::PowerAction::BleDfu => state::platform_ble_dfu(),
            }
        }
        Timer::after(Duration::from_millis(200)).await;
    }
}

/// Broadcasts our NodeInfo every `node_info_broadcast_secs` (3 hours when
/// unset, as C++).
#[embassy_executor::task]
pub async fn nodeinfo_task() {
    loop {
        Timer::after(Duration::from_secs(u64::from(
            state::node_info_interval_secs(),
        )))
        .await;
        let _ = RADIO_COMMANDS.try_send(RadioCommand::SendNodeInfo);
    }
}

/// Our position: broadcasts on the channel that shares positions, cut to
/// its precision, and a full-precision copy for the phone, as C++
/// `PositionModule::runOnce` every 5 s (`crate::position`).
#[embassy_executor::task]
pub async fn position_task() {
    let mut scheduler = crate::position::Scheduler::default();
    loop {
        Timer::after(Duration::from_secs(5)).await;
        let now = state::now_ms();
        let own = state::last_position();
        let point = own
            .as_ref()
            .and_then(|p| Some((*p.latitude_i()?, *p.longitude_i()?)))
            .filter(|&(lat, lon)| lat != 0 || lon != 0);

        if scheduler.phone_due(now, point.is_some(), state::phone_streaming()) {
            if let Some(position) = own.as_ref() {
                queue_own_position_for_phone(position);
            }
        }

        let channels = state::channels().channels;
        let Some(channel) = crate::position::position_channel(&channels) else {
            continue;
        };
        let role = crate::routing::role();
        let tracker = matches!(role, Role::Tracker | Role::TakTracker);
        let settings = state::position_settings(
            role,
            crate::position::precision_for_channel(&channels, channel),
            crate::position::configured_precision(&channels[channel]),
        );
        let (Some(position), Some(point)) = (own, point) else {
            continue;
        };
        let util_ok = airtime::channel_util_allows(!tracker);
        if scheduler
            .tick(now, Some(point), settings, util_ok)
            .is_none()
        {
            continue;
        }
        let mut data = Data::default();
        if encode_position(&position, &mut data).is_err() {
            continue;
        }
        crate::position::cut_data(&mut data, settings.precision);
        if RADIO_COMMANDS
            .try_send(RadioCommand::SendOnChannel(data, channel as u8))
            .is_ok()
        {
            scheduler.sent(now, point);
            if role == Role::LostAndFound {
                send_lost_and_found(point);
            }
        }
    }
}

/// C++ `sendOurPositionToPhone`: our position at full precision, for the
/// phone only.
fn queue_own_position_for_phone(position: &Position) {
    let mut data = Data::default();
    if encode_position(position, &mut data).is_err() {
        return;
    }
    let packet = MeshPacket {
        r#from: state::our_num(),
        r#to: NodeNum::BROADCAST.as_u32(),
        r#id: state::next_packet_id(),
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    state::queue_phone_packet(packet);
}

/// C++ `sendLostAndFoundText`: a text with our coordinates after each
/// broadcast of a LOST_AND_FOUND node.
fn send_lost_and_found(point: (i32, i32)) {
    let mut text = heapless::String::<128>::new();
    let _ = text.push_str("\u{1F6A8}I'm lost! Lat / Lon: ");
    let _ = crate::position::write_degrees(&mut text, point.0);
    let _ = text.push_str(", ");
    let _ = crate::position::write_degrees(&mut text, point.1);
    let _ = text.push('\u{7}');
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    let _ = data.payload.extend_from_slice(text.as_bytes());
    let _ = RADIO_COMMANDS.try_send(RadioCommand::SendBroadcast(data));
}

/// Device telemetry: the broadcast on the configured interval, and the
/// metrics and LocalStats a connected phone gets in between (see
/// [`crate::telemetry_schedule`]).
#[embassy_executor::task]
pub async fn telemetry_task() {
    use crate::telemetry_schedule::{send_to_mesh, send_to_phone, Schedule, Step, TICK_SECS};
    let mut schedule = Schedule::default();
    loop {
        Timer::after(Duration::from_secs(TICK_SECS)).await;
        let now_s = (state::now_ms64() / 1000) as u32;
        let interval = state::telemetry_interval_secs();
        match schedule.step(now_s, interval, state::phone_streaming()) {
            Step::Mesh => send_to_mesh(&crate::local_delivery::device_telemetry()),
            Step::Phone { stats } => {
                send_to_phone(&crate::local_delivery::device_telemetry());
                if stats {
                    send_to_phone(&crate::local_delivery::local_stats());
                }
            }
            Step::Nothing => {}
        }
    }
}

/// Power telemetry: the broadcast on its own configured interval, and the
/// readings a connected phone gets every minute in between.
#[cfg(feature = "module-power-telemetry")]
#[embassy_executor::task]
pub async fn power_telemetry_task() {
    use crate::telemetry_schedule::{sensor_tick, Schedule, TICK_SECS};
    let mut schedule = Schedule::default();
    loop {
        Timer::after(Duration::from_secs(TICK_SECS)).await;
        let interval = state::power_interval_secs();
        if state::power_measurement_enabled() {
            schedule.prepare(interval).await;
        }
        let reading = state::power_measurement_enabled()
            .then(state::power_metrics)
            .flatten();
        sensor_tick(
            &mut schedule,
            interval,
            reading.map(Telemetry_::Variant::PowerMetrics),
        );
    }
}

/// Environment telemetry: the broadcast on its own configured interval,
/// and the readings a connected phone gets every minute in between.
#[cfg(feature = "module-environment-telemetry")]
#[embassy_executor::task]
pub async fn environment_telemetry_task() {
    use crate::telemetry_schedule::{sensor_tick, Schedule, TICK_SECS};
    let mut schedule = Schedule::default();
    loop {
        Timer::after(Duration::from_secs(TICK_SECS)).await;
        let interval = state::environment_interval_secs();
        if state::environment_measurement_enabled() {
            schedule.prepare(interval).await;
        }
        let reading = state::environment_measurement_enabled()
            .then(state::environment)
            .flatten();
        sensor_tick(
            &mut schedule,
            interval,
            reading.map(Telemetry_::Variant::EnvironmentMetrics),
        );
    }
}

/// Our neighbours, from the packets heard.
#[cfg(feature = "module-neighbor-info-rx")]
fn build_neighbor_info() -> NeighborInfo {
    let interval = state::neighbor_info_settings().map_or(0, |(interval, _)| interval);
    crate::neighbor_info::build(interval)
}

/// Builds our current direct-neighbour snapshot from the NodeDB.
#[cfg(all(
    feature = "module-neighbor-info",
    not(feature = "module-neighbor-info-rx")
))]
fn build_neighbor_info() -> NeighborInfo {
    let interval = state::neighbor_info_settings()
        .map(|(interval, _)| interval)
        .unwrap_or(0);
    let mut info = NeighborInfo::default();
    info.set_node_id(state::our_num())
        .set_last_sent_by_id(0)
        .set_node_broadcast_interval_secs(interval);
    let epoch = state::epoch_now().unwrap_or(0);
    critical_section::with(|cs| {
        let nodes = state::NODES.borrow(cs).borrow();
        for record in nodes.iter() {
            if record.num.as_u32() == state::our_num()
                || record.hops_away != Some(0)
                || info.neighbors.len() >= info.neighbors.capacity()
            {
                continue;
            }
            let mut neighbor = Neighbor::default();
            neighbor
                .set_node_id(record.num.as_u32())
                .set_snr(f32::from(record.snr_q4) / 4.0)
                .set_last_rx_time(record.last_heard_epoch.unwrap_or(epoch))
                .set_node_broadcast_interval_secs(interval);
            let _ = info.neighbors.push(neighbor);
        }
    });
    info
}

/// Broadcasts NeighborInfo when the optional module is enabled.
#[cfg(feature = "module-neighbor-info")]
#[embassy_executor::task]
pub async fn neighbor_info_task() {
    loop {
        let Some((interval, transmit)) = state::neighbor_info_settings() else {
            Timer::after(Duration::from_secs(30)).await;
            continue;
        };
        Timer::after(Duration::from_secs(u64::from(interval))).await;
        // C++: never on the default channel in its default slot, and not on
        // a busy channel; the phone gets the list all the same.
        #[cfg(feature = "module-neighbor-info-rx")]
        let transmit = transmit
            && !state::on_default_channel_and_slot()
            && airtime::channel_util_allows(true)
            && airtime::tx_allowed();
        #[cfg(not(feature = "module-neighbor-info-rx"))]
        if !transmit {
            continue;
        }

        let info = build_neighbor_info();
        if info.neighbors.is_empty() {
            continue;
        }
        let mut data = Data::default();
        if encode_neighbor_info(&info, &mut data).is_ok() {
            #[cfg(feature = "module-neighbor-info-rx")]
            crate::telemetry_schedule::queue_for_phone(data.clone());
            if transmit {
                let _ = RADIO_COMMANDS.try_send(RadioCommand::SendBroadcast(data));
            }
        }
    }
}

/// Sends the configured node status 2 minutes after boot and then every 12
/// hours, as C++ `StatusMessageModule` (nothing while the status is empty).
#[cfg(feature = "module-status-message")]
#[embassy_executor::task]
pub async fn status_message_task() {
    Timer::after(Duration::from_secs(120)).await;
    loop {
        if let Some(text) = state::status_message() {
            let mut message = StatusMessage::default();
            message.set_status(text);
            let mut data = Data::default();
            if encode_status_message(&message, &mut data).is_ok() {
                let _ = RADIO_COMMANDS.try_send(RadioCommand::SendBroadcast(data));
            }
        }
        Timer::after(Duration::from_secs(12 * 60 * 60)).await;
    }
}

struct RadioModuleSink<'a> {
    queue: &'a mut TxQueue,
}

impl ModuleSink for RadioModuleSink<'_> {
    fn send_data(&mut self, data: Data, channel: u8) {
        let Some(entry) = state::channel_entry_for_index(channel as usize) else {
            logln!("module: no channel {}", channel);
            return;
        };
        let header = own_header(NodeNum::BROADCAST, entry.hash, false);
        let _ = send_data(self.queue, &entry.key, &header, &data, true);
    }

    fn log(&mut self, text: &str) {
        logln!("module: {}", text);
    }
}

/// A packet from the broker or the phone proxy enters the receive path like a
/// LoRa frame, with transport MQTT and no RF metadata.
#[inline(never)]
fn handle_mqtt_frame(
    frame: &[u8],
    pending: &mut PendingAcks,
    queue: &mut TxQueue,
    modules: &mut ModuleBus<MODULE_SLOTS>,
) {
    // `no-meshtastic`: nothing Meshtastic to do.
    if !crate::MESHTASTIC {
        return;
    }
    let info = oximesh_radio::RxInfo {
        len: frame.len(),
        rssi_dbm: 0,
        snr_q4: None,
        frequency_error_hz: None,
        coding_rate: None,
        bitrate_bps: None,
        sync_word: oximesh_radio::SyncWord::Lora(0x24B4),
        frequency_hz: 0,
        spreading_factor: None,
        detector: 0,
        no_crc: false,
    };
    RX_FROM_MQTT.store(true, Ordering::Relaxed);
    let _ = handle_received(&info, frame, 0, 0, pending, queue, modules);
    RX_FROM_MQTT.store(false, Ordering::Relaxed);
}

#[allow(clippy::too_many_arguments)]
/// Which protocol a frame handed to [`handle_received`] carries. One from
/// MQTT is Meshtastic; so is one on FSK or FLRC, which `dispatch_persona` hands on
/// only after JenCore and OxiRNode passed it up (those have one sync word for
/// all three, so the LoRa sync word check would drop every frame there).
/// With TIER on the detector's tier already said so, whatever its sync word:
/// TRIPLESHARED on 0x12 carries Meshtastic too, as in C++.
fn received_protocol(info: &oximesh_radio::RxInfo, frame: &[u8]) -> Protocol {
    if rx_from_mqtt()
        || crate::alt_modem::is_alt_word(info.sync_word)
        || crate::tier_radio::protocol_for_detector(info.detector).is_some()
    {
        Protocol::Meshtastic
    } else {
        oximesh_hybrid::Classifier::new().classify(info, frame)
    }
}

fn handle_received(
    info: &oximesh_radio::RxInfo,
    frame: &[u8],
    rssi_dbm: i16,
    snr_q4: i16,
    pending: &mut PendingAcks,
    queue: &mut TxQueue,
    modules: &mut ModuleBus<MODULE_SLOTS>,
) -> Result<(), oximesh_radio::RadioError> {
    // The frame's signal, for the WATCH statistics in `record_traffic`.
    critical_section::with(|cs| {
        RX_SIGNAL
            .borrow(cs)
            .set((rssi_dbm, snr_q4, info.frequency_error_hz, info.coding_rate))
    });
    let protocol = received_protocol(info, frame);
    if protocol != Protocol::Meshtastic {
        logln!(
            "rx: {:?} frame len={} sync=0x{:04X} (persona not active yet)",
            protocol,
            frame.len(),
            sync_value(info.sync_word)
        );
        return Ok(());
    }

    let mut header = match oximesh_mesh::PacketHeader::decode(frame) {
        Ok(header) => header,
        Err(error) => {
            logln!("rx: header decode failed: {error:?}");
            return Ok(());
        }
    };
    // Pre-2.3 firmware: no next-hop fields (`RadioLibInterface.cpp:1736`).
    if header.hop_start.as_u8() == 0 {
        header.next_hop = 0;
        header.relay_node = 0;
    }
    crate::nexus::scan::sniff(&scan_frame(
        &header,
        rssi_dbm,
        snr_q4,
        info.frequency_error_hz,
    ));
    crate::split_tx::set_heard(&header);
    // Our own broadcast coming back through another relay is an implicit ACK.
    if header.from.as_u32() == state::our_num() && header.relay_node != 0 {
        crate::status_led::received_kind(crate::status_led::RxKind::Echo);
        if let Some(entry) = pending.implicit_ack(header.id.as_u32()) {
            queue_phone_implicit_ack(&entry, header.relay_node, rssi_dbm, snr_q4);
        }
    }

    // Like the C++ router, packets from an ignored node are dropped before
    // anything else: not delivered, not relayed, not in the duplicate list.
    if state::is_vanilla_ignored(header.from.as_u32()) {
        crate::firewall::count_vanilla_ignored();
        logln!(
            "rx: ignoring packet from ignored node 0x{:08X}",
            header.from.as_u32()
        );
        return Ok(());
    }

    // `perhapsHandleReceived` drops (`Router.cpp:1801-1815`).
    let from_us = header.from.as_u32() == state::our_num();
    // Sender 0 is never a real node: C++ drops it at the interface
    // (`RadioLibInterface.cpp`, remote admin), and the packet history
    // would keep a fresh record for every copy.
    if header.from.as_u32() == u32::MAX
        || header.from.as_u32() == 0
        || (header.via_mqtt && state::ignore_mqtt())
        || (!from_us && header.hop_start.as_u8() < header.hop_limit.as_u8())
    {
        logln!("rx: invalid header from 0x{:08X}", header.from.as_u32());
        return Ok(());
    }

    // Two configured channels can share the 1-byte hash: C++
    // `perhapsDecode` tries every match (review ND-12).
    let candidates = state::channel_entries_for_hash(header.channel);

    // KNOWN_ONLY: an unknown sender is not decoded, only relayed opaquely.
    if crate::routing::relay_mode(&header) == RebroadcastMode::KnownOnly
        && !state::is_known_node(header.from.as_u32())
    {
        return handle_opaque(&header, frame, info, snr_q4, queue);
    }

    let pki_candidate = header.channel.as_u8() == 0
        && header.to == NodeNum::from_u32(state::our_num())
        && frame.len() > oximesh_mesh::packet::HEADER_LEN + oximesh_crypto::PKI_OVERHEAD;

    // PKI first for a hash-0 DM to us; when that fails, C++ falls through to
    // the channels (`Router.cpp` perhapsDecode).
    let pki = if pki_candidate {
        match (state::pki_identity(), pki_sender_key(header.from.as_u32())) {
            (None, _) => {
                logln!("rx: PKI packet but no local identity");
                None
            }
            (_, None) => {
                logln!("rx: PKI packet from unknown 0x{:08X}", header.from.as_u32());
                None
            }
            (Some(identity), Some((peer, proven))) => {
                match decode_frame_pki(frame, &identity, &peer) {
                    Ok((_, data)) if !proven && data.portnum != PortNum::KeyVerificationApp => {
                        logln!("rx: unproven key, only for key verification");
                        None
                    }
                    Ok(decoded) => Some(decoded),
                    Err(error) => {
                        logln!("rx: PKI decrypt failed: {error:?}");
                        None
                    }
                }
            }
        }
    } else {
        None
    };

    let mut channel = candidates.first().cloned();
    let (header, data, pki_used) = if let Some((header, data)) = pki {
        (header, data, true)
    } else {
        if candidates.is_empty() {
            logln!(
                "rx: unknown channel hash 0x{:02X} from 0x{:08X}",
                header.channel.as_u8(),
                header.from.as_u32()
            );
            return handle_opaque(&header, frame, info, snr_q4, queue);
        }
        // A wrong key decodes to garbage: C++ takes the first channel whose
        // decode gives a protobuf with a non-zero portnum.
        let mut decoded = None;
        for entry in &candidates {
            match decode_frame(frame, &entry.key) {
                Ok((header, data)) if data.portnum.0 != 0 => {
                    decoded = Some((header, data, entry.clone()));
                    break;
                }
                Ok(_) => {}
                Err(error) => logln!("rx: decode failed on slot {}: {error:?}", entry.index),
            }
        }
        let Some((header, data, entry)) = decoded else {
            return handle_opaque(&header, frame, info, snr_q4, queue);
        };
        channel = Some(entry);
        // C++ "Rejecting legacy DM": a text DM to us must be PKI encrypted,
        // or anyone with the channel key could send one as any node.
        // Licensed (ham) owners run unencrypted (review CR-05).
        if data.portnum == PortNum::TextMessageApp
            && header.to == NodeNum::from_u32(state::our_num())
            && !state::owner_is_licensed()
        {
            logln!("rx: legacy DM from 0x{:08X} rejected", header.from.as_u32());
            return handle_opaque(&header, frame, info, snr_q4, queue);
        }
        (header, data, false)
    };
    let channel_index = channel.as_ref().map(|entry| entry.index);
    let reply_key = channel
        .as_ref()
        .map(|entry| entry.key.clone())
        .unwrap_or_else(state::channel_key);

    if matches!(data.portnum, PortNum::TracerouteApp | PortNum::AdminApp) {
        logln!(
            "rx data: port={} req=0x{:08X} reply=0x{:08X} want_response={} pki={}",
            data.portnum.0,
            data.request_id,
            data.reply_id,
            data.want_response,
            pki_used
        );
    }

    let signature = signature_state(&header, &data, pki_used);
    let aead = channel.as_ref().is_some_and(|entry| entry.key.is_aead());
    if !signature_allowed(signature, aead) {
        logln!("rx: signature reject from 0x{:08X}", header.from.as_u32());
        return Ok(());
    }
    // C++ merges the bitfield's want_response after the signature check
    // (the signed bytes cover the field as sent).
    let mut data = data;
    if data
        .bitfield()
        .is_some_and(|bitfield| bitfield & BITFIELD_WANT_RESPONSE != 0)
    {
        data.want_response = true;
    }

    state::set_last_rx(state::LastRx {
        from: header.from.as_u32(),
        portnum: data.portnum.0 as u32,
        rssi_dbm,
        snr_q4: Some(snr_q4),
        frequency_error_hz: info.frequency_error_hz,
        coding_rate: info.coding_rate,
        hop_limit: header.hop_limit.as_u8(),
        hop_start: header.hop_start.as_u8(),
        relay_node: header.relay_node,
        pki: pki_used,
        via_mqtt: header.via_mqtt,
        ok_to_mqtt: data.bitfield().is_some_and(|bitfield| bitfield & 0x01 != 0),
        signature: match signature {
            SignatureState::Absent => None,
            SignatureState::Verified => Some(true),
            SignatureState::Unverified | SignatureState::Invalid | SignatureState::Malformed => {
                Some(false)
            }
        },
    });

    let now = oximesh_time::Millis::from_millis(state::now_ms());
    let epoch = state::epoch_now();
    let (from, id) = (header.from.as_u32(), header.id.as_u32());
    let sighting = state::history_sighting(&header);
    if sighting.seen {
        // Our own packet coming back already showed as an echo.
        if !from_us {
            crate::status_led::received_kind(crate::status_led::RxKind::Dupe);
        }
        return handle_duplicate(
            &header,
            frame,
            &data,
            channel.as_ref(),
            pki_used,
            snr_q4,
            sighting,
            (signature, info.coding_rate),
            queue,
            pending,
        );
    }
    if from == state::our_num() {
        return Ok(());
    }
    // Dispatch filters skip the modules and cancel a queued relay.
    record_traffic(
        &header,
        Some((&data, signature)),
        channel_index.unwrap_or(0) as u8,
        info.coding_rate,
        0,
    );
    // C++ `shouldSkipHandleForPostDecodeHop` (MESHTASTIC_PREHOP_DROP, on by
    // default): hop_start 0 without a bitfield is pre-2.3 firmware.
    if header.hop_start.as_u8() == 0 && data.bitfield().is_none() {
        note_rf_hear(&header);
        queue.cancel(from, id);
        logln!("rx: pre-hop drop from 0x{from:08X}");
        return Ok(());
    }
    if let Some(reason) = crate::firewall::ingress_drop(&header, &data, pki_used, channel_index) {
        queue.cancel(from, id);
        logln!(
            "rx: Nexus firewall {reason:?} dropped port {} from 0x{:08X}",
            data.portnum.0,
            from
        );
        return Ok(());
    }
    if crate::routing::relay_mode(&header) == RebroadcastMode::CorePortnumsOnly
        && !relay::is_core_port(data.portnum)
    {
        note_rf_hear(&header);
        queue.cancel(from, id);
        return Ok(());
    }
    // C++ `TrafficManagementModule`, before any other module: the brokers
    // still get the packet, the phone and the mesh do not.
    #[cfg(feature = "module-traffic-management")]
    if header.to != NodeNum::from_u32(state::our_num()) {
        if let Some(reason) = crate::traffic_management::check(&header, &data, channel_index) {
            note_rf_hear(&header);
            queue.cancel(from, id);
            uplink(
                frame,
                &data,
                channel_index,
                pki_used,
                rx_meta(snr_q4, rssi_dbm),
            );
            logln!("traffic: {reason:?} dropped id=0x{id:08X} from 0x{from:08X}");
            return Ok(());
        }
    }

    #[cfg(feature = "module-neighbor-info-rx")]
    if !rx_from_mqtt() && !header.via_mqtt {
        crate::neighbor_info::on_packet(&header, &data, snr_q4);
    }

    // Store & Forward keeps the texts of others too. A request with PKI has
    // no channel, which counts as the primary one.
    #[cfg(feature = "module-store-forward")]
    let stored = crate::store_forward::on_packet(&header, &data, channel_index.unwrap_or(0));

    // C++ `wantPacket` -> `noteTierRequest`, before anything answers.
    crate::tier_radio::note_request(&header, &data, rx_sf_tier());

    let for_us = header.to.is_broadcast() || header.to == NodeNum::from_u32(state::our_num());
    if !for_us {
        record_node(
            &header,
            &data,
            now,
            epoch,
            snr_q4,
            channel_index.unwrap_or(0) as u8,
            signature == SignatureState::Verified,
        );
    }
    if for_us {
        let rx = Received {
            info,
            header: &header,
            data: &data,
            channel_index,
            reply_key: &reply_key,
            pki_used,
            signature,
            rssi_dbm,
            snr_q4,
        };
        observe(&rx, pending, queue, modules);
        #[cfg(feature = "radio-ota")]
        if data.portnum.0 == crate::ota_update::PORT {
            crate::ota_update::from_radio(
                header.from.as_u32(),
                channel_index.unwrap_or(0) as u8,
                &data.payload,
            );
        }
        nexus_text(&rx, queue)?;
        routing_feedback(&rx, queue, pending);
        let replied = answer_requests(&rx, queue, pending)?;
        #[cfg(feature = "module-store-forward")]
        let replied = replied || stored;
        ack_unless_replied(&rx, replied, queue, pending)?;
    }

    let traceroute = data.portnum == PortNum::TracerouteApp && !pki_used;
    let with_our_hop = cfg!(feature = "mqtt-traceroute-hop")
        && traceroute
        && uplink_traceroute(
            frame,
            &header,
            &data,
            channel_index,
            &reply_key,
            rx_meta(snr_q4, rssi_dbm),
        );
    if !with_our_hop {
        uplink(
            frame,
            &data,
            channel_index,
            pki_used,
            rx_meta(snr_q4, rssi_dbm),
        );
    }
    sniff_reply(&header, &data, queue, pending);
    if relay::may_relay(&header, state::our_num(), crate::routing::relays(&header)) {
        relay_decoded(
            &header,
            frame,
            &data,
            channel.as_ref(),
            pki_used,
            snr_q4,
            queue,
            pending,
        )?;
    }
    Ok(())
}

/// Hands a decoded packet to the brokers.
fn uplink(
    frame: &[u8],
    data: &Data,
    channel_index: Option<usize>,
    pki: bool,
    rx: crate::rx_meta::RxMeta,
) {
    let covered = crate::mqtt::uplink(&crate::mqtt::Uplink {
        frame,
        data: Some(data),
        channel_index,
        pki,
        rx,
    });
    if !rx_from_mqtt() {
        crate::mqtt::uplink_raw(frame, rx, covered);
    }
}

/// The brokers get a traceroute with our hop in it, as the mesh does (C++
/// `Router::handleReceived`); the raw uplink stays as heard. False when it
/// could not be made: the original goes out then.
#[inline(never)]
fn uplink_traceroute(
    frame: &[u8],
    header: &PacketHeader,
    data: &Data,
    channel_index: Option<usize>,
    key: &oximesh_crypto::ChannelKey,
    rx: crate::rx_meta::RxMeta,
) -> bool {
    if !crate::mqtt::enabled() {
        return false;
    }
    let Ok(mut route) = decode_route_discovery(data) else {
        return false;
    };
    let our_num = state::our_num();
    add_trace_hop(
        &mut route,
        data.request_id == 0,
        hops_taken(header),
        (header.to.as_u32() != our_num).then_some(our_num),
        rx.snr_q4,
    );
    let mut updated = data.clone();
    let mut sealed = [0u8; 255];
    if encode_route_discovery(&route, &mut updated).is_err() {
        return false;
    }
    let Ok(len) = encode_frame(header, &updated, key, &mut sealed) else {
        return false;
    };
    let covered = crate::mqtt::uplink(&crate::mqtt::Uplink {
        frame: &sealed[..len],
        data: Some(&updated),
        channel_index,
        pki: false,
        rx,
    });
    if !rx_from_mqtt() {
        crate::mqtt::uplink_raw(frame, rx, covered);
    }
    true
}

/// What the receive path knows about a decoded packet for us (to us or
/// broadcast), shared by the steps of [`handle_received`].
#[derive(Clone, Copy)]
struct Received<'a> {
    info: &'a oximesh_radio::RxInfo,
    header: &'a PacketHeader,
    data: &'a Data,
    channel_index: Option<usize>,
    reply_key: &'a oximesh_crypto::ChannelKey,
    pki_used: bool,
    signature: SignatureState,
    rssi_dbm: i16,
    snr_q4: i16,
}

/// Step 1: what the node learns from the packet. The phone gets it, the
/// NodeDB and Zero-Hop learn from it, then the Nexus watchers (favourites,
/// alerts, TRACE), the modules and DM forwarding.
fn observe(
    rx: &Received<'_>,
    pending: &mut PendingAcks,
    queue: &mut TxQueue,
    modules: &mut ModuleBus<MODULE_SLOTS>,
) {
    let now = oximesh_time::Millis::from_millis(state::now_ms());
    let epoch = state::epoch_now();
    let Received {
        info,
        header,
        data,
        channel_index,
        pki_used,
        signature,
        rssi_dbm,
        snr_q4,
        ..
    } = *rx;
    let ack_status = ack_status_for(header, data, pending);
    deliver_to_phone(
        header,
        data,
        rssi_dbm,
        snr_q4,
        channel_index.unwrap_or(0) as u8,
        ack_status,
        pki_used
            .then(|| state::peer_public_key(header.from.as_u32()))
            .flatten(),
    );
    record_node(
        header,
        data,
        now,
        epoch,
        snr_q4,
        channel_index.unwrap_or(0) as u8,
        signature == SignatureState::Verified,
    );
    routing::learn_zero_hop(header, data.portnum, rx_from_mqtt());
    // C++ NodeDB::updateFrom: RF-origin packets only; an unknown hop
    // count counts as a neighbour.
    if !rx_from_mqtt() && !header.via_mqtt && header.from.as_u32() != state::our_num() {
        crate::hop_scaling::sample(header.from.as_u32(), hops_taken(header).unwrap_or(0));
    }
    crate::nexus::security::auto_favourite(header, data, channel_index);
    crate::nexus::alerts::on_packet(
        header,
        data,
        channel_index.unwrap_or(0) as u8,
        &crate::nexus::alerts::Signal {
            rssi_dbm,
            snr_q4,
            frequency_error_hz: info.frequency_error_hz,
            coding_rate: info.coding_rate,
        },
    );
    crate::nexus::trace::on_packet(header, data, snr_q4, rssi_dbm, info.frequency_error_hz);

    #[cfg(feature = "module-waypoint")]
    crate::waypoints::on_packet(header.from.as_u32(), data);
    #[cfg(feature = "module-serial")]
    crate::serial_module::on_packet(header.from.as_u32(), data, rx.channel_index);

    let to_us = header.to == NodeNum::from_u32(state::our_num());
    let ingress = Ingress {
        channel: channel_index.unwrap_or(0) as u8,
        from: header.from.as_u32(),
        to: header.to.as_u32(),
        data,
        rssi_dbm,
        snr_q4: Some(snr_q4),
        now_ms: state::now_ms(),
        to_us,
        muted: state::muted_for_packet(header.from.as_u32(), to_us, channel_index.unwrap_or(0)),
    };
    let mut sink = RadioModuleSink { queue };
    let _ = modules.dispatch(&ingress, &mut sink);
    if data.portnum == PortNum::TextMessageApp && header.to == NodeNum::from_u32(state::our_num()) {
        crate::nexus::forward_dm(header, data.payload.as_slice(), snr_q4, rssi_dbm);
    }
}

/// Step 2: texts the Nexus layer answers: the emoji triggers, the public
/// ping responder and console commands.
fn nexus_text(rx: &Received<'_>, queue: &mut TxQueue) -> Result<(), oximesh_radio::RadioError> {
    let Received {
        info,
        header,
        data,
        channel_index,
        reply_key,
        pki_used,
        signature,
        rssi_dbm,
        snr_q4,
        ..
    } = *rx;
    if data.portnum == PortNum::TextMessageApp && data.payload.len() > 2 {
        let text = data.payload.as_slice();
        // C++ emoji triggers on Nexus channels: 🐱/🙂 answer with RSSI,
        // 🤖 with the hops as a reaction.
        if let Some(index) = channel_index.filter(|&index| state::is_nexus_channel(index)) {
            if !pki_used {
                nexus_emoji(queue, header, data, index, reply_key, signature)?;
            }
        }
        crate::nexus::ping::on_text(
            header,
            text,
            &crate::nexus::ping::Rx {
                channel: channel_index.unwrap_or(0) as u8,
                rssi_dbm,
                snr_q4,
                frequency_error_hz: info.frequency_error_hz,
                coding_rate: info.coding_rate,
                signature: match signature {
                    SignatureState::Absent => None,
                    SignatureState::Verified => Some(true),
                    _ => Some(false),
                },
            },
        );
    }

    // Commands on a Nexus channel, or sent to us as a DM (C++ checks
    // both; a DM needs ALLOW_DM and a trusted key).
    if data.portnum == PortNum::TextMessageApp {
        let nexus_channel = !pki_used && channel_index.is_some_and(state::is_nexus_channel);
        if nexus_channel || header.to == NodeNum::from_u32(state::our_num()) {
            let auth = CommandAuth {
                nexus_channel,
                signature,
                dm_key: pki_used
                    .then(|| state::peer_public_key(header.from.as_u32()))
                    .flatten(),
            };
            handle_mesh_command(
                queue,
                header,
                data,
                channel_index.unwrap_or(0),
                reply_key,
                &auth,
            )?;
        }
    }
    Ok(())
}

/// Step 3: routing answers to our own requests (ACK, NAK) settle the
/// pending retries; a NAK for our key sends our NodeInfo.
fn routing_feedback(rx: &Received<'_>, queue: &mut TxQueue, pending: &mut PendingAcks) {
    let Received {
        header,
        data,
        reply_key,
        ..
    } = *rx;
    if header.to == NodeNum::from_u32(state::our_num()) && data.portnum == PortNum::RoutingApp {
        if let Ok(routing) = decode_routing(data) {
            match routing.r#variant {
                Some(Routing_::Variant::ErrorReason(Routing_::Error::None)) => {
                    pending.ack(header.from.as_u32(), data.request_id);
                    state::record_route_success(header.from.as_u32());
                }
                Some(Routing_::Variant::ErrorReason(error)) => {
                    pending.nak(header.from.as_u32(), data.request_id);
                    // They lack our key: send them our NodeInfo.
                    if error == Routing_::Error::PkiUnknownPubkey && state::pki_identity().is_some()
                    {
                        let _ = send_node_info_to(
                            queue,
                            reply_key,
                            header.from,
                            header.channel,
                            false,
                            None,
                        );
                    }
                }
                Some(_) | None => {}
            }
        }
    } else if header.to == NodeNum::from_u32(state::our_num()) && data.request_id != 0 {
        // A reply acknowledges the request too.
        pending.ack(header.from.as_u32(), data.request_id);
        state::record_route_success(header.from.as_u32());
    }
}

/// Step 4: the requests this node answers (position, neighbour info,
/// NodeInfo, telemetry, traceroute, remote admin), or the C++ NO_RESPONSE
/// NAK. True when something was sent back.
fn answer_requests(
    rx: &Received<'_>,
    queue: &mut TxQueue,
    pending: &mut PendingAcks,
) -> Result<bool, oximesh_radio::RadioError> {
    let Received {
        header,
        data,
        reply_key,
        pki_used,
        snr_q4,
        ..
    } = *rx;
    let mut replied = false;
    let mut position_throttled = false;
    if data.portnum == PortNum::PositionApp
        && data.want_response
        && header.from.as_u32() != state::our_num()
    {
        let now = state::now_ms();
        let last = POSITION_LAST_REPLY_MS.load(Ordering::Relaxed);
        if last != 0 && now.wrapping_sub(last) < 3 * 60 * 1000 {
            position_throttled = true;
        } else {
            // C++ `allocReply`: the answer goes on the channel that shares
            // positions, cut to its precision; none when no channel does.
            let channels = state::channels().channels;
            let target = crate::position::position_channel(&channels)
                .and_then(state::channel_entry_for_index);
            if let (Some(position), Some(entry)) = (state::last_position(), target) {
                let mut reply = Data::default();
                let precision = crate::position::precision_for_channel(&channels, entry.index);
                let mut request = *header;
                // A PKI request is answered with PKI as before.
                let key = if pki_used {
                    reply_key
                } else {
                    request.channel = entry.hash;
                    &entry.key
                };
                if encode_position(&position, &mut reply).is_ok()
                    && crate::position::cut_data(&mut reply, precision)
                    && send_position_to(queue, key, &request, reply).is_ok()
                {
                    POSITION_LAST_REPLY_MS.store(now, Ordering::Relaxed);
                    replied = true;
                }
            }
        }
    }

    #[cfg(feature = "module-neighbor-info")]
    if data.portnum == PortNum::NeighborinfoApp
        && data.want_response
        && header.from.as_u32() != state::our_num()
        && state::neighbor_info_settings().is_some()
    {
        let now = state::now_ms();
        let last = NEIGHBOR_INFO_LAST_REPLY_MS.load(Ordering::Relaxed);
        if last == 0 || now.wrapping_sub(last) >= 3 * 60 * 1000 {
            let info = build_neighbor_info();
            if !info.neighbors.is_empty() {
                let mut reply = Data::default();
                if encode_neighbor_info(&info, &mut reply).is_ok() {
                    reply.set_request_id(header.id.as_u32());
                    if send_data(queue, reply_key, &reply_header(header), &reply, false).is_ok() {
                        NEIGHBOR_INFO_LAST_REPLY_MS.store(now, Ordering::Relaxed);
                        replied = true;
                    }
                }
            }
        }
    }

    // A deliberate no-answer (throttles): no NO_RESPONSE NAK either.
    let mut ignored = false;
    if data.portnum == PortNum::NodeinfoApp
        && data.want_response
        && header.from.as_u32() != state::our_num()
    {
        if nodeinfo_reply_allowed(header.from.as_u32()) {
            replied |= send_node_info_to(
                queue,
                reply_key,
                header.from,
                header.channel,
                false,
                Some(header),
            )
            .is_ok();
        } else {
            ignored = true;
        }
    }

    #[cfg(feature = "module-key-verification")]
    if header.to.as_u32() == state::our_num() {
        let channel = rx.channel_index.unwrap_or(0);
        replied |= crate::key_verification::on_packet(header, data, channel, pki_used);
    }

    #[cfg(feature = "module-remote-hardware")]
    if !pki_used {
        let answer = rx
            .channel_index
            .and_then(|channel| crate::remote_hardware::on_packet(data, channel));
        if let Some(mut reply) = answer {
            reply.set_request_id(header.id.as_u32());
            replied |= send_data(queue, reply_key, &reply_header(header), &reply, false).is_ok();
        }
    }

    if data.portnum == PortNum::TelemetryApp
        && data.want_response
        && header.from.as_u32() != state::our_num()
    {
        match telemetry_answer(header, data) {
            TelemetryAnswer::Reply(telemetry) => {
                let mut reply = Data::default();
                reply.set_request_id(header.id.as_u32());
                replied |= encode_telemetry(&telemetry, &mut reply).is_ok()
                    && send_data(queue, reply_key, &reply_header(header), &reply, false).is_ok();
            }
            TelemetryAnswer::Ignore => ignored = true,
            TelemetryAnswer::Nothing => {}
        }
    }

    if data.portnum == PortNum::TracerouteApp
        && data.want_response
        && header.to == NodeNum::from_u32(state::our_num())
    {
        if let Ok(mut route) = decode_route_discovery(data) {
            // The destination adds only its SNR (C++ appendMyIDandSNR).
            add_trace_hop(&mut route, true, hops_taken(header), None, snr_q4);
            let mut reply = Data::default();
            if encode_route_discovery(&route, &mut reply).is_ok() {
                reply.set_request_id(header.id.as_u32());
                reply.set_want_response(false);
                send_data(queue, reply_key, &reply_header(header), &reply, false)?;
                replied = true;
                logln!("traceroute: replied to 0x{:08X}", header.from.as_u32());
            }
        }
    }

    if pki_used && data.portnum == PortNum::AdminApp {
        match state::peer_public_key(header.from.as_u32()) {
            // C++ isAuthorizedAdmin: an admin key, a Nexus master key or
            // an SKEY slot (review H-08).
            Some(peer) if crate::nexus::security::is_authorized_admin(&peer) => {
                let request = MeshPacket {
                    r#from: header.from.as_u32(),
                    r#to: header.to.as_u32(),
                    r#channel: header.channel.as_u8(),
                    r#id: header.id.as_u32(),
                    r#want_ack: header.want_ack,
                    r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data.clone())),
                    ..MeshPacket::default()
                };
                let reply = crate::admin::handle(&request);
                let refusal = reply.as_ref().and_then(routing_error_in);
                pending.note_outcome(header.from.as_u32(), header.id.as_u32(), refusal);
                if let Some(mut reply) = reply {
                    if reply.hop_limit == 0 {
                        reply.hop_limit = state::hop_limit();
                    }
                    state::queue_phone_packet(reply.clone());
                    send_phone_packet(reply, pending, queue)?;
                    replied = true;
                }
            }
            Some(_) => logln!(
                "admin: rejected remote admin from unauthorized 0x{:08X}",
                header.from.as_u32()
            ),
            None => logln!("admin: remote admin without a known key"),
        }
    }
    // Admin we do not take is refused with a NAK: with a plain ACK the
    // sender's app would show the change as made (Meshtastic 2.8.3).
    if data.portnum == PortNum::AdminApp
        && !replied
        && header.to == NodeNum::from_u32(state::our_num())
        && (header.want_ack || data.want_response)
    {
        let authorized = pki_used
            && state::peer_public_key(header.from.as_u32())
                .is_some_and(|peer| crate::nexus::security::is_authorized_admin(&peer));
        if !authorized && crate::admin::needs_authority(data) {
            let error = if pki_used {
                Routing_::Error::AdminPublicKeyUnauthorized
            } else {
                Routing_::Error::NotAuthorized
            };
            pending.note_outcome(header.from.as_u32(), header.id.as_u32(), Some(error));
            send_ack_or_nak(
                queue, pending, header, data, reply_key, pki_used, None, error,
            )?;
            replied = true;
        }
    }

    // `MeshModule::callModules`: a request nobody answered gets
    // NO_RESPONSE. Only for the request ports OxiMesh answers.
    let answered_port = matches!(
        data.portnum,
        PortNum::PositionApp | PortNum::NodeinfoApp | PortNum::TelemetryApp
    );
    if answered_port
        && data.want_response
        && header.from.as_u32() != state::our_num()
        && !replied
        && !ignored
        && !position_throttled
    {
        let nak = nak_data(header.id.as_u32(), Routing_::Error::NoResponse);
        let reply = PacketHeader {
            want_ack: false,
            ..reply_header(header)
        };
        send_data(queue, reply_key, &reply, &nak, false)?;
        replied = true;
    }
    Ok(replied)
}

/// The error in a routing reply, `None` for any other packet.
fn routing_error_in(packet: &MeshPacket) -> Option<Routing_::Error> {
    let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
        return None;
    };
    match decode_routing(data).ok()?.variant {
        Some(Routing_::Variant::ErrorReason(error)) if error != Routing_::Error::None => {
            Some(error)
        }
        _ => None,
    }
}

/// Step 5: the ACK, when the packet was for us and nothing replied.
fn ack_unless_replied(
    rx: &Received<'_>,
    replied: bool,
    queue: &mut TxQueue,
    pending: &mut PendingAcks,
) -> Result<(), oximesh_radio::RadioError> {
    let Received {
        header,
        data,
        reply_key,
        pki_used,
        ..
    } = *rx;
    // `ReliableRouter::sniffReceived`: the destination ACKs, unless a
    // module already replied (the reply is the ACK).
    let to_us = header.to == NodeNum::from_u32(state::our_num());
    if to_us && !replied {
        let is_text = matches!(
            data.portnum,
            PortNum::TextMessageApp | PortNum::TextMessageCompressedApp
        );
        let ack_or_reply = data.request_id != 0 || data.reply_id != 0;
        if header.want_ack {
            if is_text || !ack_or_reply {
                send_ack(queue, pending, header, data, reply_key, pki_used, None)?;
            } else if relay::hops_away(header) == Some(0) || header.next_hop != 0 {
                send_ack(queue, pending, header, data, reply_key, pki_used, Some(0))?;
            }
        } else if header.next_hop == state::our_byte() && header.hop_limit.as_u8() > 0 {
            // Stops the previous hop's retries.
            send_ack(queue, pending, header, data, reply_key, pki_used, Some(0))?;
        }
    }
    Ok(())
}

/// A copy of a packet we already know (`FloodingRouter` / `NextHopRouter`
/// `shouldFilterReceived`): a better copy replaces our queued relay, an
/// originator's retransmission or a fallback flood is relayed again, and
/// anything else may cancel our queued relay.
#[allow(clippy::too_many_arguments)]
fn handle_duplicate(
    header: &PacketHeader,
    frame: &[u8],
    data: &Data,
    channel: Option<&oximesh_mesh::ChannelEntry>,
    pki_used: bool,
    snr_q4: i16,
    sighting: relay::Sighting,
    // Signature state and RX coding rate, for the traffic counters.
    (signature, coding_rate): (SignatureState, Option<u8>),
    queue: &mut TxQueue,
    pending: &mut PendingAcks,
) -> Result<(), oximesh_radio::RadioError> {
    let (from, id) = (header.from.as_u32(), header.id.as_u32());
    let from_us = from == state::our_num();
    let hop_limit = header.hop_limit.as_u8();
    let relay_again = |queue: &mut TxQueue,
                       pending: &mut PendingAcks|
     -> Result<bool, oximesh_radio::RadioError> {
        let channel_index = channel.map(|entry| entry.index);
        record_traffic(
            header,
            Some((data, signature)),
            channel_index.unwrap_or(0) as u8,
            coding_rate,
            0,
        );
        if crate::firewall::ingress_drop(header, data, pki_used, channel_index).is_some()
            || !relay::may_relay(header, state::our_num(), crate::routing::relays(header))
        {
            return Ok(false);
        }
        relay_decoded(
            header, frame, data, channel, pki_used, snr_q4, queue, pending,
        )
    };

    // `perhapsHandleUpgradedPacket`: more hops left than our queued copy.
    if sighting.upgraded && !from_us && crate::routing::relays(header) && hop_limit > 0 {
        if queue.cancel_lower_hop(from, id, hop_limit) {
            state::PACKETS_RX_DUPE.fetch_add(1, Ordering::Relaxed);
            relay_again(queue, pending)?;
            return Ok(());
        }
    } else if sighting.upgraded && from_us {
        return Ok(());
    }

    state::PACKETS_RX_DUPE.fetch_add(1, Ordering::Relaxed);
    if from_us {
        return Ok(());
    }
    let originator_retransmit =
        header.hop_start.as_u8() > 0 && header.hop_start.as_u8() == hop_limit;
    if header.to.is_broadcast() {
        if originator_retransmit && !queue.contains(from, id) {
            relay_again(queue, pending)?;
        } else {
            cancel_duplicate(header, data.portnum, queue);
        }
    } else if sighting.fallback && !queue.contains(from, id) {
        pending.stop(from, id);
        relay_again(queue, pending)?;
    } else if relay::hops_away(header) == Some(0) && !queue.contains(from, id) {
        // The originator retransmits: relay again, or re-ACK if it was for us.
        pending.stop(from, id);
        let relayed = relay_again(queue, pending)?;
        let to_us = header.to == NodeNum::from_u32(state::our_num());
        if !relayed && to_us && header.want_ack {
            // A PKI DM (channel hash 0) usually matches no channel: the ACK
            // then goes on the primary key, as for the first copy (review
            // H-10; C++ NextHopRouter re-ACKs every repeated DM to us).
            let key = channel
                .map(|entry| entry.key.clone())
                .unwrap_or_else(state::channel_key);
            // The answer the first copy got: the NAK if we refused it.
            let error = pending.outcome(from, id);
            send_ack_or_nak(queue, pending, header, data, &key, pki_used, Some(0), error)?;
        }
    } else {
        // Any LoRa copy of a packet we retry shows it moved on.
        if !rx_from_mqtt() {
            pending.stop(from, id);
        }
        if !sighting.we_were_next_hop {
            cancel_duplicate(header, data.portnum, queue);
        }
    }
    Ok(())
}

/// `perhapsCancelDupe`.
fn cancel_duplicate(header: &PacketHeader, port: PortNum, queue: &mut TxQueue) {
    // Only a copy heard on LoRa shows that someone else relayed it.
    if rx_from_mqtt() {
        return;
    }
    let (from, id) = (header.from.as_u32(), header.id.as_u32());
    let sf = rx_sf_tier() & 0x0F;
    let mut late = crate::routing::moves_to_late_window(header);
    if crate::routing::may_cancel(header, port) && queue.contains(from, id) {
        if crate::routing::fills_in_late(header) {
            late = true;
        } else if queue.note_dupe(from, id, sf, crate::routing::dupes_to_cancel(port)) {
            // A BRIDGE copy for the other SF still goes out.
            if !queue.contains(from, id) {
                state::history_forget_our_relay(from, id);
            }
            state::PACKETS_RELAY_CANCELED.fetch_add(1, Ordering::Relaxed);
            logln!("relay: cancelled id=0x{:08X}, heard another relay", id);
        }
    }
    if late {
        queue.move_to_late_window(from, id, sf, |source| match source {
            TxSource::Relay { snr_q4, .. } => crate::routing::late_delay_ms(snr_q4),
            TxSource::Local => crate::routing::late_delay_ms(0),
        });
    }
}

/// `sniffReceived` for an ACK or reply that is not for us: drop our queued
/// relay of the original DM and learn the next hop toward its sender.
fn sniff_reply(header: &PacketHeader, data: &Data, queue: &mut TxQueue, pending: &mut PendingAcks) {
    let original = if data.request_id != 0 {
        data.request_id
    } else {
        data.reply_id
    };
    if original == 0 || header.from.as_u32() == 0 {
        return;
    }
    let to_us = header.to == NodeNum::from_u32(state::our_num());
    if !to_us && !header.to.is_broadcast() {
        if queue.cancel(header.to.as_u32(), original) {
            state::history_forget_our_relay(header.to.as_u32(), original);
        }
        pending.stop(header.to.as_u32(), original);
    }
    // Learn: the ACK's relayer also relayed the original, or the ACK came
    // straight from its sender and we were the only relayer
    // (`NextHopRouter.cpp:199-257`).
    let check = state::history_relayers(header.to.as_u32(), original, header.relay_node);
    let learn = (check.we_relayed && check.relayer_relayed)
        || (relay::hops_away(header) == Some(0) && check.we_were_sole_relayer);
    if learn && state::resolve_relay_byte(header.relay_node).is_some() {
        state::learn_next_hop(header.from.as_u32(), header.relay_node);
    }
}

/// What a telemetry module answers to a request. Short-lived, so the
/// 248-byte reply variant is fine on the stack.
#[allow(clippy::large_enum_variant)]
enum TelemetryAnswer {
    Reply(oximesh_proto::meshtastic::Telemetry),
    /// `ignoreRequest`: no reply and no NAK.
    Ignore,
    /// No module answers (a NO_RESPONSE NAK follows).
    Nothing,
}

/// `DeviceTelemetry` / `EnvironmentTelemetry` / `PowerTelemetry`
/// `allocReply`: each answers its own variant. A multi-hop broadcast
/// request is only answered by SENSOR, ROUTER and ROUTER_LATE.
fn telemetry_answer(request: &PacketHeader, data: &Data) -> TelemetryAnswer {
    let multi_hop_broadcast =
        request.to.is_broadcast() && request.hop_limit.as_u8() < request.hop_start.as_u8();
    let answers_far = matches!(
        crate::routing::role(),
        Role::Sensor | Role::Router | Role::RouterLate
    );
    if multi_hop_broadcast && !answers_far {
        return TelemetryAnswer::Ignore;
    }
    let Ok(asked) = decode_telemetry(data) else {
        return TelemetryAnswer::Nothing;
    };
    asked
        .variant
        .as_ref()
        .and_then(crate::local_delivery::telemetry_reply)
        .map_or(TelemetryAnswer::Nothing, TelemetryAnswer::Reply)
}

/// When we last sent our NodeInfo, for the reply throttle.
static NODEINFO_LAST_TX_MS: AtomicU32 = AtomicU32::new(0);

/// NodeInfo requesters heard recently: `(node, uptime seconds)`, oldest first.
static NODEINFO_REQUESTERS: critical_section::Mutex<
    core::cell::RefCell<heapless::Vec<(u32, u32), 16>>,
> = critical_section::Mutex::new(core::cell::RefCell::new(heapless::Vec::new()));

/// `NodeInfoModule` reply throttles: not to a requester heard within 12 h,
/// not at 40 % channel use or more, and not within 30 min of our last
/// NodeInfo. Records the requester. (C++ stretches the 30 min with more than
/// 40 nodes online on client roles; not modelled.)
fn nodeinfo_reply_allowed(requester: u32) -> bool {
    const SUPPRESS_SECS: u32 = 12 * 60 * 60;
    const INTERVAL_MS: u32 = 30 * 60 * 1000;
    let now_secs = (state::now_ms64() / 1000) as u32;
    let heard_recently = critical_section::with(|cs| {
        let mut requesters = NODEINFO_REQUESTERS.borrow(cs).borrow_mut();
        let previous = requesters
            .iter()
            .position(|&(node, _)| node == requester)
            .map(|index| requesters.remove(index).1);
        if requesters.is_full() {
            requesters.remove(0);
        }
        let _ = requesters.push((requester, now_secs));
        previous.is_some_and(|at| now_secs.wrapping_sub(at) < SUPPRESS_SECS)
    });
    if heard_recently || !airtime::channel_util_allows(false) {
        return false;
    }
    let last = NODEINFO_LAST_TX_MS.load(Ordering::Relaxed);
    last == 0 || state::now_ms().wrapping_sub(last) >= INTERVAL_MS
}

/// C++ `getHopLimitForResponse`: two hops more than the request used, up
/// to our hop limit; 0 for pre-2.3 senders.
fn hop_limit_for_response(request: &PacketHeader) -> u8 {
    let limit = state::hop_limit();
    match relay::hops_away(request) {
        Some(used) if used > limit => used,
        _ if request.hop_start.as_u8() == 0 => 0,
        Some(used) if used + 2 < limit => used + 2,
        _ => limit,
    }
}

/// ACKs `request` (`allocAckNak`). `hops` forces a hop limit (0 for the
/// 0-hop ACKs). A text DM's ACK asks for an ACK itself and is retried.
#[allow(clippy::too_many_arguments)]
fn send_ack(
    queue: &mut TxQueue,
    pending: &mut PendingAcks,
    request: &PacketHeader,
    request_data: &Data,
    key: &oximesh_crypto::ChannelKey,
    pki_used: bool,
    hops: Option<u8>,
) -> Result<(), oximesh_radio::RadioError> {
    send_ack_or_nak(
        queue,
        pending,
        request,
        request_data,
        key,
        pki_used,
        hops,
        Routing_::Error::None,
    )
}

/// The routing reply to a request: an ACK for `Error::None`, else a NAK.
#[allow(clippy::too_many_arguments)]
fn send_ack_or_nak(
    queue: &mut TxQueue,
    pending: &mut PendingAcks,
    request: &PacketHeader,
    request_data: &Data,
    key: &oximesh_crypto::ChannelKey,
    pki_used: bool,
    hops: Option<u8>,
    error: Routing_::Error,
) -> Result<(), oximesh_radio::RadioError> {
    let hop_limit = hops.unwrap_or_else(|| hop_limit_for_response(request));
    let reliable = hops.is_none()
        && matches!(
            request_data.portnum,
            PortNum::TextMessageApp | PortNum::TextMessageCompressedApp
        );
    let mut ack = nak_data(request.id.as_u32(), error);
    if error == Routing_::Error::None {
        attach_ack_proof(&mut ack, request.from.as_u32());
    }
    let reply = PacketHeader {
        to: request.from,
        ..*request
    };
    if crate::firewall::egress_drop(&reply, &ack, key).is_some() {
        return Ok(());
    }
    let id = state::next_packet_id();
    let mut header = PacketHeader {
        to: request.from,
        from: NodeNum::from_u32(state::our_num()),
        id: PacketId::from_u32(id),
        hop_limit: HopLimit::new(hop_limit).expect("valid hop limit"),
        hop_start: HopStart::new(hop_limit).expect("valid hop start"),
        channel: request.channel,
        next_hop: state::next_hop_for(request.from.as_u32()).unwrap_or(0),
        relay_node: state::our_byte(),
        want_ack: reliable,
        via_mqtt: false,
    };
    routing::apply_hop_masks(
        &mut header,
        routing::channel_slot(request.channel),
        Some(PortNum::RoutingApp),
    );
    let mut frame = [0u8; 255];
    let peer = pki_used.then(|| pki_peer(request.from)).flatten();
    let len = seal_frame(&mut header, &mut ack, key, peer.as_ref(), false, &mut frame)?;
    queue.push(&frame[..len], TxSource::Local, relay::priority::ACK);
    if reliable {
        pending.add(request.from.as_u32(), id, &frame[..len], false);
    }
    Ok(())
}

/// Queues our relay of a decoded packet (`perhapsRebroadcast`). Returns
/// false when it could not be built.
#[allow(clippy::too_many_arguments)]
fn relay_decoded(
    header: &PacketHeader,
    frame: &[u8],
    data: &Data,
    channel: Option<&oximesh_mesh::ChannelEntry>,
    pki_used: bool,
    snr_q4: i16,
    queue: &mut TxQueue,
    pending: &mut PendingAcks,
) -> Result<bool, oximesh_radio::RadioError> {
    let mut relayed_header = *header;
    let role = crate::routing::relay_role(header);
    if relay::decrements_hop_limit(
        header,
        role,
        crate::routing::hop_keep(header, Some(data.portnum)),
    ) {
        relayed_header.hop_limit = header.hop_limit.decrement();
    }
    relayed_header.relay_node = state::our_byte();
    // We are the designated next hop: pick ours toward the destination.
    if header.next_hop != 0 {
        relayed_header.next_hop = state::next_hop_for(header.to.as_u32()).unwrap_or(0);
    }

    let mut relayed = [0u8; 255];
    let mut len = None;
    // Traceroute relays append their own hop. This is the one relay path
    // that rewrites the encrypted payload, so it re-encodes with the
    // channel key after changing RouteDiscovery.
    if data.portnum == PortNum::TracerouteApp && !pki_used {
        if let (Some(entry), Ok(mut route)) = (channel, decode_route_discovery(data)) {
            // A request's path, or a response's way back (C++).
            let towards = data.request_id == 0;
            add_trace_hop(
                &mut route,
                towards,
                hops_taken(header),
                Some(state::our_num()),
                snr_q4,
            );
            {
                let mut updated = data.clone();
                if encode_route_discovery(&route, &mut updated).is_ok() {
                    len = encode_frame(&relayed_header, &updated, &entry.key, &mut relayed).ok();
                }
            }
        }
    }
    let len = match len {
        Some(len) => len,
        None => {
            let Ok(len) = replace_header(frame, &relayed_header, &mut relayed) else {
                return Ok(false);
            };
            len
        }
    };
    let priority = relay::priority_for(
        Some(data.portnum),
        data.request_id != 0,
        data.want_response,
        header.want_ack,
    );
    // Nexus 2.8.301: a damaged copy that arrived first may be queued as an
    // opaque relay (relays are deduplicated, so a queued frame with this id
    // is that copy). One relay per packet: drop it for the intact one.
    if queue.cancel(header.from.as_u32(), header.id.as_u32()) {
        logln!(
            "relay: dropped the queued opaque copy of 0x{:08X}, the intact packet arrived",
            header.id.as_u32()
        );
    }
    state::history_sighting(&relayed_header);
    queue.push(&relayed[..len], relay_source(snr_q4), priority);
    // As designated next hop we retry the hop until we hear it move on.
    if relayed_header.next_hop != 0 && (relayed_header.hop_limit.as_u8() > 0 || header.want_ack) {
        pending.add_hop(
            header.from.as_u32(),
            header.to.as_u32(),
            header.id.as_u32(),
            &relayed[..len],
            rx_sf_tier() & 0x0F,
        );
    }
    logln!(
        "relay: from=0x{:08X} id=0x{:08X} hops {}->{}",
        header.from.as_u32(),
        header.id.as_u32(),
        header.hop_limit.as_u8(),
        relayed_header.hop_limit.as_u8()
    );
    Ok(true)
}

/// RSSI, SNR (quarter-dB), frequency error and header coding rate of the
/// frame being handled.
type RxSignal = (i16, i16, Option<i32>, Option<u8>);
static RX_SIGNAL: critical_section::Mutex<core::cell::Cell<RxSignal>> =
    critical_section::Mutex::new(core::cell::Cell::new((0, 0, None, None)));

/// The `MeshPacket` receive fields of the frame being handled: its
/// frequency error and coding rate only when it came over LoRa.
fn rx_meta(snr_q4: i16, rssi_dbm: i16) -> crate::rx_meta::RxMeta {
    let signal = critical_section::with(|cs| RX_SIGNAL.borrow(cs).get());
    meta_from(signal, snr_q4, rssi_dbm, rx_sf_tier(), !rx_from_mqtt())
}

fn meta_from(
    signal: RxSignal,
    snr_q4: i16,
    rssi_dbm: i16,
    sf_tier: u8,
    lora: bool,
) -> crate::rx_meta::RxMeta {
    let (_, _, frequency_error, coding_rate) = signal;
    crate::rx_meta::RxMeta {
        snr_q4,
        rssi_dbm,
        sf_tier,
        frequency_error_hz: frequency_error.filter(|_| lora).unwrap_or(0) as f32,
        coding_rate: coding_rate.filter(|_| lora).unwrap_or(0),
    }
}

/// Counts a packet the firewall is about to check (C++ `updateStats`, which
/// runs inside `shouldDropPacket`/`shouldDropPrivate`). `data` is `None`
/// for a packet this node cannot decode.
#[inline(never)]
fn record_traffic(
    header: &PacketHeader,
    data: Option<(&Data, SignatureState)>,
    channel: u8,
    coding_rate: Option<u8>,
    encrypted_len: usize,
) {
    use oximesh_nexus::traffic::{Decoded, Sample, Signature};
    let decoded = data.map(|(data, signature)| Decoded {
        port: data.portnum.0 as u32,
        payload_len: data.payload.len() as u32,
        want_response: data.want_response,
        ok_to_mqtt: data.bitfield().map(|bitfield| bitfield & 0x01 != 0),
        signature: match signature {
            SignatureState::Verified => Signature::Valid,
            SignatureState::Absent => Signature::None,
            SignatureState::Unverified | SignatureState::Invalid | SignatureState::Malformed => {
                Signature::Invalid
            }
        },
        telemetry_tag: (data.portnum == PortNum::TelemetryApp)
            .then(|| oximesh_mesh::payload::decode_telemetry(data).ok())
            .flatten()
            .map(|telemetry| {
                use oximesh_proto::meshtastic::Telemetry_::Variant;
                match telemetry.variant {
                    Some(Variant::DeviceMetrics(_)) => 2,
                    Some(Variant::EnvironmentMetrics(_)) => 3,
                    Some(Variant::PowerMetrics(_)) => 5,
                    _ => 0,
                }
            }),
        location_source: (data.portnum == PortNum::PositionApp)
            .then(|| decode_position(data).ok())
            .flatten()
            .map(|position| position.location_source.0 as u32),
    });
    let sample = Sample {
        from: header.from.as_u32(),
        id: header.id.as_u32(),
        to_broadcast: header.to.is_broadcast(),
        hop_start: header.hop_start.as_u8(),
        hop_limit: header.hop_limit.as_u8(),
        relay_node: header.relay_node,
        channel,
        // TRANSPORT_MQTT for a downlink, TRANSPORT_LORA otherwise.
        transport: if rx_from_mqtt() { 5 } else { 1 },
        via_mqtt: header.via_mqtt,
        coding_rate,
        decoded,
        encrypted_len: encrypted_len as u32,
    };
    let fresh = state::with_traffic(|stats| stats.record(&sample));
    if fresh {
        // C++ `updateTargetStats`, for new packets off the air.
        let (rssi_dbm, snr_q4, frequency_error, _) =
            critical_section::with(|cs| RX_SIGNAL.borrow(cs).get());
        // C++ `updateSigint` and NETSCAN (`wantPacket`, decoded only).
        crate::nexus::scan::log_signal(
            sample.from,
            rssi_dbm,
            f32::from(snr_q4) / 4.0,
            sample.hop_start,
            sample.hop_limit,
            sample.relay_node,
        );
        if sample.decoded.is_some() {
            let traceroute_reply = data
                .filter(|(data, _)| data.portnum == PortNum::TracerouteApp && data.request_id != 0)
                .map(|(data, _)| data.request_id);
            crate::nexus::scan::heard_packet(
                &scan_frame(header, rssi_dbm, snr_q4, frequency_error),
                traceroute_reply,
            );
        }
        #[cfg(not(feature = "no-cmd-watch"))]
        {
            let seen = oximesh_nexus::commands::watch::Seen {
                from: sample.from,
                bytes: sample
                    .decoded
                    .map_or(sample.encrypted_len, |decoded| decoded.payload_len),
                hops: sample.hop_start.saturating_sub(sample.hop_limit),
                rssi_dbm: i32::from(rssi_dbm),
                snr: f32::from(snr_q4) / 4.0,
                frequency_error: frequency_error.unwrap_or(0) as f32,
                relay: sample.relay_node,
                port: sample.decoded.map(|decoded| decoded.port),
                now_ms: state::now_ms(),
            };
            state::with_watchlist(|list| list.record(&seen));
        }
    }
}

/// A packet this node cannot decode: run the firewall's private rules,
/// then relay it unchanged when C++ would (`relayOpaquePacket`).
fn handle_opaque(
    header: &PacketHeader,
    frame: &[u8],
    info: &oximesh_radio::RxInfo,
    snr_q4: i16,
    queue: &mut TxQueue,
) -> Result<(), oximesh_radio::RadioError> {
    record_traffic(
        header,
        None,
        header.channel.as_u8(),
        info.coding_rate,
        frame.len().saturating_sub(oximesh_mesh::packet::HEADER_LEN),
    );
    // C++ 2.8 never NAKs here: the routing auth gate rejects an unreadable
    // packet for us, or hands it to the opaque path, before
    // `ReliableRouter::sniffReceived` could send NO_CHANNEL/PKI_UNKNOWN_PUBKEY.
    if let Some(reason) = crate::firewall::private_drop(header) {
        logln!(
            "rx: Nexus firewall {reason:?} dropped opaque id=0x{:08X} from 0x{:08X}",
            header.id.as_u32(),
            header.from.as_u32()
        );
        return Ok(());
    }
    #[cfg(feature = "opaque-to-phone")]
    if crate::opaque_phone::wanted(header) {
        opaque_to_phone(header, frame, info.rssi_dbm, snr_q4);
    }
    let covered = crate::mqtt::uplink_opaque(frame, rx_meta(snr_q4, 0));
    if !rx_from_mqtt() {
        crate::mqtt::uplink_raw(frame, rx_meta(snr_q4, 0), covered);
    }
    if !crate::opaque_relay::should_relay(header) {
        return Ok(());
    }
    #[cfg(feature = "module-traffic-management")]
    if crate::traffic_management::drop_unknown(header) {
        logln!(
            "traffic: too many unknown packets from 0x{:08X}",
            header.from.as_u32()
        );
        return Ok(());
    }
    // Nexus 2.8.301: a packet we already received intact that comes back
    // undecodable is a damaged copy (corrupted past the CRC, or truncated by
    // a relay); relaying it would put it on air with a new, valid CRC.
    if state::history_contains(header.from.as_u32(), header.id.as_u32()) {
        logln!(
            "relay: opaque copy of 0x{:08X} from 0x{:08X} skipped, received intact before",
            header.id.as_u32(),
            header.from.as_u32()
        );
        return Ok(());
    }
    // `relayOpaquePacket`: always one hop less, no history, no retries.
    let mut relayed_header = *header;
    relayed_header.hop_limit = header.hop_limit.decrement();
    relayed_header.relay_node = state::our_byte();
    let mut relayed = [0u8; 255];
    let len = replace_header(frame, &relayed_header, &mut relayed)
        .map_err(|_| oximesh_radio::RadioError::InvalidConfiguration)?;
    let priority = relay::priority_for(None, false, false, header.want_ack);
    queue.push(&relayed[..len], relay_source(snr_q4), priority);
    logln!(
        "relay: opaque from=0x{:08X} id=0x{:08X} ch=0x{:02X}",
        header.from.as_u32(),
        header.id.as_u32(),
        header.channel.as_u8()
    );
    Ok(())
}

/// C++ `TraceRouteModule::alterReceivedProtobuf` for a traceroute that ends
/// at us: unknown hops filled in and our SNR appended (to the way there for a
/// request, the way back for a reply) before the phone sees it. Without the
/// last back SNR the app shows no traceroute result.
fn traceroute_for_phone(header: &PacketHeader, data: &Data, snr_q4: i16) -> Data {
    let mut data = data.clone();
    if data.portnum != PortNum::TracerouteApp || header.to != NodeNum::from_u32(state::our_num()) {
        return data;
    }
    if let Ok(mut route) = decode_route_discovery(&data) {
        let towards = data.request_id == 0;
        add_trace_hop(&mut route, towards, hops_taken(header), None, snr_q4);
        let mut updated = data.clone();
        if encode_route_discovery(&route, &mut updated).is_ok() {
            data = updated;
        }
    }
    data
}

fn deliver_to_phone(
    header: &PacketHeader,
    data: &Data,
    rssi_dbm: i16,
    snr_q4: i16,
    channel: u8,
    ack_status: MeshPacket_::AckProofStatus,
    pki_sender_key: Option<[u8; 32]>,
) {
    state::queue_phone_packet(phone_packet(
        header,
        data,
        rssi_dbm,
        snr_q4,
        channel,
        ack_status,
        pki_sender_key,
    ));
}

/// The received packet as the phone gets it.
fn phone_packet(
    header: &PacketHeader,
    data: &Data,
    rssi_dbm: i16,
    snr_q4: i16,
    channel: u8,
    ack_status: MeshPacket_::AckProofStatus,
    pki_sender_key: Option<[u8; 32]>,
) -> MeshPacket {
    let packet = MeshPacket {
        r#from: header.from.as_u32(),
        r#to: header.to.as_u32(),
        channel,
        r#id: header.id.as_u32(),
        r#hop_limit: header.hop_limit.as_u8(),
        r#want_ack: header.want_ack,
        r#hop_start: header.hop_start.as_u8(),
        // C++ gives the phone the packet as received, with who relayed it
        // last and the next hop it was sent to (both 0 from pre-2.3 nodes).
        r#relay_node: header.relay_node,
        r#next_hop: header.next_hop,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(traceroute_for_phone(
            header, data, snr_q4,
        ))),
        ..MeshPacket::default()
    };
    // `rx_time` is stamped by `state::queue_phone_packet` (absent while the
    // clock is not set, instead of lying).
    let mut packet = packet;
    rx_meta(snr_q4, rssi_dbm).apply(&mut packet);
    packet
        .set_ack_proof_status(ack_status)
        // Upstream marks how it received the packet (MQTT.cpp: MQTT); the
        // default is TRANSPORT_INTERNAL ("made by this node").
        .set_transport_mechanism(if rx_from_mqtt() {
            MeshPacket_::TransportMechanism::TransportMqtt
        } else {
            MeshPacket_::TransportMechanism::TransportLora
        });
    // Like C++ Router: a PKI packet reaches the phone marked as such, with
    // the sender's key, so the app shows it as an encrypted DM.
    if let Some(key) = pki_sender_key {
        packet.pki_encrypted = true;
        packet.public_key = heapless::Vec::from_slice(&key).expect("32-byte key");
    }
    packet
}

/// The phone gets a packet we cannot decrypt as it is.
#[cfg(feature = "opaque-to-phone")]
#[inline(never)]
fn opaque_to_phone(header: &PacketHeader, frame: &[u8], rssi_dbm: i16, snr_q4: i16) {
    let mut packet = phone_packet(
        header,
        &Data::default(),
        rssi_dbm,
        snr_q4,
        header.channel.as_u8(),
        MeshPacket_::AckProofStatus::default(),
        None,
    );
    let payload = &frame[oximesh_mesh::packet::HEADER_LEN..];
    packet.payload_variant = Some(MeshPacket_::PayloadVariant::Encrypted(
        heapless::Vec::from_slice(payload).unwrap_or_default(),
    ));
    state::queue_phone_packet(packet);
}

/// The packet is dropped here, but its sender was heard over our radio.
fn note_rf_hear(header: &PacketHeader) {
    if !rx_from_mqtt() && !header.via_mqtt {
        state::note_rf_hear(header.from.as_u32());
    }
}

fn record_node(
    header: &PacketHeader,
    data: &Data,
    now: oximesh_time::Millis,
    epoch: Option<u32>,
    snr_q4: i16,
    channel: u8,
    signed: bool,
) {
    let hops = Some(
        header
            .hop_start
            .as_u8()
            .saturating_sub(header.hop_limit.as_u8()),
    );
    let aead_channel = state::channel_is_aead(usize::from(channel));
    // Not from MQTT: that proves nothing about our own radio.
    let heard_slot = (!rx_from_mqtt() && !header.via_mqtt).then(state::lora_slot);

    critical_section::with(|cs| {
        let mut nodes = state::NODES.borrow(cs).borrow_mut();
        let (mut position, mut device_metrics, mut environment) = (None, None, None);
        #[cfg(feature = "module-status-message-rx")]
        let mut status = None;
        let record = nodes.touch(header.from, now, snr_q4, hops, channel, header.via_mqtt);
        record.set_last_heard_epoch(epoch);
        record.heard_slot = heard_slot.or(record.heard_slot);
        // C++ sets the signer bit on a verified packet and never clears it
        // from an unsigned one, so a known signer cannot be downgraded.
        record.has_xeddsa_signed |= signed;

        match data.portnum {
            PortNum::NodeinfoApp => {
                // C++ `refusesUnsignedIdentity`: outside Compatible, an
                // unsigned NodeInfo from a known signer changes nothing.
                // An AEAD channel authenticates the sender already.
                let refused = !signed
                    && record.has_xeddsa_signed
                    && state::signature_policy() != 0
                    && !aead_channel
                    && header.from.as_u32() != state::our_num();
                if refused {
                    logln!(
                        "nodeinfo: 0x{:08X} is a signer, unsigned NodeInfo refused",
                        header.from.as_u32()
                    );
                } else if let Ok(mut user) = decode_user(data) {
                    // C++ keeps a UserLite (no id) and always derives the id
                    // from the node number. Kept verbatim, a NodeInfo whose id
                    // names another node made the app show that node as the
                    // sender of this one's messages.
                    let id = node_id(header.from.as_u32());
                    if user.id != id {
                        logln!(
                            "nodeinfo: 0x{:08X} sent user id {} (relay 0x{:02X})",
                            header.from.as_u32(),
                            user.id.as_str(),
                            header.relay_node
                        );
                        user.id = id;
                    }
                    // C++ "Public Key mismatch": a stored key is never
                    // replaced or cleared from the air (review ND-01).
                    let stored = &record.user.public_key;
                    if header.from.as_u32() != state::our_num()
                        && state::is_our_public_key(&user.public_key)
                    {
                        // C++ `updateUser`: our own key from another node.
                        logln!(
                            "nodeinfo: 0x{:08X} advertises our public key, NodeInfo dropped",
                            header.from.as_u32()
                        );
                        state::warn_duplicate_public_key(&user.long_name);
                    } else if stored.len() == 32 && user.public_key != *stored {
                        logln!(
                            "nodeinfo: 0x{:08X} public key mismatch, NodeInfo dropped",
                            header.from.as_u32()
                        );
                    } else {
                        record.user = user;
                    }
                }
            }
            PortNum::PositionApp => {
                if let Ok(decoded) = decode_position(data) {
                    position = Some(position_lite(&decoded));
                }
            }
            PortNum::TelemetryApp => {
                if let Ok(telemetry) = decode_telemetry(data) {
                    match telemetry.r#variant {
                        Some(Telemetry_::Variant::DeviceMetrics(metrics)) => {
                            device_metrics = Some(metrics);
                        }
                        Some(Telemetry_::Variant::EnvironmentMetrics(metrics)) => {
                            environment = Some(metrics);
                        }
                        _ => {}
                    }
                }
            }
            #[cfg(feature = "module-status-message-rx")]
            PortNum::NodeStatusApp => {
                status = oximesh_mesh::payload::decode_status_message(data).ok();
            }
            _ => {}
        }
        // The satellite lists (C++ `nodePositions` and friends); a board
        // that keeps one switched off stores nothing there.
        if let Some(position) = position {
            nodes.set_position(header.from, position, now);
        }
        if let Some(metrics) = device_metrics {
            nodes.set_device_metrics(header.from, metrics, now);
        }
        if let Some(metrics) = environment {
            nodes.set_environment(header.from, metrics, now);
        }
        #[cfg(feature = "module-status-message-rx")]
        if let Some(status) = status {
            nodes.set_status(header.from, status, now);
        }
    });
    state::mark_nodes_dirty();

    if data.portnum == PortNum::TextMessageApp {
        if let Ok(text) = core::str::from_utf8(data.payload.as_slice()) {
            state::set_last_message(text);
            if header.to.is_broadcast() {
                state::push_channel_message(header.from.as_u32(), text, channel);
            } else {
                state::push_direct_message(header.from.as_u32(), text);
            }
            #[cfg(feature = "module-message-history")]
            crate::message_history::on_text(
                header.from.as_u32(),
                header.to.as_u32(),
                channel,
                signed,
                text,
            );
            logln!(
                "rx text: from=0x{:08X} len={} snr_q4={} {:?}",
                header.from.as_u32(),
                data.payload.len(),
                snr_q4,
                text
            );
        }
    }
}

/// C++ `BITFIELD_OK_TO_MQTT_MASK`.
const BITFIELD_OK_TO_MQTT: u8 = 0x01;
/// C++ `BITFIELD_WANT_RESPONSE_MASK`.
const BITFIELD_WANT_RESPONSE: u8 = 0x02;

/// C++ `perhapsEncode` for a packet we originate: the bitfield is always
/// present (OK-to-MQTT and want_response bits, set before signing). A C++
/// receiver drops a zero-hop packet without one as pre-2.3 firmware
/// (`classifyHopStart`), so NETSCAN went unanswered without it.
fn set_own_bitfield(data: &mut Data) {
    let mut bitfield = data.bitfield().copied().unwrap_or(0);
    if state::ok_to_mqtt() {
        bitfield |= BITFIELD_OK_TO_MQTT;
    }
    if data.want_response {
        bitfield |= BITFIELD_WANT_RESPONSE;
    }
    data.set_bitfield(bitfield);
}

fn position_lite(position: &Position) -> PositionLite {
    let mut lite = PositionLite::default();
    lite.set_latitude_i(position.latitude_i)
        .set_longitude_i(position.longitude_i)
        .set_altitude(crate::position::lite_altitude(position))
        .set_time(position.time)
        .set_location_source(*position.location_source())
        .set_precision_bits(*position.precision_bits());
    lite
}

fn send_phone_packet(
    packet: MeshPacket,
    pending: &mut PendingAcks,
    queue: &mut TxQueue,
) -> Result<(), oximesh_radio::RadioError> {
    if crate::jc_companion::phone_send(&packet) {
        return Ok(());
    }
    send_local_packet(packet, false, pending, queue)
}

/// Sends a packet built on this node: from the phone (`injected` false: it
/// goes out as ours, signed, with our OK-to-MQTT bit), or a Nexus
/// `SENDNODE` NodeInfo (`injected`: kept as from the other node with its
/// hop start, not signed, its bitfield as given), as C++ `sendToMesh` does.
fn send_local_packet(
    packet: MeshPacket,
    injected: bool,
    pending: &mut PendingAcks,
    queue: &mut TxQueue,
) -> Result<(), oximesh_radio::RadioError> {
    let data = match packet.payload_variant {
        Some(MeshPacket_::PayloadVariant::Decoded(data)) => data,
        Some(MeshPacket_::PayloadVariant::Encrypted(_)) => {
            logln!("phone: encrypted packet forwarding is not implemented yet");
            return Ok(());
        }
        None => {
            logln!("phone: packet has no payload");
            return Ok(());
        }
    };

    let to = NodeNum::from_u32(packet.to);
    // 0 with an ACK wanted: the app has no preference. 0 without one is a
    // real zero-hop packet (C++ `Router::sendLocal`).
    let hop_limit = if packet.hop_limit == 0 && packet.want_ack && !injected {
        state::hop_limit()
    } else {
        packet.hop_limit.min(HopLimit::MAX)
    };
    let id = if packet.id == 0 {
        state::next_packet_id()
    } else {
        packet.id
    };

    let channel_index = if (packet.channel as usize) < oximesh_mesh::MAX_CHANNELS {
        packet.channel as usize
    } else {
        0
    };
    let channel =
        state::channel_entry_for_index(channel_index).unwrap_or_else(state::channel_entry);

    let (from, hop_start) = if injected {
        let start = if packet.hop_start == 0 {
            hop_limit
        } else {
            packet.hop_start.min(HopStart::MAX)
        };
        (packet.from, start)
    } else {
        (state::our_num(), hop_limit)
    };
    let header = PacketHeader {
        to,
        from: NodeNum::from_u32(from),
        id: PacketId::from_u32(id),
        hop_limit: HopLimit::new(hop_limit).expect("clamped hop limit"),
        hop_start: HopStart::new(hop_start).expect("clamped hop start"),
        channel: channel.hash,
        next_hop: state::next_hop_for(to.as_u32()).unwrap_or(0),
        // C++ `Router::send`: "set the relayer to us", originals included.
        relay_node: state::our_byte(),
        want_ack: packet.want_ack && !to.is_broadcast(),
        via_mqtt: false,
    };

    if !injected && to.is_broadcast() {
        run_own_command(queue, &header, &data, channel.index, &channel.key)?;
    }
    // `no-meshtastic`: a Nexus command from the phone still runs (above);
    // nothing goes on the air.
    if !crate::MESHTASTIC {
        return Ok(());
    }

    let mut data = data;
    if !injected {
        pin_sf_prefixed_text(&mut data, id);
    }
    // Our own position as the phone sent it (the node keeps it whole), then
    // cut to the channel's precision for the air (C++ `Router::send`).
    let own_position = (data.portnum == PortNum::PositionApp)
        .then(|| decode_position(&data).ok())
        .flatten();
    if !injected && own_position.is_some() {
        let precision =
            crate::position::precision_for_channel(&state::channels().channels, channel_index);
        crate::position::cut_data(&mut data, precision);
    }
    let pki_wanted = pki_allowed(data.portnum)
        && (packet.pki_encrypted
            || !(state::is_plain_channel(channel_index)
                // It says itself which of its packets go PKI encrypted.
                || data.portnum == PortNum::KeyVerificationApp));
    let peer = pki_wanted.then(|| pki_peer(to)).flatten();
    #[cfg(feature = "module-key-verification")]
    let peer = peer.or_else(|| {
        let key = (data.portnum == PortNum::KeyVerificationApp)
            .then(|| crate::key_verification::proof_key(to.as_u32()))??;
        Some((state::pki_identity()?, key))
    });
    // C++ `wouldEncryptWithPKC` + "refuse legacy DM": our own unicast that
    // should be PKI encrypted is not sent with the channel key when the
    // peer's key is unknown (receivers drop it as a legacy DM); the phone
    // gets PKI_SEND_FAIL_PUBLIC_KEY. Ham (licensed) owners send in clear.
    if !injected
        && peer.is_none()
        && !to.is_broadcast()
        && pki_wanted
        // Key verification exists to exchange keys: its first packet goes
        // out on the channel, as in C++.
        && data.portnum != PortNum::KeyVerificationApp
        && !state::owner_is_licensed()
        && state::pki_identity().is_some()
    {
        logln!(
            "phone: unknown public key for 0x{:08X} (port {}), refuse legacy DM",
            to.as_u32(),
            data.portnum.0
        );
        state::queue_phone_packet(MeshPacket {
            r#from: state::our_num(),
            to: state::our_num(),
            channel: packet.channel,
            r#id: state::next_packet_id(),
            r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(nak_data(
                id,
                Routing_::Error::PkiSendFailPublicKey,
            ))),
            ..MeshPacket::default()
        });
        return Ok(());
    }
    let pki = peer.is_some();
    let mut frame = [0u8; 255];
    let mut header = header;
    let egress_channel = if pki { 0 } else { channel.index };
    if let Some(rule) = crate::firewall::egress_drop(&header, &data, &channel.key) {
        logln!(
            "phone: Nexus out-drop {rule} stopped port {}",
            data.portnum.0
        );
        return Ok(());
    }
    routing::apply_hop_masks(&mut header, channel.index as u8, Some(data.portnum));
    // Only our own packets carry our signature (C++ signs isFromUs only).
    let len = seal_frame(
        &mut header,
        &mut data,
        &channel.key,
        peer.as_ref(),
        !injected,
        &mut frame,
    )?;
    let implicit = packet.want_ack && to.is_broadcast();
    if packet.want_ack {
        pending.add(to.as_u32(), id, &frame[..len], implicit);
    } else if header.next_hop != 0 {
        pending.add_hop(state::our_num(), to.as_u32(), id, &frame[..len], 0);
    }
    let priority = relay::priority_for(
        Some(data.portnum),
        data.request_id != 0,
        data.want_response,
        packet.want_ack,
    );
    queue.push(&frame[..len], TxSource::Local, priority);
    if let Some(position) = own_position {
        // C++ `PositionModule::handleReceivedProtobuf`: the phone's time on
        // the primary channel counts as NTP, unless the position is fixed.
        let primary = state::channels()
            .channels
            .get(channel_index)
            .is_some_and(|channel| {
                channel.role == oximesh_proto::meshtastic::Channel_::Role::Primary
            });
        if position.time > 0 && primary && !state::state_is_fixed_position() {
            state::set_wall_clock(state::ClockQuality::Ntp, position.time, false);
        }
        state::set_last_position(position);
    }
    logln!(
        "tx phone: to=0x{:08X} id=0x{:08X} port={} ch={}{}",
        to.as_u32(),
        id,
        data.portnum.0,
        egress_channel,
        if pki { " pki" } else { "" }
    );
    let mut line = heapless::String::<64>::new();
    let _ =
        core::fmt::Write::write_fmt(&mut line, format_args!("tx phone to=0x{:08X}", to.as_u32()));
    crate::state::queue_log(line.as_str());
    Ok(())
}

fn send_broadcast(
    queue: &mut TxQueue,
    key: &oximesh_crypto::ChannelKey,
    data: &Data,
) -> Result<(), oximesh_radio::RadioError> {
    let header = own_header(NodeNum::BROADCAST, state::channel_hash_value(), false);
    send_data(queue, key, &header, data, true)?;
    logln!("tx module port={}", data.portnum.0);
    Ok(())
}

fn send_node_info(
    queue: &mut TxQueue,
    key: &oximesh_crypto::ChannelKey,
) -> Result<(), oximesh_radio::RadioError> {
    send_node_info_to(
        queue,
        key,
        NodeNum::BROADCAST,
        state::channel_hash_value(),
        false,
        None,
    )?;
    logln!("tx NodeInfo");
    Ok(())
}

/// Sends our NodeInfo to one destination or the broadcast address.
fn send_node_info_to(
    queue: &mut TxQueue,
    key: &oximesh_crypto::ChannelKey,
    to: NodeNum,
    channel: oximesh_mesh::ChannelHash,
    want_response: bool,
    request: Option<&PacketHeader>,
) -> Result<(), oximesh_radio::RadioError> {
    // `no-meshtastic`: nothing Meshtastic to do.
    if !crate::MESHTASTIC {
        return Ok(());
    }
    let user = state::our_user();
    let mut data = Data::default();
    encode_user(&user, &mut data).map_err(|_| oximesh_radio::RadioError::InvalidConfiguration)?;
    data.set_want_response(want_response);
    if let Some(request) = request {
        data.set_request_id(request.id.as_u32());
    }
    let header = match request {
        Some(request) => reply_header(request),
        None => own_header(to, channel, false),
    };

    NODEINFO_LAST_TX_MS.store(state::now_ms().max(1), Ordering::Relaxed);
    send_data(queue, key, &header, &data, true)
}

/// Sends our current position to one destination, signing it when possible.
fn send_position_to(
    queue: &mut TxQueue,
    key: &oximesh_crypto::ChannelKey,
    request: &PacketHeader,
    mut data: Data,
) -> Result<(), oximesh_radio::RadioError> {
    let header = reply_header(request);
    data.set_want_response(false);
    data.set_request_id(request.id.as_u32());
    send_data(queue, key, &header, &data, true)
}

/// Header of a reply to `request` (`MeshModule::setReplyTo`): back to the
/// requester on its channel, C++'s reply hop limit, want_ack copied.
fn reply_header(request: &PacketHeader) -> PacketHeader {
    let hop_limit = hop_limit_for_response(request);
    PacketHeader {
        to: request.from,
        from: NodeNum::from_u32(state::our_num()),
        id: PacketId::from_u32(state::next_packet_id()),
        hop_limit: HopLimit::new(hop_limit).expect("valid hop limit"),
        hop_start: HopStart::new(hop_limit).expect("valid hop start"),
        channel: request.channel,
        next_hop: state::next_hop_for(request.from.as_u32()).unwrap_or(0),
        relay_node: state::our_byte(),
        want_ack: request.want_ack,
        via_mqtt: false,
    }
}

fn attach_ack_proof(data: &mut Data, peer: u32) {
    let Some(identity) = state::pki_identity() else {
        return;
    };
    let Some(peer_key) = state::peer_public_key(peer) else {
        return;
    };
    let Ok(shared) = identity.shared_key(&peer_key) else {
        return;
    };
    let Ok(mut routing) = decode_routing(data) else {
        return;
    };
    let proof = oximesh_crypto::ack_proof(
        &shared,
        state::our_num(),
        peer,
        data.request_id,
        data.payload.as_slice(),
    );
    routing.set_ack_proof(heapless::Vec::from_slice(&proof).expect("ACK proof is 8 bytes"));
    if encode_routing(&routing, data).is_err() {
        logln!("ack: failed to encode proof");
    }
}

fn ack_status_for(
    header: &PacketHeader,
    data: &Data,
    pending: &PendingAcks,
) -> MeshPacket_::AckProofStatus {
    if data.portnum != PortNum::RoutingApp
        || !pending.contains(header.from.as_u32(), data.request_id)
    {
        return MeshPacket_::AckProofStatus::AckProofAbsent;
    }
    let Ok(routing) = decode_routing(data) else {
        return MeshPacket_::AckProofStatus::AckProofAbsent;
    };
    if routing.ack_proof().is_empty() {
        return MeshPacket_::AckProofStatus::AckProofAbsent;
    }

    let Some(identity) = state::pki_identity() else {
        return MeshPacket_::AckProofStatus::AckProofNoKey;
    };
    let Some(peer_key) = state::peer_public_key(header.from.as_u32()) else {
        return MeshPacket_::AckProofStatus::AckProofNoKey;
    };
    let Ok(shared) = identity.shared_key(&peer_key) else {
        return MeshPacket_::AckProofStatus::AckProofNoKey;
    };

    let mut without = routing.clone();
    without.mut_ack_proof().clear();
    let mut temp = Data::default();
    if encode_routing(&without, &mut temp).is_err() {
        return MeshPacket_::AckProofStatus::AckProofAbsent;
    }

    if oximesh_crypto::verify_ack_proof(
        &shared,
        header.from.as_u32(),
        header.to.as_u32(),
        data.request_id,
        temp.payload.as_slice(),
        routing.ack_proof().as_slice(),
    ) {
        MeshPacket_::AckProofStatus::AckProofValid
    } else {
        MeshPacket_::AckProofStatus::AckProofInvalid
    }
}

fn random_32() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    state::random_bytes(&mut bytes);
    bytes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignatureState {
    Absent,
    Verified,
    /// Signed, but we hold no key for the sender: nothing to check against.
    Unverified,
    /// Signed, and the check against the sender's known key failed.
    Invalid,
    Malformed,
}

/// The command packet's signature facts (C++ `CHECKSIG` and the reply
/// prefix read them).
fn request_signature(
    data: &Data,
    signature: SignatureState,
    trusted: Option<heapless::String<4>>,
) -> oximesh_nexus::context::RequestSignature {
    oximesh_nexus::context::RequestSignature {
        size: data.xeddsa_signature.len() as u8,
        upstream_verified: matches!(signature, SignatureState::Verified),
        trusted,
    }
}

/// The emoji C++ puts in front of a reply: 🔒 signed, verified and from a
/// trusted key, 🟢 signed and verified, 🟠 signed but not verified, 🔴
/// unsigned.
fn reply_prefix(signature: &oximesh_nexus::context::RequestSignature) -> oximesh_nexus::Signature {
    match (signature.size == 64, signature.upstream_verified) {
        (true, true) if signature.trusted.is_some() => oximesh_nexus::Signature::Trusted,
        (true, true) => oximesh_nexus::Signature::Verified,
        (true, false) => oximesh_nexus::Signature::Invalid,
        _ => oximesh_nexus::Signature::Unsigned,
    }
}

/// `aead`: the packet came on an AEAD channel, whose tag authenticates
/// every packet, so Strict does not apply there (C++
/// `checkXeddsaReceivePolicy`).
fn signature_allowed(signature: SignatureState, aead: bool) -> bool {
    match signature {
        SignatureState::Verified => true,
        SignatureState::Absent | SignatureState::Unverified => {
            aead || state::signature_policy() != 2
        }
        // C++ `checkXeddsaReceivePolicy`: a signature that fails against the
        // sender's key drops the packet in every policy (review ND-10).
        SignatureState::Invalid | SignatureState::Malformed => false,
    }
}

fn signature_state(header: &PacketHeader, data: &Data, pki_used: bool) -> SignatureState {
    if pki_used || !is_signable_portnum(data.portnum) || data.xeddsa_signature.is_empty() {
        return SignatureState::Absent;
    }
    if data.xeddsa_signature.len() != oximesh_crypto::XEDDSA_SIGNATURE_LEN {
        return SignatureState::Malformed;
    }

    let from = header.from.as_u32();
    let peer = state::peer_public_key(from).or_else(|| {
        if data.portnum == PortNum::NodeinfoApp {
            decode_user(data).ok().and_then(|user| {
                if user.public_key.len() == 32
                    && oximesh_crypto::node_num_from_public_key(
                        &user
                            .public_key
                            .as_slice()
                            .try_into()
                            .expect("checked length"),
                    ) == from
                {
                    let mut key = [0u8; 32];
                    key.copy_from_slice(&user.public_key);
                    Some(key)
                } else {
                    None
                }
            })
        } else {
            None
        }
    });
    let Some(peer) = peer else {
        return SignatureState::Unverified;
    };

    if verify_data_signature(data, &peer, from, header.id.as_u32(), header.to.as_u32()) {
        SignatureState::Verified
    } else {
        SignatureState::Invalid
    }
}

fn pki_allowed(port: PortNum) -> bool {
    !matches!(
        port,
        PortNum::NodeinfoApp | PortNum::RoutingApp | PortNum::PositionApp | PortNum::TracerouteApp
    )
}

/// A header for a packet from us: a fresh id, our hop limit (also the hop
/// start), the learned next hop toward `to`.
fn own_header(to: NodeNum, channel: oximesh_mesh::ChannelHash, want_ack: bool) -> PacketHeader {
    let hop_limit = state::hop_limit();
    PacketHeader {
        to,
        from: NodeNum::from_u32(state::our_num()),
        id: PacketId::from_u32(state::next_packet_id()),
        hop_limit: HopLimit::new(hop_limit).expect("valid hop limit"),
        hop_start: HopStart::new(hop_limit).expect("valid hop start"),
        channel,
        next_hop: state::next_hop_for(to.as_u32()).unwrap_or(0),
        // C++ `Router::send`: "set the relayer to us", originals included.
        relay_node: state::our_byte(),
        want_ack,
        via_mqtt: false,
    }
}

/// Our identity and the peer's key, when a unicast to `to` can go
/// PKI-encrypted.
fn pki_peer(to: NodeNum) -> Option<(oximesh_crypto::PkiIdentity, [u8; 32])> {
    if to.is_broadcast() {
        return None;
    }
    state::pki_identity().zip(state::peer_public_key(to.as_u32()))
}

/// The key to read a PKI packet from `from` with, and whether it is proven:
/// that of a running key verification is not yet.
fn pki_sender_key(from: u32) -> Option<([u8; 32], bool)> {
    let known = state::peer_public_key(from).map(|key| (key, true));
    #[cfg(feature = "module-key-verification")]
    let known =
        known.or_else(|| crate::key_verification::pending_key(from).map(|key| (key, false)));
    known
}

/// Signs and encrypts one of our packets into `frame`: PKI to `peer`
/// (channel byte 0), else with the channel `key`. With `sign`, a signable
/// port is signed first, unless it goes PKI (C++ signs only its own
/// packets, and never PKI ones).
fn seal_frame(
    header: &mut PacketHeader,
    data: &mut Data,
    key: &oximesh_crypto::ChannelKey,
    peer: Option<&(oximesh_crypto::PkiIdentity, [u8; 32])>,
    sign: bool,
    frame: &mut [u8; 255],
) -> Result<usize, oximesh_radio::RadioError> {
    if header.from.as_u32() == state::our_num() {
        set_own_bitfield(data);
        // TIER: a reply to a request heard on a tier goes back on it (C++
        // `onClientSendPacket`), unless already pinned (TRACESF).
        let id = header.id.as_u32();
        let request = if data.request_id != 0 {
            data.request_id
        } else {
            data.reply_id
        };
        if !crate::split_tx::is_pinned(id) {
            if let Some(pin) = crate::tier_radio::reply_pin(request, header.to.as_u32()) {
                crate::split_tx::pin(id, pin);
            }
        }
    }
    if sign && peer.is_none() && is_signable_portnum(data.portnum) {
        if let Some(identity) = state::pki_identity() {
            let signed = sign_data(
                data,
                &identity,
                header.from.as_u32(),
                header.id.as_u32(),
                header.to.as_u32(),
                random_32(),
            );
            if !signed {
                logln!("sign: port {} packet did not fit", data.portnum.0);
            }
        }
    }
    match peer {
        Some((identity, peer)) => {
            header.channel = oximesh_mesh::ChannelHash::from_u8(0);
            if header.from.as_u32() == state::our_num() {
                crate::mqtt::note_own_pki(header.id.as_u32());
            }
            encode_frame_pki(header, data, identity, peer, state::random_u32(), frame)
        }
        None => encode_frame(header, data, key, frame),
    }
    .map_err(|_| oximesh_radio::RadioError::InvalidConfiguration)
}

/// Sends one of our packets: the egress firewall, hop masks, OK-to-MQTT,
/// then [`seal_frame`] (signed when `sign`).
fn send_data(
    queue: &mut TxQueue,
    key: &oximesh_crypto::ChannelKey,
    header: &PacketHeader,
    data: &Data,
    sign: bool,
) -> Result<(), oximesh_radio::RadioError> {
    send_data_on(queue, key, header, data, sign, None)
}

/// A frame's own priority and radio (MeshBeacon copies on other presets).
#[derive(Clone, Copy)]
struct TxOverride {
    priority: u8,
    /// Link and power, or `None` for the home radio.
    radio: Option<(LinkConfig, i8)>,
}

fn send_data_on(
    queue: &mut TxQueue,
    key: &oximesh_crypto::ChannelKey,
    header: &PacketHeader,
    data: &Data,
    sign: bool,
    tx: Option<TxOverride>,
) -> Result<(), oximesh_radio::RadioError> {
    // `no-meshtastic`: nothing Meshtastic to do.
    if !crate::MESHTASTIC {
        return Ok(());
    }
    if let Some(rule) = crate::firewall::egress_drop(header, data, key) {
        logln!(
            "egress: Nexus out-drop {rule} stopped port {}",
            data.portnum.0
        );
        return Ok(());
    }
    let mut header = *header;
    let header = &mut header;
    routing::apply_hop_masks(
        header,
        routing::channel_slot(header.channel),
        Some(data.portnum),
    );
    if header.to.is_broadcast() && header.from.as_u32() == state::our_num() {
        let capped = crate::hop_scaling::cap(data.portnum, header.hop_limit.as_u8());
        if capped < header.hop_limit.as_u8() {
            header.hop_limit = HopLimit::new(capped).expect("valid hop limit");
            header.hop_start = HopStart::new(capped).expect("valid hop start");
        }
    }

    let mut data = data.clone();
    let mut frame = [0u8; 255];
    // Channel byte 0 on a unicast means PKI, as C++ `wouldEncryptWithPKC`:
    // replies to PKI requests go back PKI-encrypted.
    let peer = (header.channel.as_u8() == 0)
        .then(|| pki_peer(header.to))
        .flatten();
    let len = seal_frame(header, &mut data, key, peer.as_ref(), sign, &mut frame)?;
    let priority = relay::priority_for(
        Some(data.portnum),
        data.request_id != 0,
        data.want_response,
        header.want_ack,
    );
    match tx {
        None => queue.push(&frame[..len], TxSource::Local, priority),
        Some(TxOverride {
            priority,
            radio: None,
        }) => queue.push(&frame[..len], TxSource::Local, priority),
        Some(TxOverride {
            priority,
            radio: Some((link, power_dbm)),
        }) => queue.push_on(&frame[..len], priority, link, power_dbm),
    }
    if header.from.as_u32() == state::our_num() {
        queue.track_ack(header);
    }
    Ok(())
}

/// C++ `MeshBeaconBroadcastModule::sendBeacon`: every packet of the beacon
/// on every target, zero-hop at background priority; a target on another
/// preset, region or slot goes out on its own link and power.
#[cfg(feature = "module-mesh-beacon")]
fn send_mesh_beacon(queue: &mut TxQueue) {
    use crate::mesh_beacon;
    /// C++ `MeshPacket_Priority_BACKGROUND`.
    const BACKGROUND: u8 = 10;
    let Some((config, lora, primary, licensed)) = state::mesh_beacon_setup() else {
        return;
    };
    let payloads = mesh_beacon::payloads(&config, &lora);
    if payloads.is_empty() {
        return;
    }
    // C++ `legacyHopOverride`: hop_start 1 gets past pre-2.7.20 firmware.
    let hop_start = u8::from(config.flags & mesh_beacon::FLAG_LEGACY_SPLIT != 0);
    let home = mesh_beacon::Home {
        lora: &lora,
        primary,
        licensed,
    };
    let targets = mesh_beacon::targets(&config, &home, |index| {
        state::channel_entry_for_index(usize::from(index))
            .filter(|entry| entry.role != oximesh_proto::meshtastic::Channel_::Role::Disabled)
            .map(|entry| entry.settings)
    });
    for target in &targets {
        let Some(entry) = state::channel_entry_for_index(usize::from(target.channel_index)) else {
            continue;
        };
        let (hash, radio) = if target.radio_differs {
            // A blank name hashes under the target preset's name there.
            let hash = oximesh_mesh::channel::channel_hash(
                &target.channel_name,
                &entry.settings.psk,
                entry.settings.use_aead,
            )
            .unwrap_or(entry.hash);
            let link = state::lora_link(&target.lora, &target.channel_name);
            (hash, Some((link, state::tx_power_dbm_on(&target.lora))))
        } else {
            (entry.hash, None)
        };
        for data in &payloads {
            let mut header = own_header(NodeNum::BROADCAST, hash, false);
            header.hop_limit = HopLimit::new(0).expect("valid hop limit");
            header.hop_start = HopStart::new(hop_start).expect("valid hop start");
            let tx = TxOverride {
                priority: BACKGROUND,
                radio,
            };
            if let Err(error) = send_data_on(queue, &entry.key, &header, data, true, Some(tx)) {
                logln!("beacon: send failed: {error:?}");
            }
        }
        logln!(
            "beacon: {} packet(s) on channel {}{}",
            payloads.len(),
            target.channel_index,
            if target.radio_differs {
                ", own radio"
            } else {
                ""
            }
        );
    }
}

/// Queues an update message (`crate::ota_update`) for a direct neighbour:
/// hop limit 0, no ACK, behind all mesh traffic.
#[cfg(feature = "radio-ota")]
fn send_ota(queue: &mut TxQueue, to: u32, channel: u8, payload: heapless::Vec<u8, 233>) {
    let Some(entry) = state::channel_entry_for_index(channel as usize) else {
        logln!("ota: no channel {}", channel);
        return;
    };
    let data = Data {
        r#portnum: PortNum(crate::ota_update::PORT),
        payload,
        ..Data::default()
    };
    let mut header = own_header(NodeNum::from_u32(to), entry.hash, false);
    header.hop_limit = HopLimit::new(0).expect("valid hop limit");
    header.hop_start = HopStart::new(0).expect("valid hop start");
    let tx = TxOverride {
        priority: 10,
        radio: None,
    };
    if let Err(error) = send_data_on(queue, &entry.key, &header, &data, false, Some(tx)) {
        logln!("ota: send failed: {error:?}");
    }
}

/// Asks for a MeshBeacon when one is due, as C++
/// `MeshBeaconBroadcastModule::runOnce`: 30 s after boot, then every
/// interval (at least an hour), later while the duty cycle is used up.
/// C++ also remembers the last send across reboots; OxiMesh does not write
/// flash for it, so a beacon goes out 30 s after each boot.
#[cfg(feature = "module-mesh-beacon")]
#[embassy_executor::task]
pub async fn mesh_beacon_task() {
    Timer::after(Duration::from_secs(30)).await;
    let mut last_sent: Option<embassy_time::Instant> = None;
    loop {
        let interval =
            state::mesh_beacon_setup().map(|(config, ..)| crate::mesh_beacon::interval_ms(&config));
        if let Some(interval) = interval {
            let due = last_sent.is_none_or(|at| at.elapsed() >= Duration::from_millis(interval));
            if due
                && airtime::tx_allowed()
                && RADIO_COMMANDS
                    .try_send(RadioCommand::SendMeshBeacon)
                    .is_ok()
            {
                last_sent = Some(embassy_time::Instant::now());
            }
        }
        // A config change is picked up within a minute.
        Timer::after(Duration::from_secs(60)).await;
    }
}

fn scan_frame(
    header: &PacketHeader,
    rssi_dbm: i16,
    snr_q4: i16,
    frequency_error_hz: Option<i32>,
) -> crate::nexus::scan::Frame {
    crate::nexus::scan::Frame {
        from: header.from.as_u32(),
        id: header.id.as_u32(),
        hop_start: header.hop_start.as_u8(),
        hop_limit: header.hop_limit.as_u8(),
        relay: header.relay_node,
        rssi: rssi_dbm,
        snr: f32::from(snr_q4) / 4.0,
        frequency_error: frequency_error_hz.unwrap_or(0) as f32,
    }
}

/// What the receive path knows about a command packet's authority.
struct CommandAuth {
    /// It came on a Nexus channel (not PKI).
    nexus_channel: bool,
    /// Its signature against the sender's key.
    signature: SignatureState,
    /// The sender's key when it came PKI-encrypted to us (ALLOW_DM).
    dm_key: Option<[u8; 32]>,
}

/// True when a targeted command names this node (C++ `matchTargetedCmd`).
fn targets_us(target: &oximesh_nexus::Target<'_>) -> bool {
    use oximesh_nexus::Target;
    match *target {
        Target::Device(id) => id == state::our_num(),
        Target::Node(name) => name.eq_ignore_ascii_case(&state::our_user().short_name),
        // C++ compares the MAC, not the device id: on nRF52 the device id is
        // FICR DEVICEID, the MAC is FICR DEVICEADDR.
        Target::Mac(suffix) => state::mac_suffix() == Some(suffix),
        Target::Group(group) => state::with_nexus_vault(|vault| {
            oximesh_nexus::commands::automation::in_group(vault, group)
        }),
        _ => true,
    }
}

/// Handles a Nexus text command from the air, as C++ `handleReceived`:
/// the gates of [`mesh_command_gates`], then the command.
fn handle_mesh_command(
    queue: &mut TxQueue,
    header: &PacketHeader,
    data: &Data,
    channel_index: usize,
    reply_key: &oximesh_crypto::ChannelKey,
    auth: &CommandAuth,
) -> Result<(), oximesh_radio::RadioError> {
    let Some(text) = core::str::from_utf8(data.payload.as_slice()).ok() else {
        return Ok(());
    };
    let Some(invocation) = oximesh_nexus::invocation::parse(text) else {
        return Ok(());
    };
    if let Some(signature) = mesh_command_gates(
        queue,
        header,
        data,
        &invocation,
        channel_index,
        reply_key,
        auth,
    )? {
        run_mesh_invocation(
            queue,
            header,
            text,
            &invocation,
            channel_index,
            reply_key,
            signature,
        )?;
    }
    Ok(())
}

/// The C++ emoji triggers on a Nexus channel: 🐱/🙂 run `/nexus RSSI`,
/// 🤖 answers with the hops as a reaction. They pass every `/nexus` gate
/// first, as that broadcast command would: REQ_SIG, the replay ring, the
/// MQTT gate and the broadcast rate limit (review H-03, Jenny, 2026-12-22).
fn nexus_emoji(
    queue: &mut TxQueue,
    header: &PacketHeader,
    data: &Data,
    index: usize,
    reply_key: &oximesh_crypto::ChannelKey,
    signature: SignatureState,
) -> Result<(), oximesh_radio::RadioError> {
    const RSSI: &str = "/nexus RSSI";
    let text = data.payload.as_slice();
    let rssi = text.starts_with("🐱".as_bytes()) || text.starts_with("🙂".as_bytes());
    if !rssi && !text.starts_with("🤖".as_bytes()) {
        return Ok(());
    }
    let Some(invocation) = oximesh_nexus::invocation::parse(RSSI) else {
        return Ok(());
    };
    let auth = CommandAuth {
        nexus_channel: true,
        signature,
        dm_key: None,
    };
    let Some(request) =
        mesh_command_gates(queue, header, data, &invocation, index, reply_key, &auth)?
    else {
        return Ok(());
    };
    if rssi {
        run_mesh_invocation(queue, header, RSSI, &invocation, index, reply_key, request)
    } else {
        crate::nexus::ping::hop_reaction(header, index as u8);
        Ok(())
    }
}

/// The gates of C++ `handleReceived` for a command from the air: replay
/// ring, then authorization (a Nexus channel is open unless REQ_SIG asks
/// for a trusted signature; a DM needs ALLOW_DM and a trusted key), then
/// the target and the broadcast rate limit. Rejections are answered unless
/// SILENT_LOG is on or the command was for another node. Replies bypass
/// the packet firewall because a Nexus channel is the operator's
/// management path. The request's signature facts when it may run.
fn mesh_command_gates(
    queue: &mut TxQueue,
    header: &PacketHeader,
    data: &Data,
    invocation: &oximesh_nexus::Invocation<'_>,
    channel_index: usize,
    reply_key: &oximesh_crypto::ChannelKey,
    auth: &CommandAuth,
) -> Result<Option<oximesh_nexus::context::RequestSignature>, oximesh_radio::RadioError> {
    use core::fmt::Write as _;

    use oximesh_nexus::security::bit;
    use oximesh_nexus::Target;

    if header.from.as_u32() == state::our_num() {
        return Ok(None);
    }
    let dm = header.to == NodeNum::from_u32(state::our_num());
    let targeted = matches!(
        invocation.target,
        Target::Device(_) | Target::Node(_) | Target::Mac(_) | Target::Group(_)
    );
    let elsewhere = targeted && !targets_us(&invocation.target);
    let mask = crate::nexus::security::mask();
    let silent = mask & bit::SILENT_LOG != 0;
    let reject = |queue: &mut TxQueue, reason: &str| {
        logln!(
            "nexus: SECURITY rejected command from 0x{:08X}: {reason}",
            header.from.as_u32()
        );
        if silent || elsewhere {
            return Ok(None);
        }
        let mut reply = heapless::String::<200>::new();
        let _ = write!(reply, "OM SECURITY: rejected — {reason}");
        send_mesh_text(queue, header, reply_key, &reply, reply_delay_ms(header)).map(|()| None)
    };

    if mask & bit::BYPASS_RP == 0 && crate::nexus::security::replayed(header.id.as_u32()) {
        let mut reason = heapless::String::<48>::new();
        let _ = write!(reason, "replay detected (packet id {})", header.id.as_u32());
        return reject(queue, &reason);
    }

    let trusted = crate::nexus::security::trusted_signer(header, data);
    // OxiMesh (review NP-02; C++ has no such gate): anyone who can publish
    // to the broker could inject a command as plaintext downlink, so a
    // command that came through MQTT needs a trusted signature, or a PKI DM
    // from a trusted admin key, which a broker cannot forge (Jenny,
    // 2026-12-20; review M-06).
    let via_mqtt = rx_from_mqtt() || header.via_mqtt;
    let refused = if auth.nexus_channel {
        (mask & bit::REQUIRE_SIG != 0 && trusted.is_none())
            .then_some("signature required (REQ_SIG)")
    } else if dm && mask & bit::ALLOW_DM != 0 {
        (!auth
            .dm_key
            .is_some_and(|key| crate::nexus::security::is_authorized_admin(&key)))
        .then_some("DM not authorized (ALLOW_DM, pubkey not in trust list)")
    } else if dm {
        Some("DM not authorized (ALLOW_DM=OFF)")
    } else {
        return Ok(None);
    };
    // Not refused above and PKI: the DM came from a trusted admin key.
    let pki_admin = auth.dm_key.is_some();
    let refused = refused.or_else(|| {
        (via_mqtt && trusted.is_none() && !pki_admin)
            .then_some("came via MQTT without a trusted signature")
    });
    if let Some(reason) = refused {
        return reject(queue, reason);
    }

    match invocation.target {
        Target::Local => {
            if !silent {
                let warning =
                    "OM SECURITY: -local prefix is for local interface only. Use -node over mesh.";
                let delay = reply_delay_ms(header);
                send_mesh_text(queue, header, reply_key, warning, delay)?;
                queue_mesh_reply_to_phone(header, channel_index as u8, warning);
            }
            return Ok(None);
        }
        _ if elsewhere => return Ok(None),
        _ => {}
    }

    if broadcast_rate_limited(&invocation.target) {
        return Ok(None);
    }
    Ok(Some(request_signature(data, auth.signature, trusted)))
}

/// C++ rate-limits broadcast (and group) commands, not targeted ones: one
/// every 5 s, from the mesh and from our own phone alike.
fn broadcast_rate_limited(target: &oximesh_nexus::Target<'_>) -> bool {
    use oximesh_nexus::Target;
    if !matches!(target, Target::Broadcast | Target::Group(_)) {
        return false;
    }
    let now = state::now_ms();
    let last = NEXUS_LAST_BROADCAST_MS.load(Ordering::Relaxed);
    if last != 0 && now.wrapping_sub(last) < 5_000 {
        logln!("nexus: broadcast command rate limited");
        return true;
    }
    NEXUS_LAST_BROADCAST_MS.store(now, Ordering::Relaxed);
    false
}

/// A `/nexus` command our own phone broadcasts runs here too: C++
/// `Router::sendLocal` hands every broadcast we send to our own modules
/// first (`deliverLocal`), and Nexus runs it as an internal packet, so
/// with no channel, signature or replay check. The 5 s broadcast limit
/// still applies; replies go out on the mesh and to the phone, as for a
/// command heard over the air. `-local` never gets here (the phone
/// service answers it), and a targeted command runs only when it names us.
/// `/sf <5-12> <text>` typed in the phone app (Jenny, 2026-12-19): the
/// prefix comes off and the text goes out at that SF, like `TEXTSF`, with
/// the sync word and power of the Meshtastic tier on it. Anything else, an
/// SF out of range or no text included, goes out as typed.
fn pin_sf_prefixed_text(data: &mut Data, id: u32) {
    if data.portnum != PortNum::TextMessageApp {
        return;
    }
    let Some((sf, start)) = sf_prefix(&data.payload) else {
        return;
    };
    let text_len = data.payload.len() - start;
    data.payload.copy_within(start.., 0);
    data.payload.truncate(text_len);
    let (heard, pin) = oximesh_nexus::commands::trace::meshtastic_tx_for_sf(
        &crate::tier_radio::tier_config(),
        crate::tier_radio::home_sf(),
        sf,
    );
    crate::split_tx::pin(id, pin);
    if heard {
        logln!("phone: text 0x{id:08X} goes out at SF{sf}");
    } else {
        logln!(
            "phone: text 0x{id:08X} goes out at SF{sf}, no Meshtastic tier there: main syncword"
        );
    }
}

/// The SF of a `/sf <5-12> <text>` message (`/SF` too) and where its text
/// starts.
fn sf_prefix(payload: &[u8]) -> Option<(u8, usize)> {
    if !payload
        .get(..4)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"/sf "))
    {
        return None;
    }
    let digits = payload[4..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 || digits > 2 {
        return None;
    }
    let sf = payload[4..4 + digits]
        .iter()
        .fold(0u8, |sf, digit| sf * 10 + (digit - b'0'));
    if !(5..=12).contains(&sf) || payload.get(4 + digits) != Some(&b' ') {
        return None;
    }
    let start = 5 + digits;
    let text = payload.len() - start;
    let spaces = payload[start..]
        .iter()
        .take_while(|&&byte| byte == b' ')
        .count();
    (spaces < text).then_some((sf, start + spaces))
}

fn run_own_command(
    queue: &mut TxQueue,
    header: &PacketHeader,
    data: &Data,
    channel_index: usize,
    key: &oximesh_crypto::ChannelKey,
) -> Result<(), oximesh_radio::RadioError> {
    use oximesh_nexus::Target;
    if data.portnum != PortNum::TextMessageApp {
        return Ok(());
    }
    let Some(text) = core::str::from_utf8(data.payload.as_slice()).ok() else {
        return Ok(());
    };
    let Some(invocation) = oximesh_nexus::invocation::parse(text) else {
        return Ok(());
    };
    if matches!(invocation.target, Target::Local)
        || !targets_us(&invocation.target)
        || broadcast_rate_limited(&invocation.target)
    {
        return Ok(());
    }
    logln!("nexus: running our own broadcast command");
    run_mesh_invocation(
        queue,
        header,
        text,
        &invocation,
        channel_index,
        key,
        oximesh_nexus::context::RequestSignature::default(),
    )
}

/// Runs a mesh Nexus invocation and sends its reply (pages 2 s apart,
/// later windows, deferred work), after the target and rate checks.
fn run_mesh_invocation(
    queue: &mut TxQueue,
    header: &PacketHeader,
    text: &str,
    invocation: &oximesh_nexus::Invocation<'_>,
    channel_index: usize,
    reply_key: &oximesh_crypto::ChannelKey,
    request_signature: oximesh_nexus::context::RequestSignature,
) -> Result<(), oximesh_radio::RadioError> {
    let signature = reply_prefix(&request_signature);
    let table = oximesh_nexus::CommandTable::new(oximesh_nexus::commands::COMMANDS);
    let mut context = crate::nexus::NodeContext;
    let mut response = oximesh_nexus::Response::new();
    crate::nexus::set_request(crate::nexus::Request {
        from: header.from.as_u32(),
        channel: channel_index as u8,
        to_us: header.to == NodeNum::from_u32(state::our_num()),
        redirected_to_us: None,
        origin: oximesh_nexus::Origin::Mesh,
        route: crate::nexus::deferred::Route::Mesh(crate::nexus::deferred::MeshRoute {
            header: *header,
            channel_index: channel_index as u8,
            key: reply_key.clone(),
            signature,
        }),
        signature: request_signature,
    });
    let _ = table.dispatch(
        invocation,
        oximesh_nexus::Origin::Mesh,
        &mut context,
        &mut response,
    );
    // R/REDIRECT: answer on another channel or to another node.
    let redirected;
    let (header, channel_index, reply_key) = match response.redirect() {
        Some(redirect) => {
            redirected = redirect_target(header, redirect);
            (&redirected.0, redirected.1, &redirected.2)
        }
        None => (header, channel_index, reply_key),
    };

    // C++ sends report pages 2 s apart (`paging_next_send`).
    let delay = reply_delay_ms(header);
    let mut last_delay = delay;
    for (index, message) in response.pages(signature).enumerate() {
        let page_delay = delay + 2_000 * index as u32;
        last_delay = page_delay;
        send_mesh_text(queue, header, reply_key, message.as_str(), page_delay)?;
        queue_mesh_reply_to_phone(header, channel_index as u8, message.as_str());
    }
    // A report longer than one window goes on later, window by window.
    crate::nexus::paging::start(
        text,
        oximesh_nexus::Origin::Mesh,
        crate::nexus::deferred::Route::Mesh(crate::nexus::deferred::MeshRoute {
            header: *header,
            channel_index: channel_index as u8,
            key: reply_key.clone(),
            signature,
        }),
        &response,
        last_delay,
    );
    if let Some(job) = response.deferred().cloned() {
        let route = crate::nexus::deferred::MeshRoute {
            header: *header,
            channel_index: channel_index as u8,
            key: reply_key.clone(),
            signature,
        };
        crate::nexus::deferred::wait(job, crate::nexus::deferred::Route::Mesh(route));
    }
    logln!(
        "nexus: mesh command '{}' answered on ch {}",
        invocation.command,
        channel_index
    );
    Ok(())
}

/// Hops a packet took, when its hop start is valid (C++ `getHopsAway`).
fn hops_taken(header: &PacketHeader) -> Option<u8> {
    let (start, limit) = (header.hop_start.as_u8(), header.hop_limit.as_u8());
    (start != 0 && start >= limit).then(|| start - limit)
}

/// The command header as if the redirect target had sent it (C++ mock
/// packet): a DM from the node, or a broadcast on the channel.
fn redirect_target(
    header: &PacketHeader,
    redirect: oximesh_nexus::Redirect,
) -> (PacketHeader, usize, oximesh_crypto::ChannelKey) {
    let entry = state::channel_entry_for_index(usize::from(redirect.channel))
        .unwrap_or_else(state::channel_entry);
    let mut mock = *header;
    mock.channel = entry.hash;
    if redirect.to == u32::MAX {
        mock.to = NodeNum::BROADCAST;
    } else {
        mock.from = NodeNum::from_u32(redirect.to);
        mock.to = NodeNum::from_u32(state::our_num());
    }
    (mock, entry.index, entry.key)
}

/// Sends the mesh reply whose storage work has finished (SAVE, LS, ...).
fn send_deferred_replies(queue: &mut TxQueue) {
    let mut first_delay = 0;
    while let Some((route, index, message)) = crate::nexus::deferred::next_ready_page() {
        if index == 0 {
            first_delay = reply_delay_ms(&route.header);
        }
        // Pages 2 s apart, as for direct replies.
        let delay = first_delay + 2_000 * index as u32;
        if let Err(error) =
            send_mesh_text(queue, &route.header, &route.key, message.as_str(), delay)
        {
            logln!("nexus: deferred reply failed: {error:?}");
        }
        queue_mesh_reply_to_phone(&route.header, route.channel_index, message.as_str());
    }
}

/// Queues the phone copy of a mesh command reply.
///
/// The C++ Nexus sends command replies twice: once on the mesh channel and
/// once to the phone. The phone copy uses the originating channel slot so the
/// app shows it in the same channel chat.
fn queue_mesh_reply_to_phone(header: &PacketHeader, channel: u8, text: &str) {
    let Ok(payload) = heapless::Vec::<u8, 233>::from_slice(text.as_bytes()) else {
        return;
    };
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    data.set_payload(payload);
    data.set_reply_id(header.id.as_u32());

    let to = if header.to.is_broadcast() {
        u32::MAX
    } else {
        header.from.as_u32()
    };
    let packet = MeshPacket {
        r#from: state::our_num(),
        to,
        channel,
        r#id: state::next_packet_id(),
        r#hop_limit: 0,
        r#hop_start: 0,
        r#want_ack: false,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    state::queue_phone_packet(packet);
}

fn reply_delay_ms(request: &PacketHeader) -> u32 {
    if request.to.is_broadcast() {
        state::broadcast_reply_jitter_ms()
    } else {
        50
    }
}

fn send_mesh_text(
    queue: &mut TxQueue,
    request: &PacketHeader,
    key: &oximesh_crypto::ChannelKey,
    text: &str,
    delay_ms: u32,
) -> Result<(), oximesh_radio::RadioError> {
    // `no-meshtastic`: a reply over the mesh has nowhere to go.
    if !crate::MESHTASTIC {
        return Ok(());
    }
    let Ok(payload) = heapless::Vec::<u8, 233>::from_slice(text.as_bytes()) else {
        return Ok(());
    };

    let mut reply = Data::default();
    reply.set_portnum(PortNum::TextMessageApp);
    reply.set_payload(payload);
    reply.set_reply_id(request.id.as_u32());

    let to = if request.to.is_broadcast() {
        NodeNum::BROADCAST
    } else {
        request.from
    };
    // A DM reply goes out PKI-encrypted when we know the peer's key, as C++
    // `Router::send` does.
    let peer = pki_peer(to);
    let mut reply_header = own_header(to, request.channel, !to.is_broadcast());

    routing::apply_hop_masks(
        &mut reply_header,
        routing::channel_slot(request.channel),
        Some(reply.portnum),
    );
    let mut frame = [0u8; 255];
    let len = seal_frame(
        &mut reply_header,
        &mut reply,
        key,
        peer.as_ref(),
        true,
        &mut frame,
    )?;
    queue.push_after(
        &frame[..len],
        TxSource::Local,
        delay_ms,
        relay::priority::HIGH,
    );
    queue.track_ack(&reply_header);
    logln!(
        "nexus: tx reply to 0x{:08X} ch=0x{:02X} len={} delay={}ms",
        to.as_u32(),
        request.channel.as_u8(),
        len,
        delay_ms
    );
    Ok(())
}

/// A node's user id, `!` and its number in hex (C++ derives it, never stores
/// it).
pub(crate) fn node_id(num: u32) -> heapless::String<16> {
    let mut id = heapless::String::new();
    let _ = core::fmt::Write::write_fmt(&mut id, format_args!("!{num:08x}"));
    id
}

#[cfg(test)]
mod tests {
    use oximesh_radio::{LinkConfig, LoRaParams};
    use oximesh_time::Millis;

    use super::{PreambleHold, TxQueue, TxSource};
    use crate::airtime;

    fn link() -> LinkConfig {
        LinkConfig::lora(
            869_525_000,
            LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 125_000,
                coding_rate: 5,
            },
            0x24B4,
            16,
        )
    }

    /// Reticulum's packet ends at the RNode; the same bytes naming us as a
    /// Meshtastic node, or a packet with an access code, go on.
    #[cfg(feature = "persona-rnode")]
    #[test]
    fn only_a_certain_rnode_frame_skips_meshtastic() {
        let _lock = crate::state::node_test_lock();
        let rnode = crate::rnode::Engine::new();
        let mut frame = [0u8; 60];
        frame[0] = 0xB0;
        frame[4..8].copy_from_slice(&0x0BAD_CAFEu32.to_le_bytes());
        assert!(super::is_only_rnodes(&rnode, &frame));
        frame[1] = 0x80;
        assert!(!super::is_only_rnodes(&rnode, &frame));
        frame[1] = 0;
        frame[4..8].copy_from_slice(&crate::state::our_num().to_le_bytes());
        assert!(!super::is_only_rnodes(&rnode, &frame));
    }

    #[test]
    fn a_received_packet_reaches_the_phone_with_relay_and_signal() {
        use oximesh_mesh::{ChannelHash, HopLimit, HopStart, NodeNum, PacketHeader, PacketId};
        use oximesh_proto::meshtastic::{Data, MeshPacket_, PortNum};
        let _lock = crate::state::node_test_lock();
        let header = PacketHeader {
            to: NodeNum::BROADCAST,
            from: NodeNum::from_u32(0x1234_5678),
            id: PacketId::from_u32(0xCAFE),
            hop_limit: HopLimit::new(2).unwrap(),
            hop_start: HopStart::new(3).unwrap(),
            channel: ChannelHash::from_u8(8),
            next_hop: 0x9A,
            relay_node: 0x42,
            want_ack: false,
            via_mqtt: false,
        };
        let data = Data {
            portnum: PortNum::TextMessageApp,
            ..Data::default()
        };
        // As handle_received leaves them for the frame: -1211 Hz, CR 4/5,
        // heard at SF9 on side detector 2.
        critical_section::with(|cs| {
            super::RX_SIGNAL
                .borrow(cs)
                .set((-90, -30, Some(-1211), Some(1)))
        });
        super::note_rx_tier(&oximesh_radio::RxInfo {
            len: 10,
            rssi_dbm: -90,
            snr_q4: Some(-30),
            frequency_error_hz: Some(-1211),
            coding_rate: Some(1),
            bitrate_bps: None,
            sync_word: oximesh_radio::SyncWord::Lora(0x24B4),
            frequency_hz: 869_618_000,
            spreading_factor: Some(9),
            detector: 2,
            no_crc: false,
        });
        let packet = super::phone_packet(
            &header,
            &data,
            -90,
            -30,
            0,
            MeshPacket_::AckProofStatus::default(),
            None,
        );
        assert_eq!((packet.relay_node, packet.next_hop), (0x42, 0x9A));
        assert_eq!(packet.rx_rssi(), Some(&-90));
        assert_eq!(packet.rx_snr, -7.5);
        assert_eq!(packet.rx_frequency_error, -1211.0);
        assert_eq!(packet.rx_coding_rate, 1);
        assert_eq!(packet.rx_sf_tier, super::rx_sf_tier());
        assert_eq!(packet.rx_sf_tier & 0x0F, 9);
        assert_eq!(
            *packet.transport_mechanism(),
            MeshPacket_::TransportMechanism::TransportLora
        );
        // From MQTT: marked so, no LoRa-only readings.
        super::RX_FROM_MQTT.store(true, core::sync::atomic::Ordering::Relaxed);
        let packet = super::phone_packet(
            &header,
            &data,
            0,
            0,
            0,
            MeshPacket_::AckProofStatus::default(),
            None,
        );
        super::RX_FROM_MQTT.store(false, core::sync::atomic::Ordering::Relaxed);
        assert_eq!(packet.relay_node, 0x42);
        assert_eq!(
            *packet.transport_mechanism(),
            MeshPacket_::TransportMechanism::TransportMqtt
        );
        assert_eq!(packet.rx_frequency_error, 0.0);
    }

    #[test]
    fn a_meshtastic_frame_on_flrc_is_meshtastic() {
        // Heard 2026-12-19: Cherubi received Delcatty's FLRC texts and the
        // LoRa sync word check dropped each one.
        let mut info = oximesh_radio::RxInfo {
            len: 10,
            rssi_dbm: -60,
            snr_q4: None,
            frequency_error_hz: None,
            coding_rate: None,
            bitrate_bps: Some(1_300_000),
            sync_word: oximesh_radio::SyncWord::Flrc(0x2D4B_D493),
            frequency_hz: 872_000_000,
            spreading_factor: None,
            detector: 0,
            no_crc: false,
        };
        let frame = [0u8; 20];
        assert_eq!(
            super::received_protocol(&info, &frame),
            super::Protocol::Meshtastic
        );
        // LoRa still goes by its sync word.
        info.sync_word = oximesh_radio::SyncWord::Lora(0x0000);
        assert_eq!(
            super::received_protocol(&info, &frame),
            super::Protocol::Unknown
        );
    }

    #[test]
    fn a_frame_from_a_side_detector_is_timed_and_tagged_at_its_sf() {
        // What RxInfo says wins over the link: an SF9 side frame on an SF5
        // link is SF9 (C++ `timingSf` / `rxSfTierFor`).
        let info = oximesh_radio::RxInfo {
            len: 10,
            rssi_dbm: -90,
            snr_q4: Some(20),
            frequency_error_hz: None,
            coding_rate: None,
            bitrate_bps: None,
            sync_word: oximesh_radio::SyncWord::Lora(0x24B4),
            frequency_hz: 869_618_000,
            spreading_factor: Some(9),
            detector: 2,
            no_crc: false,
        };
        super::note_rx_tier(&info);
        let (sf, detector) = critical_section::with(|cs| super::RX_TIER.borrow(cs).get());
        assert_eq!((sf, detector), (9, 2));
    }

    #[test]
    fn a_lora_packet_tells_the_phone_its_frequency_error_and_coding_rate() {
        let signal = (-90, 20, Some(-1211), Some(1));
        let lora = super::meta_from(signal, 20, -90, 0x0B, true);
        assert_eq!(lora.frequency_error_hz, -1211.0);
        assert_eq!(lora.coding_rate, 1);
        assert_eq!(lora.sf_tier, 0x0B);
        // One that came from MQTT has no radio reading of its own.
        let mqtt = super::meta_from(signal, 20, -90, 0, false);
        assert_eq!(mqtt.frequency_error_hz, 0.0);
        assert_eq!(mqtt.coding_rate, 0);
        // A chip that reports neither leaves them 0, as C++.
        let quiet = super::meta_from((-90, 20, None, None), 20, -90, 0x0B, true);
        assert_eq!((quiet.frequency_error_hz, quiet.coding_rate), (0.0, 0));
    }

    #[test]
    fn our_frames_carry_the_bitfield_and_relays_keep_theirs() {
        use oximesh_mesh::{HopLimit, HopStart, NodeNum, PacketHeader, PacketId};
        use oximesh_proto::meshtastic::{Data, PortNum};

        let key = crate::state::channel_key();
        let seal = |from: u32| {
            // NETSCAN's shape: zero-hop broadcast traceroute.
            let mut header = PacketHeader {
                to: NodeNum::BROADCAST,
                from: NodeNum::from_u32(from),
                id: PacketId::from_u32(7),
                hop_limit: HopLimit::new(0).unwrap(),
                hop_start: HopStart::new(0).unwrap(),
                ..PacketHeader::default()
            };
            let mut data = Data::default();
            data.set_portnum(PortNum::TracerouteApp)
                .set_want_response(true)
                .set_request_id(9);
            let mut frame = [0u8; 255];
            let len =
                super::seal_frame(&mut header, &mut data, &key, None, false, &mut frame).unwrap();
            super::decode_frame(&frame[..len], &key).unwrap().1
        };
        let ours = seal(crate::state::our_num());
        let bitfield = ours.bitfield().copied().expect("C++ receivers need it");
        assert_ne!(bitfield & super::BITFIELD_WANT_RESPONSE, 0);
        assert!(seal(0x1234).bitfield().is_none());
    }

    #[test]
    fn a_nexus_dm_reply_is_retried_once_it_leaves_the_queue() {
        use oximesh_mesh::{NodeNum, PacketHeader, PacketId};
        let key = crate::state::channel_key();
        let request = PacketHeader {
            from: NodeNum::from_u32(0x1234_5678),
            to: NodeNum::from_u32(crate::state::our_num()),
            id: PacketId::from_u32(77),
            ..PacketHeader::default()
        };
        let mut queue = TxQueue::new();
        let mut pending = super::PendingAcks::new();
        super::send_mesh_text(&mut queue, &request, &key, "OM: ok", 0).unwrap();
        let tracked = |pending: &super::PendingAcks| {
            pending
                .entries
                .iter()
                .flatten()
                .any(|entry| entry.to == 0x1234_5678)
        };
        assert!(!tracked(&pending), "not before it is sent");
        let queued = queue.pop_front().expect("the reply is queued");
        super::track_sent(&queued, &mut pending);
        assert!(
            tracked(&pending),
            "a DM reply wants an ACK and gets retries"
        );
    }

    #[test]
    fn an_app_packet_with_zero_hops_stays_zero_hop_unless_it_wants_an_ack() {
        use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};
        let _lock = crate::state::node_test_lock();
        let hops = |asked: u8, want_ack: bool| {
            let mut data = Data::default();
            data.set_portnum(PortNum::PrivateApp);
            data.set_payload(heapless::Vec::from_slice(b"hi").unwrap());
            let packet = MeshPacket {
                to: u32::MAX,
                hop_limit: asked,
                want_ack,
                payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
                ..MeshPacket::default()
            };
            let mut queue = TxQueue::new();
            let mut pending = super::PendingAcks::new();
            super::send_local_packet(packet, false, &mut pending, &mut queue).unwrap();
            // The header's flags byte: hop limit in bits 0-2, hop start in 5-7.
            let flags = queue.pop_front().expect("queued").frame[12];
            (flags & 7, flags >> 5)
        };
        let default = crate::state::hop_limit();
        assert_eq!(hops(0, false), (0, 0));
        assert_eq!(hops(2, false), (2, 2));
        assert_eq!(hops(0, true), (default, default));
    }

    /// Frames queued after the phone sends `text` as a broadcast.
    fn frames_after_phone_sends(text: &str) -> usize {
        use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.set_payload(heapless::Vec::from_slice(text.as_bytes()).unwrap());
        let packet = MeshPacket {
            to: u32::MAX,
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        };
        let mut queue = TxQueue::new();
        let mut pending = super::PendingAcks::new();
        super::send_local_packet(packet, false, &mut pending, &mut queue).unwrap();
        queue.len()
    }

    #[test]
    fn sf_prefix_takes_an_sf_from_5_to_12_and_needs_text() {
        assert_eq!(super::sf_prefix(b"/sf 6 Hola"), Some((6, 6)));
        assert_eq!(super::sf_prefix(b"/SF 12  Hola"), Some((12, 8)));
        for typed in [
            &b"/sf 4 Hola"[..],
            b"/sf 13 Hola",
            b"/sf 009 Hola",
            b"/sf x Hola",
            b"/sf 9",
            b"/sf 9   ",
            b"/sf 9Hola",
            b"/sfx 9 Hola",
            b"Hola /sf 9 x",
        ] {
            assert_eq!(super::sf_prefix(typed), None, "{typed:?}");
        }
    }

    #[test]
    fn a_phone_text_with_sf_prefix_goes_out_pinned_without_it() {
        use oximesh_proto::meshtastic::{Data, PortNum};
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.set_payload(heapless::Vec::from_slice(b"/sf 9 Hola").unwrap());
        super::pin_sf_prefixed_text(&mut data, 0x5F00_0001);
        assert_eq!(data.payload.as_slice(), b"Hola");
        assert!(crate::split_tx::is_pinned(0x5F00_0001));

        data.set_payload(heapless::Vec::from_slice(b"/sf 4 Hola").unwrap());
        super::pin_sf_prefixed_text(&mut data, 0x5F00_0002);
        assert_eq!(data.payload.as_slice(), b"/sf 4 Hola");
        assert!(!crate::split_tx::is_pinned(0x5F00_0002));
    }

    #[test]
    fn our_own_nexus_broadcast_also_runs_here() {
        // (The 5 s broadcast limit needs a running clock; the host's
        // stays at 0, which the limit reads as "no command yet".)
        assert_eq!(frames_after_phone_sends("hello mesh"), 1);
        // The command goes out and our own reply follows it.
        assert_eq!(frames_after_phone_sends("/nexus VERSION"), 2);
        // Addressed to another node: it only goes out.
        assert_eq!(
            frames_after_phone_sends("/nexus-device !12345678 VERSION"),
            1
        );
        // Addressed to us: it runs.
        assert_eq!(
            frames_after_phone_sends("/nexus-device !0badc0de VERSION"),
            2
        );
    }

    /// Frames queued (and whether a 🤖 reaction is pending) after an emoji
    /// trigger with packet id `id` arrives on a Nexus channel.
    fn emoji_answers(text: &str, id: u32, via_mqtt: bool) -> (usize, bool) {
        use oximesh_mesh::{NodeNum, PacketHeader, PacketId};
        use oximesh_proto::meshtastic::{Data, PortNum};
        let header = PacketHeader {
            from: NodeNum::from_u32(0x1234_5678),
            to: NodeNum::BROADCAST,
            id: PacketId::from_u32(id),
            via_mqtt,
            ..PacketHeader::default()
        };
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.set_payload(heapless::Vec::from_slice(text.as_bytes()).unwrap());
        let mut queue = TxQueue::new();
        let key = crate::state::channel_key();
        crate::nexus::ping::take_pending_reply();
        super::nexus_emoji(
            &mut queue,
            &header,
            &data,
            0,
            &key,
            super::SignatureState::Absent,
        )
        .unwrap();
        (queue.len(), crate::nexus::ping::take_pending_reply())
    }

    fn set_security_mask(mask: u32) {
        use oximesh_store::nexus_vault::fields;
        crate::state::with_nexus_vault(|vault| vault.set_u32(fields::NEXUS_SECURITY_BITMASK, mask));
    }

    /// Review H-03 (Jenny, 2026-12-22): the emoji triggers pass the same
    /// gates as a `/nexus` command. SILENT_LOG keeps the refusals quiet, so
    /// a refused trigger queues nothing.
    #[test]
    fn emoji_triggers_pass_the_nexus_gates() {
        use oximesh_nexus::security::bit;
        let _lock = crate::state::node_test_lock();
        super::NEXUS_LAST_BROADCAST_MS.store(0, core::sync::atomic::Ordering::Relaxed);
        set_security_mask(bit::SILENT_LOG);
        // Open channel: 🐱 answers with RSSI, 🤖 with a reaction.
        assert_eq!(emoji_answers("🐱", 0xE000_0001, false), (1, false));
        assert_eq!(emoji_answers("🤖", 0xE000_0002, false), (0, true));
        // A replayed id is ignored.
        assert_eq!(emoji_answers("🙂", 0xE000_0001, false), (0, false));
        // Through MQTT without a trusted signature: refused, as /nexus.
        assert_eq!(emoji_answers("🐱", 0xE000_0003, true), (0, false));
        assert_eq!(emoji_answers("🤖", 0xE000_0004, true), (0, false));
        // REQ_SIG: an unsigned trigger gets no answer.
        set_security_mask(bit::SILENT_LOG | bit::REQUIRE_SIG);
        assert_eq!(emoji_answers("🐱", 0xE000_0005, false), (0, false));
        assert_eq!(emoji_answers("🤖", 0xE000_0006, false), (0, false));
        // Without SILENT_LOG the refusal is answered like a command's.
        set_security_mask(bit::REQUIRE_SIG);
        assert_eq!(emoji_answers("🐱", 0xE000_0007, false), (1, false));
        // The 5 s broadcast limit: the host clock reads 0, so a command
        // 100 ms "ago" is just before it.
        set_security_mask(bit::SILENT_LOG);
        super::NEXUS_LAST_BROADCAST_MS.store(
            0u32.wrapping_sub(100),
            core::sync::atomic::Ordering::Relaxed,
        );
        assert_eq!(emoji_answers("🐱", 0xE000_0008, false), (0, false));
        assert_eq!(emoji_answers("🤖", 0xE000_0009, false), (0, false));
        super::NEXUS_LAST_BROADCAST_MS.store(0, core::sync::atomic::Ordering::Relaxed);
        set_security_mask(0);
    }

    /// An IP frame over 255 bytes goes out on FLRC only: LoRa can't carry it.
    #[cfg(all(feature = "ip-modem", feature = "long-frames"))]
    #[test]
    fn long_ip_frames_go_on_flrc_only() {
        let lora = crate::state::link_config();
        let flrc = crate::alt_modem::link(
            &lora,
            &crate::alt_modem::Setting::Flrc(crate::alt_modem::FlrcSetting {
                bitrate_kbps: 1300,
                cr: 2,
                bt: 2,
                preamble_bits: 32,
            }),
        );
        let mut queue = TxQueue::new();
        assert!(!queue.push_ip(&[0x40; 300], lora));
        assert!(queue.push_ip(&[0x40; 255], lora));
        assert!(queue.push_ip(&[0x40; 300], flrc));
        assert!(queue.push_ip(&[0x40; 510], flrc));
        assert_eq!(queue.ip_waiting(), 3);
        assert_eq!(crate::ip_modem::MTU, 505);
    }

    /// Before an IP frame the FLRC receiver listens one frame of its size,
    /// before anything else two of the largest.
    #[cfg(all(feature = "ip-modem", feature = "long-frames"))]
    #[test]
    fn ip_frames_listen_one_frame_of_their_size() {
        use oximesh_mesh::relay;
        let flrc = crate::alt_modem::link(
            &crate::state::link_config(),
            &crate::alt_modem::Setting::Flrc(crate::alt_modem::FlrcSetting {
                bitrate_kbps: 1300,
                cr: 2,
                bt: 2,
                preamble_bits: 32,
            }),
        );
        let mut queue = TxQueue::new();
        assert!(queue.push_ip(&[0x40; 510], flrc));
        let largest = crate::alt_modem::packet_time_ms(510, &flrc);
        assert_eq!(super::alt_listen_ms(queue.front(), &flrc), largest);
        let mut other = TxQueue::new();
        other.push(&[1, 2, 3], TxSource::Local, relay::priority::DEFAULT);
        assert_eq!(super::alt_listen_ms(other.front(), &flrc), 2 * largest);
        assert_eq!(super::alt_listen_ms(None, &flrc), 2 * largest);
    }

    #[test]
    fn priority_frames_are_inserted_ahead_of_normal_traffic() {
        use oximesh_mesh::relay;

        let mut queue = TxQueue::new();
        queue.push(&[1, 2, 3], TxSource::Local, relay::priority::DEFAULT);
        queue.push(&[4, 5], TxSource::Local, relay::priority::ACK);
        assert_eq!(queue.front().unwrap().priority, relay::priority::ACK);
        assert_eq!(queue.entries[1].priority, relay::priority::DEFAULT);
    }

    fn relay_frame(from: u32, id: u32, hop_limit: u8) -> heapless::Vec<u8, 32> {
        use oximesh_mesh::{HopLimit, HopStart, NodeNum, PacketHeader, PacketId};
        let header = PacketHeader {
            to: NodeNum::BROADCAST,
            from: NodeNum::from_u32(from),
            id: PacketId::from_u32(id),
            hop_limit: HopLimit::new(hop_limit).unwrap(),
            hop_start: HopStart::new(3).unwrap(),
            ..PacketHeader::default()
        };
        let mut frame = [0u8; 32];
        let len = header.encode(&mut frame).unwrap();
        heapless::Vec::from_slice(&frame[..len + 4]).unwrap()
    }

    #[test]
    fn tier_split_relays_cross_and_only_their_own_sf_covers_them() {
        use oximesh_mesh::relay::priority;
        use oximesh_store::nexus_vault::fields;
        let saved_lora = crate::state::lora_config();
        let mut lora = saved_lora.clone();
        lora.set_use_preset(false);
        lora.set_bandwidth(62);
        lora.set_spread_factor(5);
        lora.set_coding_rate(5);
        crate::state::test_set_lora(lora);
        let vault = crate::state::with_nexus_vault(|vault| vault.clone());
        let table = |number: u8| {
            let preset = oximesh_hybrid::multi_sf::madtest(number).unwrap();
            crate::state::with_nexus_vault(|vault| {
                vault.set_bytes(fields::MULTI_SF, &preset.config.encode());
                vault.set_bytes(fields::TIER_SPLIT, &preset.splits.encode());
            });
        };
        let heard = |sf| TxSource::Relay { snr_q4: 0, sf };
        let sfs = |queue: &TxQueue| -> std::vec::Vec<u8> {
            queue
                .entries
                .iter()
                .map(|entry| entry.link.unwrap().spreading_factor().unwrap())
                .collect()
        };
        crate::tier_radio::test_side_detectors(true);

        // SPLIT: heard on SF7, out on SF6 only, and back.
        table(2);
        let mut queue = TxQueue::new();
        queue.push(&relay_frame(1, 10, 2), heard(7), priority::DEFAULT);
        queue.push(&relay_frame(1, 11, 2), heard(6), priority::DEFAULT);
        // Not one of the two: the TX tier, as without a split.
        queue.push(&relay_frame(1, 12, 2), heard(8), priority::DEFAULT);
        assert_eq!(sfs(&queue), [6, 7, 7]);
        // A send waits as long as the slowest detector's frames take.
        let main = crate::tier_radio::at_sf(crate::state::link_config(), 5);
        let slowest = crate::tier_radio::slowest_rx_link(main);
        assert_eq!(slowest.spreading_factor(), Some(8));
        // Another relay on SF7 does not reach SF6, one on SF6 does.
        assert!(!queue.note_dupe(1, 10, 7, 1));
        queue.move_to_late_window(1, 10, 7, |_| 5_000);
        assert!(!queue.entries.iter().any(|entry| entry.late));
        assert!(queue.note_dupe(1, 10, 6, 1));
        assert!(!queue.contains(1, 10));
        // The usual relay is dropped whatever SF the other one had.
        assert!(queue.note_dupe(1, 12, 6, 1));

        // A Meshtastic frame heard on SF5's 0x12 is still Meshtastic.
        let info = oximesh_radio::RxInfo {
            len: 20,
            rssi_dbm: -60,
            snr_q4: Some(20),
            frequency_error_hz: None,
            coding_rate: None,
            bitrate_bps: None,
            sync_word: oximesh_radio::SyncWord::Lora(0x1424),
            frequency_hz: 869_618_000,
            spreading_factor: Some(5),
            detector: 0,
            no_crc: false,
        };
        assert_eq!(
            super::received_protocol(&info, &[0u8; 20]),
            super::Protocol::Meshtastic
        );

        // BRIDGE: both, and a duplicate takes away only its own SF's.
        table(4);
        let mut queue = TxQueue::new();
        queue.push(&relay_frame(1, 20, 2), heard(7), priority::DEFAULT);
        assert_eq!(sfs(&queue), [6, 7]);
        assert!(queue.note_dupe(1, 20, 7, 1));
        assert_eq!(sfs(&queue), [6]);
        // Cancelling drops every copy.
        queue.push(&relay_frame(1, 21, 2), heard(6), priority::DEFAULT);
        assert!(queue.cancel(1, 21) && !queue.contains(1, 21));
        // A retry of a hop crosses again; our own frames never do.
        let mut queue = TxQueue::new();
        table(3);
        queue.push_heard(
            &relay_frame(1, 22, 2),
            TxSource::Local,
            0,
            priority::RELIABLE,
            7,
        );
        queue.push(&relay_frame(1, 23, 2), TxSource::Local, 1);
        assert_eq!(sfs(&queue), [6, 7]);

        // KEEP: out on the SF it was heard on, and only a relay there covers it.
        let mut keep = oximesh_hybrid::multi_sf::madtest(3).unwrap().splits;
        keep.meshtastic.mode = oximesh_hybrid::multi_sf::split_mode::KEEP;
        crate::state::with_nexus_vault(|vault| {
            vault.set_bytes(fields::TIER_SPLIT, &keep.encode());
        });
        let mut queue = TxQueue::new();
        queue.push(&relay_frame(1, 30, 2), heard(6), priority::DEFAULT);
        queue.push(&relay_frame(1, 31, 2), heard(7), priority::DEFAULT);
        assert_eq!(sfs(&queue), [6, 7]);
        assert!(!queue.note_dupe(1, 30, 7, 1));
        assert!(queue.note_dupe(1, 30, 6, 1));
        assert_eq!(sfs(&queue), [7]);

        // MeshCore, and power per tier.
        use oximesh_hybrid::multi_sf::protocol::MESHCORE;
        let targets = |sf| crate::tier_radio::split_targets(MESHCORE, sf);
        assert_eq!((targets(5), targets(8), targets(7)), (8, 5, 0));
        let home = crate::state::link_config();
        let link = crate::tier_radio::meshcore_link(home, 5).unwrap();
        assert_eq!(link.spreading_factor(), Some(5));
        // 0x12, not the receive-only hybrid word.
        assert_eq!(link.lora_sync_word(), Some(0x1424));
        let link = crate::tier_radio::meshcore_link(home, 8).unwrap();
        assert_eq!(link.spreading_factor(), Some(8));
        assert_eq!(link.packet.tx_coding.unwrap().denominator(), 8);
        let mut config = crate::tier_radio::tier_config();
        config.side[2].tx_power = 3;
        crate::state::with_nexus_vault(|vault| {
            vault.set_bytes(fields::MULTI_SF, &config.encode());
        });
        assert_eq!(crate::tier_radio::tx_power(&link), 3);
        assert_eq!(
            crate::tier_radio::tx_power(&home),
            crate::state::tx_power_dbm()
        );

        crate::tier_radio::test_side_detectors(false);
        assert_eq!(targets(5), 0);
        crate::state::with_nexus_vault(|slot| *slot = vault);
        crate::state::test_set_lora(saved_lora);
    }

    #[test]
    fn queued_relays_can_be_cancelled_moved_late_and_replaced() {
        use oximesh_mesh::relay::priority;
        let relay = TxSource::Relay { snr_q4: 0, sf: 0 };
        let mut queue = TxQueue::new();
        queue.push(&relay_frame(1, 10, 2), relay, priority::DEFAULT);
        queue.push(&relay_frame(2, 20, 2), relay, priority::DEFAULT);
        queue.push(&relay_frame(3, 30, 2), relay, priority::DEFAULT);
        assert!(queue.cancel(2, 20));
        assert!(!queue.cancel(2, 20));
        // ROUTER_LATE: the first frame waits behind everything else.
        queue.move_to_late_window(1, 10, 0, |_| 5_000);
        assert_eq!(queue.front().unwrap().key, Some((3, 30)));
        assert!(queue.entries[1].late);
        // A copy with more hops left replaces only a lower-hop queued copy.
        assert!(!queue.cancel_lower_hop(3, 30, 2));
        assert!(queue.cancel_lower_hop(3, 30, 3));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn a_text_relay_survives_its_first_duplicate() {
        use oximesh_mesh::relay::priority;
        let mut queue = TxQueue::new();
        let relay = TxSource::Relay { snr_q4: 0, sf: 0 };
        queue.push(&relay_frame(1, 10, 2), relay, priority::HIGH);
        assert!(!queue.note_dupe(1, 10, 0, 2));
        assert!(queue.note_dupe(1, 10, 0, 2));
        assert!(!queue.note_dupe(9, 9, 0, 1));
    }

    #[test]
    fn a_full_queue_gives_up_overdue_late_relays_first() {
        use oximesh_mesh::relay::priority;
        let relay = TxSource::Relay { snr_q4: 0, sf: 0 };
        let mut queue = TxQueue::new();
        for id in 1..=super::TX_QUEUE_SLOTS as u32 {
            queue.push(&relay_frame(1, id, 2), relay, priority::DEFAULT);
        }
        // Due now, and due later.
        queue.move_to_late_window(1, 2, 0, |_| 0);
        queue.move_to_late_window(1, 3, 0, |_| 60_000);
        // Even a frame of the lowest priority goes before an overdue one.
        queue.push(&relay_frame(2, 100, 2), relay, 1);
        assert!(!queue.contains(1, 2) && queue.contains(2, 100));
        // A late one that is not due yet only makes room for a higher
        // priority, and before any other frame does.
        queue.push(&relay_frame(2, 101, 2), relay, priority::DEFAULT);
        assert!(queue.contains(1, 3));
        queue.push(&relay_frame(2, 102, 2), relay, priority::HIGH);
        assert!(!queue.contains(1, 3) && queue.contains(2, 102));
    }

    #[test]
    fn a_repeated_request_gets_the_answer_of_the_first() {
        use oximesh_proto::meshtastic::Routing_::Error;
        let mut pending = super::PendingAcks::new();
        assert_eq!(pending.outcome(1, 5), Error::None);
        pending.note_outcome(1, 5, Some(Error::NotAuthorized));
        assert_eq!(pending.outcome(1, 5), Error::NotAuthorized);
        assert_eq!(pending.outcome(2, 5), Error::None);
        for id in 10..17 {
            pending.note_outcome(1, id, Some(Error::NotAuthorized));
        }
        assert_eq!(pending.outcome(1, 5), Error::NotAuthorized);
        pending.note_outcome(1, 17, Some(Error::NotAuthorized));
        assert_eq!(pending.outcome(1, 5), Error::None);
        // Accepted later: the old refusal is forgotten.
        pending.note_outcome(1, 17, None);
        assert_eq!(pending.outcome(1, 17), Error::None);
    }

    #[test]
    fn replies_use_two_hops_more_than_the_request_used() {
        use oximesh_mesh::{HopLimit, HopStart, PacketHeader};
        let request = |start: u8, limit: u8| PacketHeader {
            hop_start: HopStart::new(start).unwrap(),
            hop_limit: HopLimit::new(limit).unwrap(),
            ..PacketHeader::default()
        };
        let limit = crate::state::hop_limit();
        assert_eq!(limit, 3);
        assert_eq!(super::hop_limit_for_response(&request(3, 3)), 2);
        assert_eq!(super::hop_limit_for_response(&request(3, 2)), 3);
        assert_eq!(super::hop_limit_for_response(&request(7, 1)), 6);
        assert_eq!(super::hop_limit_for_response(&request(0, 0)), 0);
    }

    #[test]
    fn persona_frames_keep_their_own_link() {
        let mut queue = TxQueue::new();
        let link = link();
        queue.push_persona(&[1, 2, 3], link);
        assert_eq!(queue.front().unwrap().link, Some(link));
    }

    #[test]
    fn preamble_hold_gates_until_grace_then_expires() {
        let link = link();
        let start = Millis::from_millis(100);
        let mut hold = PreambleHold::new();

        hold.hold(start, &link);
        assert!(hold.active(start, &link));
        assert!(!hold.peekable(start, &link));

        let grace = start.wrapping_add(airtime::preamble_header_grace_ms(&link));
        assert!(hold.peekable(grace, &link));

        let expired = start.wrapping_add(airtime::max_rx_frame_ms(&link));
        assert!(!hold.active(expired, &link));
    }

    #[test]
    fn a_frame_whose_header_was_read_is_never_cut_off() {
        let link = link();
        let mut hold = PreambleHold::new();
        hold.hold(Millis::from_millis(100), &link);
        let header = Millis::from_millis(130);
        hold.header(header);

        let max = airtime::max_rx_frame_ms(&link);
        let last = header.wrapping_add(max - 1);
        assert!(hold.active(last, &link));
        assert!(!hold.peekable(last, &link));
        assert!(!hold.active(header.wrapping_add(max), &link));

        // The next preamble starts over.
        let next = header.wrapping_add(max + 1);
        hold.hold(next, &link);
        let grace = next.wrapping_add(airtime::preamble_header_grace_ms(&link));
        assert!(hold.peekable(grace, &link));
    }
}
