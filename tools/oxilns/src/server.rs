// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The network: which nodes there are, what they said, and what they are
//! answered. Knows nothing of sockets, so that tests can play the node.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use oximesh_lorawan::network::{sender, JoinRequest, Keys, Reply, Uplink};
use oximesh_lorawan::{Region, COMMAND_MAX, COMMAND_PORT, JOIN_DELAY_SECS, LAST_PART};
use serde::{Deserialize, Serialize};

use crate::gps::Gps;
use crate::lpp::{self, Readings};

/// The one plan with an access point's rules worked out, `docs/esp915.md`.
pub const REGION: Region = Region::Esp915;
/// The longest message: what a node keeps, and the slowest rate carries.
pub const MESSAGE_MAX: usize = 48;
const QUEUE_MAX: usize = 8;
const COMMANDS_KEPT: usize = 8;
const FRAMES_KEPT: usize = 200;
/// So long a value without a name stays after it stopped.
const UNNAMED_MS: u64 = 3_600_000;
/// SNR above the least a rate needs that ADR leaves, in dB.
const ADR_MARGIN: f64 = 10.0;
/// ADR looks at the best of so many uplinks.
const ADR_UPLINKS: usize = 5;
/// After so many uplinks without an answer a node takes full power.
const NODE_GIVES_UP: u32 = 96;
const FASTEST: u8 = 5;
const LAST_POWER_STEP: u8 = 10;
/// Where a session starts, 13 dBm.
const FIRST_POWER_STEP: u8 = 7;

/// Bytes that are hex in a file.
mod hex {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn text(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub fn bytes(text: &str) -> Option<Vec<u8>> {
        if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
            .collect()
    }

    pub fn serialize<S: Serializer>(bytes: &[u8], to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&text(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        from: D,
    ) -> Result<[u8; N], D::Error> {
        let bytes = bytes(&String::deserialize(from)?);
        bytes
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| D::Error::custom("not the right number of hex digits"))
    }
}
pub use hex::{bytes as from_hex, text as to_hex};

/// A joined node.
#[derive(Serialize, Deserialize)]
struct Session {
    address: u32,
    #[serde(with = "hex")]
    network_key: [u8; 16],
    #[serde(with = "hex")]
    app_key: [u8; 16],
    /// Counter of the last uplink.
    up: Option<u32>,
    /// Counter of the next downlink.
    down: u32,
    /// Uplink counter when we last answered.
    answered: u32,
    /// What ADR believes the node uses.
    rate: u8,
    power_step: u8,
}

/// A message that waits for the next uplink of a node.
#[derive(Clone, Serialize, Deserialize)]
pub struct Message {
    pub port: u8,
    pub bytes: Vec<u8>,
}

/// A command and what the node answered.
#[derive(Clone, Serialize, Deserialize)]
pub struct Command {
    /// The number that brings command and answer together.
    number: u8,
    pub text: String,
    /// When it was given, and when it went out.
    pub time: u64,
    pub sent: Option<u64>,
    /// The parts of the answer that arrived.
    parts: BTreeMap<u8, String>,
    /// The node said that this was all.
    pub done: bool,
}

impl Command {
    /// The answer, with a mark where a part was lost.
    pub fn answer(&self) -> String {
        let mut text = String::new();
        let mut next = 0;
        for (&part, piece) in &self.parts {
            if part != next {
                text += "[...]";
            }
            text += piece;
            next = part + 1;
        }
        text
    }
}

/// One heard uplink, as the history keeps it.
#[derive(Clone, Serialize, Deserialize)]
pub struct Reading {
    /// Milliseconds since 1970.
    pub time: u64,
    pub rssi: f64,
    pub snr: f64,
    pub sf: u8,
    pub values: Readings,
}

/// Who chooses a node's spreading factor.
#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Chooser {
    /// ADR: rate and power, by how well we hear the node.
    #[default]
    Gateway,
    /// The rate it joined with, until nobody answers it.
    Node,
    Fixed(u8),
}

#[derive(Serialize, Deserialize)]
pub struct Node {
    #[serde(with = "hex")]
    pub eui: [u8; 8],
    pub name: String,
    #[serde(with = "hex")]
    app_key: [u8; 16],
    /// ADR never asks for more.
    pub max_dbm: i8,
    #[serde(default)]
    pub chooser: Chooser,
    /// Join nonces this key has seen.
    nonces: BTreeSet<u16>,
    session: Option<Session>,
    pub queue: VecDeque<Message>,
    /// The last commands, the newest first.
    #[serde(default)]
    pub commands: VecDeque<Command>,
    pub uplinks: u64,
    /// Uplinks that never arrived, by the gaps in the counter. A node that
    /// boots skips some, so this is too many then.
    pub missed: u64,
    pub joined: Option<u64>,
    pub last: Option<Reading>,
    /// The last of every reading and its time: not all are in every uplink.
    pub values: BTreeMap<String, (f64, u64)>,
    /// The last uplink that was not CayenneLPP.
    pub raw: Option<String>,
    /// SNR of the uplinks since ADR last changed something.
    #[serde(skip)]
    heard: Vec<f64>,
    /// Rate and power we asked for in the last answer.
    #[serde(skip)]
    proposed: Option<(u8, u8)>,
}

