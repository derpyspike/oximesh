// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `WATCH`: per-node receive statistics for up to eight nodes, as C++
//! `targetWatchlist` and `updateTargetStats`. RAM only, as in C++.
// A command left out of the image leaves its helpers unused.
#![cfg_attr(feature = "no-cmd-watch", allow(dead_code, unused_imports))]

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::node_lists::find_node;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `WATCH ...`.
#[cfg(not(feature = "no-cmd-watch"))]
pub const WATCH: CommandSpec = CommandSpec {
    names: &["WATCH"],
    usage: help_text!("WATCH ADD|DEL <node>|LIST|CLEAR|RESET|STATS <node>|ALL"),
    summary: help_text!("Receive statistics for up to 8 nodes"),
    category: Category::Sigint,
    scope: Scope::Any,
    run: watch,
};

/// One watched node (C++ `NexusTargetStats`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    /// Node number, 0 for a free slot.
    pub node: u32,
    packets: u32,
    bytes: u32,
    sum_rssi: f32,
    sum_snr: f32,
    sum_fe: f32,
    sum_rssi2: f32,
    sum_snr2: f32,
    sum_fe2: f32,
    min_rssi: i8,
    max_rssi: i8,
    min_snr: f32,
    max_snr: f32,
    min_fe: f32,
    max_fe: f32,
    last_relay: u8,
    primary_relay: u8,
    primary_count: u32,
    last_seen_s: u32,
    last_packet_ms: u32,
    min_interval: u32,
    max_interval: u32,
    hops: [u32; 8],
    ports: [u32; 8],
}

impl Target {
    /// A fresh entry (C++ ADD/RESET). The RSSI minimum starts high so the
    /// first packet sets it (C++ leaves it at 0).
    /// A slot watching `node`. A free slot (`node` 0) is all zeros, so the
    /// watchlist starts in `.bss` and costs no flash; the C++ min/max
    /// sentinels are set once a node is watched.
    const fn new(node: u32) -> Self {
        let free = node == 0;
        Self {
            node,
            packets: 0,
            bytes: 0,
            sum_rssi: 0.0,
            sum_snr: 0.0,
            sum_fe: 0.0,
            sum_rssi2: 0.0,
            sum_snr2: 0.0,
            sum_fe2: 0.0,
            min_rssi: if free { 0 } else { i8::MAX },
            max_rssi: if free { 0 } else { -128 },
            min_snr: if free { 0.0 } else { 100.0 },
            max_snr: if free { 0.0 } else { -100.0 },
            min_fe: if free { 0.0 } else { 1_000_000.0 },
            max_fe: if free { 0.0 } else { -1_000_000.0 },
            last_relay: 0,
            primary_relay: 0,
            primary_count: 0,
            last_seen_s: 0,
            last_packet_ms: 0,
            min_interval: if free { 0 } else { u32::MAX },
            max_interval: 0,
            hops: [0; 8],
            ports: [0; 8],
        }
    }
}

/// A received packet, as the watchlist reads it.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    /// Sender.
    pub from: u32,
    /// Payload bytes (decoded) or encrypted bytes.
    pub bytes: u32,
    /// Hops used.
    pub hops: u8,
    /// RSSI in dBm.
    pub rssi_dbm: i32,
    /// SNR in dB.
    pub snr: f32,
    /// Frequency error in hertz.
    pub frequency_error: f32,
    /// Last relay byte.
    pub relay: u8,
    /// Port, when decoded.
    pub port: Option<u32>,
    /// Uptime in milliseconds.
    pub now_ms: u32,
}

/// The eight watch slots.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Watchlist {
    /// The slots; `node` 0 is free.
    pub targets: [Target; 8],
}

impl Default for Watchlist {
    fn default() -> Self {
        Self::new()
    }
}

impl Watchlist {
    /// An empty watchlist.
    pub const fn new() -> Self {
        Self {
            targets: [Target::new(0); 8],
        }
    }

    /// True when some node is watched.
    pub fn any(&self) -> bool {
        self.targets.iter().any(|target| target.node != 0)
    }

