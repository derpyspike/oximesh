// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Wall-clock commands.

use core::fmt::Write as _;

use crate::args::Args;
use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::write_date_time;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// Minimum accepted epoch: the oracle rejects older values.
const MIN_EPOCH: u32 = 1_700_000_000;

/// `TIME`.
pub const TIME: CommandSpec = CommandSpec {
    names: &["TIME"],
    usage: help_text!("TIME"),
    summary: help_text!("Current wall clock and uptime"),
    category: Category::System,
    scope: Scope::Any,
    run: time,
};

/// `SETTIME`.
pub const SETTIME: CommandSpec = CommandSpec {
    names: &["SETTIME"],
    usage: help_text!("SETTIME <epoch_seconds>"),
    summary: help_text!("Set the wall clock from Unix epoch seconds"),
    category: Category::System,
    scope: Scope::Any,
    run: settime,
};

fn time(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let time = context.time();
    writeln!(out, "OM TIME ({}):", time.quality)?;
    writeln!(out, "UTC: {}", time.utc)?;
    // C++ shows local time from the configured time zone here. OxiMesh does
    // not apply time zones yet, so LOC is UTC.
    write!(out, "LOC: ")?;
    write_date_time(out, time.utc)?;
    writeln!(out)?;
    Ok(())
}

fn settime(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut args = Args::new(invocation.args);
    let epoch = args.next_u32()?;
    if epoch < MIN_EPOCH {
        writeln!(out, "OM: Time rejected (epoch older than {MIN_EPOCH})")?;
        return Err(CommandError::InvalidArgument);
    }
    context.set_epoch_seconds(epoch);
    writeln!(out, "OM: Time set to {epoch}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SETTIME, TIME};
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
    fn time_reports_epoch_and_uptime() {
        let mut context = TestContext::default();
        let text = run(TIME, "/nexus-local TIME", &mut context);
        assert_eq!(
            text,
            "OM TIME (NTP):\nUTC: 1700000000\nLOC: 2023-11-14 22:13:20\n"
        );
    }

    #[test]
    fn settime_updates_the_clock_and_rejects_old_values() {
        let mut context = TestContext::default();
        let text = run(SETTIME, "/nexus-local SETTIME 1800000000", &mut context);
        assert!(text.contains("Time set to 1800000000"));
        assert_eq!(context.epoch, 1_800_000_000);

        let invocation = parse("/nexus-local SETTIME 1600000000").unwrap();
        let mut response = Response::new();
        assert!(SETTIME
            .answer(&invocation, &mut context, &mut response)
            .is_err());
        assert!(response.reply().contains("Time rejected"));
    }
}
