// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `FIREWALL` / `FW` status and the output drops (`OUTDROP`, `UNOUTDROP`,
//! `OUTDROPS`, `HEXOUTDROPS`, `SETHEXOUT`), with C++ Nexus texts.

use core::fmt::Write as _;

use oximesh_firewall::meshtastic::{bit, EGRESS_TAGS, FIREWALL_LABELS, OUTDROPS_LABELS};

use crate::command::{Category, CommandSpec, CommandTable, Scope};
use crate::commands::COMMANDS;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `FIREWALL` / `FW`.
pub const FIREWALL: CommandSpec = CommandSpec {
    names: &["FIREWALL", "FW"],
    usage: help_text!("FIREWALL [DROPS|OUTDROPS|INVALIDS]"),
    summary: help_text!("Firewall status, or one section such as FW OUTDROPS"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: firewall,
};

/// `OUTDROP`.
pub const OUTDROP: CommandSpec = CommandSpec {
    names: &["OUTDROP"],
    usage: help_text!("OUTDROP <NI|PO|TL|TR|AD|RO>"),
    summary: help_text!("Stop sending our own packets of a kind"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: outdrop,
};

/// `UNOUTDROP`.
pub const UNOUTDROP: CommandSpec = CommandSpec {
    names: &["UNOUTDROP"],
    usage: help_text!("UNOUTDROP <NI|PO|TL|TR|AD|RO>"),
    summary: help_text!("Send our own packets of a kind again"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: outdrop,
};

/// `OUTDROPS`.
pub const OUTDROPS: CommandSpec = CommandSpec {
    names: &["OUTDROPS"],
    usage: help_text!("OUTDROPS"),
    summary: help_text!("List the active output drops"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: outdrops,
};

/// `HEXOUTDROPS`.
pub const HEXOUTDROPS: CommandSpec = CommandSpec {
    names: &["HEXOUTDROPS"],
    usage: help_text!("HEXOUTDROPS"),
    summary: help_text!("Show the output drop mask as hex"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: hexoutdrops,
};

/// `SETHEXOUT`.
pub const SETHEXOUT: CommandSpec = CommandSpec {
    names: &["SETHEXOUT"],
    usage: help_text!("SETHEXOUT <hex>"),
    summary: help_text!("Set the whole output drop mask from hex"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: sethexout,
};

/// The sections `FW <section>` shows: the status form of these commands.
const DROPS_VIEW: &str = "DROPS";
const OUTDROPS_VIEW: &str = "OUTDROPS";
const INVALIDS_VIEW: &str = "INVALIDS";

fn firewall(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let section = invocation.args.trim();
    if !section.is_empty() {
        // `FW <section>` shows one section, as the C++ docs describe it.
        // C++ handed any text to the dispatcher, so FW REBOOT rebooted:
        // only the three section views are run here (Jenny, 2026-12-05).
        let Some(spec) = [DROPS_VIEW, OUTDROPS_VIEW, INVALIDS_VIEW]
            .into_iter()
            .find(|name| section.eq_ignore_ascii_case(name))
            .and_then(|name| CommandTable::new(COMMANDS).find(name))
        else {
            write!(
                out,
                "OM FW: unknown section, try DROPS, OUTDROPS or INVALIDS"
            )?;
            return Ok(());
        };
        let mut sub = *invocation;
        sub.command = section;
        sub.args = "";
        sub.line = section;
        return (spec.run)(&sub, context, out);
    }

    let drop_mask = context.drop_mask();
    let out_mask = context.out_drop_mask();
    out.line("OM: Paging firewall status...")?;
    out.start_report("FW STATUS");
    let report = out.report();
    let (allow, block) = context.private_lists();
    write!(report, "== DROPS ==")?;
    write_labels(report, FIREWALL_LABELS, drop_mask)?;
    writeln!(report)?;
    // The PR lists in short form, when in use.
    for (label, list) in [("WL:", &allow), ("BL:", &block)] {
        if list.iter().any(|&entry| entry != 0) {
            write!(report, "{label}")?;
            for entry in list.iter().filter(|&&entry| entry != 0) {
                write!(report, " 0x{entry:X}")?;
            }
            writeln!(report)?;
        }
    }
    write!(report, "\n== OUTDROPS ==")?;
    write_labels(report, OUTDROPS_LABELS, out_mask)?;
    if drop_mask & (1 << bit::FAV_BYPASS) != 0 {
        write!(report, "FB ")?;
    }
    write!(
        report,
        "\n\n== HEX ==\nDROPS:     0x{drop_mask:016X}\nOUTDROPS:  0x{out_mask:016X}\n\n"
    )?;

    // Each INVALID filter with its drop count since boot.
    let invalid = context.invalid_mask();
    let drops = context.firewall_stats().invalid;
    writeln!(report, "== INVALID ==")?;
    for (bit, label) in ["NULL", "SPAIN", "GERM", "HW", "ID"].iter().enumerate() {
        let on = if invalid & (1 << bit) != 0 {
            "ON"
        } else {
            "OFF"
        };
        let separator = if bit == 4 { "\n\n" } else { " " };
        write!(report, "{label}:{on}({}){separator}", drops[bit])?;
    }
    write_list(report, "== PRALLOW ==", &allow)?;
    write_list(report, "== PRBLOCK ==", &block)?;
    Ok(())
}

fn write_labels(
    out: &mut impl core::fmt::Write,
    labels: &[(&str, u8)],
    mask: u64,
) -> core::fmt::Result {
    for (label, bit) in labels {
        if mask & (1 << bit) != 0 {
            write!(out, "{label} ")?;
        }
    }
    Ok(())
}

fn write_list(out: &mut impl core::fmt::Write, title: &str, list: &[u32]) -> core::fmt::Result {
    write!(out, "{title}")?;
    let mut any = false;
    for &entry in list.iter().filter(|&&entry| entry != 0) {
        write!(out, " {entry}(0x{entry:X})")?;
        any = true;
    }
    if !any {
        write!(out, " (empty)")?;
    }
    writeln!(out)
}

fn outdrop(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let target = invocation.args.trim();
    if target.is_empty() {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Err(CommandError::UnknownCommand);
    }
    let Some(tag) = oximesh_firewall::find(EGRESS_TAGS, target) else {
        write!(out, "OM: Invalid output filter target")?;
        return Err(CommandError::InvalidArgument);
    };
    let on = invocation.command.eq_ignore_ascii_case("OUTDROP");
    context.set_out_drop_mask(oximesh_firewall::with(context.out_drop_mask(), tag, on));
    write!(
        out,
        "OM Output: {target} filter {}",
        if on { "ACTIVE" } else { "DISABLED" }
    )?;
    Ok(())
}

fn outdrops(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    writeln!(out, "OM ACTIVE OUTDROPS:")?;
    write_labels(out, OUTDROPS_LABELS, context.out_drop_mask())?;
    if context.drop_mask() & (1 << bit::FAV_BYPASS) != 0 {
        write!(out, "FB ")?;
    }
    Ok(())
}

fn hexoutdrops(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    write!(out, "OM HEXOUTDROPS: 0x{:016X}", context.out_drop_mask())?;
    Ok(())
}

fn sethexout(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(mask) = crate::commands::drops::parse_hex_mask(invocation.args) else {
        write!(out, "OM: SETHEXOUT needs a mask of 1 to 16 hex digits")?;
        return Ok(());
    };
    context.set_out_drop_mask(mask);
    write!(out, "OM: Output Drops updated to 0x{mask:016X}")?;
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
        let _ = (spec.run)(&invocation, context, &mut response);
        response
    }

    /// The report C++ Phantump printed with DROP NI, DROP tx, DROP TO,
    /// OUTDROP RO and OUTDROP nodeinfo set (2026-11-27), pages joined.
    const CPP_STATUS: &str = "OM FW STATUS:\n== DROPS ==NI TX \n\n== OUTDROPS ==NI RO \n\n== HEX ==\nDROPS:     0x0000000800200001\nOUTDROPS:  0x0000000000000021\n\n== INVALID ==\nNULL:OFF(0) SPAIN:OFF(0) GERM:OFF(0) HW:OFF(0) ID:OFF(0)\n\n== PRALLOW == (empty)\n== PRBLOCK == (empty)\n";

    #[test]
    fn status_matches_cpp_byte_for_byte() {
        let mut context = TestContext {
            drop_mask: 0x0000_0008_0020_0001,
            out_drop_mask: 0x21,
            ..TestContext::default()
        };
        let response = run(FIREWALL, "/nexus-local FIREWALL", &mut context);
        assert_eq!(response.reply(), "OM: Paging firewall status...\n");
        assert_eq!(response.report_text(), CPP_STATUS);
    }

    #[test]
    fn outdrop_replies_and_fw_runs_a_section() {
        let mut context = TestContext::default();
        let response = run(OUTDROP, "/nexus-local OUTDROP nodeinfo", &mut context);
        assert_eq!(response.reply(), "OM Output: nodeinfo filter ACTIVE");
        run(OUTDROP, "/nexus-local OUTDROP RO", &mut context);
        assert_eq!(context.out_drop_mask, 0x21);
        let response = run(FIREWALL, "/nexus-local FW OUTDROPS", &mut context);
        assert_eq!(response.reply(), "OM ACTIVE OUTDROPS:\nNI RO ");
        let response = run(OUTDROP, "/nexus-local OUTDROP BAD", &mut context);
        assert_eq!(response.reply(), "OM: Invalid output filter target");
        // FW shows sections; it runs no other command (Jenny, 2026-12-05).
        for line in [
            "/nexus-local FW FW",
            "/nexus-local FW REBOOT",
            "/nexus-local FW DROPS NI",
        ] {
            assert_eq!(
                run(FIREWALL, line, &mut context).reply(),
                "OM FW: unknown section, try DROPS, OUTDROPS or INVALIDS",
                "{line}"
            );
        }
        let direct = run(OUTDROPS, "/nexus-local OUTDROPS", &mut context);
        let via_fw = run(FIREWALL, "/nexus-local fw outdrops", &mut context);
        assert_eq!(direct.reply(), via_fw.reply());
    }
}
