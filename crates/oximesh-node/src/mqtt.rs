// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! MQTT as the C++ firmware does it (`src/mqtt/MQTT.cpp`, Nexus v2.8.202).
//!
//! This module holds the rules: which packets go up (uplink), how a
//! `ServiceEnvelope` and its topic look, which broker messages come down
//! (downlink) and how they enter the mesh. The transports only move bytes:
//! the ESP32 Wi-Fi task speaks MQTT 3.1.1 to the broker itself, every board
//! can hand the messages to the phone app instead (`proxy_to_client`).
//!
//! The C++ fork has no JSON over MQTT (`json_enabled` is ignored), so there
//! is none here either.

use core::cell::RefCell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use oximesh_proto::Codec;

use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use heapless::{Deque, String, Vec};
use micropb::PbEncoder;
use oximesh_mesh::PacketHeader;
use oximesh_proto::meshtastic::ModuleConfig_::MQTTConfig;
use oximesh_proto::meshtastic::{
    Data, MapReport, MeshPacket, MeshPacket_, MqttClientProxyMessage, MqttClientProxyMessage_,
    PortNum, ServiceEnvelope,
};
use oximesh_store::nexus_vault::fields;

use crate::state;

/// The public community server and its published defaults (`Default.h`).
pub const DEFAULT_SERVER: &str = "mqtt.meshtastic.org";
const DEFAULT_USERNAME: &str = "meshdev";
const DEFAULT_PASSWORD: &str = "large4cats";
/// Envelope bytes we keep per message (a LoRa frame fits with room).
pub const PAYLOAD_MAX: usize = 384;
/// Messages waiting for the broker or the phone (C++ 16 / 8).
const QUEUE_SLOTS: usize = 8;

/// One message for the broker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publish {
    /// Full topic.
    pub topic: String<64>,
    /// `ServiceEnvelope` bytes.
    pub payload: Vec<u8, PAYLOAD_MAX>,
}

crate::psram_cell::psram_static! {
    static QUEUE: Deque<Publish, QUEUE_SLOTS> = Deque::new();
}

/// Places the queue now (`state::place_psram_buffers`).
pub(crate) fn place_queue() {
    QUEUE.place();
}
/// Wakes the Wi-Fi MQTT client when something is queued.
pub static QUEUED: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// The direct broker connection is up.
pub static CONNECTED: AtomicBool = AtomicBool::new(false);
/// The broker's address is private (LAN, Tailscale): `ok_to_mqtt` is not
/// enforced (`isMqttServerAddressPrivate`).
pub static PRIVATE_BROKER: AtomicBool = AtomicBool::new(false);
/// Last map report, uptime ms (0 = never).
static LAST_MAP_REPORT_MS: AtomicU32 = AtomicU32::new(0);

fn config() -> MQTTConfig {
    state::module_config().mqtt().cloned().unwrap_or_default()
}

/// `moduleConfig.mqtt.enabled`.
pub fn enabled() -> bool {
    config().enabled
}

/// `proxy_to_client_enabled`: the phone app talks to the broker.
pub fn proxy() -> bool {
    let config = config();
    config.enabled && config.proxy_to_client_enabled
}

/// `wantsLink` without the network part: enabled, and something to do.
pub fn wanted() -> bool {
    let config = config();
    config.enabled
        && (config.map_reporting_enabled || any_channel(|s| s.uplink_enabled || s.downlink_enabled))
}

/// The direct client should be connected. Never with `tls_enabled`:
/// OxiMesh has no TLS, and a plain connection must not stand in for one.
pub fn wants_direct_link() -> bool {
    wanted() && !proxy() && !config().tls_enabled
}

