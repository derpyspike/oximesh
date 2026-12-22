// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The `updateStats` views with the C++ texts: `PACKETSTATS`/`PS`,
//! `SORTEDPACKETSTATS`/`SPS`, `CHANNELSTATS`/`CHS`,
//! `SORTEDCHANNELSTATS`/`SCHS`, `TRANSSTATS`/`TS`, `MQTTSTATS`/`MQS`,
//! `CRSTATS`/`CRS`, `VERIFYSTATS`/`VS` and `CLRSTATS`/`CS`.
//!
//! Each view copies the few numbers it needs out of
//! [`crate::traffic::TrafficStats`] (4.8 KiB, never copied whole).
// A command left out of the image leaves its helpers unused.
#![cfg_attr(
    any(feature = "no-cmd-chs", feature = "no-cmd-packetstats"),
    allow(dead_code, unused_imports)
)]

use core::fmt::{self, Write as _};

use heapless::String;

use crate::commands::channels::MAX_CHANNELS;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::traffic::TrafficStats;

#[cfg(not(feature = "no-cmd-packetstats"))]
command!(
    PACKETSTATS,
    ["PACKETSTATS", "PS"],
    Stats,
    "PACKETSTATS",
    "Received packets and bytes per port",
    packet_stats
);
#[cfg(not(feature = "no-cmd-packetstats"))]
command!(
    SPS,
    ["SORTEDPACKETSTATS", "SPS"],
    Stats,
    "SPS [<top N>]",
    "Ports sorted by packets, with rates since CLRSTATS",
    sorted_packet_stats
);
#[cfg(not(feature = "no-cmd-chs"))]
command!(
    CHANNELSTATS,
    ["CHANNELSTATS", "CHS"],
    Stats,
    "CHANNELSTATS",
    "Received packets and bytes per channel",
    channel_stats
);
#[cfg(not(feature = "no-cmd-chs"))]
command!(
    SCHS,
    ["SORTEDCHANNELSTATS", "SCHS"],
    Stats,
    "SCHS [<top N>]",
    "Channels sorted by packets, with rates since CLRSTATS",
    sorted_channel_stats
);
command!(
    TRANSSTATS,
    ["TRANSSTATS", "TS"],
    Stats,
    "TRANSSTATS",
    "Received packets per transport",
    transport_stats
);
command!(
    MQTTSTATS,
    ["MQTTSTATS", "MQS"],
    Stats,
    "MQTTSTATS",
    "OK-to-MQTT and via-MQTT counts",
    mqtt_stats
);
command!(
    CRSTATS,
    ["CRSTATS", "CRS"],
    Stats,
    "CRSTATS",
    "Received packets per LoRa coding rate",
    cr_stats
);
command!(
    VERIFYSTATS,
    ["VERIFYSTATS", "VS"],
    Stats,
    "VERIFYSTATS",
    "Signature verification buckets",
    verify_stats
);
command!(
    CLRSTATS,
    ["CLRSTATS", "CS"],
    Stats,
    "CLRSTATS",
    "Clear the traffic and firewall counters",
    clear_stats
);

/// C++ `PORT` names, by `nexus_port_stats` slot.
const PORT_NAMES: [&str; 32] = [
    "TEXT", "POS", "INFO", "TELE", "NEIG", "ADM", "TRCE", "S&F", "RPLY", "REHW", "ATAK", "WAYP",
    "TUNN", "DETC", "PAX", "UNK", "AUDI", "RNGE", "RNST", "SERL", "ALRT", "KEYV", "SF++", "NSTA",
    "TAK2", "MAPR", "PSTR", "LWAB", "CAYN", "U29", "U30", "U31",
];

/// C++ `TRANSSTATS` names.
const TRANSPORT_NAMES: [&str; 8] = ["INTL", "LORA", "ALT1", "ALT2", "ALT3", "MQTT", "UDP", "API"];

