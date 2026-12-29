// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Sending from the console, with the C++ texts: `TEXT`, `TEXTC`, `DM`,
//! `DMTEST`, `DM-FORWARD`/`DMF`, `SENDSTATUS`, `STATUSPS`, `SENDPOS` and
//! `SENDNODE`/`SENDMYNODE` (`SN`, `SMN`, `SMI` with C/H/M flags).

use core::fmt::Write as _;

use heapless::String;
use oximesh_store::nexus_vault::fields;

use crate::args::{int, skip_token, strtol};
use crate::commands::channels::{channel_name, find_channel_by_name_or_index};
use crate::commands::node_lists::find_node;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};

command!(
    TEXT,
    ["TEXT"],
    Text,
    "TEXT <message>",
    "Broadcast a text on channel 0",
    text
);
command!(
    TEXTC,
    ["TEXTC"],
    Text,
    "TEXTC <ch> <message>",
    "Broadcast a text on a channel",
    text_channel
);
command!(
    TEXTSF,
    ["TEXTSF"],
    Text,
    "TEXTSF <sf> <msg>",
    "TEXT sent at <sf>",
    text_sf
);
command!(
    TEXTCSF,
    ["TEXTCSF"],
    Text,
    "TEXTCSF <sf> <ch> <msg>",
    "TEXTC sent at <sf>",
    text_channel_sf
);
command!(
    DM,
    ["DM"],
    Text,
    "DM <!id|name> <message>",
    "Send a direct message",
    direct_message
);
command!(
    DMTEST,
    ["DMTEST"],
    Text,
    "DMTEST",
    "Send a test DM back to the requester",
    dm_test
);
command!(
    DMF,
    ["DM-FORWARD", "DMFORWARD", "DMF"],
    Text,
    "DMF [ON|OFF]",
    "Forward DMs to the Nexus channel",
    dm_forward
);
command!(
    SENDSTATUS,
    ["SENDSTATUS"],
    Text,
    "SENDSTATUS <text>",
    "Broadcast a status message",
    send_status
);
command!(
    STATUSPS,
    ["STATUSPS"],
    Text,
    "STATUSPS [<top N>]",
    "Broadcast the busiest ports as a status message",
    status_ps
);
command!(
    SENDPOS,
    ["SENDPOS"],
    Text,
    "SENDPOS",
    "Send our position to the requester",
    send_position
);
command!(
    SENDNODE,
    [
        "SENDMYNODE*",
        "SENDMYINFO*",
        "SENDNODE*",
        "SMN*",
        "SMI*",
        "SN*"
    ],
    Text,
    "SN[C][H][M] [<ch>] [<limit> <start>] <node>",
    "Broadcast a node's NodeInfo for it (C channel, H hops, M OK-to-MQTT); SMN for ours",
    send_node
);

/// C++ text payloads hold 233 bytes.
const MAX_TEXT: usize = 233;

fn args<'a>(invocation: &Invocation<'a>) -> &'a str {
    invocation.args.trim_start_matches(' ')
}

fn payload(text: &str) -> &str {
    &text[..floor_char_boundary(text, MAX_TEXT)]
}

fn text(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let message = args(invocation);
    if message.is_empty() {
        return Err(CommandError::Usage);
    }
    if tx_off(context, out) {
        return Ok(());
    }
    context.send_text(0xFFFF_FFFF, 0, payload(message), false);
    write!(out, "OM: Text sent to Ch 0")?;
    Ok(())
}

/// Answers "Not sent" with the reason when the radio can't send (C++
/// `sendFailure`).
fn tx_off(context: &dyn NexusContext, out: &mut Response) -> bool {
    let reason = context.tx_blocked();
    if let Some(reason) = reason {
        let _ = write!(out, "OM: Not sent: {reason}");
    }
    reason.is_some()
}

