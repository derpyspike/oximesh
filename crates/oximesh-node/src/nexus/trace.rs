// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `TRACE`: a traceroute whose result answers the command, as C++
//! `TraceRouteModule::startTraceRoute` with `onNexusTraceResult`.

use core::cell::RefCell;

use crate::slot::Slot;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicU32, Ordering};

use critical_section::Mutex;
use heapless::String;
use oximesh_mesh::PacketHeader;
use oximesh_nexus::context::TraceStart;
use oximesh_nexus::{NexusContext, Response};
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum, RouteDiscovery};

use super::{NodeContext, Request};
use crate::state;

/// C++ `TraceRouteModule::cooldownMs`.
const COOLDOWN_MS: u32 = 15_000;
/// C++ TRACE watchdog.
const TIMEOUT_MS: u32 = 100_000;
/// C++ `NEXUS_MAX_REPLY` holds 199 bytes of text.
const MAX_REPLY: usize = 199;
/// Unknown SNR on the wire (C++ `INT8_MIN`).
const UNKNOWN_SNR: i8 = oximesh_mesh::payload::UNKNOWN_SNR;

struct Job {
    target: u32,
    /// Our traceroute request's packet id: only its answer ends the trace.
    id: u32,
    start_ms: u32,
    request: Request,
}

static JOB: Mutex<RefCell<Slot<Job>>> = Mutex::new(RefCell::new(Slot::new()));
/// When the last trace started (0: never).
static LAST_START_MS: AtomicU32 = AtomicU32::new(0);

/// A trace is waiting for its result.
pub fn active() -> bool {
    critical_section::with(|cs| JOB.borrow(cs).borrow().is_some())
}

/// Starts a trace to `target` answering the current request; with `pin`
/// (TRACESF) the request and its retransmissions go out as it says.
pub fn start(target: u32, pin: Option<crate::split_tx::Pin>) -> TraceStart {
    if active() {
        return TraceStart::Busy;
    }
    let now = state::now_ms();
    let last = LAST_START_MS.load(Ordering::Relaxed);
    if target == 0
        || target == u32::MAX
        || target == state::our_num()
        || !state::tx_enabled()
        || (last != 0 && now.wrapping_sub(last) < COOLDOWN_MS)
    {
        return TraceStart::Failed;
    }
    let Some(request) = super::current_request() else {
        return TraceStart::Failed;
    };
    let mut data = Data::default();
    if oximesh_mesh::payload::encode_route_discovery(&RouteDiscovery::default(), &mut data).is_err()
    {
        return TraceStart::Failed;
    }
    data.set_want_response(true);
    let mut packet = MeshPacket::default();
    packet.set_to(target).set_channel(0).set_want_ack(true);
    packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
    // Our own id, so the answer can be told from other traces' answers.
    let id = state::next_packet_id();
    packet.set_id(id);
    if let Some(pin) = pin {
        // Queued but not sent yet: pin it before the radio picks it up.
        crate::split_tx::pin(id, pin);
    }
    if state::RADIO_COMMANDS
        .try_send(state::RadioCommand::SendPacket(packet))
        .is_err()
    {
        return TraceStart::Failed;
    }
    LAST_START_MS.store(now.max(1), Ordering::Relaxed);
    critical_section::with(|cs| {
        JOB.borrow(cs).borrow_mut().set(Job {
            target,
            id,
            start_ms: now,
            request,
        });
    });
    TraceStart::Started
}

/// The 100 s watchdog.
pub fn tick(now: u32) {
    let expired = critical_section::with(|cs| {
        let mut job = JOB.borrow(cs).borrow_mut();
        match job.as_ref() {
            Some(running) if now.wrapping_sub(running.start_ms) >= TIMEOUT_MS => job.take(),
            _ => None,
        }
    });
    if let Some(job) = expired {
        answer(&job.request, "OM: Trace Timeout (100s)");
    }
}

