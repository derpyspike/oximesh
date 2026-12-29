// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Phone packets addressed to our own node.
//!
//! C++ `Router::sendLocal` never transmits these. It hands them to its own
//! modules, and any reply (addressed back to us) goes to the phone. We do the
//! same for the requests a phone sends to its own node: telemetry, position
//! and NodeInfo. When nothing replies and the packet wants an ACK,
//! the phone gets a Routing ACK, as C++ `ReliableRouter::sniffReceived` does.

use oximesh_mesh::payload::{
    ack_data, decode_telemetry, encode_position, encode_telemetry, encode_user,
};
use oximesh_proto::meshtastic::{
    Data, DeviceMetrics, MeshPacket, MeshPacket_, PortNum, Telemetry, Telemetry_,
};

use crate::state;

macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// True when the phone addressed this packet to our own node.
pub fn is_for_us(packet: &MeshPacket) -> bool {
    packet.to == state::our_num()
}

/// Answers a phone packet addressed to our own node without transmitting it.
pub fn handle(packet: &MeshPacket) {
    let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
        logln!("local: packet to us without a decoded payload");
        return;
    };

    let reply = if data.want_response {
        reply_for(data)
    } else {
        None
    };
    logln!(
        "local: port={} id=0x{:08X} reply={}",
        data.portnum.0,
        packet.id,
        reply.is_some()
    );

    // C++ uses the reply as the ACK when there is one.
    match reply {
        Some(reply) => queue_to_phone(packet, reply),
        None if packet.want_ack => queue_to_phone(packet, ack_data(packet.id)),
        None => {}
    }
}

/// The reply our own modules give to a request, or `None` when C++ would not
/// answer it either.
fn reply_for(request: &Data) -> Option<Data> {
    let mut reply = Data::default();
    match request.portnum {
        PortNum::TelemetryApp => {
            let asked = decode_telemetry(request).ok()?.variant?;
            encode_telemetry(&telemetry_reply(&asked)?, &mut reply).ok()?;
        }
        PortNum::PositionApp => encode_position(&state::last_position()?, &mut reply).ok()?,
        PortNum::NodeinfoApp => encode_user(&state::our_user(), &mut reply).ok()?,
        _ => return None,
    }
    Some(reply)
}

/// The answer to a telemetry request, from the phone or from the mesh: each
/// C++ telemetry module answers its own kind. `None` without a reading.
pub fn telemetry_reply(asked: &Telemetry_::Variant) -> Option<Telemetry> {
    let reading = match asked {
        Telemetry_::Variant::DeviceMetrics(_) => return Some(device_telemetry()),
        Telemetry_::Variant::LocalStats(_) => return Some(local_stats()),
        Telemetry_::Variant::EnvironmentMetrics(_) => {
            Telemetry_::Variant::EnvironmentMetrics(state::environment()?)
        }
        Telemetry_::Variant::PowerMetrics(_) => {
            Telemetry_::Variant::PowerMetrics(state::power_metrics()?)
        }
    };
    Some(Telemetry {
        r#time: state::epoch_now().unwrap_or(0),
        r#variant: Some(reading),
    })
}

/// Our current device metrics, as broadcast by the telemetry task.
pub fn device_telemetry() -> Telemetry {
    let platform = state::device_telemetry();
    let mut metrics = DeviceMetrics::default();
    metrics.set_uptime_seconds((state::now_ms64() / 1000) as u32);
    if let Some(level) = platform.battery_level {
        metrics.set_battery_level(u32::from(level));
    }
    if let Some(voltage_mv) = platform.voltage_mv {
        metrics.set_voltage(voltage_mv as f32 / 1000.0);
    }
    if let Some(utilization) = platform.channel_utilization {
        metrics.set_channel_utilization(utilization);
    }
    if let Some(airtime) = platform.air_util_tx {
        metrics.set_air_util_tx(airtime);
    }
    Telemetry {
        r#time: state::epoch_now().unwrap_or(0),
        r#variant: Some(Telemetry_::Variant::DeviceMetrics(metrics)),
    }
}

/// C++ `getLocalStatsTelemetry`: our packet counters and the heap.
pub fn local_stats() -> Telemetry {
    use core::sync::atomic::Ordering::Relaxed;

    let platform = state::device_telemetry();
    let (online, total) = state::node_counts();
    let memory = state::memory_stats();
    // C++ counts the bad frames among the received ones.
    let bad = state::PACKETS_RX_BAD.load(Relaxed);
    let stats = oximesh_proto::meshtastic::LocalStats {
        r#uptime_seconds: (state::now_ms64() / 1000) as u32,
        r#channel_utilization: platform.channel_utilization.unwrap_or(0.0),
        r#air_util_tx: platform.air_util_tx.unwrap_or(0.0),
        r#num_packets_tx: state::PACKETS_TX.load(Relaxed),
        r#num_packets_rx: state::PACKETS_RX.load(Relaxed).wrapping_add(bad),
        r#num_packets_rx_bad: bad,
        r#num_online_nodes: online,
        r#num_total_nodes: total,
        r#num_rx_dupe: state::PACKETS_RX_DUPE.load(Relaxed),
        r#num_tx_relay: state::PACKETS_TX_RELAY.load(Relaxed),
        r#num_tx_relay_canceled: state::PACKETS_RELAY_CANCELED.load(Relaxed),
        r#num_tx_dropped: state::PACKETS_TX_DROP.load(Relaxed) as u16,
        r#heap_total_bytes: memory.total as u32,
        r#heap_free_bytes: memory.free as u32,
        // As C++: 0 until the first sample, not the -120 default.
        r#noise_floor: crate::radio_stats::measured_noise_floor().unwrap_or(0),
    };
    Telemetry {
        r#time: state::epoch_now().unwrap_or(0),
        r#variant: Some(Telemetry_::Variant::LocalStats(stats)),
    }
}

