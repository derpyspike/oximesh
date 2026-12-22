// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `ZH`: Nexus Zero-Hop, with the C++ texts (`NexusCommands.cpp`).
//!
//! The switches and the manual mask change the vault in RAM (`SAVE` writes
//! them); the auto masks are RAM-only, as in C++. The rule itself is in
//! [`crate::zero_hop`].
// A command left out of the image leaves its helpers unused.
#![cfg_attr(feature = "no-cmd-zerohop", allow(dead_code, unused_imports))]

use core::fmt::Write as _;

use heapless::String;
use oximesh_store::nexus_vault::fields;

use crate::args::skip_token;
use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::relay_names;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::zero_hop::{self, config, AutoMasks, Mask};

/// `ZH`.
#[cfg(not(feature = "no-cmd-zerohop"))]
pub const ZH: CommandSpec = CommandSpec {
    names: &["ZH"],
    usage: help_text!("ZH [ON|OFF|POS ON|OFF|TELE ON|OFF|RT ON|OFF|CB ON|OFF|ADD <hex>|DEL <hex>|SYNC|CLEAR [ROUTER|CLIENT]|EXPORT|IMPORT <b64>|LIST|SHORT|PAGED [MANUAL|ROUTER|CLIENT|ALL]|LISTS]"),
    summary: help_text!("Zero-Hop: relays whose packets keep their hop limit"),
    category: Category::Routing,
    scope: Scope::Any,
    run: zh,
};

/// `strncasecmp(text, prefix, len) == 0`, returning the rest.
fn prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// `strcasecmp(text, word) == 0 || strncasecmp(text, "word ", n+1) == 0`.
fn word(text: &str, name: &str) -> bool {
    text.eq_ignore_ascii_case(name)
        || (crate::args::starts_ci(text, name) && text.as_bytes().get(name.len()) == Some(&b' '))
}

/// C `strtoul(text, NULL, 16)` cast to a byte: leading spaces, a sign, an
/// optional `0x`, then hex digits up to the first other character.
fn strtoul_hex_byte(text: &str) -> u8 {
    let text = text.trim_start_matches([' ', '\t']);
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_hexdigit()))
        .unwrap_or(text);
    let mut value: u64 = 0;
    for digit in text.chars().map_while(|c| c.to_digit(16)) {
        value = value.wrapping_mul(16).wrapping_add(u64::from(digit));
    }
    let value = if negative {
        value.wrapping_neg()
    } else {
        value
    };
    value as u8
}

/// `zeroHopListMask`: which list a view shows. `None` = all (the effective
/// set); `Err` for an unknown name.
fn list_target(target: &str) -> Result<(Option<Which>, &'static str), ()> {
    let is = |names: &[&str]| names.iter().any(|name| target.eq_ignore_ascii_case(name));
    if target.is_empty() || is(&["MANUAL", "M", "MAN"]) {
        Ok((Some(Which::Manual), "manual"))
    } else if is(&["ROUTER", "R", "RT"]) {
        Ok((Some(Which::Router), "router"))
    } else if is(&["CLIENT", "C", "CB", "CLIENT_BASE"]) {
        Ok((Some(Which::Client), "client"))
    } else if is(&["ALL", "A", "EFFECTIVE"]) {
        Ok((None, "all"))
    } else {
        Err(())
    }
}

#[derive(Clone, Copy)]
enum Which {
    Manual,
    Router,
    Client,
}

/// Everything a view needs, read once.
struct Masks {
    config: u8,
    manual: Mask,
    auto: AutoMasks,
}

impl Masks {
    fn read(context: &mut dyn NexusContext) -> Self {
        let mut config = 0;
        let mut manual = [0u8; 32];
        context.with_vault(&mut |vault| {
            config = vault.u8(fields::ZERO_HOP_CONFIG);
            manual = zero_hop::manual(vault);
        });
        Self {
            config,
            manual,
            auto: context.zero_hop_auto(),
        }
    }

