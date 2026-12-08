//! The phone-side protobuf flow.
//!
//! `PhoneAPI` in the C++ firmware is a resumable state machine: after a
//! `want_config_id` request it sends a fixed sequence of `FromRadio` messages,
//! then switches to live traffic. Both the official Meshtastic apps and the
//! Python CLI assume that order, so this module mirrors it deliberately.
//!
//! The state machine is generic over [`PhoneDataSource`] so it can be tested
//! on the host without a radio and implemented by the firmware against the
//! real NodeDB and configuration.

use core::convert::Infallible;
use oximesh_proto::BufWriter;

use heapless::{Deque, Vec};
use micropb::{MessageDecode, MessageEncode, PbEncoder};
use oximesh_proto::meshtastic::{
    Channel, Config, Config_, DeviceMetadata, DeviceUIConfig, FromRadio, FromRadio_, Heartbeat,
    LoRaRegionPresetMap, LogRecord, LogRecord_, MeshPacket, ModuleConfig, ModuleConfig_,
    MqttClientProxyMessage, MyNodeInfo, NodeInfo, QueueStatus, ToRadio, ToRadio_,
};

use crate::{encode, FrameError, MAX_PAYLOAD};

/// The oracle's nonce that asks for config only.
pub const SPECIAL_NONCE_ONLY_CONFIG: u32 = 69420;

/// The oracle's nonce that asks for the node database only.
pub const SPECIAL_NONCE_ONLY_NODES: u32 = 69421;

/// Number of channel slots sent by the handshake.
pub const PHONE_CHANNELS: usize = 8;

/// Number of `Config` variants sent by the handshake.
pub const PHONE_CONFIGS: usize = 10;

/// Number of `ModuleConfig` variants sent by the handshake.
pub const PHONE_MODULE_CONFIGS: usize = 17;

/// Maximum number of live packets queued for the phone.
pub const PHONE_PACKET_QUEUE: usize = 8;

/// Errors from phone message decoding, encoding or framing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneError {
    /// The protobuf bytes were malformed.
    Decode,
    /// The encoded protobuf did not fit the 512-byte phone message.
    Encode,
    /// The framed transport message did not fit the caller's buffer.
    Frame(FrameError),
}

impl From<FrameError> for PhoneError {
    fn from(error: FrameError) -> Self {
        Self::Frame(error)
    }
}

/// What the firmware needs to do after a `ToRadio` message.
#[derive(Clone, Debug, PartialEq)]
pub enum ToRadioEvent {
    /// The client asked for the config sequence with this nonce.
    ConfigRequested(u32),
    /// The client asked us to send a mesh packet.
    /// The decoded packet is written to the caller's buffer.
    Packet,
    /// The client is going away or wants a fresh session later.
    Disconnected,
    /// The client sent a keepalive.
    Heartbeat(u32),
    /// The app relayed a broker message (MQTT client proxy); take it with
    /// [`PhoneApi::take_mqtt_proxy`].
    MqttProxy,
    /// A message this implementation intentionally ignores.
    Ignored,
}

/// Data the phone API needs from the firmware.
///
/// Implementations must be cheap and non-blocking: the handshake calls these
/// methods while the radio task may be waiting for airtime.
pub trait PhoneDataSource {
    /// Number of nodes in the local database, including us.
    fn node_count(&self) -> usize;

    /// Fills the `MyInfo` message. The caller forces `nodedb_count`.
    fn fill_my_info(&mut self, info: &mut MyNodeInfo);

    /// Fills our own `NodeInfo`.
    fn own_node_info(&mut self, info: &mut NodeInfo) -> bool;

    /// Fills one channel slot. Returning false keeps the index but sends a
    /// default channel, which is friendlier to clients than a gap.
    fn channel(&mut self, index: usize, out: &mut Channel) -> bool;

    /// Fills one `Config` variant.
    fn config(&mut self, index: usize, out: &mut Config) -> bool;

    /// Fills one `ModuleConfig` variant.
    fn module_config(&mut self, index: usize, out: &mut ModuleConfig) -> bool;

    /// Fills the node at `index`, skipping our own entry if it appears.
    fn node_info(&mut self, index: usize, out: &mut NodeInfo) -> bool;

