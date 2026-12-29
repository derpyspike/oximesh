// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Rate limits and INVALID filters, with C++ Nexus texts: `RATELIMIT`/`RL`
//! (limits in the vault), `RATELIMITSTAT`/`RLS` (live buckets) and
//! `INVALID`/`UNINVALID` (the `invalid_mask` filters).
//!
//! A rate limit only applies while its `RL_*` DROP tag is also on.

use core::fmt::Write as _;

use oximesh_firewall::meshtastic::{invalid_rule, Bucket};
use oximesh_store::nexus_vault::{fields, Field};

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `RATELIMIT` / `RL`.
pub const RATELIMIT: CommandSpec = CommandSpec {
    names: &["RATELIMIT", "RL"],
    usage: help_text!("RL [<bucket> <pkts/hr>|STATUS]"),
    summary: help_text!("Rate limits per bucket (with DROP RL_<bucket>)"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: ratelimit,
};

/// `RATELIMITSTAT` / `RLS`.
pub const RATELIMITSTAT: CommandSpec = CommandSpec {
    names: &["RATELIMITSTAT", "RLS"],
    usage: help_text!("RLS"),
    summary: help_text!("Rate-limit buckets: tokens and counters"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: buckets,
};

/// `INVALID` / `INVALIDS` / `INV`, and `UNINVALID` / `UNINV`.
pub const INVALID: CommandSpec = CommandSpec {
    names: &["INVALIDS", "INVALID", "INV", "UNINVALID", "UNINV"],
    usage: help_text!("INVALID [NULL|SPAIN|GERMANY|HW|ID]"),
    summary: help_text!("Drop implausible positions and NodeInfo"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: invalid,
};

/// Each bucket's name for `RL <name>`, its short alias and vault field.
const BUCKETS: [(Bucket, &str, &str, Field); 7] = [
    (Bucket::Text, "TEXT", "TX", fields::RL_TEXT_LIMIT),
    (Bucket::Trace, "TRACE", "TR", fields::RL_TRACE_LIMIT),
    (Bucket::Other, "OTHER", "OT", fields::RL_OTHER_LIMIT),
    (
        Bucket::NodeInfo,
        "NODEINFO",
        "NI",
        fields::RL_NODEINFO_LIMIT,
    ),
    (
        Bucket::Position,
        "POSITION",
        "PO",
        fields::RL_POSITION_LIMIT,
    ),
    (
        Bucket::Telemetry,
        "TELEMETRY",
        "TL",
        fields::RL_TELEMETRY_LIMIT,
    ),
    (Bucket::Private, "PRIVATE", "PR", fields::RL_PRIVATE_LIMIT),
];

/// Each INVALID filter's names and its label in the status view.
const FILTERS: [(u8, &[&str], &str); 5] = [
    (invalid_rule::NULL_ISLAND, &["NULL", "NULL_ISLAND"], "NULL"),
    (invalid_rule::SPAIN, &["SPAIN"], "SPAIN"),
    (invalid_rule::GERMANY, &["GERMANY"], "GERM"),
    (invalid_rule::HW_UNSET, &["HW_UNSET", "HW"], "HW"),
    (invalid_rule::ID_MISMATCH, &["ID_MISMATCH", "ID"], "ID"),
];

fn limits(context: &mut dyn NexusContext) -> [u16; 7] {
    let mut limits = [0; 7];
    context.with_vault(&mut |vault| limits = BUCKETS.map(|(.., field)| vault.u16(field)));
    limits
}

/// `bit` is an `RL_*` drop whose limit is 0, so it drops nothing.
pub(super) fn bucket_without_limit(context: &mut dyn NexusContext, bit: u8) -> bool {
    let limits = limits(context);
    Bucket::ALL
        .iter()
        .any(|bucket| bucket.enable_bit() == bit && limits[bucket.index()] == 0)
}

fn ratelimit(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start();
    let (target, value) = args
        .split_once(' ')
        .map(|(target, value)| (target, value.trim_start()))
        .unwrap_or((args, ""));
    let is = |name: &str| target.eq_ignore_ascii_case(name);

    if let Some((bucket, name, _, field)) = BUCKETS
        .iter()
        .find(|(_, name, alias, _)| is(name) || is(alias))
    {
        // The vault holds 10000 at most (C++).
        let Some(limit) = crate::args::number_in(value, 0..=10_000) else {
            let still = limits(context)[bucket.index()];
            write!(
                out,
                "OM: Usage RATELIMIT {name} <0-10000 pkts/hr>. Still {still}."
            )?;
            return Ok(());
        };
        let limit = limit as u16;
        context.with_vault(&mut |vault| vault.set_u16(*field, limit));
        context.fill_rate_limit_bucket(*bucket, limit);
        write!(out, "OM: RL {name} set to {limit} pkts/hr")?;
        if context.drop_mask() & (1 << bucket.enable_bit()) == 0 {
            write!(out, ". Not active: needs DROP RL_{name}")?;
        }
    } else if is("STATUS") || is("STAT") || is("BUCKETS") {
        return buckets(invocation, context, out);
    } else {
        let [tx, tr, ot, ni, po, tl, pr] = limits(context);
        write!(
            out,
            "OM RL Limits: TX:{tx} TR:{tr} OT:{ot} NI:{ni} PO:{po} TL:{tl} PR:{pr}"
        )?;
    }
    Ok(())
}

fn buckets(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let limits = limits(context);
    let drop_mask = context.drop_mask();
    out.line("OM: Paging RL buckets...")?;
    out.start_report("RL Buckets");
    let report = out.report();
    write!(
        report,
        "OM RL Buckets (live tokens / limit, since-boot counters):\n ID  Tokens/Limit  %Full  En?  Seen  Pass  Drop  Drop%\n"
    )?;
    for bucket in Bucket::ALL {
        let limit = limits[bucket.index()];
        let (tokens, counters) = context.rate_limit_bucket(bucket);
        let tokens = tokens.max(0.0);
        // C++ float maths, truncated to int.
        let full = if limit > 0 {
            ((tokens * 100.0 / f32::from(limit)) as i32).clamp(0, 999)
        } else {
            0
        };
        let dropped = if counters.seen > 0 {
            ((counters.dropped as f32 * 100.0 / counters.seen as f32) as i32).min(100)
        } else {
            0
        };
        let enabled = if drop_mask & (1 << bucket.enable_bit()) != 0 {
            "Y"
        } else {
            "N"
        };
        writeln!(
            report,
            " {}:  {tokens:5.1}/{limit:<5}  {full:3}%  {enabled}  {:5} {:5} {:5}  {dropped:3}%",
            bucket.code(),
            counters.seen,
            counters.passed,
            counters.dropped,
            tokens = crate::fixed::Fixed(tokens)
        )?;
    }
    Ok(())
}

fn invalid(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let command = invocation.command;
    let set = !command
        .get(..2)
        .is_some_and(|un| un.eq_ignore_ascii_case("UN"));
    let name = invocation.args.trim_start();
    let status = ["INVALIDS", "INVALID", "INV"]
        .iter()
        .any(|check| command.eq_ignore_ascii_case(check))
        && name.is_empty();
    let filter = FILTERS
        .iter()
        .find(|(_, names, _)| names.iter().any(|known| name.eq_ignore_ascii_case(known)));

    match filter {
        Some(&(rule, ..)) if !status => {
            context.with_vault(&mut |vault| {
                let mask = vault.u32(fields::INVALID_MASK);
                let mask = if set {
                    mask | 1 << rule
                } else {
                    mask & !(1 << rule)
                };
                vault.set_u32(fields::INVALID_MASK, mask);
            });
            write!(
                out,
                "OM: INVALID {name} {}",
                if set { "ACTIVE" } else { "DISABLED" }
            )?;
        }
        // Status, or a name C++ does not know.
        _ => {
            let mask = context.invalid_mask();
            let drops = context.firewall_stats().invalid;
            let show = |index: usize| {
                let (rule, _, label) = FILTERS[index];
                let on = if mask & (1 << rule) != 0 { "ON" } else { "OFF" };
                (label, on, drops[usize::from(rule)])
            };
            let rows = [show(0), show(1), show(2), show(3), show(4)];
            write!(out, "OM INVALID Rules:")?;
            for (index, (label, on, count)) in rows.iter().enumerate() {
                let separator = if index % 2 == 0 { '\n' } else { ' ' };
                write!(out, "{separator}{label}:{on} ({count})")?;
            }
        }
    }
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
        let _ = spec.answer(&invocation, context, &mut response);
        response
    }

    #[test]
    fn rl_sets_limits_and_fills_the_bucket_like_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(RATELIMIT, "/nexus-local RL NI 30", &mut context).reply(),
            "OM: RL NODEINFO set to 30 pkts/hr. Not active: needs DROP RL_NODEINFO"
        );
        // C++ wraps 70000 to 4464; OxiMesh refuses it (review NX-10).
        assert_eq!(
            run(RATELIMIT, "/nexus-local RATELIMIT text 70000", &mut context).reply(),
            "OM: Usage RATELIMIT TEXT <0-10000 pkts/hr>. Still 0."
        );
        assert_eq!(context.vault.u16(fields::RL_NODEINFO_LIMIT), 30);
        assert_eq!(context.limiter.tokens(Bucket::NodeInfo.index()), 30.0);
        assert_eq!(
            run(RATELIMIT, "/nexus-local RL", &mut context).reply(),
            "OM RL Limits: TX:0 TR:0 OT:0 NI:30 PO:0 TL:0 PR:0"
        );
        assert_eq!(
            run(RATELIMIT, "/nexus-local RL FOO 3", &mut context).reply(),
            "OM RL Limits: TX:0 TR:0 OT:0 NI:30 PO:0 TL:0 PR:0"
        );
    }

    #[test]
    fn rls_matches_the_cpp_table() {
        let mut context = TestContext::default();
        run(RATELIMIT, "/nexus-local RL NI 30", &mut context);
        context.drop_mask = 1 << Bucket::NodeInfo.enable_bit();
        let response = run(RATELIMITSTAT, "/nexus-local RLS", &mut context);
        assert_eq!(response.reply(), "OM: Paging RL buckets...\n");
        assert_eq!(
            response.report_text(),
            "OM RL Buckets:\nOM RL Buckets (live tokens / limit, since-boot counters):\n ID  Tokens/Limit  %Full  En?  Seen  Pass  Drop  Drop%\n \
             TX:    0.0/0        0%  N      0     0     0    0%\n \
             TR:    0.0/0        0%  N      0     0     0    0%\n \
             OT:    0.0/0        0%  N      0     0     0    0%\n \
             NI:   30.0/30     100%  Y      0     0     0    0%\n \
             PO:    0.0/0        0%  N      0     0     0    0%\n \
             TL:    0.0/0        0%  N      0     0     0    0%\n \
             PR:    0.0/0        0%  N      0     0     0    0%\n"
        );
    }

    #[test]
    fn invalid_switches_filters_and_shows_counts() {
        let mut context = TestContext::default();
        assert_eq!(
            run(INVALID, "/nexus-local INVALID spain", &mut context).reply(),
            "OM: INVALID spain ACTIVE"
        );
        assert_eq!(
            run(INVALID, "/nexus-local INV HW", &mut context).reply(),
            "OM: INVALID HW ACTIVE"
        );
        assert_eq!(context.vault.u32(fields::INVALID_MASK), 0b1010);
        context.stats.invalid = [0, 7, 0, 1, 0];
        assert_eq!(
            run(INVALID, "/nexus-local INVALIDS", &mut context).reply(),
            "OM INVALID Rules:\nNULL:OFF (0) SPAIN:ON (7)\nGERM:OFF (0) HW:ON (1)\nID:OFF (0)"
        );
        assert_eq!(
            run(INVALID, "/nexus-local UNINV HW", &mut context).reply(),
            "OM: INVALID HW DISABLED"
        );
        assert_eq!(context.vault.u32(fields::INVALID_MASK), 0b0010);
        assert!(run(INVALID, "/nexus-local INVALID MARS", &mut context)
            .reply()
            .starts_with("OM INVALID Rules:"));
        // Review NX-10: no value, garbage or out of range changes nothing.
        let before = context.vault.u16(fields::RL_TEXT_LIMIT);
        for line in [
            "/nexus-local RATELIMIT TEXT",
            "/nexus-local RATELIMIT TEXT abc",
            "/nexus-local RATELIMIT TEXT 70000",
            "/nexus-local RATELIMIT TEXT -1",
        ] {
            let reply = run(RATELIMIT, line, &mut context);
            assert!(
                reply.reply().starts_with("OM: Usage RATELIMIT TEXT"),
                "{line}"
            );
        }
        assert_eq!(context.vault.u16(fields::RL_TEXT_LIMIT), before);
    }
}
