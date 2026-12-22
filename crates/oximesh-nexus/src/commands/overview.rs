// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Read-only overviews with the C++ texts: `CONFIG`, `SETTINGS`/`ST`,
//! `MODULES`/`MOD`, `PSRAM`, `METRICS`, `ADMINS` and `NODES28`/`N28`.

use core::fmt::Write as _;

use heapless::String;
use oximesh_store::nexus_vault::fields;

use crate::commands::format::role_name;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};

command!(
    CONFIG,
    ["CONFIG"],
    System,
    "CONFIG",
    "Role, broadcast intervals and position settings",
    config
);
command!(
    SETTINGS,
    ["SETTINGS", "ST"],
    System,
    "SETTINGS",
    "Nexus switches at a glance",
    settings
);
command!(
    MODULES,
    ["MODULES", "MOD"],
    System,
    "MODULES",
    "Meshtastic modules this build runs",
    modules
);
command!(PSRAM, ["PSRAM"], System, "PSRAM", "PSRAM use", psram);
command!(
    METRICS,
    ["METRICS"],
    Telemetry,
    "METRICS <!node>",
    "A node's battery and channel use",
    metrics
);
command!(
    ADMINS,
    ["ADMINS"],
    Nodes,
    "ADMINS",
    "Nodes whose key is an admin key",
    admins
);
command!(
    NODES28,
    ["NODES28", "N28"],
    Nodes,
    "NODES28",
    "Nodes that are 2.8 by key (P) or by signature (V)",
    nodes28
);

fn unknown(invocation: &Invocation<'_>, out: &mut Response) -> Result<(), CommandError> {
    write!(out, "OM: Unknown command '{}'", invocation.line)?;
    Err(CommandError::UnknownCommand)
}

/// `strcasecmp` commands: anything after the name is an unknown command.
fn exact(invocation: &Invocation<'_>, out: &mut Response) -> Result<bool, CommandError> {
    if invocation.args.trim_start_matches(' ').is_empty() {
        Ok(true)
    } else {
        unknown(invocation, out).map(|_| false)
    }
}

/// C++ `getConfiguredOrDefaultMs(..) / 1000`: 0 takes the default, and the
/// milliseconds saturate at `INT32_MAX`.
fn configured_secs(secs: u32, default: u32) -> u32 {
    let secs = if secs > 0 { secs } else { default };
    if secs > i32::MAX as u32 / 1000 {
        i32::MAX as u32 / 1000
    } else {
        secs
    }
}

fn config(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !exact(invocation, out)? {
        return Ok(());
    }
    let view = context.config_view();
    let mut hop_mask = 0;
    context.with_vault(&mut |vault| hop_mask = u8::from(vault.u8(fields::HOP_MASK_ACTIVE) != 0));
    // IF_ROUTER: ROUTER and ROUTER_LATE default to 12 h, the rest to 1 h.
    let interval = if matches!(view.role, 2 | 11) {
        43_200
    } else {
        3_600
    };
    let mut location = String::<64>::new();
    match view.position {
        Some((lat, lon)) => {
            let _ = write!(
                location,
                "{:.5},{:.5}",
                crate::fixed::Fixed(f64::from(lat) * 1e-7),
                crate::fixed::Fixed(f64::from(lon) * 1e-7)
            );
        }
        None => {
            let _ = location.push_str("None");
        }
    }
    write!(
        out,
        "OM CONFIG:\nRole: {}\nNI:{}s\nTEL: D:{}s E:{}s P:{}s\nPOS:{}s({}) Smart:{}\nGPS:{} Fixed:{} HM:{hop_mask} RM:0\nLoc: {location}",
        role_name(view.role),
        configured_secs(view.node_info_secs, 3 * 60 * 60),
        configured_secs(view.device_telemetry_secs, interval),
        configured_secs(view.environment_secs, interval),
        configured_secs(view.power_secs, interval),
        configured_secs(view.position_secs, interval),
        view.position_flags as i32,
        u8::from(view.smart_position),
        u8::from(view.gps_enabled),
        u8::from(view.fixed_position),
    )?;
    Ok(())
}

