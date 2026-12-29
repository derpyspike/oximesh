// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Meshtastic firewall, equivalent to C++ Nexus.
//!
//! Tag names and bit numbers are the C++ ones (`DROP` in NexusCommands.cpp,
//! `getNexusDropHex` / `getNexusOutDropHex` in NexusModule.cpp), so the
//! `drop_mask` and `out_drop_mask` in `/nexus.bin` mean the same to both
//! firmwares. [`check_ingress`] follows C++ `shouldDropPacket` rule by rule.

use crate::Tag;

mod invalid;

pub use invalid::{rule as invalid_rule, UserFacts};

/// Token buckets for the seven [`Bucket`]s.
pub type RateLimiter = crate::rate_limit::RateLimiter<7>;

/// Ingress drop bits (vault `drop_mask`), named after the C++ `drop_*` flags.
#[allow(missing_docs)]
pub mod bit {
    pub const NODEINFO: u8 = 0;
    pub const POSITION: u8 = 1;
    pub const TELEMETRY: u8 = 2;
    pub const NEIGHBOR: u8 = 3;
    pub const TRACEROUTE: u8 = 4;
    pub const TRACEROUTE_REMOTE: u8 = 5;
    pub const TRACEROUTE_LOCAL: u8 = 6;
    pub const PRIVATE: u8 = 7;
    pub const HOP6: u8 = 8;
    pub const HOP7: u8 = 9;
    pub const REQ_NODEINFO: u8 = 10;
    pub const REQ_TELEMETRY: u8 = 11;
    pub const REQ_POSITION: u8 = 12;
    pub const ACKS: u8 = 13;
    pub const PKI: u8 = 14;
    pub const PKI_REMOTE: u8 = 15;
    pub const PKI_LOCAL: u8 = 16;
    /// Not a drop: packets from or to favourites skip the firewall.
    pub const FAV_BYPASS: u8 = 17;
    pub const PREHOP: u8 = 18;
    pub const STORE_FORWARD: u8 = 19;
    pub const ADMIN: u8 = 20;
    pub const TEXT: u8 = 21;
    pub const KEYVER: u8 = 22;
    pub const ALERT: u8 = 23;
    pub const WAYPOINT: u8 = 24;
    pub const TRACEROUTE_DIRECT: u8 = 25;
    pub const TRACEROUTE_DIRECT_REMOTE: u8 = 26;
    pub const TRACEROUTE_DIRECT_LOCAL: u8 = 27;
    /// Not a drop: C++ `skip_skip_handle`.
    pub const SKIP_SKIP: u8 = 28;
    pub const RL_TEXT: u8 = 29;
    pub const RL_TRACE: u8 = 30;
    pub const RL_OTHER: u8 = 31;
    pub const TELE_DEVICE: u8 = 32;
    pub const TELE_POWER: u8 = 33;
    pub const TELE_ENV: u8 = 34;
    pub const TELE_OTHER: u8 = 35;
    pub const NO_MQTT: u8 = 36;
    pub const POS_MANUAL: u8 = 37;
    pub const POS_GPS: u8 = 38;
    pub const POS_OTHER: u8 = 39;
    // 40 and 41 are unused (formerly the ping emoji mode).
    pub const RL_NODEINFO: u8 = 42;
    pub const RL_POSITION: u8 = 43;
    pub const RL_TELEMETRY: u8 = 44;
    pub const RL_PRIVATE: u8 = 45;
    pub const BR_NODEINFO: u8 = 46;
    pub const BR_TELEMETRY: u8 = 47;
    pub const BR_POSITION: u8 = 48;
}

/// Egress drop bits (vault `out_drop_mask`), the C++ `drop_out_*` flags.
#[allow(missing_docs)]
pub mod out_bit {
    pub const NODEINFO: u8 = 0;
    pub const POSITION: u8 = 1;
    pub const TELEMETRY: u8 = 2;
    pub const TRACEROUTE: u8 = 3;
    pub const ADMIN: u8 = 4;
    pub const ROUTING: u8 = 5;
}

