// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `RELAYS`/`RY`, `SORTEDRELAYSTATS`/`SRY`, `HOPSTATS`/`HS` and
//! `HOPMATRIX`/`HM` over the [`crate::traffic`] counters, with the C++
//! texts.
// A command left out of the image leaves its helpers unused.
#![cfg_attr(
    any(feature = "no-cmd-packetstats", feature = "no-cmd-relaystats"),
    allow(dead_code, unused_imports)
)]

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::relay_names;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::traffic::RelayCounter;

/// `RELAYS` / `RY`.
#[cfg(not(feature = "no-cmd-relaystats"))]
pub const RELAYS: CommandSpec = CommandSpec {
    names: &["RELAYS", "RY"],
    usage: help_text!("RELAYS [<relay byte>]"),
    summary: help_text!("Packets heard per relay byte (direct and relayed)"),
    category: Category::Stats,
    scope: Scope::Any,
    run: relays,
};

/// `SORTEDRELAYSTATS` / `SRY`.
#[cfg(not(feature = "no-cmd-relaystats"))]
pub const SRY: CommandSpec = CommandSpec {
    names: &["SORTEDRELAYSTATS", "SRY"],
    usage: help_text!("SRY [<top N>]"),
    summary: help_text!("Relay stats sorted by total, busiest first"),
    category: Category::Stats,
    scope: Scope::Any,
    run: sorted_relays,
};

/// `HOPSTATS` / `HS`.
#[cfg(not(feature = "no-cmd-packetstats"))]
pub const HOPSTATS: CommandSpec = CommandSpec {
    names: &["HOPSTATS", "HS"],
    usage: help_text!("HOPSTATS"),
    summary: help_text!("Received packets by hops used"),
    category: Category::Stats,
    scope: Scope::Any,
    run: hop_stats,
};

/// `HOPMATRIX` / `HM`.
#[cfg(not(feature = "no-cmd-packetstats"))]
pub const HOPMATRIX: CommandSpec = CommandSpec {
    names: &["HOPMATRIX", "HM"],
    usage: help_text!("HOPMATRIX"),
    summary: help_text!("Received packets by hop start and hops used"),
    category: Category::Stats,
    scope: Scope::Any,
    run: hop_matrix,
};

fn relays(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if !args.is_empty() {
        let Some(id) = crate::args::relay_id(args) else {
            crate::args::not_a_relay(out, args)?;
            return Ok(());
        };
        let mut counter = RelayCounter::default();
        context.with_traffic(&mut |stats| counter = stats.relays[usize::from(id)]);
        let names = relay_names::<63>(context, id);
        write!(
            out,
            "Relay *{id:02x} ({}) Stats:\nDirect: {}\nRelayed: {}\nTotal: {}",
            if names.is_empty() { "Unknown" } else { &names },
            counter.direct,
            counter.relayed,
            counter.total()
        )?;
        return Ok(());
    }

    out.start_report("Relay Stats");
    let mut active = 0;
    for id in 0..=255u8 {
        let mut counter = RelayCounter::default();
        context.with_traffic(&mut |stats| counter = stats.relays[usize::from(id)]);
        if counter.direct == 0 && counter.relayed == 0 {
            continue;
        }
        let names = relay_names::<31>(context, id);
        let _ = writeln!(
            out.report(),
            "*{id:02x} ({}): D:{} R:{} T:{}",
            if names.is_empty() { "??" } else { &names },
            counter.direct,
            counter.relayed,
            counter.total()
        );
        active += 1;
    }
    if active == 0 {
        let _ = write!(out.report(), "No traffic recorded.");
    }
    write!(out, "OM: Paging RELAYS ({active} active) to mesh...")?;
    Ok(())
}

/// The relays as C++ sorts them: total descending, then byte ascending.
/// `after` is the last one shown; returns the next.
fn next_relay(relays: &[RelayCounter; 256], after: Option<(u32, u8)>) -> Option<(u32, u8)> {
    // Order key: higher total first, then lower id.
    let before = |a: (u32, u8), b: (u32, u8)| a.0 > b.0 || (a.0 == b.0 && a.1 < b.1);
    let mut best: Option<(u32, u8)> = None;
    for (id, counter) in relays.iter().enumerate() {
        let key = (counter.total(), id as u8);
        if key.0 == 0 || after.is_some_and(|after| !before(after, key)) {
            continue;
        }
        if best.is_none_or(|best| before(key, best)) {
            best = Some(key);
        }
    }
    best
}

fn sorted_relays(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    let limit = if args.is_empty() {
        u32::MAX
    } else {
        // atoi; zero or garbage shows no rows.
        u32::try_from(crate::args::int(args)).unwrap_or(0)
    };
    let (mut active, mut grand) = (0u32, 0u32);
    context.with_traffic(&mut |stats| {
        for (_, counter) in stats.active_relays() {
            active += 1;
            grand = grand.wrapping_add(counter.total());
        }
    });

    out.start_report("Sorted Relay Stats");
    if active == 0 || limit == 0 {
        let _ = write!(out.report(), "No traffic recorded.");
        write!(
            out,
            "OM: Paging sorted relay stats (0 of {active} active)..."
        )?;
        return Ok(());
    }
    let shown = limit.min(active);
    let mut after = None;
    for _ in 0..shown {
        let mut next = None;
        let mut counter = RelayCounter::default();
        context.with_traffic(&mut |stats| {
            next = next_relay(&stats.relays, after);
            if let Some((_, id)) = next {
                counter = stats.relays[usize::from(id)];
            }
        });
        let Some((total, id)) = next else {
            break;
        };
        after = next;
        let names = relay_names::<31>(context, id);
        let percent = if grand > 0 {
            total as f32 * 100.0 / grand as f32
        } else {
            0.0
        };
        let _ = writeln!(
            out.report(),
            "*{id:02x} ({}): D:{} R:{} T:{total} ({percent:.1}%)",
            if names.is_empty() { "??" } else { &names },
            counter.direct,
            counter.relayed,
            percent = crate::fixed::Fixed(percent)
        );
    }
    write!(
        out,
        "OM: Paging sorted relay stats ({shown} of {active} active)..."
    )?;
    Ok(())
}

