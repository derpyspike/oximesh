// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Asks the Nexus firewall about received packets.
//!
//! `oximesh_firewall` holds the rules; this module fills in what they need
//! from the packet, the NodeDB and the vault, and keeps the firewall's
//! runtime state: rate-limit buckets and drop counters (both since boot,
//! as on C++).

use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_firewall::meshtastic::{
    check_egress, check_ingress, check_private, ingress_bypass, port, Bucket, Decoded, Facts,
    Opaque, Packet, PositionSource, PrivateLists, RateLimiter, Reason, Rules, Signature, Stats,
    TelemetryKind, UserFacts,
};
use oximesh_firewall::rate_limit::Counters;
use oximesh_mesh::payload::{decode_position, decode_telemetry, decode_user};
use oximesh_mesh::PacketHeader;
use oximesh_proto::meshtastic::{Data, Telemetry_};
use oximesh_store::nexus_vault::fields;

use crate::state;

static LIMITER: Mutex<RefCell<RateLimiter>> = Mutex::new(RefCell::new(RateLimiter::new()));

static STATS: Mutex<RefCell<Stats>> = Mutex::new(RefCell::new(Stats::new()));

/// Firewall counters since boot, for FIREWALLSTATS.
pub fn stats() -> Stats {
    critical_section::with(|cs| *STATS.borrow(cs).borrow())
}

fn count(update: impl FnOnce(&mut Stats)) {
    critical_section::with(|cs| update(&mut STATS.borrow(cs).borrow_mut()));
}

/// The firewall configuration in the vault.
fn rules() -> Rules {
    let (allow, block) = state::private_lists();
    state::with_nexus_vault(|vault| {
        let limit_fields = [
            fields::RL_TEXT_LIMIT,
            fields::RL_TRACE_LIMIT,
            fields::RL_OTHER_LIMIT,
            fields::RL_NODEINFO_LIMIT,
            fields::RL_POSITION_LIMIT,
            fields::RL_TELEMETRY_LIMIT,
            fields::RL_PRIVATE_LIMIT,
        ];
        Rules {
            drop_mask: vault.u64(fields::DROP_MASK),
            invalid_mask: vault.u32(fields::INVALID_MASK),
            private: PrivateLists { allow, block },
            rate_limits: limit_fields.map(|field| vault.u16(field)),
            signatures: signatures(vault.bytes(fields::SIGNATURES)),
        }
    })
}

/// The FSIG slots in the vault: 8 × (16 bytes, length, display type).
fn signatures(slots: &[u8]) -> [Signature; 8] {
    let mut signatures = [Signature::default(); 8];
    for (signature, slot) in signatures.iter_mut().zip(slots.chunks_exact(18)) {
        signature.bytes.copy_from_slice(&slot[..16]);
        signature.len = slot[16].min(16);
    }
    signatures
}

/// Counts a packet dropped because its sender is ignored.
pub fn count_vanilla_ignored() {
    count(|stats| stats.vanilla_ignored = stats.vanilla_ignored.wrapping_add(1));
}

/// Counts a relay the IDR mask kept from being cancelled.
pub fn count_idr() {
    count(|stats| stats.idr = stats.idr.wrapping_add(1));
}

/// Runs a check with the shared rate limiter, and counts the drop.
fn checked(
    rules: &Rules,
    check: impl FnOnce(&Rules, &mut RateLimiter, u32) -> Option<Reason>,
) -> Option<Reason> {
    let reason = critical_section::with(|cs| {
        check(rules, &mut LIMITER.borrow(cs).borrow_mut(), state::now_ms())
    });
    if let Some(reason) = reason {
        count(|stats| stats.count_drop(reason));
    }
    reason
}

/// One rate-limit bucket's tokens and counters, for RLS.
pub fn bucket_status(bucket: Bucket) -> (f32, Counters) {
    critical_section::with(|cs| {
        let limiter = LIMITER.borrow(cs).borrow();
        (
            limiter.tokens(bucket.index()),
            limiter.counters(bucket.index()),
        )
    })
}

/// C++ `CLRSTATS` for the firewall: every counter, and the rate-limit
/// counters (not their tokens).
pub fn clear_stats() {
    #[cfg(feature = "opaque-to-phone")]
    crate::opaque_phone::clear_counts();
    critical_section::with(|cs| {
        *STATS.borrow(cs).borrow_mut() = Stats::new();
        LIMITER.borrow(cs).borrow_mut().clear_counters();
    });
}

/// Fills a bucket to its new limit, as C++ does when RL sets one.
pub fn fill_bucket(bucket: Bucket, limit: u16) {
    critical_section::with(|cs| LIMITER.borrow(cs).borrow_mut().fill(bucket.index(), limit));
}

