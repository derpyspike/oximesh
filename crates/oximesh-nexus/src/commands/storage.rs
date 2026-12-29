// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Vault and filesystem commands.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{Deferred, Response};

/// `SAVE`.
pub const SAVE: CommandSpec = CommandSpec {
    names: &["SAVE"],
    usage: help_text!("SAVE"),
    summary: help_text!("Write /nexus.bin and verify it"),
    category: Category::Storage,
    scope: Scope::Any,
    run: save,
};

fn save(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // The reply follows once the storage task has written and verified it.
    context.request_nexus_save();
    out.defer(Deferred::SaveVault);
    Ok(())
}

/// `BD`.
pub const BD: CommandSpec = CommandSpec {
    names: &["BD"],
    usage: help_text!("BD [GET|SET <1..300>]"),
    summary: help_text!("Longest random delay for replies to broadcast commands"),
    category: Category::Storage,
    scope: Scope::Any,
    run: bd,
};

fn bd(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    let mut seconds = 0;
    context.with_vault(&mut |vault| seconds = vault.u16(fields::BROADCAST_DELAY_MAX_S));
    let max_ms = u32::from(seconds) * 1000;
    let set = args
        .get(..4)
        .filter(|word| word.eq_ignore_ascii_case("SET "));

    if args.is_empty() || args.eq_ignore_ascii_case("GET") {
        write!(out, "OM BD: max delay = {seconds}s (range 100..{max_ms}ms)")?;
    } else if set.is_some() {
        let value = args[4..].trim_start_matches(' ');
        // C strtol over the whole text, base 10.
        let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
        let parsed = (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.parse::<i64>().unwrap_or(i64::MAX))
            .filter(|seconds| (1..=300).contains(seconds));
        match parsed {
            Some(seconds) => {
                let seconds = seconds as u16;
                context
                    .with_vault(&mut |vault| vault.set_u16(fields::BROADCAST_DELAY_MAX_S, seconds));
                write!(
                    out,
                    "OM BD: max delay set to {seconds}s (jitter 100..{}ms). (RAM-only; /nexus SAVE to persist.)",
                    u32::from(seconds) * 1000
                )?;
            }
            None => write!(
                out,
                "OM BD: invalid value '{value}' (expected integer 1..300 seconds)"
            )?,
        }
    } else {
        write!(out, "OM BD: usage BD SET <1..300> | BD GET")?;
    }
    Ok(())
}

/// `FREEZE`.
pub const FREEZE: CommandSpec = CommandSpec {
    names: &["FREEZE"],
    usage: help_text!(
        "FREEZE [ON|OFF|STATUS|NODEFREEZE|WARMFREEZE|DEVICEFREEZE|CONFIGFREEZE|MC|HS [ON|OFF]]"
    ),
    summary: help_text!("Stop writing /prefs files (read-only node); SAVE persists it"),
    category: Category::Storage,
    scope: Scope::Any,
    run: freeze,
};

/// `DBFLUSH`.
pub const DBFLUSH: CommandSpec = CommandSpec {
    names: &["DBFLUSH"],
    usage: help_text!("DBFLUSH"),
    summary: help_text!("Save the node database now, even while frozen"),
    category: Category::Storage,
    scope: Scope::Any,
    run: dbflush,
};

const NODEDB: u8 = 0x01;
const WARM: u8 = 0x02;
const DEVICE: u8 = 0x04;
const CONFIG: u8 = 0x08;
/// OxiMesh: JenCore's files (policy, identity, contacts). C++ has no such
/// flag; it ignores the bit.
const MC: u8 = 0x10;
/// OxiMesh: the hourly HopScaling state. C++ has no such flag either.
const HS: u8 = 0x20;
const ALL: u8 = NODEDB | WARM | DEVICE | CONFIG | MC | HS;

/// The single-flag subcommands: name, flag, and the C++ reply label.
const SUBSYSTEMS: [(&str, u8, &str); 6] = [
    ("NODEFREEZE", NODEDB, "NodeDB"),
    ("WARMFREEZE", WARM, "Warm"),
    ("DEVICEFREEZE", DEVICE, "Device"),
    ("CONFIGFREEZE", CONFIG, "Config"),
    ("MC", MC, "OxiCore"),
    ("HS", HS, "HopScale"),
];

