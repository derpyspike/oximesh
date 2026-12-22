// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `CLIENTALWAYS` and `BASETEXTS`: Nexus switches that keep a queued relay
//! from being cancelled when another node relays first.
//!
//! As C++ they change the RAM copy of the vault; `SAVE` writes it.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::{fields, Field};

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::rebroadcast_mode_name;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `CLIENTALWAYS [ON|OFF]`.
pub const CLIENTALWAYS: CommandSpec = CommandSpec {
    names: &["CLIENTALWAYS"],
    usage: help_text!("CLIENTALWAYS [ON|OFF]"),
    summary: help_text!("Never cancel a relay when another node relays first (router behaviour)"),
    category: Category::Routing,
    scope: Scope::Any,
    run: client_always,
};

/// `BASETEXTS [ON|OFF]`.
pub const BASETEXTS: CommandSpec = CommandSpec {
    names: &["BASETEXTS"],
    usage: help_text!("BASETEXTS [ON|OFF]"),
    summary: help_text!("Never cancel the relay of a text message"),
    category: Category::Routing,
    scope: Scope::Any,
    run: base_texts,
};

/// `SETREBROADCAST <mode>` / `REBROADCAST` (status).
pub const SETREBROADCAST: CommandSpec = CommandSpec {
    names: &["SETREBROADCAST", "REBROADCAST"],
    usage: help_text!("SETREBROADCAST <ALL|ALL_SKIP|LOCAL|KNOWN|NONE|CORE|0-5>"),
    summary: help_text!("Show or set the rebroadcast mode"),
    category: Category::Routing,
    scope: Scope::Any,
    run: set_rebroadcast,
};

/// C++ only knows `SETREBROADCAST <mode>` and a bare `REBROADCAST`; the
/// other two forms are unknown commands. Unlike C++, a new mode applies at
/// once instead of rebooting the node.
fn set_rebroadcast(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    let set = invocation.command.eq_ignore_ascii_case("SETREBROADCAST");
    if set == args.is_empty() {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Err(CommandError::UnknownCommand);
    }
    if !set {
        let mode = context.lora().rebroadcast_mode;
        write!(
            out,
            "OM: Rebroadcast Mode is {} ({mode})",
            rebroadcast_mode_name(mode)
        )?;
        return Ok(());
    }
    let is = |names: &[&str]| names.iter().any(|name| args.eq_ignore_ascii_case(name));
    let mode = if is(&["ALL"]) {
        0
    } else if is(&["ALL_SKIP"]) {
        1
    } else if is(&["LOCAL", "LOCAL_ONLY"]) {
        2
    } else if is(&["KNOWN", "KNOWN_ONLY"]) {
        3
    } else if is(&["NONE"]) {
        4
    } else if is(&["CORE", "CORE_ONLY"]) {
        5
    } else if args.starts_with(|c: char| c.is_ascii_digit()) {
        crate::args::atoi(args)
    } else {
        -1
    };
    if (0..=5).contains(&mode) {
        context.set_rebroadcast_mode(mode as u32);
        write!(
            out,
            "OM: Rebroadcast Mode set to {} ({mode})",
            rebroadcast_mode_name(mode as u32)
        )?;
    } else {
        write!(out, "OM: Invalid Mode (ALL|ALL_SKIP|LOCAL|KNOWN|NONE|CORE)")?;
    }
    Ok(())
}

fn client_always(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    switch(
        invocation,
        context,
        out,
        fields::CLIENT_ALWAYS,
        "Client Always",
    )
}

fn base_texts(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    switch(invocation, context, out, fields::BASE_TEXTS, "Base Texts")
}

/// C++: no argument shows the state; `ON` or `1` turns it on, anything
/// else off.
fn switch(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
    field: Field,
    name: &str,
) -> Result<(), CommandError> {
    let argument = invocation.args.trim_start_matches(' ');
    let mut on = false;
    if argument.is_empty() {
        context.with_vault(&mut |vault| on = vault.u8(field) != 0);
        let state = if on { "ON" } else { "OFF" };
        write!(out, "OM: {name} is {state}")?;
        return Ok(());
    }
    on = argument.eq_ignore_ascii_case("ON") || argument == "1";
    context.with_vault(&mut |vault| vault.set_u8(field, u8::from(on)));
    let state = if on { "ON" } else { "OFF" };
    write!(out, "OM: {name} set to {state}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(spec: CommandSpec, line: &str, context: &mut TestContext) -> Response {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (spec.run)(&invocation, context, &mut response);
        response
    }

    #[test]
    fn switches_show_and_set_like_cpp() {
        let mut context = TestContext::default();
        let reply = |spec, line, context: &mut TestContext| {
            heapless::String::<64>::try_from(run(spec, line, context).reply()).unwrap()
        };
        assert_eq!(
            reply(CLIENTALWAYS, "/nexus-local CLIENTALWAYS", &mut context),
            "OM: Client Always is OFF"
        );
        assert_eq!(
            reply(CLIENTALWAYS, "/nexus-local CLIENTALWAYS on", &mut context),
            "OM: Client Always set to ON"
        );
        assert_eq!(context.vault.u8(fields::CLIENT_ALWAYS), 1);
        assert_eq!(
            reply(CLIENTALWAYS, "/nexus-local CLIENTALWAYS", &mut context),
            "OM: Client Always is ON"
        );
        assert_eq!(
            reply(
                CLIENTALWAYS,
                "/nexus-local CLIENTALWAYS maybe",
                &mut context
            ),
            "OM: Client Always set to OFF"
        );
        assert_eq!(
            reply(BASETEXTS, "/nexus-local BASETEXTS 1", &mut context),
            "OM: Base Texts set to ON"
        );
        assert_eq!(context.vault.u8(fields::BASE_TEXTS), 1);
    }

    #[test]
    fn rebroadcast_forms_as_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(SETREBROADCAST, "/nexus-local REBROADCAST", &mut context).reply(),
            "OM: Rebroadcast Mode is ALL (0)"
        );
        assert_eq!(
            run(
                SETREBROADCAST,
                "/nexus-local SETREBROADCAST known",
                &mut context
            )
            .reply(),
            "OM: Rebroadcast Mode set to KNOWN_ONLY (3)"
        );
        assert_eq!(context.lora.rebroadcast_mode, 3);
        assert_eq!(
            run(
                SETREBROADCAST,
                "/nexus-local SETREBROADCAST 5x",
                &mut context
            )
            .reply(),
            "OM: Rebroadcast Mode set to CORE_ONLY (5)"
        );
        assert_eq!(
            run(
                SETREBROADCAST,
                "/nexus-local SETREBROADCAST 6",
                &mut context
            )
            .reply(),
            "OM: Invalid Mode (ALL|ALL_SKIP|LOCAL|KNOWN|NONE|CORE)"
        );
        assert_eq!(
            run(SETREBROADCAST, "/nexus-local SETREBROADCAST", &mut context).reply(),
            "OM: Unknown command 'SETREBROADCAST'"
        );
        assert_eq!(
            run(SETREBROADCAST, "/nexus-local REBROADCAST ALL", &mut context).reply(),
            "OM: Unknown command 'REBROADCAST ALL'"
        );
    }
}
