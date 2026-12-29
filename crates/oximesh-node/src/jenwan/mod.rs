// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! JenWAN: the node as a LoRaWAN end device (C++ `JenWANEngine`), set up with
//! `/nexus JW`.
//!
//! It sends the node's battery, position and sensors to a LoRaWAN network at
//! their own intervals. The radio leaves the mesh for each uplink and its two
//! receive windows, about two seconds; a join takes about six.

mod commands;
mod config;
mod payload;

pub use commands::command;

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_time::{with_deadline, Duration, Instant, Timer};
use heapless::{Deque, String, Vec};
use oximesh_lorawan::{
    join_accept, join_request, Frame, Link, Session, COMMAND_MAX, COMMAND_PORT, JOIN_DELAY_SECS,
    LAST_PART, PREAMBLE_SYMBOLS, SYNC_WORD, UPLINKS_PER_SAVE,
};
use oximesh_nexus::response::floor_char_boundary_pub;
use oximesh_nexus::Response;
use oximesh_proto::meshtastic::{Data, PortNum};
use oximesh_radio::{LinkConfig, LoRaParams, Radio, TxRequest};
use oximesh_store::{lfs::Files, paths::JENWAN_VAULT};

use crate::nexus::deferred::Route;
use crate::{airtime, state};
use config::{Config, DownlinkMode, JoinMode, Source, FILE_LEN};
use payload::{Health, Payload, Writer, PAYLOAD_MAX};

/// Join nonces the file is ahead, so that not every try writes the flash.
const NONCES_PER_SAVE: u16 = 8;
/// The file is written once so few saved numbers are left, so that it can
/// wait until the receive windows are over: a flash write stops the CPU.
const NUMBERS_LEFT: u32 = 3;
/// First wait after a failure; it doubles up to a quarter of an hour.
const RETRY_MS: u32 = 60_000;
const RETRY_MAX_MS: u32 = 900_000;
/// The receiver listens this long before a window opens.
const EARLY: Duration = Duration::from_millis(60);
/// What fits of an answer: five uplinks at SF7, 28 at SF12.
const ANSWER_MAX: usize = 1000;
/// The end of an answer that did not fit.
const CUT: &str = " [cut]";
/// How long after its start a window still waits for a preamble. The first
/// one has to end before the second opens.
const WINDOW: Duration = Duration::from_millis(900);

/// Before this uptime the sensors may not have started: the first uplink had
/// no weather, and the next one is an interval later.
const STARTED_MS: u32 = 10_000;
/// A sensor that takes longer is not waited for.
const READING_MS: u32 = 2_000;

/// What the next window is for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Job {
    Join,
    /// The sources, as [`Source::bit`]s.
    Sources(u8),
    Manual(u8, Payload),
    /// A Nexus command from the network, with its number.
    Command(u8, String<COMMAND_MAX>),
    /// The next part of an answer.
    Answer,
}

/// The answer to the last command, as far as it is known.
struct Answer {
    number: u8,
    text: String<ANSWER_MAX>,
    /// Bytes of it already sent, and in how many parts.
    sent: usize,
    parts: u8,
}

impl Answer {
    const fn new(number: u8) -> Self {
        Self {
            number,
            text: String::new(),
            sent: 0,
            parts: 0,
        }
    }

    /// Adds `text` on a line of its own.
    fn add(&mut self, text: &str) {
        let text = text.trim_end();
        if text.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            let _ = self.text.push('\n');
        }
        let room = self.text.capacity() - self.text.len();
        if text.len() <= room {
            let _ = self.text.push_str(text);
        } else {
            let end = floor_char_boundary_pub(text, room.saturating_sub(CUT.len()));
            let _ = self.text.push_str(&text[..end]);
            let _ = self.text.push_str(CUT);
        }
    }

    fn waits(&self) -> bool {
        self.sent < self.text.len()
    }

    /// The next part, in at most `budget` bytes.
    fn next_part(&mut self, budget: usize) -> Vec<u8, 222> {
        let rest = &self.text[self.sent..];
        let part = &rest[..floor_char_boundary_pub(rest, budget.min(222) - 2)];
        self.sent += part.len();
        let last = if self.waits() { 0 } else { LAST_PART };
        let mut payload = Vec::new();
        // The budget is never below 36 bytes and never above the buffer.
        let _ = payload.extend_from_slice(&[self.number, self.parts | last]);
        let _ = payload.extend_from_slice(part.as_bytes());
        self.parts = (self.parts + 1) & !LAST_PART;
        payload
    }
}

/// The order of the sources in an uplink.
const SEND_ORDER: [Source; 5] = [
    Source::Position,
    Source::Device,
    Source::Environment,
    Source::Power,
    Source::Radio,
];

/// As many of the sources in `first`, and then in `more`, as `fits` one
/// uplink, and one at least. What is left stays due for the next one.
fn fitting(first: u8, more: u8, fits: impl Fn(u8) -> bool) -> u8 {
    let mut picked = 0;
    for sources in [first, more] {
        for source in SEND_ORDER {
            let with = picked | source.bit();
            if sources & source.bit() != 0 && (picked == 0 || fits(with)) {
                picked = with;
            }
        }
        if picked != first {
            break;
        }
    }
    picked
}