/// Same texts as C++ `FREEZE` (NexusCommands.cpp).
fn freeze(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let flags = context.freeze_flags();
    let (sub, rest) = invocation
        .args
        .split_once(' ')
        .map(|(sub, rest)| (sub, rest.trim()))
        .unwrap_or((invocation.args.trim(), ""));
    let state = |flag: u8| {
        if flags & flag != 0 {
            "frozen"
        } else {
            "unfrozen"
        }
    };
    let on_off = |flag: u8| if flags & flag != 0 { "ON" } else { "OFF" };

    if sub.is_empty() || sub.eq_ignore_ascii_case("STATUS") {
        writeln!(out, "OM FREEZE:")?;
        writeln!(out, "  NodeDB:  {}", state(NODEDB))?;
        writeln!(out, "  Warm:    {}", state(WARM))?;
        writeln!(out, "  Device:  {}", state(DEVICE))?;
        writeln!(out, "  Config:  {}", state(CONFIG))?;
        writeln!(out, "  OxiCore: {}", state(MC))?;
        writeln!(out, "  HopScale: {}", state(HS))?;
        write!(out, "(DBFLUSH bypasses all four)")?;
    } else if sub.eq_ignore_ascii_case("ON") || sub.eq_ignore_ascii_case("DISK") {
        context.set_freeze_flags(ALL);
        writeln!(
            out,
            "OM: All freezes ACTIVE. saveToDisk() blocked on every segment."
        )?;
        write!(
            out,
            "Use 'FREEZE OFF' to resume or 'DBFLUSH' to force-flush."
        )?;
    } else if sub.eq_ignore_ascii_case("OFF") {
        context.set_freeze_flags(0);
        write!(out, "OM: All freezes cleared. Normal save resumes.")?;
    } else if let Some(&(name, flag, label)) = SUBSYSTEMS
        .iter()
        .find(|(name, _, _)| sub.eq_ignore_ascii_case(name))
    {
        if rest.eq_ignore_ascii_case("ON") || rest.eq_ignore_ascii_case("OFF") {
            let Some(on) = crate::args::on_off(out, rest) else {
                return Ok(());
            };
            context.set_freeze_flags(if on { flags | flag } else { flags & !flag });
            write!(
                out,
                "OM: {label} freeze {}. (Persist via /nexus SAVE.)",
                if on { "ON" } else { "OFF" }
            )?;
        } else {
            write!(
                out,
                "OM: FREEZE {name} [ON|OFF] (current: {})",
                on_off(flag)
            )?;
        }
    } else if sub.eq_ignore_ascii_case("DB") || sub.eq_ignore_ascii_case("DBONLY") {
        // Legacy: save the node database once, then freeze it.
        if flags & NODEDB == 0 {
            context.force_save_nodes();
        }
        context.set_freeze_flags(flags | NODEDB);
        writeln!(
            out,
            "OM: NodeDB freeze ACTIVE. nodes.proto frozen at current RAM state."
        )?;
        write!(
            out,
            "Use 'FREEZE OFF' to resume or 'DBFLUSH' to force-flush."
        )?;
    } else {
        writeln!(out, "OM: FREEZE [ON|OFF|STATUS|NODEFREEZE|..]")?;
        writeln!(out, "  ON/OFF  = all on/off")?;
        writeln!(
            out,
            "  NODEFREEZE/WARMFREEZE/DEVICEFREEZE/CONFIGFREEZE/MC/HS [ON|OFF]"
        )?;
        write!(
            out,
            "Legacy: DISK == ON, DB == NODEFREEZE ON. DBFLUSH bypasses all."
        )?;
    }
    Ok(())
}

