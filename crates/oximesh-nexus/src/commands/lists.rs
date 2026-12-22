// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Firewall lists kept in the vault, with C++ Nexus texts:
//! `PRALLOW`/`PRBLOCK` (channel hashes for undecodable packets), `RDROP`
//! (relay bytes) and `NIGN` (ignored nodes).

use core::fmt::Write as _;

use oximesh_store::nexus_vault::{fields, Field, NexusVault};

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `PRALLOW` / `PRWHITELIST`.
pub const PRALLOW: CommandSpec = CommandSpec {
    names: &["PRALLOW", "PRWHITELIST"],
    usage: help_text!("PRALLOW [ADD|REM <hash>|LIST]"),
    summary: help_text!("Only relay undecodable packets on these channel hashes"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: private_list,
};

/// `PRBLOCK` / `PRBLACKLIST`.
pub const PRBLOCK: CommandSpec = CommandSpec {
    names: &["PRBLOCK", "PRBLACKLIST"],
    usage: help_text!("PRBLOCK [ADD|REM <hash>|LIST]"),
    summary: help_text!("Drop undecodable packets on these channel hashes"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: private_list,
};

/// `RDROP` / `RUNDROP`.
pub const RDROP: CommandSpec = CommandSpec {
    names: &["RDROP", "RUNDROP"],
    usage: help_text!("RDROP [<relay hex>|CLEAR|LIST]"),
    summary: help_text!("Drop packets relayed by a node (relay byte)"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: rdrop,
};

/// `IDR` / `IGNORE-DUPE-RELAY` and `UNIDR`.
pub const IDR: CommandSpec = CommandSpec {
    names: &["IDR", "IGNORE-DUPE-RELAY", "UNIDR"],
    usage: help_text!("IDR [<relay hex>|CLEAR|LIST], UNIDR <relay hex>"),
    summary: help_text!("Never cancel our relay because of these relays' copies"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: idr,
};

/// `NIGN`.
pub const NIGN: CommandSpec = CommandSpec {
    names: &["NIGN"],
    usage: help_text!("NIGN [ADD|REM <!id>|LIST]"),
    summary: help_text!("Drop every packet from a node"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: nign,
};

/// A list of up to 16 non-zero u32 entries in a vault field.
fn read_u32_list(vault: &NexusVault, field: Field) -> [u32; 16] {
    let mut list = [0u32; 16];
    for (slot, bytes) in list.iter_mut().zip(vault.bytes(field).chunks_exact(4)) {
        *slot = u32::from_le_bytes(bytes.try_into().expect("4 bytes"));
    }
    list
}

fn write_u32_list(vault: &mut NexusVault, field: Field, list: &[u32]) {
    let mut bytes = [0u8; 256];
    for (chunk, value) in bytes.chunks_exact_mut(4).zip(list) {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    vault.set_bytes(field, &bytes[..field.len]);
}

/// Reads a number like C `strtoul(text, NULL, base)`: leading digits only,
/// base 0 meaning `0x` hex, leading-0 octal or decimal. Nothing gives 0.
pub(crate) fn strtoul(text: &str, base: u32) -> u32 {
    let text = text.trim_start();
    let (digits, radix) = match base {
        0 if text.starts_with("0x") || text.starts_with("0X") => (&text[2..], 16),
        0 if text.starts_with('0') && text.len() > 1 => (&text[1..], 8),
        0 => (text, 10),
        16 => (
            text.strip_prefix("0x")
                .or_else(|| text.strip_prefix("0X"))
                .unwrap_or(text),
            16,
        ),
        radix => (text, radix),
    };
    let end = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    u32::from_str_radix(&digits[..end], radix).unwrap_or(if end > 0 { u32::MAX } else { 0 })
}

/// Splits `ADD 123` into the keyword and the rest.
fn keyword(args: &str) -> (&str, &str) {
    let args = args.trim();
    args.split_once(' ')
        .map(|(word, rest)| (word, rest.trim_start()))
        .unwrap_or((args, ""))
}

fn private_list(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let allow = PRALLOW.matches(invocation.command);
    let (field, name) = if allow {
        (fields::CH_WHITELIST, "Whitelist")
    } else {
        (fields::CH_BLACKLIST, "Blacklist")
    };
    let mut list = [0u32; 16];
    context.with_vault(&mut |vault| list = read_u32_list(vault, field));
    let (word, rest) = keyword(invocation.args);

    if word.eq_ignore_ascii_case("ADD") {
        let hash = strtoul(rest, 0);
        if hash < 8 {
            write!(out, "OM: {name} - Only Ch 8+ allowed")?;
        } else if list.contains(&hash) {
            write!(out, "OM: Ch {hash} (0x{hash:X}) already in list")?;
        } else if let Some(slot) = list.iter_mut().find(|entry| **entry == 0) {
            *slot = hash;
            context.with_vault(&mut |vault| write_u32_list(vault, field, &list));
            write!(out, "OM: Ch {hash} (0x{hash:X}) added to {name}")?;
        } else {
            write!(out, "OM: List full (max 16)")?;
        }
    } else if word.eq_ignore_ascii_case("REM") {
        let hash = strtoul(rest, 0);
        if let Some(slot) = list.iter_mut().find(|entry| **entry == hash) {
            *slot = 0;
            context.with_vault(&mut |vault| write_u32_list(vault, field, &list));
            write!(out, "OM: Ch {hash} (0x{hash:X}) removed from {name}")?;
        } else {
            write!(out, "OM: Ch {hash} (0x{hash:X}) not found in {name}")?;
        }
    } else if word.is_empty() || word.eq_ignore_ascii_case("LIST") {
        write!(out, "OM {name}: ")?;
        for hash in list.iter().filter(|&&hash| hash != 0) {
            write!(out, "{hash}(0x{hash:X}) ")?;
        }
    }
    Ok(())
}

/// A 256-bit relay-byte mask in the vault and its C++ texts.
struct RelayMask {
    field: Field,
    name: &'static str,
    cleared: &'static str,
    added: &'static str,
    removed: &'static str,
}

const RELAY_DROPS: RelayMask = RelayMask {
    field: fields::RELAY_DROP_MASK,
    name: "RDROP",
    cleared: "Relay Drop Mask",
    added: "DROPPED",
    removed: "ALLOWED",
};

const IGNORE_DUPE_RELAYS: RelayMask = RelayMask {
    field: fields::IGNORE_DUPE_RELAY_MASK,
    name: "IDR",
    cleared: "IDR Mask",
    added: "added to IDR",
    removed: "removed from IDR",
};

/// How a relay-mask command name behaves in C++.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MaskCommand {
    /// Adds; CLEAR and LIST work; alone it lists (`RDROP`, `IDR`).
    Add,
    /// Adds; CLEAR and LIST work; alone it is unknown (`IGNORE-DUPE-RELAY`).
    AddNeedsArgument,
    /// Removes; CLEAR and LIST work; alone it is unknown (`RUNDROP`).
    Remove,
    /// Removes only, every argument is a relay byte (`UNIDR`).
    RemoveOnly,
}

fn relay_mask(
    mask_spec: &RelayMask,
    command: MaskCommand,
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let arg = invocation.args.trim();
    if arg.is_empty() && command != MaskCommand::Add {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Ok(());
    }
    let mut mask = [0u8; 32];
    context.with_vault(&mut |vault| mask.copy_from_slice(vault.bytes(mask_spec.field)));
    let keywords = command != MaskCommand::RemoveOnly;

    if keywords && arg.eq_ignore_ascii_case("CLEAR") {
        context.with_vault(&mut |vault| vault.set_bytes(mask_spec.field, &[0; 32]));
        write!(out, "OM: {} CLEARED.", mask_spec.cleared)?;
    } else if keywords && (arg.is_empty() || arg.eq_ignore_ascii_case("LIST")) {
        write!(out, "OM {}: ", mask_spec.name)?;
        for relay in 0..=255u8 {
            if mask[usize::from(relay / 8)] & (1 << (relay % 8)) != 0 {
                write!(out, "*{relay:02X} ")?;
            }
        }
    } else {
        let add = matches!(command, MaskCommand::Add | MaskCommand::AddNeedsArgument);
        // One relay byte, 1 or 2 hex digits: C++ strtoul made "xyz" relay
        // *00 and cut "1FF" to *FF (review NX-10).
        let hex = arg.strip_prefix('*').unwrap_or(arg);
        let Some(relay) = (1..=2)
            .contains(&hex.len())
            .then(|| u8::from_str_radix(hex, 16).ok())
            .flatten()
        else {
            write!(
                out,
                "OM {}: give the relay byte as hex, e.g. *A4",
                mask_spec.name
            )?;
            return Ok(());
        };
        let (byte, bit) = (usize::from(relay / 8), 1 << (relay % 8));
        if add {
            mask[byte] |= bit;
        } else {
            mask[byte] &= !bit;
        }
        context.with_vault(&mut |vault| vault.set_bytes(mask_spec.field, &mask));
        let done = if add {
            mask_spec.added
        } else {
            mask_spec.removed
        };
        write!(out, "OM: Relay *{relay:02X} {done}")?;
    }
    Ok(())
}

fn rdrop(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let command = if invocation.command.eq_ignore_ascii_case("RDROP") {
        MaskCommand::Add
    } else {
        MaskCommand::Remove
    };
    relay_mask(&RELAY_DROPS, command, invocation, context, out)
}

fn idr(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let name = invocation.command;
    let command = if name.eq_ignore_ascii_case("UNIDR") {
        MaskCommand::RemoveOnly
    } else if name.eq_ignore_ascii_case("IDR") {
        MaskCommand::Add
    } else {
        MaskCommand::AddNeedsArgument
    };
    relay_mask(&IGNORE_DUPE_RELAYS, command, invocation, context, out)
}

fn nign(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // The ignore list is a count plus up to 64 node numbers.
    let mut list = heapless::Vec::<u32, 64>::new();
    context.with_vault(&mut |vault| {
        let count = usize::from(vault.u16(fields::NEXUS_IGNORE_COUNT)).min(64);
        for bytes in vault.bytes(fields::NEXUS_IGNORE_LIST)[..count * 4].chunks_exact(4) {
            let _ = list.push(u32::from_le_bytes(bytes.try_into().expect("4 bytes")));
        }
    });
    let save = |context: &mut dyn NexusContext, list: &heapless::Vec<u32, 64>| {
        context.with_vault(&mut |vault| {
            let mut bytes = [0u8; 256];
            for (chunk, node) in bytes.chunks_exact_mut(4).zip(list.iter()) {
                chunk.copy_from_slice(&node.to_le_bytes());
            }
            vault.set_bytes(fields::NEXUS_IGNORE_LIST, &bytes);
            vault.set_u16(fields::NEXUS_IGNORE_COUNT, list.len() as u16);
        });
    };
    // C++ parseNexusID: skip spaces and '!', then hex.
    let node_id = |text: &str| strtoul(text.trim_start_matches([' ', '!']), 16);
    let (word, rest) = keyword(invocation.args);

    if word.eq_ignore_ascii_case("ADD") {
        let node = node_id(rest);
        if node == 0 {
            write!(out, "OM: Invalid node ID")?;
        } else if list.is_full() {
            write!(out, "OM: NIGN list full (64)")?;
        } else if list.contains(&node) {
            write!(out, "OM: !{node:08x} already ignored")?;
        } else {
            let _ = list.push(node);
            save(context, &list);
            write!(out, "OM: !{node:08x} ADDED to ignores")?;
        }
    } else if word.eq_ignore_ascii_case("REM") {
        let node = node_id(rest);
        if let Some(index) = list.iter().position(|&entry| entry == node) {
            list.remove(index);
            save(context, &list);
            write!(out, "OM: !{node:08x} REMOVED")?;
        } else {
            write!(out, "OM: !{node:08x} not in list")?;
        }
    } else if word.is_empty() || word.eq_ignore_ascii_case("LIST") {
        writeln!(out, "OM: Paging ignore list ({} nodes)...", list.len())?;
        // C++ titles the report "JT Ignores" and paging adds its own "JT ".
        out.start_report("OM Ignores");
        if list.is_empty() {
            writeln!(out.report(), "List empty.")?;
        }
        for (index, node) in list.iter().enumerate() {
            let mut name = heapless::String::<8>::new();
            context.visit_nodes(&mut |summary| {
                if summary.num == *node {
                    let _ = name.push_str(&summary.short_name);
                }
            });
            let name = if name.is_empty() {
                "???"
            } else {
                name.as_str()
            };
            writeln!(out.report(), "[{index}] !{node:08x} ({name})")?;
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
        let _ = (spec.run)(&invocation, context, &mut response);
        response
    }

    #[test]
    fn private_lists_add_list_and_remove_like_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(PRBLOCK, "/nexus-local PRBLOCK ADD 5", &mut context).reply(),
            "OM: Blacklist - Only Ch 8+ allowed"
        );
        assert_eq!(
            run(PRBLOCK, "/nexus-local PRBLOCK ADD 0xBB", &mut context).reply(),
            "OM: Ch 187 (0xBB) added to Blacklist"
        );
        assert_eq!(
            run(PRBLOCK, "/nexus-local PRBLOCK ADD 187", &mut context).reply(),
            "OM: Ch 187 (0xBB) already in list"
        );
        assert_eq!(
            run(PRBLOCK, "/nexus-local PRBLOCK", &mut context).reply(),
            "OM Blacklist: 187(0xBB) "
        );
        assert_eq!(
            context.vault.bytes(fields::CH_BLACKLIST)[..4],
            [187, 0, 0, 0]
        );
        assert_eq!(
            run(PRALLOW, "/nexus-local PRWHITELIST LIST", &mut context).reply(),
            "OM Whitelist: "
        );
        assert_eq!(
            run(PRBLOCK, "/nexus-local PRBLOCK REM 0xBB", &mut context).reply(),
            "OM: Ch 187 (0xBB) removed from Blacklist"
        );
    }

    #[test]
    fn rdrop_sets_the_cpp_relay_bit() {
        let mut context = TestContext::default();
        assert_eq!(
            run(RDROP, "/nexus-local RDROP *a4", &mut context).reply(),
            "OM: Relay *A4 DROPPED"
        );
        assert_eq!(
            context.vault.bytes(fields::RELAY_DROP_MASK)[0xA4 / 8],
            1 << (0xA4 % 8)
        );
        assert_eq!(
            run(RDROP, "/nexus-local RDROP", &mut context).reply(),
            "OM RDROP: *A4 "
        );
        assert_eq!(
            run(RDROP, "/nexus-local RUNDROP A4", &mut context).reply(),
            "OM: Relay *A4 ALLOWED"
        );
        assert_eq!(
            run(RDROP, "/nexus-local RDROP LIST", &mut context).reply(),
            "OM RDROP: "
        );
    }

    #[test]
    fn idr_and_rundrop_follow_cpp_argument_rules() {
        let mut context = TestContext::default();
        assert_eq!(
            run(IDR, "/nexus-local IDR *a4", &mut context).reply(),
            "OM: Relay *A4 added to IDR"
        );
        assert_eq!(
            context.vault.bytes(fields::IGNORE_DUPE_RELAY_MASK)[0xA4 / 8],
            1 << (0xA4 % 8)
        );
        assert_eq!(
            run(IDR, "/nexus-local IDR", &mut context).reply(),
            "OM IDR: *A4 "
        );
        // C++ strtoul read "CLEAR" as hex C and removed *0C; refused now
        // (review NX-10).
        assert_eq!(
            run(IDR, "/nexus-local UNIDR CLEAR", &mut context).reply(),
            "OM IDR: give the relay byte as hex, e.g. *A4"
        );
        assert_eq!(
            run(RDROP, "/nexus-local RDROP 1FF", &mut context).reply(),
            "OM RDROP: give the relay byte as hex, e.g. *A4"
        );
        assert_eq!(
            run(IDR, "/nexus-local UNIDR A4", &mut context).reply(),
            "OM: Relay *A4 removed from IDR"
        );
        assert_eq!(
            run(IDR, "/nexus-local IDR CLEAR", &mut context).reply(),
            "OM: IDR Mask CLEARED."
        );
        assert_eq!(
            run(IDR, "/nexus-local UNIDR", &mut context).reply(),
            "OM: Unknown command 'UNIDR'"
        );
        assert_eq!(
            run(RDROP, "/nexus-local RUNDROP", &mut context).reply(),
            "OM: Unknown command 'RUNDROP'"
        );
    }

    #[test]
    fn nign_keeps_the_cpp_count_and_list() {
        let mut context = TestContext::default();
        assert_eq!(
            run(NIGN, "/nexus-local NIGN ADD !0a1b2c67", &mut context).reply(),
            "OM: !0a1b2c67 ADDED to ignores"
        );
        assert_eq!(context.vault.u16(fields::NEXUS_IGNORE_COUNT), 1);
        let response = run(NIGN, "/nexus-local NIGN", &mut context);
        assert_eq!(response.reply(), "OM: Paging ignore list (1 nodes)...\n");
        assert_eq!(
            response.report_text(),
            "OM OM Ignores:\n[0] !0a1b2c67 (Uxie)\n"
        );
        assert_eq!(
            run(NIGN, "/nexus-local NIGN REM 0a1b2c67", &mut context).reply(),
            "OM: !0a1b2c67 REMOVED"
        );
        assert_eq!(context.vault.u16(fields::NEXUS_IGNORE_COUNT), 0);
        assert_eq!(strtoul("010", 0), 8);
    }
}