    fn contains(&self, which: Option<Which>, id: u8) -> bool {
        match which {
            Some(Which::Manual) => zero_hop::has(&self.manual, id),
            Some(Which::Router) => zero_hop::has(&self.auto.router, id),
            Some(Which::Client) => zero_hop::has(&self.auto.client, id),
            None => zero_hop::is_zero_hop_node(self.config, &self.manual, &self.auto, id),
        }
    }
}

fn update_config(context: &mut dyn NexusContext, f: impl Fn(u8) -> u8) {
    context.with_vault(&mut |vault| {
        let value = vault.u8(fields::ZERO_HOP_CONFIG);
        vault.set_u8(fields::ZERO_HOP_CONFIG, f(value));
    });
}

fn update_manual(context: &mut dyn NexusContext, f: &mut dyn FnMut(&mut Mask)) {
    context.with_vault(&mut |vault| {
        let mut mask = zero_hop::manual(vault);
        f(&mut mask);
        vault.set_bytes(fields::ZERO_HOP_MASK, &mask);
    });
}

/// `ON`/`OFF` for a switch bit; anything else leaves it.
fn switch(context: &mut dyn NexusContext, verb: &str, bit: u8) {
    if verb.eq_ignore_ascii_case("ON") {
        update_config(context, |value| value | bit);
    } else if verb.eq_ignore_ascii_case("OFF") {
        update_config(context, |value| value & !bit);
    }
}

fn zh(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    let is = |name: &str| p.eq_ignore_ascii_case(name);

    if is("ON") {
        switch(context, "ON", config::ENABLED);
    } else if is("OFF") {
        switch(context, "OFF", config::ENABLED);
    } else if let Some(verb) = prefix(p, "POS ") {
        switch(context, verb, config::POSITION);
    } else if let Some(verb) = prefix(p, "TELE ") {
        switch(context, verb, config::TELEMETRY);
    } else if prefix(p, "ROUTER ").is_some() || prefix(p, "RT ").is_some() {
        switch(context, skip_token(p), config::AUTO_ROUTER);
    } else if prefix(p, "CLIENT ").is_some()
        || prefix(p, "CLIENT_BASE ").is_some()
        || prefix(p, "CB ").is_some()
    {
        switch(context, skip_token(p), config::AUTO_CLIENT);
    } else if let Some(rest) = prefix(p, "ADD ") {
        let id = strtoul_hex_byte(rest);
        update_manual(context, &mut |mask| zero_hop::set(mask, id, true));
        write!(out, "OM: ZH ID 0x{id:02X} ADDED")?;
        return Ok(());
    } else if let Some(rest) = prefix(p, "DEL ") {
        let id = strtoul_hex_byte(rest);
        update_manual(context, &mut |mask| zero_hop::set(mask, id, false));
        write!(out, "OM: ZH ID 0x{id:02X} REMOVED")?;
        return Ok(());
    } else if is("SYNC") {
        let mut ids = heapless::Vec::<u8, 128>::new();
        context.visit_nodes(&mut |node| {
            if node.favorite
                && node.has_user
                && matches!(node.role, "ROUTER" | "ROUTER_LATE" | "CLIENT_BASE")
            {
                let _ = ids.push(node.num as u8);
            }
        });
        update_manual(context, &mut |mask| {
            for &id in &ids {
                zero_hop::set(mask, id, true);
            }
        });
        write!(out, "OM: ZH SYNC OK ({} nodes)", ids.len())?;
        return Ok(());
    } else if prefix(p, "CLEAR ").is_some() {
        let target = skip_token(p);
        let target_is = |names: &[&str]| names.iter().any(|name| target.eq_ignore_ascii_case(name));
        if target_is(&["ROUTER", "RT"]) {
            context.clear_zero_hop_auto(true);
            write!(out, "OM: ZH ROUTER MASK CLEARED")?;
        } else if target_is(&["CLIENT", "CLIENT_BASE", "CB"]) {
            context.clear_zero_hop_auto(false);
            write!(out, "OM: ZH CLIENT MASK CLEARED")?;
        } else {
            write!(out, "OM: ZH CLEAR <ROUTER|CLIENT>")?;
        }
        return Ok(());
    } else if is("CLEAR") {
        update_manual(context, &mut |mask| *mask = [0; 32]);
        write!(out, "OM: ZH MASK CLEARED")?;
        return Ok(());
    } else if is("EXPORT") || is("OUTPUT") || is("OUT") || is("B64") {
        let masks = Masks::read(context);
        let mut text = String::<48>::new();
        zero_hop::base64_encode(&masks.manual, &mut text);
        write!(out, "OM ZH B64: {text}")?;
        return Ok(());
    } else if prefix(p, "IMPORT ").is_some()
        || prefix(p, "INPUT ").is_some()
        || prefix(p, "IN ").is_some()
    {
        let mut decoded = [0u8; 32];
        // C++ says "got 0 bytes" when the text decodes to too much;
        // OxiMesh reports what it decodes to.
        let text = skip_token(p);
        let written = zero_hop::base64_decode(text, &mut decoded)
            .unwrap_or_else(|| zero_hop::base64_len(text));
        if written != 32 {
            write!(out, "OM: ZH IMPORT failed (got {written} bytes, need 32)")?;
        } else {
            update_manual(context, &mut |mask| *mask = decoded);
            write!(out, "OM: ZH IMPORT OK (32 bytes / 256 relays)")?;
        }
        return Ok(());
    } else if word(p, "LIST") {
        list(context, out, skip_token(p))?;
        return Ok(());
    } else if word(p, "SHORT") || word(p, "S") || word(p, "HEX") {
        short(context, out, skip_token(p))?;
        return Ok(());
    } else if word(p, "PAGED") || word(p, "PG") || word(p, "P") {
        paged(context, out, skip_token(p))?;
        return Ok(());
    } else if is("LISTS") {
        lists(context, out)?;
        return Ok(());
    }

    // Everything else, including the switches, answers with the status.
    let masks = Masks::read(context);
    let on = |bit: u8| if masks.config & bit != 0 { "ON" } else { "OFF" };
    write!(
        out,
        "OM: ZH {} (POS:{} TELE:{} RTR:{}[{}] CLI:{}[{}])",
        on(config::ENABLED),
        on(config::POSITION),
        on(config::TELEMETRY),
        on(config::AUTO_ROUTER),
        zero_hop::count(&masks.auto.router),
        on(config::AUTO_CLIENT),
        zero_hop::count(&masks.auto.client)
    )?;
    Ok(())
}

