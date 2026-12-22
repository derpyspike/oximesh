// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `SETROLESF` / `SETREBROADCASTSF` (Nexus 2.8.301): relay role and
//! rebroadcast mode by the SF a packet was received on. The C++ texts, with
//! one difference: the values live in RAM only and the commands never touch
//! the vault (Jenny, 2026-12-08); `/nexus SAVE` writes them into it and a
//! vault load reads them back (`crate::sf_relay`). `RAM` is still accepted
//! and changes nothing.

use core::fmt::Write as _;

use oximesh_hybrid::multi_sf::{carries, protocol, MultiSfConfig, CONFIG_LEN};
use oximesh_store::nexus_vault::fields;

use crate::args::{skip_token, strtol};
use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::sf_relay::{role, Kind, COUNT, SF_MIN, UNSET};

/// `SETROLESF`.
pub const SETROLESF: CommandSpec = CommandSpec {
    names: &["SETROLESF"],
    usage: help_text!("SETROLESF <5-12> <CLIENT|MUTE|ROUTER|LATE|BASE|OFF>"),
    summary: help_text!("Relay role per SF. Bare: list"),
    category: Category::Radio,
    scope: Scope::Any,
    run: set_role_sf,
};

/// `SETREBROADCASTSF`.
pub const SETREBROADCASTSF: CommandSpec = CommandSpec {
    names: &["SETREBROADCASTSF"],
    usage: help_text!("SETREBROADCASTSF <5-12> <ALL|ALL_SKIP|LOCAL|KNOWN|NONE|CORE|OFF>"),
    summary: help_text!("Relay rebroadcast mode per SF. Bare: list"),
    category: Category::Radio,
    scope: Scope::Any,
    run: set_rebroadcast_sf,
};

/// C++ `sfRoleName`.
fn role_name(value: u8) -> &'static str {
    match value {
        role::CLIENT => "CLIENT",
        role::CLIENT_MUTE => "CLIENT_MUTE",
        role::ROUTER => "ROUTER",
        role::ROUTER_LATE => "ROUTER_LATE",
        role::CLIENT_BASE => "CLIENT_BASE",
        _ => "OTHER",
    }
}

/// C++ `sfModeName`.
fn mode_name(value: u8) -> &'static str {
    const NAMES: [&str; 6] = [
        "ALL",
        "ALL_SKIP",
        "LOCAL_ONLY",
        "KNOWN_ONLY",
        "NONE",
        "CORE_ONLY",
    ];
    NAMES.get(usize::from(value)).copied().unwrap_or("?")
}

/// C++ `parseSfRole`: OFF is [`UNSET`].
fn parse_role(text: &str) -> Option<u8> {
    let is = |names: &[&str]| names.iter().any(|name| text.eq_ignore_ascii_case(name));
    Some(if is(&["OFF"]) {
        UNSET
    } else if is(&["CLIENT"]) {
        role::CLIENT
    } else if is(&["MUTE", "CLIENT_MUTE"]) {
        role::CLIENT_MUTE
    } else if is(&["ROUTER", "RTR"]) {
        role::ROUTER
    } else if is(&["LATE", "ROUTER_LATE"]) {
        role::ROUTER_LATE
    } else if is(&["BASE", "CLIENT_BASE"]) {
        role::CLIENT_BASE
    } else {
        return None;
    })
}

/// C++ `parseSfMode`.
fn parse_mode(text: &str) -> Option<u8> {
    let is = |names: &[&str]| names.iter().any(|name| text.eq_ignore_ascii_case(name));
    Some(if is(&["OFF"]) {
        UNSET
    } else if is(&["ALL"]) {
        0
    } else if is(&["ALL_SKIP", "ALL_SKIP_DECODING"]) {
        1
    } else if is(&["LOCAL", "LOCAL_ONLY"]) {
        2
    } else if is(&["KNOWN", "KNOWN_ONLY"]) {
        3
    } else if is(&["NONE"]) {
        4
    } else if is(&["CORE", "CORE_PORTNUMS_ONLY"]) {
        5
    } else {
        return None;
    })
}

