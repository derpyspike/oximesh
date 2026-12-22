// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The signal log behind `RSSILOG` and the scans that answer later:
//! `NETSCAN`, `CLIENTSCAN`, `NOISE` and `FREQSCAN` (C++ `NexusModule`
//! `updateSigint`, `wantPacket`, `sniffPacket` and the `runOnce` scans).

use alloc::boxed::Box;
use core::cell::RefCell;

use crate::slot::Slot;
use core::fmt::Write as _;

use critical_section::Mutex;
use heapless::{String, Vec};
use oximesh_nexus::context::{ScanStart, SignalEntry};
use oximesh_nexus::Response;
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};

use super::Request;
use crate::state;

/// C++ `nexus_sigint_log[32]`.
const LOG_LEN: usize = 32;
/// C++ keeps 50 scan entries.
const SCAN_ENTRIES: usize = 50;
/// C++ `NETSCAN` collects for 60 s.
const NETSCAN_MS: u32 = 60_000;
/// C++ `NEXUS_MAX_REPLY_BODY`.
const MAX_BODY: usize = 199;

#[derive(Clone, Copy)]
struct Logged {
    from: u32,
    rssi: i8,
    snr: f32,
    hop_start: u8,
    hop_limit: u8,
    relay: u8,
    at_ms: u32,
}

struct SignalLog {
    entries: [Option<Logged>; LOG_LEN],
    next: usize,
}

static LOG: Mutex<RefCell<SignalLog>> = Mutex::new(RefCell::new(SignalLog {
    entries: [None; LOG_LEN],
    next: 0,
}));

/// A packet heard from someone (C++ `updateSigint`: new wire packets).
pub fn log_signal(from: u32, rssi: i16, snr: f32, hop_start: u8, hop_limit: u8, relay: u8) {
    if from == 0 || from == state::our_num() {
        return;
    }
    let entry = Logged {
        from,
        rssi: rssi.clamp(-128, 127) as i8,
        snr,
        hop_start,
        hop_limit,
        relay,
        at_ms: state::now_ms(),
    };
    critical_section::with(|cs| {
        let mut log = LOG.borrow(cs).borrow_mut();
        let next = log.next;
        log.entries[next] = Some(entry);
        log.next = (next + 1) % LOG_LEN;
    });
}

/// Entries in the ring.
pub fn log_len() -> usize {
    critical_section::with(|cs| LOG.borrow(cs).borrow().entries.iter().flatten().count())
}

/// The newest `count` entries, newest first.
pub fn visit_log(count: usize, visit: &mut dyn FnMut(&SignalEntry)) {
    let now = state::now_ms();
    let entries: Vec<Logged, LOG_LEN> = critical_section::with(|cs| {
        let log = LOG.borrow(cs).borrow();
        (1..=LOG_LEN)
            .filter_map(|back| log.entries[(log.next + LOG_LEN - back) % LOG_LEN])
            .take(count)
            .collect()
    });
    for entry in entries {
        visit(&SignalEntry {
            from: entry.from,
            rssi: entry.rssi,
            snr: entry.snr,
            hop_start: entry.hop_start,
            hop_limit: entry.hop_limit,
            relay: entry.relay,
            age_secs: now.wrapping_sub(entry.at_ms) / 1000,
        });
    }
}

#[derive(Clone, Copy)]
struct Heard {
    from: u32,
    rssi: i8,
    snr: f32,
    frequency_error: f32,
    relay: u8,
    hop_start: u8,
    hop_limit: u8,
    delay_ms: u32,
}

struct Scan {
    request: Request,
    start_ms: u32,
    duration_ms: u32,
    /// CLIENTSCAN: the id of our text whose repeats count.
    target_id: Option<u32>,
    heard: Vec<Heard, SCAN_ENTRIES>,
}

static NETSCAN: Mutex<RefCell<Option<Box<Scan>>>> = Mutex::new(RefCell::new(None));
static CLIENTSCAN: Mutex<RefCell<Option<Box<Scan>>>> = Mutex::new(RefCell::new(None));

fn seconds_left(slot: &Mutex<RefCell<Option<Box<Scan>>>>, now: u32) -> Option<u32> {
    critical_section::with(|cs| {
        slot.borrow(cs).borrow().as_ref().map(|scan| {
            scan.duration_ms
                .saturating_sub(now.wrapping_sub(scan.start_ms))
                / 1000
        })
    })
}