/// C++ `BytesFmt::b`.
fn write_bytes(out: &mut impl fmt::Write, bytes: u32) -> fmt::Result {
    if bytes < 1024 {
        write!(out, "{bytes}B")
    } else if bytes < 1024 * 1024 {
        write!(out, "{:.1}KB", crate::fixed::Fixed(bytes as f32 / 1024.0))
    } else {
        write!(
            out,
            "{:.2}MB",
            crate::fixed::Fixed(bytes as f32 / 1_048_576.0)
        )
    }
}

fn bytes_text(bytes: u32) -> String<16> {
    let mut text = String::new();
    let _ = write_bytes(&mut text, bytes);
    text
}

fn percent(part: u32, total: u32) -> f32 {
    if total > 0 {
        part as f32 * 100.0 / total as f32
    } else {
        0.0
    }
}

fn wrapping_sum(values: &[u32]) -> u32 {
    values
        .iter()
        .fold(0u32, |sum, value| sum.wrapping_add(*value))
}

/// The optional top-N of `SPS`/`SCHS`: none is all, `atoi <= 0` is none.
fn top_n(args: &str) -> u32 {
    let args = args.trim_start_matches(' ');
    if args.is_empty() {
        return u32::MAX;
    }
    u32::try_from(crate::args::atoi(args)).unwrap_or(0)
}

/// The next index in C++'s insertion-sort order (packets descending, index
/// ascending) after `after`.
fn next_by_packets(packets: &[u32], after: Option<(u32, usize)>) -> Option<(u32, usize)> {
    let before = |a: (u32, usize), b: (u32, usize)| a.0 > b.0 || (a.0 == b.0 && a.1 < b.1);
    let mut best: Option<(u32, usize)> = None;
    for (index, &count) in packets.iter().enumerate() {
        let key = (count, index);
        if count == 0 || after.is_some_and(|after| !before(after, key)) {
            continue;
        }
        if best.is_none_or(|best| before(key, best)) {
            best = Some(key);
        }
    }
    best
}

/// The `[DEV.. ]`, `[MAN.. ]` and `[BCAST.. ]` details of the TELE, POS
/// and INFO port lines.
fn port_detail(out: &mut impl fmt::Write, stats: &TrafficStats, slot: usize) -> fmt::Result {
    match slot {
        3 => write!(
            out,
            " [DEV:{} PWR:{} ENV:{} OTH:{}]",
            stats.telemetry[0], stats.telemetry[1], stats.telemetry[2], stats.telemetry[3]
        ),
        1 => write!(
            out,
            " [MAN:{} GPS:{} OTH:{}]",
            stats.positions[0], stats.positions[1], stats.positions[2]
        ),
        2 => write!(
            out,
            " [BCAST:{} REQ:{} B_REQ:{}]",
            stats.nodeinfo[0], stats.nodeinfo[1], stats.nodeinfo[2]
        ),
        _ => Ok(()),
    }
}

fn packet_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    out.start_report("Packet Stats");
    context.with_traffic(&mut |stats| {
        let total = wrapping_sum(&stats.ports);
        let total_bytes = wrapping_sum(&stats.port_bytes);
        let report = out.report();
        let _ = writeln!(report, "Total: {total} pkts ({})", bytes_text(total_bytes));
        for (slot, &count) in stats.ports.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let bytes = stats.port_bytes[slot];
            let _ = write!(
                report,
                "{}: {count} pkts ({:.1}%) {} ({:.1}%)",
                PORT_NAMES[slot],
                crate::fixed::Fixed(percent(count, total)),
                bytes_text(bytes),
                crate::fixed::Fixed(percent(bytes, total_bytes))
            );
            let _ = port_detail(report, stats, slot);
            let _ = writeln!(report);
        }
    });
    write!(out, "OM: Paging packet stats...")?;
    Ok(())
}