/// Frames from the mesh since the start, good and damaged.
fn frames_received() -> (u32, u32) {
    (
        state::PACKETS_RX.load(Ordering::Relaxed),
        state::PACKETS_RX_BAD.load(Ordering::Relaxed),
    )
}

struct Engine {
    config: Config,
    session: Option<Session>,
    /// Asked for with a command.
    asked: Option<Job>,
    /// The saved counters reach this far.
    nonce_limit: u16,
    uplink_limit: u32,
    /// Joins tried since the last one that worked.
    joins: u8,
    /// Counts [`Self::forget_session`]: what the radio still does for an
    /// older one must not end up in the new one.
    round: u8,
    /// Not before this time: the duty cycle, of the usual channels and of the
    /// strong ones, and the wait after a failure.
    air_free_at: [Option<u32>; 2],
    retry_at: Option<u32>,
    retry_ms: u32,
    last_sent: [Option<u32>; 5],
    /// Frames received, good and bad, at the last report of the radio.
    counted: (u32, u32),
    /// The sensors were asked for the next uplink, at this time.
    reading_since: Option<u32>,
    last_uplink: Option<u32>,
    last_good: bool,
    last_port: u8,
    last_len: u8,
    uplinks: u32,
    downlinks: Deque<Vec<u8, 48>, 4>,
    /// They run one after the other, once we may answer. Every part of an
    /// answer can bring another one; the server keeps 8 at most.
    commands: Deque<(u8, String<COMMAND_MAX>), 8>,
    answer: Answer,
}

crate::psram_cell::psram_static! {
    static ENGINE: Engine = Engine::new();
}

/// The radio is away from the mesh.
static AWAY: AtomicBool = AtomicBool::new(false);

/// Makes the room for the state at boot.
pub fn place() {
    ENGINE.place();
}

fn with<R>(f: impl FnOnce(&mut Engine) -> R) -> R {
    critical_section::with(|cs| f(&mut ENGINE.borrow(cs).borrow_mut()))
}

/// Reads `/jenwan.bin` at boot.
pub fn load(files: &mut dyn Files) {
    let mut bytes = alloc::vec![0; FILE_LEN + 1];
    let Some(len) = files.read(JENWAN_VAULT, &mut bytes) else {
        return;
    };
    let Some((config, session)) = Config::from_file(bytes.get(..len).unwrap_or(&[])) else {
        state::log(format_args!("jenwan: /jenwan.bin is damaged, not used"));
        return;
    };
    state::log(format_args!(
        "jenwan: {} {}, {}",
        if config.enabled { "on" } else { "off" },
        config.band_name(),
        if session.is_some() {
            "joined"
        } else {
            "not joined"
        }
    ));
    with(|engine| {
        engine.nonce_limit = config.dev_nonce;
        engine.uplink_limit = session.as_ref().map_or(0, Session::uplinks);
        engine.config = config;
        engine.session = session;
    });
}

/// Writes `/jenwan.bin`.
pub fn save(files: &mut dyn Files) -> bool {
    let file = with(|engine| {
        engine.nonce_limit = engine.config.dev_nonce.wrapping_add(NONCES_PER_SAVE);
        let session = engine.session.as_ref();
        engine.uplink_limit = session.map_or(0, |session| session.uplinks() + UPLINKS_PER_SAVE);
        engine.config.to_file(session, NONCES_PER_SAVE)
    });
    files.write(JENWAN_VAULT, &file)
}

fn request_save() {
    state::request_save(state::SaveRequest::JenWan);
}

/// True once `at` has come.
fn passed(now: u32, at: Option<u32>) -> bool {
    at.is_none_or(|at| now.wrapping_sub(at) < 0x8000_0000)
}

impl Engine {
    const fn new() -> Self {
        Self {
            config: Config::new(),
            session: None,
            asked: None,
            nonce_limit: 0,
            uplink_limit: 0,
            joins: 0,
            round: 0,
            air_free_at: [None; 2],
            retry_at: None,
            retry_ms: 0,
            last_sent: [None; 5],
            counted: (0, 0),
            reading_since: None,
            last_uplink: None,
            last_good: true,
            last_port: 0,
            last_len: 0,
            uplinks: 0,
            downlinks: Deque::new(),
            commands: Deque::new(),
            answer: Answer::new(0),
        }
    }

    /// Other keys or another network: join from the start.
    fn forget_session(&mut self) {
        self.round = self.round.wrapping_add(1);
        self.session = None;
        self.asked = None;
        self.joins = 0;
        self.retry_at = None;
        self.retry_ms = 0;
    }

