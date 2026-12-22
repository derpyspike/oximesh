// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Redirects, alert switches and the bell, with the C++ texts: `R`/
//! `REDIRECT`, `TA`/`TR_ALERT`, `META_ALERT`/`MA`, `BELL`, `PLAY` and
//! `STARWARS`.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::{fields, Field};

use crate::args::{atoi, skip_token};
use crate::command::Origin;
use crate::commands::automation::run_nested;
use crate::commands::channels::find_channel_by_name_or_index;
use crate::commands::node_lists::find_node;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{Redirect, Response};

command!(
    REDIRECT,
    ["REDIRECT", "R"],
    Automation,
    "R CH <ch>|DM <node> <command>",
    "Run a command and send its reply to a channel or node",
    redirect
);
command!(
    TRACE_ALERT,
    ["TR_ALERT", "TA"],
    Firewall,
    "TA [ON|OFF] [<mode 0-2>]",
    "Alert on traceroutes to us (0 direct, 1 relayed, 2 both)",
    trace_alert
);
command!(
    META_ALERT,
    ["META_ALERT", "MA"],
    Firewall,
    "MA [ON|OFF] [<mode 0-2>]",
    "Alert on metadata requests to us (0 direct, 1 relayed, 2 both)",
    meta_alert
);
command!(
    BELL,
    ["BELL"],
    System,
    "BELL",
    "Ring the local notification output",
    bell
);
command!(
    PLAY,
    ["PLAY"],
    System,
    "PLAY <rtttl>",
    "Play an RTTTL melody on the buzzer",
    play
);
command!(
    STARWARS,
    ["STARWARS"],
    System,
    "STARWARS",
    "Play the Star Wars theme on the buzzer",
    starwars
);

const BROADCAST: u32 = 0xFFFF_FFFF;

fn unknown(invocation: &Invocation<'_>, out: &mut Response) -> Result<(), CommandError> {
    write!(out, "OM: Unknown command '{}'", invocation.line)?;
    Err(CommandError::UnknownCommand)
}

