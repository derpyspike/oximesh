// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Helpers for the module payloads carried in `Data.payload`.
//!
//! The radio frame codec only knows about the encrypted `Data` envelope. This
//! module turns the common module messages (NodeInfo, text and routing ACK)
//! into that envelope and back, always using the protobuf definitions from the
//! oracle.

use core::convert::Infallible;
use oximesh_proto::BufWriter;
use oximesh_proto::Codec;

use heapless::Vec;
use micropb::PbEncoder;
use oximesh_crypto::{xeddsa_sign, xeddsa_verify, PkiIdentity, XEDDSA_SIGNATURE_LEN};
use oximesh_proto::meshtastic::{
    AdminMessage, Data, NeighborInfo, PortNum, Position, RouteDiscovery, Routing, Routing_,
    StatusMessage, Telemetry, User,
};

/// Maximum payload size accepted by `Data` in the generated code.
pub const MAX_DATA_PAYLOAD: usize = 233;

/// XEdDSA signing-buffer version, matching `XEDDSA_SIGNING_VERSION`.
pub const XEDDSA_SIGNING_VERSION: u8 = 0x01;

/// Fixed signing-buffer header: version, eight LE u32 fields, flags.
pub const XEDDSA_SIGNED_HEADER_LEN: usize = 1 + 8 * 4 + 1;

/// Maximum signing buffer: fixed header plus the largest possible payload.
pub const XEDDSA_SIGN_BUF_LEN: usize = XEDDSA_SIGNED_HEADER_LEN + MAX_DATA_PAYLOAD;

const XEDDSA_FLAG_WANT_RESPONSE: u8 = 0x01;
const XEDDSA_FLAG_HAS_BITFIELD: u8 = 0x02;

/// True for the ports this firmware signs when originating a packet.
pub fn is_signable_portnum(port: PortNum) -> bool {
    matches!(
        port,
        PortNum::TextMessageApp
            | PortNum::NodeinfoApp
            | PortNum::TelemetryApp
            | PortNum::PositionApp
    )
}

/// Builds the exact buffer the C++ firmware signs.
///
/// The layout is documented in `XEDDSA_SIGNED_HEADER_LEN`: version, from, id,
/// to, portnum, request_id, reply_id, emoji, bitfield and a flags byte, then
/// the payload. The payload boundary is fixed, so fields cannot be re-split.
pub fn signing_buffer(
    from: u32,
    packet_id: u32,
    to: u32,
    data: &Data,
    out: &mut [u8],
) -> Result<usize, PayloadError> {
    let total = XEDDSA_SIGNED_HEADER_LEN + data.payload.len();
    if out.len() < total {
        return Err(PayloadError::TooLarge);
    }

    out[0] = XEDDSA_SIGNING_VERSION;
    let mut offset = 1;
    for value in [
        from,
        packet_id,
        to,
        data.portnum.0 as u32,
        data.request_id,
        data.reply_id,
        data.emoji,
        data.bitfield().copied().unwrap_or(0) as u32,
    ] {
        out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        offset += 4;
    }
    out[offset] = (if data.want_response {
        XEDDSA_FLAG_WANT_RESPONSE
    } else {
        0
    }) | if data.bitfield().is_some() {
        XEDDSA_FLAG_HAS_BITFIELD
    } else {
        0
    };
    offset += 1;
    out[offset..total].copy_from_slice(&data.payload);
    Ok(total)
}

/// True when `data` still fits a LoRa frame with a signature added (C++
/// `signedDataFits`: the exact encoded size, plus the packet header).
pub fn signed_data_fits(data: &Data) -> bool {
    // The signature field: tag, length and 64 bytes.
    const SIGNATURE_FIELD: usize = 2 + XEDDSA_SIGNATURE_LEN;
    let mut unsigned = data.clone();
    unsigned.mut_xeddsa_signature().clear();
    let mut buffer = Vec::<u8, { crate::frame::MAX_RADIO_PAYLOAD }>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    unsigned.encode_buf(&mut encoder).is_ok()
        && buffer.len() + SIGNATURE_FIELD <= crate::frame::MAX_RADIO_PAYLOAD
}