    /// Fills the optional UI config. The default is an empty config.
    fn fill_ui_config(&mut self, _out: &mut DeviceUIConfig) {}

    /// Fills the metadata message. The default is a minimal V3 identity.
    fn fill_metadata(&mut self, out: &mut DeviceMetadata) {
        out.set_firmware_version(heapless::String::try_from("2.8.2-Oxi").expect("version fits"));
        out.set_hw_model(oximesh_proto::meshtastic::HardwareModel::HeltecV3);
        out.set_role(Config_::DeviceConfig_::Role::Client);
    }

    /// Fills the region/preset map. The default has no restrictions.
    fn fill_region_presets(&mut self, _out: &mut LoRaRegionPresetMap) {}

    /// The next broker message to hand to the app (MQTT client proxy).
    fn mqtt_proxy_message(&mut self) -> Option<MqttClientProxyMessage> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    SendMyInfo,
    SendUiData,
    SendOwnNodeInfo,
    SendMetadata,
    SendRegionPresets,
    SendChannels,
    SendConfig,
    SendModuleConfig,
    SendNodeInfos,
    SendComplete,
    Packets,
}

/// A resumable phone API session.
pub struct PhoneApi {
    state: State,
    nonce: u32,
    only_nodes: bool,
    only_config: bool,
    channel_index: usize,
    config_index: usize,
    module_index: usize,
    node_index: usize,
    own_num: u32,
    next_id: u32,
    packets: Deque<MeshPacket, PHONE_PACKET_QUEUE>,
    logs: Deque<heapless::String<96>, 4>,
    queue_status: Option<QueueStatus>,
    mqtt_in: Option<MqttClientProxyMessage>,
}