fn starts(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn redirect(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++ only knows "R <...>"; anything it cannot redirect falls through
    // to the unknown-command reply.
    let p = invocation.args.trim_start_matches(' ');
    let target = if starts(p, "CH ") || starts(p, "CHAN ") {
        let offset = if starts(p, "CH ") { 3 } else { 5 };
        match find_channel_by_name_or_index(context, &p[offset..]) {
            (Some(channel), rest) => Some((BROADCAST, channel, rest)),
            _ => None,
        }
    } else if starts(p, "DM ") {
        match find_node(context, &p[3..]) {
            0 => None,
            node => Some((node, 0, skip_token(&p[3..]))),
        }
    } else {
        None
    };
    let Some((to, channel, command)) = target else {
        return unknown(invocation, out);
    };
    let command = command.trim_start_matches(' ');
    if command.is_empty() {
        return unknown(invocation, out);
    }
    // The nested command sees the target as its requester (C++ mock).
    let requester = if to == BROADCAST {
        context.requester()
    } else {
        to
    };
    context.redirect_request(requester, channel, to != BROADCAST);
    run_nested(
        command,
        origin_of(invocation),
        invocation.target,
        context,
        out,
    );
    // A nested REDIRECT already chose: the innermost target gets the reply,
    // as C++, whose innermost call replies with its own mock (review M-15).
    if out.redirect().is_none() {
        out.set_redirect(Redirect { to, channel });
    }
    Ok(())
}

/// The true origin, never derived from the target text (review NX-02).
fn origin_of(invocation: &Invocation<'_>) -> Origin {
    invocation.origin
}

/// TA and MA: `[ON|OFF] [mode]`, then the state; `None` for a mode
/// outside 0-2 (C++ stores any number, and such a mode never alerts).
fn alert_switch(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    on_field: Field,
    mode_field: Field,
) -> Option<(bool, u8)> {
    let p = invocation.args.trim_start_matches(' ');
    let token_end = p
        .char_indices()
        .take(15)
        .find(|&(_, c)| c == ' ')
        .map_or(p.len().min(15), |(index, _)| index);
    let token_end = crate::response::floor_char_boundary(p, token_end);
    let (value, rest) = p.split_at(token_end);
    let rest = rest.trim_start_matches(' ');
    let mode = (!rest.is_empty()).then(|| atoi(rest));
    if mode.is_some_and(|mode| !(0..=2).contains(&mode)) {
        return None;
    }
    let mut state = (false, 0);
    context.with_vault(&mut |vault| {
        if !p.is_empty() {
            if value.eq_ignore_ascii_case("ON") {
                vault.set_u8(on_field, 1);
            } else if value.eq_ignore_ascii_case("OFF") {
                vault.set_u8(on_field, 0);
            }
            if let Some(mode) = mode {
                vault.set_u8(mode_field, mode as u8);
            }
        }
        state = (vault.u8(on_field) != 0, vault.u8(mode_field));
    });
    Some(state)
}

fn trace_alert(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some((on, mode)) = alert_switch(
        invocation,
        context,
        fields::TRACE_ALERT,
        fields::TRACE_ALERT_MODE,
    ) else {
        write!(
            out,
            "OM: Trace Alert mode must be 0-2 (0 direct, 1 relayed, 2 both)"
        )?;
        return Ok(());
    };
    write!(
        out,
        "OM: Trace Alert {} (Mode: {mode})",
        if on { "ON" } else { "OFF" }
    )?;
    Ok(())
}

fn meta_alert(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some((on, mode)) = alert_switch(
        invocation,
        context,
        fields::META_ALERT,
        fields::META_ALERT_MODE,
    ) else {
        write!(
            out,
            "OM: Meta Alert mode must be 0-2 (0 direct, 1 relayed, 2 both)"
        )?;
        return Ok(());
    };
    write!(
        out,
        "OM: Meta Alert {} (Mode: {mode})",
        if on { "ON" } else { "OFF" }
    )?;
    Ok(())
}

fn bell(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.is_empty() {
        return unknown(invocation, out);
    }
    if context.notification_available() {
        context.ring_bell();
        write!(out, "OM: Local BELL triggered")?;
    } else {
        write!(out, "OM: ExternalNotificationModule unavailable")?;
    }
    Ok(())
}

fn play(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++ matches "PLAY " only: a bare PLAY is unknown.
    if !invocation.line.contains(' ') {
        return unknown(invocation, out);
    }
    if context.notification_available() {
        context.play_rtttl(invocation.args.trim_start_matches(' '), false);
        write!(out, "OM: Playing custom RTTTL...")?;
    } else {
        write!(out, "OM: ExtNotification unavailable")?;
    }
    Ok(())
}

/// The C++ `STARWARS` melody.
const STAR_WARS: &str = "StarWars:d=4,o=5,b=45:32p,32f#,32f#,32f#,8b.,8f#.6,32e6,32d#6,32c#6,8b.6,16f#.6,32e6,32d#6,32c#6,8b.6,16f#.6,32e6,32d#6,32e6,8c#.6,32f#,32f#,32f#,8b.,8f#.6,32e6,32d#6,32c#6,8b.6,16f#.6,32e6,32d#6,32c#";

fn starwars(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.is_empty() {
        return unknown(invocation, out);
    }
    if context.notification_available() {
        context.play_rtttl(STAR_WARS, true);
        write!(out, "OM: May the Force be with you...")?;
    } else {
        write!(out, "OM: ExtNotification unavailable")?;
    }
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

    fn run(context: &mut TestContext, line: &str) -> (StdString, Option<Redirect>) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Mesh, context, &mut response);
        (response.reply().into(), response.redirect())
    }

    #[test]
    fn redirects() {
        let mut context = TestContext::default();
        let (reply, redirect) = run(&mut context, "/nexus R CH nexus UPTIME");
        assert!(reply.starts_with("OM UPTIME:"));
        assert_eq!(
            redirect,
            Some(Redirect {
                to: BROADCAST,
                channel: 1
            })
        );
        let (reply, redirect) = run(&mut context, "/nexus R DM Uxie DMTEST");
        assert_eq!(reply, "OM: DMTEST Error - !0a1b2c67 Public Key missing");
        assert_eq!(
            redirect,
            Some(Redirect {
                to: 0x0a1b_2c67,
                channel: 0
            })
        );
        assert_eq!(
            run(&mut context, "/nexus R CH 7 UPTIME").0,
            "OM: Unknown command 'R CH 7 UPTIME'"
        );
        assert_eq!(
            run(&mut context, "/nexus R DM Uxie").0,
            "OM: Unknown command 'R DM Uxie'"
        );
        assert_eq!(run(&mut context, "/nexus R UPTIME").1, None);
        // Nested: the innermost target gets the reply, as C++ (M-15).
        let (reply, redirect) = run(&mut context, "/nexus R CH nexus R DM Uxie UPTIME");
        assert!(reply.starts_with("OM UPTIME:"));
        assert_eq!(
            redirect,
            Some(Redirect {
                to: 0x0a1b_2c67,
                channel: 0
            })
        );
    }

    #[test]
    fn alert_switches() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus TA").0,
            "OM: Trace Alert OFF (Mode: 2)"
        );
        assert_eq!(
            run(&mut context, "/nexus TA ON 0").0,
            "OM: Trace Alert ON (Mode: 0)"
        );
        assert_eq!(
            run(&mut context, "/nexus TR_ALERT foo 1").0,
            "OM: Trace Alert ON (Mode: 1)"
        );
        assert_eq!(
            run(&mut context, "/nexus MA on").0,
            "OM: Meta Alert ON (Mode: 2)"
        );
        // A mode outside 0-2 changes nothing.
        assert_eq!(
            run(&mut context, "/nexus TA OFF 9").0,
            "OM: Trace Alert mode must be 0-2 (0 direct, 1 relayed, 2 both)"
        );
        assert_eq!(
            run(&mut context, "/nexus TA").0,
            "OM: Trace Alert ON (Mode: 1)"
        );
        assert_eq!(
            run(&mut context, "/nexus META_ALERT OFF").0,
            "OM: Meta Alert OFF (Mode: 2)"
        );
    }

    #[test]
    fn bell_and_melodies() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus BELL").0,
            "OM: Local BELL triggered"
        );
        assert_eq!(
            run(&mut context, "/nexus PLAY a:d=4:c").0,
            "OM: Playing custom RTTTL..."
        );
        assert_eq!(
            run(&mut context, "/nexus PLAY").0,
            "OM: Unknown command 'PLAY'"
        );
        assert_eq!(
            run(&mut context, "/nexus STARWARS").0,
            "OM: May the Force be with you..."
        );
        assert_eq!(
            context.sent.as_slice(),
            &[
                StdString::from("bell"),
                StdString::from("rtttl a:d=4:c"),
                StdString::from("rtttl StarWars:d=4,o=5,b=4"),
            ]
        );
    }
}