/// C++ `MQTT::isValidConfig`, without its test connection: the reason a
/// config from the phone is refused, as C++'s error text.
pub fn validate(config: &MQTTConfig) -> Result<(), &'static str> {
    if config.enabled && !config.proxy_to_client_enabled {
        if !cfg!(feature = "wifi") {
            return Err("Invalid MQTT config: proxy_to_client_enabled must be enabled on nodes that do not have a network");
        }
        if config.tls_enabled {
            // C++ on a board without TLS (OxiMesh has none).
            return Err("Invalid MQTT config: tls_enabled unsupported on this node");
        }
    }
    let default_port = if config.tls_enabled { 8883 } else { 1883 };
    let (host, port) = split_host_port(&config.address, default_port);
    let default_server = host.is_empty() || host == DEFAULT_SERVER;
    if default_server && port != 1883 && port != 8883 {
        return Err("Invalid MQTT config: default server address must not have a port specified");
    }
    Ok(())
}

fn any_channel(test: impl Fn(&oximesh_proto::meshtastic::ChannelSettings) -> bool) -> bool {
    state::channels().channels.iter().any(|channel| {
        channel.role != oximesh_proto::meshtastic::Channel_::Role::Disabled
            && channel.settings().is_some_and(&test)
    })
}

/// Broker host, port and login (`PubSubConfig`). An empty address means the
/// default server with its public login; otherwise the login is used as
/// configured, even when empty.
pub struct Broker {
    /// Host name or IP.
    pub host: String<64>,
    /// TCP port.
    pub port: u16,
    /// Username, if any.
    pub username: String<64>,
    /// Password, if any.
    pub password: String<32>,
}

/// Where to connect.
pub fn broker() -> Broker {
    let config = config();
    let default_port = if config.tls_enabled { 8883 } else { 1883 };
    if config.address.is_empty() {
        return Broker {
            host: String::try_from(DEFAULT_SERVER).unwrap_or_default(),
            port: default_port,
            username: String::try_from(DEFAULT_USERNAME).unwrap_or_default(),
            password: String::try_from(DEFAULT_PASSWORD).unwrap_or_default(),
        };
    }
    let (host, port) = split_host_port(&config.address, default_port);
    Broker {
        host: String::try_from(host).unwrap_or_default(),
        port,
        username: config.username.clone(),
        password: config.password.clone(),
    }
}

/// `parseHostAndPort`: split at the first colon; a bad port keeps the default.
fn split_host_port(address: &str, default_port: u16) -> (&str, u16) {
    match address.find(':') {
        Some(at) if at > 0 => {
            let port = address[at + 1..]
                .parse::<u16>()
                .ok()
                .filter(|&port| port != 0);
            (&address[..at], port.unwrap_or(default_port))
        }
        _ => (address, default_port),
    }
}

/// C++ private ranges: 10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10,
/// and 127.0.0.1 only.
pub fn is_private(ip: [u8; 4]) -> bool {
    match ip {
        [10, ..] | [192, 168, ..] | [169, 254, ..] | [127, 0, 0, 1] => true,
        [172, b, ..] => (16..32).contains(&b),
        [100, b, ..] => (64..128).contains(&b),
        _ => false,
    }
}

/// `isMqttServerAddressPrivate`: the connected broker's IP in direct mode;
/// in proxy mode, whether the configured address is a private IPv4 literal.
fn private_broker() -> bool {
    if !proxy() {
        return PRIVATE_BROKER.load(Ordering::Relaxed);
    }
    let broker = broker();
    let mut octets = [0u8; 4];
    let mut parts = broker.host.split('.');
    for octet in &mut octets {
        match parts.next().and_then(|part| part.parse().ok()) {
            Some(value) => *octet = value,
            None => return false,
        }
    }
    parts.next().is_none() && is_private(octets)
}

/// Topic root (`msh` when empty).
fn root() -> String<32> {
    let config = config();
    if config.root.is_empty() {
        String::try_from("msh").unwrap_or_default()
    } else {
        config.root
    }
}

/// `!%08x` of a node number.
pub fn node_id(num: u32) -> String<10> {
    let mut id = String::new();
    let _ = write!(id, "!{num:08x}");
    id
}

/// A channel in use with downlink on. Disabled channels are skipped
/// (Jenny, 2026-12-20; review H-12a).
fn downlink_on(channel: &oximesh_proto::meshtastic::Channel) -> bool {
    channel.role != oximesh_proto::meshtastic::Channel_::Role::Disabled
        && channel
            .settings()
            .is_some_and(|settings| settings.downlink_enabled)
}