impl PhoneApi {
    /// Creates an idle session.
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            nonce: 0,
            only_nodes: false,
            only_config: false,
            channel_index: 0,
            config_index: 0,
            module_index: 0,
            node_index: 0,
            own_num: 0,
            next_id: 0,
            packets: Deque::new(),
            logs: Deque::new(),
            queue_status: None,
            mqtt_in: None,
        }
    }

    /// Starts or restarts the config handshake for a client nonce.
    pub fn start_config(&mut self, nonce: u32) {
        self.nonce = nonce;
        self.only_nodes = nonce == SPECIAL_NONCE_ONLY_NODES;
        self.only_config = nonce == SPECIAL_NONCE_ONLY_CONFIG;
        self.channel_index = 0;
        self.config_index = 0;
        self.module_index = 0;
        self.node_index = 0;
        self.own_num = 0;
        self.next_id = 0;
        self.packets.clear();
        self.logs.clear();
        self.queue_status = None;
        self.state = if self.only_nodes {
            State::SendOwnNodeInfo
        } else {
            State::SendMyInfo
        };
    }

    /// Closes the session and discards pending output.
    pub fn close(&mut self) {
        self.state = State::Idle;
        self.nonce = 0;
        self.only_nodes = false;
        self.only_config = false;
        self.packets.clear();
        self.logs.clear();
        self.queue_status = None;
    }

    /// True after a client has asked for config and before it disconnects.
    pub fn is_active(&self) -> bool {
        self.state != State::Idle
    }

    /// True once the handshake has completed and live packets may flow.
    pub fn is_streaming(&self) -> bool {
        self.state == State::Packets
    }

    /// True for the Android config-only stage (`SPECIAL_NONCE_ONLY_CONFIG`).
    ///
    /// The app restarts the handshake immediately afterwards with the nodes
    /// nonce, so this stage must not consume the shared text backlog.
    pub fn is_config_only(&self) -> bool {
        self.only_config
    }

    /// Queues a live packet for the phone.
    ///
    /// A full queue drops the newest packet and returns it, so the radio task
    /// can keep running without allocating or blocking.
    pub fn push_packet(&mut self, packet: MeshPacket) -> bool {
        self.packets.push_back(packet).is_ok()
    }

    /// True when the live packet queue has no room for another packet.
    ///
    /// A caller with its own backlog checks this before dequeuing so a full
    /// session queue cannot discard a message.
    pub fn is_packet_queue_full(&self) -> bool {
        self.packets.len() >= PHONE_PACKET_QUEUE
    }

    /// The broker message from the last [`ToRadioEvent::MqttProxy`].
    pub fn take_mqtt_proxy(&mut self) -> Option<MqttClientProxyMessage> {
        self.mqtt_in.take()
    }

    /// Queues a queue-status reply, usually after a heartbeat.
    pub fn push_queue_status(&mut self, status: QueueStatus) {
        self.queue_status = Some(status);
    }

    /// Queues a short diagnostic line for the phone console.
    pub fn push_log(&mut self, text: &str) {
        let mut message = heapless::String::new();
        for character in text.chars().take(95) {
            let _ = message.push(character);
        }
        let _ = self.logs.push_back(message);
    }

    /// Decodes and handles one `ToRadio` payload from a StreamAPI frame.
    ///
    /// A client-sent mesh packet is copied into `packet` instead of being
    /// carried in the event. That keeps the event small on embedded stacks and
    /// avoids an extra copy inside the firmware.
    pub fn handle_to_radio(
        &mut self,
        bytes: &[u8],
        packet: &mut MeshPacket,
    ) -> Result<ToRadioEvent, PhoneError> {
        let mut message = ToRadio::default();
        message
            .decode_from_bytes(bytes)
            .map_err(|_: micropb::DecodeError<Infallible>| PhoneError::Decode)?;

        match message.payload_variant {
            Some(ToRadio_::PayloadVariant::Packet(incoming)) => {
                *packet = incoming;
                Ok(ToRadioEvent::Packet)
            }
            Some(ToRadio_::PayloadVariant::WantConfigId(nonce)) => {
                self.start_config(nonce);
                Ok(ToRadioEvent::ConfigRequested(nonce))
            }
            Some(ToRadio_::PayloadVariant::Disconnect(_)) => {
                self.close();
                Ok(ToRadioEvent::Disconnected)
            }
            Some(ToRadio_::PayloadVariant::Heartbeat(Heartbeat { nonce })) => {
                Ok(ToRadioEvent::Heartbeat(nonce))
            }
            // C++ takes proxy messages only once the handshake is done.
            Some(ToRadio_::PayloadVariant::MqttClientProxyMessage(message))
                if self.state == State::Packets =>
            {
                self.mqtt_in = Some(message);
                Ok(ToRadioEvent::MqttProxy)
            }
            Some(ToRadio_::PayloadVariant::XmodemPacket(_))
            | Some(ToRadio_::PayloadVariant::MqttClientProxyMessage(_))
            | None => Ok(ToRadioEvent::Ignored),
        }
    }

    /// Produces the next `FromRadio` message, if any.
    ///
    /// The method advances one state per message. Call it repeatedly and send
    /// each result to the client; when it returns `None`, the handshake is
    /// complete and there is no live traffic queued.
    pub fn next(&mut self, source: &mut impl PhoneDataSource) -> Option<FromRadio> {
        loop {
            match self.state {
                State::Idle => return None,
                State::SendMyInfo => {
                    let mut info = MyNodeInfo::default();
                    source.fill_my_info(&mut info);
                    info.nodedb_count = source.node_count().min(u16::MAX as usize) as u16;
                    self.own_num = info.my_node_num;
                    self.state = State::SendUiData;
                    return Some(self.finish(FromRadio_::PayloadVariant::MyInfo(info)));
                }
                State::SendUiData => {
                    let mut config = DeviceUIConfig::default();
                    source.fill_ui_config(&mut config);
                    self.state = State::SendOwnNodeInfo;
                    return Some(self.finish(FromRadio_::PayloadVariant::DeviceuiConfig(config)));
                }
                State::SendOwnNodeInfo => {
                    let mut info = NodeInfo::default();
                    if !source.own_node_info(&mut info) || info.num == 0 {
                        info.num = self.own_num;
                    }
                    if info.num == 0 {
                        // A data source without an identity should still keep
                        // the handshake moving; the phone can show a blank
                        // node and the next boot can recover.
                        info.num = 1;
                    }
                    self.own_num = info.num;
                    if self.only_nodes {
                        self.node_index = 0;
                        self.state = State::SendNodeInfos;
                    } else {
                        self.state = State::SendMetadata;
                    }
                    return Some(self.finish(FromRadio_::PayloadVariant::NodeInfo(info)));
                }
                State::SendMetadata => {
                    let mut metadata = DeviceMetadata::default();
                    source.fill_metadata(&mut metadata);
                    self.state = State::SendRegionPresets;
                    return Some(self.finish(FromRadio_::PayloadVariant::Metadata(metadata)));
                }
                State::SendRegionPresets => {
                    let mut presets = LoRaRegionPresetMap::default();
                    source.fill_region_presets(&mut presets);
                    self.channel_index = 0;
                    self.state = State::SendChannels;
                    return Some(self.finish(FromRadio_::PayloadVariant::RegionPresets(presets)));
                }
                State::SendChannels => {
                    let mut channel = Channel::default();
                    let valid = source.channel(self.channel_index, &mut channel);
                    if !valid {
                        channel = Channel::default();
                    }
                    channel.set_index(self.channel_index as i8);
                    self.channel_index += 1;
                    if self.channel_index >= PHONE_CHANNELS {
                        self.config_index = 0;
                        self.state = State::SendConfig;
                    }
                    return Some(self.finish(FromRadio_::PayloadVariant::Channel(channel)));
                }
                State::SendConfig => {
                    let mut config = Config::default();
                    if !source.config(self.config_index, &mut config) {
                        config = default_config(self.config_index);
                    }
                    self.config_index += 1;
                    if self.config_index >= PHONE_CONFIGS {
                        self.module_index = 0;
                        self.state = State::SendModuleConfig;
                    }
                    return Some(self.finish(FromRadio_::PayloadVariant::Config(config)));
                }
                State::SendModuleConfig => {
                    let mut config = ModuleConfig::default();
                    if !source.module_config(self.module_index, &mut config) {
                        config = default_module_config(self.module_index);
                    }
                    self.module_index += 1;
                    if self.module_index >= PHONE_MODULE_CONFIGS {
                        if self.only_config {
                            // Keep the nonce: the app's two-stage handshake
                            // matches ConfigCompleteId against the special
                            // 69420 value. Clearing it made Android discard the
                            // stage-1 completion and retry forever.
                            self.state = State::SendComplete;
                        } else {
                            self.node_index = 0;
                            self.state = State::SendNodeInfos;
                        }
                    }
                    return Some(self.finish(FromRadio_::PayloadVariant::ModuleConfig(config)));
                }
                State::SendNodeInfos => {
                    if self.node_index < source.node_count() {
                        let index = self.node_index;
                        self.node_index += 1;
                        let mut info = NodeInfo::default();
                        if !source.node_info(index, &mut info) || info.num == self.own_num {
                            continue;
                        }
                        return Some(self.finish(FromRadio_::PayloadVariant::NodeInfo(info)));
                    }

                    self.state = State::SendComplete;
                }
                State::SendComplete => {
                    let nonce = self.nonce;
                    self.nonce = 0;
                    self.state = State::Packets;
                    return Some(self.finish(FromRadio_::PayloadVariant::ConfigCompleteId(nonce)));
                }
                State::Packets => {
                    if let Some(message) = self.logs.pop_front() {
                        let source = heapless::String::try_from("OxiMesh").expect("source fits");
                        let record = LogRecord {
                            r#message: heapless::String::try_from(message.as_str())
                                .expect("log message fits"),
                            r#time: 0,
                            source,
                            r#level: LogRecord_::Level::Info,
                        };
                        return Some(self.finish(FromRadio_::PayloadVariant::LogRecord(record)));
                    }
                    if let Some(status) = self.queue_status.take() {
                        return Some(self.finish(FromRadio_::PayloadVariant::QueueStatus(status)));
                    }
                    // C++ order: after queue status, before mesh packets.
                    if let Some(message) = source.mqtt_proxy_message() {
                        return Some(
                            self.finish(FromRadio_::PayloadVariant::MqttClientProxyMessage(
                                message,
                            )),
                        );
                    }
                    if let Some(packet) = self.packets.pop_front() {
                        return Some(self.finish(FromRadio_::PayloadVariant::Packet(packet)));
                    }
                    return None;
                }
            }
        }
    }

    fn finish(&mut self, variant: FromRadio_::PayloadVariant) -> FromRadio {
        self.next_id = self.next_id.wrapping_add(1);
        FromRadio {
            r#id: self.next_id,
            r#payload_variant: Some(variant),
        }
    }
}