/// Why the firewall drops a received, decoded packet, or `None` to keep it
/// (C++ `shouldDropPacket`, which runs before both delivery and relaying).
pub fn ingress_drop(
    header: &PacketHeader,
    data: &Data,
    pki: bool,
    channel_index: Option<usize>,
) -> Option<Reason> {
    let packet = Packet {
        from: header.from.as_u32(),
        to: header.to.as_u32(),
        hop_start: header.hop_start.as_u8(),
        hop_limit: header.hop_limit.as_u8(),
        relay_node: header.relay_node,
        pki,
        decoded: Some(decoded(data)),
    };
    let facts = Facts {
        our_num: state::our_num(),
        nexus_channel: channel_index.is_some_and(state::is_nexus_channel),
        from_favorite: state::is_favorite(packet.from),
        to_favorite: state::is_favorite(packet.to),
        from_ignored: state::is_nexus_ignored(packet.from),
        relay_dropped: state::is_relay_dropped(packet.relay_node),
        tracing: crate::nexus::trace::active(),
    };
    let rules = rules();
    count(|stats| stats.processed = stats.processed.wrapping_add(1));
    if let Some(bypass) = ingress_bypass(&rules, &packet, &facts) {
        count(|stats| stats.count_bypass(bypass));
        return None;
    }
    checked(&rules, |rules, limiter, now_ms| {
        check_ingress(rules, limiter, now_ms, &packet, &facts)
    })
}

/// Why the firewall drops a packet this node cannot decode, or `None` to
/// keep it (C++ `shouldDropPrivate`).
pub fn private_drop(header: &PacketHeader) -> Option<Reason> {
    let packet = Opaque {
        from: header.from.as_u32(),
        to: header.to.as_u32(),
        channel_hash: header.channel.as_u8(),
        hop_start: header.hop_start.as_u8(),
    };
    let facts = Facts {
        our_num: state::our_num(),
        from_favorite: state::is_favorite(packet.from),
        to_favorite: state::is_favorite(packet.to),
        from_ignored: state::is_nexus_ignored(packet.from),
        relay_dropped: state::is_relay_dropped(header.relay_node),
        ..Facts::default()
    };
    checked(&rules(), |rules, limiter, now_ms| {
        check_private(rules, limiter, now_ms, &packet, &facts)
    })
}

/// The out-drop bit that stops one of our own packets, or `None` to send it
/// (C++ `shouldDropOutput`, run for everything this node originates).
/// `key` is the channel key it is sent with: with the hash it names the
/// slot, as C++ uses the channel index.
pub fn egress_drop(
    header: &PacketHeader,
    data: &Data,
    key: &oximesh_crypto::ChannelKey,
) -> Option<u8> {
    let to = header.to.as_u32();
    let facts = Facts {
        our_num: state::our_num(),
        nexus_channel: state::channel_index_for(header.channel, key)
            .is_some_and(state::is_nexus_channel),
        to_favorite: state::is_favorite(to),
        ..Facts::default()
    };
    let out_bit = check_egress(
        state::out_drop_mask(),
        state::drop_mask(),
        to,
        data.portnum.0 as u32,
        &facts,
    );
    if let Some(out_bit) = out_bit {
        count(|stats| stats.count_out(out_bit));
    }
    out_bit
}

fn decoded(data: &Data) -> Decoded<'_> {
    let port = data.portnum.0 as u32;
    let position = (port == port::POSITION)
        .then(|| decode_position(data).ok())
        .flatten();
    Decoded {
        port,
        want_response: data.want_response,
        ok_to_mqtt: data.bitfield().map(|bits| bits & 0x01 != 0),
        position_source: position
            .as_ref()
            .map(|position| PositionSource::from_proto(position.location_source.0 as u32)),
        position: position
            .as_ref()
            .map(|position| (position.latitude_i, position.longitude_i)),
        user: (port == port::NODEINFO)
            .then(|| decode_user(data).ok())
            .flatten()
            .map(|user| UserFacts {
                id_number: UserFacts::id_number(&user.id),
                hw_model_unset: user.hw_model.0 == 0,
            }),
        payload: &data.payload,
        telemetry: (port == port::TELEMETRY)
            .then(|| decode_telemetry(data).ok())
            .flatten()
            .map(|telemetry| match telemetry.variant {
                Some(Telemetry_::Variant::DeviceMetrics(_)) => TelemetryKind::Device,
                Some(Telemetry_::Variant::PowerMetrics(_)) => TelemetryKind::Power,
                Some(Telemetry_::Variant::EnvironmentMetrics(_)) => TelemetryKind::Environment,
                _ => TelemetryKind::Other,
            }),
    }
}
