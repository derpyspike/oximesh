// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus command ingress and reply plumbing.
//!
//! The command engine lives in `oximesh-nexus`; this module only connects it to
//! the firmware. Phone commands are recognized as `/nexus-local ...` (and the
//! `/jent`, `/jentastic` roots), run with [`Origin::Local`], and answered with
//! text packets so the phone app shows them in the message view.

pub mod alerts;
pub mod automation;
#[cfg(feature = "cmd-full-config-dump")]
pub mod config_dump;
pub mod context;
pub mod deferred;
pub mod jctrace;
pub mod paging;
pub mod ping;
pub mod reply;
pub mod scan;
pub mod security;
pub mod trace;

use core::cell::RefCell;

use crate::slot::Slot;

use critical_section::Mutex;
use oximesh_nexus::{commands, CommandTable, Origin, Response};
use oximesh_proto::meshtastic::{MeshPacket, MeshPacket_, PortNum};

pub use context::NodeContext;

/// The command packet being answered (C++ `mp`): sender, channel, DM to
/// us, and where the reply goes, for commands that answer the requester
/// (`DMTEST`, `SENDPOS`) or answer later (macro sequences).
#[derive(Clone)]
pub struct Request {
    /// Sender.
    pub from: u32,
    /// Channel slot it came on.
    pub channel: u8,
    /// A DM to us, not a broadcast.
    pub to_us: bool,
    /// `R`/`REDIRECT`'s stand-in for `to_us`: what nested commands see as
    /// the DM flag (C++ mock packet). Targeting keeps the real `to_us`.
    pub redirected_to_us: Option<bool>,
    /// Phone or mesh.
    pub origin: Origin,
    /// Where replies go.
    pub route: deferred::Route,
    /// The packet's signature (`CHECKSIG`).
    pub signature: oximesh_nexus::context::RequestSignature,
}

static REQUEST: Mutex<RefCell<Slot<Request>>> = Mutex::new(RefCell::new(Slot::new()));

/// Records the command packet before a dispatch.
pub fn set_request(request: Request) {
    critical_section::with(|cs| REQUEST.borrow(cs).borrow_mut().set(request));
}

/// The recorded command packet.
pub fn current_request() -> Option<Request> {
    critical_section::with(|cs| REQUEST.borrow(cs).borrow().as_ref().cloned())
}

/// C++ `findFirstNexusChannel`: the lowest slot that is a Nexus channel,
/// else the primary channel.
pub fn first_nexus_channel() -> Option<u8> {
    nexus_channel().or(Some(crate::state::primary_channel_index() as u8))
}

/// The lowest slot that is a Nexus channel, with no fallback.
fn nexus_channel() -> Option<u8> {
    (0..8u8).find(|&index| crate::state::is_nexus_channel(usize::from(index)))
}

/// `R`/`REDIRECT`: the nested command's sender, channel and DM flag.
pub fn redirect_request(from: u32, channel: u8, to_us: bool) {
    critical_section::with(|cs| {
        if let Some(request) = REQUEST.borrow(cs).borrow_mut().as_mut() {
            request.from = from;
            request.channel = channel;
            request.redirected_to_us = Some(to_us);
        }
    });
}

/// Sender, channel and DM flag of the recorded command packet.
pub fn request() -> (u32, u8, bool) {
    current_request().map_or((0, 0, false), |request| {
        (
            request.from,
            request.channel,
            request.redirected_to_us.unwrap_or(request.to_us),
        )
    })
}

/// The command packet really was a DM to us, whatever `R DM` made of it.
pub fn request_dm() -> bool {
    current_request().is_some_and(|request| request.to_us)
}