fn our_packet(to: u32, channel: u8, data: Data, id: u32, hop_limit: u8) -> MeshPacket {
    let mut packet = MeshPacket::default();
    packet
        .set_from(state::our_num())
        .set_to(to)
        .set_channel(channel)
        .set_id(id)
        .set_hop_limit(hop_limit)
        .set_hop_start(hop_limit);
    packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
    packet
}

fn send(packet: MeshPacket) -> bool {
    state::RADIO_COMMANDS
        .try_send(state::RadioCommand::SendInjected(packet))
        .is_ok()
}

/// `NETSCAN`: a broadcast traceroute that goes no further than our
/// neighbours, then 60 s of noting who answers it. Jenny: only the
/// traceroute replies to this scan count (C++ notes every packet heard).
pub fn start_netscan() -> ScanStart {
    let now = state::now_ms();
    if let Some(left) = seconds_left(&NETSCAN, now) {
        return ScanStart::Busy(left);
    }
    let Some(request) = super::current_request() else {
        return ScanStart::Failed;
    };
    let mut data = Data::default();
    data.set_portnum(PortNum::TracerouteApp)
        .set_want_response(true)
        .set_request_id(state::next_packet_id());
    // A fresh random id: the replies carry it as their request_id.
    let id = state::next_packet_id();
    if !send(our_packet(u32::MAX, 0, data, id, 0)) {
        return ScanStart::Failed;
    }
    let scan = Scan {
        request,
        start_ms: now,
        duration_ms: NETSCAN_MS,
        target_id: Some(id),
        heard: Vec::new(),
    };
    critical_section::with(|cs| *NETSCAN.borrow(cs).borrow_mut() = Some(Box::new(scan)));
    ScanStart::Started
}

/// `CLIENTSCAN`: sends `text` with a fresh id and notes every repeat of it
/// for `secs`.
pub fn start_clientscan(secs: u32, text: &str) -> ScanStart {
    let now = state::now_ms();
    if let Some(left) = seconds_left(&CLIENTSCAN, now) {
        return ScanStart::Busy(left);
    }
    let Some(request) = super::current_request() else {
        return ScanStart::Failed;
    };
    let mut data = Data::default();
    if oximesh_mesh::payload::encode_text(text.as_bytes(), &mut data).is_err() {
        return ScanStart::Failed;
    }
    let reply_to = request.route.request_id();
    if reply_to != 0 {
        data.set_reply_id(reply_to);
    }
    let id = state::next_packet_id();
    let to = if request.to_us {
        request.from
    } else {
        u32::MAX
    };
    if !send(our_packet(
        to,
        request.channel,
        data,
        id,
        state::hop_limit(),
    )) {
        return ScanStart::Failed;
    }
    state::log(format_args!(
        "nexus: ClientScan initialized for ID !{id:08x} ({secs}s)"
    ));
    let scan = Scan {
        request,
        start_ms: now,
        duration_ms: secs * 1000,
        target_id: Some(id),
        heard: Vec::new(),
    };
    critical_section::with(|cs| *CLIENTSCAN.borrow(cs).borrow_mut() = Some(Box::new(scan)));
    ScanStart::Started
}

/// What the receive path knows about a frame, for the scans.
pub struct Frame {
    /// Header fields.
    pub from: u32,
    /// See `from`.
    pub id: u32,
    /// See `from`.
    pub hop_start: u8,
    /// See `from`.
    pub hop_limit: u8,
    /// See `from`.
    pub relay: u8,
    /// Signal.
    pub rssi: i16,
    /// See `rssi`.
    pub snr: f32,
    /// See `rssi`.
    pub frequency_error: f32,
}

impl Frame {
    fn heard(&self, delay_ms: u32) -> Heard {
        Heard {
            from: self.from,
            rssi: self.rssi.clamp(-128, 127) as i8,
            snr: self.snr,
            frequency_error: self.frequency_error,
            relay: self.relay,
            hop_start: self.hop_start,
            hop_limit: self.hop_limit,
            delay_ms,
        }
    }
}

