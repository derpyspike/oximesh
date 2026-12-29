// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Store & Forward (C++ `StoreForwardModule`): a server keeps the texts it
//! hears and sends them again to a node that was away and asks for them.
//!
//! The server is a node with `is_server` or a router role, and PSRAM for the
//! texts. A request is `CLIENT_HISTORY` or the text "SF"; it is refused on
//! the default channel. The answers go out one every five seconds while the
//! channel is quiet. Each client gets a text once.
//!
//! Our own phone gets the texts it missed from the text backlog, not here.

use core::cell::RefCell;

use critical_section::Mutex;
use embassy_time::{Duration, Timer};
use heapless::Vec;
use micropb::{MessageDecode, MessageEncode, PbEncoder};
use oximesh_mesh::PacketHeader;
use oximesh_proto::meshtastic::{
    Config_::DeviceConfig_::Role,
    Data, MeshPacket, MeshPacket_,
    ModuleConfig_::StoreForwardConfig,
    PortNum, StoreAndForward,
    StoreAndForward_::{Heartbeat, History, RequestResponse, Statistics, Variant},
};

use crate::state::{self, RadioCommand, RADIO_COMMANDS};

const BROADCAST: u32 = u32::MAX;
/// Texts kept unless `records` says otherwise.
const DEFAULT_RECORDS: u32 = 1000;
const MAX_RECORDS: u32 = 2000;
/// C++ `historyReturnMax`, `historyReturnWindow` (minutes),
/// `packetTimeMax` and `heartbeatInterval`.
const DEFAULT_RETURN_MAX: u32 = 25;
const DEFAULT_WINDOW_MIN: u32 = 240;
const SEND_EVERY: Duration = Duration::from_secs(5);
const HEARTBEAT_SECS: u32 = 900;
/// Clients whose place in the history is remembered.
const CLIENTS: usize = 64;

/// A text heard.
#[derive(Clone, Copy)]
struct Record {
    from: u32,
    to: u32,
    id: u32,
    reply_id: u32,
    emoji: u32,
    /// Seconds since boot.
    heard_at: u32,
    channel: u8,
    hop_start: u8,
    hop_limit: u8,
    len: u8,
    payload: [u8; 233],
}

/// The history going out to one client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sending {
    to: u32,
    /// Texts heard before this are too old.
    since: u32,
    left: u32,
}

struct Server {
    /// A ring: text number `n` is at `n % len`.
    records: &'static mut [Record],
    /// Texts heard since boot, the number of the next one.
    count: u32,
    /// Each client and the number of the next text to look at for it.
    clients: Vec<(u32, u32), CLIENTS>,
    sending: Option<Sending>,
    heartbeat_at: u32,
    requests: u32,
    history_requests: u32,
}

static SERVER: Mutex<RefCell<Option<Server>>> = Mutex::new(RefCell::new(None));

fn with<R>(f: impl FnOnce(&mut Server) -> R) -> Option<R> {
    critical_section::with(|cs| SERVER.borrow(cs).borrow_mut().as_mut().map(f))
}

fn is_server(config: &StoreForwardConfig, role: Role) -> bool {
    config.is_server || matches!(role, Role::Router | Role::RouterLate)
}

fn or_default(value: u32, default: u32) -> u32 {
    if value == 0 {
        default
    } else {
        value
    }
}

/// Seconds since boot.
fn now_secs() -> u32 {
    state::now_ms() / 1000
}

/// A decoded packet from the mesh, whoever it is for. True when it was a
/// request to us that gets an answer.
pub fn on_packet(header: &PacketHeader, data: &Data, channel: usize) -> bool {
    let to_us = header.to.as_u32() == state::our_num();
    let text = data.portnum == PortNum::TextMessageApp;
    let ours = data.portnum == PortNum::StoreForwardApp && (to_us || header.to.is_broadcast());
    if !text && !ours {
        return false;
    }
    let Some(config) = state::store_forward_config() else {
        return false;
    };
    let from = header.from.as_u32();
    if text {
        // The old way to ask, "SF" and a zero.
        if to_us && data.payload.starts_with(b"SF\0") {
            return with(|_| ()).is_some() && history(&config, from, channel, 0);
        }
        with(|server| server.store(header, data, channel, now_secs()));
        return false;
    }
    let mut message = StoreAndForward::default();
    if message.decode_from_bytes(&data.payload).is_err() {
        return false;
    }
    if with(|server| server.requests += 1).is_none() {
        // A client only answers a ping.
        let ping = message.rr == RequestResponse::RouterPing;
        return ping && send(from, &plain(RequestResponse::ClientPong));
    }
    match message.rr {
        RequestResponse::ClientError | RequestResponse::ClientAbort => {
            with(|server| server.sending.take_if(|sending| sending.to == from));
            false
        }
        RequestResponse::ClientHistory => {
            with(|server| server.history_requests += 1);
            let minutes = match message.variant {
                Some(Variant::History(asked)) => asked.window,
                _ => 0,
            };
            history(&config, from, channel, minutes)
        }
        RequestResponse::ClientPing => send(from, &plain(RequestResponse::RouterPong)),
        RequestResponse::ClientStats => {
            let answer = with(|server| server.stats(&config, now_secs()));
            answer.is_some_and(|answer| send(from, &answer))
        }
        _ => false,
    }
}

