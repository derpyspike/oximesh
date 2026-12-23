// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Node database commands.

use core::fmt::Write as _;

use heapless::String;

use crate::args::{parse_node_id, Args};
use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::snr_db;
use crate::context::{NexusContext, NodeDetail, NodeSummary, MAX_NODE_VIEW};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};

/// `NODES [search]`.
pub const NODES: CommandSpec = CommandSpec {
    names: &["NODES"],
    usage: help_text!("NODES [search]"),
    summary: help_text!("List known peer nodes"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: nodes,
};

/// `FNODE <search|!id>`: C++'s full record per matching node.
pub const FNODE: CommandSpec = CommandSpec {
    names: &["FNODE"],
    usage: help_text!("FNODE <search|!id>"),
    summary: help_text!("Full record of matching nodes"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: fnode,
};

/// `NODEDB` / `DB`.
pub const NODEDB: CommandSpec = CommandSpec {
    names: &["NODEDB", "DB"],
    usage: help_text!("NODEDB <!id|short>"),
    summary: help_text!("Show one node database record"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: nodedb,
};

/// `DBINFO`.
pub const DBINFO: CommandSpec = CommandSpec {
    names: &["DBINFO"],
    usage: help_text!("DBINFO"),
    summary: help_text!("Node database health and counts"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: dbinfo,
};

/// `NEIGHBORS` / `DIRECT`.
pub const NEIGHBORS: CommandSpec = CommandSpec {
    names: &["NEIGHBORS", "DIRECT"],
    usage: help_text!("NEIGHBORS"),
    summary: help_text!("List nodes heard directly, zero hops away"),
    category: Category::Nodes,
    scope: Scope::Any,
    run: neighbors,
};

fn nodes(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let search = invocation.args.trim();
    let mut matched = 0;
    let mut known = 0;
    let mut result = Ok(());

    writeln!(out, "OM NODES:")?;
    // One node at a time: a list of them took 4 KB of stack.
    context.visit_nodes(&mut |node| {
        if known == MAX_NODE_VIEW || result.is_err() {
            return;
        }
        known += 1;
        if matches_search(node, search) {
            matched += 1;
            result = write_node(out, node);
        }
    });
    result?;
    writeln!(out, "{matched} matched / {known} known")?;
    Ok(())
}

fn write_node(out: &mut Response, node: &NodeSummary) -> core::fmt::Result {
    write!(out, "!{:08x} {:<8} h", node.num, node.short_name)?;
    match node.hops_away {
        Some(hops) => write!(out, "{hops}")?,
        None => write!(out, "-")?,
    }
    write!(
        out,
        " snr{:.2} last",
        crate::fixed::Fixed(snr_db(node.snr_q4))
    )?;
    match node.last_heard_epoch {
        Some(epoch) => write!(out, "{epoch}")?,
        None => write!(out, "--")?,
    }
    writeln!(out)
}

fn fnode(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let search = invocation.args.trim();
    if search.is_empty() {
        writeln!(out, "OM: Use FNODE <search/!id>")?;
        return Ok(());
    }
    // Matches first, then one record at a time outside the NodeDB lock.
    let mut matched = heapless::Vec::<u32, MAX_NODE_VIEW>::new();
    context.visit_nodes(&mut |node| {
        if node.has_user && fnode_matches(node, search) {
            let _ = matched.push(node.num);
        }
    });
    // As C++: a short reply, the records paged as "Node Detail".
    out.line("OM: Detail results paged...")?;
    out.start_report("Node Detail");
    let now = context.epoch_now();
    for num in matched {
        if let Some(detail) = context.node_detail(num) {
            write_detail(out.report(), &detail, now)?;
        }
    }
    Ok(())
}

/// C++ `NODES`/`FNODE` search: `!id` exactly, more than four characters in
/// the long name, otherwise in the short or long name (ASCII case ignored).
fn fnode_matches(node: &NodeSummary, search: &str) -> bool {
    if let Some(id) = search.strip_prefix('!') {
        return u32::from_str_radix(id, 16).is_ok_and(|id| id == node.num);
    }
    if search.len() > 4 {
        return contains_ignore_ascii_case(node.long_name.as_str(), search);
    }
    contains_ignore_ascii_case(node.short_name.as_str(), search)
        || contains_ignore_ascii_case(node.long_name.as_str(), search)
}

/// 1e-7 degrees as C++ `%.4f` of the value / 1e7, with integer arithmetic
/// (formatting an `f64` would link several KiB of float code on the nRF).
fn write_degrees(out: &mut impl core::fmt::Write, value: i32) -> core::fmt::Result {
    // Round half away from zero to 1e-4 degrees, as printf does here.
    let ten_thousandths = (i64::from(value).abs() + 500) / 1000;
    let sign = if value < 0 && ten_thousandths != 0 {
        "-"
    } else {
        ""
    };
    write!(
        out,
        "{sign}{}.{:04}",
        ten_thousandths / 10_000,
        ten_thousandths % 10_000
    )
}

/// One C++ `FNODE` block.
fn write_detail(
    out: &mut impl core::fmt::Write,
    detail: &NodeDetail,
    now: Option<u32>,
) -> Result<(), CommandError> {
    let node = &detail.summary;
    write!(out, "!{:08x} ({})\nNames: ", node.num, node.role)?;
    let long = node.long_name.as_str();
    writeln!(
        out,
        "{} / {}",
        &long[..floor_char_boundary(long, 32)],
        node.short_name
    )?;
    write!(
        out,
        "HW:{} Lic:{} ",
        detail.hw_model,
        u8::from(detail.licensed)
    )?;
    match node.public_key {
        Some(key) => writeln!(
            out,
            "Key:{:02x}{:02x}..{:02x}{:02x}({})",
            key[0],
            key[1],
            key[30],
            key[31],
            if detail.key_verified { "KV" } else { "K+" }
        )?,
        None => writeln!(out, "Key:NONE")?,
    }
    if let Some((lat, lon, alt)) = detail.position {
        write!(out, "Pos: ")?;
        write_degrees(out, lat)?;
        write!(out, ",")?;
        write_degrees(out, lon)?;
        writeln!(out, " Alt:{alt}m")?;
    }
    let hops = node.hops_away.map_or(-1, i16::from);
    writeln!(
        out,
        "SNR:{:.1} Hops:{} via *{:02x}",
        crate::fixed::Fixed(snr_db(node.snr_q4)),
        hops,
        detail.next_hop
    )?;
    if let Some((volts, battery, uptime)) = detail.metrics {
        writeln!(
            out,
            "Met: {volts:.2}V({battery}%) Up:{uptime}s",
            volts = crate::fixed::Fixed(volts)
        )?;
    }
    let heard = node.last_heard_epoch.unwrap_or(0);
    let ago = now.filter(|&now| now > heard).map_or(0, |now| now - heard);
    writeln!(
        out,
        "Heard: {ago}s ago ({})\n---",
        if node.via_mqtt { "MQTT" } else { "LoRa" }
    )?;
    Ok(())
}

fn nodedb(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut args = Args::new(invocation.args);
    let target = args.next_token().ok_or(CommandError::MissingArgument)?;
    let Some(node) = find_node(context, target) else {
        writeln!(out, "OM: node '{target}' not found")?;
        return Ok(());
    };

    writeln!(out, "OM NODEDB !{:08x}:", node.num)?;
    if !node.long_name.is_empty() {
        writeln!(out, "Name: {} [{}]", node.long_name, node.short_name)?;
    } else {
        writeln!(out, "Name: [{}]", node.short_name)?;
    }
    writeln!(out, "Role: {}", node.role)?;
    write!(
        out,
        "SNR: {:.2} Hop: ",
        crate::fixed::Fixed(snr_db(node.snr_q4))
    )?;
    match node.hops_away {
        Some(hops) => write!(out, "{hops}")?,
        None => write!(out, "-")?,
    }
    writeln!(out, " Ch: {}", node.channel)?;
    match node.last_heard_epoch {
        Some(epoch) => writeln!(out, "Seen: {epoch}")?,
        None => writeln!(out, "Seen: --")?,
    }
    writeln!(out, "MQTT: {}", if node.via_mqtt { "yes" } else { "no" })?;
    Ok(())
}

fn dbinfo(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let counts = context.node_counts();
    let percent = (counts.total * 100)
        .checked_div(counts.capacity)
        .unwrap_or(0);
    writeln!(out, "OM DBINFO:")?;
    writeln!(
        out,
        "Nodes: {}/{} ({percent}%)",
        counts.total, counts.capacity
    )?;
    writeln!(out, "Online: {}", counts.online)?;
    writeln!(out, "Direct: {}", counts.direct)?;
    writeln!(out, "Favs: {}", counts.favorites)?;
    Ok(())
}

fn neighbors(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    out.line("OM: Paging neighbors to mesh...")?;
    out.start_report("Neighbors (0-hop)");
    let report = out.report();
    context.visit_nodes(&mut |node| {
        if node.hops_away == Some(0) {
            // C++ `!%08x:%.4s(%.0f) `: at most 4 bytes of the short name.
            let name = &node.short_name[..floor_char_boundary(&node.short_name, 4)];
            let _ = write!(
                report,
                "!{:08x}:{name}({:.0}) ",
                node.num,
                crate::fixed::Fixed(snr_db(node.snr_q4))
            );
        }
    });
    Ok(())
}

fn find_node(context: &dyn NexusContext, target: &str) -> Option<NodeSummary> {
    let wanted_id = parse_node_id(target).ok();
    let mut found = None;
    context.visit_nodes(&mut |node| {
        if found.is_none()
            && (wanted_id == Some(node.num)
                || node.short_name.as_str().eq_ignore_ascii_case(target)
                || node.long_name.as_str().eq_ignore_ascii_case(target))
        {
            found = Some(node.clone());
        }
    });
    found
}

fn matches_search(node: &NodeSummary, search: &str) -> bool {
    if search.is_empty() {
        return true;
    }
    let mut id = String::<12>::new();
    let _ = write!(id, "{:08x}", node.num);
    contains_ignore_ascii_case(id.as_str(), search)
        || contains_ignore_ascii_case(node.short_name.as_str(), search)
        || contains_ignore_ascii_case(node.long_name.as_str(), search)
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::{DBINFO, FNODE, NEIGHBORS, NODEDB, NODES};
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(
        spec: crate::command::CommandSpec,
        line: &str,
        context: &mut TestContext,
    ) -> heapless::String<1024> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        (spec.run)(&invocation, context, &mut response).unwrap();
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn nodes_lists_and_filters() {
        let mut context = TestContext::default();
        let text = run(NODES, "/nexus-local NODES", &mut context);
        assert!(text.contains("!0a1b2c67 Uxie"));
        assert!(text.contains("!2c3d4ef0 Vulp"));
        assert!(text.contains("2 matched / 2 known"));

        let text = run(NODES, "/nexus-local NODES uxie", &mut context);
        assert!(text.contains("!0a1b2c67"));
        assert!(!text.contains("!2c3d4ef0"));
    }

    #[test]
    fn fnode_pages_the_cpp_detail_block() {
        let mut context = TestContext::default();
        assert_eq!(
            run(FNODE, "/nexus-local FNODE", &mut context),
            "OM: Use FNODE <search/!id>\n"
        );

        let invocation = parse("/nexus-local FNODE uxie").unwrap();
        let mut response = Response::new();
        (FNODE.run)(&invocation, &mut context, &mut response).unwrap();
        assert_eq!(response.reply(), "OM: Detail results paged...\n");
        // C++ `FNODE` layout, values from the test context.
        assert_eq!(
            response.report_text(),
            "OM Node Detail:\n\
             !0a1b2c67 (CLIENT)\nNames: Uxie Heltec V4 / Uxie\n\
             HW:43 Lic:0 Key:0102..1f20(KV)\n\
             Pos: 41.3851,2.1734 Alt:12m\n\
             SNR:9.0 Hops:0 via *2d\n\
             Met: 4.10V(87%) Up:3600s\n\
             Heard: 100s ago (LoRa)\n---\n"
        );

        // `!id` matches exactly; a node without a detail record pages nothing.
        let invocation = parse("/nexus-local FNODE !2c3d4ef0").unwrap();
        let mut response = Response::new();
        (FNODE.run)(&invocation, &mut context, &mut response).unwrap();
        assert_eq!(response.report_text(), "OM Node Detail:\n");
    }

    #[test]
    fn nodedb_finds_by_id_and_name() {
        let mut context = TestContext::default();
        let text = run(NODEDB, "/nexus-local NODEDB !0a1b2c67", &mut context);
        assert!(text.contains("OM NODEDB !0a1b2c67:"));
        assert!(text.contains("Name: Uxie Heltec V4 [Uxie]"));

        let text = run(NODEDB, "/nexus-local DB Vulp", &mut context);
        assert!(text.contains("!2c3d4ef0"));
    }

    #[test]
    fn dbinfo_and_neighbors_summarize_the_table() {
        let mut context = TestContext::default();
        let text = run(DBINFO, "/nexus-local DBINFO", &mut context);
        // Values from the test context, layout of C++ `DBINFO`.
        assert_eq!(
            text,
            "OM DBINFO:\nNodes: 100/100 (100%)\nOnline: 5\nDirect: 17\nFavs: 15\n"
        );

        let invocation = parse("/nexus-local NEIGHBORS").unwrap();
        let mut response = Response::new();
        (NEIGHBORS.run)(&invocation, &mut context, &mut response).unwrap();
        assert_eq!(response.reply(), "OM: Paging neighbors to mesh...\n");
        // Only the 0-hop node, in the C++ `!id:name(snr) ` form.
        assert_eq!(
            response.report_text(),
            "OM Neighbors (0-hop):\n!0a1b2c67:Uxie(9) "
        );
    }
}