/// What the gateway heard or sent, for the page.
#[derive(Clone, Serialize, Deserialize)]
pub struct FrameLine {
    pub time: u64,
    pub down: bool,
    /// The node's name and its DevEUI; empty for a stranger.
    pub node: String,
    pub eui: String,
    pub what: String,
    pub mhz: f64,
    pub sf: u8,
    pub rssi: Option<f64>,
    pub snr: Option<f64>,
    pub bytes: usize,
}

impl FrameLine {
    /// Milliseconds on the air. Only an uplink has a CRC, of two bytes.
    pub fn airtime_ms(&self) -> f64 {
        airtime_ms(self.bytes + if self.down { 0 } else { 2 }, self.sf)
    }
}

/// What the gateway says about itself.
#[derive(Default, Serialize)]
pub struct Gateway {
    pub last_seen: Option<u64>,
    /// Frames sent, and refused by the forwarder, since the server started.
    pub sent: u32,
    pub refused: u32,
    pub last_problem: Option<(u64, String)>,
    pub heard: u32,
    /// Those of nobody we know.
    pub strangers: u32,
    pub temperature: Option<f64>,
}

/// A frame from the gateway.
pub struct Heard {
    /// The gateway's own clock, in microseconds.
    pub clock: u32,
    pub hz: u32,
    pub sf: u8,
    pub rssi: f64,
    pub snr: f64,
    pub frame: Vec<u8>,
}

/// A frame for the gateway.
#[derive(Debug)]
pub struct Transmit {
    pub clock: u32,
    pub hz: u32,
    pub sf: u8,
    pub frame: Vec<u8>,
}

/// What came of a frame.
#[derive(Default)]
pub struct Outcome {
    pub transmit: Option<Transmit>,
    /// A node's new reading, for the history and MQTT.
    pub reading: Option<([u8; 8], Reading)>,
    /// Something of an answer to a command came.
    pub answered: bool,
    /// The file has to be written.
    pub changed: bool,
}

/// The nodes, as the file has them.
#[derive(Serialize, Deserialize)]
pub struct Book {
    #[serde(with = "hex")]
    join_eui: [u8; 8],
    pub nodes: Vec<Node>,
}

pub struct Server {
    pub book: Book,
    pub gateway: Gateway,
    pub gps: Gps,
    pub frames: VecDeque<FrameLine>,
    /// Those that are not in the file yet.
    pub new_frames: Vec<FrameLine>,
    /// When the gateway may send again: usual channels, strong ones.
    free_at: [u64; 2],
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // Without randomness there are no keys; the kernel always has some.
    getrandom::fill(&mut bytes).expect("no randomness from the kernel");
    bytes
}

/// Milliseconds on the air at 125 kHz and coding rate 4/5, without the CRC
/// a downlink does not have.
fn airtime_ms(bytes: usize, sf: u8) -> f64 {
    let sf32 = i32::from(sf);
    let symbol = f64::from(1u32 << sf) / 125.0;
    let bits = 8 * bytes as i32 - 4 * sf32 + 28;
    let per_block = 4 * (sf32 - if sf > 10 { 2 } else { 0 });
    let blocks = (bits.max(0) + per_block - 1) / per_block;
    symbol * (12.25 + 8.0 + f64::from(blocks) * 5.0)
}

/// The least SNR a spreading factor is heard with.
fn least_snr(sf: u8) -> f64 {
    -7.5 - 2.5 * (f64::from(sf) - 7.0)
}

fn rate(sf: u8) -> u8 {
    12u8.saturating_sub(sf).min(FASTEST)
}

impl Node {
    /// Forgets what still waits.
    pub fn clear_queue(&mut self) {
        self.queue.clear();
        self.commands.retain(|command| command.sent.is_some());
    }

    /// Part of the answer to a command: its number, the part, the text.
    fn read_answer(&mut self, payload: &[u8]) -> bool {
        let Some((&[number, part], text)) = payload.split_first_chunk() else {
            return false;
        };
        let mut commands = self.commands.iter_mut();
        let Some(command) = commands.find(|c| c.number == number && c.sent.is_some()) else {
            return false;
        };
        let text = String::from_utf8_lossy(text).into_owned();
        command.parts.insert(part & !LAST_PART, text);
        command.done = part & LAST_PART != 0;
        true
    }