/// Topics the direct client subscribes to: every downlink channel, plus
/// `PKI` when any channel has downlink.
pub fn subscriptions() -> Vec<String<64>, 9> {
    let mut topics = Vec::new();
    let root = root();
    let channels = state::channels();
    let mut any = false;
    for (index, channel) in channels.channels.iter().enumerate() {
        if downlink_on(channel) {
            any = true;
            let mut topic = String::new();
            let _ = write!(topic, "{root}/2/e/{}/+", state::channel_name_for(index));
            let _ = topics.push(topic);
        }
    }
    if any {
        let mut topic = String::new();
        let _ = write!(topic, "{root}/2/e/PKI/+");
        let _ = topics.push(topic);
    }
    topics
}

fn queue(publish: Publish) {
    critical_section::with(|cs| {
        let mut queue = QUEUE.borrow(cs).borrow_mut();
        if queue.is_full() {
            queue.pop_front();
        }
        let _ = queue.push_back(publish);
    });
    if proxy() {
        state::wake_phones();
    } else {
        QUEUED.signal(());
    }
}

/// Next message for the broker or the phone.
pub fn take() -> Option<Publish> {
    critical_section::with(|cs| QUEUE.borrow(cs).borrow_mut().pop_front())
}

/// Puts a message back at the front (the broker write failed).
pub fn put_back(publish: Publish) {
    critical_section::with(|cs| {
        let _ = QUEUE.borrow(cs).borrow_mut().push_front(publish);
    });
}

/// The next queued message as a phone proxy message (`MqttClientProxyMessage`),
/// in proxy mode only.
pub fn take_proxy_message() -> Option<MqttClientProxyMessage> {
    if !proxy() {
        return None;
    }
    let publish = take()?;
    let mut message = MqttClientProxyMessage::default();
    for character in publish.topic.chars().take(59) {
        let _ = message.topic.push(character);
    }
    let end = publish.payload.len().min(435);
    message.payload_variant = Some(MqttClientProxyMessage_::PayloadVariant::Data(
        Vec::from_slice(&publish.payload[..end]).unwrap_or_default(),
    ));
    Some(message)
}

/// A broker message the app relayed (`onClientProxyReceive`). C++ takes it
/// only in proxy mode with something to do.
pub fn proxy_downlink(message: &MqttClientProxyMessage) {
    if !proxy() || !wanted() {
        return;
    }
    let bytes: &[u8] = match &message.payload_variant {
        Some(MqttClientProxyMessage_::PayloadVariant::Data(data)) => data,
        Some(MqttClientProxyMessage_::PayloadVariant::Text(text)) => text.as_bytes(),
        None => return,
    };
    if let Some(frame) = downlink(bytes) {
        let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::MqttDownlink(frame));
    }
}

/// What we know about a packet to uplink.
pub struct Uplink<'a> {
    /// The frame as on air (header + encrypted payload).
    pub frame: &'a [u8],
    /// Its decoded payload, when we could decode it.
    pub data: Option<&'a Data>,
    /// Local channel index, when decoded on a channel.
    pub channel_index: Option<usize>,
    /// PKI-encrypted.
    pub pki: bool,
    /// Receive metadata (zero for our own packets).
    pub rx: crate::rx_meta::RxMeta,
}

