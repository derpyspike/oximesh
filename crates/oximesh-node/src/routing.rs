//! Glue between the radio task and `oximesh_mesh::relay`: our role and
//! rebroadcast mode, the Nexus vault overrides (CLIENTALWAYS, IDR, LATEBASE,
//! TM, SNR override, Zero-Hop) and NodeDB lookups.

use oximesh_mesh::relay::{self, CancelInputs, HopKeep, Window};
use oximesh_mesh::PacketHeader;
use oximesh_proto::meshtastic::Config_::DeviceConfig_::{RebroadcastMode, Role};
use oximesh_proto::meshtastic::PortNum;
use oximesh_store::nexus_vault::fields;

use crate::{airtime, state};

/// Nexus feature bit LATEBASE (`NexusModule.h:56`).
const FEATURE_LATEBASE: u64 = 1 << 3;

/// Our device role.
pub fn role() -> Role {
    state::our_user().role
}

/// Our rebroadcast mode. A licensed (ham) owner relays as LOCAL_ONLY.
pub fn mode() -> RebroadcastMode {
    if state::our_user().is_licensed {
        return RebroadcastMode::LocalOnly;
    }
    state::config()
        .device()
        .map_or(RebroadcastMode::All, |device| device.rebroadcast_mode)
}

/// The SF the packet being handled was received on, for the per-SF relay
/// policy: 0 for our own packets and anything not heard over LoRa.
fn relay_sf(header: &PacketHeader) -> u8 {
    oximesh_nexus::sf_relay::relay_sf(
        crate::radio_task::rx_sf_tier(),
        header.from.as_u32(),
        state::our_num(),
    )
}

/// Our role for relaying a packet heard on `sf` (C++ `relayRoleFor`): the
/// SETROLESF override, else our role.
pub fn relay_role_on(sf: u8) -> Role {
    let general = role().0 as u8;
    Role(i32::from(oximesh_nexus::sf_relay::role_for(
        &state::sf_relay_ram(),
        sf,
        general,
    )))
}

/// Our role for relaying the packet being handled.
pub fn relay_role(header: &PacketHeader) -> Role {
    relay_role_on(relay_sf(header))
}

/// Our rebroadcast mode for relaying the packet being handled (C++
/// `relayModeFor`): the SETREBROADCASTSF override, else our mode. A
/// licensed owner stays LOCAL_ONLY whatever the override.
pub fn relay_mode(header: &PacketHeader) -> RebroadcastMode {
    let general = mode();
    if state::our_user().is_licensed {
        return general;
    }
    RebroadcastMode(i32::from(oximesh_nexus::sf_relay::mode_for(
        &state::sf_relay_ram(),
        relay_sf(header),
        general.0 as u8,
    )))
}

/// Whether we relay the packet being handled at all (C++ `relaysPacket`):
/// role not CLIENT_MUTE and mode not NONE, both by its SF.
pub fn relays(header: &PacketHeader) -> bool {
    relay::is_rebroadcaster(relay_role(header), relay_mode(header))
}

fn bit(field: oximesh_store::nexus_vault::Field, index: u8) -> bool {
    state::with_nexus_vault(|vault| {
        vault.bytes(field)[usize::from(index / 8)] & (1 << (index % 8)) != 0
    })
}

/// Favourite from, or (unicast) to (`isFromOrToFavoritedNode`).
fn favourite_party(header: &PacketHeader) -> bool {
    let favourite = |num: u32| state::node_brief(num).is_some_and(|node| node.favorite);
    favourite(header.from.as_u32()) || (!header.to.is_broadcast() && favourite(header.to.as_u32()))
}

/// `roleAllowsCancelingDupe` for a dupe we just heard. Counts IDR hits.
///
/// BASETEXTS works here as intended: C++ reads the port of a still
/// encrypted packet at this point, so its BASETEXTS almost never matches.
pub fn may_cancel(header: &PacketHeader, port: PortNum) -> bool {
    let (client_always, base_texts) = state::with_nexus_vault(|vault| {
        (
            vault.u8(fields::CLIENT_ALWAYS) != 0,
            vault.u8(fields::BASE_TEXTS) != 0,
        )
    });
    let inputs = CancelInputs {
        client_always,
        base_text: base_texts && port == PortNum::TextMessageApp,
        ignore_dupe_relay: bit(fields::IGNORE_DUPE_RELAY_MASK, header.relay_node),
        favourite_party: relay_role(header) == Role::ClientBase && favourite_party(header),
    };
    if inputs.ignore_dupe_relay && !inputs.client_always {
        crate::firewall::count_idr();
    }
    relay::allows_cancel(relay_role(header), inputs)
}

/// ROUTER_LATE (or CLIENT_BASE with LATEBASE and a favourite) moves a
/// queued relay to the late window when it hears a dupe.
pub fn moves_to_late_window(header: &PacketHeader) -> bool {
    match relay_role(header) {
        Role::RouterLate => true,
        Role::ClientBase => {
            state::with_nexus_vault(|vault| vault.u64(fields::FEATURES_MASK)) & FEATURE_LATEBASE
                != 0
                && favourite_party(header)
        }
        _ => false,
    }
}