const fn tag(bit: u8, name: &'static str, aliases: &'static [&'static str]) -> Tag {
    Tag { bit, name, aliases }
}

/// The `DROP` / `UNDROP` targets, in C++ order.
pub const INGRESS_TAGS: &[Tag] = &[
    tag(bit::NODEINFO, "NODEINFO", &["NI"]),
    tag(bit::POSITION, "POSITION", &["PO"]),
    tag(bit::TELEMETRY, "TELEMETRY", &["TL"]),
    tag(bit::NEIGHBOR, "NEIGHBOR", &["NB"]),
    tag(bit::TRACEROUTE, "TRACEROUTE", &["TR"]),
    tag(bit::TRACEROUTE_REMOTE, "TRACEROUTE_REMOTE", &["TRR"]),
    tag(bit::TRACEROUTE_LOCAL, "TRACEROUTE_LOCAL", &["TRL"]),
    tag(bit::PRIVATE, "PRIVATE", &["PR"]),
    tag(bit::HOP6, "HOP6", &["H6"]),
    tag(bit::HOP7, "HOP7", &["H7"]),
    tag(bit::REQ_NODEINFO, "REQ_NODEINFO", &["RNI"]),
    tag(bit::REQ_TELEMETRY, "REQ_TELEMETRY", &["RTL"]),
    tag(bit::REQ_POSITION, "REQ_POSITION", &["RPO"]),
    tag(bit::BR_NODEINFO, "BR_NODEINFO", &["BRNI"]),
    tag(bit::BR_TELEMETRY, "BR_TELEMETRY", &["BRTL"]),
    tag(bit::BR_POSITION, "BR_POSITION", &["BRPO"]),
    tag(bit::ACKS, "ACKS", &["AK"]),
    tag(bit::PKI, "PKI", &["PK"]),
    tag(bit::PKI_REMOTE, "PKI_REMOTE", &["PKR"]),
    tag(bit::PKI_LOCAL, "PKI_LOCAL", &["PKL"]),
    tag(bit::FAV_BYPASS, "FAV_BYPASS", &["FB"]),
    tag(bit::PREHOP, "PREHOP", &["PH"]),
    tag(bit::STORE_FORWARD, "STORE_FORWARD", &["SF"]),
    tag(bit::ADMIN, "ADMIN", &["AD"]),
    tag(bit::TEXT, "TEXT", &["TX"]),
    tag(bit::KEYVER, "KEYVER", &["KV"]),
    tag(bit::ALERT, "ALERT", &["AL"]),
    tag(bit::WAYPOINT, "WAYPOINT", &["WP"]),
    tag(
        bit::TRACEROUTE_DIRECT,
        "TRACEROUTE_DIRECT",
        &["TRD", "TR_DIRECT"],
    ),
    tag(
        bit::TRACEROUTE_DIRECT_REMOTE,
        "TRACEROUTE_DIRECT_REMOTE",
        &["TRDR", "TR_DIRECT_REMOTE"],
    ),
    tag(
        bit::TRACEROUTE_DIRECT_LOCAL,
        "TRACEROUTE_DIRECT_LOCAL",
        &["TRDL", "TR_DIRECT_LOCAL"],
    ),
    tag(bit::SKIP_SKIP, "SKIP_SKIP", &["SS"]),
    tag(bit::RL_TEXT, "RL_TEXT", &["RLTX"]),
    tag(bit::RL_TRACE, "RL_TRACE", &["RLTR"]),
    tag(bit::RL_OTHER, "RL_OTHER", &["RLOT"]),
    tag(bit::RL_NODEINFO, "RL_NODEINFO", &["RLNI"]),
    tag(bit::RL_POSITION, "RL_POSITION", &["RLPO"]),
    tag(bit::RL_TELEMETRY, "RL_TELEMETRY", &["RLTL"]),
    tag(bit::RL_PRIVATE, "RL_PRIVATE", &["RLPR"]),
    tag(bit::TELE_DEVICE, "TELE_DEVICE", &["TD"]),
    tag(bit::TELE_POWER, "TELE_POWER", &["TP"]),
    tag(bit::TELE_ENV, "TELE_ENV", &["TE"]),
    tag(bit::TELE_OTHER, "TELE_OTHER", &["TO"]),
    tag(bit::NO_MQTT, "NO_MQTT", &["NM"]),
    tag(bit::POS_MANUAL, "POS_MANUAL", &["PM"]),
    tag(bit::POS_GPS, "POS_GPS", &["PG"]),
    tag(bit::POS_OTHER, "POS_OTHER", &["POO"]),
];

/// How C++ `DROPS` lists active drop-mask bits: its own short labels, in
/// its own order. (C++ also lists alerts, zero-hop and channel lists there;
/// they join when those features are ported.)
pub const DROPS_LABELS: &[(&str, u8)] = &[
    ("NI", bit::NODEINFO),
    ("PO", bit::POSITION),
    ("POM", bit::POS_MANUAL),
    ("POG", bit::POS_GPS),
    ("POO", bit::POS_OTHER),
    ("TL", bit::TELEMETRY),
    ("TLD", bit::TELE_DEVICE),
    ("TLP", bit::TELE_POWER),
    ("TLE", bit::TELE_ENV),
    ("TO", bit::TELE_OTHER),
    ("NB", bit::NEIGHBOR),
    ("TR", bit::TRACEROUTE),
    ("RTR", bit::TRACEROUTE_REMOTE),
    ("LTR", bit::TRACEROUTE_LOCAL),
    ("PV", bit::PRIVATE),
    ("H6", bit::HOP6),
    ("H7", bit::HOP7),
    ("AK", bit::ACKS),
    ("FB", bit::FAV_BYPASS),
    ("PK", bit::PKI),
    ("PKR", bit::PKI_REMOTE),
    ("PKL", bit::PKI_LOCAL),
    ("PH", bit::PREHOP),
    ("SF", bit::STORE_FORWARD),
    ("AD", bit::ADMIN),
    ("TX", bit::TEXT),
    ("KV", bit::KEYVER),
    ("AL", bit::ALERT),
    ("WP", bit::WAYPOINT),
    ("TRD", bit::TRACEROUTE_DIRECT),
    ("TRDR", bit::TRACEROUTE_DIRECT_REMOTE),
    ("TRDL", bit::TRACEROUTE_DIRECT_LOCAL),
    ("SS", bit::SKIP_SKIP),
    ("NM", bit::NO_MQTT),
    ("RLTX", bit::RL_TEXT),
    ("RLTR", bit::RL_TRACE),
    ("RLOT", bit::RL_OTHER),
    ("RLNI", bit::RL_NODEINFO),
    ("RLPO", bit::RL_POSITION),
    ("RLTL", bit::RL_TELEMETRY),
    ("RLPR", bit::RL_PRIVATE),
    ("RNI", bit::REQ_NODEINFO),
    ("RTL", bit::REQ_TELEMETRY),
    ("RPO", bit::REQ_POSITION),
    ("BRNI", bit::BR_NODEINFO),
    ("BRTL", bit::BR_TELEMETRY),
    ("BRPO", bit::BR_POSITION),
];

/// The drop-mask part of C++ `FIREWALL` status: the `DROPS` labels up to
/// `SS`, without `TO`.
pub const FIREWALL_LABELS: &[(&str, u8)] = &[
    ("NI", bit::NODEINFO),
    ("PO", bit::POSITION),
    ("POM", bit::POS_MANUAL),
    ("POG", bit::POS_GPS),
    ("POO", bit::POS_OTHER),
    ("TL", bit::TELEMETRY),
    ("TLD", bit::TELE_DEVICE),
    ("TLP", bit::TELE_POWER),
    ("TLE", bit::TELE_ENV),
    ("NB", bit::NEIGHBOR),
    ("TR", bit::TRACEROUTE),
    ("RTR", bit::TRACEROUTE_REMOTE),
    ("LTR", bit::TRACEROUTE_LOCAL),
    ("PV", bit::PRIVATE),
    ("H6", bit::HOP6),
    ("H7", bit::HOP7),
    ("AK", bit::ACKS),
    ("FB", bit::FAV_BYPASS),
    ("PK", bit::PKI),
    ("PKR", bit::PKI_REMOTE),
    ("PKL", bit::PKI_LOCAL),
    ("PH", bit::PREHOP),
    ("SF", bit::STORE_FORWARD),
    ("AD", bit::ADMIN),
    ("TX", bit::TEXT),
    ("KV", bit::KEYVER),
    ("AL", bit::ALERT),
    ("WP", bit::WAYPOINT),
    ("TRD", bit::TRACEROUTE_DIRECT),
    ("TRDR", bit::TRACEROUTE_DIRECT_REMOTE),
    ("TRDL", bit::TRACEROUTE_DIRECT_LOCAL),
    ("SS", bit::SKIP_SKIP),
];

/// How C++ lists active out-drop bits. C++ appends `FB` when the ingress
/// FAV_BYPASS bit is set, since that bypass applies to output too.
pub const OUTDROPS_LABELS: &[(&str, u8)] = &[
    ("NI", out_bit::NODEINFO),
    ("PO", out_bit::POSITION),
    ("TL", out_bit::TELEMETRY),
    ("TR", out_bit::TRACEROUTE),
    ("AD", out_bit::ADMIN),
    ("RO", out_bit::ROUTING),
];

/// The `OUTDROP` / `UNOUTDROP` targets.
pub const EGRESS_TAGS: &[Tag] = &[
    tag(out_bit::NODEINFO, "NODEINFO", &["NI"]),
    tag(out_bit::POSITION, "POSITION", &["PO"]),
    tag(out_bit::TELEMETRY, "TELEMETRY", &["TL"]),
    tag(out_bit::TRACEROUTE, "TRACEROUTE", &["TR"]),
    tag(out_bit::ADMIN, "ADMIN", &["AD"]),
    tag(out_bit::ROUTING, "ROUTING", &["RO"]),
];

/// Meshtastic port numbers the rules look at (`portnums.proto`).
#[allow(missing_docs)]
pub mod port {
    pub const TEXT_MESSAGE: u32 = 1;
    pub const POSITION: u32 = 3;
    pub const NODEINFO: u32 = 4;
    pub const ROUTING: u32 = 5;
    pub const ADMIN: u32 = 6;
    pub const TEXT_MESSAGE_COMPRESSED: u32 = 7;
    pub const WAYPOINT: u32 = 8;
    pub const ALERT: u32 = 11;
    pub const KEY_VERIFICATION: u32 = 12;
    pub const STORE_FORWARD_PLUSPLUS: u32 = 35;
    pub const STORE_FORWARD: u32 = 65;
    pub const TELEMETRY: u32 = 67;
    pub const TRACEROUTE: u32 = 70;
    pub const NEIGHBORINFO: u32 = 71;
}

/// Where a position came from (`Position.location_source`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionSource {
    /// `LOC_UNSET`.
    Unset,
    /// `LOC_MANUAL`.
    Manual,
    /// `LOC_INTERNAL` or `LOC_EXTERNAL`: a GPS.
    Gps,
    /// Any later source value.
    Other,
}

