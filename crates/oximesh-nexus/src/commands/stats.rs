// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Packet and router counters.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `STATS`.
pub const STATS: CommandSpec = CommandSpec {
    names: &["STATS"],
    usage: help_text!("STATS"),
    summary: help_text!("Packet counters and node database size"),
    category: Category::Stats,
    scope: Scope::Any,
    run: stats,
};

fn stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let stats = context.stats();
    // C++ counts a frame with a bad CRC as received, then as bad.
    let rx = stats.rx_good + stats.rx_bad;
    let percent = |part: u32| {
        (u64::from(part) * 100)
            .checked_div(u64::from(rx))
            .unwrap_or(0)
    };
    writeln!(out, "OM STATS:")?;
    writeln!(out, "TX:{} RX:{rx}", stats.tx)?;
    writeln!(
        out,
        "Bad:{}({}%) Dp:{}({}%)",
        stats.rx_bad,
        percent(stats.rx_bad),
        stats.rx_dupe,
        percent(stats.rx_dupe)
    )?;
    writeln!(
        out,
        "Relay:{} Can:{}",
        stats.tx_relay, stats.tx_relay_canceled
    )?;
    write!(out, "Drop:{} Noise:", stats.tx_drop)?;
    match stats.noise_dbm {
        Some(noise) => writeln!(out, "{noise}")?,
        // Not measured yet; shown as unknown rather than a made-up floor.
        None => writeln!(out, "--")?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::STATS;
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    #[test]
    fn stats_reports_counters() {
        let invocation = parse("/nexus-local STATS").unwrap();
        let mut context = TestContext::default();
        let mut response = Response::new();
        STATS
            .answer(&invocation, &mut context, &mut response)
            .unwrap();
        let text = response.reply();
        // Phantump's numbers in the test context, layout of C++ `STATS`.
        assert_eq!(
            text,
            "OM STATS:\nTX:4 RX:25\nBad:0(0%) Dp:16(64%)\nRelay:0 Can:0\nDrop:0 Noise:-108\n"
        );
    }
}