/// Starts sending the last `minutes` (0: the configured window) to `to`.
fn history(config: &StoreForwardConfig, to: u32, channel: usize, minutes: u32) -> bool {
    let busy = with(|server| server.sending.is_some()) == Some(true);
    if busy || state::is_default_channel(channel) {
        return send_text(
            to,
            if busy {
                "S&F - Busy. Try again shortly."
            } else {
                "S&F not permitted on the public channel."
            },
        );
    }
    let window = or_default(config.history_return_window, DEFAULT_WINDOW_MIN);
    let secs = or_default(minutes, window).saturating_mul(60);
    let max = or_default(config.history_return_max, DEFAULT_RETURN_MAX);
    with(|server| server.start(to, secs, max, now_secs())).is_some_and(|answer| send(to, &answer))
}

/// Keeps the history going out and the heartbeat.
#[embassy_executor::task]
pub async fn task() {
    loop {
        Timer::after(SEND_EVERY).await;
        let Some(config) = state::store_forward_config() else {
            continue;
        };
        if with(|_| ()).is_none() && !start_server(&config) {
            continue;
        }
        if !crate::airtime::channel_util_allows(true) {
            continue;
        }
        if let Some(packet) = with(Server::next_packet).flatten() {
            let _ = RADIO_COMMANDS.try_send(RadioCommand::SendInjected(packet));
            continue;
        }
        let now = now_secs();
        if config.heartbeat && with(|server| server.heartbeat_due(now)) == Some(true) {
            let mut message = plain(RequestResponse::RouterHeartbeat);
            message.variant = Some(Variant::Heartbeat(Heartbeat {
                period: HEARTBEAT_SECS,
                secondary: 0,
            }));
            if let Some(data) = encode(&message) {
                let _ = RADIO_COMMANDS.try_send(RadioCommand::SendBroadcast(data));
            }
        }
    }
}

/// Takes the room for the texts, once, if this node is a server.
fn start_server(config: &StoreForwardConfig) -> bool {
    if !is_server(config, crate::routing::role()) {
        return false;
    }
    let records = or_default(config.records, DEFAULT_RECORDS).min(MAX_RECORDS);
    // SAFETY: an all-zero `Record` is valid.
    let Some(records) = (unsafe { state::psram_zeroed::<Record>(records as usize) }) else {
        return false;
    };
    state::log(format_args!("s&f: server, room for {}", records.len()));
    critical_section::with(|cs| {
        *SERVER.borrow(cs).borrow_mut() = Some(Server::new(records));
    });
    true
}

impl Server {
    fn new(records: &'static mut [Record]) -> Self {
        Self {
            records,
            count: 0,
            clients: Vec::new(),
            sending: None,
            heartbeat_at: 0,
            requests: 0,
            history_requests: 0,
        }
    }

    fn store(&mut self, header: &PacketHeader, data: &Data, channel: usize, now: u32) {
        let index = self.count as usize % self.records.len();
        let record = &mut self.records[index];
        let len = data.payload.len().min(record.payload.len());
        record.payload[..len].copy_from_slice(&data.payload[..len]);
        record.len = len as u8;
        record.from = header.from.as_u32();
        record.to = header.to.as_u32();
        record.id = header.id.as_u32();
        record.reply_id = data.reply_id;
        record.emoji = data.emoji;
        record.heard_at = now;
        record.channel = channel as u8;
        record.hop_start = header.hop_start.as_u8();
        record.hop_limit = header.hop_limit.as_u8();
        self.count += 1;
    }

    /// The number of the oldest text still kept.
    fn oldest(&self) -> u32 {
        self.count.saturating_sub(self.records.len() as u32)
    }

    /// The next text for `client`, from its place in the history on.
    fn next_for(&self, client: u32, place: u32, since: u32) -> Option<u32> {
        (place.max(self.oldest())..self.count).find(|&number| {
            let record = &self.records[number as usize % self.records.len()];
            record.heard_at >= since
                && record.from != client
                && (record.to == BROADCAST || record.to == client)
        })
    }

    fn place_of(&mut self, client: u32) -> &mut u32 {
        let index = match self.clients.iter().position(|&(num, _)| num == client) {
            Some(index) => index,
            None => {
                if self.clients.is_full() {
                    self.clients.remove(0);
                }
                let _ = self.clients.push((client, 0));
                self.clients.len() - 1
            }
        };
        &mut self.clients[index].1
    }