    /// C++ `updateTargetStats`, for a new packet off the air.
    pub fn record(&mut self, seen: &Seen) {
        let Some(s) = self
            .targets
            .iter_mut()
            .find(|target| target.node != 0 && target.node == seen.from)
        else {
            return;
        };
        s.packets = s.packets.wrapping_add(1);
        s.bytes = s.bytes.wrapping_add(seen.bytes);
        if seen.hops == 0 {
            let (rssi, snr, fe) = (seen.rssi_dbm, seen.snr, seen.frequency_error);
            s.sum_rssi += rssi as f32;
            s.sum_snr += snr;
            s.sum_fe += fe;
            s.sum_rssi2 += rssi.wrapping_mul(rssi) as f32;
            s.sum_snr2 += snr * snr;
            s.sum_fe2 += fe * fe;
            if rssi < i32::from(s.min_rssi) {
                s.min_rssi = rssi as i8;
            }
            if rssi > i32::from(s.max_rssi) {
                s.max_rssi = rssi as i8;
            }
            s.min_snr = if snr < s.min_snr { snr } else { s.min_snr };
            s.max_snr = if snr > s.max_snr { snr } else { s.max_snr };
            s.min_fe = if fe < s.min_fe { fe } else { s.min_fe };
            s.max_fe = if fe > s.max_fe { fe } else { s.max_fe };
        }
        if let Some(count) = s.hops.get_mut(usize::from(seen.hops)) {
            *count += 1;
        }
        s.last_relay = seen.relay;
        if s.last_relay != 0 {
            if s.last_relay == s.primary_relay {
                s.primary_count += 1;
            } else if s.primary_count == 0 {
                s.primary_relay = s.last_relay;
                s.primary_count = 1;
            } else {
                s.primary_count -= 1;
            }
        }
        if s.last_packet_ms != 0 {
            let interval = seen.now_ms.wrapping_sub(s.last_packet_ms) / 1_000;
            if interval > 0 {
                s.min_interval = s.min_interval.min(interval);
                s.max_interval = s.max_interval.max(interval);
            }
        }
        s.last_packet_ms = seen.now_ms;
        s.last_seen_s = seen.now_ms / 1_000;
        if let Some(port) = seen.port {
            let index = match port {
                4 => 0,  // NODEINFO
                3 => 1,  // POSITION
                67 => 2, // TELEMETRY
                1 => 3,  // TEXT
                6 => 4,  // ADMIN
                5 => 5,  // ROUTING
                65 => 6, // STORE_FORWARD
                _ => 7,
            };
            s.ports[index] += 1;
        }
    }
}

/// Square root for the standard deviations (no `std` here).
fn sqrt(value: f32) -> f32 {
    let x = f64::from(value);
    if x <= 0.0 {
        return 0.0;
    }
    let mut guess = if x > 1.0 { x / 2.0 } else { 1.0 };
    for _ in 0..64 {
        let next = 0.5 * (guess + x / guess);
        if next == guess {
            break;
        }
        guess = next;
    }
    guess as f32
}