/// Why a relay keeps the hop limit (`shouldDecrementHopLimit`).
pub fn hop_keep(header: &PacketHeader, port: Option<PortNum>) -> HopKeep {
    let (config, manual) = state::with_nexus_vault(|vault| {
        (
            vault.u8(fields::ZERO_HOP_CONFIG),
            oximesh_nexus::zero_hop::manual(vault),
        )
    });
    let auto = state::with_zero_hop_auto(|masks| *masks);
    let zero_hop = oximesh_nexus::zero_hop::keeps_hop_limit(
        config,
        &manual,
        &auto,
        header.relay_node,
        port.map(|port| port.0 as u32),
    );
    let favourite_infrastructure = state::resolve_relay_byte(header.relay_node)
        .and_then(state::node_brief)
        .is_some_and(|node| node.favorite && node.has_user && relay::is_infrastructure(node.role));
    HopKeep {
        zero_hop,
        favourite_infrastructure,
    }
}

fn slot_ms() -> u32 {
    airtime::slot_time_ms(&state::link_config())
}

/// Relay delay from the received SNR (`getTxDelayMsecWeighted`), with the
/// Nexus TM and SNR overrides; the router window by our role on `sf`, the
/// SF the packet was heard on.
pub fn relay_delay_ms(snr_q4: i16, sf: u8) -> u32 {
    let (t_m, override_on, override_snr) = state::with_nexus_vault(|vault| {
        (
            vault.u8(fields::T_M),
            vault.u8(fields::S_O_ACTIVE) != 0,
            f32::from_bits(vault.u32(fields::S_O_VALUE)),
        )
    });
    let snr = if override_on {
        override_snr
    } else {
        f32::from(snr_q4) / 4.0
    };
    let window: Window = relay::window(relay_role_on(sf), t_m);
    relay::relay_delay_ms(
        window,
        relay::cw_for_snr(snr),
        slot_ms(),
        state::random_u32(),
    )
}

/// Delay of our own packets (`getTxDelayMsec`).
pub fn local_delay_ms() -> u32 {
    let cw = relay::cw_for_utilisation(airtime::channel_utilization_percent());
    // FLRC: C++ adds a minimum gap to every own send.
    let gap = if crate::flrc::active() {
        crate::flrc::MIN_TX_GAP_MS
    } else {
        0
    };
    relay::local_delay_ms(cw, slot_ms(), state::random_u32()) + gap
}

/// ROUTER_LATE's late window for a relay received at `snr_q4`.
pub fn late_delay_ms(snr_q4: i16) -> u32 {
    relay::late_window_ms(relay::cw_for_snr(f32::from(snr_q4) / 4.0), slot_ms())
}

/// Nexus hop masks (`HOPMASK`, `CHM`, `PHM`) on a packet we originate, as
/// C++ `interceptOutgoing`: after the output firewall, before encryption.
/// `channel` is the channel slot; `port` is `None` for an encrypted payload.
pub fn apply_hop_masks(header: &mut PacketHeader, channel: u8, port: Option<PortNum>) {
    if header.from.as_u32() != state::our_num() {
        return;
    }
    let masked = state::with_nexus_vault(|vault| {
        oximesh_nexus::hop_masks::outgoing(vault, channel, port.map(|port| port.0 as u32))
    });
    let Some((start, limit)) = masked else {
        return;
    };
    if let (Some(start), Some(limit)) = (
        oximesh_mesh::HopStart::new(start),
        oximesh_mesh::HopLimit::new(limit),
    ) {
        header.hop_start = start;
        header.hop_limit = limit;
    }
}

/// The channel slot of an on-air channel hash (slot 0 for PKI or unknown).
pub fn channel_slot(hash: oximesh_mesh::ChannelHash) -> u8 {
    state::channel_index_for_hash(hash).unwrap_or(0) as u8
}

/// C++ `populateAutoZeroHopMasks`, for a packet the Nexus module sees
/// (to us or broadcast, on its ports) that came straight from a LoRa
/// neighbour: routers and client bases join the auto masks.
pub fn learn_zero_hop(header: &PacketHeader, port: PortNum, from_mqtt: bool) {
    let nexus_port = matches!(
        port,
        PortNum::TextMessageApp
            | PortNum::AdminApp
            | PortNum::PositionApp
            | PortNum::NodeinfoApp
            | PortNum::TelemetryApp
            | PortNum::TracerouteApp
    );
    let from = header.from.as_u32();
    if !nexus_port
        || from_mqtt
        || from == 0
        || from == state::our_num()
        || relay::hops_away(header) != Some(0)
    {
        return;
    }
    let Some(node) = state::node_brief(from) else {
        return;
    };
    let router = matches!(node.role, Role::Router | Role::RouterLate);
    let client_base = node.role == Role::ClientBase;
    state::with_zero_hop_auto(|masks| {
        oximesh_nexus::zero_hop::learn(masks, from, router, client_base)
    });
}