/// Every frame off the air, duplicates too (C++ `sniffPacket`): repeats of
/// the CLIENTSCAN text.
pub fn sniff(frame: &Frame) {
    critical_section::with(|cs| {
        let mut slot = CLIENTSCAN.borrow(cs).borrow_mut();
        let Some(scan) = slot.as_mut() else {
            return;
        };
        if scan.target_id == Some(frame.id) {
            let delay = state::now_ms().wrapping_sub(scan.start_ms);
            let _ = scan.heard.push(frame.heard(delay));
        }
    });
}

/// A new decoded packet from another node: NETSCAN notes the sender of a
/// traceroute reply to its request (`reply_to`, the reply's request id),
/// keeping the strongest signal.
pub fn heard_packet(frame: &Frame, reply_to: Option<u32>) {
    if frame.from == 0 || frame.from == state::our_num() {
        return;
    }
    critical_section::with(|cs| {
        let mut slot = NETSCAN.borrow(cs).borrow_mut();
        let Some(scan) = slot.as_mut() else {
            return;
        };
        if reply_to.is_none() || reply_to != scan.target_id {
            return;
        }
        if let Some(known) = scan.heard.iter_mut().find(|h| h.from == frame.from) {
            if i8::try_from(frame.rssi).unwrap_or(i8::MIN) > known.rssi {
                known.rssi = frame.rssi.clamp(-128, 127) as i8;
                known.snr = frame.snr;
            }
        } else {
            let _ = scan.heard.push(frame.heard(0));
        }
    });
}

fn short_name(num: u32) -> Option<String<12>> {
    critical_section::with(|cs| {
        state::NODES
            .borrow(cs)
            .borrow()
            .iter()
            .find(|record| record.num.as_u32() == num && !record.user.short_name.is_empty())
            .and_then(|record| String::try_from(record.user.short_name.as_str()).ok())
    })
}

/// C++ CLIENTSCAN relay column: up to 5 short names ending in the byte.
fn relay_names(relay: u8) -> String<32> {
    let mut names: String<32> = String::new();
    critical_section::with(|cs| {
        let mut found = 0;
        for record in state::NODES.borrow(cs).borrow().iter() {
            if found == 5 {
                break;
            }
            if (record.num.as_u32() & 0xFF) as u8 == relay && !record.user.short_name.is_empty() {
                if found > 0 {
                    let _ = names.push(',');
                }
                let _ = names.push_str(record.user.short_name.as_str());
                found += 1;
            }
        }
    });
    let mut column = String::new();
    if names.is_empty() {
        let _ = write!(column, "*{relay:02x}");
    } else {
        let _ = write!(column, "{names}({relay:02x})");
    }
    column
}

/// Sends a report: one message when it fits, as C++; else paged.
fn answer(request: &Request, title: &str, header: &str, lines: &[String<64>]) {
    let total = header.len() + lines.iter().map(|line| line.len()).sum::<usize>();
    let mut response = Response::new();
    response.set_bare();
    if total <= MAX_BODY {
        let _ = response.write_str(header);
        for line in lines {
            let _ = response.write_str(line);
        }
    } else {
        response.start_report(title);
        let _ = response
            .report()
            .write_str(header.split_once('\n').map_or("", |(_, rest)| rest));
        for line in lines {
            let _ = response.report().write_str(line);
        }
    }
    super::deferred::deliver(request.route.clone(), &response);
}

pub(crate) fn answer_text(request: &Request, text: &str) {
    let mut response = Response::new();
    response.set_bare();
    let _ = response.write_str(text);
    super::deferred::deliver(request.route.clone(), &response);
}

fn finished(slot: &Mutex<RefCell<Option<Box<Scan>>>>, now: u32) -> Option<Box<Scan>> {
    critical_section::with(|cs| {
        let mut slot = slot.borrow(cs).borrow_mut();
        match slot.as_ref() {
            Some(scan) if now.wrapping_sub(scan.start_ms) > scan.duration_ms => slot.take(),
            _ => None,
        }
    })
}

