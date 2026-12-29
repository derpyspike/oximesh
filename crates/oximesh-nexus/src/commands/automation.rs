// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Automation with the C++ texts: `ALIAS`, `MACRO`/`MR`, `GROUP` and
//! `CRON`, kept in the vault (RAM until `SAVE`).
//!
//! `MC` is `MACRO`, as in C++, where the `MACRO` branch comes before
//! `JENCORE`'s `MC`.

use core::fmt::Write as _;
use core::sync::atomic::{AtomicU8, Ordering};

use heapless::String;
use oximesh_store::nexus_vault::{fields, NexusVault};

use crate::args::skip_token;
use crate::command::{CommandTable, Origin};
use crate::commands::node_lists::find_node;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};

command!(
    ALIAS,
    ["ALIAS"],
    Automation,
    "ALIAS [SET <node> <alias>|DEL <alias>|LIST]",
    "Four-letter names for nodes",
    alias
);
command!(
    MACRO,
    ["MACRO", "MC", "MR"],
    Automation,
    "MACRO [SET <name> <cmd;cmd>|RUN <name>|DEL <name>|LIST]",
    "Stored commands (MR <name> runs one)",
    macro_command
);
command!(
    GROUP,
    ["GROUP"],
    Automation,
    "GROUP [ADD|REM <name>|CLEAR|LIST]",
    "Groups this node answers -group commands for",
    group
);
command!(
    CRON,
    ["CRON"],
    Automation,
    "CRON [ADD PER <s>|SCH HH:MM|AT <ts> <cmd>|REM <n>|LIST]",
    "Commands run on a timer",
    cron
);

/// C++ `NEXUS_MAX_REDIRECT_DEPTH`.
pub const MAX_DEPTH: u8 = 3;

/// How deep the current command runs inside macros and redirects.
static DEPTH: AtomicU8 = AtomicU8::new(0);

/// Runs `line` (a command without its root, as stored in a macro or cron
/// job) as a nested command into `out`, one level deeper. Past
/// [`MAX_DEPTH`] it answers with the C++ nesting error instead.
///
/// `target` is the outer request's target: a nested line without its own
/// suffix keeps it, so `/nexus-device X MACRO RUN m` may run a targeted-only
/// command inside `m` while a broadcast MACRO may not.
pub fn run_nested(
    line: &str,
    origin: Origin,
    target: crate::invocation::Target<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) {
    let depth = DEPTH.load(Ordering::Relaxed);
    if depth >= MAX_DEPTH {
        let _ = write!(out, "OM: Command nesting limit exceeded (max 3).");
        return;
    }
    // Keep the origin's root: a mesh command stays a mesh invocation.
    let root = match origin {
        Origin::Local => "/nexus-local",
        Origin::Mesh => "/nexus",
    };
    let mut text = String::<160>::new();
    let _ = write!(text, "{root} {}", line.trim_start_matches(' '));
    let Some(mut invocation) = crate::invocation::parse(&text) else {
        return;
    };
    if matches!(invocation.target, crate::invocation::Target::Broadcast) {
        invocation.target = target;
    }
    DEPTH.store(depth + 1, Ordering::Relaxed);
    let _ =
        CommandTable::new(crate::commands::COMMANDS).dispatch(&invocation, origin, context, out);
    DEPTH.store(depth, Ordering::Relaxed);
}

/// The true origin, never derived from the target text (review NX-02).
fn origin_of(invocation: &Invocation<'_>) -> Origin {
    invocation.origin
}

/// The first token of `text`, at most 15 characters (C++ `char[16]`).
fn token15(text: &str) -> &str {
    let end = text.find(' ').unwrap_or(text.len());
    &text[..floor_char_boundary(&text[..end], 15)]
}

/// A NUL-padded C string field.
fn c_str(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).unwrap_or("")
}

fn put_c_str(dest: &mut [u8], text: &str) {
    dest.fill(0);
    let take = floor_char_boundary(text, dest.len().saturating_sub(1));
    dest[..take].copy_from_slice(&text.as_bytes()[..take]);
}

// ---- ALIAS: 16 x (u32 node, name[5]) ----