impl Default for PhoneApi {
    fn default() -> Self {
        Self::new()
    }
}

fn default_config(index: usize) -> Config {
    let variant = match index {
        0 => Config_::PayloadVariant::Device(Default::default()),
        1 => Config_::PayloadVariant::Position(Default::default()),
        2 => Config_::PayloadVariant::Power(Default::default()),
        3 => Config_::PayloadVariant::Network(Default::default()),
        4 => Config_::PayloadVariant::Display(Default::default()),
        5 => Config_::PayloadVariant::Lora(Default::default()),
        6 => Config_::PayloadVariant::Bluetooth(Default::default()),
        7 => Config_::PayloadVariant::Security(Default::default()),
        8 => Config_::PayloadVariant::Sessionkey(Default::default()),
        _ => Config_::PayloadVariant::DeviceUi(Default::default()),
    };

    Config {
        r#payload_variant: Some(variant),
    }
}

fn default_module_config(index: usize) -> ModuleConfig {
    let variant = match index {
        0 => ModuleConfig_::PayloadVariant::Mqtt(Default::default()),
        1 => ModuleConfig_::PayloadVariant::Serial(Default::default()),
        2 => ModuleConfig_::PayloadVariant::ExternalNotification(Default::default()),
        3 => ModuleConfig_::PayloadVariant::StoreForward(Default::default()),
        4 => ModuleConfig_::PayloadVariant::RangeTest(Default::default()),
        5 => ModuleConfig_::PayloadVariant::Telemetry(Default::default()),
        6 => ModuleConfig_::PayloadVariant::CannedMessage(Default::default()),
        7 => ModuleConfig_::PayloadVariant::Audio(Default::default()),
        8 => ModuleConfig_::PayloadVariant::RemoteHardware(Default::default()),
        9 => ModuleConfig_::PayloadVariant::NeighborInfo(Default::default()),
        10 => ModuleConfig_::PayloadVariant::AmbientLighting(Default::default()),
        11 => ModuleConfig_::PayloadVariant::DetectionSensor(Default::default()),
        12 => ModuleConfig_::PayloadVariant::Paxcounter(Default::default()),
        13 => ModuleConfig_::PayloadVariant::Statusmessage(Default::default()),
        14 => ModuleConfig_::PayloadVariant::TrafficManagement(Default::default()),
        15 => ModuleConfig_::PayloadVariant::Tak(Default::default()),
        _ => ModuleConfig_::PayloadVariant::MeshBeacon(Default::default()),
    };

    ModuleConfig {
        r#payload_variant: Some(variant),
    }
}