/// Signs `data` in place for the given packet header. Like C++, a packet
/// that would no longer fit a frame with its signature is left unsigned
/// (returns false), so it can still be sent.
pub fn sign_data(
    data: &mut Data,
    identity: &PkiIdentity,
    from: u32,
    packet_id: u32,
    to: u32,
    random: [u8; 32],
) -> bool {
    data.mut_xeddsa_signature().clear();
    if !signed_data_fits(data) {
        return false;
    }
    let mut buffer = [0u8; XEDDSA_SIGN_BUF_LEN];
    let Ok(len) = signing_buffer(from, packet_id, to, data, &mut buffer) else {
        return false;
    };
    let signature = xeddsa_sign(identity.private_key(), &buffer[..len], random);
    data.mut_xeddsa_signature().clear();
    data.mut_xeddsa_signature()
        .extend_from_slice(&signature)
        .is_ok()
}

/// Verifies the signature carried by `data`.
pub fn verify_data_signature(
    data: &Data,
    public_key: &[u8; 32],
    from: u32,
    packet_id: u32,
    to: u32,
) -> bool {
    if data.xeddsa_signature.len() != XEDDSA_SIGNATURE_LEN {
        return false;
    }
    let mut buffer = [0u8; XEDDSA_SIGN_BUF_LEN];
    let Ok(len) = signing_buffer(from, packet_id, to, data, &mut buffer) else {
        return false;
    };
    let mut signature = [0u8; XEDDSA_SIGNATURE_LEN];
    signature.copy_from_slice(&data.xeddsa_signature);
    xeddsa_verify(public_key, &buffer[..len], &signature)
}

/// Errors from module payload encoding or decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadError {
    /// The `Data.portnum` is not the one this decoder expects.
    WrongPort,
    /// The protobuf did not fit in the fixed payload buffer.
    Encode,
    /// The payload was not a valid protobuf message.
    Decode,
    /// The text or routing payload was larger than `Data.payload`.
    TooLarge,
}

/// Encodes a `User` payload for `NODEINFO_APP`.
pub fn encode_user(user: &User, out: &mut Data) -> Result<(), PayloadError> {
    let mut buffer = Vec::<u8, MAX_DATA_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    user.encode_buf(&mut encoder)
        .map_err(|_| PayloadError::Encode)?;
    let bytes = buffer;

    out.set_portnum(PortNum::NodeinfoApp);
    out.payload.clear();
    out.payload
        .extend_from_slice(&bytes)
        .map_err(|_| PayloadError::TooLarge)
}

/// Decodes a `NODEINFO_APP` payload.
pub fn decode_user(data: &Data) -> Result<User, PayloadError> {
    if data.portnum != PortNum::NodeinfoApp {
        return Err(PayloadError::WrongPort);
    }

    let mut user = User::default();
    user.decode_slice(data.payload.as_slice())
        .map_err(|_: micropb::DecodeError<Infallible>| PayloadError::Decode)?;
    Ok(user)
}

/// Encodes a text message payload.
pub fn encode_text(text: &[u8], out: &mut Data) -> Result<(), PayloadError> {
    if text.len() > MAX_DATA_PAYLOAD {
        return Err(PayloadError::TooLarge);
    }

    out.set_portnum(PortNum::TextMessageApp);
    out.payload.clear();
    out.payload
        .extend_from_slice(text)
        .map_err(|_| PayloadError::TooLarge)
}

/// Encodes a routing message into `Data.payload`.
pub fn encode_routing(routing: &Routing, out: &mut Data) -> Result<(), PayloadError> {
    let mut buffer = Vec::<u8, MAX_DATA_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    routing
        .encode_buf(&mut encoder)
        .map_err(|_| PayloadError::Encode)?;
    let bytes = buffer;

    out.set_portnum(PortNum::RoutingApp);
    out.payload.clear();
    out.payload
        .extend_from_slice(&bytes)
        .map_err(|_| PayloadError::TooLarge)
}

/// Decodes a `ROUTING_APP` payload.
pub fn decode_routing(data: &Data) -> Result<Routing, PayloadError> {
    if data.portnum != PortNum::RoutingApp {
        return Err(PayloadError::WrongPort);
    }

    let mut routing = Routing::default();
    routing
        .decode_slice(data.payload.as_slice())
        .map_err(|_: micropb::DecodeError<Infallible>| PayloadError::Decode)?;
    Ok(routing)
}