fn hop_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut summary = [0u32; 8];
    let mut total = 0u32;
    context.with_traffic(&mut |stats| {
        for row in &stats.hop_matrix {
            for (used, count) in row.iter().enumerate() {
                summary[used] = summary[used].wrapping_add(*count);
                total = total.wrapping_add(*count);
            }
        }
    });
    writeln!(out, "OM HOPSTATS (T:{total}):")?;
    for (hops, count) in summary.iter().enumerate() {
        if *count > 0 || hops < 3 {
            write!(out, "H{hops}:{count} ")?;
            if hops == 3 {
                writeln!(out)?;
            }
        }
    }
    Ok(())
}

fn hop_matrix(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut matrix = [[0u32; 8]; 8];
    context.with_traffic(&mut |stats| matrix = stats.hop_matrix);
    out.start_report("Hop Matrix");
    let _ = writeln!(out.report(), "S\\U: 0 1 2 3 4 5 6 7");
    for (start, row) in matrix.iter().enumerate() {
        let _ = write!(out.report(), "S{start}: ");
        for count in &row[..=start] {
            let _ = write!(out.report(), "{count} ");
        }
        let _ = writeln!(out.report());
    }
    write!(out, "OM: Paging hop matrix...")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> (String, String) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        spec.answer(&invocation, context, &mut response).unwrap();
        (response.reply().into(), response.report_text().into())
    }

    fn busy() -> TestContext {
        let mut context = TestContext::default();
        // Test NodeDB: Uxie !0a1b2c67, Vulp !2c3d4ef0.
        context.traffic.relays[0x67] = RelayCounter {
            direct: 5,
            relayed: 1,
        };
        context.traffic.relays[0xF0] = RelayCounter {
            direct: 0,
            relayed: 6,
        };
        context.traffic.relays[0x02] = RelayCounter {
            direct: 1,
            relayed: 0,
        };
        context.traffic.hop_matrix[3][0] = 7;
        context.traffic.hop_matrix[3][1] = 2;
        context.traffic.hop_matrix[7][4] = 1;
        context
    }

    #[test]
    fn relays_single_and_list() {
        let mut context = busy();
        let (reply, _) = run(&mut context, &RELAYS, "/nexus-local RY 0x67");
        assert_eq!(
            reply,
            "Relay *67 (Uxie) Stats:\nDirect: 5\nRelayed: 1\nTotal: 6"
        );
        let (reply, _) = run(&mut context, &RELAYS, "/nexus-local RELAYS a4");
        assert_eq!(
            reply,
            "Relay *a4 (Unknown) Stats:\nDirect: 0\nRelayed: 0\nTotal: 0"
        );
        let (reply, report) = run(&mut context, &RELAYS, "/nexus-local RELAYS");
        assert_eq!(reply, "OM: Paging RELAYS (3 active) to mesh...");
        assert_eq!(
            report,
            "OM Relay Stats:\n*02 (??): D:1 R:0 T:1\n*67 (Uxie): D:5 R:1 T:6\n*f0 (Vulp): D:0 R:6 T:6\n"
        );
        let (reply, report) = run(&mut TestContext::default(), &RELAYS, "/nexus-local RY");
        assert_eq!(reply, "OM: Paging RELAYS (0 active) to mesh...");
        assert_eq!(report, "OM Relay Stats:\nNo traffic recorded.");
    }

    #[test]
    fn sorted_by_total_then_byte() {
        let mut context = busy();
        let (reply, report) = run(&mut context, &SRY, "/nexus-local SRY");
        assert_eq!(reply, "OM: Paging sorted relay stats (3 of 3 active)...");
        assert_eq!(
            report,
            "OM Sorted Relay Stats:\n*67 (Uxie): D:5 R:1 T:6 (46.2%)\n*f0 (Vulp): D:0 R:6 T:6 (46.2%)\n*02 (??): D:1 R:0 T:1 (7.7%)\n"
        );
        let (reply, _) = run(&mut context, &SRY, "/nexus-local SORTEDRELAYSTATS 1");
        assert_eq!(reply, "OM: Paging sorted relay stats (1 of 3 active)...");
        let (reply, report) = run(&mut context, &SRY, "/nexus-local SRY x");
        assert_eq!(reply, "OM: Paging sorted relay stats (0 of 3 active)...");
        assert_eq!(report, "OM Sorted Relay Stats:\nNo traffic recorded.");
    }

    #[test]
    fn hop_views() {
        let mut context = busy();
        let (reply, _) = run(&mut context, &HOPSTATS, "/nexus-local HS");
        assert_eq!(reply, "OM HOPSTATS (T:10):\nH0:7 H1:2 H2:0 H4:1 ");
        let (reply, report) = run(&mut context, &HOPMATRIX, "/nexus-local HM");
        assert_eq!(reply, "OM: Paging hop matrix...");
        assert!(report.starts_with("OM Hop Matrix:\nS\\U: 0 1 2 3 4 5 6 7\nS0: 0 \nS1: 0 0 \n"));
        assert!(report.contains("S3: 7 2 0 0 \n"));
        assert!(report.ends_with("S7: 0 0 0 0 1 0 0 0 \n"));
    }
}