fn text_channel(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        return Err(CommandError::Usage);
    }
    let (channel, message) = find_channel_by_name_or_index(context, text);
    let Some(channel) = channel else {
        write!(out, "OM: Invalid channel")?;
        return Ok(());
    };
    if message.is_empty() {
        write!(out, "OM: Empty message")?;
        return Ok(());
    }
    if tx_off(context, out) {
        return Ok(());
    }
    context.send_text(0xFFFF_FFFF, channel, payload(message), false);
    write!(
        out,
        "OM: Text sent to Ch {channel} ({})",
        channel_name(context, channel)
    )?;
    Ok(())
}

/// `TEXTSF <sf> <msg>`: like TEXT (Ch 0), sent at <sf> (Nexus 2.8.301).
fn text_sf(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++ only matches "TEXTSF " with its space.
    if !invocation.line.contains(' ') {
        return Err(CommandError::Usage);
    }
    let (sf, rest) = strtol(args(invocation));
    match sf {
        Some(sf) if rest.is_empty() || rest.starts_with(' ') => {
            send_text_on_sf(context, out, sf, 0, rest)
        }
        _ => {
            write!(out, "OM: Usage TEXTSF <sf> <msg>")?;
            Ok(())
        }
    }
}

/// `TEXTCSF <sf> <ch> <msg>`: like TEXTC, sent at <sf>.
fn text_channel_sf(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.line.contains(' ') {
        return Err(CommandError::Usage);
    }
    let (sf, rest) = strtol(args(invocation));
    let Some(sf) = sf.filter(|_| rest.starts_with(' ')) else {
        write!(out, "OM: Usage TEXTCSF <sf> <ch> <msg>")?;
        return Ok(());
    };
    let (channel, message) = find_channel_by_name_or_index(context, &rest[1..]);
    let Some(channel) = channel else {
        write!(out, "OM: Invalid channel")?;
        return Ok(());
    };
    send_text_on_sf(context, out, sf, channel, message)
}

/// C++ `sendTextOnSf`: a broadcast text on `channel` at `sf`, this packet
/// only (frequency, bandwidth and CR unchanged), with the sync word and
/// power of the Meshtastic tier on that SF. Pinned: TIER leaves its SF.
fn send_text_on_sf(
    context: &mut dyn NexusContext,
    out: &mut Response,
    sf: i64,
    channel: u8,
    message: &str,
) -> Result<(), CommandError> {
    // SX126x, LR11x0 and LR2021 all go down to SF5 (C++: 6 on RF95 only).
    let sf = u8::try_from(sf).unwrap_or(0);
    if !(5..=12).contains(&sf) {
        write!(out, "OM: SF must be 5-12 on this radio")?;
        return Ok(());
    }
    let message = message.trim_start_matches(' ');
    if message.is_empty() {
        write!(out, "OM: Empty message")?;
        return Ok(());
    }
    let mut tier = [0u8; oximesh_hybrid::multi_sf::CONFIG_LEN];
    context.with_vault(&mut |vault| tier.copy_from_slice(vault.bytes(fields::MULTI_SF)));
    let home_sf = context.tier_link().0;
    let (heard, pin) = crate::commands::trace::meshtastic_tx_for_sf(
        &oximesh_hybrid::multi_sf::MultiSfConfig::decode(&tier),
        home_sf,
        sf,
    );
    if tx_off(context, out) {
        return Ok(());
    }
    if !context.send_text_pinned(0xFFFF_FFFF, channel, payload(message), pin) {
        write!(out, "OM: Text not sent: radio queue full, try again.")?;
        return Ok(());
    }
    write!(
        out,
        "OM: Text sent on SF{sf} to Ch {channel} ({})",
        channel_name(context, channel)
    )?;
    if sf == home_sf {
        write!(out, " (same as main SF)")?;
    }
    if !heard {
        write!(out, "\nnote: no Meshtastic tier on that SF, main syncword")?;
    }
    Ok(())
}

fn direct_message(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        return Err(CommandError::Usage);
    }
    let target = find_node(context, text);
    let message = skip_token(text);
    if target == 0 || message.is_empty() {
        write!(out, "OM: Usage DM !id|name message")?;
        return Ok(());
    }
    if tx_off(context, out) {
        return Ok(());
    }
    context.send_text(target, 0, payload(message), true);
    write!(out, "OM: DM sent to !{target:08x}")?;
    Ok(())
}