impl PositionSource {
    /// Classifies a `location_source` value.
    pub const fn from_proto(value: u32) -> Self {
        match value {
            0 => Self::Unset,
            1 => Self::Manual,
            2 | 3 => Self::Gps,
            _ => Self::Other,
        }
    }
}

/// Which metrics a telemetry packet carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TelemetryKind {
    /// `device_metrics`.
    Device,
    /// `power_metrics`.
    Power,
    /// `environment_metrics`.
    Environment,
    /// Any other variant.
    Other,
}

/// What the rules need from a decoded payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoded<'a> {
    /// `Data.portnum`.
    pub port: u32,
    /// `Data.want_response`.
    pub want_response: bool,
    /// The `ok_to_mqtt` bit, or `None` when the packet has no bitfield.
    pub ok_to_mqtt: Option<bool>,
    /// Position source, for position packets that decode.
    pub position_source: Option<PositionSource>,
    /// Metrics kind, for telemetry packets that decode.
    pub telemetry: Option<TelemetryKind>,
    /// (`latitude_i`, `longitude_i`), for position packets that decode.
    pub position: Option<(i32, i32)>,
    /// The user, for NodeInfo packets that decode.
    pub user: Option<UserFacts>,
    /// The payload bytes, for signature matching.
    pub payload: &'a [u8],
}

/// A received packet, as the firewall sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    /// Sender node number.
    pub from: u32,
    /// Recipient node number, `0xFFFFFFFF` for broadcast.
    pub to: u32,
    /// Hop limit the sender started with.
    pub hop_start: u8,
    /// Hops left.
    pub hop_limit: u8,
    /// Low byte of the relaying node.
    pub relay_node: u8,
    /// Encrypted to us (or by us) with PKI rather than a channel key.
    pub pki: bool,
    /// The payload, when it could be decoded.
    pub decoded: Option<Decoded<'a>>,
}

/// What the caller knows about the packet's nodes and channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// Our own node number.
    pub our_num: u32,
    /// Arrived on a Nexus control channel, which is never filtered.
    pub nexus_channel: bool,
    /// The sender is a favourite.
    pub from_favorite: bool,
    /// The recipient is a favourite (unicast only).
    pub to_favorite: bool,
    /// The sender is on the Nexus ignore list.
    pub from_ignored: bool,
    /// The relay byte is in the relay drop mask.
    pub relay_dropped: bool,
    /// A Nexus `TRACE` is running: traceroutes pass untouched.
    pub tracing: bool,
}

/// Why a packet is dropped: a tag, or a node list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A `DROP` tag (bit number in `drop_mask`).
    Tag(u8),
    /// The sender is on the Nexus ignore list.
    Ignored,
    /// The relay is in the relay drop mask.
    Relay,
    /// The channel hash is on the PRBLOCK list.
    PrivateBlocked,
    /// The PRALLOW list is in use and the channel hash is not on it.
    PrivateNotAllowed,
    /// The packet's rate-limit bucket is empty.
    RateLimited(Bucket),
    /// An INVALID filter (bit number in `invalid_mask`).
    Invalid(u8),
    /// The payload contains an FSIG signature.
    Signature,
}

/// Why the firewall let a packet through without checking its rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bypass {
    /// Received on a Nexus or trusted channel.
    NexusChannel,
    /// From (or to) a favourite while FAV_BYPASS is on.
    Favorite,
}

/// Firewall counters since boot (C++ `fw_*`, shown by FIREWALLSTATS).
/// Rate-limit drops are counted by the [`RateLimiter`] instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    /// Decoded packets checked (C++ `fw_total_processed`).
    pub processed: u32,
    /// Let through on a Nexus or trusted channel.
    pub nexus_bypass: u32,
    /// Let through for a favourite.
    pub favorite_bypass: u32,
    /// Drops per DROP tag, by `drop_mask` bit.
    pub tags: [u32; 64],
    /// Drops of our own packets, by `out_drop_mask` bit.
    pub out_tags: [u32; 8],
    /// Drops by relay byte (RDROP).
    pub relay: u32,
    /// Drops from ignored nodes (NIGN).
    pub ignored: u32,
    /// Undecodable drops on the PRBLOCK list.
    pub private_blocked: u32,
    /// Undecodable drops not on the PRALLOW list.
    pub private_not_allowed: u32,
    /// FSIG drops.
    pub signature: u32,
    /// Drops per INVALID filter, by `invalid_mask` bit.
    pub invalid: [u32; 5],
    /// Packets from nodes ignored in the NodeDB or `lora.ignore_incoming`
    /// (C++ `fw_vanilla_ignored`).
    pub vanilla_ignored: u32,
    /// Relays kept because the dupe's relayer is in the IDR mask
    /// (C++ `fw_drop_idr`).
    pub idr: u32,
}

impl Default for Stats {
    fn default() -> Self {
        Self::new()
    }
}

impl Stats {
    /// All zero.
    pub const fn new() -> Self {
        Self {
            processed: 0,
            nexus_bypass: 0,
            favorite_bypass: 0,
            tags: [0; 64],
            out_tags: [0; 8],
            relay: 0,
            ignored: 0,
            private_blocked: 0,
            private_not_allowed: 0,
            signature: 0,
            invalid: [0; 5],
            vanilla_ignored: 0,
            idr: 0,
        }
    }

    /// Counts a bypass.
    pub fn count_bypass(&mut self, bypass: Bypass) {
        let counter = match bypass {
            Bypass::NexusChannel => &mut self.nexus_bypass,
            Bypass::Favorite => &mut self.favorite_bypass,
        };
        *counter = counter.wrapping_add(1);
    }