/// C++ saves synchronously and reports the result; OxiMesh queues the save
/// for the storage task, so OK means queued.
fn dbflush(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let job = Deferred::FlushNodes {
        freeze_flags: context.freeze_flags(),
    };
    if context.force_save_nodes() {
        out.defer(job);
    } else {
        // The save queue is full: nothing was written.
        job.finish(false, out);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Deferred, BD, DBFLUSH, FREEZE, SAVE};
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    #[test]
    fn save_requests_a_write() {
        let invocation = parse("/nexus-local SAVE").unwrap();
        let mut context = TestContext::default();
        let mut response = Response::new();
        SAVE.answer(&invocation, &mut context, &mut response)
            .unwrap();
        assert_eq!(context.saves, 1);
        // No reply yet: it comes with the storage result.
        assert_eq!(response.reply(), "");
        assert_eq!(response.deferred(), Some(&Deferred::SaveVault));
        let mut done = Response::new();
        Deferred::SaveVault.finish(true, &mut done);
        assert_eq!(done.reply(), "OM: Nexus vault saved and verified.");
    }

    fn run(
        spec: crate::command::CommandSpec,
        line: &str,
        context: &mut TestContext,
    ) -> heapless::String<256> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        spec.answer(&invocation, context, &mut response).unwrap();
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn bd_gets_and_sets_like_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(BD, "/nexus-local BD", &mut context),
            "OM BD: max delay = 5s (range 100..5000ms)"
        );
        assert_eq!(
            run(BD, "/nexus-local BD SET 12", &mut context),
            "OM BD: max delay set to 12s (jitter 100..12000ms). (RAM-only; /nexus SAVE to persist.)"
        );
        assert_eq!(
            run(BD, "/nexus-local BD get", &mut context),
            "OM BD: max delay = 12s (range 100..12000ms)"
        );
        assert_eq!(
            run(BD, "/nexus-local BD SET 301", &mut context),
            "OM BD: invalid value '301' (expected integer 1..300 seconds)"
        );
        assert_eq!(
            run(BD, "/nexus-local BD SET 5s", &mut context),
            "OM BD: invalid value '5s' (expected integer 1..300 seconds)"
        );
        assert_eq!(
            run(BD, "/nexus-local BD FOO", &mut context),
            "OM BD: usage BD SET <1..300> | BD GET"
        );
    }

    #[test]
    fn freeze_on_off_and_status_match_cpp() {
        let mut context = TestContext::default();
        assert!(run(FREEZE, "/nexus-local FREEZE", &mut context).contains("  NodeDB:  unfrozen\n"));
        run(FREEZE, "/nexus-local FREEZE ON", &mut context);
        assert_eq!(context.freeze, 0x3F);
        assert_eq!(
            run(FREEZE, "/nexus-local FREEZE", &mut context),
            "OM FREEZE:\n  NodeDB:  frozen\n  Warm:    frozen\n  Device:  frozen\n  Config:  frozen\n  OxiCore: frozen\n  HopScale: frozen\n(DBFLUSH bypasses all four)"
        );
        run(FREEZE, "/nexus-local FREEZE OFF", &mut context);
        assert_eq!(context.freeze, 0);
    }

    #[test]
    fn single_flags_toggle_and_report() {
        let mut context = TestContext::default();
        assert_eq!(
            run(FREEZE, "/nexus-local FREEZE CONFIGFREEZE on", &mut context),
            "OM: Config freeze ON. (Persist via /nexus SAVE.)"
        );
        assert_eq!(context.freeze, 0x08);
        assert_eq!(
            run(FREEZE, "/nexus-local FREEZE NODEFREEZE", &mut context),
            "OM: FREEZE NODEFREEZE [ON|OFF] (current: OFF)"
        );
        // OxiMesh's own: JenCore (MC) and HopScaling (HS).
        assert_eq!(
            run(FREEZE, "/nexus-local FREEZE MC ON", &mut context),
            "OM: OxiCore freeze ON. (Persist via /nexus SAVE.)"
        );
        assert_eq!(
            run(FREEZE, "/nexus-local FREEZE hs on", &mut context),
            "OM: HopScale freeze ON. (Persist via /nexus SAVE.)"
        );
        assert_eq!(context.freeze, 0x08 | 0x10 | 0x20);
        assert_eq!(
            run(FREEZE, "/nexus-local FREEZE MC", &mut context),
            "OM: FREEZE MC [ON|OFF] (current: ON)"
        );
        run(FREEZE, "/nexus-local FREEZE MC OFF", &mut context);
        assert_eq!(context.freeze, 0x08 | 0x20);
    }

    #[test]
    fn db_saves_once_then_freezes_and_dbflush_bypasses() {
        let mut context = TestContext::default();
        run(FREEZE, "/nexus-local FREEZE DB", &mut context);
        assert_eq!((context.freeze, context.node_flushes), (0x01, 1));
        let invocation = parse("/nexus-local DBFLUSH").unwrap();
        let mut response = Response::new();
        DBFLUSH
            .answer(&invocation, &mut context, &mut response)
            .unwrap();
        assert_eq!(context.node_flushes, 2);
        let job = response.deferred().unwrap().clone();
        let mut done = Response::new();
        job.finish(true, &mut done);
        assert_eq!(
            done.reply(),
            "OM: DBFLUSH OK (freeze flags unchanged: nodedb=1 warm=0 device=0 config=0)."
        );
    }
}
