// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `G3` / `FRONTEND`: the Station G3 PA and LNA (C++
//! `nexusG3HandleCommand`).
//!
//! At boot the board reads each control pin with the pulls off: high means a
//! jumper (PL1 / LNA-P) is fitted and the pin is left alone (DISABLED);
//! otherwise the pin starts OFF and the vault's `nexus_variant_bits` may turn
//! it ON. `PA` / `LNA` drive the pins at once and stage the choice in the
//! vault; `SAVE` keeps it.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::{G3Frontend, G3Part, G3Pin, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// C++ `VARIANT_PA_MASK` (bits 1:0).
const PA_MASK: u64 = 0x3;
/// C++ `VARIANT_LNA_MASK` (bits 3:2).
const LNA_MASK: u64 = 0x3 << LNA_SHIFT;
const LNA_SHIFT: u32 = 2;
/// C++ `VARIANT_PA_ON` / `VARIANT_LNA_ON`; OFF is 0.
const ON: u64 = 0x1;

/// `G3` / `FRONTEND`.
pub const G3: CommandSpec = CommandSpec {
    names: &["G3", "FRONTEND"],
    usage: help_text!("G3 [STATUS|REINIT|PA ON|OFF|LNA ON|OFF|BYPASS]"),
    summary: help_text!("Station G3 PA and LNA control"),
    category: Category::Radio,
    scope: Scope::Any,
    run: g3,
};

/// Whether the vault bits turn `part` on.
pub fn vault_on(bits: u64, part: G3Part) -> bool {
    match part {
        G3Part::Pa => bits & PA_MASK == ON,
        G3Part::Lna => (bits & LNA_MASK) >> LNA_SHIFT == ON,
    }
}

fn with_part(bits: u64, part: G3Part, on: bool) -> u64 {
    let value = u64::from(on);
    match part {
        G3Part::Pa => (bits & !PA_MASK) | value,
        G3Part::Lna => (bits & !LNA_MASK) | (value << LNA_SHIFT),
    }
}

fn pa_label(pin: G3Pin, long: bool) -> &'static str {
    match pin {
        G3Pin::Disabled if long => "DISABLED (jumper detected at boot — firmware does not control)",
        G3Pin::Disabled => "DISABLED (jumper detected)",
        G3Pin::Off => "OFF (GPIO9 INPUT / Hi-Z)",
        G3Pin::On => "ON  (GPIO9 OUTPUT HIGH)",
    }
}

fn lna_label(pin: G3Pin, long: bool) -> &'static str {
    match pin {
        G3Pin::Disabled if long => "DISABLED (jumper detected at boot — firmware does not control)",
        G3Pin::Disabled => "DISABLED (jumper detected)",
        G3Pin::Off => "OFF (GPIO10 OUTPUT HIGH / bypassed)",
        G3Pin::On => "ON  (GPIO10 OUTPUT LOW)",
    }
}