/// Handles a Nexus command from the phone or another local interface.
///
/// Returns `None` when the text is not a Nexus invocation, so the caller can
/// continue with normal text handling. A returned response must be sent back to
/// the same phone session.
pub fn handle_phone_packet(packet: &MeshPacket) -> Option<Response> {
    let text = decoded_text(packet)?;
    let invocation = oximesh_nexus::invocation::parse(text)?;

    // Only the local interface prefix executes on this node. A plain
    // `/nexus`/`/jent` from the phone is a normal mesh broadcast: let it reach
    // the radio so other nodes can execute (and relay) it.
    if !matches!(invocation.target, oximesh_nexus::Target::Local) {
        return None;
    }

    let table = CommandTable::new(commands::COMMANDS);
    let mut context = NodeContext;
    let mut response = Response::new();
    set_request(Request {
        from: packet.from,
        channel: packet.channel,
        to_us: packet.to == crate::state::our_num(),
        redirected_to_us: None,
        origin: Origin::Local,
        route: deferred::Route::Phone(deferred::PhoneRoute::of(packet)),
        signature: Default::default(),
    });
    let _ = table.dispatch(&invocation, Origin::Local, &mut context, &mut response);
    Some(response)
}

/// A command line as it may go to the log: cut after the first word that
/// sets a secret (a password, PSK or key), so `JC ADMIN PW hunter2` logs as
/// `JC ADMIN PW` and the second value as true.
pub fn loggable(line: &str) -> (&str, bool) {
    let mut end = 0;
    for word in line.split(' ') {
        end += word.len();
        let upper = |needle: &str| {
            word.len() >= needle.len()
                && word
                    .as_bytes()
                    .windows(needle.len())
                    .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
        };
        let secret = word.eq_ignore_ascii_case("PW")
            || word.eq_ignore_ascii_case("ADD")
            || upper("PASSWORD")
            || upper("PSK")
            || upper("KEY");
        if secret {
            return (&line[..end], end < line.trim_end().len());
        }
        end += 1;
    }
    (line, false)
}

#[cfg(test)]
mod loggable_tests {
    #[test]
    fn secrets_stay_out_of_the_log() {
        use super::loggable;
        assert_eq!(loggable("JC ADMIN PW hunter2"), ("JC ADMIN PW", true));
        assert_eq!(
            loggable("set guest.password abc"),
            ("set guest.password", true)
        );
        assert_eq!(loggable("password abc"), ("password", true));
        assert_eq!(
            loggable("JC CHANNELS ADD Gondor AAAA"),
            ("JC CHANNELS ADD", true)
        );
        assert_eq!(loggable("SETCHPSK 1 AAAA"), ("SETCHPSK", true));
        assert_eq!(loggable("SETPWR 22"), ("SETPWR 22", false));
        assert_eq!(loggable("NODES"), ("NODES", false));
    }
}

/// A command line from the MeshCore app's CLI (`RUN_CLI_COMMAND`), run as
/// a local Nexus command: `TIER`, or `/nexus-local TIER`. `None` when Nexus
/// has no such command. A reply that waits for storage goes to the log; the
/// app gets the immediate one.
pub fn run_cli(line: &str) -> Option<Response> {
    run_line(line, deferred::Route::Log)
}

/// Runs `line` as a local command, with or without its root. What comes
/// later goes to `late`. `None` when Nexus has no such command.
#[inline(never)]
pub fn run_line(line: &str, late: deferred::Route) -> Option<Response> {
    let mut text = heapless::String::<256>::new();
    if oximesh_nexus::invocation::parse(line).is_none() {
        text.push_str("/nexus-local ").ok()?;
    }
    text.push_str(line).ok()?;
    let invocation = oximesh_nexus::invocation::parse(&text)?;
    if !matches!(invocation.target, oximesh_nexus::Target::Local) {
        return None;
    }
    let table = CommandTable::new(commands::COMMANDS);
    let mut response = Response::new();
    set_request(Request {
        from: crate::state::our_num(),
        channel: 0,
        to_us: true,
        redirected_to_us: None,
        origin: Origin::Local,
        route: late.clone(),
        signature: Default::default(),
    });
    let result = table.dispatch(&invocation, Origin::Local, &mut NodeContext, &mut response);
    if matches!(result, Err(oximesh_nexus::CommandError::UnknownCommand)) {
        return None;
    }
    if let Some(job) = response.deferred().cloned() {
        deferred::wait(job, late);
    }
    Some(response)
}