/// Encodes an `AdminMessage` for `ADMIN_APP`.
pub fn encode_admin(message: &AdminMessage, out: &mut Data) -> Result<(), PayloadError> {
    let mut buffer = Vec::<u8, MAX_DATA_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    message
        .encode_buf(&mut encoder)
        .map_err(|_| PayloadError::Encode)?;
    let bytes = buffer;

    out.set_portnum(PortNum::AdminApp);
    out.payload.clear();
    out.payload
        .extend_from_slice(&bytes)
        .map_err(|_| PayloadError::TooLarge)
}

/// Decodes an `ADMIN_APP` payload.
pub fn decode_admin(data: &Data) -> Result<AdminMessage, PayloadError> {
    if data.portnum != PortNum::AdminApp {
        return Err(PayloadError::WrongPort);
    }

    let mut message = AdminMessage::default();
    message
        .decode_slice(data.payload.as_slice())
        .map_err(|_: micropb::DecodeError<Infallible>| PayloadError::Decode)?;
    Ok(message)
}

/// Decodes a `TRACEROUTE_APP` payload.
pub fn decode_route_discovery(data: &Data) -> Result<RouteDiscovery, PayloadError> {
    if data.portnum != PortNum::TracerouteApp {
        return Err(PayloadError::WrongPort);
    }

    let mut route = RouteDiscovery::default();
    route
        .decode_slice(data.payload.as_slice())
        .map_err(|_: micropb::DecodeError<Infallible>| PayloadError::Decode)?;
    Ok(route)
}

/// Encodes a `RouteDiscovery` into a `TRACEROUTE_APP` payload.
pub fn encode_route_discovery(route: &RouteDiscovery, out: &mut Data) -> Result<(), PayloadError> {
    let mut buffer = Vec::<u8, MAX_DATA_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    route
        .encode_buf(&mut encoder)
        .map_err(|_| PayloadError::Encode)?;
    let bytes = buffer;

    out.set_portnum(PortNum::TracerouteApp);
    out.payload.clear();
    out.payload
        .extend_from_slice(&bytes)
        .map_err(|_| PayloadError::TooLarge)
}

/// Encodes a `POSITION_APP` payload.
pub fn encode_position(position: &Position, out: &mut Data) -> Result<(), PayloadError> {
    encode_module(PortNum::PositionApp, position, out)
}

/// Decodes a `POSITION_APP` payload.
pub fn decode_position(data: &Data) -> Result<Position, PayloadError> {
    decode_module(PortNum::PositionApp, data)
}

/// An unknown hop in a traceroute path (C++ `NODENUM_BROADCAST`).
pub const UNKNOWN_HOP: u32 = 0xFFFF_FFFF;
/// An unknown SNR in a traceroute path (C++ `INT8_MIN`).
pub const UNKNOWN_SNR: i8 = i8::MIN;

/// Adds this node's hop to a traceroute path, as C++ `insertUnknownHops`
/// then `appendMyIDandSNR`: the request's path (`towards`) or the
/// response's (`route_back`). Hops the packet took without recording
/// themselves become [`UNKNOWN_HOP`]s; then our SNR (quarter-dB, clamped
/// to ±127 so it never reads as unknown) and, unless the packet is to
/// us (`node` `None`), our node number. A full path stays as it is.
pub fn add_trace_hop(
    route: &mut RouteDiscovery,
    towards: bool,
    hops_taken: Option<u8>,
    node: Option<u32>,
    snr_q4: i16,
) {
    let (nodes, snrs) = if towards {
        (&mut route.route, &mut route.snr_towards)
    } else {
        (&mut route.route_back, &mut route.snr_back)
    };
    if let Some(hops) = hops_taken {
        while nodes.len() < usize::from(hops) && nodes.push(UNKNOWN_HOP).is_ok() {}
        while snrs.len() < nodes.len() && snrs.push(UNKNOWN_SNR).is_ok() {}
    }
    let _ = snrs.push(snr_q4.clamp(-127, 127) as i8);
    if let Some(node) = node {
        let _ = nodes.push(node);
    }
}

/// Encodes a `TELEMETRY_APP` payload.
pub fn encode_telemetry(telemetry: &Telemetry, out: &mut Data) -> Result<(), PayloadError> {
    encode_module(PortNum::TelemetryApp, telemetry, out)
}

/// Decodes a `TELEMETRY_APP` payload.
pub fn decode_telemetry(data: &Data) -> Result<Telemetry, PayloadError> {
    decode_module(PortNum::TelemetryApp, data)
}