/// Encodes one `FromRadio` message and wraps it in StreamAPI framing.
pub fn encode_from_radio(message: &FromRadio, out: &mut [u8]) -> Result<usize, PhoneError> {
    let mut payload = [0u8; MAX_PAYLOAD];
    let len = encode_from_radio_raw(message, &mut payload)?;
    encode(&payload[..len], out).map_err(PhoneError::Frame)
}

/// Encodes one `FromRadio` message without StreamAPI framing.
///
/// BLE carries protobuf messages directly in characteristic values; only the
/// serial/TCP transports use the 0x94C3 framing.
pub fn encode_from_radio_raw(message: &FromRadio, out: &mut [u8]) -> Result<usize, PhoneError> {
    let mut buffer = Vec::<u8, MAX_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    message
        .encode(&mut encoder)
        .map_err(|_| PhoneError::Encode)?;
    let payload = buffer;
    if out.len() < payload.len() {
        return Err(PhoneError::Frame(FrameError::BufferTooSmall));
    }
    out[..payload.len()].copy_from_slice(&payload);
    Ok(payload.len())
}

#[cfg(test)]
mod tests {
    use heapless::{String, Vec};
    use micropb::{MessageDecode, MessageEncode, PbEncoder};
    use oximesh_proto::meshtastic::{
        Channel, ChannelSettings, Channel_, Config, Config_, DeviceMetadata, DeviceUIConfig,
        FromRadio, FromRadio_, HardwareModel, LoRaRegionPresetMap, MeshPacket, ModuleConfig,
        MyNodeInfo, NodeInfo, QueueStatus, ToRadio, ToRadio_, User,
    };

