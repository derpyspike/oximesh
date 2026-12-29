// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Transport-neutral phone API session.
//!
//! Serial, BLE and WiFi differ only in how bytes reach the session and how
//! `FromRadio` frames leave it. Everything between those two edges lives here:
//! ToRadio handling, local admin replies, radio forwarding, live packet/log
//! queues and the handshake state machine.
//!
//! Stream transports (serial and TCP) keep their own [`oximesh_phone::Decoder`]
//! because the decoder borrows the payload it hands back. The session accepts
//! a complete protobuf frame with [`PhoneSession::handle_frame`].

use oximesh_phone::{encode_from_radio, encode_from_radio_raw, PhoneApi, PhoneError, ToRadioEvent};
use oximesh_proto::meshtastic::{MeshPacket, QueueStatus};

use crate::phone_data::FirmwareData;
use crate::state::{self, RadioCommand, RADIO_COMMANDS};

macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// One client connection's phone API state.
///
/// A serial task owns one session for the lifetime of the firmware. TCP and
/// BLE create a fresh session per client so a stale handshake cannot leak into
/// the next connection.
pub struct PhoneSession {
    api: PhoneApi,
    source: FirmwareData,
    packet: MeshPacket,
    notify: u32,
    streaming_reported: bool,
    disconnect_requested: bool,
    /// The next stored reading the phone still gets ([`state::replay_packet`]).
    #[cfg(feature = "module-status-message-rx")]
    replay: Option<usize>,
}

impl PhoneSession {
    /// Creates an idle session.
    pub fn new() -> Self {
        Self {
            api: PhoneApi::new(),
            source: FirmwareData::new(),
            packet: MeshPacket::default(),
            notify: 0,
            streaming_reported: false,
            disconnect_requested: false,
            #[cfg(feature = "module-status-message-rx")]
            replay: None,
        }
    }

    /// True after a client has requested config and before it disconnects.
    pub fn is_active(&self) -> bool {
        self.api.is_active()
    }

    /// True once the client sent `disconnect`. A TCP transport then closes
    /// the connection, as C++ does; clients such as the Python CLI wait for
    /// that close before they exit.
    pub fn disconnect_requested(&self) -> bool {
        self.disconnect_requested
    }

    /// True once the config handshake has completed.
    pub fn is_streaming(&self) -> bool {
        self.api.is_streaming()
    }

    /// Closes the session and discards pending output.
    pub fn close(&mut self) {
        self.api.close();
        self.update_presence();
    }

    /// Monotonic counter for transports that notify on new output.
    ///
    /// It changes only when the session produced something a client can read:
    /// config data, a heartbeat reply, a packet or a log record.
    pub fn notify_value(&self) -> u32 {
        self.notify
    }