    /// Prepares the history for `to`; the answer says how much there is.
    fn start(&mut self, to: u32, secs: u32, max: u32, now: u32) -> StoreAndForward {
        let since = now.saturating_sub(secs);
        let place = *self.place_of(to);
        let mut messages = 0;
        let mut from = place;
        while let Some(number) = self.next_for(to, from, since).filter(|_| messages < max) {
            messages += 1;
            from = number + 1;
        }
        if messages > 0 {
            self.sending = Some(Sending {
                to,
                since,
                left: messages,
            });
        }
        let mut answer = plain(RequestResponse::RouterHistory);
        answer.variant = Some(Variant::History(History {
            history_messages: messages,
            window: secs.saturating_mul(1000),
            last_request: place,
        }));
        answer
    }

    /// The next packet of the history going out.
    fn next_packet(&mut self) -> Option<MeshPacket> {
        let sending = self.sending.as_mut()?;
        // C++ stays busy for good once it has sent `history_return_max`.
        sending.left -= 1;
        let Sending { to, since, left } = *sending;
        if left == 0 {
            self.sending = None;
        }
        let place = *self.place_of(to);
        let Some(number) = self.next_for(to, place, since) else {
            self.sending = None;
            return None;
        };
        *self.place_of(to) = number + 1;
        replay(&self.records[number as usize % self.records.len()], to)
    }

    fn heartbeat_due(&mut self, now: u32) -> bool {
        let due = now.wrapping_sub(self.heartbeat_at) >= HEARTBEAT_SECS;
        if due {
            self.heartbeat_at = now;
        }
        due
    }

    fn stats(&self, config: &StoreForwardConfig, now: u32) -> StoreAndForward {
        if self.sending.is_some() {
            return plain(RequestResponse::RouterBusy);
        }
        let room = self.records.len() as u32;
        let mut answer = plain(RequestResponse::RouterStats);
        answer.variant = Some(Variant::Stats(Statistics {
            messages_total: self.count,
            messages_saved: self.count.min(room),
            messages_max: room,
            up_time: now,
            requests: self.requests,
            requests_history: self.history_requests,
            heartbeat: config.heartbeat,
            return_max: or_default(config.history_return_max, DEFAULT_RETURN_MAX),
            return_window: or_default(config.history_return_window, DEFAULT_WINDOW_MIN),
        }));
        answer
    }
}

/// The text for `client`, as from its sender (C++ `preparePayload`).
fn replay(record: &Record, client: u32) -> Option<MeshPacket> {
    let mut message = plain(if record.to == BROADCAST {
        RequestResponse::RouterTextBroadcast
    } else {
        RequestResponse::RouterTextDirect
    });
    message.original_id = record.id;
    let text = &record.payload[..usize::from(record.len)];
    message.variant = Some(Variant::Text(Vec::from_slice(text).ok()?));
    let mut data = encode(&message)?;
    data.reply_id = record.reply_id;
    data.emoji = record.emoji;
    Some(MeshPacket {
        from: record.from,
        to: client,
        channel: u32::from(record.channel) as _,
        hop_start: record.hop_start as _,
        hop_limit: record.hop_limit as _,
        payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    })
}

fn plain(rr: RequestResponse) -> StoreAndForward {
    StoreAndForward {
        rr,
        ..StoreAndForward::default()
    }
}

/// `None` when it does not fit in a packet: a text of the full 233 bytes.
fn encode(message: &StoreAndForward) -> Option<Data> {
    let mut data = Data::default();
    data.set_portnum(PortNum::StoreForwardApp);
    message
        .encode(&mut PbEncoder::new(&mut data.payload))
        .ok()?;
    Some(data)
}

fn send(to: u32, message: &StoreAndForward) -> bool {
    encode(message).is_some_and(|data| send_data(to, data))
}

fn send_text(to: u32, text: &str) -> bool {
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    let _ = data.payload.extend_from_slice(text.as_bytes());
    send_data(to, data)
}

