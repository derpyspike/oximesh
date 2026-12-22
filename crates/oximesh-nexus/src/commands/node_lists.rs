// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! NodeDB favourites and ignores, with C++ Nexus texts: `FAV`/`UNFAV`,
//! `IGNORE`/`UNIGNORE` (and their forcing `F` forms, which create an
//! unknown node), `DELNODE`, and the `FAVS` / `IGNORED` lists.
//!
//! Favourites bypass the firewall when `DROP FAV_BYPASS` is on; packets from
//! ignored nodes are dropped before routing.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::{NexusContext, NodeFlag};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `FAV`, `UNFAV`, `FFAV`, `FUNFAV`.
pub const FAV: CommandSpec = CommandSpec {
    names: &["FAV", "UNFAV", "FFAV", "FUNFAV"],
    usage: help_text!("FAV|UNFAV <node>  (FFAV/FUNFAV create unknown nodes)"),
    summary: help_text!("Mark or unmark a node as favourite"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: node_flag,
};

/// `IGNORE`, `UNIGNORE`, `FIGNORE`, `FUNIGNORE`.
pub const IGNORE: CommandSpec = CommandSpec {
    names: &["IGNORE", "UNIGNORE", "FIGNORE", "FUNIGNORE"],
    usage: help_text!("IGNORE|UNIGNORE <node>  (FIGNORE/FUNIGNORE create unknown nodes)"),
    summary: help_text!("Drop, or stop dropping, every packet from a node"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: node_flag,
};

/// `DELNODE`.
pub const DELNODE: CommandSpec = CommandSpec {
    names: &["DELNODE"],
    usage: help_text!("DELNODE <node>"),
    summary: help_text!("Remove a node from the NodeDB"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: delnode,
};

/// `FAVS`.
pub const FAVS: CommandSpec = CommandSpec {
    names: &["FAVS"],
    usage: help_text!("FAVS"),
    summary: help_text!("List favourite nodes"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: favs,
};

/// `IGNORED`.
pub const IGNORED: CommandSpec = CommandSpec {
    names: &["IGNORED"],
    usage: help_text!("IGNORED"),
    summary: help_text!("List ignored nodes"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: ignored,
};

/// C `strtoul(text, &end, 16)` that must consume the whole text: `None`
/// when anything but an optional `0x` and hex digits is left.
fn whole_hex(text: &str) -> Option<u32> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if digits.is_empty() {
        return Some(0);
    }
    Some(u32::from_str_radix(digits, 16).unwrap_or(u32::MAX))
}

/// C `strtoul(text, NULL, 16)`: the leading hex digits, 0 when none.
fn leading_hex(text: &str) -> u32 {
    let end = text
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(text.len());
    match u32::from_str_radix(&text[..end], 16) {
        Ok(value) => value,
        Err(_) if end > 0 => u32::MAX,
        Err(_) => 0,
    }
}

/// C++ `findNodeByShortNameOrHex`: the first word of `text` as `!hex` or
/// `0xhex`, an ALIAS, a short name in the NodeDB, or bare hex. 0 when none.
pub(crate) fn find_node(context: &mut dyn NexusContext, text: &str) -> u32 {
    let word = text.trim_start_matches(' ').split(' ').next().unwrap_or("");
    let target = &word[..crate::response::floor_char_boundary(word, 31)];
    if target.is_empty() {
        return 0;
    }

    let prefixed = if let Some(hex) = target.strip_prefix('!') {
        Some(hex)
    } else if target.starts_with(['x', 'X']) {
        Some(target)
    } else {
        target
            .strip_prefix("0x")
            .or_else(|| target.strip_prefix("0X"))
    };
    if let Some(hex) = prefixed {
        let node = leading_hex(hex);
        if node != 0 {
            return node;
        }
    }

    // Aliases: 16 × (node number, 5-byte NUL-terminated name).
    let mut aliased = 0;
    context.with_vault(&mut |vault| {
        for entry in vault.bytes(fields::ALIASES).chunks_exact(9) {
            let node = u32::from_le_bytes(entry[..4].try_into().expect("4 bytes"));
            let name = &entry[4..];
            let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
            if aliased == 0 && node != 0 && name.eq_ignore_ascii_case(target.as_bytes()) {
                aliased = node;
            }
        }
    });
    if aliased != 0 {
        return aliased;
    }

    let mut named = 0;
    context.visit_nodes(&mut |node| {
        if named == 0 && node.has_user && node.short_name.eq_ignore_ascii_case(target) {
            named = node.num;
        }
    });
    if named != 0 {
        return named;
    }
    whole_hex(target).unwrap_or(0)
}

fn node_flag(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let target = invocation.args.trim_start_matches(' ');
    if target.is_empty() {
        // C++ only matches these names followed by a space.
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Ok(());
    }
    let is = |name: &str| invocation.command.eq_ignore_ascii_case(name);
    let force = is("FFAV") || is("FUNFAV") || is("FIGNORE") || is("FUNIGNORE");
    let (flag, on) = if is("FAV") || is("FFAV") {
        (NodeFlag::Favorite, true)
    } else if is("UNFAV") || is("FUNFAV") {
        (NodeFlag::Favorite, false)
    } else if is("IGNORE") || is("FIGNORE") {
        (NodeFlag::Ignored, true)
    } else {
        (NodeFlag::Ignored, false)
    };

    let node = find_node(context, target);
    let name = if node == 0 {
        None
    } else {
        context.set_node_flag(node, flag, on, force)
    };
    match name {
        Some(name) => {
            let name = if name.is_empty() {
                "UNK"
            } else {
                name.as_str()
            };
            let how = if force { "Forced" } else { "Updated" };
            write!(out, "OM: {how} node !{node:08x} ({name})")?;
        }
        None => {
            let created = if force { " (and could not create)" } else { "" };
            write!(out, "OM: Node '{target}' not found{created}")?;
        }
    }
    Ok(())
}

fn delnode(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let target = invocation.args.trim_start_matches(' ');
    if target.is_empty() {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Ok(());
    }
    let node = find_node(context, target);
    if node == 0 {
        write!(out, "OM: DELNODE Error - Node '{target}' not found")?;
    } else {
        context.delete_node(node);
        write!(out, "OM: Node !{node:08x} removed from DB")?;
    }
    Ok(())
}

/// The paged `!num:name ` list of nodes with a flag.
fn list(
    context: &mut dyn NexusContext,
    out: &mut Response,
    title: &str,
    flagged: fn(&crate::context::NodeSummary) -> bool,
) -> Result<(), CommandError> {
    out.start_report(title);
    let mut result = Ok(());
    let report = out.report();
    context.visit_nodes(&mut |node| {
        if flagged(node) {
            // C++ `%.4s`: at most 4 bytes of the short name.
            let name =
                &node.short_name[..crate::response::floor_char_boundary(&node.short_name, 4)];
            if result.is_ok() {
                result = write!(report, "!{:08x}:{name} ", node.num);
            }
        }
    });
    result?;
    Ok(())
}

fn favs(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    list(context, out, "Favorites", |node| node.favorite)?;
    write!(out, "OM: Paging favorites to mesh...")?;
    Ok(())
}

fn ignored(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    list(context, out, "Ignored", |node| node.ignored)?;
    write!(out, "OM: Paging ignored to mesh...")?;
    Ok(())
}

/// `INFRA`.
pub const INFRA: CommandSpec = CommandSpec {
    names: &["INFRA"],
    usage: help_text!("INFRA"),
    summary: help_text!("Routers and repeaters in the node database"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: infra,
};

/// C++ `INFRA`: every node with a user and an infrastructure role, our own
/// first (C++ keeps it at NodeDB index 0, without a hop count). The title is
/// `OM OM Infrastructure` because C++ passes "JT Infrastructure" to a pager
/// that adds "JT" again.
fn infra(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    const INFRA_ROLES: [&str; 4] = ["ROUTER", "ROUTER_CLIENT", "ROUTER_LATE", "REPEATER"];
    out.start_report("OM Infrastructure");
    let mut count = 0;
    let system = context.system();
    let own_role = crate::commands::format::role_name(system.role_id);
    if INFRA_ROLES.contains(&own_role) {
        let _ = writeln!(
            out.report(),
            "!{:08x}:{}:{own_role}:H-1",
            system.node_num,
            system.short_name
        );
        count += 1;
    }
    context.visit_nodes(&mut |node| {
        if node.has_user && INFRA_ROLES.contains(&node.role) {
            let hops = node.hops_away.map_or(-1, i32::from);
            let _ = writeln!(
                out.report(),
                "!{:08x}:{}:{}:H{hops}",
                node.num,
                node.short_name,
                node.role
            );
            count += 1;
        }
    });
    if count == 0 {
        let _ = writeln!(out.report(), "No infrastructure nodes found in NodeDB.");
    }
    write!(out, "OM: Paging infrastructure ({count} nodes)...")?;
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
    fn fav_and_ignore_find_nodes_like_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(FAV, "/nexus-local FAV uxie", &mut context).reply(),
            "OM: Updated node !0a1b2c67 (Uxie)"
        );
        assert_eq!(
            run(FAV, "/nexus-local FAV !2c3d4ef0", &mut context).reply(),
            "OM: Updated node !2c3d4ef0 (Vulp)"
        );
        assert_eq!(
            run(FAV, "/nexus-local UNFAV 0a1b2c67", &mut context).reply(),
            "OM: Updated node !0a1b2c67 (Uxie)"
        );
        assert_eq!(context.favorites, [0x2c3d_4ef0]);
        assert_eq!(
            run(FAV, "/nexus-local FAV nobody", &mut context).reply(),
            "OM: Node 'nobody' not found"
        );
        assert_eq!(
            run(FAV, "/nexus-local FAV !12345678", &mut context).reply(),
            "OM: Node '!12345678' not found"
        );
        assert_eq!(
            run(IGNORE, "/nexus-local FIGNORE !12345678", &mut context).reply(),
            "OM: Forced node !12345678 (UNK)"
        );
        assert_eq!(
            run(IGNORE, "/nexus-local FIGNORE nobody", &mut context).reply(),
            "OM: Node 'nobody' not found (and could not create)"
        );
        assert_eq!(
            run(FAV, "/nexus-local FAV", &mut context).reply(),
            "OM: Unknown command 'FAV'"
        );
        let favs = run(FAVS, "/nexus-local FAVS", &mut context);
        assert_eq!(favs.reply(), "OM: Paging favorites to mesh...");
        assert_eq!(favs.report_text(), "OM Favorites:\n!2c3d4ef0:Vulp ");
    }

    #[test]
    fn aliases_come_before_short_names() {
        let mut context = TestContext::default();
        let mut aliases = [0u8; 144];
        aliases[..4].copy_from_slice(&0x2c3d_4ef0u32.to_le_bytes());
        aliases[4..8].copy_from_slice(b"uxie");
        context.vault.set_bytes(fields::ALIASES, &aliases);
        assert_eq!(find_node(&mut context, "UXIE more words"), 0x2c3d_4ef0);
        assert_eq!(find_node(&mut context, "x43"), 0);
        assert_eq!(find_node(&mut context, "0x43"), 0x43);
        assert_eq!(
            run(DELNODE, "/nexus-local DELNODE vulp", &mut context).reply(),
            "OM: Node !2c3d4ef0 removed from DB"
        );
        assert_eq!(
            run(DELNODE, "/nexus-local DELNODE zz", &mut context).reply(),
            "OM: DELNODE Error - Node 'zz' not found"
        );
    }

    #[test]
    fn infra_lists_routers_and_repeaters() {
        let mut context = TestContext::default();
        let invocation = parse("/nexus-local INFRA").unwrap();
        let mut response = Response::new();
        (INFRA.run)(&invocation, &mut context, &mut response).unwrap();
        assert_eq!(response.reply(), "OM: Paging infrastructure (0 nodes)...");
        assert_eq!(
            response.report_text(),
            "OM OM Infrastructure:\nNo infrastructure nodes found in NodeDB.\n"
        );
        context.system.role_id = 2; // ROUTER
        let mut response = Response::new();
        (INFRA.run)(&invocation, &mut context, &mut response).unwrap();
        assert_eq!(response.reply(), "OM: Paging infrastructure (1 nodes)...");
        assert!(response.report_text().ends_with(":ROUTER:H-1\n"));
    }
}