/// The "Total/Rates" head of `SPS` and `SCHS`.
fn rates_head(
    out: &mut impl fmt::Write,
    packets: &[u32],
    bytes: &[u32],
    window_s: Option<f32>,
) -> fmt::Result {
    let (total, total_bytes) = (wrapping_sum(packets), wrapping_sum(bytes));
    writeln!(out, "Total: {total} pkts ({})", bytes_text(total_bytes))?;
    match window_s {
        Some(dt) => {
            let pph = if dt > 0.0 {
                total as f32 * 3600.0 / dt
            } else {
                0.0
            };
            let bph = if dt > 0.0 {
                total_bytes as f32 * 8.0 * 3600.0 / dt
            } else {
                0.0
            };
            writeln!(
                out,
                "Rates: {pph:.1} pph, {bph:.0} bph ({dt:.1}s window)",
                pph = crate::fixed::Fixed(pph),
                bph = crate::fixed::Fixed(bph),
                dt = crate::fixed::Fixed(dt)
            )
        }
        None => writeln!(out, "Rates: n/a (run CS to start a window)"),
    }
}

/// ` | <pph> pph, <bph> bph`, -1 for both without a window.
fn rate_tail(
    out: &mut impl fmt::Write,
    packets: u32,
    bytes: u32,
    window_s: Option<f32>,
) -> fmt::Result {
    let (pph, bph) = match window_s {
        Some(dt) => (
            packets as f32 * 3600.0 / dt,
            bytes as f32 * 8.0 * 3600.0 / dt,
        ),
        None => (-1.0, -1.0),
    };
    write!(
        out,
        " | {pph:.1} pph, {bph:.0} bph",
        pph = crate::fixed::Fixed(pph),
        bph = crate::fixed::Fixed(bph)
    )
}

fn sorted_packet_stats(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let limit = top_n(invocation.args);
    let now = context.now_ms();
    out.start_report("Sorted Packet Stats");
    let (mut shown, mut active) = (0u32, 0u32);
    context.with_traffic(&mut |stats| {
        let window = stats.window_s(now);
        let total = wrapping_sum(&stats.ports);
        let total_bytes = wrapping_sum(&stats.port_bytes);
        let report = out.report();
        let _ = rates_head(report, &stats.ports, &stats.port_bytes, window);
        active = stats.ports.iter().filter(|&&count| count > 0).count() as u32;
        shown = limit.min(active);
        if active == 0 {
            let _ = write!(report, "No traffic recorded.");
            return;
        }
        let mut after = None;
        for _ in 0..shown {
            let Some((count, slot)) = next_by_packets(&stats.ports, after) else {
                break;
            };
            after = Some((count, slot));
            let bytes = stats.port_bytes[slot];
            let _ = write!(
                report,
                "{}: {count} pkts ({:.1}%) {} ({:.1}%)",
                PORT_NAMES[slot],
                crate::fixed::Fixed(percent(count, total)),
                bytes_text(bytes),
                crate::fixed::Fixed(percent(bytes, total_bytes))
            );
            let _ = rate_tail(report, count, bytes, window);
            let _ = port_detail(report, stats, slot);
            let _ = writeln!(report);
        }
    });
    write!(
        out,
        "OM: Paging sorted packet stats ({shown} of {active} active)..."
    )?;
    Ok(())
}

/// A channel slot's name for the channel views: enabled slots below 8 by
/// name, everything else `??` (C++ also labels on-air hashes that way).
fn channel_label(context: &dyn NexusContext, index: usize) -> String<12> {
    let mut label = String::new();
    if index < usize::from(MAX_CHANNELS) {
        if let Some(channel) = context
            .channels()
            .into_iter()
            .find(|channel| usize::from(channel.index) == index && channel.role_id != 0)
        {
            return channel.name;
        }
    }
    let _ = label.push_str("??");
    label
}

fn channel_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    out.start_report("Channel Stats");
    let mut totals = (0u32, 0u32);
    context.with_traffic(&mut |stats| {
        totals = (
            wrapping_sum(&stats.channel_packets),
            wrapping_sum(&stats.channel_bytes),
        );
    });
    let _ = writeln!(
        out.report(),
        "Total: {} pkts ({})",
        totals.0,
        bytes_text(totals.1)
    );
    for index in 0..256usize {
        let mut entry = (0u32, 0u32);
        context.with_traffic(&mut |stats| {
            entry = (stats.channel_packets[index], stats.channel_bytes[index]);
        });
        if entry.0 == 0 {
            continue;
        }
        let name = channel_label(context, index);
        let _ = writeln!(
            out.report(),
            "Ch{index}({name}): {} pkts ({:.1}%) {} ({:.1}%)",
            entry.0,
            crate::fixed::Fixed(percent(entry.0, totals.0)),
            bytes_text(entry.1),
            crate::fixed::Fixed(percent(entry.1, totals.1))
        );
    }
    write!(out, "OM: Paging channel stats...")?;
    Ok(())
}

