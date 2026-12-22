// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `SEARCHRELAY`/`SRELAY`, `SEARCHKEY` and `NODECRC`, with the C++ texts.

use core::fmt::Write as _;

use heapless::String;

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::relay_names;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::zero_hop::base64_decode;

/// `SEARCHRELAY` / `SRELAY`.
pub const SEARCHRELAY: CommandSpec = CommandSpec {
    names: &["SEARCHRELAY", "SRELAY"],
    usage: help_text!("SEARCHRELAY <[*]relay byte>"),
    summary: help_text!("Nodes whose number ends in a relay byte"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: search_relay,
};

/// `SEARCHKEY`.
pub const SEARCHKEY: CommandSpec = CommandSpec {
    names: &["SEARCHKEY"],
    usage: help_text!("SEARCHKEY <base64 public key>"),
    summary: help_text!("Nodes with this public key"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: search_key,
};

/// `NODECRC`.
pub const NODECRC: CommandSpec = CommandSpec {
    names: &["NODECRC"],
    usage: help_text!("NODECRC <base64 public key>"),
    summary: help_text!("The node number a public key gives (crc32)"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: node_crc,
};

/// C++ matches these only with an argument (`"SEARCHRELAY "`); without one
/// they are unknown commands.
fn unknown(invocation: &Invocation<'_>, out: &mut Response) -> Result<(), CommandError> {
    write!(out, "OM: Unknown command '{}'", invocation.line)?;
    Err(CommandError::UnknownCommand)
}

fn search_relay(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        return unknown(invocation, out);
    }
    // The documented "*A4" display form is hex, as the reply shows it (C++
    // reads it with base 0, so *A4 was 0 and *12 was 0x0c); a bare number
    // keeps C++ base 0 (240, 0xf0).
    let id = match args.strip_prefix('*') {
        Some(hex) => {
            let digits = hex
                .strip_prefix("0x")
                .or_else(|| hex.strip_prefix("0X"))
                .unwrap_or(hex);
            let end = digits
                .find(|c: char| !c.is_ascii_hexdigit())
                .unwrap_or(digits.len());
            u64::from_str_radix(&digits[..end], 16).unwrap_or(0) as u8
        }
        None => crate::args::strtoul_base0(args) as u8,
    };
    let names = relay_names::<63>(context, id);
    if names.is_empty() {
        write!(out, "OM Relay *{id:02x}: No matches in NodeDB")?;
    } else {
        write!(out, "OM Relay *{id:02x} Matches:\n{names}")?;
    }
    Ok(())
}

/// One C++ 64-byte line: at most 63 characters, so a long name loses the
/// newline too.
fn capped_line(out: &mut Response, text: &str) {
    let end = crate::response::floor_char_boundary(text, 63);
    let _ = out.report().write_str(&text[..end]);
}

fn search_key(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        return unknown(invocation, out);
    }
    let mut key = [0u8; 32];
    if base64_decode(args, &mut key) != Some(32) {
        write!(out, "OM: Invalid 32-byte Base64 key")?;
        return Ok(());
    }
    out.start_report("SearchKey Results");
    let mut matches = 0;
    // C++ walks the NodeDB from index 0, which is our own node.
    if context.own_public_key() == Some(key) {
        let system = context.system();
        let mut line = String::<128>::new();
        let _ = writeln!(
            line,
            "!{:08x}: {} ({})",
            system.node_num, system.long_name, system.short_name
        );
        capped_line(out, &line);
        matches += 1;
    }
    context.visit_nodes(&mut |node| {
        if node.public_key == Some(key) {
            let mut line = String::<128>::new();
            let _ = writeln!(
                line,
                "!{:08x}: {} ({})",
                node.num, node.long_name, node.short_name
            );
            capped_line(out, &line);
            matches += 1;
        }
    });
    if matches == 0 {
        let _ = writeln!(out.report(), "No matches found.");
    }
    write!(out, "OM: Found {matches} matching nodes")?;
    Ok(())
}

/// Without a key C++ reads past the end of its command buffer; OxiMesh
/// answers with its usage line instead.
fn node_crc(
    invocation: &Invocation<'_>,
    _context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        write!(out, "OM: Usage: NODECRC <base64-pubkey>")?;
        return Ok(());
    }
    let mut key = [0u8; 32];
    match base64_decode(args, &mut key) {
        None => write!(out, "OM: Base64 decode failed")?,
        Some(32) => {
            let num = oximesh_crypto::node_num_from_public_key(&key);
            write!(out, "OM: !{num:08x} ({num})")?;
        }
        Some(len) => write!(out, "OM: Expected 32-byte pubkey, got {len} bytes")?,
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

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> (StdString, StdString) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (spec.run)(&invocation, context, &mut response);
        (response.reply().into(), response.report_text().into())
    }

    #[test]
    fn search_relay_forms() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &SEARCHRELAY, "/nexus-local SRELAY *0x67").0,
            "OM Relay *67 Matches:\nUxie"
        );
        // The display form is hex: *67 and *f0, as the replies show them.
        assert_eq!(
            run(&mut context, &SEARCHRELAY, "/nexus-local SRELAY *67").0,
            "OM Relay *67 Matches:\nUxie"
        );
        assert_eq!(
            run(&mut context, &SEARCHRELAY, "/nexus-local SRELAY *F0").0,
            "OM Relay *f0 Matches:\nVulp"
        );
        assert_eq!(
            run(&mut context, &SEARCHRELAY, "/nexus-local SEARCHRELAY 240").0,
            "OM Relay *f0 Matches:\nVulp"
        );
        assert_eq!(
            run(&mut context, &SEARCHRELAY, "/nexus-local SRELAY 0x11").0,
            "OM Relay *11: No matches in NodeDB"
        );
        assert_eq!(
            run(&mut context, &SEARCHRELAY, "/nexus-local SRELAY").0,
            "OM: Unknown command 'SRELAY'"
        );
    }

    #[test]
    fn keys_and_crc() {
        let mut context = TestContext::default();
        // 32 zero bytes.
        let zero = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let line = std::format!("/nexus-local NODECRC {zero}");
        let num = oximesh_crypto::node_num_from_public_key(&[0; 32]);
        assert_eq!(
            run(&mut context, &NODECRC, &line).0,
            std::format!("OM: !{num:08x} ({num})")
        );
        assert_eq!(
            run(&mut context, &NODECRC, "/nexus-local NODECRC AQAA").0,
            "OM: Expected 32-byte pubkey, got 3 bytes"
        );
        assert_eq!(
            run(&mut context, &NODECRC, "/nexus-local NODECRC").0,
            "OM: Usage: NODECRC <base64-pubkey>"
        );
        let line = std::format!("/nexus-local SEARCHKEY {zero}");
        let (reply, report) = run(&mut context, &SEARCHKEY, &line);
        assert_eq!(reply, "OM: Found 0 matching nodes");
        assert_eq!(report, "OM SearchKey Results:\nNo matches found.\n");
        assert_eq!(
            run(&mut context, &SEARCHKEY, "/nexus-local SEARCHKEY AQAA").0,
            "OM: Invalid 32-byte Base64 key"
        );
    }
}