fn g3(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(state) = context.g3_frontend() else {
        write!(out, "OM G3: only on a Station G3")?;
        return Ok(());
    };
    let mut words = invocation.args.split_ascii_whitespace();
    let sub = words.next().unwrap_or("");
    let arg = words.next().unwrap_or("");

    if sub.is_empty() || sub.eq_ignore_ascii_case("STATUS") {
        let mut bits = 0;
        context.with_vault(&mut |vault| bits = vault.u64(fields::NEXUS_VARIANT_BITS));
        let saved = |part| if vault_on(bits, part) { "ON" } else { "OFF" };
        write!(
            out,
            "OM G3 STATUS\n  PA  = {}\n  LNA = {}\n  vault: PA={} LNA={} (run /nexus SAVE to persist)",
            pa_label(state.pa, true),
            lna_label(state.lna, true),
            saved(G3Part::Pa),
            saved(G3Part::Lna),
        )?;
        return Ok(());
    }

    if sub.eq_ignore_ascii_case("REINIT") {
        let state: G3Frontend = context.g3_reinit().unwrap_or(state);
        write!(
            out,
            "OM G3 REINIT\n  PA  = {}\n  LNA = {}",
            pa_label(state.pa, false),
            lna_label(state.lna, false),
        )?;
        return Ok(());
    }

    let (part, name, jumper) = if sub.eq_ignore_ascii_case("PA") {
        (G3Part::Pa, "PA", "PL1")
    } else if sub.eq_ignore_ascii_case("LNA") {
        (G3Part::Lna, "LNA", "LNA-P")
    } else {
        write!(out, "OM G3: unknown sub '{sub}'. Use PA | LNA | STATUS.")?;
        return Ok(());
    };
    let on = if arg.eq_ignore_ascii_case("ON") {
        true
    } else if arg.eq_ignore_ascii_case("OFF")
        || (part == G3Part::Lna && arg.eq_ignore_ascii_case("BYPASS"))
    {
        false
    } else {
        let expects = if part == G3Part::Pa {
            "ON|OFF"
        } else {
            "ON|OFF|BYPASS"
        };
        write!(out, "OM G3: {name} expects {expects} (got '{arg}')")?;
        return Ok(());
    };
    let current = match part {
        G3Part::Pa => state.pa,
        G3Part::Lna => state.lna,
    };
    if current == G3Pin::Disabled {
        write!(
            out,
            "OM G3: {name} {} refused — pin is DISABLED (physical jumper {jumper} detected at boot). Remove the jumper and reboot to regain software control.",
            if on { "ON" } else { "OFF" }
        )?;
        return Ok(());
    }
    context.g3_set(part, on);
    context.with_vault(&mut |vault| {
        let bits = vault.u64(fields::NEXUS_VARIANT_BITS);
        vault.set_u64(fields::NEXUS_VARIANT_BITS, with_part(bits, part, on));
    });
    let drive = match (part, on) {
        (G3Part::Pa, true) => "GPIO9 OUTPUT HIGH",
        (G3Part::Pa, false) => "GPIO9 INPUT / Hi-Z",
        (G3Part::Lna, true) => "GPIO10 OUTPUT LOW",
        (G3Part::Lna, false) => "GPIO10 OUTPUT HIGH / bypassed",
    };
    write!(
        out,
        "OM G3: {name}={} ({drive}). RAM-only — run /nexus SAVE to persist.",
        if on { "ON" } else { "OFF" }
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(line: &str, context: &mut TestContext) -> Response {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = G3.answer(&invocation, context, &mut response);
        response
    }

    fn g3(pa: G3Pin, lna: G3Pin) -> TestContext {
        TestContext {
            g3: Some(G3Frontend { pa, lna }),
            ..TestContext::default()
        }
    }

    #[test]
    fn other_boards_answer() {
        let response = run("/nexus-local G3", &mut TestContext::default());
        assert_eq!(response.reply(), "OM G3: only on a Station G3");
    }

    #[test]
    fn status_shows_pins_and_the_vault_like_cpp() {
        let response = run(
            "/nexus-local FRONTEND",
            &mut g3(G3Pin::Off, G3Pin::Disabled),
        );
        assert_eq!(
            response.reply(),
            "OM G3 STATUS\n  PA  = OFF (GPIO9 INPUT / Hi-Z)\n  LNA = DISABLED (jumper detected at boot — firmware does not control)\n  vault: PA=OFF LNA=OFF (run /nexus SAVE to persist)"
        );
    }

    #[test]
    fn switching_drives_the_pin_and_stages_the_bits() {
        let mut context = g3(G3Pin::Off, G3Pin::Off);
        let response = run("/nexus-local G3 PA ON", &mut context);
        assert_eq!(
            response.reply(),
            "OM G3: PA=ON (GPIO9 OUTPUT HIGH). RAM-only — run /nexus SAVE to persist."
        );
        let response = run("/nexus-local G3 LNA BYPASS", &mut context);
        assert_eq!(
            response.reply(),
            "OM G3: LNA=OFF (GPIO10 OUTPUT HIGH / bypassed). RAM-only — run /nexus SAVE to persist."
        );
        run("/nexus-local G3 LNA ON", &mut context);
        assert_eq!(
            context.g3,
            Some(G3Frontend {
                pa: G3Pin::On,
                lna: G3Pin::On
            })
        );
        let bits = context.vault.u64(fields::NEXUS_VARIANT_BITS);
        assert_eq!(bits, 0b0101);
        assert!(vault_on(bits, G3Part::Pa) && vault_on(bits, G3Part::Lna));
        run("/nexus-local G3 PA OFF", &mut context);
        assert_eq!(context.vault.u64(fields::NEXUS_VARIANT_BITS), 0b0100);
    }

    #[test]
    fn a_jumpered_pin_refuses() {
        let mut context = g3(G3Pin::Disabled, G3Pin::Off);
        let response = run("/nexus-local G3 PA ON", &mut context);
        assert_eq!(
            response.reply(),
            "OM G3: PA ON refused — pin is DISABLED (physical jumper PL1 detected at boot). Remove the jumper and reboot to regain software control."
        );
        assert_eq!(context.vault.u64(fields::NEXUS_VARIANT_BITS), 0);
        let response = run("/nexus-local G3 PA BYPASS", &mut context);
        assert_eq!(response.reply(), "OM G3: PA expects ON|OFF (got 'BYPASS')");
        let response = run("/nexus-local G3 FOO", &mut context);
        assert_eq!(
            response.reply(),
            "OM G3: unknown sub 'FOO'. Use PA | LNA | STATUS."
        );
    }
}