fn sorted_channel_stats(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let limit = top_n(invocation.args);
    let now = context.now_ms();
    out.start_report("Sorted Channel Stats");
    let (mut window, mut totals, mut active) = (None, (0u32, 0u32), 0u32);
    context.with_traffic(&mut |stats| {
        window = stats.window_s(now);
        totals = (
            wrapping_sum(&stats.channel_packets),
            wrapping_sum(&stats.channel_bytes),
        );
        active = stats
            .channel_packets
            .iter()
            .filter(|&&count| count > 0)
            .count() as u32;
        let _ = rates_head(
            out.report(),
            &stats.channel_packets,
            &stats.channel_bytes,
            window,
        );
    });
    let shown = limit.min(active);
    if active == 0 {
        let _ = write!(out.report(), "No traffic recorded.");
    }
    let mut after = None;
    for _ in 0..if active == 0 { 0 } else { shown } {
        let mut next = None;
        let mut bytes = 0;
        context.with_traffic(&mut |stats| {
            next = next_by_packets(&stats.channel_packets, after);
            if let Some((_, index)) = next {
                bytes = stats.channel_bytes[index];
            }
        });
        let Some((count, index)) = next else {
            break;
        };
        after = next;
        let name = channel_label(context, index);
        let report = out.report();
        let _ = write!(
            report,
            "Ch{index}({name}): {count} pkts ({:.1}%) {} ({:.1}%)",
            crate::fixed::Fixed(percent(count, totals.0)),
            bytes_text(bytes),
            crate::fixed::Fixed(percent(bytes, totals.1))
        );
        let _ = rate_tail(report, count, bytes, window);
        let _ = writeln!(report);
    }
    write!(
        out,
        "OM: Paging sorted channel stats ({shown} of {active} active)..."
    )?;
    Ok(())
}

fn transport_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut transports = [0u32; 8];
    context.with_traffic(&mut |stats| transports = stats.transports);
    let total = wrapping_sum(&transports);
    out.start_report("Transport Stats");
    let _ = writeln!(out.report(), "Total Packets: {total}");
    for (index, &count) in transports.iter().enumerate() {
        if count > 0 {
            let _ = writeln!(
                out.report(),
                "{}: {count} ({:.1}%)",
                TRANSPORT_NAMES[index],
                crate::fixed::Fixed(percent(count, total))
            );
        }
    }
    write!(out, "OM: Paging transport stats...")?;
    Ok(())
}

/// C++ integer percentage, `part * 100 / total` in 32-bit arithmetic.
fn int_percent(part: u32, total: u32) -> u32 {
    part.wrapping_mul(100).checked_div(total).unwrap_or(0)
}

fn mqtt_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut counts = (0u32, 0u32, 0u32);
    context.with_traffic(&mut |stats| counts = (stats.mqtt_ok, stats.mqtt_via, stats.mqtt_neither));
    let (ok, via, neither) = counts;
    let total = ok.wrapping_add(via).wrapping_add(neither);
    write!(
        out,
        "OM MQTT:\nON:{ok}({}%) MQTT:{via}({}%)\nOFF:{neither}({}%) Tot:{total}",
        int_percent(ok, total) as i32,
        int_percent(via, total) as i32,
        int_percent(neither, total) as i32
    )?;
    Ok(())
}