fn unknown_list(out: &mut Response, target: &str) -> core::fmt::Result {
    write!(
        out,
        "OM: ZH unknown list '{target}' (MANUAL|ROUTER|CLIENT|ALL)"
    )
}

/// `ZH LIST`: one reply, entries while 40 bytes of a 250-byte buffer are
/// left (the reply then keeps the first 199).
fn list(context: &mut dyn NexusContext, out: &mut Response, target: &str) -> core::fmt::Result {
    let Ok((which, label)) = list_target(target) else {
        return unknown_list(out, target);
    };
    let masks = Masks::read(context);
    let mut text = String::<256>::new();
    let _ = writeln!(text, "ZH List ({label}):");
    let mut count = 0;
    for id in 0..=255u8 {
        if masks.contains(which, id) && text.len() < 250 - 40 {
            let names = relay_names::<31>(context, id);
            let _ = writeln!(
                text,
                "[{id:02X}] {}",
                if names.is_empty() { "?" } else { &names }
            );
            count += 1;
        }
    }
    if count == 0 {
        write!(out, "OM: ZH List ({label}) is EMPTY")
    } else {
        out.write_str(&text)
    }
}

/// `ZH SHORT`: hex bytes only, as many as fit a 250-byte buffer.
fn short(context: &mut dyn NexusContext, out: &mut Response, target: &str) -> core::fmt::Result {
    let Ok((which, label)) = list_target(target) else {
        return unknown_list(out, target);
    };
    let masks = Masks::read(context);
    let mut text = String::<250>::new();
    let mut left = 250usize;
    let mut count = 0;
    for id in 0..=255u8 {
        if !masks.contains(which, id) {
            continue;
        }
        let width = if count == 0 { 2 } else { 3 };
        // C++ stops when snprintf would not fit (`w >= left`).
        if width >= left {
            break;
        }
        if count == 0 {
            let _ = write!(text, "{id:02X}");
        } else {
            let _ = write!(text, " {id:02X}");
        }
        left -= width;
        count += 1;
    }
    if count == 0 {
        write!(out, "OM: ZH [{label}] (short) empty")
    } else {
        write!(out, "OM ZH [{label}] ({count}): {text}")
    }
}