/// Encodes a `NEIGHBORINFO_APP` payload.
pub fn encode_neighbor_info(info: &NeighborInfo, out: &mut Data) -> Result<(), PayloadError> {
    encode_module(PortNum::NeighborinfoApp, info, out)
}

/// Decodes a `NEIGHBORINFO_APP` payload.
pub fn decode_neighbor_info(data: &Data) -> Result<NeighborInfo, PayloadError> {
    decode_module(PortNum::NeighborinfoApp, data)
}

/// Encodes a `NODE_STATUS_APP` payload.
pub fn encode_status_message(message: &StatusMessage, out: &mut Data) -> Result<(), PayloadError> {
    encode_module(PortNum::NodeStatusApp, message, out)
}

/// Decodes a `NODE_STATUS_APP` payload.
pub fn decode_status_message(data: &Data) -> Result<StatusMessage, PayloadError> {
    decode_module(PortNum::NodeStatusApp, data)
}

/// Encodes a `MESH_BEACON_APP` payload.
pub fn encode_mesh_beacon(
    beacon: &oximesh_proto::meshtastic::MeshBeacon,
    out: &mut Data,
) -> Result<(), PayloadError> {
    encode_module(PortNum::MeshBeaconApp, beacon, out)
}

/// Decodes a `MESH_BEACON_APP` payload.
pub fn decode_mesh_beacon(
    data: &Data,
) -> Result<oximesh_proto::meshtastic::MeshBeacon, PayloadError> {
    decode_module(PortNum::MeshBeaconApp, data)
}

fn encode_module<M: Codec>(
    portnum: PortNum,
    message: &M,
    out: &mut Data,
) -> Result<(), PayloadError> {
    let mut buffer = Vec::<u8, MAX_DATA_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    message
        .encode_buf(&mut encoder)
        .map_err(|_| PayloadError::Encode)?;
    let bytes = buffer;

    out.set_portnum(portnum);
    out.payload.clear();
    out.payload
        .extend_from_slice(&bytes)
        .map_err(|_| PayloadError::TooLarge)
}

fn decode_module<M: Codec + Default>(portnum: PortNum, data: &Data) -> Result<M, PayloadError> {
    if data.portnum != portnum {
        return Err(PayloadError::WrongPort);
    }

    let mut message = M::default();
    message
        .decode_slice(data.payload.as_slice())
        .map_err(|_: micropb::DecodeError<Infallible>| PayloadError::Decode)?;
    Ok(message)
}

/// Builds an ACK for a received packet.
///
/// Meshtastic carries the acknowledged packet's ID in `Data.request_id` and a
/// `Routing.error_reason = NONE` body. The caller supplies the envelope's
/// addressing fields and packet ID.
pub fn ack_data(request_id: u32) -> Data {
    routing_data(request_id, Routing_::Error::None)
}

/// Builds a NAK for a received packet.
pub fn nak_data(request_id: u32, reason: Routing_::Error) -> Data {
    routing_data(request_id, reason)
}

fn routing_data(request_id: u32, reason: Routing_::Error) -> Data {
    let routing = Routing {
        r#variant: Some(Routing_::Variant::ErrorReason(reason)),
        ..Routing::default()
    };

    let mut data = Data::default();
    // The payload is small and this constructor has no fallible inputs. Keep
    // the API infallible for the radio path; a failure here would be a bug.
    encode_routing(&routing, &mut data).expect("a Routing message always fits Data.payload");
    data.set_request_id(request_id);
    data
}

#[cfg(test)]
mod tests {
    use heapless::String;

    use super::{
        ack_data, add_trace_hop, decode_admin, decode_neighbor_info, decode_position,
        decode_route_discovery, decode_routing, decode_status_message, decode_telemetry,
        decode_user, encode_admin, encode_neighbor_info, encode_position, encode_route_discovery,
        encode_status_message, encode_telemetry, encode_text, encode_user, sign_data,
        signed_data_fits, signing_buffer, verify_data_signature, UNKNOWN_HOP, UNKNOWN_SNR,
        XEDDSA_SIGNED_HEADER_LEN,
    };
    use oximesh_proto::meshtastic::{
        AdminMessage, Data, DeviceMetrics, PortNum, Position, RouteDiscovery, Routing_, Telemetry,
        Telemetry_, User,
    };