/// `MQTT::onSend`: queue a packet for the broker if C++ would publish it.
/// Returns true when it was queued.
#[inline(never)]
pub fn uplink(packet: &Uplink<'_>) -> bool {
    let config = config();
    if !config.enabled {
        return false;
    }
    let Ok(header) = PacketHeader::decode(packet.frame) else {
        return false;
    };
    if header.via_mqtt || !any_channel(|settings| settings.uplink_enabled) {
        return false;
    }
    let from_us = header.from.as_u32() == state::our_num();
    if let Some(data) = packet.data {
        let ok_to_mqtt = data.bitfield().is_some_and(|bitfield| bitfield & 0x01 != 0);
        let mode = state::with_nexus_vault(|vault| vault.u8(fields::MQTT_OVERRIDE_MODE));
        let refused = match mode {
            1 => false,
            2 => !ok_to_mqtt && !from_us,
            _ => !ok_to_mqtt && !from_us && !private_broker(),
        };
        if refused {
            return false;
        }
        if broker().host == DEFAULT_SERVER
            && matches!(
                data.portnum,
                PortNum::RangeTestApp | PortNum::DetectionSensorApp
            )
        {
            return false;
        }
    }
    let channel_id: String<16> = if packet.pki {
        String::try_from("PKI").unwrap_or_default()
    } else {
        let Some(index) = packet.channel_index else {
            return false;
        };
        let uplink = state::channels()
            .channels
            .get(index)
            .and_then(|channel| channel.settings().map(|settings| settings.uplink_enabled))
            .unwrap_or(false);
        if !uplink {
            return false;
        }
        state::channel_name_for(index)
    };

    let mut mesh = MeshPacket {
        r#from: header.from.as_u32(),
        r#to: header.to.as_u32(),
        r#id: header.id.as_u32(),
        r#hop_limit: header.hop_limit.as_u8(),
        r#hop_start: header.hop_start.as_u8(),
        r#want_ack: header.want_ack,
        r#next_hop: header.next_hop,
        r#relay_node: header.relay_node,
        r#pki_encrypted: packet.pki,
        r#rx_time: state::epoch_now().unwrap_or(0),
        ..MeshPacket::default()
    };
    packet.rx.apply(&mut mesh);
    if config.encryption_enabled {
        let payload = &packet.frame[oximesh_mesh::packet::HEADER_LEN..];
        mesh.channel = header.channel.as_u8();
        mesh.payload_variant = Some(MeshPacket_::PayloadVariant::Encrypted(
            Vec::from_slice(payload).unwrap_or_default(),
        ));
    } else if let Some(data) = packet.data {
        mesh.channel = packet.channel_index.unwrap_or(0) as u8;
        mesh.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data.clone()));
    } else {
        return false;
    }
    let mut topic = String::new();
    let _ = write!(
        topic,
        "{}/2/e/{channel_id}/{}",
        root(),
        node_id(state::our_num())
    );
    match envelope(topic, mesh, &channel_id) {
        Some(publish) => {
            queue(publish);
            true
        }
        None => false,
    }
}

/// Our recent PKI-encrypted packet ids (C++ `pki_encrypted`): a channel
/// whose hash is 0 has the same channel byte (review H-12b). A few, for
/// the retransmissions too.
static OWN_PKI: Mutex<RefCell<Deque<u32, 8>>> = Mutex::new(RefCell::new(Deque::new()));

/// `radio_task::seal_frame` sealed our packet `id` with PKI.
pub fn note_own_pki(id: u32) {
    critical_section::with(|cs| {
        let mut ids = OWN_PKI.borrow(cs).borrow_mut();
        if ids.is_full() {
            ids.pop_front();
        }
        let _ = ids.push_back(id);
    });
}

fn own_pki(id: u32) -> bool {
    critical_section::with(|cs| OWN_PKI.borrow(cs).borrow().iter().any(|&own| own == id))
}

/// Our own packet as it goes to the radio (`Router::send`).
#[inline(never)]
pub fn uplink_own(frame: &[u8]) {
    if !enabled() {
        return;
    }
    let Ok(header) = PacketHeader::decode(frame) else {
        return;
    };
    let pki =
        header.channel.as_u8() == 0 && !header.to.is_broadcast() && own_pki(header.id.as_u32());
    let entry = (!pki)
        .then(|| state::channel_entry_for_hash(header.channel))
        .flatten();
    // The decoded form is only needed with encryption off.
    let data = if config().encryption_enabled {
        None
    } else if pki {
        state::pki_identity()
            .zip(state::peer_public_key(header.to.as_u32()))
            .and_then(|(identity, peer)| {
                oximesh_mesh::frame::decode_frame_pki(frame, &identity, &peer).ok()
            })
            .map(|(_, data)| data)
    } else {
        entry
            .as_ref()
            .and_then(|entry| oximesh_mesh::frame::decode_frame(frame, &entry.key).ok())
            .map(|(_, data)| data)
    };
    let _ = uplink(&Uplink {
        frame,
        data: data.as_ref(),
        channel_index: entry.map(|entry| entry.index),
        pki,
        rx: crate::rx_meta::RxMeta::default(),
    });
}