fn settings(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !exact(invocation, out)? {
        return Ok(());
    }
    let role = context.system().role_id;
    let mut values = (
        crate::hop_masks::HopMask::default(),
        0u8,
        0u8,
        0u8,
        0u64,
        0u16,
        0u32,
        0u16,
    );
    context.with_vault(&mut |vault| {
        let keys = vault.bytes(fields::SECONDARY_KEYS);
        let key_count = keys
            .chunks(32)
            .filter(|key| key.iter().any(|&byte| byte != 0))
            .count() as u32;
        values = (
            crate::hop_masks::global(vault),
            u8::from(vault.u8(fields::CLIENT_ALWAYS) != 0),
            u8::from(vault.u8(fields::BASE_TEXTS) != 0),
            u8::from(vault.u8(fields::DM_FORWARD) != 0),
            vault.u64(fields::DROP_MASK),
            vault.u16(fields::PING_MASK),
            key_count,
            vault.u16(fields::BROADCAST_DELAY_MAX_S),
        );
    });
    let (mask, client_always, base_texts, dm_forward, drops, ping, keys, delay) = values;
    let mut hops = String::<16>::new();
    if mask.active {
        let _ = write!(hops, "{}/{}", mask.start, mask.limit);
    } else {
        let _ = hops.push_str("OFF");
    }
    // Public ping (bit 0) and the eight ping channels (bits 1..8).
    let pping = ping & 0x1FF;
    write!(
        out,
        "OM SETTINGS:\nRole:{} Hops:{hops}\nCA:{client_always} BT:{base_texts} DMF:{dm_forward}\nDrops:0x{drops:016X}\nPPing:0x{pping:03X} SK:{keys}/4 BD:{delay}s",
        role_name(role)
    )?;
    Ok(())
}

fn modules(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !exact(invocation, out)? {
        return Ok(());
    }
    let modules = context.loaded_modules();
    if modules.is_empty() {
        write!(out, "OM MODULES: none loaded")?;
        return Ok(());
    }
    out.start_report("Loaded Modules");
    for (index, name) in modules.iter().enumerate() {
        let _ = writeln!(
            out.report(),
            "[{:02}/{:02}] {name}",
            index + 1,
            modules.len()
        );
    }
    write!(out, "OM: Paging {} loaded modules...", modules.len())?;
    Ok(())
}

fn psram(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !exact(invocation, out)? {
        return Ok(());
    }
    match context.psram() {
        None | Some((0, _)) => write!(out, "OM: No PSRAM detected")?,
        Some((total, free)) => {
            let used = total.saturating_sub(free);
            write!(
                out,
                "OM PSRAM: {}/{} KB ({:.1}% used, {} KB free)",
                used / 1024,
                total / 1024,
                crate::fixed::Fixed(used as f32 / total as f32 * 100.0),
                free / 1024
            )?;
        }
    }
    Ok(())
}

/// C `strtoul(text, NULL, 16)`, truncated to 32 bits.
fn strtoul_hex(text: &str) -> u32 {
    let text = text.trim_start_matches([' ', '\t']);
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_hexdigit()))
        .unwrap_or(text);
    let mut value: u64 = 0;
    for digit in text.chars().map_while(|c| c.to_digit(16)) {
        value = value.saturating_mul(16).saturating_add(u64::from(digit));
    }
    // strtoul saturates at ULONG_MAX (32-bit on the MCUs).
    value.min(u64::from(u32::MAX)) as u32
}

fn metrics(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args;
    if args.trim_start_matches(' ').is_empty() {
        return unknown(invocation, out);
    }
    let num = strtoul_hex(args.strip_prefix('!').unwrap_or(args));
    match context.node_device_metrics(num) {
        None => write!(out, "OM: Node {num:08x} not found")?,
        Some(None) => write!(out, "OM: No metrics for {num:08x}")?,
        Some(Some((voltage, channel_utilization))) => write!(
            out,
            "OM METRICS {num:08x}:\nBat:{voltage:.2}V ChU:{channel_utilization:.1}% ",
            voltage = crate::fixed::Fixed(voltage),
            channel_utilization = crate::fixed::Fixed(channel_utilization)
        )?,
    }
    Ok(())
}

/// `%.4s`: the first four bytes of a short name.
fn first4(name: &str) -> &str {
    &name[..floor_char_boundary(name, 4)]
}

fn admins(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !exact(invocation, out)? {
        return Ok(());
    }
    out.start_report("Admins");
    // Our own node is NodeDB index 0 in C++.
    let system = context.system();
    if context
        .own_public_key()
        .is_some_and(|key| context.is_admin_key(&key))
    {
        let _ = write!(
            out.report(),
            "!{:08x}:{} ",
            system.node_num,
            first4(&system.short_name)
        );
    }
    let context: &dyn NexusContext = context;
    context.visit_nodes(&mut |node| {
        if node.has_user
            && node
                .public_key
                .is_some_and(|key| context.is_admin_key(&key))
        {
            let _ = write!(
                out.report(),
                "!{:08x}:{} ",
                node.num,
                first4(&node.short_name)
            );
        }
    });
    write!(out, "OM: Paging admins to mesh...")?;
    Ok(())
}