    /// Counts an ingress or undecodable drop.
    pub fn count_drop(&mut self, reason: Reason) {
        let counter = match reason {
            Reason::Tag(bit) => &mut self.tags[usize::from(bit % 64)],
            Reason::Ignored => &mut self.ignored,
            Reason::Relay => &mut self.relay,
            Reason::PrivateBlocked => &mut self.private_blocked,
            Reason::PrivateNotAllowed => &mut self.private_not_allowed,
            Reason::Invalid(rule) => &mut self.invalid[usize::from(rule % 5)],
            Reason::Signature => &mut self.signature,
            Reason::RateLimited(_) => return,
        };
        *counter = counter.wrapping_add(1);
    }

    /// Counts a drop of one of our own packets.
    pub fn count_out(&mut self, out_bit: u8) {
        let counter = &mut self.out_tags[usize::from(out_bit % 8)];
        *counter = counter.wrapping_add(1);
    }

    /// Every drop C++ adds to the FIREWALLSTATS total except rate limits:
    /// tags, out tags, lists, signatures and ignored nodes (INVALID drops
    /// are not in it).
    pub fn drops(&self) -> u32 {
        let lists = [
            self.relay,
            self.ignored,
            self.private_blocked,
            self.private_not_allowed,
            self.signature,
            self.vanilla_ignored,
        ];
        self.tags
            .iter()
            .chain(&self.out_tags)
            .chain(&lists)
            .fold(0u32, |total, count| total.wrapping_add(*count))
    }
}

/// One FSIG slot (vault `signatures`, C++ `NexusSignature`): payloads
/// containing these bytes are dropped. `len` 0 is an empty slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signature {
    /// The bytes; only the first `len` count.
    pub bytes: [u8; 16],
    /// Number of bytes, 0 to 16.
    pub len: u8,
}

impl Signature {
    /// True when `payload` contains the signature (an empty slot never matches).
    pub fn found_in(&self, payload: &[u8]) -> bool {
        let needle = &self.bytes[..usize::from(self.len.min(16))];
        !needle.is_empty() && payload.windows(needle.len()).any(|window| window == needle)
    }
}

/// The rate-limit buckets, in C++ `rl_tokens` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bucket {
    /// Text messages.
    Text,
    /// Traceroutes.
    Trace,
    /// Every port without its own bucket.
    Other,
    /// NodeInfo.
    NodeInfo,
    /// Positions.
    Position,
    /// Telemetry.
    Telemetry,
    /// Packets this node cannot decode.
    Private,
}

impl Bucket {
    /// Every bucket, in index order.
    pub const ALL: [Bucket; 7] = [
        Bucket::Text,
        Bucket::Trace,
        Bucket::Other,
        Bucket::NodeInfo,
        Bucket::Position,
        Bucket::Telemetry,
        Bucket::Private,
    ];

    /// Index into limits, tokens and counters.
    pub fn index(self) -> usize {
        self as usize
    }

    /// Two-letter code in RLS and the RL limits view.
    pub fn code(self) -> &'static str {
        ["TX", "TR", "OT", "NI", "PO", "TL", "PR"][self.index()]
    }

    /// The `drop_mask` tag that enables the bucket.
    pub fn enable_bit(self) -> u8 {
        [
            bit::RL_TEXT,
            bit::RL_TRACE,
            bit::RL_OTHER,
            bit::RL_NODEINFO,
            bit::RL_POSITION,
            bit::RL_TELEMETRY,
            bit::RL_PRIVATE,
        ][self.index()]
    }

    fn for_port(port: u32) -> Self {
        match port {
            port::TEXT_MESSAGE | port::TEXT_MESSAGE_COMPRESSED => Bucket::Text,
            port::TRACEROUTE => Bucket::Trace,
            port::NODEINFO => Bucket::NodeInfo,
            port::POSITION => Bucket::Position,
            port::TELEMETRY => Bucket::Telemetry,
            _ => Bucket::Other,
        }
    }
}

/// The firewall configuration from the vault.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// `drop_mask`: the DROP tags.
    pub drop_mask: u64,
    /// `invalid_mask`: the INVALID filters.
    pub invalid_mask: u32,
    /// The PRALLOW and PRBLOCK lists.
    pub private: PrivateLists,
    /// Packets per hour for each [`Bucket`]; 0 is off.
    pub rate_limits: [u16; 7],
    /// The FSIG signature slots.
    pub signatures: [Signature; 8],
}

impl Rules {
    /// Only these DROP tags, nothing else configured.
    pub fn drops(drop_mask: u64) -> Self {
        Self {
            drop_mask,
            ..Self::default()
        }
    }

    fn on(&self, bit: u8) -> bool {
        self.drop_mask & (1 << bit) != 0
    }

    /// C++ `checkRateLimit`: a bucket applies when its RL tag is on and its
    /// limit is not 0; otherwise the packet passes uncounted.
    fn rate_limit(&self, bucket: Bucket, limiter: &mut RateLimiter, now_ms: u32) -> Option<Reason> {
        let limit = self.rate_limits[bucket.index()];
        if !self.on(bucket.enable_bit()) || limit == 0 {
            return None;
        }
        (!limiter.allow(bucket.index(), &self.rate_limits, now_ms))
            .then_some(Reason::RateLimited(bucket))
    }
}

/// A received packet this node cannot decode: another mesh's channel or a
/// DM between two other nodes. Only its plain header is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opaque {
    /// Sender node number.
    pub from: u32,
    /// Recipient node number, `0xFFFFFFFF` for broadcast.
    pub to: u32,
    /// The one-byte channel hash; 0 for PKI DMs.
    pub channel_hash: u8,
    /// Hop limit the sender started with.
    pub hop_start: u8,
}

/// The PRIVATE channel lists (vault `ch_whitelist` / `ch_blacklist`):
/// channel hashes to allow only, or to block. Zero entries are empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrivateLists {
    /// PRALLOW: when any entry is set, only these hashes pass.
    pub allow: [u32; 16],
    /// PRBLOCK: these hashes are dropped.
    pub block: [u32; 16],
}