/// Queues a reply from our node to our node, answering `request`.
fn queue_to_phone(request: &MeshPacket, mut data: Data) {
    data.set_request_id(request.id);
    let packet = MeshPacket {
        r#from: state::our_num(),
        r#to: state::our_num(),
        r#channel: request.channel,
        r#id: state::next_packet_id(),
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    state::queue_phone_packet(packet);
}

#[cfg(test)]
mod tests {
    use oximesh_mesh::payload::decode_user;
    use oximesh_proto::meshtastic::LocalStats;

    use super::*;

    fn telemetry_request(variant: Telemetry_::Variant) -> Data {
        let request = Telemetry {
            r#time: 0,
            r#variant: Some(variant),
        };
        let mut data = Data::default();
        encode_telemetry(&request, &mut data).expect("request fits");
        data.set_want_response(true);
        data
    }

    #[test]
    fn device_metrics_request_gets_device_metrics() {
        let request =
            telemetry_request(Telemetry_::Variant::DeviceMetrics(DeviceMetrics::default()));
        let reply = reply_for(&request).expect("C++ answers device metrics requests");
        let telemetry = decode_telemetry(&reply).expect("reply is telemetry");
        assert!(matches!(
            telemetry.variant,
            Some(Telemetry_::Variant::DeviceMetrics(_))
        ));
    }

    #[test]
    fn a_python_device_metrics_request_decodes() {
        // `meshtastic --request-telemetry`: the requester's own metrics.
        let bytes = [
            0x12, 0x14, 0x08, 0x65, 0x15, 0x66, 0x66, 0x86, 0x40, 0x1d, 0x00, 0x00, 0x60, 0x40,
            0x25, 0x9a, 0x99, 0x99, 0x3e, 0x28, 0xb9, 0x60,
        ];
        let data = Data {
            portnum: PortNum::TelemetryApp,
            payload: heapless::Vec::from_slice(&bytes).unwrap(),
            ..Default::default()
        };
        let telemetry = decode_telemetry(&data).expect("decodes");
        assert!(matches!(
            telemetry.variant,
            Some(Telemetry_::Variant::DeviceMetrics(_))
        ));
    }

    #[test]
    fn local_stats_request_gets_local_stats() {
        use core::sync::atomic::Ordering::Relaxed;
        let request = telemetry_request(Telemetry_::Variant::LocalStats(LocalStats::default()));
        let reply = reply_for(&request).expect("C++ answers LocalStats requests");
        let Some(Telemetry_::Variant::LocalStats(stats)) = decode_telemetry(&reply)
            .expect("reply is telemetry")
            .variant
        else {
            panic!("not LocalStats");
        };
        // Bad frames are part of the received count, as in C++.
        assert!(stats.num_packets_rx >= stats.num_packets_rx_bad);
        assert_eq!(
            stats.num_packets_rx_bad,
            state::PACKETS_RX_BAD.load(Relaxed)
        );
    }

    #[test]
    fn sensor_requests_get_the_reading() {
        use oximesh_proto::meshtastic::{EnvironmentMetrics, PowerMetrics};
        let ask = |variant| reply_for(&telemetry_request(variant));
        let environment = || Telemetry_::Variant::EnvironmentMetrics(Default::default());
        let power = || Telemetry_::Variant::PowerMetrics(Default::default());
        state::set_environment(None);
        state::set_power_metrics(None);
        assert!(ask(environment()).is_none());
        assert!(ask(power()).is_none());

        let mut air = EnvironmentMetrics::default();
        air.set_temperature(21.5);
        let mut volts = PowerMetrics::default();
        volts.set_ch1_voltage(4.1);
        state::set_environment(Some(air.clone()));
        state::set_power_metrics(Some(volts));
        let variant = |reply: Option<Data>| decode_telemetry(&reply.unwrap()).unwrap().variant;
        let air = Telemetry_::Variant::EnvironmentMetrics(air);
        assert_eq!(variant(ask(environment())), Some(air));
        let volts = Telemetry_::Variant::PowerMetrics(volts);
        assert_eq!(variant(ask(power())), Some(volts));
        state::set_environment(None);
        state::set_power_metrics(None);
    }

    #[test]
    fn other_telemetry_requests_get_no_reply() {
        // Kinds we do not know decode as none.
        let mut request = Data::default();
        encode_telemetry(&Telemetry::default(), &mut request).unwrap();
        assert!(reply_for(&request).is_none());
    }

    #[test]
    fn nodeinfo_request_gets_our_user() {
        let request = Data {
            portnum: PortNum::NodeinfoApp,
            ..Data::default()
        };
        let reply = reply_for(&request).expect("NodeInfo always answers");
        assert_eq!(
            decode_user(&reply).expect("reply is a User"),
            state::our_user()
        );
    }

    #[test]
    fn text_gets_no_reply() {
        let request = Data {
            portnum: PortNum::TextMessageApp,
            ..Data::default()
        };
        assert!(reply_for(&request).is_none());
    }
}