    /// What to do now, if anything.
    fn due(&mut self, now: u32) -> Option<Job> {
        if !self.config.has_keys() || self.config.region().is_none() {
            return None;
        }
        if self.session.is_none() {
            if !passed(now, self.air_free_at[0]) {
                return None;
            }
            let asked = self.asked == Some(Job::Join);
            let retry = self.config.enabled && passed(now, self.retry_at);
            return (asked || retry).then_some(Job::Join);
        }
        if self.asked == Some(Job::Join) {
            self.asked = None;
        }
        self.free_link(now, 0)?;
        if self.answer.waits() {
            return Some(Job::Answer);
        }
        // Now that the air is free: `REBOOT` does not wait for its answer.
        if let Some((number, line)) = self.commands.pop_front() {
            return Some(Job::Command(number, line));
        }
        if let Some(Job::Sources(sources)) = self.asked {
            if !self.read_anew(sources, now) {
                return None;
            }
            let part = self.fitting(sources, 0);
            let rest = sources & !part;
            self.asked = (rest != 0).then_some(Job::Sources(rest));
            return Some(Job::Sources(part));
        }
        if let Some(job) = self.asked.take() {
            return Some(job);
        }
        if !self.config.enabled {
            return None;
        }
        let sources = Source::ALL
            .into_iter()
            .filter(|&source| self.next_ms(source, now) == Some(0))
            .fold(0, |sources, source| sources | source.bit());
        if sources == 0 {
            return None;
        }
        let soon = self.soon_due(sources, now);
        self.read_anew(sources | soon, now)
            .then(|| Job::Sources(self.fitting(sources, soon)))
    }

    /// Those due soon after `sources`: within half an interval, the shorter
    /// one of the two. Sources with the same interval so end up in one
    /// uplink, whenever each was set.
    fn soon_due(&self, sources: u8, now: u32) -> u8 {
        let interval = |source: Source| self.config.intervals[source as usize];
        let due = |source: &Source| sources & source.bit() != 0;
        let shortest = Source::ALL.into_iter().filter(due).map(interval).min();
        Source::ALL
            .into_iter()
            .filter(|&source| {
                let soon = interval(source).min(shortest.unwrap_or(0)) * 500;
                self.next_ms(source, now).is_some_and(|wait| wait <= soon)
            })
            .fold(0, |all, source| all | source.bit())
            & !sources
    }

    /// What of `first`, and then of `more`, goes in the next uplink.
    fn fitting(&self, first: u8, more: u8) -> u8 {
        let budget = self.session.as_ref().map_or(0, Session::budget);
        fitting(first, more, |sources| {
            self.encode(sources, PAYLOAD_MAX).len() <= budget
        })
    }

    /// Reads the sensors before an uplink with their values, as C++. The
    /// mesh goes on meanwhile: false means ask again soon.
    fn read_anew(&mut self, sources: u8, now: u32) -> bool {
        if sources & !(Source::Position.bit() | Source::Radio.bit()) == 0
            || !crate::sensors::present()
        {
            return true;
        }
        let Some(since) = self.reading_since else {
            crate::sensors::ask();
            self.reading_since = Some(now);
            return false;
        };
        let ready = crate::sensors::done() || now.wrapping_sub(since) >= READING_MS;
        if ready {
            self.reading_since = None;
        }
        ready
    }

    /// A channel for the next uplink whose duty cycle allows it.
    fn free_link(&self, now: u32, random: u32) -> Option<(usize, Link)> {
        let session = self.session.as_ref()?;
        session.tx_link(random, |frequency| {
            let strong = session.is_strong(frequency, self.config.adr);
            passed(now, self.air_free_at[usize::from(strong)])
        })
    }

    /// Milliseconds until `source` is due; `None` while it is off.
    fn next_ms(&self, source: Source, now: u32) -> Option<u32> {
        let interval = self.config.intervals[source as usize];
        if self.config.sources & source.bit() == 0 || interval < 60 {
            return None;
        }
        let Some(sent) = self.last_sent[source as usize] else {
            return Some(0);
        };
        Some((interval * 1000).saturating_sub(now.wrapping_sub(sent)))
    }

    /// The next join nonce or uplink counter is close to the end of what the
    /// file has reserved.
    fn numbers_run_out(&self) -> bool {
        let nonces = self.nonce_limit.wrapping_sub(self.config.dev_nonce);
        let few_nonces = !(NUMBERS_LEFT as u16..0x8000).contains(&nonces);
        let uplinks = self.session.as_ref().map(Session::uplinks);
        few_nonces || uplinks.is_some_and(|sent| sent + NUMBERS_LEFT > self.uplink_limit)
    }

    /// How a join or an uplink of `round` went.
    fn finished(&mut self, round: u8, good: bool, now: u32) {
        if round != self.round {
            return;
        }
        self.last_good = good;
        if good {
            self.retry_ms = 0;
            self.retry_at = None;
        } else {
            self.failed(now);
        }
    }

    fn failed(&mut self, now: u32) {
        self.retry_ms = (self.retry_ms * 2).clamp(RETRY_MS, RETRY_MAX_MS);
        self.retry_at = Some(now.wrapping_add(self.retry_ms));
    }

    /// The duty cycle: `airtime_ms` were just sent.
    fn sent(&mut self, now: u32, airtime_ms: u32, limits: Limits) {
        let wait = airtime_ms.saturating_mul(limits.one_in - 1);
        self.air_free_at[usize::from(limits.strong)] =
            self.config.duty.then(|| now.wrapping_add(wait));
    }