    use super::{
        encode_from_radio, PhoneApi, PhoneDataSource, ToRadioEvent, PHONE_CHANNELS, PHONE_CONFIGS,
        PHONE_MODULE_CONFIGS, SPECIAL_NONCE_ONLY_CONFIG, SPECIAL_NONCE_ONLY_NODES,
    };

    struct MockSource {
        own: NodeInfo,
        peers: Vec<NodeInfo, 4>,
    }

    impl MockSource {
        fn new() -> Self {
            let mut owner = User::default();
            owner
                .set_id(String::try_from("!badc0de").unwrap())
                .set_long_name(String::try_from("OxiMesh").unwrap())
                .set_short_name(String::try_from("oxi").unwrap())
                .set_hw_model(HardwareModel::HeltecV3);

            let mut own = NodeInfo::default();
            own.set_num(0x0BAD_C0DE).set_user(owner);

            let mut peer = NodeInfo::default();
            peer.set_num(0x1234_5678);

            Self {
                own,
                peers: Vec::from_slice(&[peer]).unwrap(),
            }
        }
    }

    impl PhoneDataSource for MockSource {
        fn node_count(&self) -> usize {
            1 + self.peers.len()
        }

        fn fill_my_info(&mut self, info: &mut MyNodeInfo) {
            info.set_my_node_num(self.own.num)
                .set_reboot_count(1)
                .set_pio_env(String::try_from("OxiMesh").unwrap());
        }

        fn own_node_info(&mut self, info: &mut NodeInfo) -> bool {
            *info = self.own.clone();
            true
        }

        fn channel(&mut self, index: usize, out: &mut Channel) -> bool {
            if index != 0 {
                return false;
            }
            let mut settings = ChannelSettings::default();
            settings.set_name(String::try_from("NarrowPlus").unwrap());
            out.set_index(0).set_settings(settings);
            out.set_role(Channel_::Role::Primary);
            true
        }

        fn config(&mut self, index: usize, out: &mut Config) -> bool {
            if index == 5 {
                let mut lora = Config_::LoRaConfig::default();
                lora.set_region(Config_::LoRaConfig_::RegionCode::Eu868);
                lora.set_use_preset(false);
                lora.set_bandwidth(62);
                lora.set_spread_factor(6);
                lora.set_coding_rate(5);
                lora.set_hop_limit(3);
                out.r#payload_variant = Some(Config_::PayloadVariant::Lora(lora));
                return true;
            }
            false
        }

        fn module_config(&mut self, _index: usize, _out: &mut ModuleConfig) -> bool {
            false
        }

        fn node_info(&mut self, index: usize, out: &mut NodeInfo) -> bool {
            if index == 0 {
                *out = self.own.clone();
                true
            } else if let Some(peer) = self.peers.get(index - 1) {
                *out = peer.clone();
                true
            } else {
                false
            }
        }

        fn fill_ui_config(&mut self, out: &mut DeviceUIConfig) {
            out.set_version(1);
        }

        fn fill_metadata(&mut self, out: &mut DeviceMetadata) {
            out.set_firmware_version(String::try_from("2.8.2-Oxi").unwrap())
                .set_hw_model(HardwareModel::HeltecV3)
                .set_hasBluetooth(false);
        }

        fn fill_region_presets(&mut self, _out: &mut LoRaRegionPresetMap) {}
    }

    fn collect_handshake(api: &mut PhoneApi, source: &mut MockSource) -> Vec<FromRadio, 64> {
        let mut messages = Vec::new();
        while let Some(message) = api.next(source) {
            messages.push(message).unwrap();
        }
        messages
    }

