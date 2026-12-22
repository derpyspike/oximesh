// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `BLE [STATUS|dBm]` (Nexus 2.8.301): the Bluetooth TX power, changed
//! live and not saved; the stack's boot power returns on restart.

use core::fmt::Write as _;

use crate::args::{skip_token, strtol};
use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `BLE`.
pub const BLE: CommandSpec = CommandSpec {
    names: &["BLE"],
    usage: help_text!("BLE [STATUS|dBm]"),
    summary: help_text!("Bluetooth TX power until reboot"),
    category: Category::System,
    scope: Scope::Any,
    run: ble,
};

fn ble(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(power) = context.ble_power() else {
        write!(out, "OM BLE: no Bluetooth on this build")?;
        return Ok(());
    };
    let arg = skip_token(invocation.line);
    if arg.is_empty() || arg.eq_ignore_ascii_case("STATUS") {
        write!(out, "OM BLE: tx={} dBm", power.dbm)?;
        return Ok(());
    }
    if !power.settable {
        // OxiMesh only: the ESP32-S3 controller takes its power at start-up.
        write!(
            out,
            "OM BLE: tx={} dBm, fixed on this build (no live Bluetooth power setting)",
            power.dbm
        )?;
        return Ok(());
    }
    let applied = match strtol(arg) {
        (Some(dbm), "") => i32::try_from(dbm)
            .ok()
            .and_then(|dbm| context.set_ble_power(dbm)),
        _ => None,
    };
    match applied {
        Some(dbm) => write!(out, "OM BLE: tx={dbm} dBm applied (until reboot)")?,
        None => write!(out, "OM BLE: usage BLE [STATUS|dBm], dBm {}", power.help)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::{BlePower, TestContext};
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> StdString {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        response.reply().into()
    }

    #[test]
    fn without_bluetooth_it_says_so() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local BLE 4"),
            "OM BLE: no Bluetooth on this build"
        );
    }

    #[test]
    fn the_power_changes_until_reboot() {
        let mut context = TestContext {
            ble: Some(BlePower {
                dbm: 0,
                settable: true,
                help: "-40|-20|-16|-12|-8|-4|0|2..8",
            }),
            ..TestContext::default()
        };
        assert_eq!(run(&mut context, "/nexus-local BLE"), "OM BLE: tx=0 dBm");
        assert_eq!(
            run(&mut context, "/nexus-local BLE status"),
            "OM BLE: tx=0 dBm"
        );
        assert_eq!(
            run(&mut context, "/nexus-local BLE -8"),
            "OM BLE: tx=-8 dBm applied (until reboot)"
        );
        assert_eq!(run(&mut context, "/nexus-local BLE"), "OM BLE: tx=-8 dBm");
        for bad in ["BLE 1", "BLE 4dB", "BLE LOW", "BLE 99999999999"] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local {bad}")),
                "OM BLE: usage BLE [STATUS|dBm], dBm -40|-20|-16|-12|-8|-4|0|2..8",
                "{bad}"
            );
        }
    }

    #[test]
    fn a_fixed_power_is_shown_not_changed() {
        let mut context = TestContext {
            ble: Some(BlePower {
                dbm: 9,
                settable: false,
                help: "",
            }),
            ..TestContext::default()
        };
        assert_eq!(run(&mut context, "/nexus-local BLE"), "OM BLE: tx=9 dBm");
        assert_eq!(
            run(&mut context, "/nexus-local BLE 3"),
            "OM BLE: tx=9 dBm, fixed on this build (no live Bluetooth power setting)"
        );
    }
}