    fn encode(&self, sources: u8, budget: usize) -> Payload {
        let mut writer = Writer::new(budget);
        for source in SEND_ORDER {
            if sources & source.bit() == 0 {
                continue;
            }
            match source {
                Source::Position => {
                    if let Some(position) = state::last_position() {
                        writer.position(&position);
                    }
                }
                Source::Device => {
                    writer.device(&crate::phone_data::own_metrics(), state::cpu_temp_tenths());
                }
                Source::Environment => {
                    if let Some(metrics) = state::environment() {
                        writer.environment(&metrics);
                    }
                }
                Source::Power => {
                    if let Some(metrics) = state::power_metrics() {
                        writer.power(&metrics);
                    }
                }
                Source::Radio => writer.health(&self.health()),
            }
        }
        writer.finish()
    }

    fn health(&self) -> Health {
        let telemetry = state::device_telemetry();
        let wifi = state::wifi_status();
        let (good, bad) = frames_received();
        // Counters start again after a reset.
        let good = good.checked_sub(self.counted.0).unwrap_or(good);
        let bad = bad.checked_sub(self.counted.1).unwrap_or(bad);
        let all = good.saturating_add(bad);
        Health {
            noise_dbm: crate::radio_stats::measured_noise_floor(),
            wifi_dbm: wifi.rssi.filter(|_| wifi.connected),
            channel_use: telemetry.channel_utilization,
            airtime: telemetry.air_util_tx,
            bad: (all > 0).then(|| bad as f32 * 100.0 / all as f32),
            free_heap: state::memory_stats().free,
            uptime_s: (state::now_ms64() / 1000) as u32,
        }
    }

    /// A downlink on the command port.
    fn take_command(&mut self, payload: &[u8]) {
        let Some((&number, line)) = payload.split_first() else {
            return;
        };
        if self.config.downlink != DownlinkMode::Command {
            self.answer = Answer::new(number);
            self.answer
                .add("OM JW: commands are off here (JW DOWNLINK CMD).");
            return;
        }
        let line = core::str::from_utf8(line).unwrap_or("");
        // Our server sends none that is longer.
        let line = String::try_from(line).unwrap_or_default();
        if self.commands.push_back((number, line)).is_err() {
            state::log(format_args!("jenwan: too many commands, one lost"));
        }
    }

    /// Keeps a downlink; the text for the mesh, if it is one.
    fn keep(&mut self, payload: &[u8]) -> Option<Vec<u8, 48>> {
        if self.config.downlink == DownlinkMode::Off || payload.is_empty() {
            return None;
        }
        let kept: Vec<u8, 48> = payload.iter().copied().take(48).collect();
        if self.downlinks.is_full() {
            self.downlinks.pop_front();
        }
        let _ = self.downlinks.push_back(kept.clone());
        let printable = kept
            .iter()
            .all(|byte| matches!(byte, b'\r' | b'\n' | 0x20..=0x7E));
        (self.config.downlink == DownlinkMode::Text && printable).then_some(kept)
    }
}

/// Leaves the mesh for an uplink or a join when one is due. For the radio
/// task, while nothing else has the radio.
pub async fn run_due<R: Radio>(radio: &mut R, home: &LinkConfig) {
    let now = state::now_ms();
    if !state::tx_enabled() || now < STARTED_MS {
        return;
    }
    let Some((job, round)) = with(|engine| Some((engine.due(now)?, engine.round))) else {
        return;
    };
    if let Job::Command(number, line) = &job {
        run_command(*number, line);
        return;
    }
    AWAY.store(true, Ordering::Relaxed);
    let good = match job {
        Job::Join => join(radio, round).await,
        job => uplink(radio, job, round).await,
    };
    let now = state::now_ms();
    let save = with(|engine| {
        engine.finished(round, good, now);
        engine.numbers_run_out()
    });
    if save {
        request_save();
    }
    // Also ends a receive that still runs on the other link.
    if radio.set_link(home).await.is_err() {
        state::log(format_args!("jenwan: the radio did not come back"));
    }
    AWAY.store(false, Ordering::Relaxed);
}

/// Runs a command from the network. Its answer leaves with the next turns.
#[inline(never)]
fn run_command(number: u8, line: &str) {
    // The habit of typing it. It only ever runs here.
    let line = line.strip_prefix("/nexus ").unwrap_or(line);
    let (shown, cut) = crate::nexus::loggable(line);
    let more = if cut { " ..." } else { "" };
    state::log(format_args!("jenwan: command {shown}{more}"));
    with(|engine| engine.answer = Answer::new(number));
    match crate::nexus::run_line(line, Route::JenWan) {
        Some(response) => {
            let late = response.deferred().is_some();
            answer(&response);
            with(|engine| {
                if engine.answer.text.is_empty() && !late {
                    engine.answer.add("OK");
                }
            });
        }
        None => with(|engine| engine.answer.add("Unknown command")),
    }
}

/// Adds to the answer of the last command.
pub fn answer(response: &Response) {
    with(|engine| {
        engine.answer.add(response.reply());
        engine.answer.add(response.report_text());
    });
}

/// The command that runs now came over LoRaWAN.
pub fn by_command() -> bool {
    crate::nexus::current_request().is_some_and(|request| matches!(request.route, Route::JenWan))
}

/// What holds for one transmission.
#[derive(Clone, Copy)]
struct Limits {
    power_dbm: i8,
    /// The duty cycle, one part in this.
    one_in: u32,
    /// It counts for the strong channels.
    strong: bool,
}