    #[test]
    fn handshake_sends_the_cpp_order_and_terminates() {
        let mut api = PhoneApi::new();
        let mut source = MockSource::new();
        api.start_config(0x1234);

        let messages = collect_handshake(&mut api, &mut source);

        assert!(matches!(
            messages[0].payload_variant,
            Some(FromRadio_::PayloadVariant::MyInfo(_))
        ));
        assert!(matches!(
            messages[1].payload_variant,
            Some(FromRadio_::PayloadVariant::DeviceuiConfig(_))
        ));
        assert!(matches!(
            messages[2].payload_variant,
            Some(FromRadio_::PayloadVariant::NodeInfo(_))
        ));
        assert!(matches!(
            messages[3].payload_variant,
            Some(FromRadio_::PayloadVariant::Metadata(_))
        ));
        assert!(matches!(
            messages[4].payload_variant,
            Some(FromRadio_::PayloadVariant::RegionPresets(_))
        ));
        assert_eq!(
            messages
                .iter()
                .filter(|message| matches!(
                    message.payload_variant,
                    Some(FromRadio_::PayloadVariant::Channel(_))
                ))
                .count(),
            PHONE_CHANNELS
        );
        assert_eq!(
            messages
                .iter()
                .filter(|message| matches!(
                    message.payload_variant,
                    Some(FromRadio_::PayloadVariant::Config(_))
                ))
                .count(),
            PHONE_CONFIGS
        );
        assert_eq!(
            messages
                .iter()
                .filter(|message| matches!(
                    message.payload_variant,
                    Some(FromRadio_::PayloadVariant::ModuleConfig(_))
                ))
                .count(),
            PHONE_MODULE_CONFIGS
        );
        assert!(matches!(
            messages.last().unwrap().payload_variant,
            Some(FromRadio_::PayloadVariant::ConfigCompleteId(0x1234))
        ));
        assert!(api.is_streaming());
    }

    #[test]
    fn config_only_handshake_echoes_the_special_nonce() {
        let mut api = PhoneApi::new();
        let mut source = MockSource::new();
        api.start_config(SPECIAL_NONCE_ONLY_CONFIG);

        let messages = collect_handshake(&mut api, &mut source);

        assert!(matches!(
            messages.first().unwrap().payload_variant,
            Some(FromRadio_::PayloadVariant::MyInfo(_))
        ));
        assert_eq!(
            messages
                .iter()
                .filter(|message| matches!(
                    message.payload_variant,
                    Some(FromRadio_::PayloadVariant::ModuleConfig(_))
                ))
                .count(),
            PHONE_MODULE_CONFIGS
        );
        assert!(matches!(
            messages.last().unwrap().payload_variant,
            Some(FromRadio_::PayloadVariant::ConfigCompleteId(
                SPECIAL_NONCE_ONLY_CONFIG
            ))
        ));
        assert!(api.is_streaming());
    }

    #[test]
    fn node_info_only_handshake_echoes_the_special_nonce() {
        let mut api = PhoneApi::new();
        let mut source = MockSource::new();
        api.start_config(SPECIAL_NONCE_ONLY_NODES);

        let messages = collect_handshake(&mut api, &mut source);

        assert!(matches!(
            messages.first().unwrap().payload_variant,
            Some(FromRadio_::PayloadVariant::NodeInfo(_))
        ));
        assert_eq!(
            messages
                .iter()
                .filter(|message| matches!(
                    message.payload_variant,
                    Some(FromRadio_::PayloadVariant::NodeInfo(_))
                ))
                .count(),
            2
        );
        assert!(matches!(
            messages.last().unwrap().payload_variant,
            Some(FromRadio_::PayloadVariant::ConfigCompleteId(
                SPECIAL_NONCE_ONLY_NODES
            ))
        ));
        assert!(api.is_streaming());
    }

    #[test]
    fn live_packets_are_queued_after_config_complete() {
        let mut api = PhoneApi::new();
        let mut source = MockSource::new();
        api.start_config(1);
        let _ = collect_handshake(&mut api, &mut source);

        let packet = MeshPacket::default();
        assert!(api.push_packet(packet.clone()));

        let message = api.next(&mut source).unwrap();
        assert_eq!(
            message.payload_variant,
            Some(FromRadio_::PayloadVariant::Packet(packet))
        );
        assert!(api.next(&mut source).is_none());
    }

