// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! C++ trace and metadata alerts (`TA ON`, `MA ON`): a traceroute or a
//! device-metadata request addressed to us is reported to the phone and
//! to the first Nexus channel, with the route, signal and sender.

use core::fmt::Write as _;

use heapless::String;
use oximesh_mesh::PacketHeader;
use oximesh_nexus::NexusContext;
use oximesh_proto::meshtastic::{AdminMessage_, Data, MeshPacket, MeshPacket_, PortNum};
use oximesh_store::nexus_vault::fields;

use super::NodeContext;
use crate::state;

/// C++ `alertBuf[160]`: 159 bytes of text.
const ALERT_MAX: usize = 159;

/// The radio signal of the packet being reported.
pub struct Signal {
    /// RSSI in dBm.
    pub rssi_dbm: i16,
    /// SNR in quarter-dB.
    pub snr_q4: i16,
    /// Carrier frequency error in hertz, when known.
    pub frequency_error_hz: Option<i32>,
    /// Raw RX coding rate, when known.
    pub coding_rate: Option<u8>,
}

/// Checks a packet addressed to us for the trace and metadata alerts.
#[inline(never)]
pub fn on_packet(header: &PacketHeader, data: &Data, channel: u8, signal: &Signal) {
    if header.to.as_u32() != state::our_num() {
        return;
    }
    let (on, mode) = match data.portnum {
        PortNum::TracerouteApp => (fields::TRACE_ALERT, fields::TRACE_ALERT_MODE),
        PortNum::AdminApp => (fields::META_ALERT, fields::META_ALERT_MODE),
        _ => return,
    };
    let (enabled, mode) = state::with_nexus_vault(|vault| (vault.u8(on) != 0, vault.u8(mode)));
    let hops = header
        .hop_start
        .as_u8()
        .saturating_sub(header.hop_limit.as_u8());
    let wanted = match mode {
        2 => true,
        0 => hops == 0,
        1 => hops != 0,
        _ => false,
    };
    if !enabled || !wanted {
        return;
    }
    let mut alert = String::<512>::new();
    let formatted = if data.portnum == PortNum::TracerouteApp {
        trace_alert(header, data, hops, signal, &mut alert)
    } else {
        meta_alert(header, data, hops, signal, &mut alert)
    };
    if formatted {
        send(header, channel, signal, &alert);
    }
}

fn long_name(num: u32) -> String<40> {
    let mut name = String::new();
    NodeContext.visit_nodes(&mut |node| {
        if node.num == num && !node.long_name.is_empty() && name.is_empty() {
            let _ = name.push_str(&node.long_name);
        }
    });
    if name.is_empty() {
        let _ = name.push_str("Unknown");
    }
    name
}

/// A route node by its short name, else `!` and its last four hex digits.
fn route_name(num: u32, out: &mut String<512>) {
    let mut found = false;
    NodeContext.visit_nodes(&mut |node| {
        if !found && node.num == num && !node.short_name.is_empty() {
            let _ = out.push_str(&node.short_name);
            found = true;
        }
    });
    if !found {
        let _ = write!(out, "!{:04x}", num & 0xFFFF);
    }
}

fn signal_tail(signal: &Signal, out: &mut String<512>) {
    let _ = write!(
        out,
        "{}dBm SNR:{:.1} FE:{:.0}Hz CR:{}",
        signal.rssi_dbm,
        oximesh_nexus::fixed::Fixed(f32::from(signal.snr_q4) / 4.0),
        oximesh_nexus::fixed::Fixed(signal.frequency_error_hz.unwrap_or(0) as f32),
        signal.coding_rate.map_or(0, |rate| rate + 4)
    );
}

/// C++ `safe_append` keeps 159 bytes and ends a cut alert with "...".
fn clamp(alert: &mut String<512>, marker: bool) {
    if alert.len() <= ALERT_MAX {
        return;
    }
    let keep = if marker { ALERT_MAX - 3 } else { ALERT_MAX };
    let end = (0..=keep)
        .rev()
        .find(|&end| alert.is_char_boundary(end))
        .unwrap_or(0);
    alert.truncate(end);
    if marker {
        let _ = alert.push_str("...");
    }
}