async fn join<R: Radio>(radio: &mut R, round: u8) -> bool {
    let random = state::random_u32();
    let (config, joins) = with(|engine| {
        engine.asked = None;
        engine.joins = engine.joins.wrapping_add(1);
        (engine.config.clone(), engine.joins)
    });
    let Some(region) = config.region() else {
        return false;
    };
    if config.join_mode == JoinMode::Abp {
        let address = u32::from_be_bytes(config.dev_addr);
        let session = Session::new(region, address, config.nwk_s_key, config.app_s_key);
        with(|engine| engine.session = Some(session));
        request_save();
        return true;
    }

    // Fast first, then slower with every try.
    let rate = 5 - (joins - 1) % 6;
    let channels = &region.channels()[..3];
    let frequency = channels[random as usize % channels.len()];
    let Some(link) = region.link(rate, frequency) else {
        return false;
    };
    let nonce = config.dev_nonce;
    let frame = join_request(&config.credentials, nonce);
    // The nonce is used from here on, whatever happens.
    with(|engine| engine.config.dev_nonce = nonce.wrapping_add(1));
    let limits = Limits {
        power_dbm: region.power_dbm(false),
        one_in: region.duty_cycle(false),
        strong: false,
    };
    let Some(sent) = transmit(radio, &frame, link, limits).await else {
        return false;
    };
    let mut buffer = [0; 255];
    let (rx2_hz, rx2_rate) = region.rx2();
    let windows = [Some(link), region.link(rx2_rate, rx2_hz)];
    for (index, window) in windows.into_iter().enumerate() {
        let opens = sent + Duration::from_secs(u64::from(JOIN_DELAY_SECS) + index as u64);
        let Some((len, _)) = listen(radio, window, opens, &mut buffer).await else {
            continue;
        };
        let accept = join_accept(&config.credentials, region, nonce, &buffer[..len]);
        if let Some((mut session, join_nonce)) = accept {
            session.set_data_rate(rate);
            state::log(format_args!("jenwan: joined, {:08X}", session.address()));
            with(|engine| {
                if engine.round == round {
                    engine.config.join_nonce = join_nonce;
                    engine.session = Some(session);
                    engine.joins = 0;
                }
            });
            request_save();
            return true;
        }
    }
    state::log(format_args!("jenwan: no answer to the join at DR{rate}"));
    false
}

/// The readings and `JW UPLINK` stay below the longest uplink.
fn widen(payload: &Payload) -> Vec<u8, 222> {
    payload.iter().copied().collect()
}

async fn uplink<R: Radio>(radio: &mut R, job: Job, round: u8) -> bool {
    let random = state::random_u32();
    let now = state::now_ms();
    struct Plan {
        frame: Frame,
        channel: usize,
        link: Link,
        limits: Limits,
    }
    let plan = with(|engine| {
        let budget = engine.session.as_ref()?.budget();
        let (port, payload) = match job {
            Job::Join | Job::Command(..) => return None,
            Job::Answer => (COMMAND_PORT, engine.answer.next_part(budget)),
            Job::Manual(port, payload) => (port, widen(&payload)),
            Job::Sources(sources) => {
                for source in Source::ALL {
                    if sources & source.bit() != 0 {
                        engine.last_sent[source as usize] = Some(now);
                    }
                }
                let payload = widen(&engine.encode(sources, budget));
                if sources & Source::Radio.bit() != 0 {
                    engine.counted = frames_received();
                }
                (engine.config.port, payload)
            }
        };
        let (confirmed, adr) = (engine.config.confirmed, engine.config.adr);
        let picked = engine.free_link(now, random);
        let session = engine.session.as_mut()?;
        if payload.is_empty() {
            return None;
        }
        let (channel, link) = picked?;
        let strong = session.is_strong(link.frequency_hz, adr);
        let limits = Limits {
            power_dbm: session.power_dbm(strong),
            one_in: session.duty_cycle(strong),
            strong,
        };
        let frame = session.uplink(port, &payload, confirmed, adr);
        engine.last_port = port;
        engine.last_len = payload.len().min(budget) as u8;
        Some(Plan {
            frame,
            channel,
            link,
            limits,
        })
    });
    // Without a sensor there is nothing to send, which is no failure.
    let Some(plan) = plan else { return true };
    let sent = transmit(radio, &plan.frame, plan.link, plan.limits).await;
    let Some(sent) = sent else {
        return false;
    };
    let now = state::now_ms();
    let (delay, windows) = with(|engine| {
        engine.uplinks += 1;
        engine.last_uplink = Some(now);
        let windows = engine.session.as_ref().map(|session| {
            (
                session.rx_delay_secs(),
                [session.rx1_link(plan.channel), session.rx2_link()],
            )
        });
        windows.unwrap_or((1, [None, None]))
    });
    let mut buffer = [0; 255];
    for (index, window) in windows.into_iter().enumerate() {
        let opens = sent + Duration::from_secs(u64::from(delay) + index as u64);
        let Some((len, snr_db)) = listen(radio, window, opens, &mut buffer).await else {
            continue;
        };
        let heard = with(|engine| {
            if engine.round != round {
                return None;
            }
            let heard = engine.session.as_mut()?.downlink(&buffer[..len], snr_db)?;
            let text = if heard.port == Some(COMMAND_PORT) {
                engine.take_command(&heard.payload);
                None
            } else {
                engine.keep(&heard.payload)
            };
            Some((heard, text, engine.config.downlink_channel))
        });
        let Some((heard, text, channel)) = heard else {
            continue;
        };
        if heard.settings || heard.port.is_some() {
            request_save();
        }
        if let Some(text) = text {
            send_text(&text, channel);
        }
        break;
    }
    true
}