    /// Handles one complete `ToRadio` protobuf payload.
    pub fn handle_frame(&mut self, payload: &[u8]) {
        match self.api.handle_to_radio(payload, &mut self.packet) {
            Ok(ToRadioEvent::ConfigRequested(_)) => {
                #[cfg(feature = "module-status-message-rx")]
                {
                    self.replay = Some(0);
                }
                self.bump();
                self.update_presence();
            }
            Ok(ToRadioEvent::Packet) => {
                let mut outgoing = core::mem::take(&mut self.packet);
                // C++ `handleToRadioPacket`: raw tunnel frames are opaque,
                // taken before anything reads them as Meshtastic.
                if crate::raw_tunnel::from_phone(&outgoing) {
                    self.update_presence();
                    return;
                }
                // C++ MeshService::handleToRadio: "We don't let clients
                // assign nodenums to their sent messages". Our own admin
                // messages (set_time_only among them) then need no session
                // passkey, as from the phone in C++.
                outgoing.from = 0;
                self.queue_packet_admission(&outgoing);
                if let Some(response) = crate::nexus::handle_phone_packet(&outgoing) {
                    self.queue_nexus_response(&outgoing, &response);
                    if let Some(job) = response.deferred().cloned() {
                        crate::nexus::deferred::wait(
                            job,
                            crate::nexus::deferred::Route::Phone(
                                crate::nexus::deferred::PhoneRoute::of(&outgoing),
                            ),
                        );
                    }
                    self.update_presence();
                    return;
                }
                #[cfg(feature = "radio-ota")]
                if crate::ota_update::from_phone(&outgoing) {
                    self.update_presence();
                    return;
                }
                if crate::admin::is_local_admin(&outgoing) {
                    if let Some(reply) = crate::admin::handle(&outgoing) {
                        state::queue_phone_packet(reply);
                    }
                } else if crate::local_delivery::is_for_us(&outgoing) {
                    crate::local_delivery::handle(&outgoing);
                } else {
                    if is_text_broadcast(&outgoing) {
                        // Our own text back to the phone: from us (C++
                        // getFrom turns the phone's 0 into our node number),
                        // or the app shows it as a message from node 0.
                        let mut ours = outgoing.clone();
                        ours.from = state::our_num();
                        state::queue_phone_packet(ours);
                    }
                    #[cfg(feature = "module-waypoint")]
                    if let Some(oximesh_proto::meshtastic::MeshPacket_::PayloadVariant::Decoded(
                        data,
                    )) = &outgoing.payload_variant
                    {
                        crate::waypoints::on_packet(state::our_num(), data);
                    }
                    let (id, channel) = (outgoing.id, outgoing.channel);
                    if RADIO_COMMANDS
                        .try_send(RadioCommand::SendPacket(outgoing))
                        .is_err()
                    {
                        // The app was told the packet was queued: a NAK
                        // tells it the packet never went out.
                        logln!("phone: radio command queue full, NAK id=0x{id:08X}");
                        state::queue_phone_nak(
                            id,
                            channel,
                            oximesh_proto::meshtastic::Routing_::Error::NoInterface,
                        );
                    }
                }
                self.update_presence();
            }
            Ok(ToRadioEvent::Heartbeat(_)) => {
                let mut status = QueueStatus::default();
                status.set_free(1).set_maxlen(1);
                self.api.push_queue_status(status);
                self.bump();
                self.update_presence();
            }
            Ok(ToRadioEvent::MqttProxy) => {
                if let Some(message) = self.api.take_mqtt_proxy() {
                    crate::mqtt::proxy_downlink(&message);
                }
                self.update_presence();
            }
            #[cfg(feature = "xmodem")]
            Ok(ToRadioEvent::Xmodem) => {
                if let Some(packet) = self.api.take_xmodem() {
                    state::queue_xmodem(packet);
                }
                self.update_presence();
            }
            Ok(ToRadioEvent::Disconnected) => {
                self.disconnect_requested = true;
                self.update_presence();
            }
            Ok(ToRadioEvent::Ignored) => self.update_presence(),
            Err(error) => {
                logln!("phone: malformed ToRadio: {error:?}");
                self.update_presence();
            }
        }
    }

    /// Queues a live packet for a client that has started a session.
    ///
    /// Returns `false` when there is no client or the packet queue is full.
    pub fn push_packet(&mut self, packet: MeshPacket) -> bool {
        if !self.api.is_active() {
            return false;
        }
        if !self.api.push_packet(packet) {
            return false;
        }
        self.bump();
        true
    }

    /// Queues the node's XModem answer; false while no session is active.
    #[cfg(feature = "xmodem")]
    pub fn push_xmodem(&mut self, packet: oximesh_proto::meshtastic::XModem) -> bool {
        if !self.api.is_active() {
            return false;
        }
        self.api.push_xmodem(packet);
        self.bump();
        true
    }

    /// Queues a warning for the app (a `ClientNotification`); false while
    /// no session is active, as [`Self::push_log`].
    pub fn push_notification(&mut self, notification: oximesh_phone::Notification) -> bool {
        if !self.api.is_active() {
            return false;
        }
        self.api.push_notification(notification);
        self.bump();
        true
    }

    /// Queues a diagnostic line for a client that has started a session.
    /// An empty `text` only wakes the session (new MQTT proxy output).
    pub fn push_log(&mut self, text: &str) -> bool {
        if !self.api.is_active() {
            return false;
        }
        if !text.is_empty() {
            self.api.push_log(text);
        }
        self.bump();
        true
    }

    /// Encodes the next StreamAPI-framed `FromRadio` message.
    ///
    /// Returns `None` when the handshake is complete and no live traffic is
    /// queued. Call again after every result until it returns `None`.
    pub fn next_frame(&mut self, out: &mut [u8]) -> Option<Result<usize, PhoneError>> {
        self.load_backlog();
        let message = self.api.next(&mut self.source)?;
        self.update_presence();
        Some(encode_from_radio(&message, out))
    }

    /// Encodes the next raw `FromRadio` message for BLE characteristics.
    pub fn next_raw(&mut self, out: &mut [u8]) -> Option<Result<usize, PhoneError>> {
        self.load_backlog();
        let message = self.api.next(&mut self.source)?;
        self.update_presence();
        Some(encode_from_radio_raw(&message, out))
    }