/// Opaque PKI DMs we relay between two other nodes (`perhapsUplinkOpaquePki`),
/// with encryption on, each once.
#[inline(never)]
pub fn uplink_opaque(frame: &[u8], rx: crate::rx_meta::RxMeta) -> bool {
    static SEEN: Mutex<RefCell<Deque<(u32, u32), 8>>> = Mutex::new(RefCell::new(Deque::new()));
    let config = config();
    if !config.enabled || !config.encryption_enabled {
        return false;
    }
    let Ok(header) = PacketHeader::decode(frame) else {
        return false;
    };
    let our_num = state::our_num();
    let key = (header.from.as_u32(), header.id.as_u32());
    if header.via_mqtt
        || header.channel.as_u8() != 0
        || key.1 == 0
        || header.to.is_broadcast()
        || header.to.as_u32() == our_num
        || key.0 == our_num
    {
        return false;
    }
    let fresh = critical_section::with(|cs| {
        let mut seen = SEEN.borrow(cs).borrow_mut();
        if seen.iter().any(|&entry| entry == key) {
            return false;
        }
        if seen.is_full() {
            seen.pop_front();
        }
        let _ = seen.push_back(key);
        true
    });
    fresh
        && uplink(&Uplink {
            frame,
            data: None,
            channel_index: None,
            pki: true,
            rx,
        })
}

/// RAW uplink modes (OxiMesh vault `MQTT_RAW_MODE`), as muxtastic's raw
/// gateway: every LoRa frame we hear, or only those the normal uplink did not
/// publish.
pub mod raw_mode {
    /// Off.
    pub const OFF: u8 = 0;
    /// Only frames the normal uplink did not publish.
    pub const UNCOVERED: u8 = 1;
    /// Every frame heard.
    pub const ALL: u8 = 2;
}

/// The C++ region name used in topics (`RDEF`), e.g. `EU_868`.
pub fn region_name() -> &'static str {
    const NAMES: [&str; 34] = [
        "UNSET", "US", "EU_433", "EU_868", "CN", "JP", "ANZ", "KR", "TW", "RU", "IN", "NZ_865",
        "TH", "LORA_24", "UA_433", "UA_868", "MY_433", "MY_919", "SG_923", "PH_433", "PH_868",
        "PH_915", "ANZ_433", "KZ_433", "KZ_863", "NP_865", "BR_902", "ITU1_2M", "ITU2_2M",
        "EU_866", "EU_874", "EU_917", "EU_N_868", "ITU3_2M",
    ];
    let region = state::config().lora().map_or(0, |lora| lora.region.0);
    usize::try_from(region)
        .ok()
        .and_then(|index| NAMES.get(index))
        .copied()
        .unwrap_or("UNSET")
}