/// A downlink as a text on the mesh.
fn send_text(text: &[u8], channel: u8) {
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    let _ = data.payload.extend_from_slice(text);
    let command = state::RadioCommand::SendOnChannel(data, channel);
    if state::RADIO_COMMANDS.try_send(command).is_err() {
        state::log(format_args!("jenwan: downlink text lost, queue full"));
    }
}

fn radio_link(link: Link) -> LinkConfig {
    let params = LoRaParams {
        spreading_factor: link.spreading_factor,
        bandwidth_hz: link.bandwidth_hz,
        coding_rate: 5,
    };
    // Each half of the byte with a 4 behind it, as the chips want it.
    let sync = u16::from(SYNC_WORD & 0xF0) << 8 | u16::from(SYNC_WORD & 0x0F) << 4 | 0x0404;
    LinkConfig::lora(link.frequency_hz, params, sync, PREAMBLE_SYMBOLS)
}

/// Sends a frame; the time its last bit left, from which the windows count.
async fn transmit<R: Radio>(
    radio: &mut R,
    frame: &[u8],
    link: Link,
    limits: Limits,
) -> Option<Instant> {
    let link = radio_link(link);
    let airtime_ms = airtime::packet_time_ms(frame.len(), &link);
    let request = TxRequest {
        link,
        power_dbm: state::within_tx_power(limits.power_dbm),
    };
    let result = radio.transmit(frame, &request, airtime_ms * 2 + 500).await;
    let end = Instant::now();
    let now = state::now_ms();
    with(|engine| engine.sent(now, airtime_ms, limits));
    if result.is_err() {
        state::log(format_args!("jenwan: the radio did not send"));
        return None;
    }
    Some(end)
}

