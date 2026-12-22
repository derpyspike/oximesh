// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `HOPSCALE`/`HSC`: HopScaling's live state, and `HSC WANTS`: the hop
//! limit it puts on our routine broadcasts. C++ runs the paged lines
//! together; we keep one per line.

use core::fmt::Write as _;

use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

command!(
    HOPSCALE,
    ["HOPSCALE", "HSC"],
    Routing,
    "HOPSCALE [WANTS]",
    "HopScaling state and the hop limit it wants",
    hopscale
);

fn hopscale(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_start_matches(' ');
    let wants = sub.eq_ignore_ascii_case("WANTS");
    if !sub.is_empty() && !wants {
        write!(out, "OM: Unknown HSC subcommand '{sub}' (try WANTS)")?;
        return Ok(());
    }
    let Some(hs) = context.hop_scale() else {
        let title = if wants { "HSC WANTS" } else { "HOPSCALE" };
        write!(
            out,
            "OM {title}: module not active (HAS_VARIABLE_HOPS excluded?)"
        )?;
        return Ok(());
    };
    let cap = hs.user_hop.min(hs.required_hop);
    if wants {
        out.start_report("HSC WANTS");
        let report = out.report();
        let _ = writeln!(
            report,
            "OM HSC WANTS: user={} want={} cap={cap}",
            hs.user_hop, hs.required_hop
        );
        for port in ["POSITION", "TELEMETRY", "NODEINFO", "NEIGHBORINFO"] {
            let _ = writeln!(report, "{port}:{cap}");
        }
        return Ok(());
    }
    let politeness = if hs.politeness <= 0.26 {
        "STRICT"
    } else if hs.politeness >= 0.99 {
        "GENEROUS"
    } else {
        "DEFAULT"
    };
    out.start_report("HOPSCALE");
    let report = out.report();
    let _ = writeln!(
        report,
        "OM HOPSCALE: status={}  entries={}/128 ({}%)  samp=1/{}  filt=1/{}",
        if hs.entries > 0 { "ACTIVE" } else { "EMPTY" },
        hs.entries,
        hs.fill_pct,
        hs.sampling,
        hs.filtering
    );
    let _ = writeln!(
        report,
        "lastSuggestedHop: {}/7  lastRequiredHop: {}  politeness: {:.2} ({politeness})",
        hs.suggested_hop,
        hs.required_hop,
        crate::fixed::Fixed(hs.politeness)
    );
    let _ = write!(report, "perHop [h0..h7]: [");
    join(report, &hs.per_hop);
    let _ = writeln!(report, "]  total={}", hs.per_hop_total);
    let [new, returning, lapsed, older, aging] = hs.trend;
    let _ = writeln!(
        report,
        "trend: new={new} returning={returning} lapsed={lapsed} olderThan4h={older} agingOut={aging}"
    );
    let _ = write!(report, "perHour [h0..h12] (scaled): [");
    join(report, &hs.per_hour);
    let _ = writeln!(report, "]");
    let _ = writeln!(
        report,
        "hopscale wants: PO:{cap} TL:{cap} NI:{cap} NBI:{cap}"
    );
    Ok(())
}

fn join(report: &mut impl core::fmt::Write, values: &[u16]) {
    for (i, value) in values.iter().enumerate() {
        let _ = write!(report, "{}{value}", if i == 0 { "" } else { " " });
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;
    use std::vec::Vec;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::{HopScaleView, TestContext};
    use crate::invocation::parse;
    use crate::response::Signature;

    fn run(context: &mut TestContext, line: &str) -> Vec<String> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        response
            .messages(Signature::Unsigned)
            .iter()
            .map(|m| String::from(m.as_str()))
            .collect()
    }

    #[test]
    fn texts_as_phantump() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local HSC"),
            ["🔴 OM HOPSCALE: module not active (HAS_VARIABLE_HOPS excluded?)"]
        );
        // Phantump's state on 2026-11-28.
        context.hop_scale = Some(HopScaleView {
            entries: 18,
            fill_pct: 14,
            sampling: 1,
            filtering: 1,
            suggested_hop: 7,
            required_hop: 7,
            politeness: 1.0,
            per_hop: [5, 0, 0, 0, 0, 0, 0, 0],
            per_hop_total: 5,
            trend: [0, 2, 1, 0, 0],
            per_hour: [2, 2, 2, 5, 2, 2, 2, 1, 1, 1, 2, 1, 2],
            user_hop: 3,
        });
        let pages: String = run(&mut context, "/nexus-local HOPSCALE")
            .iter()
            .map(|page| page.split_once(": ").unwrap().1)
            .collect();
        assert!(pages.starts_with(
            "OM HOPSCALE:\nOM HOPSCALE: status=ACTIVE  entries=18/128 (14%)  samp=1/1  filt=1/1\n"
        ));
        assert!(pages
            .contains("lastSuggestedHop: 7/7  lastRequiredHop: 7  politeness: 1.00 (GENEROUS)\n"));
        assert!(pages.contains("perHop [h0..h7]: [5 0 0 0 0 0 0 0]  total=5\n"));
        assert!(pages.contains("perHour [h0..h12] (scaled): [2 2 2 5 2 2 2 1 1 1 2 1 2]\n"));
        assert!(pages.contains("hopscale wants: PO:3 TL:3 NI:3 NBI:3"));
        assert_eq!(
            run(&mut context, "/nexus-local HSC WANTS"),
            ["P1: OM HSC WANTS:\nOM HSC WANTS: user=3 want=7 cap=3\nPOSITION:3\nTELEMETRY:3\nNODEINFO:3\nNEIGHBORINFO:3\n"]
        );
        assert_eq!(
            run(&mut context, "/nexus-local HSC FOO"),
            ["🔴 OM: Unknown HSC subcommand 'FOO' (try WANTS)"]
        );
    }
}