    fn new(name: String) -> Self {
        Self {
            eui: random(),
            name,
            app_key: random(),
            max_dbm: 14,
            chooser: Chooser::Gateway,
            commands: VecDeque::new(),
            nonces: BTreeSet::new(),
            session: None,
            queue: VecDeque::new(),
            uplinks: 0,
            missed: 0,
            joined: None,
            last: None,
            values: Default::default(),
            raw: None,
            heard: Vec::new(),
            proposed: None,
        }
    }

    pub fn is_joined(&self) -> bool {
        self.session.is_some()
    }

    /// What ADR believes: the most the node sends with, in dBm.
    pub fn power_dbm(&self) -> Option<i8> {
        let session = self.session.as_ref()?;
        Some(27 - 2 * session.power_step as i8)
    }

    pub fn eui_text(&self) -> String {
        to_hex(&self.eui)
    }

    /// The step of 2 dB below 27 dBm that `max_dbm` allows.
    fn least_power_step(&self) -> u8 {
        let down = (27 - i32::from(self.max_dbm)).clamp(0, 20) as u8;
        down.div_ceil(2)
    }

    /// The commands that make a node this one. They carry its key.
    fn commands(&self, join_eui: &[u8; 8]) -> Vec<String> {
        vec![
            "/nexus-local JW REGION ESP915".into(),
            format!(
                "/nexus-local JW OTAA {} {} {}",
                to_hex(join_eui),
                self.eui_text(),
                to_hex(&self.app_key)
            ),
            "/nexus-local JW SOURCE DEV ON".into(),
            "/nexus-local JW INTERVAL DEV 900".into(),
            "/nexus-local JW SOURCE ENV ON".into(),
            "/nexus-local JW INTERVAL ENV 900".into(),
            "/nexus-local JW ON".into(),
        ]
    }

    /// Rate and power the node should have, when it has others. Only ADR
    /// turns the power down.
    fn adapt(&mut self) -> Option<(u8, u8)> {
        let least = self.least_power_step();
        let session = self.session.as_ref()?;
        let (rate, power) = match self.chooser {
            Chooser::Gateway => self.adr(session, least),
            Chooser::Node => (session.rate, least),
            Chooser::Fixed(sf) => (rate(sf), least),
        };
        (rate != session.rate || power != session.power_step).then_some((rate, power))
    }

    /// Faster first and then quieter while there is much to spare; louder
    /// first and then slower when there is little.
    fn adr(&self, session: &Session, least: u8) -> (u8, u8) {
        let (mut rate, mut power) = (session.rate, session.power_step.max(least));
        if self.heard.len() < ADR_UPLINKS {
            return (rate, power);
        }
        let best = self.heard.iter().copied().fold(f64::MIN, f64::max);
        let spare = best - least_snr(12 - rate) - ADR_MARGIN;
        let steps = (spare / 3.0) as i32;
        for _ in 0..steps {
            if rate < FASTEST {
                rate += 1;
            } else if power < LAST_POWER_STEP {
                power += 1;
            }
        }
        for _ in steps..0 {
            if power > least {
                power -= 1;
            } else {
                rate = rate.saturating_sub(1);
            }
        }
        (rate, power)
    }

    /// The node's own MAC commands; our answers to them.
    fn read_commands(
        &mut self,
        mut bytes: &[u8],
        proposed: Option<(u8, u8)>,
        margin: u8,
    ) -> Vec<u8> {
        let mut answers = Vec::new();
        while let Some((&command, rest)) = bytes.split_first() {
            let len = match command {
                0x02 | 0x04 | 0x08 | 0x09 | 0x0D => 0,
                0x03 | 0x05 | 0x07 | 0x0A => 1,
                0x06 => 2,
                _ => break,
            };
            let Some((arguments, next)) = rest.split_at_checked(len) else {
                break;
            };
            bytes = next;
            match (command, arguments, proposed) {
                // How well do you hear me? One gateway.
                (0x02, ..) => answers.extend([0x02, margin, 1]),
                (0x03, [7], Some((rate, power))) => {
                    if let Some(session) = &mut self.session {
                        session.rate = rate;
                        session.power_step = power;
                    }
                    self.heard.clear();
                }
                _ => {}
            }
        }
        answers
    }
}

impl Server {
    pub fn new(book: Option<Book>) -> Self {
        Self {
            book: book.unwrap_or_else(|| Book {
                join_eui: random(),
                nodes: Vec::new(),
            }),
            gateway: Gateway::default(),
            gps: Gps::default(),
            frames: VecDeque::new(),
            new_frames: Vec::new(),
            free_at: [0; 2],
        }
    }

    pub fn node(&mut self, eui: &str) -> Option<&mut Node> {
        let nodes = &mut self.book.nodes;
        nodes.iter_mut().find(|node| node.eui_text() == eui)
    }