/// Ends the scans whose time is up and sends their reports.
pub fn tick(now: u32) {
    if let Some(scan) = finished(&NETSCAN, now) {
        if scan.heard.is_empty() {
            answer_text(&scan.request, "OM NETSCAN: No direct neighbors heard.");
        } else {
            let mut header: String<48> = String::new();
            let _ = write!(
                header,
                "OM NETSCAN ({}):\nID,RSSI,SNR,FE,RY\n",
                scan.heard.len()
            );
            let mut lines: alloc::vec::Vec<String<64>> = alloc::vec::Vec::new();
            for heard in &scan.heard {
                let mut line = String::new();
                match short_name(heard.from) {
                    Some(name) => {
                        let _ = write!(line, "{name}");
                    }
                    None => {
                        let _ = write!(line, "{:08x}", heard.from);
                    }
                }
                let _ = writeln!(
                    line,
                    ",{},{:.1},{:.0},{:02x}",
                    heard.rssi,
                    oximesh_nexus::fixed::Fixed(heard.snr),
                    oximesh_nexus::fixed::Fixed(heard.frequency_error),
                    heard.relay
                );
                lines.push(line);
            }
            answer(&scan.request, "NETSCAN", &header, &lines);
        }
    }
    if let Some(scan) = finished(&CLIENTSCAN, now) {
        if scan.heard.is_empty() {
            answer_text(&scan.request, "OM CLIENTSCAN: No repeats heard.");
        } else {
            let mut header: String<64> = String::new();
            let _ = write!(
                header,
                "OM CLIENTSCAN (!{:08x}):\nRY,Delay,RSSI,H/S,SNR\n",
                scan.target_id.unwrap_or(0)
            );
            let mut lines: alloc::vec::Vec<String<64>> = alloc::vec::Vec::new();
            for heard in &scan.heard {
                let mut line = String::new();
                let _ = writeln!(
                    line,
                    "{},{}ms,{},{}/{},{:.1}",
                    relay_names(heard.relay),
                    heard.delay_ms,
                    heard.rssi,
                    heard.hop_start.saturating_sub(heard.hop_limit),
                    heard.hop_start,
                    oximesh_nexus::fixed::Fixed(heard.snr)
                );
                lines.push(line);
            }
            answer(&scan.request, "CLIENTSCAN", &header, &lines);
        }
    }
}

/// A `NOISE` / `FREQSCAN` request for the radio task.
pub struct NoiseJob {
    /// `FREQSCAN`: MHz and kHz to listen on.
    pub scan: Option<(f32, u16)>,
    /// Who asked.
    pub request: Request,
}

static NOISE: Mutex<RefCell<Slot<NoiseJob>>> = Mutex::new(RefCell::new(Slot::new()));
static NOISE_RUNNING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Queues a noise snapshot; false while one is waiting or running.
pub fn start_noise(scan: Option<(f32, u16)>) -> bool {
    let Some(request) = super::current_request() else {
        return false;
    };
    if NOISE_RUNNING.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return false;
    }
    critical_section::with(|cs| {
        NOISE
            .borrow(cs)
            .borrow_mut()
            .set(NoiseJob { scan, request })
    });
    true
}

/// The radio task takes the waiting snapshot.
pub fn take_noise() -> Option<NoiseJob> {
    critical_section::with(|cs| NOISE.borrow(cs).borrow_mut().take())
}

/// The radio task's result: 100 samples (`None`: timed out after
/// `retries`), the radio state name and the frequency and bandwidth used.
pub fn finish_noise(job: NoiseJob, samples: Option<&[i16]>, retries: u32, mhz: f32, khz: u32) {
    NOISE_RUNNING.store(false, core::sync::atomic::Ordering::Release);
    let mut text: String<200> = String::new();
    match samples {
        None => {
            let _ = write!(text, "OM: Noise Floor Error\nTimeout / Busy (R:{retries})");
        }
        Some(samples) => {
            let sum: i32 = samples.iter().map(|&s| i32::from(s)).sum();
            let min = samples.iter().copied().min().unwrap_or(0);
            let max = samples.iter().copied().max().unwrap_or(0);
            let mut raw: String<128> = String::new();
            for sample in samples.iter().step_by(4) {
                let _ = write!(raw, "{sample},");
            }
            if job.scan.is_some() {
                let _ = writeln!(
                    text,
                    "OM FREQSCAN ({mhz:.2}M):",
                    mhz = oximesh_nexus::fixed::Fixed(mhz)
                );
            }
            let _ = write!(
                text,
                "Noise (RX,R:{retries})\n{mhz:.2}M/{khz}k\n{raw}\nAvg:{:.1} Min:{min} Max:{max}",
                oximesh_nexus::fixed::Fixed(sum as f32 / samples.len().max(1) as f32),
                mhz = oximesh_nexus::fixed::Fixed(mhz)
            );
        }
    }
    answer_text(&job.request, &text);
}
