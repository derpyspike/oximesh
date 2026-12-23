// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `JC TRACE` / `JC PING` (C++ `NexusModule::jenTrace*`): one MeshCore TRACE
//! at a time, sent with a random tag. The receive path hands every TRACE it
//! hears to [`observe`]: ours collects hops until the endpoint copy comes
//! back, anyone else's raises a trace alert when `TRACEALERT` is on. The
//! answer (or the 60 s timeout) goes to whoever asked.

use core::cell::RefCell;

use crate::slot::Slot;
use core::fmt::Write as _;

use critical_section::Mutex;
use heapless::String;
use oximesh_meshcore::policy::FEATURE_TRACE_ALERT;
use oximesh_meshcore::FrameInfo;
use oximesh_nexus::Response;
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};

use super::Request;
use crate::state;

/// C++ `JEN_TRACE_TIMEOUT_MS`.
const TIMEOUT_MS: u32 = 60_000;
/// C++ `JenCoreCompanion::PSEUDO_NODE_NUM`: the "JenCore" node alerts come
/// from.
pub const PSEUDO_NODE_NUM: u32 = 0x4D43_0001;
const ALERT_MARKS: usize = 4;
const TEXT_LEN: usize = 200;

struct Trace {
    ping: bool,
    tag: u32,
    start_ms: u32,
    hash_size: u8,
    requested: u8,
    best_completed: u8,
    target: [u8; 4],
    request: Request,
    result: Option<String<TEXT_LEN>>,
}

static TRACE: Mutex<RefCell<Slot<Trace>>> = Mutex::new(RefCell::new(Slot::new()));
/// Recent alerts (tag, ms) and the next slot to overwrite.
struct Marks {
    list: [(u32, u32); ALERT_MARKS],
    next: usize,
}

static MARKS: Mutex<RefCell<Marks>> = Mutex::new(RefCell::new(Marks {
    list: [(0, 0); ALERT_MARKS],
    next: 0,
}));

/// C++ `TraceSummary`: tag, flags, the hash list asked for and the hops done.
struct Summary {
    tag: u32,
    hash_size: u8,
    requested: u8,
    completed: u8,
    endpoint: bool,
}

/// C++ `parseTraceSummary`.
fn summary(payload: &[u8], path_count: u8) -> Option<Summary> {
    const HEAD: usize = 9;
    if payload.len() < HEAD {
        return None;
    }
    let hash_size = 1u8 << (payload[8] & 0x03);
    let list = payload.len() - HEAD;
    if list == 0
        || !list.is_multiple_of(usize::from(hash_size))
        || list / usize::from(hash_size) > 255
    {
        return None;
    }
    Some(Summary {
        tag: u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]),
        hash_size,
        requested: (list / usize::from(hash_size)) as u8,
        completed: path_count,
        endpoint: usize::from(path_count) * usize::from(hash_size) >= list,
    })
}

/// A trace is waiting for its answer.
pub fn active() -> bool {
    critical_section::with(|cs| TRACE.borrow(cs).borrow().is_some())
}

/// C++ `startJenCoreTrace`: queues the TRACE (direct, empty SNR path) and
/// returns its tag.
pub fn start(ping: bool, hashes: &[u8], hash_size: u8, hops: u8) -> Option<u32> {
    let path_bytes = usize::from(hops) * usize::from(hash_size);
    let flags = match hash_size {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => return None,
    };
    if active() || hops == 0 || hops > 63 || path_bytes + 9 > 184 || hashes.len() < path_bytes {
        return None;
    }
    let request = super::current_request()?;
    let tag = loop {
        let tag = state::random_u32() & 0x7FFF_FFFF;
        if tag != 0 {
            break tag;
        }
    };
    let mut frame = [0u8; 11 + 175];
    frame[0] = (0x09 << 2) | 0x02;
    frame[2..6].copy_from_slice(&tag.to_le_bytes());
    frame[10] = flags;
    frame[11..11 + path_bytes].copy_from_slice(&hashes[..path_bytes]);
    if !crate::jencore::queue_own(&frame[..11 + path_bytes]) {
        return None;
    }
    let mut target = [0u8; 4];
    let n = usize::from(hash_size).min(4);
    target[..n].copy_from_slice(&hashes[..n]);
    let trace = Trace {
        ping,
        tag,
        start_ms: state::now_ms(),
        hash_size,
        requested: hops,
        best_completed: 0,
        target,
        request,
        result: None,
    };
    critical_section::with(|cs| TRACE.borrow(cs).borrow_mut().set(trace));
    state::log(format_args!(
        "nexus: OxiCore {} queued tag={tag:08x} size={hash_size} hops={hops}",
        if ping { "PING" } else { "TRACE" }
    ));
    Some(tag)
}

