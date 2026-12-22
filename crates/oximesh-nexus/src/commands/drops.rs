// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `DROP`, `UNDROP`, `DROPS`, `HEXDROPS` and `SETHEX`: the firewall's
//! ingress drop mask, with C++ Nexus tag names and replies.

use core::fmt::Write as _;

use oximesh_firewall::meshtastic::{bit, DROPS_LABELS, INGRESS_TAGS};
use oximesh_store::nexus_vault::fields;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `DROP`.
pub const DROP: CommandSpec = CommandSpec {
    names: &["DROP"],
    usage: help_text!("DROP <tag>"),
    summary: help_text!("Drop received packets of a kind (HELP DROP for tags)"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: drop,
};

/// `UNDROP`.
pub const UNDROP: CommandSpec = CommandSpec {
    names: &["UNDROP"],
    usage: help_text!("UNDROP <tag>"),
    summary: help_text!("Stop dropping received packets of a kind"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: drop,
};

/// `DROPS`.
pub const DROPS: CommandSpec = CommandSpec {
    names: &["DROPS"],
    usage: help_text!("DROPS"),
    summary: help_text!("List the active drop tags"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: drops,
};

/// `HEXDROPS`.
pub const HEXDROPS: CommandSpec = CommandSpec {
    names: &["HEXDROPS"],
    usage: help_text!("HEXDROPS"),
    summary: help_text!("Show the drop mask as hex"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: hexdrops,
};

/// `SETHEX`.
pub const SETHEX: CommandSpec = CommandSpec {
    names: &["SETHEX"],
    usage: help_text!("SETHEX <hex>"),
    summary: help_text!("Set the whole drop mask from hex"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: sethex,
};

fn drop(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let target = invocation.args.trim();
    if target.is_empty() {
        // C++ only knows "DROP <tag>"; a bare DROP is an unknown command.
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Err(CommandError::UnknownCommand);
    }
    let Some(tag) = oximesh_firewall::find(INGRESS_TAGS, target) else {
        write!(out, "OM: Invalid filter target")?;
        return Err(CommandError::InvalidArgument);
    };
    let on = invocation.command.eq_ignore_ascii_case("DROP");
    context.set_drop_mask(oximesh_firewall::with(context.drop_mask(), tag, on));
    // C++ echoes the tag as it was typed.
    write!(
        out,
        "OM: {target} filter {}",
        if on { "ACTIVE" } else { "DISABLED" }
    )?;
    Ok(())
}

fn drops(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mask = context.drop_mask();
    let mut settings = [0u8; 5];
    context.with_vault(&mut |vault| {
        settings = [
            fields::TRACE_ALERT,
            fields::TRACE_ALERT_MODE,
            fields::META_ALERT,
            fields::META_ALERT_MODE,
            fields::ZERO_HOP_CONFIG,
        ]
        .map(|field| vault.u8(field));
    });
    let [trace_alert, trace_mode, meta_alert, meta_mode, zero_hop] = settings;

    writeln!(out, "OM ACTIVE DROPS:")?;
    for (label, bit) in DROPS_LABELS {
        if mask & (1 << bit) != 0 {
            write!(out, "{label} ")?;
        }
        // C++ lists the alert settings right after the rate-limit tags.
        if *bit == bit::RL_PRIVATE {
            if trace_alert != 0 {
                write!(out, "TA:{trace_mode} ")?;
            }
            if meta_alert != 0 {
                write!(out, "MA:{meta_mode} ")?;
            }
        }
    }
    // Zero-hop settings: ZH when on, P_OFF / T_OFF unless positions /
    // telemetry are preserved.
    if zero_hop & 0x01 != 0 {
        write!(out, "ZH ")?;
    }
    if zero_hop & 0x04 == 0 {
        write!(out, "P_OFF ")?;
    }
    if zero_hop & 0x02 == 0 {
        write!(out, "T_OFF ")?;
    }
    let (allow, block) = context.private_lists();
    for (label, list) in [("WL", allow), ("BL", block)] {
        if list.iter().any(|&entry| entry != 0) {
            write!(out, "\n{label}: ")?;
            for entry in list.iter().filter(|&&entry| entry != 0) {
                write!(out, "0x{entry:X} ")?;
            }
        }
    }
    Ok(())
}

fn hexdrops(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    write!(out, "OM HEXDROPS: 0x{:016X}", context.drop_mask())?;
    Ok(())
}

fn sethex(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(mask) = parse_hex_mask(invocation.args) else {
        write!(out, "OM: SETHEX needs a mask of 1 to 16 hex digits")?;
        return Ok(());
    };
    context.set_drop_mask(mask);
    write!(out, "OM: Drops updated to 0x{mask:016X}")?;
    Ok(())
}

/// A whole firewall mask: an optional `0x`, then 1 to 16 hex digits. C++
/// `strtoull` made a missing mask 0 (every drop off) and a longer one all
/// ones (every drop on); both are refused here (review NX-10).
pub(crate) fn parse_hex_mask(text: &str) -> Option<u64> {
    let text = text.trim();
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    let digits = text
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(text.len());
    if !(1..=16).contains(&digits) {
        return None;
    }
    u64::from_str_radix(&text[..digits], 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(spec: CommandSpec, line: &str, context: &mut TestContext) -> heapless::String<200> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (spec.run)(&invocation, context, &mut response);
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn drop_and_undrop_set_the_cpp_bit_and_echo_the_tag() {
        let mut context = TestContext::default();
        assert_eq!(
            run(DROP, "/nexus-local DROP NODEINFO", &mut context),
            "OM: NODEINFO filter ACTIVE"
        );
        assert_eq!(context.drop_mask, 1);
        assert_eq!(
            run(DROP, "/nexus-local DROP tx", &mut context),
            "OM: tx filter ACTIVE"
        );
        assert_eq!(context.drop_mask, 1 | (1 << 21));
        assert_eq!(
            run(UNDROP, "/nexus-local UNDROP NI", &mut context),
            "OM: NI filter DISABLED"
        );
        assert_eq!(context.drop_mask, 1 << 21);
        assert_eq!(
            run(DROP, "/nexus-local DROP NOPE", &mut context),
            "OM: Invalid filter target"
        );
    }

    #[test]
    fn drops_places_alerts_and_zero_hop_like_cpp() {
        let mut context = TestContext {
            drop_mask: (1 << bit::RL_PRIVATE) | (1 << bit::REQ_NODEINFO),
            ..TestContext::default()
        };
        context.vault.set_u8(fields::TRACE_ALERT, 1);
        context.vault.set_u8(fields::META_ALERT, 1);
        context.vault.set_u8(fields::META_ALERT_MODE, 0);
        context.vault.set_u8(fields::ZERO_HOP_CONFIG, 0x05);
        assert_eq!(
            run(DROPS, "/nexus-local DROPS", &mut context),
            "OM ACTIVE DROPS:\nRLPR TA:2 MA:0 RNI ZH T_OFF "
        );
    }

    #[test]
    fn drops_uses_the_cpp_labels_and_order() {
        let mut context = TestContext {
            drop_mask: (1 << 5) | (1 << 0) | (1 << 37),
            ..TestContext::default()
        };
        assert_eq!(
            run(DROPS, "/nexus-local DROPS", &mut context),
            "OM ACTIVE DROPS:\nNI POM RTR P_OFF T_OFF "
        );
    }

    #[test]
    fn hex_round_trips_like_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(SETHEX, "/nexus-local SETHEX 0x200001", &mut context),
            "OM: Drops updated to 0x0000000000200001"
        );
        assert_eq!(
            run(HEXDROPS, "/nexus-local HEXDROPS", &mut context),
            "OM HEXDROPS: 0x0000000000200001"
        );
        assert_eq!(parse_hex_mask("ffzz"), Some(0xff));
        assert_eq!(parse_hex_mask("0x1F"), Some(0x1f));
        assert_eq!(parse_hex_mask("zz"), None);
        assert_eq!(parse_hex_mask(""), None);
        assert_eq!(parse_hex_mask("1ffffffffffffffff"), None);
    }
}