    /// Acknowledges a ToRadio packet to the phone.
    ///
    /// The Android/Jentastic packet queue waits for a `QueueStatus` carrying
    /// the packet id before it releases the next queued write. The C++ firmware
    /// sends one for every phone packet; without it the app can stall a channel
    /// edit after its first admin write.
    fn queue_packet_admission(&mut self, packet: &MeshPacket) {
        let mut status = QueueStatus::default();
        status
            .set_res(0)
            .set_free(1)
            .set_maxlen(1)
            .set_mesh_packet_id(packet.id);
        self.api.push_queue_status(status);
        self.bump();
    }

    fn queue_nexus_response(&mut self, request: &MeshPacket, response: &oximesh_nexus::Response) {
        if !self.api.is_active() {
            return;
        }
        let mut sent = 0;
        for packet in crate::nexus::reply::response_packets(request, response) {
            if !self.api.push_packet(packet) {
                break;
            }
            sent += 1;
        }
        // What did not fit, and any further report windows, follow later.
        crate::nexus::paging::start_phone(request, response, sent);
        self.bump();
    }

    fn bump(&mut self) {
        self.notify = self.notify.wrapping_add(1);
    }

    fn update_presence(&mut self) {
        let streaming = self.api.is_streaming() && !self.api.is_config_only();
        if streaming != self.streaming_reported {
            state::set_phone_streaming(streaming);
            self.streaming_reported = streaming;
        }
    }

    /// Moves queued text into the session once the handshake is complete.
    ///
    /// The larger backlog stays in `state`; a failed push returns the packet to
    /// it so a slow or full session cannot lose a message.
    fn load_backlog(&mut self) {
        if !self.api.is_streaming() || self.api.is_config_only() {
            return;
        }
        while !self.api.is_packet_queue_full() {
            let Some(packet) = state::pop_text_backlog() else {
                break;
            };
            if !self.api.push_packet(packet) {
                break;
            }
        }
        #[cfg(feature = "module-status-message-rx")]
        while !self.api.is_packet_queue_full() {
            let Some(packet) = self.replay.as_mut().and_then(state::replay_packet) else {
                self.replay = None;
                break;
            };
            if !self.api.push_packet(packet) {
                break;
            }
        }
    }
}

impl Drop for PhoneSession {
    fn drop(&mut self) {
        self.api.close();
        self.update_presence();
    }
}

impl Default for PhoneSession {
    fn default() -> Self {
        Self::new()
    }
}

fn is_text_broadcast(packet: &MeshPacket) -> bool {
    packet.to == u32::MAX
        && matches!(
            packet.payload_variant.as_ref(),
            Some(oximesh_proto::meshtastic::MeshPacket_::PayloadVariant::Decoded(data))
                if data.portnum == oximesh_proto::meshtastic::PortNum::TextMessageApp
        )
}

#[cfg(test)]
mod tests {
    use heapless::Vec;
    use micropb::{MessageDecode, MessageEncode, PbEncoder};
    use oximesh_proto::meshtastic::{
        Data, FromRadio, FromRadio_, MeshPacket, MeshPacket_, PortNum, ToRadio, ToRadio_,
    };
    use std::sync::Mutex;

    use super::PhoneSession;
    use crate::state;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn encode(message: &ToRadio) -> Vec<u8, 64> {
        let mut encoder = PbEncoder::new(Vec::new());
        message.encode(&mut encoder).expect("ToRadio encodes");
        encoder.into_writer()
    }