fn dm_test(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !args(invocation).is_empty() {
        return Err(CommandError::Usage);
    }
    let requester = context.requester();
    let mut has_key = false;
    context.visit_nodes(&mut |node| {
        if node.num == requester && node.public_key.is_some() {
            has_key = true;
        }
    });
    if tx_off(context, out) {
        return Ok(());
    }
    if has_key {
        context.send_text(requester, 0, "OM: Hello World (DM Test)", false);
        write!(out, "OM: DM Test sent to !{requester:08x}")?;
    } else {
        write!(
            out,
            "OM: DMTEST Error - !{requester:08x} Public Key missing"
        )?;
    }
    Ok(())
}

fn dm_forward(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        let mut on = false;
        context.with_vault(&mut |vault| on = vault.u8(fields::DM_FORWARD) != 0);
        write!(
            out,
            "OM DM Forwarding: {}",
            if on { "ENABLED" } else { "DISABLED" }
        )?;
        return Ok(());
    }
    let Some(on) = crate::args::on_off(out, text) else {
        return Ok(());
    };
    context.with_vault(&mut |vault| vault.set_u8(fields::DM_FORWARD, u8::from(on)));
    write!(
        out,
        "OM: DM Forwarding set to {}",
        if on { "ON" } else { "OFF" }
    )?;
    Ok(())
}

fn send_status(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        return Err(CommandError::Usage);
    }
    if tx_off(context, out) {
        return Ok(());
    }
    // `StatusMessage.status` holds 79 bytes.
    let sent = &text[..crate::response::floor_char_boundary(text, 79)];
    context.send_status(sent, 0);
    write!(out, "OM: Status sent ({} chars)", sent.len())?;
    Ok(())
}

/// C++ port names for `STATUSPS`.
const PORT_NAMES: [&str; 32] = [
    "TEXT", "POS", "INFO", "TELE", "NEIG", "ADM", "TRCE", "S&F", "RPLY", "REHW", "ATAK", "WAYP",
    "TUNN", "DETC", "PAX", "UNK", "AUDI", "RNGE", "RNST", "SERL", "ALRT", "KEYV", "SF++", "NSTA",
    "TAK2", "MAPR", "PSTR", "LWAB", "CAYN", "U29", "U30", "U31",
];

fn status_ps(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if tx_off(context, out) {
        return Ok(());
    }
    let requested = if text.is_empty() {
        5
    } else {
        match int(text) {
            value if value > 0 => value as u32,
            _ => 5,
        }
    };
    let mut ports = [0u32; 32];
    context.with_traffic(&mut |stats| ports = stats.ports);
    let total = ports
        .iter()
        .fold(0u32, |sum, count| sum.wrapping_add(*count));
    let active = ports.iter().filter(|&&count| count > 0).count() as u32;
    if active == 0 {
        context.send_status("PS: no traffic recorded", 0);
        write!(out, "OM: Status sent (no traffic)")?;
        return Ok(());
    }
    let shown = requested.min(active);
    let mut status = String::<128>::new();
    let _ = status.push_str("PS:");
    let mut overflowed = false;
    let mut rows = 0u32;
    let mut after: Option<(u32, usize)> = None;
    for _ in 0..shown {
        // Packets descending, port slot ascending (C++ insertion sort).
        let before = |a: (u32, usize), b: (u32, usize)| a.0 > b.0 || (a.0 == b.0 && a.1 < b.1);
        let next = ports
            .iter()
            .enumerate()
            .map(|(slot, &count)| (count, slot))
            .filter(|&(count, slot)| {
                count > 0 && after.is_none_or(|after| before(after, (count, slot)))
            })
            .reduce(|best, key| if before(key, best) { key } else { best });
        let Some((count, slot)) = next else {
            break;
        };
        after = Some((count, slot));
        let percent = (u64::from(count) * 100 / u64::from(total.max(1))) as u32;
        let mut entry = String::<48>::new();
        let _ = write!(entry, " {}:{count}({percent}%)", PORT_NAMES[slot]);
        if status.len() + entry.len() + 1 >= 80 {
            overflowed = true;
            break;
        }
        let _ = status.push_str(&entry);
        rows += 1;
    }
    context.send_status(&status, 0);
    // The rows actually sent (C++ says one less than asked on overflow,
    // wherever the cut fell).
    write!(
        out,
        "OM: Status sent ({rows} of {active} active ports, {})",
        if overflowed { "truncated" } else { "exact" }
    )?;
    Ok(())
}