fn cr_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut rates = [[0u32; 2]; 4];
    context.with_traffic(&mut |stats| rates = stats.coding_rates);
    let grand = rates
        .iter()
        .fold(0u32, |sum, [d, r]| sum.wrapping_add(*d).wrapping_add(*r));
    if grand == 0 {
        write!(
            out,
            "OM CR Stats:\nNo packets recorded.\nReset with /nexus CS (CLRSTATS)."
        )?;
        return Ok(());
    }
    // C++ adds each line only while it still fits its 200-byte reply.
    let mut text = String::<256>::new();
    let _ = writeln!(text, "OM CR Stats:");
    for (index, [direct, relayed]) in rates.iter().enumerate() {
        let total = direct.wrapping_add(*relayed);
        let mut line = String::<64>::new();
        let _ = writeln!(
            line,
            "CR:{}  D:{direct:<6} R:{relayed:<6} T:{total:<6} {:5.1}%",
            index + 5,
            crate::fixed::Fixed(percent(total, grand))
        );
        if text.len() + line.len() < 200 {
            let _ = text.push_str(&line);
        }
    }
    let mut line = String::<32>::new();
    let _ = write!(line, "Total: {grand} packets");
    if text.len() + line.len() + 1 < 200 {
        let _ = text.push_str(&line);
    }
    out.write_str(&text)?;
    Ok(())
}

fn verify_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut buckets = ((0, 0), (0, 0), (0, 0));
    context
        .with_traffic(&mut |stats| buckets = (stats.sig_none, stats.sig_invalid, stats.sig_valid));
    let (none, invalid, valid): ((u32, u32), (u32, u32), (u32, u32)) = buckets;
    let total = none.0.wrapping_add(invalid.0).wrapping_add(valid.0);
    let total_bytes = none.1.wrapping_add(invalid.1).wrapping_add(valid.1);
    write!(
        out,
        "OM VERIFY-STATS:\nNoSig:  {} pkts, {} B ({}%)\nSigInv: {} pkts, {} B ({}%)\nSigOK:  {} pkts, {} B ({}%)\nTotal:  {total} pkts, {total_bytes} B",
        none.0,
        none.1,
        int_percent(none.0, total),
        invalid.0,
        invalid.1,
        int_percent(invalid.0, total),
        valid.0,
        valid.1,
        int_percent(valid.0, total),
    )?;
    Ok(())
}