    #[test]
    fn phone_packet_is_acknowledged_with_queue_status() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut session = PhoneSession::new();
        let config = ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::WantConfigId(1)),
        };
        session.handle_frame(&encode(&config));

        let mut buffer = [0u8; 520];
        while session.next_raw(&mut buffer).is_some() {}

        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let packet = MeshPacket {
            r#id: 0x1234,
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        };
        let message = ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::Packet(packet)),
        };
        session.handle_frame(&encode(&message));

        let mut acknowledged = false;
        while let Some(Ok(len)) = session.next_raw(&mut buffer) {
            let mut from = FromRadio::default();
            from.decode_from_bytes(&buffer[..len]).unwrap();
            if let Some(FromRadio_::PayloadVariant::QueueStatus(status)) = from.payload_variant {
                assert_eq!(status.res, 0);
                assert_eq!(status.free, 1);
                assert_eq!(status.mesh_packet_id, 0x1234);
                acknowledged = true;
            }
        }
        assert!(acknowledged);
    }

    #[test]
    fn the_phone_sets_the_time_whatever_from_it_sends() {
        use oximesh_proto::meshtastic::{AdminMessage, AdminMessage_, Routing, Routing_};
        let _guard = TEST_LOCK.lock().unwrap();
        let mut session = PhoneSession::new();
        let config = ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::WantConfigId(2)),
        };
        session.handle_frame(&encode(&config));
        let mut buffer = [0u8; 520];
        while session.next_raw(&mut buffer).is_some() {}
        while state::PHONE_EVENTS.try_receive().is_ok() {}

        // Some apps fill in our node number; C++ makes it 0, so no session
        // passkey is asked for.
        let admin = AdminMessage {
            payload_variant: Some(AdminMessage_::PayloadVariant::SetTimeOnly(1_800_000_000)),
            ..AdminMessage::default()
        };
        let mut data = Data::default();
        oximesh_mesh::payload::encode_admin(&admin, &mut data).unwrap();
        let packet = MeshPacket {
            r#from: state::our_num(),
            r#to: state::our_num(),
            r#id: 0x7171,
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        };
        let mut encoder = PbEncoder::new(Vec::<u8, 128>::new());
        ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::Packet(packet)),
        }
        .encode(&mut encoder)
        .unwrap();
        session.handle_frame(&encoder.into_writer());

        // The reply goes to the phone queue the phone task drains.
        let mut answer = None;
        while let Ok(event) = state::PHONE_EVENTS.try_receive() {
            if let state::PhoneEvent::Packet(reply) = event {
                if let Some(MeshPacket_::PayloadVariant::Decoded(data)) = reply.payload_variant {
                    if data.portnum == PortNum::RoutingApp && data.request_id == 0x7171 {
                        let mut routing = Routing::default();
                        routing.decode_from_bytes(&data.payload).unwrap();
                        answer = Some(routing.variant);
                    }
                }
            }
        }
        assert_eq!(
            answer,
            Some(Some(Routing_::Variant::ErrorReason(Routing_::Error::None))),
            "an ACK, not ADMIN_BAD_SESSION_KEY"
        );
        assert!(state::epoch_now().is_some());
    }

    #[test]
    fn our_own_text_comes_back_from_us_not_from_node_0() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut session = PhoneSession::new();
        let config = ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::WantConfigId(3)),
        };
        session.handle_frame(&encode(&config));
        let mut buffer = [0u8; 520];
        while session.next_raw(&mut buffer).is_some() {}
        while state::PHONE_EVENTS.try_receive().is_ok() {}

        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let packet = MeshPacket {
            r#to: u32::MAX,
            r#id: 0x7272,
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        };
        session.handle_frame(&encode(&ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::Packet(packet)),
        }));
        let mut copy = None;
        while let Ok(event) = state::PHONE_EVENTS.try_receive() {
            if let state::PhoneEvent::Packet(packet) = event {
                if packet.id == 0x7272 {
                    copy = Some(packet.from);
                }
            }
        }
        assert_eq!(copy, Some(state::our_num()));
    }

    #[test]
    fn config_request_starts_handshake() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut session = PhoneSession::new();
        let message = ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::WantConfigId(0x1234)),
        };

        assert!(!session.is_active());
        session.handle_frame(&encode(&message));
        assert!(session.is_active());
        assert_eq!(session.notify_value(), 1);

        let mut frame = [0u8; 520];
        let Some(Ok(len)) = session.next_frame(&mut frame) else {
            panic!("handshake must produce a frame");
        };
        assert_eq!(&frame[..2], &[0x94, 0xC3]);
        assert!(len > 4);
    }

    #[test]
    fn text_backlog_is_delivered_after_handshake() {
        let _guard = TEST_LOCK.lock().unwrap();
        while state::pop_text_backlog().is_some() {}
        let mut session = PhoneSession::new();
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let mut payload = heapless::Vec::<u8, 233>::new();
        payload.extend_from_slice(b"hello").unwrap();
        data.set_payload(payload);
        let packet = MeshPacket {
            r#id: 0x5151,
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        };
        state::push_text_backlog_front(packet);

        let config = ToRadio {
            payload_variant: Some(ToRadio_::PayloadVariant::WantConfigId(0x1234)),
        };
        session.handle_frame(&encode(&config));

        let mut buffer = [0u8; 1024];
        let mut delivered = false;
        while let Some(Ok(len)) = session.next_raw(&mut buffer) {
            let mut from = FromRadio::default();
            from.decode_from_bytes(&buffer[..len]).unwrap();
            if let Some(FromRadio_::PayloadVariant::Packet(packet)) = from.payload_variant {
                if packet.id == 0x5151 {
                    delivered = true;
                }
            }
        }
        assert!(
            delivered,
            "backlog packet must be sent after ConfigComplete"
        );
    }

    #[test]
    fn idle_session_drops_live_traffic() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut session = PhoneSession::new();

        assert!(!session.push_packet(MeshPacket::default()));
        assert!(!session.push_log("no client"));
        assert_eq!(session.notify_value(), 0);
    }
}