fn send_position(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !args(invocation).is_empty() {
        return Err(CommandError::Usage);
    }
    if tx_off(context, out) {
        return Ok(());
    }
    let dm = context.request_to_us();
    let to = if dm { context.requester() } else { 0xFFFF_FFFF };
    let channel = context.request_channel();
    context.send_position(to, channel);
    write!(
        out,
        "OM: Position injected to {}",
        if dm { "DM" } else { "Channel" }
    )?;
    Ok(())
}

fn send_node(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let command = invocation.command;
    let starts = |prefix: &str| {
        command
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let my_node = starts("SENDMYNODE") || starts("SMN") || starts("SENDMYINFO") || starts("SMI");
    let prefix = if my_node {
        if starts("SENDMYNODE") || starts("SENDMYINFO") {
            10
        } else {
            3
        }
    } else if starts("SENDNODE") {
        8
    } else {
        2
    };
    // The letters after the name are flags: C channel, H hops, M MQTT.
    let flags = command.get(prefix..).unwrap_or("");
    let has = |flag: char| flags.chars().any(|c| c.eq_ignore_ascii_case(&flag));
    let mut rest = args(invocation);

    let mut channel = context.request_channel();
    if has('C') {
        let (found, next) = find_channel_by_name_or_index(context, rest);
        let Some(found) = found else {
            write!(out, "OM: Invalid channel")?;
            return Ok(());
        };
        channel = found;
        rest = next;
    }
    let (mut hop_limit, mut hop_start) = (3, 3);
    if has('H') {
        hop_limit = int(rest);
        rest = skip_token(rest);
        hop_start = int(rest);
        rest = skip_token(rest);
    }
    if !(0..=7).contains(&hop_limit) || !(0..=7).contains(&hop_start) {
        write!(out, "OM: Give the hops as <limit> <start>, 0 to 7 each")?;
        return Ok(());
    }
    if tx_off(context, out) {
        return Ok(());
    }
    let target = if my_node {
        context.system().node_num
    } else {
        find_node(context, rest)
    };
    let mqtt = has('M');
    if !context.inject_nodeinfo(target, channel, hop_limit as u8, hop_start as u8, mqtt) {
        write!(out, "OM: Node {target:08x} not in DB or invalid")?;
        return Ok(());
    }
    write!(
        out,
        "OM: NodeInfo injected for !{target:08x} on Ch:{channel} ({}){}",
        channel_name(context, channel),
        if mqtt { " [MQTT]" } else { "" }
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::CommandTable;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> StdString {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(
            &invocation,
            crate::command::Origin::Local,
            context,
            &mut response,
        );
        response.reply().into()
    }

    #[test]
    fn textsf_sends_one_text_at_another_sf() {
        let mut context = TestContext::default();
        context.lora.spread_factor = 11;
        assert_eq!(
            run(&mut context, "/nexus-local TEXTSF 9 hello there"),
            "OM: Text sent on SF9 to Ch 0 (NarrowPlus)"
        );
        assert_eq!(
            context.sent.last().unwrap(),
            "text to=ffffffff ch=0 ack=false hello there"
        );
        let pin = context.trace_pin.unwrap();
        assert_eq!((pin.sf, pin.sync_byte, pin.power_dbm), (9, None, None));
        assert_eq!(
            run(&mut context, "/nexus-local TEXTSF 11 hi"),
            "OM: Text sent on SF11 to Ch 0 (NarrowPlus) (same as main SF)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TEXTCSF 7 1 on Nexus"),
            "OM: Text sent on SF7 to Ch 1 (Nexus)"
        );
        assert_eq!(
            context.sent.last().unwrap(),
            "text to=ffffffff ch=1 ack=false on Nexus"
        );
    }

    #[test]
    fn textsf_bad_input_gets_the_cpp_texts() {
        let mut context = TestContext::default();
        for (line, reply) in [
            ("TEXTSF", "OM: Usage: TEXTSF <sf> <msg>"),
            ("TEXTSF x hi", "OM: Usage TEXTSF <sf> <msg>"),
            ("TEXTSF 9x hi", "OM: Usage TEXTSF <sf> <msg>"),
            ("TEXTSF 4 hi", "OM: SF must be 5-12 on this radio"),
            ("TEXTSF 9", "OM: Empty message"),
            ("TEXTCSF 9", "OM: Usage TEXTCSF <sf> <ch> <msg>"),
            ("TEXTCSF 9 nochannel hi", "OM: Invalid channel"),
            ("TEXTCSF 13 1 hi", "OM: SF must be 5-12 on this radio"),
        ] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local {line}")),
                reply,
                "{line}"
            );
        }
    }

    #[test]
    fn texts_and_dms() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local TEXT hello mesh"),
            "OM: Text sent to Ch 0"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TEXTC nexus hi"),
            "OM: Text sent to Ch 1 (Nexus)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TEXTC 1"),
            "OM: Empty message"
        );
        assert_eq!(
            run(&mut context, "/nexus-local DM Uxie hi there"),
            "OM: DM sent to !0a1b2c67"
        );
        assert_eq!(
            run(&mut context, "/nexus-local DM nobody hi"),
            "OM: Usage DM !id|name message"
        );
        assert_eq!(
            context.sent.as_slice(),
            &[
                StdString::from("text to=ffffffff ch=0 ack=false hello mesh"),
                StdString::from("text to=ffffffff ch=1 ack=false hi"),
                StdString::from("text to=0a1b2c67 ch=0 ack=true hi there"),
            ]
        );
        assert_eq!(
            run(&mut context, "/nexus-local DMTEST"),
            "OM: DMTEST Error - !00000000 Public Key missing"
        );
        assert_eq!(
            run(&mut context, "/nexus-local DMF"),
            "OM DM Forwarding: DISABLED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local DM-FORWARD on"),
            "OM: DM Forwarding set to ON"
        );
    }

    #[test]
    fn status_and_nodeinfo() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local STATUSPS"),
            "OM: Status sent (no traffic)"
        );
        context.traffic.ports[0] = 6;
        context.traffic.ports[2] = 2;
        assert_eq!(
            run(&mut context, "/nexus-local STATUSPS"),
            "OM: Status sent (2 of 2 active ports, exact)"
        );
        assert_eq!(
            context.sent.last().unwrap(),
            "status ch=0 PS: TEXT:6(75%) INFO:2(25%)"
        );
        // Too many for 80 bytes: the reply counts the rows actually sent.
        for slot in 0..10 {
            context.traffic.ports[slot] = 100_000 + slot as u32;
        }
        let reply = run(&mut context, "/nexus-local STATUSPS 8");
        let sent = context.sent.last().unwrap().matches('(').count();
        assert!(sent < 8);
        assert_eq!(
            reply,
            std::format!("OM: Status sent ({sent} of 10 active ports, truncated)")
        );
        assert_eq!(
            run(&mut context, "/nexus-local SNHM 2 5 Uxie"),
            "OM: NodeInfo injected for !0a1b2c67 on Ch:0 (NarrowPlus) [MQTT]"
        );
        assert_eq!(
            context.sent.last().unwrap(),
            "nodeinfo from=0a1b2c67 ch=0 hops=2/5 mqtt=true"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SNC nexus Uxie"),
            "OM: NodeInfo injected for !0a1b2c67 on Ch:1 (Nexus)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SN nobody"),
            "OM: Node 00000000 not in DB or invalid"
        );
        assert!(run(&mut context, "/nexus-local SMN").starts_with("OM: NodeInfo injected for !"));
        assert_eq!(
            run(&mut context, "/nexus-local SENDPOS"),
            "OM: Position injected to Channel"
        );
    }
}