fn clear_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    context.clear_stats();
    write!(out, "OM: All tactical stats cleared.")?;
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
        (spec.run)(&invocation, context, &mut response).unwrap();
        (response.reply().into(), response.report_text().into())
    }

    fn busy() -> TestContext {
        let mut context = TestContext::default();
        let stats = &mut context.traffic;
        stats.ports[0] = 3; // TEXT
        stats.port_bytes[0] = 30;
        stats.ports[3] = 5; // TELE
        stats.port_bytes[3] = 2048;
        stats.telemetry = [4, 0, 1, 0];
        stats.channel_packets[0] = 6;
        stats.channel_bytes[0] = 1500;
        stats.channel_packets[1] = 2;
        stats.channel_bytes[1] = 100;
        stats.channel_packets[0x5B] = 2;
        stats.channel_bytes[0x5B] = 80;
        stats.transports[1] = 9;
        stats.transports[5] = 1;
        stats.mqtt_ok = 3;
        stats.mqtt_via = 1;
        stats.mqtt_neither = 6;
        stats.coding_rates[0] = [7, 2];
        stats.sig_valid = (2, 40);
        stats.sig_none = (8, 400);
        context
    }

    #[test]
    fn packet_views() {
        let mut context = busy();
        let (reply, report) = run(&mut context, &PACKETSTATS, "/nexus-local PS");
        assert_eq!(reply, "OM: Paging packet stats...");
        assert_eq!(
            report,
            "OM Packet Stats:\nTotal: 8 pkts (2.0KB)\nTEXT: 3 pkts (37.5%) 30B (1.4%)\nTELE: 5 pkts (62.5%) 2.0KB (98.6%) [DEV:4 PWR:0 ENV:1 OTH:0]\n"
        );
        let (reply, report) = run(&mut context, &SPS, "/nexus-local SPS 1");
        assert_eq!(reply, "OM: Paging sorted packet stats (1 of 2 active)...");
        assert_eq!(
            report,
            "OM Sorted Packet Stats:\nTotal: 8 pkts (2.0KB)\nRates: n/a (run CS to start a window)\nTELE: 5 pkts (62.5%) 2.0KB (98.6%) | -1.0 pph, -1 bph [DEV:4 PWR:0 ENV:1 OTH:0]\n"
        );
        // With a window from CLRSTATS: rates per hour.
        context.traffic.cleared_at_ms = 1000;
        context.now_ms = 1000 + 3_600_000;
        let (_, report) = run(&mut context, &SPS, "/nexus-local SORTEDPACKETSTATS");
        assert!(report.contains("Rates: 8.0 pph, 16624 bph (3600.0s window)\n"));
        assert!(report.contains("TEXT: 3 pkts (37.5%) 30B (1.4%) | 3.0 pph, 240 bph\n"));
    }

    #[test]
    fn channel_views() {
        let mut context = busy();
        let (reply, report) = run(&mut context, &CHANNELSTATS, "/nexus-local CHS");
        assert_eq!(reply, "OM: Paging channel stats...");
        assert_eq!(
            report,
            "OM Channel Stats:\nTotal: 10 pkts (1.6KB)\nCh0(NarrowPlus): 6 pkts (60.0%) 1.5KB (89.3%)\nCh1(Nexus): 2 pkts (20.0%) 100B (6.0%)\nCh91(??): 2 pkts (20.0%) 80B (4.8%)\n"
        );
        let (reply, report) = run(&mut context, &SCHS, "/nexus-local SCHS");
        assert_eq!(reply, "OM: Paging sorted channel stats (3 of 3 active)...");
        assert!(report.ends_with(
            "Ch1(Nexus): 2 pkts (20.0%) 100B (6.0%) | -1.0 pph, -1 bph\nCh91(??): 2 pkts (20.0%) 80B (4.8%) | -1.0 pph, -1 bph\n"
        ));
    }

    #[test]
    fn small_views() {
        let mut context = busy();
        let (reply, report) = run(&mut context, &TRANSSTATS, "/nexus-local TS");
        assert_eq!(reply, "OM: Paging transport stats...");
        assert_eq!(
            report,
            "OM Transport Stats:\nTotal Packets: 10\nLORA: 9 (90.0%)\nMQTT: 1 (10.0%)\n"
        );
        let (reply, _) = run(&mut context, &MQTTSTATS, "/nexus-local MQS");
        assert_eq!(reply, "OM MQTT:\nON:3(30%) MQTT:1(10%)\nOFF:6(60%) Tot:10");
        let (reply, _) = run(&mut context, &CRSTATS, "/nexus-local CRS");
        assert_eq!(
            reply,
            "OM CR Stats:\nCR:5  D:7      R:2      T:9      100.0%\nCR:6  D:0      R:0      T:0        0.0%\nCR:7  D:0      R:0      T:0        0.0%\nCR:8  D:0      R:0      T:0        0.0%\nTotal: 9 packets"
        );
        let (reply, _) = run(&mut context, &VERIFYSTATS, "/nexus-local VS");
        assert_eq!(
            reply,
            "OM VERIFY-STATS:\nNoSig:  8 pkts, 400 B (80%)\nSigInv: 0 pkts, 0 B (0%)\nSigOK:  2 pkts, 40 B (20%)\nTotal:  10 pkts, 440 B"
        );
        context.now_ms = 5000;
        let (reply, _) = run(&mut context, &CLRSTATS, "/nexus-local CS");
        assert_eq!(reply, "OM: All tactical stats cleared.");
        assert_eq!(context.traffic.cleared_at_ms, 5000);
        assert_eq!(context.traffic.ports[3], 0);
        // The signature buckets survive CLRSTATS, as in C++.
        assert_eq!(context.traffic.sig_valid, (2, 40));
        let (reply, _) = run(&mut context, &CRSTATS, "/nexus-local CRSTATS");
        assert_eq!(
            reply,
            "OM CR Stats:\nNo packets recorded.\nReset with /nexus CS (CLRSTATS)."
        );
    }
}