/// `ZH PAGED`: the LIST entries as a paged report.
fn paged(context: &mut dyn NexusContext, out: &mut Response, target: &str) -> core::fmt::Result {
    let Ok((which, label)) = list_target(target) else {
        return unknown_list(out, target);
    };
    let masks = Masks::read(context);
    let mut title = String::<32>::new();
    let _ = write!(title, "ZH List ({label})");
    out.start_report(&title);
    let mut count = 0;
    for id in 0..=255u8 {
        if masks.contains(which, id) {
            let names = relay_names::<31>(context, id);
            let _ = writeln!(
                out.report(),
                "[{id:02X}] {}",
                if names.is_empty() { "?" } else { &names }
            );
            count += 1;
        }
    }
    if count == 0 {
        let _ = write!(out.report(), "(empty)");
    } else {
        let _ = write!(out.report(), "-- {count} entries --");
    }
    write!(out, "OM: Paging ZH [{label}] list ({count} entries)...")
}

/// `ZH LISTS`: all three masks in one paged report. As C++, the section
/// headers are appended without a newline.
fn lists(context: &mut dyn NexusContext, out: &mut Response) -> core::fmt::Result {
    let masks = Masks::read(context);
    out.start_report("ZH Lists");
    let sections = [
        (Which::Manual, "manual", true),
        (
            Which::Router,
            "router",
            masks.config & config::AUTO_ROUTER != 0,
        ),
        (
            Which::Client,
            "client",
            masks.config & config::AUTO_CLIENT != 0,
        ),
    ];
    let mut grand = 0;
    for (which, label, on) in sections {
        let count = (0..=255u8)
            .filter(|&id| masks.contains(Some(which), id))
            .count();
        let _ = write!(
            out.report(),
            "-- {label}{} ({count}) --",
            if on { "" } else { " [OFF]" }
        );
        grand += count;
        for id in 0..=255u8 {
            if masks.contains(Some(which), id) {
                let names = relay_names::<31>(context, id);
                let _ = writeln!(
                    out.report(),
                    "[{id:02X}] {}",
                    if names.is_empty() { "?" } else { &names }
                );
            }
        }
    }
    let _ = write!(out.report(), "-- all: {grand} entries --");
    write!(
        out,
        "OM: Paging ZH lists (manual/router/client, {grand} total)..."
    )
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
        (ZH.run)(&invocation, context, &mut response).unwrap();
        (response.reply().into(), response.report_text().into())
    }

    fn reply(context: &mut TestContext, line: &str) -> StdString {
        run(context, line).0
    }

    #[test]
    fn switches_and_status() {
        let mut context = TestContext::default();
        assert_eq!(
            reply(&mut context, "/nexus-local ZH"),
            "OM: ZH OFF (POS:OFF TELE:OFF RTR:OFF[0] CLI:OFF[0])"
        );
        reply(&mut context, "/nexus-local ZH on");
        reply(&mut context, "/nexus-local ZH POS ON");
        reply(&mut context, "/nexus-local ZH RT ON");
        context.zero_hop_auto.client[0] = 0b11;
        assert_eq!(
            reply(&mut context, "/nexus-local ZH CB ON"),
            "OM: ZH ON (POS:ON TELE:OFF RTR:ON[0] CLI:ON[2])"
        );
        assert_eq!(context.vault.u8(fields::ZERO_HOP_CONFIG), 0x1D);
        reply(&mut context, "/nexus-local ZH POS OFF");
        // Unknown text answers with the status too.
        assert_eq!(
            reply(&mut context, "/nexus-local ZH BOGUS"),
            "OM: ZH ON (POS:OFF TELE:OFF RTR:ON[0] CLI:ON[2])"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH CLEAR CB"),
            "OM: ZH CLIENT MASK CLEARED"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH CLEAR X"),
            "OM: ZH CLEAR <ROUTER|CLIENT>"
        );
        assert_eq!(context.zero_hop_auto.client, [0; 32]);
    }

    #[test]
    fn manual_mask_edits() {
        let mut context = TestContext::default();
        assert_eq!(
            reply(&mut context, "/nexus-local ZH ADD f0"),
            "OM: ZH ID 0xF0 ADDED"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH ADD 0x67"),
            "OM: ZH ID 0x67 ADDED"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH ADD zz"),
            "OM: ZH ID 0x00 ADDED"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH DEL 0"),
            "OM: ZH ID 0x00 REMOVED"
        );
        // The test NodeDB: Uxie !0a1b2c67, Vulp !2c3d4ef0.
        assert_eq!(
            reply(&mut context, "/nexus-local ZH LIST"),
            "ZH List (manual):\n[67] Uxie\n[F0] Vulp\n"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH SHORT"),
            "OM ZH [manual] (2): 67 F0"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH S ROUTER"),
            "OM: ZH [router] (short) empty"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH LIST X"),
            "OM: ZH unknown list 'X' (MANUAL|ROUTER|CLIENT|ALL)"
        );
        let exported = reply(&mut context, "/nexus-local ZH EXPORT");
        let b64 = StdString::from(exported.strip_prefix("OM ZH B64: ").unwrap());
        assert_eq!(b64.len(), 44);
        assert_eq!(
            reply(&mut context, "/nexus-local ZH CLEAR"),
            "OM: ZH MASK CLEARED"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH LIST"),
            "OM: ZH List (manual) is EMPTY"
        );
        let import = std::format!("/nexus-local ZH IMPORT {b64}");
        assert_eq!(
            reply(&mut context, &import),
            "OM: ZH IMPORT OK (32 bytes / 256 relays)"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH IN AQAA"),
            "OM: ZH IMPORT failed (got 3 bytes, need 32)"
        );
        // Too long: the real size (C++ says 0).
        let long = std::format!("/nexus-local ZH IN {}", "A".repeat(48));
        assert_eq!(
            reply(&mut context, &long),
            "OM: ZH IMPORT failed (got 36 bytes, need 32)"
        );
        assert_eq!(
            reply(&mut context, "/nexus-local ZH SHORT"),
            "OM ZH [manual] (2): 67 F0"
        );
    }

    #[test]
    fn paged_views() {
        let mut context = TestContext::default();
        reply(&mut context, "/nexus-local ZH ADD 67");
        context.zero_hop_auto.router[0xF0 / 8] |= 1 << (0xF0 % 8);
        let (text, report) = run(&mut context, "/nexus-local ZH PAGED ALL");
        // ALL is the effective set: the router mask is off.
        assert_eq!(text, "OM: Paging ZH [all] list (1 entries)...");
        assert_eq!(report, "OM ZH List (all):\n[67] Uxie\n-- 1 entries --");
        let (text, report) = run(&mut context, "/nexus-local ZH LISTS");
        assert_eq!(
            text,
            "OM: Paging ZH lists (manual/router/client, 2 total)..."
        );
        assert_eq!(
            report,
            "OM ZH Lists:\n-- manual (1) --[67] Uxie\n-- router [OFF] (1) --[F0] Vulp\n-- client [OFF] (0) ---- all: 2 entries --"
        );
    }

    #[test]
    fn sync_and_hex_parsing() {
        assert_eq!(strtoul_hex_byte(" 1FF"), 0xFF);
        assert_eq!(strtoul_hex_byte("-1"), 0xFF);
        assert_eq!(strtoul_hex_byte("0xg"), 0);
        let mut context = TestContext::default();
        // Neither test node is a favourite infrastructure node.
        assert_eq!(
            reply(&mut context, "/nexus-local ZH SYNC"),
            "OM: ZH SYNC OK (0 nodes)"
        );
    }
}