fn trace_alert(
    header: &PacketHeader,
    data: &Data,
    hops: u8,
    signal: &Signal,
    alert: &mut String<512>,
) -> bool {
    let from = header.from.as_u32();
    let _ = write!(
        alert,
        "⚠️ TRACE from {} (!{from:08x}) [{hops} hops]: ",
        long_name(from)
    );
    if let Ok(route) = oximesh_mesh::payload::decode_route_discovery(data) {
        if !route.route.is_empty() {
            let _ = alert.push_str("Fwd:[");
            for (index, &node) in route.route.iter().enumerate() {
                route_name(node, alert);
                if let Some(snr) = route.snr_towards.get(index) {
                    let _ = write!(
                        alert,
                        "({:.1})",
                        oximesh_nexus::fixed::Fixed(f32::from(*snr) / 4.0)
                    );
                }
                if index + 1 < route.route.len() {
                    let _ = alert.push('>');
                }
            }
            let _ = alert.push_str(">ME] ");
        }
        if !route.route_back.is_empty() {
            let _ = alert.push_str("Back:[ME>");
            for (index, &node) in route.route_back.iter().enumerate() {
                if let Some(snr) = route.snr_back.get(index) {
                    let _ = write!(
                        alert,
                        "({:.1})",
                        oximesh_nexus::fixed::Fixed(f32::from(*snr) / 4.0)
                    );
                }
                route_name(node, alert);
                if index + 1 < route.route_back.len() {
                    let _ = alert.push('>');
                }
            }
            let _ = alert.push_str("] ");
        }
        if route.route.is_empty() && route.route_back.is_empty() {
            let _ = alert.push_str("[DIRECT] ");
        }
    }
    signal_tail(signal, alert);
    clamp(alert, true);
    true
}

fn meta_alert(
    header: &PacketHeader,
    data: &Data,
    hops: u8,
    signal: &Signal,
    alert: &mut String<512>,
) -> bool {
    let is_request = matches!(
        oximesh_mesh::payload::decode_admin(data).map(|admin| admin.payload_variant),
        Ok(Some(
            AdminMessage_::PayloadVariant::GetDeviceMetadataRequest(_)
        ))
    );
    if !is_request {
        return false;
    }
    let mut relay = String::<24>::new();
    if hops == 0 {
        let _ = relay.push_str("DIRECT");
    } else {
        let low = header.relay_node;
        NodeContext.visit_nodes(&mut |node| {
            if relay.is_empty() && node.num as u8 == low && !node.short_name.is_empty() {
                let _ = write!(relay, "via {}(*{low:02x})", node.short_name);
            }
        });
        if relay.is_empty() {
            let _ = write!(relay, "via *{low:02x}");
        }
    }
    let from = header.from.as_u32();
    let _ = write!(
        alert,
        "⚠️ META REQ from {} (!{from:08x}) [{hops}/{}] {relay} ",
        long_name(from),
        header.hop_start.as_u8()
    );
    signal_tail(signal, alert);
    clamp(alert, false);
    true
}

/// To the phone as from the sender with its signal (C++ `sendToPhone` with
/// `src`), then to the first Nexus channel.
fn send(header: &PacketHeader, channel: u8, signal: &Signal, alert: &str) {
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    data.set_payload(heapless::Vec::from_slice(alert.as_bytes()).unwrap_or_default());
    let packet = MeshPacket {
        r#from: header.from.as_u32(),
        to: u32::MAX,
        channel,
        r#id: state::next_packet_id(),
        r#rx_rssi: i32::from(signal.rssi_dbm),
        r#rx_snr: f32::from(signal.snr_q4) / 4.0,
        r#hop_start: header.hop_start.as_u8(),
        r#hop_limit: header.hop_limit.as_u8(),
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    state::queue_phone_packet(packet);
    if let Some(nexus) = super::first_nexus_channel() {
        super::context::send_broadcast_text(nexus, alert);
    }
}