/// Whether an undecodable packet is dropped, and why (C++
/// `shouldDropPrivate`). `now_ms` is the uptime clock for rate limits.
pub fn check_private(
    rules: &Rules,
    limiter: &mut RateLimiter,
    now_ms: u32,
    packet: &Opaque,
    facts: &Facts,
) -> Option<Reason> {
    let on = |bit: u8| rules.on(bit);
    let lists = &rules.private;
    let drop = |bit: u8| on(bit).then_some(Reason::Tag(bit));

    // FAV_BYPASS wins over every drop rule, RDROP and NIGN included, as in
    // check_ingress (review H-09, Jenny, 2026-12-22).
    if on(bit::FAV_BYPASS) && (facts.from_favorite || (packet.to != BROADCAST && facts.to_favorite))
    {
        return None;
    }
    if facts.relay_dropped {
        return Some(Reason::Relay);
    }
    if facts.from_ignored {
        return Some(Reason::Ignored);
    }
    // A PKI DM between two other nodes (C++ `looksLikeForeignPKI`).
    let foreign_pki =
        packet.channel_hash == 0 && packet.to != BROADCAST && packet.to != facts.our_num;
    if foreign_pki {
        if let Some(reason) = drop(bit::PKI).or_else(|| drop(bit::PKI_REMOTE)) {
            return Some(reason);
        }
    }
    let hash = u32::from(packet.channel_hash);
    if lists.block.iter().any(|&entry| entry != 0 && entry == hash) {
        return Some(Reason::PrivateBlocked);
    }
    let allow_active = lists.allow.iter().any(|&entry| entry != 0);
    // C++ counts only non-zero entries; an empty slot (0) must not allow
    // hash 0 (review CR-04).
    if allow_active && !lists.allow.iter().any(|&entry| entry != 0 && entry == hash) {
        return Some(Reason::PrivateNotAllowed);
    }
    if let Some(reason) = rules.rate_limit(Bucket::Private, limiter, now_ms) {
        return Some(reason);
    }
    drop(bit::PRIVATE)
        .or_else(|| (packet.hop_start == 6).then(|| drop(bit::HOP6)).flatten())
        .or_else(|| (packet.hop_start == 7).then(|| drop(bit::HOP7)).flatten())
}

const BROADCAST: u32 = 0xFFFF_FFFF;

impl Packet<'_> {
    fn hops_used(&self) -> u8 {
        self.hop_start.saturating_sub(self.hop_limit)
    }

    /// C++ `classifyHopStart(p) == VALID`.
    fn hop_start_valid(&self) -> bool {
        if self.hop_start < self.hop_limit {
            return false;
        }
        // hop_start 0 is a modern zero-hop packet only when it has a bitfield.
        self.hop_start != 0 || self.decoded.is_some_and(|data| data.ok_to_mqtt.is_some())
    }
}

/// The `out_drop_mask` bit that stops one of our own packets, or `None` to
/// send it (C++ `shouldDropOutput`). `facts.nexus_channel` covers the Nexus
/// and trusted channels; `to` is the recipient, `port` the payload port.
pub fn check_egress(
    out_drop_mask: u64,
    drop_mask: u64,
    to: u32,
    port: u32,
    facts: &Facts,
) -> Option<u8> {
    if facts.nexus_channel {
        return None;
    }
    if drop_mask & (1 << bit::FAV_BYPASS) != 0 && to != BROADCAST && facts.to_favorite {
        return None;
    }
    let rule = match port {
        port::NODEINFO => out_bit::NODEINFO,
        port::POSITION => out_bit::POSITION,
        port::TELEMETRY => out_bit::TELEMETRY,
        port::TRACEROUTE => out_bit::TRACEROUTE,
        port::ADMIN => out_bit::ADMIN,
        port::ROUTING => out_bit::ROUTING,
        _ => return None,
    };
    (out_drop_mask & (1 << rule) != 0).then_some(rule)
}

/// Whether a received packet skips the firewall rules, and why: a Nexus
/// channel, then a favourite when FAV_BYPASS is on. [`check_ingress`]
/// applies this first; it is public so callers can count bypasses.
pub fn ingress_bypass(rules: &Rules, packet: &Packet, facts: &Facts) -> Option<Bypass> {
    if facts.nexus_channel {
        return Some(Bypass::NexusChannel);
    }
    let favorite = facts.from_favorite || (packet.to != BROADCAST && facts.to_favorite);
    (rules.on(bit::FAV_BYPASS) && favorite).then_some(Bypass::Favorite)
}

/// Whether a received packet is dropped, and why (C++ `shouldDropPacket`).
///
/// `now_ms` is the uptime clock for rate limits.
pub fn check_ingress(
    rules: &Rules,
    limiter: &mut RateLimiter,
    now_ms: u32,
    packet: &Packet,
    facts: &Facts,
) -> Option<Reason> {
    let on = |bit: u8| rules.on(bit);
    let drop = |bit: u8| on(bit).then_some(Reason::Tag(bit));

    if ingress_bypass(rules, packet, facts).is_some() {
        return None;
    }
    // Node lists.
    if facts.from_ignored {
        return Some(Reason::Ignored);
    }
    if facts.relay_dropped {
        return Some(Reason::Relay);
    }
    if packet.from != facts.our_num && !packet.hop_start_valid() {
        if let Some(reason) = drop(bit::PREHOP) {
            return Some(reason);
        }
    }
    // PKI packets: only the PKI rules apply.
    if packet.pki {
        let local = packet.from == facts.our_num || packet.to == facts.our_num;
        if local && (on(bit::PKI_LOCAL) || on(bit::PKI)) {
            return Some(Reason::Tag(bit::PKI_LOCAL));
        }
        if !local {
            return drop(bit::PKI).or_else(|| drop(bit::PKI_REMOTE));
        }
        return None;
    }
    if packet.hop_start == 6 {
        if let Some(reason) = drop(bit::HOP6) {
            return Some(reason);
        }
    }
    if packet.hop_start == 7 {
        if let Some(reason) = drop(bit::HOP7) {
            return Some(reason);
        }
    }
    let data = packet.decoded?;
    check_decoded(rules, limiter, now_ms, &data, packet, facts)
}

