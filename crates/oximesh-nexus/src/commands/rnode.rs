// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `JRNODE`/`RNODE`/`JRN`/`RN`: OxiRNode (C++ `NexusCommands.cpp` JRNODE).
//! The settings live in the Nexus vault (`jen_config` bytes 0-3, `SAVE`
//! keeps them).

use core::fmt::Write as _;

use crate::context::{NexusContext, RNodeView};
use crate::error::CommandError;
use crate::fixed::Fixed;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::rnode::{self, Mode, Settings};

command!(
    JRNODE,
    ["JRNODE", "RNODE", "JRN", "RN"],
    Personas,
    "JRNODE [ON|OFF|STATUS|MODE ...]",
    "OxiRNode (RNode for Reticulum hosts)",
    run
);

const USAGE: &str = "OM JRNODE: Usage: JRNODE [ON/OFF|STATUS|MODE BRIDGE/STANDALONE/OFF|TCP ON/OFF|BLE ON/OFF|TIER <5-12>] (RNODE alias)";

const fn on_off(on: bool) -> &'static str {
    if on {
        "ON"
    } else {
        "OFF"
    }
}

const fn link_state(connected: bool) -> &'static str {
    if connected {
        "conn"
    } else {
        "idle"
    }
}

fn run(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_matches(' ');
    let is = |names: &[&str]| names.iter().any(|name| sub.eq_ignore_ascii_case(name));
    // Not from a default vault: that took 2.7 KB of stack.
    let mut stored = None;
    context.with_vault(&mut |vault| stored = Some(rnode::settings(vault)));
    let Some(settings) = stored else {
        return Ok(());
    };
    let store = |context: &mut dyn NexusContext, settings: Settings| {
        context.with_vault(&mut |vault| rnode::set_settings(vault, &settings));
    };

    if sub.is_empty() || is(&["STATUS"]) {
        let view = context.rnode().unwrap_or_default();
        status(&settings, &view, out)?;
    } else if is(&["ON"]) {
        store(
            context,
            Settings {
                mode: Mode::Bridge,
                ..settings
            },
        );
        write!(out, "OM JRNODE: ON (BRIDGE)")?;
    } else if is(&["OFF", "MODE OFF"]) {
        store(
            context,
            Settings {
                mode: Mode::Off,
                ..settings
            },
        );
        write!(out, "OM JRNODE: Mode OFF")?;
    } else if is(&["BRIDGE", "MODE BRIDGE"]) {
        store(
            context,
            Settings {
                mode: Mode::Bridge,
                ..settings
            },
        );
        write!(
            out,
            "OM JRNODE: Mode BRIDGE (Concurrent Meshtastic + OxiCore + Reticulum)"
        )?;
    } else if is(&["STANDALONE", "MODE STANDALONE"]) {
        store(
            context,
            Settings {
                mode: Mode::Standalone,
                ..settings
            },
        );
        write!(
            out,
            "OM JRNODE: Mode STANDALONE (Dedicated Reticulum RNode)"
        )?;
    } else if is(&[
        "MICRORETICULUM",
        "MODE MICRORETICULUM",
        "MODE RNS",
        "MODE MRRNS",
    ]) {
        write!(out, "OM JRNODE: microReticulum not compiled in")?;
    } else if is(&["TCP ON", "TCP 1"]) {
        store(
            context,
            Settings {
                tcp: true,
                ..settings
            },
        );
        write!(out, "OM JRNODE: TCP server ON (port 7633)")?;
    } else if is(&["TCP OFF", "TCP 0"]) {
        store(
            context,
            Settings {
                tcp: false,
                ..settings
            },
        );
        write!(out, "OM JRNODE: TCP server OFF")?;
    } else if is(&["BLE ON", "BLE 1"]) {
        store(
            context,
            Settings {
                ble: true,
                ..settings
            },
        );
        write!(out, "OM JRNODE: BLE NUS ON")?;
    } else if is(&["BLE OFF", "BLE 0"]) {
        store(
            context,
            Settings {
                ble: false,
                ..settings
            },
        );
        write!(out, "OM JRNODE: BLE NUS OFF")?;
    } else if let Some(value) = tier_value(sub) {
        let sf = crate::args::int(value);
        if (5..=12).contains(&sf) {
            store(
                context,
                Settings {
                    tier_sf: sf as u8,
                    ..settings
                },
            );
            write!(out, "OM JRNODE: Reticulum tier SF set to {sf}")?;
        } else {
            write!(out, "OM JRNODE: Invalid SF '{value}' (must be 5..12)")?;
        }
    } else {
        write!(out, "{USAGE}")?;
    }
    Ok(())
}

/// The value after `TIER ` or `SF ` (C++ `strncasecmp`).
fn tier_value(sub: &str) -> Option<&str> {
    ["TIER ", "SF "].iter().find_map(|prefix| {
        let head = sub.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix)
            .then(|| sub[prefix.len()..].trim_start_matches(' '))
    })
}

fn status(settings: &Settings, view: &RNodeView, out: &mut Response) -> Result<(), CommandError> {
    write!(
        out,
        "OM JRNODE:\n Enabled: {}\n Mode: {}\n Tier SF: {}\n TCP: {} ({})\n BLE: {} ({})\n RxPkts: {} (bytes={})\n TxPkts: {} (bytes={})\n LastRSSI: {}, SNR: {:.1}",
        on_off(settings.mode != Mode::Off),
        settings.mode.name(),
        settings.tier_sf,
        on_off(settings.tcp),
        link_state(view.connected && view.tcp_link),
        on_off(settings.ble),
        link_state(view.connected && !view.tcp_link),
        view.rx_packets,
        view.rx_bytes,
        view.tx_packets,
        view.tx_bytes,
        view.last_rssi,
        Fixed(f32::from(view.last_snr_q4) / 4.0),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(context: &mut TestContext, line: &str) -> StdString {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (super::JRNODE.run)(&invocation, context, &mut response);
        response.reply().into()
    }

    #[test]
    fn modes_and_links_answer_like_cpp_and_land_in_the_vault() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local JRNODE"),
            "OM JRNODE:\n Enabled: OFF\n Mode: OFF\n Tier SF: 5\n TCP: ON (idle)\n BLE: ON (idle)\n RxPkts: 0 (bytes=0)\n TxPkts: 0 (bytes=0)\n LastRSSI: 0, SNR: 0.0"
        );
        assert_eq!(
            run(&mut context, "/nexus-local RN ON"),
            "OM JRNODE: ON (BRIDGE)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local rnode mode standalone"),
            "OM JRNODE: Mode STANDALONE (Dedicated Reticulum RNode)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local JRN TCP OFF"),
            "OM JRNODE: TCP server OFF"
        );
        assert_eq!(
            run(&mut context, "/nexus-local JRNODE TIER 7"),
            "OM JRNODE: Reticulum tier SF set to 7"
        );
        assert_eq!(
            run(&mut context, "/nexus-local JRNODE SF 13"),
            "OM JRNODE: Invalid SF '13' (must be 5..12)"
        );
        assert_eq!(
            &context
                .vault
                .bytes(oximesh_store::nexus_vault::fields::JEN_CONFIG)[..4],
            &[2, 0, 1, 7]
        );
        assert_eq!(
            run(&mut context, "/nexus-local JRNODE MODE RNS"),
            "OM JRNODE: microReticulum not compiled in"
        );
        assert!(run(&mut context, "/nexus-local JRNODE FOO").starts_with("OM JRNODE: Usage:"));
        assert_eq!(
            run(&mut context, "/nexus-local JRNODE OFF"),
            "OM JRNODE: Mode OFF"
        );
    }
}
