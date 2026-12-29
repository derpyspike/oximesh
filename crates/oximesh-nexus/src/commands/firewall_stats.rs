// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `FIREWALLSTATS` / `FWS`: the firewall counters since boot, laid out as
//! C++ Nexus.
//!
//! Counters for features OxiMesh does not have yet stay 0: `Fwd Phone`
//! (forwarding undecodable packets to the phone).

use core::fmt::Write as _;

use oximesh_firewall::meshtastic::{bit, out_bit, Bucket};

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `FIREWALLSTATS` / `FWS`.
pub const FIREWALLSTATS: CommandSpec = CommandSpec {
    names: &["FIREWALLSTATS", "FWS"],
    usage: help_text!("FWS"),
    summary: help_text!("Firewall counters since boot"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: firewall_stats,
};

fn firewall_stats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let stats = context.firewall_stats();
    let mut buckets = [Default::default(); 7];
    for bucket in Bucket::ALL {
        buckets[bucket.index()] = context.rate_limit_bucket(bucket).1;
    }
    let rate_limited = buckets
        .iter()
        .fold(0u32, |total, counters| total.wrapping_add(counters.dropped));

    let idr = stats.idr;
    #[cfg(feature = "opaque-to-phone")]
    let (forwarded_opaque, forwarded_foreign_pki) = context.forwarded_to_phone();
    #[cfg(not(feature = "opaque-to-phone"))]
    let (forwarded_opaque, forwarded_foreign_pki) = (0u32, 0u32);
    let drops = stats.drops().wrapping_add(idr).wrapping_add(rate_limited);
    let bypasses = stats.nexus_bypass.wrapping_add(stats.favorite_bypass);
    let processed = stats.processed;
    let accepted = processed.saturating_sub(drops.wrapping_add(bypasses));
    let percent = |count: u32| {
        if processed > 0 {
            count as f32 * 100.0 / processed as f32
        } else {
            0.0
        }
    };
    let tag = |bit: u8| stats.tags[usize::from(bit)];
    let out_tag = |bit: u8| stats.out_tags[usize::from(bit)];

    out.start_report("Firewall Stats");
    let r = out.report();
    writeln!(r, "Processed: {processed}")?;
    writeln!(
        r,
        "Bypass: {bypasses} ({:.1}%)  NXS:{} FAV:{}",
        crate::fixed::Fixed(percent(bypasses)),
        stats.nexus_bypass,
        stats.favorite_bypass
    )?;
    writeln!(
        r,
        "Drop:   {drops} ({:.1}%)",
        crate::fixed::Fixed(percent(drops))
    )?;
    writeln!(
        r,
        "Accept: {accepted} ({:.1}%)",
        crate::fixed::Fixed(percent(accepted))
    )?;
    writeln!(
        r,
        "PKI: {} (L:{} R:{})  PRIV: {}  WL: {}  BL: {}",
        tag(bit::PKI),
        tag(bit::PKI_LOCAL),
        tag(bit::PKI_REMOTE),
        tag(bit::PRIVATE),
        stats.private_not_allowed,
        stats.private_blocked
    )?;
    writeln!(r, "Relay: {}  IDR: {idr}", stats.relay)?;
    writeln!(
        r,
        "HOP: 6:{} 7:{}  PRE: {}  ACKS: {}",
        tag(bit::HOP6),
        tag(bit::HOP7),
        tag(bit::PREHOP),
        tag(bit::ACKS)
    )?;
    let [ni, po, tl] = [bit::REQ_NODEINFO, bit::REQ_POSITION, bit::REQ_TELEMETRY].map(tag);
    writeln!(r, "Req: NI:{ni} PO:{po} TL:{tl}")?;
    let [ni, po, tl] = [bit::BR_NODEINFO, bit::BR_POSITION, bit::BR_TELEMETRY].map(tag);
    writeln!(r, "BReq: NI:{ni} PO:{po} TL:{tl}")?;
    let [ni, po, tl] = [bit::NODEINFO, bit::POSITION, bit::TELEMETRY].map(tag);
    writeln!(r, "Port: NI:{ni} PO:{po} TL:{tl}")?;
    let [nb, tr, sf] = [bit::NEIGHBOR, bit::TRACEROUTE, bit::STORE_FORWARD].map(tag);
    writeln!(r, "Port: NB:{nb} TR:{tr} SF:{sf}")?;
    let [ad, tx, kv, al, wp] = [
        bit::ADMIN,
        bit::TEXT,
        bit::KEYVER,
        bit::ALERT,
        bit::WAYPOINT,
    ]
    .map(tag);
    writeln!(r, "Port: AD:{ad} TX:{tx} KV:{kv} AL:{al} WP:{wp}")?;
    let [dev, pwr, env, oth] = [
        bit::TELE_DEVICE,
        bit::TELE_POWER,
        bit::TELE_ENV,
        bit::TELE_OTHER,
    ]
    .map(tag);
    writeln!(r, "TL Sub: Dev:{dev} Pwr:{pwr} Env:{env} Oth:{oth}")?;
    let [man, gps, oth, mqtt] =
        [bit::POS_MANUAL, bit::POS_GPS, bit::POS_OTHER, bit::NO_MQTT].map(tag);
    writeln!(r, "POS Src: Man:{man} GPS:{gps} Oth:{oth}  NoMQTT: {mqtt}")?;
    let [local, remote] = [bit::TRACEROUTE_LOCAL, bit::TRACEROUTE_REMOTE].map(tag);
    writeln!(r, "Trace Loc:{local} Rem:{remote}")?;
    let [direct, local, remote] = [
        bit::TRACEROUTE_DIRECT,
        bit::TRACEROUTE_DIRECT_LOCAL,
        bit::TRACEROUTE_DIRECT_REMOTE,
    ]
    .map(tag);
    writeln!(r, "Trace Dir:{direct} (L:{local} R:{remote})")?;
    writeln!(
        r,
        "Vanilla Ignore: {}  Nexus-Ignored: {}",
        stats.vanilla_ignored, stats.ignored
    )?;
    let [ni, po, tl, tr, ad, ro] = [
        out_bit::NODEINFO,
        out_bit::POSITION,
        out_bit::TELEMETRY,
        out_bit::TRACEROUTE,
        out_bit::ADMIN,
        out_bit::ROUTING,
    ]
    .map(out_tag);
    writeln!(
        r,
        "OUT Drop: NI:{ni} PO:{po} TL:{tl} TR:{tr} AD:{ad} RO:{ro}"
    )?;
    writeln!(r, "Sig Drop: {}", stats.signature)?;
    writeln!(
        r,
        "Fwd Phone: Opaque:{forwarded_opaque} ForeignPKI:{forwarded_foreign_pki}"
    )?;
    for (name, value) in [
        ("Seen", buckets.map(|counters| counters.seen)),
        ("Pass", buckets.map(|counters| counters.passed)),
        ("Drop", buckets.map(|counters| counters.dropped)),
    ] {
        let [tx, tr, ot, ni, po, tl, pr] = value;
        writeln!(r, "RL {name}: TX:{tx} TR:{tr} OT:{ot}")?;
        writeln!(r, "RL {name}: NI:{ni} PO:{po} TL:{tl} PR:{pr}")?;
    }
    write!(out, "OM: Paging firewall stats...")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use oximesh_firewall::meshtastic::Reason;

    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    #[test]
    fn layout_and_totals_match_cpp() {
        let mut context = TestContext::default();
        context.stats.processed = 8;
        context.stats.nexus_bypass = 1;
        context.stats.count_drop(Reason::Tag(bit::TEXT));
        context.stats.count_drop(Reason::Signature);
        context.stats.count_drop(Reason::Invalid(1));
        context.stats.count_out(out_bit::NODEINFO);
        let invocation = parse("/nexus-local FWS").unwrap();
        let mut response = Response::new();
        FIREWALLSTATS
            .answer(&invocation, &mut context, &mut response)
            .unwrap();
        assert_eq!(response.reply(), "OM: Paging firewall stats...");
        let report = response.report_text();
        assert!(report.starts_with(
            "OM Firewall Stats:\nProcessed: 8\nBypass: 1 (12.5%)  NXS:1 FAV:0\nDrop:   3 (37.5%)\nAccept: 4 (50.0%)\n"
        ));
        assert!(report.contains("Port: AD:0 TX:1 KV:0 AL:0 WP:0\n"));
        assert!(report.contains("OUT Drop: NI:1 PO:0 TL:0 TR:0 AD:0 RO:0\nSig Drop: 1\n"));
        assert!(report.ends_with("RL Drop: NI:0 PO:0 TL:0 PR:0\n"));
    }
}