fn set_role_sf(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    run(Kind::Role, invocation, context, out)
}

fn set_rebroadcast_sf(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    run(Kind::Mode, invocation, context, out)
}

fn run(
    kind: Kind,
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let label = match kind {
        Kind::Role => "SETROLESF",
        Kind::Mode => "SETREBROADCASTSF",
    };
    let name = |value: u8| match kind {
        Kind::Role => role_name(value),
        Kind::Mode => mode_name(value),
    };
    let args = skip_token(invocation.line);
    if args.is_empty() {
        return list(kind, label, &name, context, out);
    }

    let (sf, after) = strtol(args);
    let after = after.trim_start_matches(' ');
    // C++ copies the value into a 24-byte buffer.
    let token_end = after
        .find(' ')
        .unwrap_or(after.len())
        .min(23)
        .min(after.len());
    let token_end = (0..=token_end)
        .rev()
        .find(|&i| after.is_char_boundary(i))
        .unwrap_or(0);
    let value_text = &after[..token_end];
    let rest = after[token_end..].trim_start_matches(' ');
    let ram = rest.eq_ignore_ascii_case("RAM");
    let value = match kind {
        Kind::Role => parse_role(value_text),
        Kind::Mode => parse_mode(value_text),
    };

    let Some(sf) = sf.filter(|sf| (5..=12).contains(sf)).map(|sf| sf as u8) else {
        write!(out, "OM {label}: SF must be 5-12")?;
        return Ok(());
    };
    let Some(value) = value.filter(|_| rest.is_empty() || ram) else {
        match kind {
            Kind::Role => write!(
                out,
                "OM: Usage SETROLESF <5-12> <CLIENT|MUTE|ROUTER|LATE|BASE|OFF>"
            )?,
            Kind::Mode => write!(
                out,
                "OM: Usage SETREBROADCASTSF <5-12> <ALL|ALL_SKIP|LOCAL|KNOWN|NONE|CORE|OFF>"
            )?,
        }
        return Ok(());
    };

    let mut effective = UNSET;
    context.with_sf_relay_ram(&mut |values| {
        values.set(kind, sf, value);
        effective = values.get(kind, sf);
    });

    let shown = if effective == UNSET {
        "general"
    } else {
        name(effective)
    };
    write!(
        out,
        "OM {label}: SF{sf} {shown} (run /nexus SAVE to persist)"
    )?;
    // No Meshtastic packet arrives on an SF that is not the main one (or a
    // Meshtastic TIER side). The TIER config is only read, for this note.
    let mut multi_sf = [0u8; CONFIG_LEN];
    context.with_vault(&mut |vault| multi_sf.copy_from_slice(vault.bytes(fields::MULTI_SF)));
    let tier = MultiSfConfig::decode(&multi_sf);
    let home_sf = context.tier_link().0;
    let meshtastic_sf = (sf == home_sf
        && (tier.enabled == 0 || carries(tier.main_protocol, protocol::MESHTASTIC)))
        || (tier.enabled != 0
            && tier.sides().iter().any(|side| {
                side.enabled != 0 && side.sf == sf && carries(side.protocol, protocol::MESHTASTIC)
            }));
    if !meshtastic_sf {
        write!(out, "\nnote: no Meshtastic arrives on SF{sf}")?;
    }
    if kind == Kind::Mode && effective == 3 {
        write!(
            out,
            "\nKNOWN: unknown nodes on SF{sf} are not decoded either"
        )?;
    }
    Ok(())
}