fn hex(bytes: &[u8]) -> String<16> {
    let mut text = String::new();
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// C++ `resolveJenCoreHash`: `ME`, a contact's `name(!hex)`, a discovered
/// repeater `R(!hex)`, else `!hex`.
fn resolve(hash: &[u8]) -> String<64> {
    let mut out = String::new();
    let hex = hex(hash);
    let (ours, neighbor) = crate::jencore::peek(|repeater| {
        repeater.map_or((false, false), |repeater| {
            let ours = repeater
                .identity
                .as_ref()
                .is_some_and(|identity| identity.public_key.starts_with(hash));
            let neighbor = repeater
                .neighbors()
                .iter()
                .any(|neighbor| neighbor.public_key.starts_with(hash));
            (ours, neighbor)
        })
    });
    if ours {
        let _ = out.push_str("ME");
    } else if let Some(name) = crate::jencore::contact_name(hash) {
        let _ = write!(out, "{name}(!{hex})");
    } else if neighbor {
        let _ = write!(out, "R(!{hex})");
    } else {
        let _ = write!(out, "!{hex}");
    }
    out
}

/// C++ `nexusCRDisplay`: the raw header CR as the 5..8 denominator.
fn cr_display(cr: Option<u8>) -> u8 {
    match cr.unwrap_or(0) {
        0 => 0,
        cr => cr + 4,
    }
}

/// What the radio knew about a TRACE frame.
pub struct Heard {
    /// SNR in dB.
    pub snr: f32,
    /// RSSI in dBm.
    pub rssi: i32,
    /// Frequency error in Hz.
    pub frequency_error: f32,
    /// Raw header coding rate.
    pub coding_rate: Option<u8>,
    /// The LoRa header said that the payload has no CRC.
    pub no_crc: bool,
}

/// C++ `formatJenCoreTraceResult`.
fn result(
    frame: &[u8],
    info: &FrameInfo,
    summary: &Summary,
    ping: bool,
    heard: &Heard,
    elapsed_ms: u32,
) -> String<TEXT_LEN> {
    let mut out: String<TEXT_LEN> = String::new();
    let payload = &frame[info.header_len..];
    let path_bytes = usize::from(info.path_hash_count) * usize::from(info.path_hash_size);
    let snrs = &frame[info.header_len - path_bytes..info.header_len];
    let seconds = elapsed_ms as f32 / 1000.0;
    let size = usize::from(summary.hash_size);
    if ping {
        let target = resolve(&payload[9..9 + size]);
        let hop = snrs.first().map_or(0.0, |&snr| f32::from(snr as i8) / 4.0);
        let _ = write!(
            out,
            "OM JC PING {target} OK ({seconds:.2}s) hop={hop:.1}dB snr={:.1} rssi={} FE:{:.0}Hz CR:{}",
            oximesh_nexus::fixed::Fixed(heard.snr),
            heard.rssi,
            oximesh_nexus::fixed::Fixed(heard.frequency_error),
            cr_display(heard.coding_rate), seconds = oximesh_nexus::fixed::Fixed(seconds), hop = oximesh_nexus::fixed::Fixed(hop)
        );
        return out;
    }
    let _ = writeln!(
        out,
        "OM JC TRACE tag={:08x} {}B ({seconds:.2}s) FE:{:.0}Hz CR:{}:",
        summary.tag,
        summary.hash_size,
        oximesh_nexus::fixed::Fixed(heard.frequency_error),
        cr_display(heard.coding_rate),
        seconds = oximesh_nexus::fixed::Fixed(seconds)
    );
    let hops = summary.completed.min(summary.requested);
    for i in 0..usize::from(hops) {
        let label = resolve(&payload[9 + i * size..9 + (i + 1) * size]);
        let snr = snrs.get(i).map_or(0.0, |&snr| f32::from(snr as i8) / 4.0);
        let _ = write!(
            out,
            "{}{label}({snr:.1})",
            if i > 0 { " > " } else { "" },
            snr = oximesh_nexus::fixed::Fixed(snr)
        );
    }
    let _ = write!(
        out,
        "{}ME({:.1}) [{hops}/{}] [{}dBm]",
        if hops > 0 { " > " } else { "" },
        oximesh_nexus::fixed::Fixed(heard.snr),
        summary.requested,
        heard.rssi
    );
    out
}

/// C++ `onJenCoreTrace`: every TRACE heard (ours or not, relayed or not).
pub fn observe(frame: &[u8], info: &FrameInfo, heard: &Heard) {
    let payload = &frame[info.header_len..];
    let Some(summary) = summary(payload, info.path_hash_count) else {
        return;
    };
    let now = state::now_ms();
    let ours = critical_section::with(|cs| {
        let mut slot = TRACE.borrow(cs).borrow_mut();
        let Some(trace) = slot.as_mut().filter(|trace| trace.tag == summary.tag) else {
            return false;
        };
        trace.best_completed = trace.best_completed.max(summary.completed);
        if summary.endpoint && trace.result.is_none() {
            let elapsed = now.wrapping_sub(trace.start_ms);
            trace.result = Some(result(frame, info, &summary, trace.ping, heard, elapsed));
        }
        true
    });
    if ours || !crate::jencore::policy().has(FEATURE_TRACE_ALERT) {
        return;
    }
    // One alert per tag per 10 s: a trace re-heard at every hop is one event.
    let fresh = critical_section::with(|cs| {
        let mut marks = MARKS.borrow(cs).borrow_mut();
        let Marks { list, next } = &mut *marks;
        if list
            .iter()
            .any(|&(tag, at)| tag != 0 && tag == summary.tag && now.wrapping_sub(at) < 10_000)
        {
            return false;
        }
        list[*next] = (summary.tag, now);
        *next = (*next + 1) % ALERT_MARKS;
        true
    });
    if !fresh {
        return;
    }
    let mut text: String<TEXT_LEN> = String::new();
    let _ = write!(
        text,
        "{} JC {} tag={:08x} {}/{} hops {}B snr={:.1} fe={:.0} cr={} path=",
        if summary.endpoint { "✅" } else { "📡" },
        if summary.requested <= 1 {
            "PING"
        } else {
            "TRACE"
        },
        summary.tag,
        summary.completed,
        summary.requested,
        summary.hash_size,
        oximesh_nexus::fixed::Fixed(heard.snr),
        oximesh_nexus::fixed::Fixed(heard.frequency_error),
        cr_display(heard.coding_rate)
    );
    let size = usize::from(summary.hash_size);
    for i in 0..usize::from(summary.requested) {
        let label = resolve(&payload[9 + i * size..9 + (i + 1) * size]);
        let _ = write!(text, "{}{label}", if i > 0 { ">" } else { "" });
    }
    phone_text(&text);
}

/// C++ `injectLocalNexusText`: a text for the phone on the first Nexus
/// channel, from the JenCore pseudo node; never sent on air.
fn phone_text(text: &str) {
    let Some(channel) = super::first_nexus_channel() else {
        return;
    };
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    data.set_payload(heapless::Vec::from_slice(text.as_bytes()).unwrap_or_default());
    data.set_bitfield(0);
    let packet = MeshPacket {
        r#from: PSEUDO_NODE_NUM,
        r#to: u32::MAX,
        r#id: state::next_packet_id(),
        r#channel,
        r#hop_start: 1,
        r#hop_limit: 0,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    state::queue_phone_packet(packet);
}

/// C++ `serviceJenCoreTrace`: the answer, or the timeout.
pub fn tick(now: u32) {
    let done = critical_section::with(|cs| {
        let mut slot = TRACE.borrow(cs).borrow_mut();
        let trace = slot.as_mut()?;
        if let Some(text) = trace.result.take() {
            let request = trace.request.clone();
            slot.take();
            return Some((request, text));
        }
        if now.wrapping_sub(trace.start_ms) < TIMEOUT_MS {
            return None;
        }
        let trace = slot.take()?;
        let mut text: String<TEXT_LEN> = String::new();
        let secs = TIMEOUT_MS / 1000;
        if trace.ping {
            let target = resolve(&trace.target[..usize::from(trace.hash_size).min(4)]);
            let _ = write!(text, "OM JC PING {target}: no response in {secs}s");
        } else if trace.best_completed > 0 {
            let _ = write!(
                text,
                "OM JC TRACE tag={:08x}: heard {}/{} hops, no endpoint in {secs}s",
                trace.tag, trace.best_completed, trace.requested
            );
        } else {
            let _ = write!(
                text,
                "OM JC TRACE tag={:08x}: no trace heard in {secs}s",
                trace.tag
            );
        }
        Some((trace.request, text))
    });
    if let Some((request, text)) = done {
        let mut response = Response::new();
        response.set_bare();
        let _ = response.write_str(&text);
        super::deferred::deliver(request.route, &response);
    }
}