/// C++ DM forwarding (`DMF ON`): a text DM to us that is not a console
/// command goes to the first trusted Nexus channel as an `FWDM` report with
/// the hops, relay, SNR and RSSI. Long reports are paged, as C++.
pub fn forward_dm(header: &oximesh_mesh::PacketHeader, text: &[u8], snr_q4: i16, rssi: i16) {
    use core::fmt::Write as _;
    let enabled = crate::state::with_nexus_vault(|vault| {
        vault.u8(oximesh_store::nexus_vault::fields::DM_FORWARD) != 0
    });
    let Ok(text) = core::str::from_utf8(text) else {
        return;
    };
    if !enabled || oximesh_nexus::invocation::parse(text).is_some() {
        return;
    }
    // Only to a Nexus channel: without one C++ drops the forward, and the
    // primary channel is often public (review H-07).
    let Some(channel) = nexus_channel() else {
        return;
    };
    let (start, limit) = (header.hop_start.as_u8(), header.hop_limit.as_u8());
    let hops = start.saturating_sub(limit);
    let mut relay = heapless::String::<12>::new();
    if hops > 0 {
        let _ = write!(relay, "*{:02x}", header.relay_node);
    } else {
        let _ = relay.push_str("None");
    }
    let message = &text[..oximesh_nexus::response::floor_char_boundary_pub(text, 100)];
    let mut report = heapless::String::<512>::new();
    let _ = write!(
        report,
        "OM FWDM [!{:08x}]:\nMsg:{message}\nHops:{hops}/{start} RY:{relay}\nSNR:{:.2} RSSI:{rssi}",
        header.from.as_u32(),
        oximesh_nexus::fixed::Fixed(f32::from(snr_q4) / 4.0)
    );
    let report = &report[..oximesh_nexus::response::floor_char_boundary_pub(&report, 199)];
    if report.len() > 199 - 10 {
        let mut response = Response::new();
        response.start_report("Forwarded DM");
        let _ = response.report().write_str(report);
        for page in response.pages(oximesh_nexus::Signature::Unsigned) {
            context::send_broadcast_text(channel, &page);
        }
    } else {
        context::send_broadcast_text(channel, report);
    }
}

fn decoded_text(packet: &MeshPacket) -> Option<&str> {
    let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
        return None;
    };
    if data.portnum != PortNum::TextMessageApp {
        return None;
    }
    core::str::from_utf8(data.payload.as_slice()).ok()
}

#[cfg(test)]
mod tests {
    use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};

    use super::handle_phone_packet;

    /// True when the reply or the report contains `text`.
    fn says(response: &oximesh_nexus::Response, text: &str) -> bool {
        response.reply().contains(text) || response.report_text().contains(text)
    }

    fn text_packet(text: &str) -> MeshPacket {
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.set_payload(heapless::Vec::from_slice(text.as_bytes()).unwrap());
        let mut packet = MeshPacket {
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        };
        packet.set_id(1).set_channel(0);
        packet
    }

    #[test]
    fn recognizes_nexus_roots_and_answers_locally() {
        let response = handle_phone_packet(&text_packet("/nexus-local INFO")).unwrap();
        assert!(says(&response, "OM INFO:"));

        let response = handle_phone_packet(&text_packet("/jent-local TIER STATUS")).unwrap();
        assert!(says(&response, "OM: Unknown command 'TIER STATUS'"));

        let response = handle_phone_packet(&text_packet("/jentastic-local VERSION")).unwrap();
        assert!(says(&response, "OM VERSION: "));
        assert!(says(&response, crate::FIRMWARE_VERSION));

        // A plain /nexus command is a mesh broadcast, not a local command.
        assert!(handle_phone_packet(&text_packet("/nexus INFO")).is_none());
        assert!(handle_phone_packet(&text_packet("/jent TIER STATUS")).is_none());
    }

    #[test]
    fn ignores_plain_text_and_non_text_packets() {
        assert!(handle_phone_packet(&text_packet("hello mesh")).is_none());

        let packet = MeshPacket {
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(Data::default())),
            ..MeshPacket::default()
        };
        assert!(handle_phone_packet(&packet).is_none());
    }

    #[test]
    fn help_lists_the_command_table() {
        let response = handle_phone_packet(&text_packet("/nexus-local HELP")).unwrap();
        for expected in ["INFO", "TIER", "FIREWALL", "SAVE"] {
            assert!(says(&response, expected));
        }
    }
}