    #[test]
    fn to_radio_want_config_starts_the_handshake() {
        let mut api = PhoneApi::new();
        let message = ToRadio {
            r#payload_variant: Some(ToRadio_::PayloadVariant::WantConfigId(0xABC)),
        };
        let mut encoded = Vec::<u8, 32>::new();
        let mut encoder = PbEncoder::new(&mut encoded);
        message.encode(&mut encoder).unwrap();
        let bytes = encoder.into_writer();

        let mut packet = MeshPacket::default();
        assert_eq!(
            api.handle_to_radio(bytes, &mut packet).unwrap(),
            ToRadioEvent::ConfigRequested(0xABC)
        );
        assert!(api.is_active());
    }

    #[test]
    fn to_radio_packet_is_returned_for_the_router() {
        let mut api = PhoneApi::new();
        let mut expected = MeshPacket::default();
        expected.set_from(0x1234);
        let message = ToRadio {
            r#payload_variant: Some(ToRadio_::PayloadVariant::Packet(expected.clone())),
        };

        let mut encoded = Vec::<u8, 64>::new();
        let mut encoder = PbEncoder::new(&mut encoded);
        message.encode(&mut encoder).unwrap();

        let mut packet = MeshPacket::default();
        assert_eq!(
            api.handle_to_radio(encoder.into_writer(), &mut packet)
                .unwrap(),
            ToRadioEvent::Packet
        );
        assert_eq!(packet, expected);
    }

    #[test]
    fn heartbeat_is_reported_and_can_queue_status() {
        let mut api = PhoneApi::new();
        let mut source = MockSource::new();
        api.start_config(1);
        let _ = collect_handshake(&mut api, &mut source);

        let message = ToRadio {
            r#payload_variant: Some(ToRadio_::PayloadVariant::Heartbeat(
                oximesh_proto::meshtastic::Heartbeat { nonce: 7 },
            )),
        };
        let mut encoded = Vec::<u8, 32>::new();
        let mut encoder = PbEncoder::new(&mut encoded);
        message.encode(&mut encoder).unwrap();

        let mut packet = MeshPacket::default();
        assert_eq!(
            api.handle_to_radio(encoder.into_writer(), &mut packet)
                .unwrap(),
            ToRadioEvent::Heartbeat(7)
        );

        api.push_queue_status(QueueStatus::default());
        assert!(matches!(
            api.next(&mut source).unwrap().payload_variant,
            Some(FromRadio_::PayloadVariant::QueueStatus(_))
        ));
    }

    #[test]
    fn from_radio_encoding_round_trips_through_the_stream_frame() {
        let mut api = PhoneApi::new();
        let mut source = MockSource::new();
        api.start_config(9);
        let message = api.next(&mut source).unwrap();

        let mut framed = [0u8; 1024];
        let len = encode_from_radio(&message, &mut framed).unwrap();
        assert_eq!(&framed[..2], &[0x94, 0xC3]);

        let payload = &framed[4..len];
        let mut decoded = FromRadio::default();
        decoded.decode_from_bytes(payload).unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn only_nodes_skips_config_and_stops_after_nodes() {
        let mut api = PhoneApi::new();
        let mut source = MockSource::new();
        api.start_config(super::SPECIAL_NONCE_ONLY_NODES);

        let messages = collect_handshake(&mut api, &mut source);
        assert_eq!(messages.len(), 3);
        assert!(matches!(
            messages[0].payload_variant,
            Some(FromRadio_::PayloadVariant::NodeInfo(_))
        ));
        assert!(matches!(
            messages[1].payload_variant,
            Some(FromRadio_::PayloadVariant::NodeInfo(_))
        ));
        assert!(matches!(
            messages[2].payload_variant,
            Some(FromRadio_::PayloadVariant::ConfigCompleteId(
                super::SPECIAL_NONCE_ONLY_NODES
            ))
        ));
    }
}
