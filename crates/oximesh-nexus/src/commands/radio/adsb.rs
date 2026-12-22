// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `SETADSB` (OxiMesh): the LR2021 as an ADS-B receiver on 1090 MHz, the
//! frames to the phone over the raw tunnel (JRAW type 3). RAM only, applied
//! 5 s later, as `SETFLRC`; `SETADSB OFF` brings back the mesh link as it
//! was. Local only: while it is on the node hears nothing on the mesh, so
//! only the phone or USB can turn it off again.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `SETADSB`.
pub const SETADSB: CommandSpec = CommandSpec {
    names: &["SETADSB"],
    usage: help_text!("SETADSB [ON|OFF]"),
    summary: help_text!("ADS-B receive on 1090 MHz instead of the mesh (LR2021)"),
    category: Category::Radio,
    scope: Scope::Local,
    run: setadsb,
};

fn setadsb(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim();
    let status = context.adsb();
    if sub.is_empty() {
        write!(
            out,
            "OM ADS-B: {} 1090MHz frames:{} bad:{} JRAW:{} | caps:{}",
            if status.on { "ON" } else { "OFF" },
            status.frames,
            status.bad,
            if status.jraw { "on" } else { "off" },
            if status.supported { "ADSB" } else { "none" }
        )?;
    } else if sub.eq_ignore_ascii_case("ON") {
        if !status.supported {
            write!(out, "OM: SETADSB not supported on this radio")?;
        } else if status.on {
            write!(out, "OM: ADS-B already on.")?;
        } else {
            context.stage_adsb(true);
            write!(
                out,
                "OM: ADS-B on in 5s: 1090 MHz receive only, no mesh until SETADSB OFF."
            )?;
            if !status.jraw {
                write!(
                    out,
                    " JRAW (RAW_TUNNEL_TO_PHONE) is off: frames won't reach the phone."
                )?;
            }
        }
    } else if sub.eq_ignore_ascii_case("OFF") {
        if !status.on {
            write!(out, "OM: ADS-B already off.")?;
        } else {
            context.stage_adsb(false);
            write!(out, "OM: ADS-B off, back to the mesh link in 5s...")?;
        }
    } else {
        write!(out, "OM: Usage: SETADSB [ON|OFF]")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use crate::command::{CommandTable, Origin};
    use crate::context::{AdsbStatus, TestContext};
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(context: &mut TestContext, line: &str, origin: Origin) -> String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, origin, context, &mut response);
        response.reply().into()
    }

    fn local(context: &mut TestContext, line: &str) -> String {
        run(context, line, Origin::Local)
    }

    #[test]
    fn without_a_receiver_it_is_refused() {
        let mut context = TestContext::default();
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB"),
            "OM ADS-B: OFF 1090MHz frames:0 bad:0 JRAW:off | caps:none"
        );
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB ON"),
            "OM: SETADSB not supported on this radio"
        );
        assert!(!context.adsb.on);
    }

    #[test]
    fn on_and_off_on_an_lr2021() {
        let mut context = TestContext {
            adsb: AdsbStatus {
                supported: true,
                ..AdsbStatus::default()
            },
            ..TestContext::default()
        };
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB ON"),
            "OM: ADS-B on in 5s: 1090 MHz receive only, no mesh until SETADSB OFF. JRAW (RAW_TUNNEL_TO_PHONE) is off: frames won't reach the phone."
        );
        assert!(context.adsb.on);
        assert_eq!(
            local(&mut context, "/nexus-local setadsb on"),
            "OM: ADS-B already on."
        );
        context.adsb.frames = 42;
        context.adsb.bad = 3;
        context.adsb.jraw = true;
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB"),
            "OM ADS-B: ON 1090MHz frames:42 bad:3 JRAW:on | caps:ADSB"
        );
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB OFF"),
            "OM: ADS-B off, back to the mesh link in 5s..."
        );
        assert!(!context.adsb.on);
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB OFF"),
            "OM: ADS-B already off."
        );
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB 1"),
            "OM: Usage: SETADSB [ON|OFF]"
        );
        // with JRAW on, no warning
        assert_eq!(
            local(&mut context, "/nexus-local SETADSB ON"),
            "OM: ADS-B on in 5s: 1090 MHz receive only, no mesh until SETADSB OFF."
        );
    }

    #[test]
    fn not_from_the_mesh() {
        let mut context = TestContext {
            adsb: AdsbStatus {
                supported: true,
                ..AdsbStatus::default()
            },
            ..TestContext::default()
        };
        let _ = run(&mut context, "/nexus SETADSB ON", Origin::Mesh);
        assert!(!context.adsb.on);
    }
}