/// `%-5s` pads by bytes, as C does.
fn pad5(name: &str) -> String<16> {
    let mut text = String::new();
    let _ = text.push_str(name);
    while text.len() < 5 {
        let _ = text.push(' ');
    }
    text
}

fn nodes28(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !exact(invocation, out)? {
        return Ok(());
    }
    let total = context.node_counts().total;
    if total == 0 {
        write!(out, "OM NODES28: empty nodeDB")?;
        return Ok(());
    }
    out.start_report("NODES28");
    let mut matched = 0;
    // As C++, lines are appended without a newline.
    let system = context.system();
    if let Some(key) = context.own_public_key() {
        let probable = oximesh_crypto::node_num_from_public_key(&key) == system.node_num;
        if probable {
            let short = if system.short_name.is_empty() {
                "--"
            } else {
                &system.short_name
            };
            let _ = write!(
                out.report(),
                "!{:08x}  {} P- (self)",
                system.node_num,
                pad5(short)
            );
            matched += 1;
        }
    }
    context.visit_nodes(&mut |node| {
        let probable = node
            .public_key
            .is_some_and(|key| oximesh_crypto::node_num_from_public_key(&key) == node.num);
        if !probable && !node.xeddsa_signed {
            return;
        }
        matched += 1;
        let short = if node.short_name.is_empty() {
            "--"
        } else {
            &node.short_name
        };
        let _ = write!(
            out.report(),
            "!{:08x}  {} {}{}",
            node.num,
            pad5(short),
            if probable { "P" } else { "-" },
            if node.xeddsa_signed { "V" } else { "-" }
        );
    });
    if matched == 0 {
        let _ = write!(out.report(), "(no nodes matched P or V)");
    }
    write!(
        out,
        "OM NODES28: {matched}/{total} matched (P=structural2.8, V=XEdDSA-signed)"
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::CommandSpec;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> (StdString, StdString) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (spec.run)(&invocation, context, &mut response);
        (response.reply().into(), response.report_text().into())
    }

    #[test]
    fn config_defaults_and_clamp() {
        assert_eq!(configured_secs(0, 3600), 3600);
        assert_eq!(configured_secs(u32::MAX, 3600), 2_147_483);
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &CONFIG, "/nexus-local CONFIG").0,
            "OM CONFIG:\nRole: CLIENT\nNI:10800s\nTEL: D:3600s E:3600s P:3600s\nPOS:3600s(0) Smart:0\nGPS:0 Fixed:0 HM:0 RM:0\nLoc: None"
        );
    }

    #[test]
    fn settings_from_the_vault() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &SETTINGS, "/nexus-local ST").0,
            "OM SETTINGS:\nRole:CLIENT Hops:OFF\nCA:0 BT:0 DMF:0\nDrops:0x0000000000000000\nPPing:0x002 SK:0/4 BD:5s"
        );
    }

    #[test]
    fn small_ones() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &PSRAM, "/nexus-local PSRAM").0,
            "OM: No PSRAM detected"
        );
        assert_eq!(
            run(&mut context, &MODULES, "/nexus-local MOD").0,
            "OM MODULES: none loaded"
        );
        assert_eq!(
            run(&mut context, &METRICS, "/nexus-local METRICS !0a1b2c67").0,
            "OM: Node 0a1b2c67 not found"
        );
        assert_eq!(
            run(&mut context, &METRICS, "/nexus-local METRICS").0,
            "OM: Unknown command 'METRICS'"
        );
        let (reply, report) = run(&mut context, &ADMINS, "/nexus-local ADMINS");
        assert_eq!(reply, "OM: Paging admins to mesh...");
        assert_eq!(report, "OM Admins:\n");
        let (reply, report) = run(&mut context, &NODES28, "/nexus-local N28");
        assert!(reply.starts_with("OM NODES28: 0/"));
        assert!(reply.ends_with(" matched (P=structural2.8, V=XEdDSA-signed)"));
        assert_eq!(report, "OM NODES28:\n(no nodes matched P or V)");
    }
}