fn send_data(to: u32, data: Data) -> bool {
    let packet = MeshPacket {
        to,
        hop_limit: state::hop_limit() as _,
        payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    RADIO_COMMANDS
        .try_send(RadioCommand::SendPacket(packet))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_mesh::{ChannelHash, HopLimit, HopStart, NodeNum, PacketId};

    const ANA: u32 = 0x1111_1111;
    const LUIS: u32 = 0x2222_2222;
    const EVA: u32 = 0x3333_3333;

    fn server(room: usize) -> Server {
        // SAFETY: an all-zero `Record` is valid.
        let empty: Record = unsafe { core::mem::zeroed() };
        Server::new(std::vec![empty; room].leak())
    }

    fn hear(server: &mut Server, from: u32, to: u32, id: u32, text: &str, now: u32) {
        let header = PacketHeader {
            to: NodeNum::from_u32(to),
            from: NodeNum::from_u32(from),
            id: PacketId::from_u32(id),
            hop_limit: HopLimit::new(2).unwrap(),
            hop_start: HopStart::new(3).unwrap(),
            channel: ChannelHash::from_u8(8),
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        };
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.payload.extend_from_slice(text.as_bytes()).unwrap();
        server.store(&header, &data, 1, now);
    }

    fn sent(server: &mut Server) -> std::vec::Vec<u32> {
        core::iter::from_fn(|| server.next_packet())
            .map(|packet| decode(&packet).original_id)
            .collect()
    }

    fn decode(packet: &MeshPacket) -> StoreAndForward {
        let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
            panic!("not decoded");
        };
        let mut message = StoreAndForward::default();
        message.decode_from_bytes(&data.payload).unwrap();
        message
    }

    fn promised(answer: &StoreAndForward) -> u32 {
        match &answer.variant {
            Some(Variant::History(history)) => history.history_messages,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_client_gets_what_it_missed_once() {
        let mut server = server(10);
        hear(&mut server, ANA, BROADCAST, 1, "old", 100);
        hear(&mut server, ANA, BROADCAST, 2, "hola", 5000);
        hear(&mut server, LUIS, BROADCAST, 3, "its own", 5001);
        hear(&mut server, ANA, EVA, 4, "for another", 5002);
        hear(&mut server, ANA, LUIS, 5, "for it", 5003);
        assert_eq!(promised(&server.start(LUIS, 3600, 25, 6000)), 2);
        let first = server.next_packet().unwrap();
        assert_eq!((first.from, first.to), (ANA, LUIS));
        assert_eq!((first.hop_start, first.hop_limit, first.channel), (3, 2, 1));
        let message = decode(&first);
        assert_eq!(message.rr, RequestResponse::RouterTextBroadcast);
        assert_eq!(message.original_id, 2);
        assert!(matches!(&message.variant, Some(Variant::Text(text)) if text == b"hola"));
        let second = decode(&server.next_packet().unwrap());
        assert_eq!(second.rr, RequestResponse::RouterTextDirect);
        assert_eq!(server.sending, None);
        assert_eq!(promised(&server.start(LUIS, 3600, 25, 6001)), 0);
        assert_eq!(server.sending, None);
    }

    #[test]
    fn the_server_is_free_again_after_the_maximum() {
        let mut server = server(10);
        for id in 1..=5 {
            hear(&mut server, ANA, BROADCAST, id, "x", 10);
        }
        assert_eq!(promised(&server.start(LUIS, 3600, 3, 20)), 3);
        assert_eq!(sent(&mut server), [1, 2, 3]);
        assert_eq!(server.sending, None);
        assert_eq!(promised(&server.start(LUIS, 3600, 3, 20)), 2);
        assert_eq!(sent(&mut server), [4, 5]);
    }

    #[test]
    fn a_full_history_drops_the_oldest() {
        let mut server = server(3);
        for id in 1..=5 {
            hear(&mut server, ANA, BROADCAST, id, "x", 10);
        }
        assert_eq!(promised(&server.start(LUIS, 3600, 25, 20)), 3);
        assert_eq!(sent(&mut server), [3, 4, 5]);
        let stats = server.stats(&StoreForwardConfig::default(), 99);
        let Some(Variant::Stats(stats)) = stats.variant else {
            panic!("no stats");
        };
        assert_eq!((stats.messages_total, stats.messages_saved), (5, 3));
        assert_eq!((stats.return_max, stats.return_window), (25, 240));
    }

    #[test]
    fn routers_and_the_switch_make_a_server() {
        let mut config = StoreForwardConfig::default();
        assert!(!is_server(&config, Role::Client));
        assert!(is_server(&config, Role::RouterLate));
        config.is_server = true;
        assert!(is_server(&config, Role::Client));
    }

    #[test]
    fn the_heartbeat_keeps_its_interval() {
        let mut server = server(1);
        assert!(!server.heartbeat_due(899));
        assert!(server.heartbeat_due(900));
        assert!(!server.heartbeat_due(1000));
    }

    #[test]
    fn a_text_too_long_to_wrap_is_skipped() {
        let mut server = server(3);
        let long = "x".repeat(233);
        hear(&mut server, ANA, BROADCAST, 1, &long, 10);
        hear(&mut server, ANA, BROADCAST, 2, "y", 10);
        server.start(LUIS, 3600, 25, 20);
        assert!(server.next_packet().is_none());
        assert_eq!(decode(&server.next_packet().unwrap()).original_id, 2);
    }
}