/// RAW uplink of a LoRa frame we heard (first copy within 60 s), to
/// `raw/<REGION>/!<sender>`: the packet as on air in a ServiceEnvelope with no
/// channel name. `covered` says the normal uplink already published it.
#[inline(never)]
pub fn uplink_raw(frame: &[u8], rx: crate::rx_meta::RxMeta, covered: bool) {
    static SEEN: Mutex<RefCell<Deque<(u32, u32, u32), 16>>> =
        Mutex::new(RefCell::new(Deque::new()));
    let mode =
        state::with_oxi_vault(|vault| vault.u8(oximesh_store::oxi_vault::fields::MQTT_RAW_MODE));
    if mode == raw_mode::OFF || (mode == raw_mode::UNCOVERED && covered) || !enabled() {
        return;
    }
    let Ok(header) = PacketHeader::decode(frame) else {
        return;
    };
    if header.via_mqtt || header.id.as_u32() == 0 {
        return;
    }
    let now = state::now_ms();
    let key = (header.from.as_u32(), header.id.as_u32());
    let fresh = critical_section::with(|cs| {
        let mut seen = SEEN.borrow(cs).borrow_mut();
        let recent = seen
            .iter()
            .any(|&(from, id, at)| (from, id) == key && now.wrapping_sub(at) < 60_000);
        if recent {
            return false;
        }
        if seen.is_full() {
            seen.pop_front();
        }
        let _ = seen.push_back((key.0, key.1, now));
        true
    });
    if !fresh {
        return;
    }
    let mut mesh = MeshPacket {
        r#from: key.0,
        r#to: header.to.as_u32(),
        r#id: key.1,
        r#channel: header.channel.as_u8(),
        r#hop_limit: header.hop_limit.as_u8(),
        r#hop_start: header.hop_start.as_u8(),
        r#want_ack: header.want_ack,
        r#next_hop: header.next_hop,
        r#relay_node: header.relay_node,
        r#rx_time: state::epoch_now().unwrap_or(0),
        r#transport_mechanism: MeshPacket_::TransportMechanism::TransportLora,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Encrypted(
            Vec::from_slice(&frame[oximesh_mesh::packet::HEADER_LEN..]).unwrap_or_default(),
        )),
        ..MeshPacket::default()
    };
    rx.apply(&mut mesh);
    let mut topic = String::new();
    let _ = write!(topic, "raw/{}/{}", region_name(), node_id(key.0));
    if let Some(publish) = envelope(topic, mesh, "") {
        queue(publish);
    }
}

fn envelope(topic: String<64>, packet: MeshPacket, channel_id: &str) -> Option<Publish> {
    let mut envelope = ServiceEnvelope::default();
    envelope.set_packet(packet);
    envelope.channel_id = String::try_from(channel_id).ok()?;
    envelope.gateway_id = String::try_from(node_id(state::our_num()).as_str()).ok()?;
    let mut payload = Vec::new();
    envelope
        .encode_buf(&mut PbEncoder::new(oximesh_proto::BufWriter::new(
            &mut payload,
        )))
        .ok()?;
    Some(Publish { topic, payload })
}

/// `MQTT::onReceiveProto`: a broker (or phone proxy) message. Returns the
/// frame to handle as if heard (with transport MQTT), or `None`.
#[inline(never)]
pub fn downlink(payload: &[u8]) -> Option<Vec<u8, 255>> {
    let config = config();
    if !config.enabled || payload.is_empty() {
        return None;
    }
    let mut envelope = ServiceEnvelope::default();
    if envelope.decode_slice(payload).is_err() || envelope.packet().is_none() {
        return None;
    }
    let channel_id = envelope.channel_id.as_str();
    let pki = channel_id == "PKI";
    let channels = state::channels();
    let downlink_channel = channels
        .channels
        .iter()
        .enumerate()
        .find_map(|(index, channel)| {
            (downlink_on(channel) && state::channel_name_for(index).as_str() == channel_id)
                .then_some(index)
        });
    let any_downlink = channels.channels.iter().any(downlink_on);
    if (pki && !any_downlink) || (!pki && downlink_channel.is_none()) {
        return None;
    }
    let packet = &envelope.packet;
    let our_num = state::our_num();
    let from_us = packet.from == 0 || packet.from == our_num;
    if envelope.gateway_id.as_str() == node_id(our_num).as_str() {
        // Our own packet back from our gateway: the phone gets an ACK.
        if from_us {
            implicit_ack(packet.id, downlink_channel.unwrap_or(0));
        }
        return None;
    }
    if from_us || packet.hop_limit > 7 || packet.hop_start > 7 {
        return None;
    }
    if packet.from == u32::MAX || state::ignore_mqtt() || state::is_vanilla_ignored(packet.from) {
        return None;
    }
    let mut header = PacketHeader {
        to: oximesh_mesh::NodeNum::from_u32(packet.to),
        from: oximesh_mesh::NodeNum::from_u32(packet.from),
        id: oximesh_mesh::PacketId::from_u32(packet.id),
        hop_limit: oximesh_mesh::HopLimit::new(packet.hop_limit).unwrap_or_default(),
        hop_start: oximesh_mesh::HopStart::new(packet.hop_start).unwrap_or_default(),
        want_ack: packet.want_ack,
        via_mqtt: true,
        ..PacketHeader::default()
    };
    let mut frame = [0u8; 255];
    let len = match &packet.payload_variant {
        Some(MeshPacket_::PayloadVariant::Encrypted(bytes)) => {
            if pki {
                let to_us = packet.to == our_num;
                let both_known =
                    state::is_known_node(packet.from) && state::is_known_node(packet.to);
                if !to_us && !both_known {
                    return None;
                }
            }
            header.channel = oximesh_mesh::ChannelHash::from_u8(packet.channel);
            let Ok(header_len) = header.encode(&mut frame) else {
                return None;
            };
            let end = header_len + bytes.len();
            if end > frame.len() {
                return None;
            }
            frame[header_len..end].copy_from_slice(bytes);
            end
        }
        Some(MeshPacket_::PayloadVariant::Decoded(data)) => {
            if config.encryption_enabled || data.portnum == PortNum::AdminApp || pki {
                return None;
            }
            let entry = downlink_channel.and_then(state::channel_entry_for_index)?;
            header.channel = entry.hash;
            match oximesh_mesh::frame::encode_frame(&header, data, &entry.key, &mut frame) {
                Ok(len) => len,
                Err(_) => return None,
            }
        }
        None => return None,
    };
    Vec::from_slice(&frame[..len]).ok()
}