    /// Adds a node; the commands to type on it.
    pub fn add(&mut self, name: String) -> (String, Vec<String>) {
        let node = Node::new(name);
        let commands = node.commands(&self.book.join_eui);
        let eui = node.eui_text();
        self.book.nodes.push(node);
        (eui, commands)
    }

    /// Another key for a node, which has to join again with it.
    pub fn new_key(&mut self, eui: &str) -> Option<Vec<String>> {
        let join_eui = self.book.join_eui;
        let node = self.node(eui)?;
        node.app_key = random();
        node.nonces.clear();
        node.session = None;
        Some(node.commands(&join_eui))
    }

    /// Keeps a message for the next uplink of a node.
    pub fn send(&mut self, eui: &str, message: Message) -> Result<(), &'static str> {
        let node = self.node(eui).ok_or("there is no such node")?;
        if message.bytes.is_empty() || message.bytes.len() > MESSAGE_MAX {
            return Err("a message has 1 to 48 bytes");
        }
        if !(1..=223).contains(&message.port) {
            return Err("the port is 1 to 223");
        }
        if message.port == COMMAND_PORT {
            return Err("port 11 is for commands");
        }
        if node.queue.len() >= QUEUE_MAX {
            return Err("8 messages are waiting already");
        }
        node.queue.push_back(message);
        Ok(())
    }

    /// Keeps a Nexus command for the next uplink of a node.
    pub fn command(&mut self, now: u64, eui: &str, text: &str) -> Result<(), &'static str> {
        let node = self.node(eui).ok_or("there is no such node")?;
        let text = text.trim();
        if text.is_empty() || text.len() > COMMAND_MAX || text.chars().any(char::is_control) {
            return Err("a command has 1 to 48 bytes, on one line");
        }
        if node.queue.len() >= QUEUE_MAX {
            return Err("8 messages are waiting already");
        }
        let number = node
            .commands
            .front()
            .map_or(0, |last| last.number.wrapping_add(1));
        let bytes = [&[number], text.as_bytes()].concat();
        node.queue.push_back(Message {
            port: COMMAND_PORT,
            bytes,
        });
        node.commands.push_front(Command {
            number,
            text: text.to_owned(),
            time: now,
            sent: None,
            parts: BTreeMap::new(),
            done: false,
        });
        node.commands.truncate(COMMANDS_KEPT);
        Ok(())
    }

    fn note(&mut self, line: FrameLine) {
        self.new_frames.push(line.clone());
        self.remember(line);
    }

    /// For the page only: a new frame, or one of before the start.
    pub fn remember(&mut self, line: FrameLine) {
        if self.frames.len() == FRAMES_KEPT {
            self.frames.pop_back();
        }
        self.frames.push_front(line);
    }

    pub fn problem(&mut self, now: u64, text: String) {
        self.gateway.refused += 1;
        self.gateway.last_problem = Some((now, text));
    }

    /// Takes `bytes` of airtime at `hz`, if the rules leave any: 10 % on the
    /// strong channels, 1 % on the others.
    fn take_air(&mut self, now: u64, hz: u32, sf: u8, bytes: usize) -> bool {
        let strong = REGION.is_strong(hz);
        let free_at = &mut self.free_at[usize::from(strong)];
        if !REGION.contains(hz) || now < *free_at {
            return false;
        }
        let one_in = if strong { 10.0 } else { 100.0 };
        // From the start of a frame, which is up to 6 s after this.
        *free_at = now + 6_000 + (airtime_ms(bytes, sf) * one_in) as u64;
        true
    }

    /// One of the two windows of an uplink. The second one opens a second
    /// later, on its own channel and at the slowest rate.
    fn window(
        &mut self,
        now: u64,
        heard: &Heard,
        delay: u8,
        bytes: usize,
    ) -> Option<(u32, u32, u8)> {
        let (rx2_hz, rx2_rate) = REGION.rx2();
        [
            (heard.hz, heard.sf, delay),
            (rx2_hz, 12 - rx2_rate, delay + 1),
        ]
        .into_iter()
        .find(|&(hz, sf, _)| self.take_air(now, hz, sf, bytes))
        .map(|(hz, sf, delay)| {
            let clock = heard.clock.wrapping_add(u32::from(delay) * 1_000_000);
            (clock, hz, sf)
        })
    }

    pub fn heard(&mut self, now: u64, heard: &Heard) -> Outcome {
        self.gateway.heard = self.gateway.heard.wrapping_add(1);
        let (node, what, outcome) = if let Some(request) = JoinRequest::read(&heard.frame) {
            self.join(now, heard, request)
        } else if let Some(address) = sender(&heard.frame) {
            self.data(now, heard, address)
        } else {
            (None, "not LoRaWAN".into(), Outcome::default())
        };
        let (node, eui) = match node.map(|index| &self.book.nodes[index]) {
            Some(node) => (node.name.clone(), node.eui_text()),
            None => {
                self.gateway.strangers = self.gateway.strangers.wrapping_add(1);
                Default::default()
            }
        };
        let line = FrameLine {
            time: now,
            down: false,
            node,
            eui,
            what,
            mhz: f64::from(heard.hz) / 1e6,
            sf: heard.sf,
            rssi: Some(heard.rssi),
            snr: Some(heard.snr),
            bytes: heard.frame.len(),
        };
        self.note(line.clone());
        if let Some(transmit) = &outcome.transmit {
            self.gateway.sent = self.gateway.sent.wrapping_add(1);
            self.note(FrameLine {
                down: true,
                what: if transmit.frame[0] == 0x20 {
                    "join accepted".into()
                } else {
                    "answer".into()
                },
                mhz: f64::from(transmit.hz) / 1e6,
                sf: transmit.sf,
                rssi: None,
                snr: None,
                bytes: transmit.frame.len(),
                ..line
            });
        }
        outcome
    }

    fn join(
        &mut self,
        now: u64,
        heard: &Heard,
        request: JoinRequest,
    ) -> (Option<usize>, String, Outcome) {
        let stranger = |what: &str| (None, what.to_owned(), Outcome::default());
        if request.join_eui != self.book.join_eui {
            return stranger("join, other network");
        }
        let nodes = &self.book.nodes;
        let Some(index) = nodes.iter().position(|node| node.eui == request.dev_eui) else {
            return stranger("join, unknown node");
        };
        let node = &nodes[index];
        if !JoinRequest::is_signed(&heard.frame, &node.app_key) {
            return stranger("join, wrong key");
        }
        if node.nonces.contains(&request.nonce) {
            return (
                Some(index),
                "join, nonce used before".into(),
                Outcome::default(),
            );
        }
        let Some((clock, hz, sf)) = self.window(now, heard, JOIN_DELAY_SECS, 17) else {
            let what = "join, but no airtime left to answer";
            return (Some(index), what.into(), Outcome::default());
        };
        // Network 0: the upper seven bits are 0.
        let address = loop {
            let address = u32::from_le_bytes(random()) & 0x01FF_FFFF;
            let taken = |node: &Node| node.session.as_ref().is_some_and(|s| s.address == address);
            if !self.book.nodes.iter().any(taken) {
                break address;
            }
        };
        let node = &mut self.book.nodes[index];
        let (frame, keys) = request.accept(&node.app_key, random(), address);
        node.nonces.insert(request.nonce);
        node.joined = Some(now);
        node.heard.clear();
        node.session = Some(Session {
            address,
            network_key: keys.network,
            app_key: keys.app,
            up: None,
            down: 0,
            answered: 0,
            rate: rate(heard.sf),
            power_step: FIRST_POWER_STEP,
        });
        let outcome = Outcome {
            transmit: Some(Transmit {
                clock,
                hz,
                sf,
                frame: frame.to_vec(),
            }),
            changed: true,
            ..Outcome::default()
        };
        (Some(index), "join".into(), outcome)
    }

    fn data(&mut self, now: u64, heard: &Heard, address: u32) -> (Option<usize>, String, Outcome) {
        let mut refused = (None, "data, unknown node".to_owned(), Outcome::default());
        for index in 0..self.book.nodes.len() {
            let node = &self.book.nodes[index];
            let Some(session) = node.session.as_ref().filter(|s| s.address == address) else {
                continue;
            };
            let keys = Keys {
                address,
                network: session.network_key,
                app: session.app_key,
            };
            if let Some(uplink) = keys.uplink(session.up, &heard.frame) {
                return self.uplink(now, heard, index, &keys, &uplink);
            }
            // Heard twice, or the wrong key: nobody can tell from here. The
            // address is no proof of who it was.
            refused = (
                None,
                format!("data with {}'s address, old or not signed", node.name),
                Outcome::default(),
            );
        }
        refused
    }

    fn uplink(
        &mut self,
        now: u64,
        heard: &Heard,
        index: usize,
        keys: &Keys,
        uplink: &Uplink,
    ) -> (Option<usize>, String, Outcome) {
        let node = &mut self.book.nodes[index];
        let Some(session) = &mut node.session else {
            unreachable!("the caller found the session");
        };
        let gap = session
            .up
            .map_or(uplink.counter, |up| uplink.counter - up - 1);
        session.up = Some(uplink.counter);
        let unanswered = uplink.counter.saturating_sub(session.answered);
        node.missed += u64::from(gap);
        node.uplinks += 1;
        node.heard.push(heard.snr);
        if node.heard.len() > 20 {
            node.heard.remove(0);
        }
        let margin = (heard.snr - least_snr(heard.sf)).clamp(0.0, 254.0) as u8;
        let proposed = node.proposed.take();
        let mut commands = node.read_commands(&uplink.commands, proposed, margin);
        let Some(session) = &mut node.session else {
            unreachable!("reading commands keeps the session");
        };
        if session.rate != rate(heard.sf) || unanswered >= NODE_GIVES_UP {
            // It chose for itself, and it takes full power first.
            session.rate = rate(heard.sf);
            if unanswered >= NODE_GIVES_UP {
                session.power_step = 0;
            }
        }
        let wanted = uplink.adr.then(|| node.adapt()).flatten();
        if let Some((rate, power)) = wanted {
            let channels = (1u16 << REGION.channels().len()) - 1;
            let [low, high] = channels.to_le_bytes();
            commands.extend([0x03, rate << 4 | power, low, high, 0x01]);
        }

        let answered = uplink.port == Some(COMMAND_PORT) && node.read_answer(&uplink.payload);
        let values = if answered {
            Readings::new()
        } else {
            lpp::read(&uplink.payload).unwrap_or_default()
        };
        if values.contains_key("bank_state") {
            // An idle power bank only sends its battery: the ports and the
            // rest are over, not old.
            node.values
                .retain(|name, _| !lpp::POWER_BANK.iter().any(|entry| entry.2 == name));
        }
        node.values.retain(|name, (_, time)| {
            !lpp::is_unnamed(name) || now.saturating_sub(*time) < UNNAMED_MS
        });
        for (name, &value) in &values {
            node.values.insert(name.clone(), (value, now));
        }
        let mut what = match uplink.port {
            _ if answered => "answer to a command".to_owned(),
            Some(port) => format!("data on port {port}"),
            None => "no data".to_owned(),
        };
        if values.is_empty() && !uplink.payload.is_empty() && !answered {
            node.raw = Some(to_hex(&uplink.payload));
            what += ", unknown format";
        }
        let reading = Reading {
            time: now,
            rssi: heard.rssi,
            snr: heard.snr,
            sf: heard.sf,
            values,
        };
        node.last = Some(reading.clone());

        let message = node.queue.front().cloned();
        let needed =
            uplink.confirmed || uplink.adr_ack_req || !commands.is_empty() || message.is_some();
        let mut transmit = None;
        if needed {
            commands.truncate(15);
            let reply = Reply {
                ack: uplink.confirmed,
                commands: &commands,
                message: message.as_ref().map(|m| (m.port, &m.bytes[..])),
            };
            let counter = self.book.nodes[index]
                .session
                .as_ref()
                .map_or(0, |s| s.down);
            if let Some(frame) = keys.downlink(counter, reply) {
                if let Some((clock, hz, sf)) = self.window(now, heard, 1, frame.len()) {
                    let node = &mut self.book.nodes[index];
                    if let Some(session) = &mut node.session {
                        session.down += 1;
                        session.answered = uplink.counter;
                    }
                    node.proposed = wanted;
                    if wanted.is_some() {
                        // Whatever comes of it, look at new uplinks first.
                        node.heard.clear();
                    }
                    if let Some(message) = node.queue.pop_front() {
                        let command = node.commands.iter_mut().find(|command| {
                            message.port == COMMAND_PORT
                                && message.bytes.first() == Some(&command.number)
                        });
                        if let Some(command) = command {
                            command.sent = Some(now);
                        }
                    }
                    transmit = Some(Transmit {
                        clock,
                        hz,
                        sf,
                        frame: frame.to_vec(),
                    });
                } else {
                    what += ", no airtime left to answer";
                }
            }
        }
        let eui = self.book.nodes[index].eui;
        let outcome = Outcome {
            transmit,
            reading: Some((eui, reading)),
            answered,
            changed: true,
        };
        (Some(index), what, outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traffic::Traffic;
    use oximesh_lorawan::{join_accept, join_request, Credentials, Session as Device};

    const SEC: u64 = 1000;

    fn hear(server: &mut Server, now: u64, hz: u32, sf: u8, frame: &[u8]) -> Outcome {
        hear_at(server, now, hz, sf, 10.0, frame)
    }

    fn hear_at(server: &mut Server, now: u64, hz: u32, sf: u8, snr: f64, frame: &[u8]) -> Outcome {
        server.heard(
            now,
            &Heard {
                clock: 4_294_000_000,
                hz,
                sf,
                rssi: -40.0,
                snr,
                frame: frame.to_vec(),
            },
        )
    }

    fn credentials(server: &Server) -> Credentials {
        let node = &server.book.nodes[0];
        Credentials {
            join_eui: server.book.join_eui,
            dev_eui: node.eui,
            app_key: node.app_key,
        }
    }

    fn join(server: &mut Server, now: u64, nonce: u16) -> Option<Device> {
        let credentials = credentials(server);
        let request = join_request(&credentials, nonce);
        let answer = hear(server, now, 916_600_000, 7, &request).transmit?;
        Some(join_accept(&credentials, REGION, nonce, &answer.frame)?.0)
    }

    fn with_node() -> (Server, Device, String) {
        let mut server = Server::new(None);
        let (eui, commands) = server.add("Test".into());
        assert!(commands[1].contains(&eui));
        // Without -local an app would send the key to the mesh.
        assert!(commands.iter().all(|c| c.starts_with("/nexus-local JW ")));
        let device = join(&mut server, 0, 1).unwrap();
        (server, device, eui)
    }

    #[test]
    fn a_nonce_works_once_and_only_with_the_key() {
        let (mut server, _, eui) = with_node();
        assert!(join(&mut server, 1000 * SEC, 1).is_none());
        assert!(join(&mut server, 1000 * SEC, 2).is_some());
        let old = credentials(&server);
        server.new_key(&eui).unwrap();
        let outcome = hear(
            &mut server,
            2000 * SEC,
            916_600_000,
            7,
            &join_request(&old, 3),
        );
        assert!(outcome.transmit.is_none() && !outcome.changed);
        assert!(join(&mut server, 2000 * SEC, 1).is_some());
    }

    #[test]
    fn readings_and_messages_get_through() {
        let (mut server, mut device, eui) = with_node();
        let message = Message {
            port: 10,
            bytes: b"hi".to_vec(),
        };
        server.send(&eui, message).unwrap();
        let frame = device.uplink(2, &[2, 0x66, 87], false, false);
        let outcome = hear(&mut server, 1000 * SEC, 917_400_000, 9, &frame);
        assert_eq!(outcome.reading.unwrap().1.values["battery"], 87.0);
        let sent = outcome.transmit.unwrap();
        // One second later by the gateway's clock, which starts over.
        assert_eq!((sent.clock, sent.hz, sent.sf), (32_704, 917_400_000, 9));
        let down = device.downlink(&sent.frame, 5).unwrap();
        assert_eq!(&down.payload[..], b"hi");
        // Heard twice counts once, and nothing is left to say.
        assert!(!hear(&mut server, 1001 * SEC, 917_400_000, 9, &frame).changed);
        let frame = device.uplink(2, &[2, 0x66, 86], false, false);
        let outcome = hear(&mut server, 2000 * SEC, 917_400_000, 9, &frame);
        assert!(outcome.transmit.is_none());
        assert_eq!(server.node(&eui).unwrap().uplinks, 2);
    }

    #[test]
    fn a_command_goes_down_and_its_answer_comes_back() {
        let (mut server, mut device, eui) = with_node();
        let sneaky = Message {
            port: COMMAND_PORT,
            bytes: b"\x00REBOOT".to_vec(),
        };
        assert!(server.send(&eui, sneaky).is_err());
        assert!(server.command(0, &eui, &"x".repeat(49)).is_err());
        server.command(0, &eui, "NODES").unwrap();
        server.command(0, &eui, " UPTIME ").unwrap();
        let mut turn = |server: &mut Server, at: u64, port: u8, bytes: &[u8]| {
            let frame = device.uplink(port, bytes, false, false);
            let sent = hear(server, at * 1000 * SEC, 916_600_000, 7, &frame).transmit;
            sent.map(|sent| device.downlink(&sent.frame, 5).unwrap())
        };
        turn(&mut server, 1, 2, &[2, 0x66, 87]).unwrap();
        let down = turn(&mut server, 2, 2, &[2, 0x66, 87]).unwrap();
        assert_eq!(
            (down.port, &down.payload[..]),
            (Some(11), &b"\x01UPTIME"[..])
        );
        // The middle part is lost. These bytes would be a battery, too.
        turn(&mut server, 3, 11, b"\x01\x00up ");
        turn(&mut server, 4, 11, b"\x01\x823 s");
        turn(&mut server, 5, 11, &[0, 0x80, 2, 0x66, 1]);
        let node = server.node(&eui).unwrap();
        assert_eq!(node.commands[0].answer(), "up [...]3 s");
        assert!(node.commands[0].done);
        assert_eq!(node.commands[1].answer(), "\u{2}f\u{1}");
        assert_eq!(node.values["battery"].0, 87.0);
        assert!(node.raw.is_none());
        // What never went out can be taken back.
        server.command(0, &eui, "REBOOT").unwrap();
        let node = server.node(&eui).unwrap();
        node.clear_queue();
        assert_eq!((node.commands.len(), node.queue.len()), (2, 0));
    }

    #[test]
    fn the_state_survives_the_file() {
        let (mut server, mut device, eui) = with_node();
        hear(
            &mut server,
            SEC,
            916_600_000,
            7,
            &device.uplink(2, b"abc", false, false),
        );
        let file = serde_json::to_string(&server.book).unwrap();
        let mut server = Server::new(Some(serde_json::from_str(&file).unwrap()));
        let frame = device.uplink(2, b"abc", true, false);
        let answer = hear(&mut server, 9000 * SEC, 916_600_000, 7, &frame);
        assert!(device
            .downlink(&answer.transmit.unwrap().frame, 0)
            .is_some());
        assert_eq!(server.node(&eui).unwrap().raw.as_deref(), Some("616263"));
    }

    #[test]
    fn adr_turns_a_near_node_down_and_never_above_its_limit() {
        let (mut server, mut device, eui) = with_node();
        let play = |server: &mut Server, device: &mut Device, from: u64| {
            for turn in 0..40 {
                let sf = 12 - device.data_rate();
                // As quiet as it sends: 7 dB at the 13 dBm of the start.
                let snr = f64::from(device.power_dbm(true)) - 6.0;
                let frame = device.uplink(2, &[2, 0x66, 87], false, true);
                let now = (from + turn) * 1000 * SEC;
                if let Some(sent) = hear_at(server, now, 916_600_000, sf, snr, &frame).transmit {
                    device.downlink(&sent.frame, 5).unwrap();
                }
            }
        };
        play(&mut server, &mut device, 1);
        assert_eq!(device.data_rate(), 5);
        assert_eq!(device.power_dbm(true), 11);
        assert_eq!(server.node(&eui).unwrap().power_dbm(), Some(11));
        // The limit comes down: the node follows, however well it is heard.
        server.node(&eui).unwrap().max_dbm = 7;
        play(&mut server, &mut device, 100);
        assert_eq!(device.power_dbm(true), 7);
        // A fixed rate: slower than ADR would choose, and at full power.
        server.node(&eui).unwrap().max_dbm = 14;
        server.node(&eui).unwrap().chooser = Chooser::Fixed(9);
        play(&mut server, &mut device, 200);
        assert_eq!((device.data_rate(), device.power_dbm(true)), (3, 13));
        server.node(&eui).unwrap().chooser = Chooser::Gateway;
        play(&mut server, &mut device, 300);
        assert_eq!((device.data_rate(), device.power_dbm(true)), (5, 11));
    }

    #[test]
    fn a_weak_node_gets_slower_unless_it_chooses_itself() {
        for (chooser, rate) in [(Chooser::Gateway, 2), (Chooser::Node, 5)] {
            let (mut server, mut device, eui) = with_node();
            server.node(&eui).unwrap().chooser = chooser;
            device.set_data_rate(5);
            for turn in 1..40 {
                let sf = 12 - device.data_rate();
                let frame = device.uplink(2, &[2, 0x66, 87], false, true);
                let now = turn * 1000 * SEC;
                let answer = hear_at(&mut server, now, 916_600_000, sf, -7.0, &frame).transmit;
                if let Some(sent) = answer {
                    device.downlink(&sent.frame, 5).unwrap();
                }
            }
            // SF10 has 8 dB to spare.
            assert_eq!((device.data_rate(), device.power_dbm(true)), (rate, 13));
        }
    }

    #[test]
    fn the_gateway_keeps_its_duty_cycle() {
        let mut server = Server::new(None);
        // 1 % for 41 ms: 4.1 s, after the 6 s until the frame is out.
        let (weak, strong) = (916_600_000, 918_800_000);
        assert!((airtime_ms(12, 7) - 41.2).abs() < 0.1);
        assert!(server.take_air(0, weak, 7, 12));
        assert!(!server.take_air(9 * SEC, weak, 7, 12));
        assert!(server.take_air(9 * SEC, strong, 12, 12));
        assert!(server.take_air(11 * SEC, weak, 7, 12));
        assert!(!server.take_air(0, 920_000_000, 7, 12));
    }

    #[test]
    fn traffic_is_counted_by_channel_and_node() {
        let (mut server, mut device, eui) = with_node();
        let frame = device.uplink(2, &[1, 2, 3], false, true);
        hear(&mut server, 1000 * SEC, 917_400_000, 9, &frame);
        hear(&mut server, 1001 * SEC, 917_400_000, 9, &[0xE0; 20]);
        // The join and its answer, the uplink and the stranger.
        assert_eq!(server.new_frames.len(), 4);

        let mut traffic = Traffic::default();
        for frame in &server.new_frames {
            traffic.add(frame);
        }
        assert_eq!(traffic.since, Some(0));
        let cells: Vec<_> = traffic.cells().collect();
        assert_eq!(cells.len(), 4);
        let cell = |hz, down, eui: &str| {
            let mut cells = cells.iter();
            *cells
                .find(|cell| cell.hz == hz && cell.down == down && cell.eui == eui)
                .unwrap()
        };
        assert_eq!(cell(916_600_000, true, &eui).rssi, None);
        let uplink = cell(917_400_000, false, &eui);
        assert_eq!((uplink.sf, uplink.count, uplink.rssi), (9, 1, Some(-40.0)));
        assert_eq!(cell(917_400_000, false, "").count, 1);
    }
}
