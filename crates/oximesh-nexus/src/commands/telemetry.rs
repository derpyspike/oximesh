// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Position and telemetry commands.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `POS`.
pub const POS: CommandSpec = CommandSpec {
    names: &["POS"],
    usage: help_text!("POS"),
    summary: help_text!("Last known position fix"),
    category: Category::Telemetry,
    scope: Scope::Any,
    run: pos,
};

/// `TELEMETRY`.
pub const TELEMETRY: CommandSpec = CommandSpec {
    names: &["TELEMETRY"],
    usage: help_text!("TELEMETRY"),
    summary: help_text!("Battery, airtime and uptime telemetry"),
    category: Category::Telemetry,
    scope: Scope::Any,
    run: telemetry,
};

/// `UTIL`.
pub const UTIL: CommandSpec = CommandSpec {
    names: &["UTIL"],
    usage: help_text!("UTIL"),
    summary: help_text!("Channel utilization and transmit airtime"),
    category: Category::Telemetry,
    scope: Scope::Any,
    run: util,
};

fn pos(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(position) = context.position() else {
        writeln!(out, "OM POS: No fix.")?;
        return Ok(());
    };
    writeln!(out, "OM POS [EXT]:")?;
    writeln!(
        out,
        "Lat:{:.5} Lon:{:.5}",
        crate::fixed::Fixed(position.latitude_i as f32 / 10_000_000.0),
        crate::fixed::Fixed(position.longitude_i as f32 / 10_000_000.0)
    )?;
    writeln!(out, "Alt:{}m", position.altitude)?;
    Ok(())
}

fn telemetry(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    super::hardware::Reading::Telemetry.answer(context, out)
}

pub(super) fn show(context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    let telemetry = context.telemetry();
    writeln!(out, "OM TELEMETRY:")?;
    writeln!(
        out,
        "ChU:{:.1}% TxU:{:.1}%",
        crate::fixed::Fixed(telemetry.channel_utilization.unwrap_or(0.0)),
        crate::fixed::Fixed(telemetry.air_util_tx.unwrap_or(0.0))
    )?;
    // C++ always prints the device line, with 0 for what it does not know.
    writeln!(
        out,
        "DB:{:.2}V({}%)",
        crate::fixed::Fixed(telemetry.voltage_mv.unwrap_or(0) as f32 / 1000.0),
        telemetry.battery_level.unwrap_or(0)
    )?;
    Ok(())
}

fn util(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let telemetry = context.telemetry();
    writeln!(out, "OM UTIL:")?;
    writeln!(
        out,
        "ChUtil: {:.2}%",
        crate::fixed::Fixed(telemetry.channel_utilization.unwrap_or(0.0))
    )?;
    writeln!(
        out,
        "TxUtil: {:.2}%",
        crate::fixed::Fixed(telemetry.air_util_tx.unwrap_or(0.0))
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{POS, TELEMETRY, UTIL};
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(
        spec: crate::command::CommandSpec,
        line: &str,
        context: &mut TestContext,
    ) -> heapless::String<1024> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        spec.answer(&invocation, context, &mut response).unwrap();
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn pos_renders_coordinates() {
        let mut context = TestContext::default();
        let text = run(POS, "/nexus-local POS", &mut context);
        assert!(text.contains("Lat:40.41600 Lon:-3.70300"));
        assert!(text.contains("Alt:650m"));
    }

    #[test]
    fn telemetry_and_util_show_power_and_airtime() {
        let mut context = TestContext::default();
        let text = run(TELEMETRY, "/nexus-local TELEMETRY", &mut context);
        assert!(text.contains("ChU:3.5% TxU:0.8%"));
        assert!(text.contains("DB:4.01V(88%)"));

        let text = run(UTIL, "/nexus-local UTIL", &mut context);
        assert!(text.contains("OM UTIL:\nChUtil: 3.50%\nTxUtil: 0.80%"));
    }
}
