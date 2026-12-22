// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `CHUTIL` (also `TIER CHUTIL`, `MSF CHUTIL`; Nexus 2.8.301): channel and
//! TX use per spreading factor, in the totals' windows (ChU 60 s, TxU 1 h).
//! Lists every SF heard or sent on in those windows plus the TIER SFs;
//! `*` marks the SF we send on, `?` frames whose SF was not known.

use core::fmt::Write as _;

use oximesh_hybrid::multi_sf::{MultiSfConfig, CONFIG_LEN};
use oximesh_store::nexus_vault::fields;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::sf_airtime::{slot_for_sf, SF_MIN, SLOTS, UNKNOWN};

/// `CHUTIL`.
pub const CHUTIL: CommandSpec = CommandSpec {
    names: &["CHUTIL"],
    usage: help_text!("CHUTIL"),
    summary: help_text!("Channel and TX use per SF (* = TX SF, ? = SF unknown)"),
    category: Category::Radio,
    scope: Scope::Any,
    run: chutil_command,
};

/// `MSF CHUTIL`: the one `MSF` form OxiMesh has (C++ matches it before
/// its LR2021 `MSF` command, which OxiMesh does not port).
pub const MSF: CommandSpec = CommandSpec {
    names: &["MSF"],
    usage: help_text!("MSF CHUTIL"),
    summary: help_text!("Same as CHUTIL"),
    category: Category::Radio,
    scope: Scope::Any,
    run: msf,
};

fn chutil_command(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.trim().is_empty() {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Err(CommandError::UnknownCommand);
    }
    chutil(context, out)
}

fn msf(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.trim().eq_ignore_ascii_case("CHUTIL") {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Err(CommandError::UnknownCommand);
    }
    chutil(context, out)
}

/// The report, for `CHUTIL` and `TIER CHUTIL`.
pub fn chutil(context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    let main_sf = context.tier_link().0;
    let mut bytes = [0u8; CONFIG_LEN];
    context.with_vault(&mut |vault| bytes.copy_from_slice(vault.bytes(fields::MULTI_SF)));
    let tier = MultiSfConfig::decode(&bytes);
    let mut tx_sf = main_sf;
    let mut listed = [false; SLOTS];
    listed[slot_for_sf(main_sf)] = true;
    if tier.enabled != 0 {
        if let Some(side) = tier.tx_tier() {
            tx_sf = side.sf;
        }
        for side in tier.sides() {
            if side.enabled != 0 {
                listed[slot_for_sf(side.sf)] = true;
            }
        }
    }
    let telemetry = context.telemetry();
    write!(
        out,
        "OM CHUTIL:\nTotal ChU:{:.1}% TxU:{:.1}%",
        crate::fixed::Fixed(telemetry.channel_utilization.unwrap_or(0.0)),
        crate::fixed::Fixed(telemetry.air_util_tx.unwrap_or(0.0))
    )?;
    for (slot, &listed) in listed.iter().enumerate() {
        let (ch, tx) = context.sf_airtime(slot);
        if !listed && ch < 0.05 && tx < 0.05 {
            continue;
        }
        if slot == UNKNOWN {
            write!(out, "\n? ChU:{ch:.1}%", ch = crate::fixed::Fixed(ch))?;
        } else {
            let sf = slot as u8 + SF_MIN;
            let star = if sf == tx_sf { "*" } else { "" };
            write!(
                out,
                "\nSF{sf}{star} ChU:{ch:.1}% TxU:{tx:.1}%",
                ch = crate::fixed::Fixed(ch),
                tx = crate::fixed::Fixed(tx)
            )?;
        }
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
    fn lists_the_main_sf_and_every_sf_with_traffic() {
        let mut context = TestContext::default();
        context.lora.spread_factor = 11;
        context.sf_air[slot_for_sf(9)] = (1.25, 0.0);
        context.sf_air[UNKNOWN] = (0.5, 0.0);
        let text = run(&mut context, "/nexus-local CHUTIL");
        assert_eq!(
            text,
            "OM CHUTIL:\nTotal ChU:3.5% TxU:0.8%\nSF9 ChU:1.2% TxU:0.0%\nSF11* ChU:0.0% TxU:0.0%\n? ChU:0.5%"
        );
        assert_eq!(run(&mut context, "/nexus-local MSF CHUTIL"), text);
        assert_eq!(
            run(&mut context, "/nexus-local MSF 7"),
            "OM: Unknown command 'MSF 7'"
        );
    }

    #[test]
    fn with_tier_on_its_sfs_are_listed_and_the_tx_tier_starred() {
        let mut context = TestContext::default();
        context.lora.spread_factor = 5;
        let mut madrid = oximesh_hybrid::multi_sf::MADRID.config;
        madrid.enabled = 1;
        context.vault.set_bytes(fields::MULTI_SF, &madrid.encode());
        let text = run(&mut context, "/nexus-local CHUTIL");
        assert!(text.contains("\nSF5 ChU"), "{text}");
        assert!(text.contains("\nSF6 ChU"), "{text}");
        assert!(text.contains("\nSF7* ChU"), "{text}");
        assert!(text.contains("\nSF8 ChU"), "{text}");
    }
}
