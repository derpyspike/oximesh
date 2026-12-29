// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `TRACE`/`TR`: a traceroute whose result is the reply, as C++. The
//! command answers at once; the result (or a 100 s timeout) comes later
//! from the node. `TRACESF` (Nexus 2.8.301) sends the request at a chosen
//! SF; the reply comes back as TRACE's.

use core::fmt::Write as _;

use oximesh_hybrid::multi_sf::{carries, protocol, MultiSfConfig, CONFIG_LEN, DEFAULT_POWER};
use oximesh_store::nexus_vault::fields;

use crate::args::{skip_token, strtol};
use crate::command::{Category, CommandSpec, Scope};
use crate::commands::node_lists::find_node;
use crate::context::{NexusContext, TraceStart, TxPin};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `TRACE <node>`.
pub const TRACE: CommandSpec = CommandSpec {
    names: &["TRACE", "TR"],
    usage: help_text!("TRACE <!id|name>"),
    summary: help_text!("Traceroute to a node; the route is the reply"),
    category: Category::Routing,
    scope: Scope::Any,
    run: trace,
};

/// `TRACESF <sf> <node>`.
pub const TRACESF: CommandSpec = CommandSpec {
    names: &["TRACESF"],
    usage: help_text!("TRACESF <sf> <node>"),
    summary: help_text!("TRACE sent at <sf>"),
    category: Category::Routing,
    scope: Scope::Any,
    run: trace_sf,
};

/// How a packet at `sf` is heard by Meshtastic nodes on it (C++
/// `meshtasticTxForSf`): with TIER on, the syncword and power of the
/// Meshtastic tier on that SF, main or side. False when no Meshtastic tier
/// listens there (sent with the main syncword); without TIER always true,
/// with the main syncword.
pub fn meshtastic_tx_for_sf(tier: &MultiSfConfig, home_sf: u8, sf: u8) -> (bool, TxPin) {
    let pin = |sync_byte: u8, power: i8| TxPin {
        sf,
        sync_byte: (sync_byte != 0).then_some(sync_byte),
        power_dbm: (power != DEFAULT_POWER).then_some(power),
    };
    if tier.enabled == 0 {
        return (true, pin(0, DEFAULT_POWER));
    }
    if sf == home_sf && carries(tier.main_protocol, protocol::MESHTASTIC) {
        return (true, pin(tier.main_syncword, tier.main_tx_power));
    }
    for side in tier.sides() {
        if side.enabled != 0 && side.sf == sf && carries(side.protocol, protocol::MESHTASTIC) {
            return (true, pin(side.syncword, side.tx_power));
        }
    }
    (false, pin(0, DEFAULT_POWER))
}

fn trace_sf(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // SX126x, LR11x0 and LR2021 all go down to SF5 (C++: 6 on RF95 only).
    const MIN_SF: i64 = 5;
    let (sf, target) = strtol(skip_token(invocation.line));
    let target = target.trim_start_matches(' ');
    let Some(sf) = sf.filter(|_| !target.is_empty()) else {
        write!(out, "OM: Usage TRACESF <{MIN_SF}-12> <node|!id>")?;
        return Ok(());
    };
    if !(MIN_SF..=12).contains(&sf) {
        write!(out, "OM: SF must be {MIN_SF}-12 on this radio")?;
        return Ok(());
    }
    let sf = sf as u8;
    let node = find_node(context, target);
    if node == 0 {
        write!(out, "OM: Invalid trace target '{target}'")?;
        return Ok(());
    }
    let mut tier = [0u8; CONFIG_LEN];
    context.with_vault(&mut |vault| tier.copy_from_slice(vault.bytes(fields::MULTI_SF)));
    let (heard, pin) =
        meshtastic_tx_for_sf(&MultiSfConfig::decode(&tier), context.tier_link().0, sf);
    match context.start_trace_pinned(node, pin) {
        TraceStart::Started => {
            write!(out, "OM: Starting trace to !{node:08x} on SF{sf}...")?;
            if !heard {
                write!(out, "\nnote: no Meshtastic tier on that SF, main syncword")?;
            }
        }
        TraceStart::Busy => write!(out, "OM: Trace busy. Try again.")?,
        TraceStart::Failed => write!(
            out,
            "OM: Trace failed to start: {}",
            context
                .tx_blocked()
                .unwrap_or("our own node, or less than 15 s since the last trace")
        )?,
    }
    Ok(())
}

fn trace(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let target = invocation.args.trim_start_matches(' ');
    if target.is_empty() && !invocation.line.contains(' ') {
        // C++ only knows "TRACE <...>".
        return Err(CommandError::Usage);
    }
    let node = find_node(context, target);
    if node == 0 {
        write!(out, "OM: Invalid trace target '{target}'")?;
        return Ok(());
    }
    match context.start_trace(node) {
        TraceStart::Started => write!(out, "OM: Starting trace to !{node:08x}...")?,
        TraceStart::Busy => write!(out, "OM: Trace busy. Try again.")?,
        TraceStart::Failed => write!(
            out,
            "OM: Trace failed to start: {}",
            context
                .tx_blocked()
                .unwrap_or("our own node, or less than 15 s since the last trace")
        )?,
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

    #[test]
    fn starts_once() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local TRACE"),
            "OM: Usage: TRACE <!id|name>"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TR nobody"),
            "OM: Invalid trace target 'nobody'"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TR Uxie"),
            "OM: Starting trace to !0a1b2c67..."
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRACE !0a1b2c67"),
            "OM: Trace busy. Try again."
        );
        context.tracing = false;
        let own = std::format!("/nexus-local TRACE !{:08x}", context.system.node_num);
        assert_eq!(
            run(&mut context, &own),
            "OM: Trace failed to start: our own node, or less than 15 s since the last trace"
        );
    }

    #[test]
    fn tracesf_pins_the_request_to_its_sf() {
        let mut context = TestContext::default();
        for line in ["TRACESF", "TRACESF 7", "TRACESF Uxie"] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local {line}")),
                "OM: Usage TRACESF <5-12> <node|!id>",
                "{line}"
            );
        }
        assert_eq!(
            run(&mut context, "/nexus-local TRACESF 4 Uxie"),
            "OM: SF must be 5-12 on this radio"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRACESF 9 nobody"),
            "OM: Invalid trace target 'nobody'"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRACESF 9 Uxie"),
            "OM: Starting trace to !0a1b2c67 on SF9..."
        );
        // Without TIER: the main syncword and the configured power.
        assert_eq!(
            context.trace_pin,
            Some(TxPin {
                sf: 9,
                sync_byte: None,
                power_dbm: None
            })
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRACESF 9 Uxie"),
            "OM: Trace busy. Try again."
        );
    }

    #[test]
    fn with_tier_on_the_meshtastic_tier_of_that_sf_is_used() {
        let mut tier = oximesh_hybrid::multi_sf::MADRID.config;
        tier.enabled = 1;
        let home = oximesh_hybrid::multi_sf::MADRID.sf;
        for side in tier.sides() {
            if side.enabled == 0 {
                continue;
            }
            let (heard, pin) = meshtastic_tx_for_sf(&tier, home, side.sf);
            assert_eq!(heard, carries(side.protocol, protocol::MESHTASTIC));
            if heard {
                assert_eq!(pin.sync_byte, Some(side.syncword).filter(|&s| s != 0));
            } else {
                assert_eq!(pin.sync_byte, None);
            }
        }
        // An SF no tier listens on: main syncword, and "not heard".
        assert!(!meshtastic_tx_for_sf(&tier, home, 12).0 || home == 12);
    }
}