fn alias_entry(vault: &NexusVault, slot: usize) -> (u32, String<5>) {
    let entry = &vault.bytes(fields::ALIASES)[slot * 9..slot * 9 + 9];
    let node = u32::from_le_bytes(entry[..4].try_into().expect("4 bytes"));
    (
        node,
        String::try_from(c_str(&entry[4..])).unwrap_or_default(),
    )
}

fn set_alias_entry(vault: &mut NexusVault, slot: usize, node: u32, name: &str) {
    let mut all = [0u8; 144];
    all.copy_from_slice(vault.bytes(fields::ALIASES));
    let entry = &mut all[slot * 9..slot * 9 + 9];
    entry[..4].copy_from_slice(&node.to_le_bytes());
    put_c_str(&mut entry[4..], name);
    vault.set_bytes(fields::ALIASES, &all);
}

fn alias(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_start_matches(' ');
    let starts = |prefix: &str| {
        sub.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts("SET ") {
        let rest = &sub[4..];
        let node = find_node(context, rest);
        let name = token15(skip_token(rest));
        if node == 0 || name.is_empty() || name.len() > 4 {
            write!(out, "OM: Usage: ALIAS SET <node> <alias(4)>")?;
            return Ok(());
        }
        let mut slot = None;
        context.with_vault(&mut |vault| {
            slot = (0..16)
                .find(|&slot| {
                    let (id, existing) = alias_entry(vault, slot);
                    id == node || (id != 0 && existing.eq_ignore_ascii_case(name))
                })
                .or_else(|| (0..16).find(|&slot| alias_entry(vault, slot).0 == 0));
            if let Some(slot) = slot {
                set_alias_entry(vault, slot, node, name);
            }
        });
        match slot {
            Some(_) => write!(out, "OM: Alias '{name}' set for !{node:08x}")?,
            None => write!(out, "OM: Alias table full")?,
        }
    } else if starts("DEL ") {
        let name = token15(&sub[4..]);
        let mut found = false;
        context.with_vault(&mut |vault| {
            if let Some(slot) = (0..16).find(|&slot| {
                let (id, existing) = alias_entry(vault, slot);
                id != 0 && existing.eq_ignore_ascii_case(name)
            }) {
                let (_, existing) = alias_entry(vault, slot);
                set_alias_entry(vault, slot, 0, &existing);
                found = true;
            }
        });
        if found {
            write!(out, "OM: Alias '{name}' deleted")?;
        } else {
            write!(out, "OM: Alias not found")?;
        }
    } else if sub.eq_ignore_ascii_case("LIST") {
        out.start_report("Aliases");
        for slot in 0..16 {
            let mut entry = (0, String::<5>::new());
            context.with_vault(&mut |vault| entry = alias_entry(vault, slot));
            if entry.0 != 0 {
                let _ = writeln!(out.report(), "{} -> !{:08x}", entry.1, entry.0);
            }
        }
        write!(out, "OM: Paging aliases to mesh...")?;
    } else {
        write!(out, "OM: ALIAS [SET|DEL|LIST]")?;
    }
    Ok(())
}

// ---- MACRO: 4 x (name[12], command[128]) ----

fn macro_entry(vault: &NexusVault, slot: usize) -> (String<12>, String<128>) {
    let entry = &vault.bytes(fields::MACROS)[slot * 140..slot * 140 + 140];
    (
        String::try_from(c_str(&entry[..12])).unwrap_or_default(),
        String::try_from(c_str(&entry[12..])).unwrap_or_default(),
    )
}

/// The stored text of macro `name`, if there is one.
pub(crate) fn macro_text(context: &mut dyn NexusContext, name: &str) -> Option<String<128>> {
    let mut text = None;
    context.with_vault(&mut |vault| {
        text = (0..4)
            .map(|slot| macro_entry(vault, slot))
            .find(|(stored, _)| !stored.is_empty() && stored.eq_ignore_ascii_case(name))
            .map(|(_, command)| command);
    });
    text
}

fn set_macro_name(vault: &mut NexusVault, slot: usize, name: &str, command: Option<&str>) {
    let mut all = [0u8; 560];
    all.copy_from_slice(vault.bytes(fields::MACROS));
    let entry = &mut all[slot * 140..slot * 140 + 140];
    put_c_str(&mut entry[..12], name);
    if let Some(command) = command {
        put_c_str(&mut entry[12..], command);
    }
    vault.set_bytes(fields::MACROS, &all);
}

fn macro_command(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let run = invocation.command.eq_ignore_ascii_case("MR");
    let sub = invocation.args.trim_start_matches(' ');
    let starts = |prefix: &str| {
        sub.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if !run && starts("SET ") {
        let rest = &sub[4..];
        let name = token15(rest);
        let command = rest[name.len()..].trim_start_matches(' ');
        if name.is_empty() || name.len() > 11 || command.is_empty() || command.len() > 127 {
            write!(out, "OM: Usage: MACRO SET <name> <cmd>")?;
            return Ok(());
        }
        // A CRON job or VOLT rule may run the macro later as the node
        // itself: the same check as for a stored job (review C-02).
        if let Some(reason) =
            CommandTable::new(crate::commands::COMMANDS).refuse_stored(command, invocation, context)
        {
            write!(out, "OM MACRO: {reason}")?;
            return Ok(());
        }
        let mut stored = false;
        context.with_vault(&mut |vault| {
            let slot = (0..4)
                .find(|&slot| macro_entry(vault, slot).0.eq_ignore_ascii_case(name))
                .or_else(|| (0..4).find(|&slot| macro_entry(vault, slot).0.is_empty()));
            if let Some(slot) = slot {
                set_macro_name(vault, slot, name, Some(command));
                stored = true;
            }
        });
        if stored {
            write!(out, "OM: Macro '{name}' stored")?;
        } else {
            write!(out, "OM: Macro slots full")?;
        }
    } else if run || starts("RUN ") {
        let name = token15(if run { sub } else { &sub[4..] });
        let mut command = String::<128>::new();
        let mut found = false;
        context.with_vault(&mut |vault| {
            if let Some(slot) = (0..4).find(|&slot| {
                let (stored, _) = macro_entry(vault, slot);
                !stored.is_empty() && stored.eq_ignore_ascii_case(name)
            }) {
                command = macro_entry(vault, slot).1;
                found = true;
            }
        });
        if !found {
            write!(out, "OM: Macro '{name}' not found")?;
        } else if command.contains(';') {
            if context.run_macro_sequence(&command) {
                write!(out, "OM: Running macro sequence '{name}'...")?;
            } else {
                write!(
                    out,
                    "OM: Nested macro sequences are not supported; sequence unchanged."
                )?;
            }
        } else {
            // A single command answers for itself, as C++.
            run_nested(
                &command,
                origin_of(invocation),
                invocation.target,
                context,
                out,
            );
        }
    } else if !run && starts("DEL ") {
        let name = token15(&sub[4..]);
        let mut found = false;
        context.with_vault(&mut |vault| {
            if let Some(slot) = (0..4).find(|&slot| {
                let (stored, _) = macro_entry(vault, slot);
                !stored.is_empty() && stored.eq_ignore_ascii_case(name)
            }) {
                set_macro_name(vault, slot, "", None);
                found = true;
            }
        });
        if found {
            write!(out, "OM: Macro deleted")?;
        } else {
            write!(out, "OM: Macro not found")?;
        }
    } else if !run && sub.eq_ignore_ascii_case("LIST") {
        out.start_report("Macros");
        for slot in 0..4 {
            let mut entry = (String::<12>::new(), String::<128>::new());
            context.with_vault(&mut |vault| entry = macro_entry(vault, slot));
            if !entry.0.is_empty() {
                let _ = writeln!(out.report(), "{}: {}", entry.0, entry.1);
            }
        }
        write!(out, "OM: Paging macros to mesh...")?;
    } else {
        write!(out, "OM: MACRO [SET|RUN|DEL|LIST]")?;
    }
    Ok(())
}

// ---- GROUP: 4 x name[8] (no terminator) ----

fn group_name(vault: &NexusVault, slot: usize) -> String<8> {
    String::try_from(c_str(&vault.bytes(fields::GROUPS)[slot * 8..slot * 8 + 8]))
        .unwrap_or_default()
}

fn set_group_name(vault: &mut NexusVault, slot: usize, name: &str) {
    let mut all = [0u8; 32];
    all.copy_from_slice(vault.bytes(fields::GROUPS));
    let entry = &mut all[slot * 8..slot * 8 + 8];
    entry.fill(0);
    let take = floor_char_boundary(name, 8);
    entry[..take].copy_from_slice(&name.as_bytes()[..take]);
    vault.set_bytes(fields::GROUPS, &all);
}

/// True when this node is in the named group (the `-group` suffix).
pub fn in_group(vault: &NexusVault, name: &str) -> bool {
    (0..4).any(|slot| {
        let group = group_name(vault, slot);
        !group.is_empty() && group.eq_ignore_ascii_case(name)
    })
}

fn group(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    let starts = |prefix: &str| {
        p.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts("ADD ") {
        let name = p[4..]
            .trim_start_matches(' ')
            .trim_end_matches([' ', '\t', '\r', '\n']);
        // /nexus-group takes one word: a name with a space could never be
        // called.
        if name.is_empty() || name.contains(' ') {
            write!(out, "OM: Usage GROUP ADD <name> (one word, max 8)")?;
            return Ok(());
        }
        // Compared as stored (8 bytes), so a longer name is not added twice
        // (review M-15).
        let stored = &name[..floor_char_boundary(name, 8)];
        let mut existing = None;
        let mut added = None;
        context.with_vault(&mut |vault| {
            existing = (0..4).find(|&slot| {
                let group = group_name(vault, slot);
                !group.is_empty() && group.eq_ignore_ascii_case(stored)
            });
            if existing.is_none() {
                added = (0..4).find(|&slot| group_name(vault, slot).is_empty());
                if let Some(slot) = added {
                    set_group_name(vault, slot, name);
                }
            }
        });
        if let Some(slot) = existing {
            write!(out, "OM: Group '{name}' already in slot {slot}")?;
        } else if let Some(slot) = added {
            write!(out, "OM: Group '{stored}' ADDED to slot {slot}")?;
        } else {
            write!(out, "OM: Group slots full (max 4)")?;
        }
    } else if starts("REM ") {
        let name = p[4..].trim_start_matches(' ');
        // Never an empty slot, and a long name as ADD stored it (review M-15).
        let stored = &name[..floor_char_boundary(name, 8)];
        let mut found = None;
        context.with_vault(&mut |vault| {
            found = (0..4).find(|&slot| {
                let group = group_name(vault, slot);
                !group.is_empty() && group.eq_ignore_ascii_case(stored)
            });
            if let Some(slot) = found {
                set_group_name(vault, slot, "");
            }
        });
        match found {
            Some(slot) => write!(out, "OM: Group slot {slot} REMOVED")?,
            None => write!(out, "OM: Group '{name}' not found")?,
        }
    } else if p.eq_ignore_ascii_case("CLEAR") {
        context.with_vault(&mut |vault| vault.set_bytes(fields::GROUPS, &[0; 32]));
        write!(out, "OM: All groups CLEARED")?;
    } else if p.eq_ignore_ascii_case("LIST") || p.is_empty() {
        let mut names: [String<8>; 4] = Default::default();
        context.with_vault(&mut |vault| {
            for (slot, name) in names.iter_mut().enumerate() {
                *name = group_name(vault, slot);
            }
        });
        write!(
            out,
            "OM Groups: [{}] [{}] [{}] [{}]",
            names[0], names[1], names[2], names[3]
        )?;
    } else {
        // C++ stays silent here; OxiMesh always answers.
        write!(out, "OM: GROUP [ADD|REM|CLEAR|LIST]")?;
    }
    Ok(())
}

// ---- CRON: 8 x (active, mode, u32 value, u32 last_run, command[64]) ----

/// One cron job as stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CronJob {
    /// The job runs.
    pub active: bool,
    /// 0 PER (seconds), 1 SCH (seconds of the UTC day), 2 AT (epoch).
    pub mode: u8,
    /// Interval, time of day or timestamp.
    pub value: u32,
    /// Uptime seconds (PER) or epoch (SCH, AT) of the last run.
    pub last_run: u32,
    /// The command, without a root.
    pub command: String<64>,
}

/// Reads cron job `slot` (0..8).
pub fn cron_job(vault: &NexusVault, slot: usize) -> CronJob {
    let entry = &vault.bytes(fields::CRON_TABLE)[slot * 74..slot * 74 + 74];
    CronJob {
        active: entry[0] != 0,
        mode: entry[1],
        value: u32::from_le_bytes(entry[2..6].try_into().expect("4 bytes")),
        last_run: u32::from_le_bytes(entry[6..10].try_into().expect("4 bytes")),
        command: String::try_from(c_str(&entry[10..])).unwrap_or_default(),
    }
}

/// Writes cron job `slot`.
pub fn set_cron_job(vault: &mut NexusVault, slot: usize, job: &CronJob) {
    let mut all = [0u8; 592];
    all.copy_from_slice(vault.bytes(fields::CRON_TABLE));
    let entry = &mut all[slot * 74..slot * 74 + 74];
    entry[0] = u8::from(job.active);
    entry[1] = job.mode;
    entry[2..6].copy_from_slice(&job.value.to_le_bytes());
    entry[6..10].copy_from_slice(&job.last_run.to_le_bytes());
    put_c_str(&mut entry[10..], &job.command);
    vault.set_bytes(fields::CRON_TABLE, &all);
}

/// C++ `readUnsigned`: leading digits without overflow.
fn read_unsigned(text: &mut &str) -> Option<u32> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    let value = text[..end].parse::<u32>().ok()?;
    *text = &text[end..];
    Some(value)
}

/// C++ `nexus::parseCron`: mode, value and command.
pub fn parse_cron(args: &str, now: u32) -> Option<(u8, u32, &str)> {
    let starts = |prefix: &str| {
        args.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let (mode, mut cursor) = if starts("PER ") {
        (0, &args[4..])
    } else if starts("SCH ") {
        (1, &args[4..])
    } else if starts("AT ") {
        (2, &args[3..])
    } else {
        return None;
    };
    let value = match mode {
        0 => read_unsigned(&mut cursor)
            .filter(|&value| (60..=i32::MAX as u32 / 1000).contains(&value))?,
        1 => {
            let hour = read_unsigned(&mut cursor)?;
            cursor = cursor.strip_prefix(':')?;
            let minute = read_unsigned(&mut cursor)?;
            if hour > 23 || minute > 59 {
                return None;
            }
            hour * 3600 + minute * 60
        }
        _ => read_unsigned(&mut cursor).filter(|&value| now > 1_700_000_000 && value > now)?,
    };
    if !cursor.starts_with(' ') {
        return None;
    }
    let command = cursor.trim_start_matches(' ');
    (!command.is_empty() && command.len() < 64).then_some((mode, value, command))
}

/// C++ `nexus::dailyDue`.
pub fn daily_due(now: u32, seconds_of_day: u32, last_run: u32) -> bool {
    now > 1_700_000_000
        && seconds_of_day < 86_400
        && now % 86_400 >= seconds_of_day
        && (last_run == 0 || now / 86_400 > last_run / 86_400)
}

fn cron(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    let starts = |prefix: &str| {
        p.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts("ADD ") {
        let wall = context.epoch_now().unwrap_or(0);
        let Some((mode, value, command)) = parse_cron(p[4..].trim_start_matches(' '), wall) else {
            write!(
                out,
                "OM: CRON expects PER >=60, SCH HH:MM UTC, or future AT timestamp; command 1-63 bytes"
            )?;
            return Ok(());
        };
        // A job runs later as the node itself: refuse what the creator
        // could not run now (review NX-02).
        if let Some(reason) =
            CommandTable::new(crate::commands::COMMANDS).refuse_stored(command, invocation, context)
        {
            write!(out, "OM CRON: {reason}")?;
            return Ok(());
        }
        let uptime = context.system().uptime_secs;
        let mut added = None;
        context.with_vault(&mut |vault| {
            added = (0..8).find(|&slot| !cron_job(vault, slot).active);
            if let Some(slot) = added {
                let job = CronJob {
                    active: true,
                    mode,
                    value,
                    // SCH: a time still ahead today runs today; C++ set
                    // the last run to now, which skipped it (review H-21.3).
                    last_run: match mode {
                        0 => uptime,
                        1 if wall % 86_400 < value => 0,
                        _ => wall,
                    },
                    command: String::try_from(command).unwrap_or_default(),
                };
                set_cron_job(vault, slot, &job);
            }
        });
        match added {
            Some(slot) => {
                context.cron_added(slot);
                write!(out, "OM: CRON Job {slot} ADDED.")?;
            }
            None => write!(out, "OM: CRON table full (max 8)")?,
        }
    } else if starts("REM ") {
        // A missing or garbage id was C++ atoi's 0: job 0 (review NX-10).
        let id = crate::args::int(&p[4..]);
        if (0..8).contains(&id) {
            let mut was = false;
            context.with_vault(&mut |vault| {
                let mut job = cron_job(vault, id as usize);
                was = job.active;
                job.active = false;
                set_cron_job(vault, id as usize, &job);
            });
            if was {
                write!(out, "OM: CRON Job {id} REMOVED.")?;
            } else {
                write!(out, "OM: No CRON Job {id}.")?;
            }
        } else {
            write!(out, "OM: Invalid CRON ID")?;
        }
    } else if p.eq_ignore_ascii_case("LIST") || p.is_empty() {
        out.start_report("CRON Table");
        const MODES: [&str; 3] = ["PER", "SCH", "AT"];
        for slot in 0..8 {
            let mut job = CronJob::default();
            context.with_vault(&mut |vault| job = cron_job(vault, slot));
            if job.active {
                let mode = MODES.get(usize::from(job.mode)).copied().unwrap_or("?");
                let _ = writeln!(
                    out.report(),
                    "[{slot}] {mode}:{} -> {}",
                    job.value,
                    job.command
                );
            }
        }
        write!(out, "OM: Paging CRON list...")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> (StdString, StdString) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        (response.reply().into(), response.report_text().into())
    }

    #[test]
    fn aliases() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local ALIAS SET Uxie ux").0,
            "OM: Alias 'ux' set for !0a1b2c67"
        );
        // The alias now finds the node.
        assert_eq!(
            run(&mut context, "/nexus-local DM ux hi").0,
            "OM: DM sent to !0a1b2c67"
        );
        assert_eq!(
            run(&mut context, "/nexus-local ALIAS SET Uxie toolong").0,
            "OM: Usage: ALIAS SET <node> <alias(4)>"
        );
        let (reply, report) = run(&mut context, "/nexus-local ALIAS LIST");
        assert_eq!(reply, "OM: Paging aliases to mesh...");
        assert_eq!(report, "OM Aliases:\nux -> !0a1b2c67\n");
        assert_eq!(
            run(&mut context, "/nexus-local ALIAS DEL UX").0,
            "OM: Alias 'UX' deleted"
        );
        assert_eq!(
            run(&mut context, "/nexus-local ALIAS DEL ux").0,
            "OM: Alias not found"
        );
        assert_eq!(
            run(&mut context, "/nexus-local ALIAS").0,
            "OM: ALIAS [SET|DEL|LIST]"
        );
    }

    #[test]
    fn macros_run_nested() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local MACRO SET up UPTIME").0,
            "OM: Macro 'up' stored"
        );
        assert!(run(&mut context, "/nexus-local MR up")
            .0
            .starts_with("OM UPTIME:"));
        assert!(run(&mut context, "/nexus-local MACRO RUN UP")
            .0
            .starts_with("OM UPTIME:"));
        // A macro running itself stops at the C++ nesting limit.
        run(&mut context, "/nexus-local MACRO SET loop MR loop");
        assert_eq!(
            run(&mut context, "/nexus-local MR loop").0,
            "OM: Command nesting limit exceeded (max 3)."
        );
        assert_eq!(
            run(&mut context, "/nexus-local MACRO SET seq INFO;UPTIME").0,
            "OM: Macro 'seq' stored"
        );
        assert_eq!(
            run(&mut context, "/nexus-local MC RUN seq").0,
            "OM: Running macro sequence 'seq'..."
        );
        assert_eq!(context.sent.last().unwrap(), "macro INFO;UPTIME");
        assert_eq!(
            run(&mut context, "/nexus-local MR nope").0,
            "OM: Macro 'nope' not found"
        );
        let (_, report) = run(&mut context, "/nexus-local MACRO LIST");
        assert_eq!(
            report,
            "OM Macros:\nup: UPTIME\nloop: MR loop\nseq: INFO;UPTIME\n"
        );
        assert_eq!(
            run(&mut context, "/nexus-local MACRO DEL loop").0,
            "OM: Macro deleted"
        );
    }

    #[test]
    fn groups() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local GROUP ADD roofnodes").0,
            "OM: Group 'roofnode' ADDED to slot 0"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GROUP ADD Madrid").0,
            "OM: Group 'Madrid' ADDED to slot 1"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GROUP ADD madrid").0,
            "OM: Group 'madrid' already in slot 1"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GROUP LIST").0,
            "OM Groups: [roofnode] [Madrid] [] []"
        );
        assert!(in_group(&context.vault, "MADRID"));
        assert_eq!(
            run(&mut context, "/nexus-local GROUP REM madrid").0,
            "OM: Group slot 1 REMOVED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GROUP FOO").0,
            "OM: GROUP [ADD|REM|CLEAR|LIST]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GROUP").0,
            "OM Groups: [roofnode] [] [] []"
        );
        // A name longer than 8 bytes, as stored (M-15).
        assert_eq!(
            run(&mut context, "/nexus-local GROUP ADD roofnodes").0,
            "OM: Group 'roofnodes' already in slot 0"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GROUP REM roofnodes").0,
            "OM: Group slot 0 REMOVED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GROUP CLEAR").0,
            "OM: All groups CLEARED"
        );
    }

    #[test]
    fn cron_jobs() {
        assert_eq!(parse_cron("PER 300 INFO", 0), Some((0, 300, "INFO")));
        assert_eq!(parse_cron("PER 59 INFO", 0), None);
        assert_eq!(
            parse_cron("SCH 07:30 UPTIME", 0),
            Some((1, 27_000, "UPTIME"))
        );
        assert_eq!(parse_cron("SCH 24:00 X", 0), None);
        assert_eq!(
            parse_cron("AT 1800000000 X", 1_700_000_001),
            Some((2, 1_800_000_000, "X"))
        );
        assert_eq!(parse_cron("AT 1800000000 X", 0), None);
        // 1_699_920_000 is a UTC midnight.
        assert!(daily_due(1_699_920_000 + 86_400 * 3 + 30_000, 27_000, 0));
        assert!(!daily_due(1_699_920_000 + 86_400 * 3 + 20_000, 27_000, 0));
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local CRON ADD PER 600 UPTIME").0,
            "OM: CRON Job 0 ADDED."
        );
        let (reply, report) = run(&mut context, "/nexus-local CRON");
        assert_eq!(reply, "OM: Paging CRON list...");
        assert_eq!(report, "OM CRON Table:\n[0] PER:600 -> UPTIME\n");
        assert_eq!(
            run(&mut context, "/nexus-local CRON REM 0").0,
            "OM: CRON Job 0 REMOVED."
        );
        assert_eq!(
            run(&mut context, "/nexus-local CRON REM 9").0,
            "OM: Invalid CRON ID"
        );
        assert_eq!(
            run(&mut context, "/nexus-local CRON ADD PER 10 X").0,
            "OM: CRON expects PER >=60, SCH HH:MM UTC, or future AT timestamp; command 1-63 bytes"
        );
        // The test clock is 22:13:20 UTC: 23:00 still runs today, 07:30
        // tomorrow (H-21.3).
        run(&mut context, "/nexus-local CRON ADD SCH 23:00 UPTIME");
        run(&mut context, "/nexus-local CRON ADD SCH 07:30 UPTIME");
        let (late, early) = (cron_job(&context.vault, 0), cron_job(&context.vault, 1));
        assert_eq!((late.value, late.last_run), (82_800, 0));
        assert_eq!(early.last_run, 1_700_000_000);
        assert!(daily_due(1_699_920_000 + 83_000, late.value, late.last_run));
        assert!(!daily_due(
            1_699_920_000 + 83_000,
            early.value,
            early.last_run
        ));
    }
}