/// Listens in the window that opens at `opens`; length and SNR of a frame.
async fn listen<R: Radio>(
    radio: &mut R,
    link: Option<Link>,
    opens: Instant,
    buffer: &mut [u8],
) -> Option<(usize, i8)> {
    // The network sends upside down, so that devices do not hear each other.
    let mut link = radio_link(link?);
    link.packet.invert_iq = true;
    link.packet.crc = false;
    Timer::at(opens - EARLY).await;
    radio.set_link(&link).await.ok()?;
    radio.start_receive().await.ok()?;
    let mut until = opens + WINDOW;
    let mut signs = 0;
    while let Ok(Ok(())) = with_deadline(until, radio.wait_irq()).await {
        match radio.service_receive(buffer).await {
            Ok(Some(info)) => {
                let snr_db = info.snr_q4.unwrap_or(0) / 4;
                return Some((info.len, snr_db.clamp(-128, 127) as i8));
            }
            Ok(None) => {
                // A preamble may be noise; after a header comes a frame.
                signs += 1;
                let more = if signs == 1 {
                    airtime::preamble_header_grace_ms(&link)
                } else {
                    airtime::max_rx_frame_ms(&link)
                };
                until = until.max(Instant::now() + Duration::from_millis(more.into()));
            }
            Err(_) => {
                signs = 0;
                radio.start_receive().await.ok()?;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_lorawan::Region;

    fn engine() -> Engine {
        let mut engine = Engine::new();
        engine.config.enabled = true;
        engine.config.band = 1;
        engine.config.join_mode = JoinMode::Otaa;
        engine.config.key_flags = 1;
        engine.config.sources = Source::Device.bit() | Source::Position.bit();
        engine.config.intervals = [900, 0, 0, 3600, 0];
        engine
    }

    fn joined() -> Engine {
        let mut engine = engine();
        engine.session = Some(Session::new(Region::Eu868, 1, [0; 16], [0; 16]));
        engine
    }

    #[test]
    fn nothing_is_sent_without_keys_region_and_the_switch() {
        for spoil in [
            |engine: &mut Engine| engine.config.key_flags = 0,
            |engine: &mut Engine| engine.config.band = 2,
            |engine: &mut Engine| engine.config.enabled = false,
        ] {
            let mut engine = engine();
            assert_eq!(engine.due(0), Some(Job::Join));
            spoil(&mut engine);
            assert_eq!(engine.due(0), None);
        }
    }

    #[test]
    fn sensors_are_read_before_an_uplink() {
        use crate::sensors;
        let _node = sensors::tests::with_climate_sensor();
        let mut engine = joined();
        let all = Some(Job::Sources(0b1001));
        assert_eq!(engine.due(5), None, "asked the sensor");
        assert_eq!(engine.due(6), None, "not done yet");
        sensors::tests::climate_is_read();
        assert_eq!(engine.due(7), all);
        // The next one asks again, and does not wait for ever.
        engine.asked = all.clone();
        assert_eq!(engine.due(1_000), None);
        assert_eq!(engine.due(2_999), None);
        assert_eq!(engine.due(3_000), all);
        // The position is no sensor.
        engine.config.sources = Source::Position.bit();
        assert_eq!(engine.due(3_001), Some(Job::Sources(0b1000)));
    }

    #[test]
    fn a_failed_join_waits_longer_every_time() {
        let mut engine = engine();
        engine.failed(1_000);
        assert_eq!(engine.due(60_999), None);
        assert_eq!(engine.due(61_000), Some(Job::Join));
        for _ in 0..8 {
            engine.failed(0);
        }
        assert_eq!(engine.retry_at, Some(RETRY_MAX_MS));
    }

    #[test]
    fn a_restart_is_not_undone_by_the_join_before_it() {
        let mut engine = engine();
        let round = engine.round;
        engine.forget_session();
        engine.finished(round, false, 1_000);
        assert_eq!(engine.due(1_001), Some(Job::Join));
        engine.finished(engine.round, false, 1_000);
        assert_eq!(engine.due(1_001), None);
    }

    #[test]
    fn the_file_is_written_before_its_numbers_run_out() {
        let mut engine = joined();
        engine.nonce_limit = 8;
        engine.uplink_limit = 5;
        engine.config.dev_nonce = 5;
        assert!(!engine.numbers_run_out());
        engine.config.dev_nonce = 6;
        assert!(engine.numbers_run_out());
        engine.config.dev_nonce = 0;
        let session = engine.session.as_mut().unwrap();
        session.uplink(1, b"", false, true);
        session.uplink(1, b"", false, true);
        assert!(!engine.numbers_run_out());
        engine.session.as_mut().unwrap().uplink(1, b"", false, true);
        assert!(engine.numbers_run_out());
    }

    #[test]
    fn every_source_has_its_own_interval() {
        let mut engine = joined();
        assert_eq!(engine.due(5), Some(Job::Sources(0b1001)));
        engine.last_sent = [Some(5), None, None, Some(5), None];
        assert_eq!(engine.due(6), None);
        assert_eq!(engine.due(900_005), Some(Job::Sources(0b0001)));
        assert_eq!(engine.due(3_600_005), Some(Job::Sources(0b1001)));
    }

    #[test]
    fn sources_due_soon_go_along() {
        let sources = |mask| Some(Job::Sources(mask));
        let mut engine = joined();
        // The same interval, set a minute apart: together from now on.
        engine.config.intervals = [300, 0, 0, 300, 0];
        engine.last_sent = [Some(0), None, None, Some(69_000), None];
        assert_eq!(engine.due(299_999), None);
        assert_eq!(engine.due(300_000), sources(0b1001));
        // More than half an interval apart: the other one takes it along.
        engine.last_sent = [Some(0), None, None, Some(200_000), None];
        assert_eq!(engine.due(300_000), sources(0b0001));
        engine.last_sent[0] = Some(300_000);
        assert_eq!(engine.due(500_000), sources(0b1001));
        // Once an hour stays once an hour.
        engine.config.intervals = [900, 0, 0, 3_600, 0];
        engine.last_sent = [Some(1_800_000), None, None, Some(0), None];
        assert_eq!(engine.due(2_700_000), sources(0b0001));
        engine.last_sent[0] = Some(2_700_000);
        assert_eq!(engine.due(3_600_000), sources(0b1001));
        // The slow one does not drag a quick one along right after its turn.
        engine.config.intervals = [60, 0, 0, 3_600, 0];
        engine.last_sent = [Some(3_595_000), None, None, Some(0), None];
        assert_eq!(engine.due(3_600_000), sources(0b1000));
    }

    #[test]
    fn what_one_uplink_cannot_hold_waits_for_the_next() {
        // Position, device, weather, INA and radio at their longest.
        let len = |sources: u8| -> usize {
            [(8, 11), (1, 11), (4, 11), (2, 8), (16, 30)]
                .iter()
                .filter(|(bit, _)| sources & bit != 0)
                .map(|(_, len)| len)
                .sum()
        };
        let at = |budget: usize| move |first, more| fitting(first, more, |all| len(all) <= budget);
        let (slow, quick) = (at(51), at(222));
        assert_eq!(quick(0b1_1111, 0), 0b1_1111);
        assert_eq!(slow(0b1_1111, 0), 0b0_1111);
        assert_eq!(slow(0b1_0000, 0), 0b1_0000);
        // What is only due soon goes along where it has room.
        assert_eq!(slow(0b0_0001, 0b1_0000), 0b1_0001);
        assert_eq!(slow(0b0_1101, 0b1_0010), 0b0_1111);
        // ...but not in the place of what is due and has to wait.
        assert_eq!(slow(0b1_1101, 0b0_0010), 0b0_1101);
        // One always goes, whatever its length.
        assert_eq!(at(5)(0b1_0001, 0), 0b0_0001);
    }

    #[test]
    fn a_radio_report_counts_from_the_last_one() {
        let mut engine = joined();
        let before = frames_received();
        engine.counted = before;
        assert_eq!(engine.health().bad, None, "nothing received since");
        state::PACKETS_RX.fetch_add(3, Ordering::Relaxed);
        state::PACKETS_RX_BAD.fetch_add(1, Ordering::Relaxed);
        assert_eq!(engine.health().bad, Some(25.0));
        // Their counters were reset.
        engine.counted = (u32::MAX, u32::MAX);
        assert!(engine.health().bad.is_some());
    }

    #[test]
    fn the_duty_cycle_holds_back_what_was_asked_for_too() {
        let mut engine = joined();
        engine.asked = Some(Job::Manual(3, Payload::new()));
        let limits = |strong| Limits {
            power_dbm: 14,
            one_in: 100,
            strong,
        };
        engine.sent(0, 100, limits(false));
        assert_eq!(engine.due(9_899), None);
        assert_eq!(engine.due(9_900), Some(Job::Manual(3, Payload::new())));
        engine.config.duty = false;
        engine.sent(9_900, 100, limits(false));
        assert_eq!(engine.air_free_at, [None; 2]);

        // Spain counts its strong channels apart, while the network controls us.
        engine.config.duty = true;
        engine.session = Some(Session::new(Region::Esp915, 1, [0; 16], [0; 16]));
        engine.sent(0, 100, limits(false));
        for random in 0..20 {
            let (channel, _) = engine.free_link(1, random).unwrap();
            assert!((3..7).contains(&channel));
        }
        engine.config.adr = false;
        assert!(engine.free_link(1, 0).is_none());
        engine.config.adr = true;
        engine.sent(0, 100, limits(true));
        assert!(engine.free_link(1, 0).is_none());
    }

    #[test]
    fn only_printable_downlinks_become_texts() {
        let mut engine = joined();
        assert_eq!(engine.keep(b"off"), None);
        assert!(engine.downlinks.is_empty());
        engine.config.downlink = DownlinkMode::Text;
        assert_eq!(engine.keep(b"hola").as_deref(), Some(&b"hola"[..]));
        assert_eq!(engine.keep(&[1, 2]), None);
        for _ in 0..4 {
            engine.keep(b"x");
        }
        assert_eq!(engine.downlinks.len(), 4);
    }

    fn down(number: u8, line: &str) -> std::vec::Vec<u8> {
        let mut bytes = std::vec![number];
        bytes.extend(line.bytes());
        bytes
    }

    #[test]
    fn a_command_runs_only_when_allowed_and_once_the_air_is_free() {
        let mut engine = joined();
        engine.take_command(&down(7, "UPTIME"));
        assert!(engine.commands.is_empty());
        assert_eq!(engine.answer.number, 7);
        assert_eq!(engine.due(5), Some(Job::Answer));
        engine.answer = Answer::new(0);

        engine.config.downlink = DownlinkMode::Command;
        engine.take_command(&down(8, "UPTIME"));
        engine.air_free_at[0] = Some(100);
        assert_eq!(engine.due(99), None);
        let line = String::try_from("UPTIME").unwrap();
        assert_eq!(engine.due(100), Some(Job::Command(8, line)));
        // More come while an answer is on its way; none is lost.
        engine.answer.add("long");
        for number in 9..12 {
            engine.take_command(&down(number, "NODES"));
        }
        assert_eq!(engine.due(100), Some(Job::Answer));
        engine.answer = Answer::new(0);
        for number in 9..12 {
            let line = String::try_from("NODES").unwrap();
            assert_eq!(engine.due(100), Some(Job::Command(number, line)));
        }
    }

    #[test]
    fn an_answer_leaves_in_parts() {
        let mut answer = Answer::new(3);
        answer.add("hello\n");
        answer.add("");
        answer.add("wörld");
        // The ö does not fit into the first part any more.
        assert_eq!(answer.next_part(10), b"\x03\x00hello\nw");
        assert_eq!(answer.next_part(10), b"\x03\x81\xC3\xB6rld");
        assert!(!answer.waits());
        answer.add("late");
        assert_eq!(answer.next_part(51), b"\x03\x82\nlate");
        answer.add(&"y".repeat(2_000));
        assert!(answer.text.len() <= ANSWER_MAX && answer.text.ends_with("y [cut]"));
        let longest = Answer::next_part(&mut answer, 222);
        assert_eq!(longest.len(), 222);
    }

    #[test]
    fn a_command_does_not_cut_its_own_connection() {
        let _nodes = state::node_test_lock();
        for (line, refused) in [
            ("JW CLEAR", true),
            ("/nexus JW off", true),
            ("LW REGION EU868", true),
            ("JW", false),
        ] {
            run_command(1, line);
            let text = with(|engine| engine.answer.text.clone());
            assert_eq!(text.contains("cut us off"), refused, "{line}: {text}");
        }
        run_command(2, "NOSUCHCOMMAND");
        assert_eq!(with(|e| e.answer.text.clone()), "Unknown command");
        // The same command typed on the node still works.
        crate::nexus::run_cli("JW CLEAR").unwrap();
        assert!(!by_command());
    }

    #[test]
    fn the_syncword_is_the_public_one() {
        let link = Region::Eu868.link(5, 868_100_000).unwrap();
        assert_eq!(
            radio_link(link).sync_word,
            oximesh_radio::SyncWord::Lora(0x3444)
        );
    }
}