/// Local ACK for our packet seen through our own gateway (to the phone only;
/// LoRa retries go on, as in C++).
fn implicit_ack(id: u32, channel: usize) {
    let mut data = oximesh_mesh::payload::ack_data(id);
    data.set_request_id(id);
    let packet = MeshPacket {
        r#from: state::our_num(),
        r#to: state::our_num(),
        r#channel: channel as u8,
        r#id: state::next_packet_id(),
        r#transport_mechanism: MeshPacket_::TransportMechanism::TransportMqtt,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    state::queue_phone_packet(packet);
}

/// The link carries traffic: direct client connected, or proxy mode.
pub fn linked() -> bool {
    wanted() && (proxy() || CONNECTED.load(Ordering::Relaxed))
}

/// `perhapsReportToMap`: queue a map report when one is due.
#[inline(never)]
pub fn tick_map_report(now_ms: u32) {
    let config = config();
    let Some(settings) = config.map_report_settings().cloned() else {
        return;
    };
    if !config.map_reporting_enabled || !settings.should_report_location || !linked() {
        return;
    }
    let interval_ms = settings
        .publish_interval_secs
        .max(3600)
        .saturating_mul(1000);
    let last = LAST_MAP_REPORT_MS.load(Ordering::Relaxed);
    if last != 0 && now_ms.wrapping_sub(last) < interval_ms {
        return;
    }
    let Some(position) = state::last_position() else {
        return;
    };
    let (lat, lon) = (position.latitude_i(), position.longitude_i());
    let (Some(&lat), Some(&lon)) = (lat, lon) else {
        return;
    };
    if lat == 0 && lon == 0 {
        return;
    }
    let precision = match settings.position_precision {
        12..=15 => settings.position_precision,
        _ => 14,
    };
    let blur = |value: i32| {
        let mask = 0xffff_ffffu32 << (32 - precision);
        ((value as u32 & mask).wrapping_add(1 << (31 - precision))) as i32
    };
    let user = state::our_user();
    let lora = state::config().lora().cloned().unwrap_or_default();
    let mut report = MapReport::default();
    for character in user.long_name.chars().take(24) {
        let _ = report.long_name.push(character);
    }
    report.short_name = String::try_from(user.short_name.as_str()).unwrap_or_default();
    report.role = user.role;
    report.hw_model = user.hw_model;
    for character in crate::FIRMWARE_VERSION.chars().take(17) {
        let _ = report.firmware_version.push(character);
    }
    report.region = lora.region;
    report.modem_preset = lora.modem_preset;
    report.latitude_i = blur(lat);
    report.longitude_i = blur(lon);
    report.altitude = position.altitude().copied().unwrap_or(0);
    report.position_precision = precision;
    report.num_online_local_nodes = state::node_counts().0;
    report.has_opted_report_location = true;

    let mut data = Data {
        portnum: PortNum::MapReportApp,
        ..Data::default()
    };
    if report
        .encode_buf(&mut PbEncoder::new(oximesh_proto::BufWriter::new(
            &mut data.payload,
        )))
        .is_err()
    {
        return;
    }
    let packet = MeshPacket {
        r#from: state::our_num(),
        r#to: u32::MAX,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    let mut topic = String::new();
    let _ = write!(topic, "{}/2/map/", root());
    if let Some(publish) = envelope(topic, packet, state::channel_name().as_str()) {
        queue(publish);
        LAST_MAP_REPORT_MS.store(now_ms.max(1), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mqtt(address: &str, tls: bool, proxy: bool) -> MQTTConfig {
        MQTTConfig {
            enabled: true,
            address: String::try_from(address).unwrap(),
            tls_enabled: tls,
            proxy_to_client_enabled: proxy,
            ..Default::default()
        }
    }

    #[test]
    fn configs_are_refused_as_cpp_is_valid_config() {
        // Through the phone (proxy) nothing about the network matters.
        assert_eq!(validate(&mqtt("", true, true)), Ok(()));
        // Direct: needs a network; TLS is never accepted (no TLS here).
        let direct_tls = validate(&mqtt("broker.lan", true, false));
        let direct_plain = validate(&mqtt("broker.lan", false, false));
        if cfg!(feature = "wifi") {
            assert!(direct_tls.unwrap_err().contains("tls_enabled unsupported"));
            assert_eq!(direct_plain, Ok(()));
        } else {
            assert!(direct_plain
                .unwrap_err()
                .contains("proxy_to_client_enabled"));
        }
        // The default server only on its own ports.
        assert!(validate(&mqtt("mqtt.meshtastic.org:1999", false, true))
            .unwrap_err()
            .contains("default server"));
        assert_eq!(
            validate(&mqtt("mqtt.meshtastic.org:8883", false, true)),
            Ok(())
        );
        assert_eq!(validate(&mqtt("broker.lan:1999", false, true)), Ok(()));
    }

    #[test]
    fn host_port_and_private_ranges_follow_cpp() {
        assert_eq!(split_host_port("pixie", 1883), ("pixie", 1883));
        assert_eq!(split_host_port("pixie:1884", 1883), ("pixie", 1884));
        assert_eq!(split_host_port("pixie:x", 1883), ("pixie", 1883));
        assert_eq!(split_host_port(":1884", 1883), (":1884", 1883));
        assert!(is_private([192, 168, 1, 217]));
        assert!(is_private([100, 74, 107, 65]));
        assert!(is_private([172, 20, 0, 1]));
        assert!(!is_private([172, 32, 0, 1]));
        assert!(!is_private([127, 0, 0, 2]));
        assert!(!is_private([8, 8, 8, 8]));
        assert_eq!(node_id(0x1b2c_3de4).as_str(), "!1b2c3de4");
    }

    #[test]
    fn disabled_channels_take_no_downlink() {
        use oximesh_proto::meshtastic::{Channel, ChannelSettings, Channel_};
        let settings = ChannelSettings {
            downlink_enabled: true,
            ..Default::default()
        };
        let mut channel = Channel::default();
        channel.set_settings(settings);
        channel.role = Channel_::Role::Secondary;
        assert!(downlink_on(&channel));
        channel.role = Channel_::Role::Disabled;
        assert!(!downlink_on(&channel));
    }

    #[test]
    fn own_pki_ids_are_remembered_for_the_uplink() {
        note_own_pki(0x5EED_0001);
        assert!(own_pki(0x5EED_0001));
        for id in 0..8 {
            note_own_pki(0x5EED_1000 + id);
        }
        assert!(!own_pki(0x5EED_0001), "the oldest makes room");
        assert!(own_pki(0x5EED_1007));
    }
}