/// A traceroute addressed to us: when it is the target's answer, the route
/// is the reply.
#[inline(never)]
pub fn on_packet(
    header: &PacketHeader,
    data: &Data,
    snr_q4: i16,
    rssi_dbm: i16,
    frequency_error_hz: Option<i32>,
) {
    if data.portnum != PortNum::TracerouteApp || header.to.as_u32() != state::our_num() {
        return;
    }
    let is_response = data.request_id != 0;
    // A route that does not decode leaves the trace running: the watchdog
    // still answers the command.
    let Ok(mut route) = oximesh_mesh::payload::decode_route_discovery(data) else {
        return;
    };
    let job = critical_section::with(|cs| {
        let mut job = JOB.borrow(cs).borrow_mut();
        // Only the target's answer to our own request ends the trace, not
        // the answer to a trace the phone app sent it meanwhile.
        let answers = job.as_ref().is_some_and(|running| {
            is_response && header.from.as_u32() == running.target && data.request_id == running.id
        });
        if answers {
            job.take()
        } else {
            None
        }
    });
    let Some(job) = job else {
        return;
    };
    // C++ fills the unknown hops and adds our SNR before reading the route.
    let (start, limit) = (header.hop_start.as_u8(), header.hop_limit.as_u8());
    let hops = (start != 0 && start >= limit).then(|| start - limit);
    oximesh_mesh::payload::add_trace_hop(&mut route, !is_response, hops, None, snr_q4);

    let mut reply = String::<600>::new();
    let elapsed = state::now_ms().wrapping_sub(job.start_ms) as f32 / 1_000.0;
    let _ = writeln!(
        reply,
        "OM TRACE ({elapsed:.2}s):",
        elapsed = oximesh_nexus::fixed::Fixed(elapsed)
    );
    write_result(&mut reply, &route, job.target);
    let _ = reply.push('\n');
    cut(&mut reply, MAX_REPLY);
    let _ = write!(
        reply,
        "[Last: {}dBm, {:.2}Hz]",
        rssi_dbm,
        oximesh_nexus::fixed::Fixed(frequency_error_hz.unwrap_or(0) as f32)
    );
    cut(&mut reply, MAX_REPLY);
    answer(&job.request, &reply);
}

fn cut(text: &mut String<600>, max: usize) {
    if text.len() > max {
        let end = (0..=max)
            .rev()
            .find(|&end| text.is_char_boundary(end))
            .unwrap_or(0);
        text.truncate(end);
    }
}

/// C++ `TraceRouteModule::getNodeName`.
fn node_name(num: u32, out: &mut String<600>) {
    let mut name = String::<40>::new();
    if num == state::our_num() {
        // Our own record is not in the NodeDB walk.
        let user = state::our_user();
        let pick = if user.short_name.is_empty() {
            user.long_name.as_str()
        } else {
            user.short_name.as_str()
        };
        let _ = name.push_str(pick);
    }
    NodeContext.visit_nodes(&mut |node| {
        if node.num == num && name.is_empty() {
            let pick = if node.short_name.is_empty() {
                node.long_name.as_str()
            } else {
                node.short_name.as_str()
            };
            let _ = name.push_str(pick);
        }
    });
    if name.is_empty() {
        let _ = write!(out, "0x{num:08x}");
    } else {
        let _ = out.push_str(&name);
    }
}

/// A hop's SNR; C++ hides unknown ones, and 0.0 too except on the last
/// hop (`end`).
fn snr_suffix(snr: Option<&i8>, end: bool, out: &mut String<600>) {
    if let Some(&snr) = snr.filter(|&&snr| snr != UNKNOWN_SNR && (end || snr != 0)) {
        let _ = write!(
            out,
            "({:.1}dB)",
            oximesh_nexus::fixed::Fixed(f32::from(snr) / 4.0)
        );
    }
}

/// The C++ result text: the way out, then the way back.
fn write_result(out: &mut String<600>, route: &RouteDiscovery, target: u32) {
    let us = state::our_num();
    node_name(us, out);
    for (index, &node) in route.route.iter().enumerate() {
        let _ = out.push_str(" > ");
        node_name(node, out);
        snr_suffix(route.snr_towards.get(index), false, out);
    }
    let _ = out.push_str(" > ");
    node_name(target, out);
    if route.route.is_empty() {
        snr_suffix(route.snr_towards.first(), true, out);
    } else {
        snr_suffix(route.snr_towards.last(), true, out);
    }
    let _ = out.push('\n');

    node_name(target, out);
    for index in (0..route.route_back.len()).rev() {
        let _ = out.push_str(" > ");
        node_name(route.route_back[index], out);
        snr_suffix(route.snr_back.get(index), false, out);
    }
    let _ = out.push_str(" > ");
    node_name(us, out);
    if route.route_back.is_empty() {
        snr_suffix(route.snr_back.first(), true, out);
    } else {
        snr_suffix(route.snr_back.last(), true, out);
    }
}

fn answer(request: &Request, text: &str) {
    let mut response = Response::new();
    response.set_bare();
    let _ = response.write_str(text);
    super::deferred::deliver(request.route.clone(), &response);
}