fn list(
    kind: Kind,
    label: &str,
    name: &dyn Fn(u8) -> &'static str,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let base = match kind {
        Kind::Role => context.config_view().role,
        Kind::Mode => u8::try_from(context.lora().rebroadcast_mode).unwrap_or(u8::MAX),
    };
    write!(out, "OM {label} (base {}):", name(base))?;
    let mut values = [UNSET; COUNT];
    context.with_sf_relay_ram(&mut |current| {
        for (index, value) in values.iter_mut().enumerate() {
            *value = current.get(kind, index as u8 + SF_MIN);
        }
    });
    let mut any = false;
    for (index, &value) in values.iter().enumerate() {
        if value != UNSET {
            write!(out, "\nSF{} {}", index as u8 + SF_MIN, name(value))?;
            any = true;
        }
    }
    if !any {
        write!(out, "\nno SF overrides")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> StdString {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        response.reply().into()
    }

    fn context() -> TestContext {
        let mut context = TestContext::default();
        context.lora.spread_factor = 11;
        context
    }

    #[test]
    fn a_bare_command_lists_the_overrides() {
        let mut context = context();
        assert_eq!(
            run(&mut context, "/nexus-local SETROLESF"),
            "OM SETROLESF (base CLIENT):\nno SF overrides"
        );
        run(&mut context, "/nexus-local SETROLESF 11 ROUTER");
        run(&mut context, "/nexus-local SETROLESF 7 MUTE RAM");
        assert_eq!(
            run(&mut context, "/nexus-local SETROLESF"),
            "OM SETROLESF (base CLIENT):\nSF7 CLIENT_MUTE\nSF11 ROUTER"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETREBROADCASTSF"),
            "OM SETREBROADCASTSF (base ALL):\nno SF overrides"
        );
    }

    #[test]
    fn setting_changes_only_the_ram_values_never_the_vault() {
        let mut context = context();
        let vault_before = context.vault.clone();
        assert_eq!(
            run(&mut context, "/nexus-local SETROLESF 11 router"),
            "OM SETROLESF: SF11 ROUTER (run /nexus SAVE to persist)"
        );
        assert_eq!(context.sf_relay_ram.get(Kind::Role, 11), role::ROUTER);
        // RAM is accepted and changes nothing.
        assert_eq!(
            run(&mut context, "/nexus-local SETROLESF 11 LATE RAM"),
            "OM SETROLESF: SF11 ROUTER_LATE (run /nexus SAVE to persist)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETROLESF 11 OFF"),
            "OM SETROLESF: SF11 general (run /nexus SAVE to persist)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETREBROADCASTSF 11 KNOWN"),
            "OM SETREBROADCASTSF: SF11 KNOWN_ONLY (run /nexus SAVE to persist)\nKNOWN: unknown nodes on SF11 are not decoded either"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETREBROADCASTSF 8 NONE"),
            "OM SETREBROADCASTSF: SF8 NONE (run /nexus SAVE to persist)\nnote: no Meshtastic arrives on SF8"
        );
        assert_eq!(context.sf_relay_ram.get(Kind::Mode, 8), 4);
        assert!(context.vault == vault_before, "the vault is never touched");
    }

    #[test]
    fn bad_input_gets_the_cpp_texts() {
        let mut context = context();
        for line in [
            "SETROLESF X ROUTER",
            "SETROLESF 4 ROUTER",
            "SETROLESF 13 MUTE",
        ] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local {line}")),
                "OM SETROLESF: SF must be 5-12",
                "{line}"
            );
        }
        for line in [
            "SETROLESF 7 TRACKER",
            "SETROLESF 7",
            "SETROLESF 7 ROUTER NOW",
        ] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local {line}")),
                "OM: Usage SETROLESF <5-12> <CLIENT|MUTE|ROUTER|LATE|BASE|OFF>",
                "{line}"
            );
        }
        assert_eq!(
            run(&mut context, "/nexus-local SETREBROADCASTSF 7 SOME"),
            "OM: Usage SETREBROADCASTSF <5-12> <ALL|ALL_SKIP|LOCAL|KNOWN|NONE|CORE|OFF>"
        );
    }
}