/// The per-port rules for a decoded payload.
fn check_decoded(
    rules: &Rules,
    limiter: &mut RateLimiter,
    now_ms: u32,
    data: &Decoded,
    packet: &Packet,
    facts: &Facts,
) -> Option<Reason> {
    let drop = |bit: u8| rules.on(bit).then_some(Reason::Tag(bit));
    let port = data.port;
    if port == port::ROUTING {
        if let Some(reason) = drop(bit::ACKS) {
            return Some(reason);
        }
    }
    if data.want_response {
        // Requests for our info, then broadcast requests.
        let request = match port {
            port::NODEINFO => Some((bit::REQ_NODEINFO, bit::BR_NODEINFO)),
            port::POSITION => Some((bit::REQ_POSITION, bit::BR_POSITION)),
            port::TELEMETRY => Some((bit::REQ_TELEMETRY, bit::BR_TELEMETRY)),
            _ => None,
        };
        if let Some((any, broadcast)) = request {
            if let Some(reason) = drop(any) {
                return Some(reason);
            }
            if packet.to == BROADCAST {
                if let Some(reason) = drop(broadcast) {
                    return Some(reason);
                }
            }
        }
    }
    if let Some(reason) = rules.rate_limit(Bucket::for_port(port), limiter, now_ms) {
        return Some(reason);
    }
    if let Some(rule) = invalid::check(rules.invalid_mask, packet.from, data) {
        return Some(Reason::Invalid(rule));
    }

    let port_rule = match port {
        port::NODEINFO => drop(bit::NODEINFO),
        port::POSITION => drop(bit::POSITION).or_else(|| match data.position_source? {
            PositionSource::Manual => drop(bit::POS_MANUAL),
            PositionSource::Gps => drop(bit::POS_GPS),
            PositionSource::Other => drop(bit::POS_OTHER),
            PositionSource::Unset => None,
        }),
        port::TELEMETRY => drop(bit::TELEMETRY).or_else(|| match data.telemetry? {
            TelemetryKind::Device => drop(bit::TELE_DEVICE),
            TelemetryKind::Power => drop(bit::TELE_POWER),
            TelemetryKind::Environment => drop(bit::TELE_ENV),
            TelemetryKind::Other => drop(bit::TELE_OTHER),
        }),
        _ => None,
    };
    if port_rule.is_some() {
        return port_rule;
    }
    if data.ok_to_mqtt == Some(false) {
        if let Some(reason) = drop(bit::NO_MQTT) {
            return Some(reason);
        }
    }

    // C++ lets every traceroute through while its own TRACE runs, before
    // the traceroute rules and the payload signatures.
    if port == port::TRACEROUTE && facts.tracing {
        return None;
    }
    let simple = match port {
        port::NEIGHBORINFO => drop(bit::NEIGHBOR),
        port::TRACEROUTE => drop(bit::TRACEROUTE),
        port::STORE_FORWARD | port::STORE_FORWARD_PLUSPLUS => drop(bit::STORE_FORWARD),
        port::ADMIN => drop(bit::ADMIN),
        port::TEXT_MESSAGE | port::TEXT_MESSAGE_COMPRESSED => drop(bit::TEXT),
        port::KEY_VERIFICATION => drop(bit::KEYVER),
        port::ALERT => drop(bit::ALERT),
        port::WAYPOINT => drop(bit::WAYPOINT),
        _ => None,
    };
    if simple.is_some() {
        return simple;
    }

    if port == port::TRACEROUTE {
        let local = packet.from == facts.our_num || packet.to == facts.our_num;
        let (local_bit, remote_bit) = (bit::TRACEROUTE_LOCAL, bit::TRACEROUTE_REMOTE);
        let mut trace_rules = [if local { local_bit } else { remote_bit }, 0, 0];
        let mut count = 1;
        if packet.hops_used() == 0 {
            trace_rules[1] = bit::TRACEROUTE_DIRECT;
            trace_rules[2] = if local {
                bit::TRACEROUTE_DIRECT_LOCAL
            } else {
                bit::TRACEROUTE_DIRECT_REMOTE
            };
            count = 3;
        }
        if let Some(reason) = trace_rules[..count].iter().find_map(|&rule| drop(rule)) {
            return Some(reason);
        }
    }
    // Last, like C++: payload signatures.
    let signed = rules
        .signatures
        .iter()
        .any(|signature| signature.found_in(data.payload));
    signed.then_some(Reason::Signature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{find, with};

    const US: u32 = 0x1b2c_3de4;
    const PEER: u32 = 0x0a1b_2c67;

    fn ingress(drop_mask: u64, packet: &Packet, facts: &Facts) -> Option<Reason> {
        let rules = Rules::drops(drop_mask);
        check_ingress(&rules, &mut RateLimiter::new(), 0, packet, facts)
    }

    fn private(drop_mask: u64, packet: &Opaque, lists: &PrivateLists) -> Option<Reason> {
        let rules = Rules {
            private: *lists,
            ..Rules::drops(drop_mask)
        };
        check_private(&rules, &mut RateLimiter::new(), 0, packet, &facts())
    }

    fn facts() -> Facts {
        Facts {
            our_num: US,
            ..Facts::default()
        }
    }

    fn packet(port: u32) -> Packet<'static> {
        Packet {
            from: PEER,
            to: BROADCAST,
            hop_start: 3,
            hop_limit: 2,
            relay_node: 0x67,
            pki: false,
            decoded: Some(Decoded {
                port,
                want_response: false,
                ok_to_mqtt: Some(true),
                position_source: None,
                telemetry: None,
                position: None,
                user: None,
                payload: b"",
            }),
        }
    }

    fn with_data(port: u32, edit: impl FnOnce(&mut Decoded<'static>)) -> Packet<'static> {
        let mut packet = packet(port);
        edit(packet.decoded.as_mut().unwrap());
        packet
    }

    #[test]
    fn signatures_are_the_last_rule_and_skip_bypasses() {
        let mut rules = Rules::drops(mask(&["FAV_BYPASS"]));
        rules.signatures[3] = Signature {
            bytes: *b"spam\0\0\0\0\0\0\0\0\0\0\0\0",
            len: 4,
        };
        let check = |rules: &Rules, packet: &Packet, facts: &Facts| {
            check_ingress(rules, &mut RateLimiter::new(), 0, packet, facts)
        };
        let spam = with_data(port::TEXT_MESSAGE, |data| data.payload = b"buy spam now");
        assert_eq!(check(&rules, &spam, &facts()), Some(Reason::Signature));
        let ham = with_data(port::TEXT_MESSAGE, |data| data.payload = b"spa m");
        assert_eq!(check(&rules, &ham, &facts()), None);
        // A port tag wins; a favourite bypasses everything.
        rules.drop_mask |= mask(&["TEXT"]);
        assert_eq!(check(&rules, &spam, &facts()), Some(Reason::Tag(bit::TEXT)));
        let favourite = Facts {
            from_favorite: true,
            ..facts()
        };
        assert_eq!(
            ingress_bypass(&rules, &spam, &favourite),
            Some(Bypass::Favorite)
        );
        assert_eq!(check(&rules, &spam, &favourite), None);
        // Traceroutes reach the signature check too.
        rules.drop_mask = 0;
        let trace = with_data(port::TRACEROUTE, |data| data.payload = b"spam");
        assert_eq!(check(&rules, &trace, &facts()), Some(Reason::Signature));

        let mut stats = Stats::new();
        stats.count_drop(Reason::Tag(bit::TEXT));
        stats.count_drop(Reason::Signature);
        stats.count_drop(Reason::Invalid(1));
        stats.count_out(out_bit::NODEINFO);
        assert_eq!(stats.drops(), 3);
    }

    #[test]
    fn rate_limits_need_their_tag_and_a_limit_like_cpp() {
        let mut rules = Rules::drops(mask(&["RL_TEXT"]));
        rules.rate_limits[Bucket::Text.index()] = 2;
        let mut limiter = RateLimiter::new();
        limiter.fill(Bucket::Text.index(), 2);
        let text = packet(port::TEXT_MESSAGE);
        let mut check = |packet: &Packet| check_ingress(&rules, &mut limiter, 0, packet, &facts());
        assert_eq!(check(&text), None);
        assert_eq!(check(&text), None);
        assert_eq!(check(&text), Some(Reason::RateLimited(Bucket::Text)));
        // Position has no limit: passes and is not counted.
        assert_eq!(check(&packet(port::POSITION)), None);
        assert_eq!(limiter.counters(Bucket::Text.index()).seen, 3);
        assert_eq!(limiter.counters(Bucket::Position.index()).seen, 0);
        // Requests are filtered before rate limits; ports after them.
        let mut rules = Rules::drops(mask(&["RL_TEXT", "TEXT"]));
        rules.rate_limits[Bucket::Text.index()] = 1;
        let mut limiter = RateLimiter::new();
        assert_eq!(
            check_ingress(&rules, &mut limiter, 0, &text, &facts()),
            Some(Reason::RateLimited(Bucket::Text))
        );
    }

    #[test]
    fn invalid_filters_follow_cpp_order_and_bounds() {
        let rules = |filters: &[u8]| Rules {
            invalid_mask: filters.iter().map(|rule| 1 << rule).sum(),
            ..Rules::drops(mask(&["POSITION"]))
        };
        let at = |lat: f64, lon: f64| {
            with_data(port::POSITION, |data| {
                data.position = Some(((lat * 1e7) as i32, (lon * 1e7) as i32))
            })
        };
        let check = |filters: &[u8], packet: &Packet| {
            check_ingress(
                &rules(filters),
                &mut RateLimiter::new(),
                0,
                packet,
                &facts(),
            )
        };
        use invalid_rule::*;
        assert_eq!(
            check(&[NULL_ISLAND], &at(0.005, -0.005)),
            Some(Reason::Invalid(NULL_ISLAND))
        );
        // INVALID comes before the POSITION tag.
        assert_eq!(
            check(&[SPAIN], &at(48.7, 9.1)),
            Some(Reason::Invalid(SPAIN))
        );
        assert_eq!(
            check(&[SPAIN], &at(40.4, -3.7)),
            Some(Reason::Tag(bit::POSITION))
        );
        assert_eq!(
            check(&[SPAIN], &at(28.1, -15.4)),
            Some(Reason::Tag(bit::POSITION))
        );
        assert_eq!(
            check(&[GERMANY], &at(40.4, -3.7)),
            Some(Reason::Invalid(GERMANY))
        );
        assert_eq!(
            check(&[GERMANY], &at(48.7, 9.1)),
            Some(Reason::Tag(bit::POSITION))
        );

        let node_info = |id: &str, unset: bool| {
            with_data(port::NODEINFO, |data| {
                data.user = Some(UserFacts {
                    id_number: UserFacts::id_number(id),
                    hw_model_unset: unset,
                })
            })
        };
        assert_eq!(
            check(&[ID_MISMATCH], &node_info("!deadbeef", false)),
            Some(Reason::Invalid(ID_MISMATCH))
        );
        assert_eq!(check(&[ID_MISMATCH], &node_info("!0a1b2c67", false)), None);
        assert_eq!(check(&[ID_MISMATCH], &node_info("Uxie", false)), None);
        assert_eq!(
            check(&[HW_UNSET, ID_MISMATCH], &node_info("!0a1b2c67", true)),
            Some(Reason::Invalid(HW_UNSET))
        );
        assert_eq!(UserFacts::id_number("!0a1b2c67xyz"), PEER);
        assert_eq!(UserFacts::id_number("!123456789"), u32::MAX);
    }

    fn mask(tags: &[&str]) -> u64 {
        tags.iter().fold(0, |mask, name| {
            with(mask, find(INGRESS_TAGS, name).unwrap(), true)
        })
    }

    #[test]
    fn tags_match_the_cpp_names_bits_and_hex() {
        assert_eq!(find(INGRESS_TAGS, "nodeinfo").unwrap().bit, 0);
        assert_eq!(find(INGRESS_TAGS, "NI").unwrap().bit, 0);
        assert_eq!(find(INGRESS_TAGS, "tr_direct_local").unwrap().bit, 27);
        assert_eq!(find(INGRESS_TAGS, "BRPO").unwrap().bit, 48);
        assert!(find(INGRESS_TAGS, "NOPE").is_none());
        // Every bit at most once, none in the unused 40/41.
        let mut seen = 0u64;
        for tag in INGRESS_TAGS {
            assert_eq!(seen & tag.mask(), 0, "{} reuses a bit", tag.name);
            seen |= tag.mask();
        }
        assert_eq!(seen & (0b11 << 40), 0);
        assert_eq!(INGRESS_TAGS.len(), 47);
    }

    fn opaque(channel_hash: u8, to: u32) -> Opaque {
        Opaque {
            from: PEER,
            to,
            channel_hash,
            hop_start: 3,
        }
    }

    #[test]
    fn private_rules_follow_cpp() {
        let lists = PrivateLists::default();
        let other_mesh = opaque(0x5A, BROADCAST);
        assert_eq!(private(0, &other_mesh, &lists), None);
        assert_eq!(
            private(mask(&["PRIVATE"]), &other_mesh, &lists),
            Some(Reason::Tag(bit::PRIVATE))
        );
        // A DM between two others is foreign PKI.
        let foreign_dm = opaque(0, PEER + 1);
        assert_eq!(
            private(mask(&["PKR"]), &foreign_dm, &lists),
            Some(Reason::Tag(bit::PKI_REMOTE))
        );
        assert_eq!(private(mask(&["PKR"]), &other_mesh, &lists), None);

        let mut lists = PrivateLists::default();
        lists.block[3] = 0x5A;
        assert_eq!(
            private(0, &other_mesh, &lists),
            Some(Reason::PrivateBlocked)
        );
        let mut lists = PrivateLists::default();
        lists.allow[0] = 0x11;
        assert_eq!(
            private(0, &other_mesh, &lists),
            Some(Reason::PrivateNotAllowed)
        );
        assert_eq!(private(0, &opaque(0x11, BROADCAST), &lists), None);
        // Review CR-04: the empty slots (0) must not allow channel hash 0.
        assert_eq!(
            private(0, &opaque(0, BROADCAST), &lists),
            Some(Reason::PrivateNotAllowed)
        );
    }

    #[test]
    fn outdrops_stop_our_own_packets_except_on_nexus_channels() {
        let out = 1 << out_bit::ROUTING;
        assert_eq!(
            check_egress(out, 0, PEER, port::ROUTING, &facts()),
            Some(out_bit::ROUTING)
        );
        assert_eq!(
            check_egress(out, 0, PEER, port::TEXT_MESSAGE, &facts()),
            None
        );
        let nexus = Facts {
            nexus_channel: true,
            ..facts()
        };
        assert_eq!(check_egress(out, 0, PEER, port::ROUTING, &nexus), None);
        let favourite = Facts {
            to_favorite: true,
            ..facts()
        };
        assert!(check_egress(out, 0, PEER, port::ROUTING, &favourite).is_some());
        let bypass = 1 << bit::FAV_BYPASS;
        assert_eq!(
            check_egress(out, bypass, PEER, port::ROUTING, &favourite),
            None
        );
    }

    #[test]
    fn drop_nodeinfo_drops_nodeinfo_only() {
        let drop = mask(&["NODEINFO"]);
        assert_eq!(
            ingress(drop, &packet(port::NODEINFO), &facts()),
            Some(Reason::Tag(bit::NODEINFO))
        );
        assert_eq!(ingress(drop, &packet(port::TEXT_MESSAGE), &facts()), None);
        assert_eq!(ingress(0, &packet(port::NODEINFO), &facts()), None);
    }

    #[test]
    fn nexus_channels_and_favourites_bypass() {
        let drop = mask(&["TEXT"]);
        let nexus = Facts {
            nexus_channel: true,
            ..facts()
        };
        assert_eq!(ingress(drop, &packet(port::TEXT_MESSAGE), &nexus), None);
        let favourite = Facts {
            from_favorite: true,
            ..facts()
        };
        assert!(ingress(drop, &packet(port::TEXT_MESSAGE), &favourite).is_some());
        let drop = mask(&["TEXT", "FAV_BYPASS"]);
        assert_eq!(ingress(drop, &packet(port::TEXT_MESSAGE), &favourite), None);
    }

    /// Review H-09 (Jenny, 2026-12-22): FAV_BYPASS wins over RDROP and
    /// NIGN, for decoded and undecodable packets alike.
    #[test]
    fn a_favourite_on_the_node_lists_passes_in_both_paths() {
        let listed = Facts {
            from_ignored: true,
            relay_dropped: true,
            ..facts()
        };
        let favourite = Facts {
            from_favorite: true,
            ..listed
        };
        let to_favourite = Facts {
            to_favorite: true,
            ..listed
        };
        let private = |drop: u64, packet: &Opaque, facts: &Facts| {
            check_private(
                &Rules::drops(drop),
                &mut RateLimiter::new(),
                0,
                packet,
                facts,
            )
        };
        let text = packet(port::TEXT_MESSAGE);
        let dm = Packet { to: US, ..text };
        let other_mesh = opaque(0x5A, BROADCAST);
        let foreign_dm = opaque(0x5A, PEER + 1);
        let off = 0;
        let on = mask(&["FAV_BYPASS"]);
        // Without FAV_BYPASS the lists drop; RDROP first in check_private,
        // NIGN first in check_ingress, as before.
        assert_eq!(ingress(off, &text, &favourite), Some(Reason::Ignored));
        assert_eq!(private(off, &other_mesh, &favourite), Some(Reason::Relay));
        // With it, a favourite sender or recipient passes both.
        assert_eq!(ingress(on, &text, &favourite), None);
        assert_eq!(ingress(on, &dm, &to_favourite), None);
        assert_eq!(private(on, &other_mesh, &favourite), None);
        assert_eq!(private(on, &foreign_dm, &to_favourite), None);
        // RDROP alone, and NIGN alone, for a favourite.
        for facts in [
            Facts {
                from_ignored: false,
                ..favourite
            },
            Facts {
                relay_dropped: false,
                ..favourite
            },
        ] {
            assert_eq!(ingress(on, &text, &facts), None);
            assert_eq!(private(on, &other_mesh, &facts), None);
        }
        // A broadcast to a "favourite" recipient is not a favourite's.
        assert_eq!(private(on, &other_mesh, &to_favourite), Some(Reason::Relay));
    }

    #[test]
    fn node_lists_drop_everything_else_first() {
        let ignored = Facts {
            from_ignored: true,
            ..facts()
        };
        assert_eq!(
            ingress(0, &packet(port::TEXT_MESSAGE), &ignored),
            Some(Reason::Ignored)
        );
    }

    #[test]
    fn prehop_drops_invalid_hop_starts_but_not_ours() {
        let drop = mask(&["PREHOP"]);
        let mut legacy = packet(port::TEXT_MESSAGE);
        legacy.hop_start = 0;
        legacy.hop_limit = 0;
        legacy.decoded.as_mut().unwrap().ok_to_mqtt = None;
        assert_eq!(
            ingress(drop, &legacy, &facts()),
            Some(Reason::Tag(bit::PREHOP))
        );
        // A modern zero-hop packet has a bitfield.
        legacy.decoded.as_mut().unwrap().ok_to_mqtt = Some(false);
        assert_eq!(ingress(drop, &legacy, &facts()), None);
        let mut ours = packet(port::TEXT_MESSAGE);
        ours.from = US;
        ours.hop_limit = 5;
        assert_eq!(ingress(drop, &ours, &facts()), None);
    }

    #[test]
    fn pki_packets_only_see_the_pki_rules() {
        let mut dm = packet(port::TEXT_MESSAGE);
        dm.pki = true;
        dm.to = US;
        assert_eq!(ingress(mask(&["TEXT"]), &dm, &facts()), None);
        assert_eq!(
            ingress(mask(&["PKI_LOCAL"]), &dm, &facts()),
            Some(Reason::Tag(bit::PKI_LOCAL))
        );
        assert_eq!(ingress(mask(&["PKI_REMOTE"]), &dm, &facts()), None);
        dm.to = PEER + 1;
        assert_eq!(
            ingress(mask(&["PKI_REMOTE"]), &dm, &facts()),
            Some(Reason::Tag(bit::PKI_REMOTE))
        );
        assert_eq!(
            ingress(mask(&["PKI"]), &dm, &facts()),
            Some(Reason::Tag(bit::PKI))
        );
    }

    #[test]
    fn requests_sub_kinds_and_traceroutes() {
        let mut request = packet(port::POSITION);
        request.decoded.as_mut().unwrap().want_response = true;
        assert_eq!(
            ingress(mask(&["BRPO"]), &request, &facts()),
            Some(Reason::Tag(bit::BR_POSITION))
        );
        request.to = US;
        assert_eq!(ingress(mask(&["BRPO"]), &request, &facts()), None);

        let mut tele = packet(port::TELEMETRY);
        tele.decoded.as_mut().unwrap().telemetry = Some(TelemetryKind::Environment);
        assert_eq!(
            ingress(mask(&["TE"]), &tele, &facts()),
            Some(Reason::Tag(bit::TELE_ENV))
        );
        assert_eq!(ingress(mask(&["TD"]), &tele, &facts()), None);

        let mut trace = packet(port::TRACEROUTE);
        trace.hop_limit = trace.hop_start; // direct
        assert_eq!(
            ingress(mask(&["TRDR"]), &trace, &facts()),
            Some(Reason::Tag(bit::TRACEROUTE_DIRECT_REMOTE))
        );
        assert_eq!(ingress(mask(&["TRL"]), &trace, &facts()), None);
        trace.to = US;
        assert_eq!(
            ingress(mask(&["TRL"]), &trace, &facts()),
            Some(Reason::Tag(bit::TRACEROUTE_LOCAL))
        );
        let tracing = Facts {
            tracing: true,
            ..facts()
        };
        assert_eq!(ingress(mask(&["TR", "TRL"]), &trace, &tracing), None);
    }
}