fn starts(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn targets(context: &mut dyn NexusContext) -> [Target; 8] {
    let mut copy = [Target::new(0); 8];
    context.with_watchlist(&mut |list| copy = list.targets);
    copy
}

fn watch(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_start_matches(' ');
    if starts(sub, "ADD ") {
        let node = find_node(context, &sub[4..]);
        if node == 0 {
            write!(out, "OM: Target node not found.")?;
            return Ok(());
        }
        let mut result = 0;
        context.with_watchlist(&mut |list| {
            if list.targets.iter().any(|target| target.node == node) {
                result = 1;
            } else if let Some(slot) = list.targets.iter_mut().find(|target| target.node == 0) {
                *slot = Target::new(node);
                result = 2;
            }
        });
        match result {
            1 => write!(out, "OM: Node {node:08x} already in watchlist.")?,
            2 => write!(out, "OM: Added {node:08x} to watchlist.")?,
            _ => write!(out, "OM: Watchlist full (8 max).")?,
        }
    } else if starts(sub, "DEL ") {
        let node = find_node(context, &sub[4..]);
        let mut found = false;
        if node != 0 {
            context.with_watchlist(&mut |list| {
                if let Some(slot) = list.targets.iter_mut().find(|target| target.node == node) {
                    slot.node = 0;
                    found = true;
                }
            });
        }
        if found {
            write!(out, "OM: Removed {node:08x}.")?;
        } else {
            write!(out, "OM: Node not in list.")?;
        }
    } else if sub.eq_ignore_ascii_case("CLEAR") {
        context.with_watchlist(&mut |list| *list = Watchlist::new());
        write!(out, "OM: Watchlist cleared.")?;
    } else if sub.eq_ignore_ascii_case("RESET") {
        context.with_watchlist(&mut |list| {
            for target in list.targets.iter_mut().filter(|target| target.node != 0) {
                *target = Target::new(target.node);
            }
        });
        write!(out, "OM: Watchlist stats reset.")?;
    } else if sub.eq_ignore_ascii_case("LIST") {
        list(context, out)?;
    } else if starts(sub, "STATS ") || sub.eq_ignore_ascii_case("ALL") {
        stats(context, sub, out)?;
    } else {
        write!(out, "OM WATCH: ADD|DEL|LIST|CLEAR|RESET|STATS|ALL")?;
    }
    Ok(())
}

fn list(context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    let watched = targets(context);
    let mut line = heapless::String::<128>::new();
    let _ = line.push_str("Watchlist:");
    let mut count = 0;
    for target in watched.iter().filter(|target| target.node != 0) {
        let mut name = heapless::String::<12>::new();
        context.visit_nodes(&mut |node| {
            if node.num == target.node && name.is_empty() {
                let _ = name.push_str(&node.short_name);
            }
        });
        let mut entry = heapless::String::<32>::new();
        if name.is_empty() {
            let _ = write!(entry, " {:08x}", target.node);
        } else {
            let _ = write!(entry, " {:08x}[{name}]", target.node);
        }
        let room = 127 - line.len();
        let _ = line.push_str(&entry[..crate::response::floor_char_boundary(&entry, room)]);
        count += 1;
    }
    if count == 0 {
        write!(out, "OM: Watchlist empty.")?;
    } else {
        write!(out, "{line}")?;
    }
    Ok(())
}

fn stats(
    context: &mut dyn NexusContext,
    sub: &str,
    out: &mut Response,
) -> Result<(), CommandError> {
    let all = sub.eq_ignore_ascii_case("ALL");
    let node = if all {
        0
    } else {
        find_node(context, &sub[6..])
    };
    let watched = targets(context);
    let index = watched.iter().position(|target| target.node == node);
    if !all && index.is_none() {
        write!(out, "OM: Node not in watchlist.")?;
        return Ok(());
    }
    if let Some(target) = index
        .map(|slot| watched[slot])
        .filter(|target| !all && target.packets == 0)
    {
        // C++ means this, but overwrites it with "Node not in watchlist."
        write!(out, "OM: No packets seen from {:08x}.", target.node)?;
        return Ok(());
    }
    let now_s = context.now_ms() / 1_000;
    let mut started = false;
    for (slot, s) in watched.iter().enumerate() {
        if (!all && Some(slot) != index) || s.node == 0 || s.packets == 0 {
            continue;
        }
        if !started {
            out.start_report(if all { "Watch All" } else { "Watch Stats" });
            started = true;
        }
        let report = out.report();
        let _ = write!(
            report,
            "Target: {:08x}\nPkts: {} Bytes: {}\n",
            s.node, s.packets, s.bytes
        );
        let direct = s.hops[0];
        if direct > 0 {
            let n = direct as f32;
            let (avg_rssi, avg_snr, avg_fe) = (s.sum_rssi / n, s.sum_snr / n, s.sum_fe / n);
            let var = |sum2: f32, avg: f32| sum2 / n - avg * avg;
            let _ = write!(
                report,
                "RF (Direct Only):\nAvg:{}dB SNR:{avg_snr:.1} FE:{avg_fe:.0}\nSD: {:.1} SNR:{:.1} FE:{:.0}\nMin:{}dB SNR:{:.1} FE:{:.0}\nMax:{}dB SNR:{:.1} FE:{:.0}\n",
                avg_rssi as i32,
                crate::fixed::Fixed(sqrt(var(s.sum_rssi2, avg_rssi))),
                crate::fixed::Fixed(sqrt(var(s.sum_snr2, avg_snr))),
                crate::fixed::Fixed(sqrt(var(s.sum_fe2, avg_fe))),
                s.min_rssi,
                crate::fixed::Fixed(s.min_snr),
                crate::fixed::Fixed(s.min_fe),
                s.max_rssi,
                crate::fixed::Fixed(s.max_snr),
                crate::fixed::Fixed(s.max_fe), avg_snr = crate::fixed::Fixed(avg_snr), avg_fe = crate::fixed::Fixed(avg_fe)
            );
        } else {
            let _ = writeln!(report, "RF: No direct packets.");
        }
        let h = s.hops;
        let _ = writeln!(
            report,
            "Hops: h0:{} h1:{} h2:{} h3:{} h4:{} h5:{} h6:{} h7:{}",
            h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]
        );
        let _ = writeln!(
            report,
            "Relay: Last:{:02x} Primary:{:02x} ({})",
            s.last_relay, s.primary_relay, s.primary_count
        );
        let _ = writeln!(
            report,
            "Timing: Min:{}s Max:{}s Age:{}s",
            if s.min_interval == u32::MAX {
                0
            } else {
                s.min_interval
            },
            s.max_interval,
            now_s.wrapping_sub(s.last_seen_s)
        );
        let p = s.ports;
        let _ = writeln!(
            report,
            "Ports: NI:{} POS:{} TEL:{} TXT:{} ADM:{} RT:{} SF:{} OTH:{}",
            p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]
        );
        if all {
            let _ = writeln!(report, "---");
        }
    }
    if !started {
        if all {
            write!(out, "OM: Watchlist empty or no packets.")?;
        } else {
            write!(out, "OM: Node not in watchlist.")?;
        }
    } else {
        write!(
            out,
            "OM: Sending paged stats{}...",
            if all { " for all" } else { "" }
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> (StdString, StdString) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        (response.reply().into(), response.report_text().into())
    }

    fn seen(hops: u8, rssi: i32, snr: f32, now_ms: u32) -> Seen {
        Seen {
            from: 0x0a1b_2c67,
            bytes: 10,
            hops,
            rssi_dbm: rssi,
            snr,
            frequency_error: 100.0,
            relay: 0x67,
            port: Some(1),
            now_ms,
        }
    }

    #[test]
    fn watch_and_report() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local WATCH LIST").0,
            "OM: Watchlist empty."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH ADD Uxie").0,
            "OM: Added 0a1b2c67 to watchlist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH ADD Uxie").0,
            "OM: Node 0a1b2c67 already in watchlist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH ADD nobody").0,
            "OM: Target node not found."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH LIST").0,
            "Watchlist: 0a1b2c67[Uxie]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH STATS Uxie").0,
            "OM: No packets seen from 0a1b2c67."
        );
        context.watchlist.record(&seen(0, -60, 6.0, 10_000));
        context.watchlist.record(&seen(0, -70, 4.0, 40_000));
        context.watchlist.record(&seen(2, -90, -3.0, 100_000));
        context.now_ms = 110_000;
        let (reply, report) = run(&mut context, "/nexus-local WATCH STATS Uxie");
        assert_eq!(reply, "OM: Sending paged stats...");
        assert_eq!(
            report,
            "OM Watch Stats:\nTarget: 0a1b2c67\nPkts: 3 Bytes: 30\nRF (Direct Only):\nAvg:-65dB SNR:5.0 FE:100\nSD: 5.0 SNR:1.0 FE:0\nMin:-70dB SNR:4.0 FE:100\nMax:-60dB SNR:6.0 FE:100\nHops: h0:2 h1:0 h2:1 h3:0 h4:0 h5:0 h6:0 h7:0\nRelay: Last:67 Primary:67 (3)\nTiming: Min:30s Max:60s Age:10s\nPorts: NI:0 POS:0 TEL:0 TXT:3 ADM:0 RT:0 SF:0 OTH:0\n"
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH ALL").0,
            "OM: Sending paged stats for all..."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH RESET").0,
            "OM: Watchlist stats reset."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH ALL").0,
            "OM: Watchlist empty or no packets."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH DEL Uxie").0,
            "OM: Removed 0a1b2c67."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH DEL Uxie").0,
            "OM: Node not in list."
        );
        assert_eq!(
            run(&mut context, "/nexus-local WATCH").0,
            "OM WATCH: ADD|DEL|LIST|CLEAR|RESET|STATS|ALL"
        );
    }
}