    #[test]
    fn text_uses_the_text_port_and_preserves_bytes() {
        let mut data = Data::default();
        encode_text(b"hello", &mut data).unwrap();

        assert_eq!(data.portnum, PortNum::TextMessageApp);
        assert_eq!(data.payload.as_slice(), b"hello");
    }

    #[test]
    fn user_round_trips_through_nodeinfo() {
        let mut user = User::default();
        user.set_id(String::try_from("!12345678").unwrap())
            .set_long_name(String::try_from("OxiMesh test").unwrap())
            .set_short_name(String::try_from("oxi").unwrap());

        let mut data = Data::default();
        encode_user(&user, &mut data).unwrap();
        assert_eq!(data.portnum, PortNum::NodeinfoApp);

        let decoded = decode_user(&data).unwrap();
        assert_eq!(decoded, user);
    }

    #[test]
    fn admin_payload_round_trips() {
        let message = AdminMessage {
            r#payload_variant: Some(
                oximesh_proto::meshtastic::AdminMessage_::PayloadVariant::GetOwnerRequest(true),
            ),
            ..AdminMessage::default()
        };

        let mut data = Data::default();
        encode_admin(&message, &mut data).unwrap();
        assert_eq!(data.portnum, PortNum::AdminApp);
        assert_eq!(decode_admin(&data).unwrap(), message);
    }

    #[test]
    fn position_round_trips() {
        let mut position = Position::default();
        position
            .set_latitude_i(48_123_456)
            .set_longitude_i(11_654_321);

        let mut data = Data::default();
        encode_position(&position, &mut data).unwrap();
        assert_eq!(data.portnum, PortNum::PositionApp);
        assert_eq!(decode_position(&data).unwrap(), position);
    }

    #[test]
    fn traceroute_hops_as_cpp() {
        let mut route = RouteDiscovery::default();
        // A relay two hops out, after one silent relay: one unknown hop.
        add_trace_hop(&mut route, true, Some(1), Some(7), 40);
        assert_eq!(route.route.as_slice(), &[UNKNOWN_HOP, 7]);
        assert_eq!(route.snr_towards.as_slice(), &[UNKNOWN_SNR, 40]);
        // The destination adds only its SNR, clamped off the unknown value.
        add_trace_hop(&mut route, true, Some(2), None, -600);
        assert_eq!(route.route.len(), 2);
        assert_eq!(route.snr_towards.as_slice(), &[UNKNOWN_SNR, 40, -127]);
        // Responses go into the way back; a full path stays full.
        for node in 0..10 {
            add_trace_hop(&mut route, false, None, Some(node), 4);
        }
        assert_eq!(route.route_back.len(), 8);
        assert_eq!(route.snr_back.len(), 8);
    }

    #[test]
    fn neighbor_info_round_trips() {
        use oximesh_proto::meshtastic::{Neighbor, NeighborInfo};

        let mut info = NeighborInfo::default();
        info.set_node_id(0x1234_5678)
            .set_last_sent_by_id(0x1234_5678);
        let mut neighbor = Neighbor::default();
        neighbor
            .set_node_id(0x9abc_def0)
            .set_snr(7.25)
            .set_last_rx_time(1_700_000_000);
        info.neighbors.push(neighbor).unwrap();

        let mut data = Data::default();
        encode_neighbor_info(&info, &mut data).unwrap();
        assert_eq!(data.portnum, PortNum::NeighborinfoApp);
        let decoded = decode_neighbor_info(&data).unwrap();
        assert_eq!(decoded.node_id, 0x1234_5678);
        assert_eq!(decoded.neighbors.len(), 1);
        assert_eq!(decoded.neighbors[0].node_id, 0x9abc_def0);
        assert!((decoded.neighbors[0].snr - 7.25).abs() < f32::EPSILON);
    }

    #[test]
    fn status_message_round_trips() {
        use oximesh_proto::meshtastic::StatusMessage;

        let mut message = StatusMessage::default();
        message.set_status(heapless::String::try_from("monitoring").unwrap());
        let mut data = Data::default();
        encode_status_message(&message, &mut data).unwrap();
        assert_eq!(data.portnum, PortNum::NodeStatusApp);
        assert_eq!(decode_status_message(&data).unwrap().status, "monitoring");
    }

    #[test]
    fn telemetry_round_trips() {
        let mut metrics = DeviceMetrics::default();
        metrics.set_uptime_seconds(1234);
        let telemetry = Telemetry {
            r#time: 1_700_000_000,
            r#variant: Some(Telemetry_::Variant::DeviceMetrics(metrics)),
        };

        let mut data = Data::default();
        encode_telemetry(&telemetry, &mut data).unwrap();
        assert_eq!(data.portnum, PortNum::TelemetryApp);
        assert_eq!(decode_telemetry(&data).unwrap(), telemetry);
    }

    #[test]
    fn signing_buffer_covers_the_expected_fields() {
        let mut data = Data::default();
        encode_text(b"hello", &mut data).unwrap();
        let mut buffer = [0u8; 64];
        let len =
            signing_buffer(0x1122_3344, 0x5566_7788, 0x99AA_BBCC, &data, &mut buffer).unwrap();

        assert_eq!(len, XEDDSA_SIGNED_HEADER_LEN + 5);
        assert_eq!(buffer[0], 1);
        assert_eq!(&buffer[1..5], &0x1122_3344u32.to_le_bytes());
        assert_eq!(&buffer[5..9], &0x5566_7788u32.to_le_bytes());
        assert_eq!(&buffer[9..13], &0x99AA_BBCCu32.to_le_bytes());
        assert_eq!(&buffer[XEDDSA_SIGNED_HEADER_LEN..len], b"hello");
    }

    #[test]
    fn full_pages_stay_unsigned_like_cpp() {
        let identity = oximesh_crypto::PkiIdentity::from_private([0x42; 32]);
        let page = |len: usize| {
            let mut data = Data::default();
            encode_text(&[b'x'; 199][..len], &mut data).unwrap();
            data.set_reply_id(0x1234_5678).set_bitfield(1);
            data
        };
        // A full 199-byte Nexus page: no room for a signature.
        let mut full = page(199);
        assert!(!signed_data_fits(&full));
        assert!(!sign_data(&mut full, &identity, 1, 2, 3, [7; 32]));
        assert!(full.xeddsa_signature.is_empty());
        // 239 bytes after the header: portnum 2, payload 3 + n, reply_id 5,
        // bitfield 2 and the signature field 66, so 161 is the most.
        let mut fits = page(161);
        assert!(sign_data(&mut fits, &identity, 1, 2, 3, [7; 32]));
        assert_eq!(fits.xeddsa_signature.len(), 64);
        assert!(!signed_data_fits(&page(162)));
    }

    #[test]
    fn signed_text_round_trips_and_detects_tampering() {
        let identity = oximesh_crypto::PkiIdentity::from_private([0x42; 32]);
        let mut data = Data::default();
        encode_text(b"hello signed", &mut data).unwrap();

        assert!(sign_data(
            &mut data,
            &identity,
            0x1122_3344,
            0x5566_7788,
            0xFFFF_FFFF,
            [0x24; 32],
        ));
        assert_eq!(data.xeddsa_signature.len(), 64);
        assert!(verify_data_signature(
            &data,
            identity.public_key(),
            0x1122_3344,
            0x5566_7788,
            0xFFFF_FFFF
        ));

        data.payload[0] ^= 1;
        assert!(!verify_data_signature(
            &data,
            identity.public_key(),
            0x1122_3344,
            0x5566_7788,
            0xFFFF_FFFF
        ));
    }

    #[test]
    fn route_discovery_round_trips() {
        let mut route = RouteDiscovery::default();
        route.route.push(0x1122_3344).unwrap();
        route.route_back.push(0x5566_7788).unwrap();
        route.snr_towards.push(-12).unwrap();

        let mut data = Data::default();
        encode_route_discovery(&route, &mut data).unwrap();
        assert_eq!(data.portnum, PortNum::TracerouteApp);
        assert_eq!(decode_route_discovery(&data).unwrap(), route);
    }

    #[test]
    fn ack_carries_the_request_id_and_success_reason() {
        let data = ack_data(0x1234_5678);
        assert_eq!(data.portnum, PortNum::RoutingApp);
        assert_eq!(data.request_id, 0x1234_5678);

        let routing = decode_routing(&data).unwrap();
        assert_eq!(
            routing.r#variant,
            Some(Routing_::Variant::ErrorReason(Routing_::Error::None))
        );
    }
}
