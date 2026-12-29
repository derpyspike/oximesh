// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Signal analysis: `RSSILOG`, `RSSITEL`, `SIGSTATS`, `LCS`, and the scans
//! that answer later (`NETSCAN`, `CLIENTSCAN`, `NOISE`, `PRESETSCAN`, `FREQSCAN`), with
//! the C++ texts.
// A command left out of the image leaves its helpers unused.
#![cfg_attr(
    any(
        feature = "no-cmd-clientscan",
        feature = "no-cmd-netscan",
        feature = "no-cmd-noise",
        feature = "no-cmd-packetstats",
        feature = "no-cmd-presetscan"
    ),
    allow(dead_code, unused_imports)
)]

use core::fmt::Write as _;

use crate::args::int;
use crate::commands::radio::setters::sweep_preset;
#[cfg(not(feature = "no-cmd-presetscan"))]
use crate::commands::radio::setters::{link_refusal, scan_preset};
use crate::context::{NexusContext, PresetScanStart, ScanPreset, ScanStart, SignalEntry};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

#[cfg(not(feature = "no-cmd-packetstats"))]
command!(
    RSSILOG,
    ["RSSILOG", "PL"],
    Sigint,
    "RSSILOG [n]",
    "The last n packets' signal (default 5, at most 32)",
    rssilog
);
command!(
    RSSITEL,
    ["RSSITEL", "RT"],
    Sigint,
    "RSSITEL",
    "Signal of this command packet plus our telemetry",
    rssitel
);
command!(
    SIGSTATS,
    ["SIGSTATS", "SS"],
    Sigint,
    "SIGSTATS",
    "Wire packets, private share and the noise floor",
    sigstats
);
command!(
    LCS,
    ["LORACHIPSTATS", "LCS"],
    Sigint,
    "LCS [RESET]",
    "Radio chip state samples",
    lcs
);
#[cfg(not(feature = "no-cmd-netscan"))]
command!(
    NETSCAN,
    ["NETSCAN"],
    Sigint,
    "NETSCAN",
    "Zero-hop traceroute, then 60 s of who answers",
    netscan
);
#[cfg(not(feature = "no-cmd-clientscan"))]
command!(
    CLIENTSCAN,
    ["CLIENTSCAN"],
    Sigint,
    "CLIENTSCAN [secs]",
    "Send a text and list who repeats it (1-600 s)",
    clientscan
);
#[cfg(not(feature = "no-cmd-noise"))]
command!(
    NOISE,
    ["NOISE"],
    Sigint,
    "NOISE",
    "Noise floor snapshot (100 samples)",
    noise
);
#[cfg(not(feature = "no-cmd-presetscan"))]
command!(
    FREQSCAN,
    ["FREQSCAN"],
    Sigint,
    "FREQSCAN <MHz> <kHz> [SF] [minutes] | CANCEL",
    "PRESETSCAN on any frequency (default SF7, 5 min, no TX)",
    freqscan,
    Targeted
);
#[cfg(not(feature = "no-cmd-presetscan"))]
command!(
    PRESETSCAN,
    ["PRESETSCAN"],
    Sigint,
    "PRESETSCAN <preset> [minutes] | CANCEL",
    "Listen on a preset (default 5 min, no TX): noise and packets by protocol",
    presetscan,
    Targeted
);
#[cfg(not(feature = "no-cmd-presetscan"))]
command!(
    PRESETSWEEP,
    ["PRESETSWEEP"],
    Sigint,
    "PRESETSWEEP [minutes] | CANCEL",
    "PRESETSCAN on every preset in turn, 5 min at home after each",
    presetsweep,
    Targeted
);

fn rssilog(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    // C++ also prints a negative count; nothing is listed then, so 0.
    let wanted = if args.is_empty() { 5 } else { int(args) };
    let count = wanted.clamp(0, 32).min(context.signal_log_len() as i32) as usize;
    out.start_report("RSSI Log");
    context.signal_log(count, &mut |entry: &SignalEntry| {
        let _ = writeln!(
            out.report(),
            "{:04x},{}/{},{},{:.1},{:02x},{}s",
            entry.from & 0xFFFF,
            entry.hop_start.saturating_sub(entry.hop_limit),
            entry.hop_start,
            entry.rssi,
            crate::fixed::Fixed(entry.snr),
            entry.relay,
            entry.age_secs
        );
    });
    write!(out, "OM: Paging RSSILOG ({count} entries) to mesh...")?;
    Ok(())
}

fn rssitel(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // Like RSSI and SR: the signal of the command packet, none for a local
    // command or our own broadcast (C++ `isFromUs`).
    if invocation.is_local() {
        return Ok(());
    }
    if context.request_from_us() {
        out.set_silent();
        return Ok(());
    }
    let Some(rx) = context.last_rx() else {
        writeln!(out, "OM RT: no packet yet")?;
        return Ok(());
    };
    let telemetry = context.telemetry();
    let system = context.system();
    let hops = rx.hop_start.saturating_sub(rx.hop_limit);
    write!(out, "OM RT:\nH:{hops}/{} ", rx.hop_start)?;
    if hops == 0 {
        writeln!(out, "relay:none")?;
    } else {
        writeln!(out, "relay:{:02x}", rx.relay_node)?;
    }
    writeln!(
        out,
        "R:{} S:{:.1} F:{:.1}",
        rx.rssi_dbm,
        crate::fixed::Fixed(f32::from(rx.snr_q4.unwrap_or(0)) / 4.0),
        crate::fixed::Fixed(rx.frequency_error_hz.unwrap_or(0) as f32)
    )?;
    writeln!(
        out,
        "CU:{:.1}% AT:{:.1}%",
        crate::fixed::Fixed(telemetry.channel_utilization.unwrap_or(0.0)),
        crate::fixed::Fixed(telemetry.air_util_tx.unwrap_or(0.0))
    )?;
    writeln!(
        out,
        "B%:{}% BV:{:.2}V",
        telemetry.battery_level.unwrap_or(0),
        crate::fixed::Fixed(telemetry.voltage_mv.unwrap_or(0) as f32 / 1000.0)
    )?;
    let mut extra = heapless::String::<96>::new();
    if let Some(power) = context.power_reading() {
        match power.channels[0] {
            (Some(volts), Some(milliamps)) => {
                let _ = write!(
                    extra,
                    "V1:{volts:.2}V I1:{milliamps:.0}mA ",
                    volts = crate::fixed::Fixed(volts),
                    milliamps = crate::fixed::Fixed(milliamps)
                );
            }
            (Some(volts), None) => {
                let _ = write!(extra, "V1:{volts:.2}V ", volts = crate::fixed::Fixed(volts));
            }
            _ => {}
        }
    }
    if let Some(environment) = context.environment() {
        if let Some(value) = environment.temperature {
            let _ = write!(extra, "T:{value:.1}C ", value = crate::fixed::Fixed(value));
        }
        if let Some(value) = environment.humidity {
            let _ = write!(extra, "H:{value:.0}% ", value = crate::fixed::Fixed(value));
        }
        if let Some(value) = environment.pressure {
            let _ = write!(extra, "P:{value:.2} ", value = crate::fixed::Fixed(value));
        }
    }
    if !extra.is_empty() {
        writeln!(out, "{}", extra.trim_end())?;
    }
    write!(
        out,
        "CPUT:{:.1}C Up:{:.2}",
        crate::fixed::Fixed(f32::from(system.cpu_temp_tenths.unwrap_or(0)) / 10.0),
        crate::fixed::Fixed(system.uptime_secs as f32 / 86_400.0)
    )?;
    Ok(())
}

fn percent(part: u32, total: u32) -> u32 {
    if total == 0 {
        0
    } else {
        (u64::from(part) * 100 / u64::from(total)) as u32
    }
}

fn sigstats(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut counts = (0, 0);
    context.with_traffic(&mut |stats| counts = (stats.rx_total, stats.rx_private));
    let (total, private) = counts;
    let known = total.saturating_sub(private);
    write!(
        out,
        "OM SIG-STATS:\nTotal Wire: {total}\nPrivate: {private} ({}%)\nKnown/Dec: {known} ({}%)\nNoise Floor: {} dBm",
        percent(private, total),
        percent(known, total),
        context.noise_floor()
    )?;
    Ok(())
}

fn lcs(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(counts) = context.chip_states() else {
        write!(out, "OM LCS: no radio")?;
        return Ok(());
    };
    if invocation
        .args
        .trim_start_matches(' ')
        .eq_ignore_ascii_case("RESET")
    {
        context.reset_chip_states();
        write!(out, "OM LCS: counters reset")?;
        return Ok(());
    }
    let total: u32 = counts.iter().fold(0u32, |sum, &n| sum.saturating_add(n));
    if total == 0 {
        write!(out, "OM LCS: no samples yet")?;
        return Ok(());
    }
    write!(out, "OM LCS: n={total} (~{}d)", total / 86_400)?;
    for (name, count) in ["TX", "RX", "STBY", "FS", "SLP", "BUSY", "ERR", "UNK"]
        .iter()
        .zip(counts)
    {
        let tenths = (u64::from(count) * 1000 / u64::from(total)) as u32;
        write!(out, "\n{name} {}.{}% ({count})", tenths / 10, tenths % 10)?;
    }
    Ok(())
}

fn netscan(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    match context.start_netscan() {
        ScanStart::Started => write!(out, "OM: NETSCAN started. Collecting for 60s...")?,
        ScanStart::Busy(left) => write!(out, "OM: Scan already in progress ({left}s left)")?,
        // C++ stays silent when it cannot allocate the packet.
        ScanStart::Failed => write!(
            out,
            "OM: NETSCAN failed ({})",
            context.tx_blocked().unwrap_or("radio queue full")
        )?,
    }
    Ok(())
}

fn clientscan(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    let secs = if args.is_empty() { 100 } else { int(args) };
    if !(1..=600).contains(&secs) {
        write!(out, "OM: Invalid ClientScan duration (1-600s)")?;
        return Ok(());
    }
    // C++ sends the start text itself, with the id whose repeats it counts,
    // instead of the reply.
    let mut text = heapless::String::<48>::new();
    let _ = write!(text, "OM: CLIENTSCAN Start ({secs}s)");
    match context.start_clientscan(secs as u32, &text) {
        ScanStart::Started => out.set_answered_elsewhere(),
        ScanStart::Busy(left) => write!(out, "OM: ClientScan in progress ({left}s left)")?,
        ScanStart::Failed => write!(out, "OM: CLIENTSCAN failed (radio queue full)")?,
    }
    Ok(())
}

fn noise(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if context.start_noise() {
        write!(out, "OM: Noise snapshot started...")?;
    } else {
        write!(out, "OM: Noise sampling already in progress.")?;
    }
    Ok(())
}

/// Minutes a `PRESETSCAN` listens without saying, and at most.
#[cfg(not(feature = "no-cmd-presetscan"))]
const SCAN_MINUTES: u8 = 5;
#[cfg(not(feature = "no-cmd-presetscan"))]
const MAX_SCAN_MINUTES: u8 = 60;
/// Minutes at home between two presets of a `PRESETSWEEP`: time to hear a
/// `CANCEL`.
pub const SWEEP_HOME_MINUTES: u8 = 5;

/// Both commands: `CANCEL`, or a scan of the named preset, or of every one.
#[cfg(not(feature = "no-cmd-presetscan"))]
fn start_scan(
    sweep: bool,
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let radio = context.system().board.radio;
    let (first, rest) = first_word(invocation.args);
    if first.eq_ignore_ascii_case("CANCEL") {
        return cancel_scan(context, out);
    }
    let minutes = scan_minutes(if sweep { first } else { rest });
    if !(1..=MAX_SCAN_MINUTES).contains(&minutes) || (first.is_empty() && !sweep) {
        out.write_str(
            "OM: Usage: PRESETSCAN <preset> [1-60 min], PRESETSWEEP [1-60 min] | CANCEL",
        )?;
        return Ok(());
    }
    let preset = if sweep {
        Ok(sweep_preset(radio, 0))
    } else {
        scan_preset(first, context.lora().region, radio)
    };
    let preset = match preset {
        Ok(Some(preset)) => preset,
        Ok(None) => {
            write!(out, "OM: Unknown Preset '{first}'")?;
            return Ok(());
        }
        Err(refusal) => {
            out.write_str(refusal)?;
            return Ok(());
        }
    };
    let mut total = 0;
    if sweep {
        while sweep_preset(radio, usize::from(total)).is_some() {
            total += 1;
        }
    }
    begin_scan(preset, minutes, sweep.then_some(total), context, out)
}

/// The first word of `text`, and the rest.
#[cfg(not(feature = "no-cmd-presetscan"))]
fn first_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    let (first, rest) = text.split_once(' ').unwrap_or((text, ""));
    (first, rest.trim())
}

/// The minutes asked for; 0, which no scan takes, for a wrong number.
#[cfg(not(feature = "no-cmd-presetscan"))]
fn scan_minutes(text: &str) -> u8 {
    if text.is_empty() {
        SCAN_MINUTES
    } else {
        u8::try_from(int(text)).unwrap_or(0)
    }
}

#[cfg(not(feature = "no-cmd-presetscan"))]
fn cancel_scan(context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    out.write_str(if context.cancel_preset_scan() {
        "OM: Preset scan cancelled."
    } else {
        "OM: No preset scan running."
    })?;
    Ok(())
}

/// Sends the radio off and says so, or why not.
#[cfg(not(feature = "no-cmd-presetscan"))]
fn begin_scan(
    preset: ScanPreset,
    minutes: u8,
    total: Option<u8>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let refusal = match context.start_preset_scan(preset, minutes, total) {
        PresetScanStart::Started if total.is_some() => {
            let total = total.unwrap_or(0);
            let all = u32::from(total) * u32::from(minutes + SWEEP_HOME_MINUTES);
            write!(
                    out,
                    "OM: PresetSweep START: {total} presets, {minutes} min each, {SWEEP_HOME_MINUTES} min home between: ~{}h{:02}. Stop with PRESETSWEEP CANCEL while home.",
                    all / 60,
                    all % 60
                )?;
            ""
        }
        PresetScanStart::Started => {
            if preset.name.is_empty() {
                write!(
                    out,
                    "OM: FreqScan {:.3}M/{}k SF{}",
                    crate::fixed::Fixed(preset.freq_mhz),
                    preset.bw,
                    preset.sf
                )?;
            } else {
                write!(out, "OM: PresetScan {}", preset.name)?;
            }
            write!(out, " START. Off the mesh for {minutes} min.")?;
            ""
        }
        PresetScanStart::Busy => "OM: Preset scan already running (CANCEL stops it).",
        PresetScanStart::RadioTaken => "OM: Radio busy (ADS-B or RNode STANDALONE).",
        PresetScanStart::Unsupported => "OM: Preset scan not supported here.",
    };
    out.write_str(refusal)?;
    Ok(())
}

#[cfg(not(feature = "no-cmd-presetscan"))]
fn presetscan(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    start_scan(false, invocation, context, out)
}

/// `PRESETSCAN` on a link given by hand. C++ took a noise snapshot there
/// (Jenny, 2026-12-26: listen like `PRESETSCAN` instead).
#[cfg(not(feature = "no-cmd-presetscan"))]
fn freqscan(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let (mhz, rest) = first_word(invocation.args);
    if mhz.eq_ignore_ascii_case("CANCEL") {
        return cancel_scan(context, out);
    }
    let (khz, rest) = first_word(rest);
    let (sf, minutes) = first_word(rest);
    let mhz = crate::args::parse_decimal(mhz).unwrap_or(0.0) as f32;
    // 31.25 and 62.5 work as well as 31 and 62.
    let khz = crate::args::parse_decimal(khz).unwrap_or(0.0) as i32;
    let sf = if sf.is_empty() { 7 } else { int(sf) };
    let minutes = scan_minutes(minutes);
    if !(100.0..=2500.0).contains(&mhz)
        || !matches!(khz, 31 | 62 | 125 | 200 | 250 | 400 | 500 | 800 | 1000)
        || !(5..=12).contains(&sf)
        || !(1..=MAX_SCAN_MINUTES).contains(&minutes)
    {
        out.write_str(
            "OM: Usage: FREQSCAN <100-2500 MHz> <31|62|125|200|250|400|500|800|1000 kHz> [SF 5-12] [1-60 min] | CANCEL",
        )?;
        return Ok(());
    }
    let link = ScanPreset {
        name: "",
        sf: sf as u8,
        bw: khz as u16,
        // Only for sending: a receiver reads it from each frame's header.
        cr: 5,
        freq_mhz: mhz,
    };
    if let Some(refusal) = link_refusal(context.system().board.radio, &link) {
        out.write_str(refusal)?;
        return Ok(());
    }
    begin_scan(link, minutes, None, context, out)
}

#[cfg(not(feature = "no-cmd-presetscan"))]
fn presetsweep(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    start_scan(true, invocation, context, out)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Signature;

    fn run(context: &mut TestContext, line: &str) -> String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        response
            .messages(Signature::Verified)
            .iter()
            .map(|m| m.as_str())
            .collect::<std::vec::Vec<_>>()
            .join("|")
    }

    #[test]
    fn rssilog_lists_newest_first() {
        let mut context = TestContext::default();
        for i in 0..3u8 {
            context.signal_log.push(SignalEntry {
                from: 0x9a66_932d + u32::from(i),
                rssi: -40 - i as i8,
                snr: 10.5,
                hop_start: 3,
                hop_limit: 3 - i,
                relay: 0x2d,
                age_secs: u32::from(i) * 7,
            });
        }
        assert_eq!(
            run(&mut context, "/nexus-local PL 2"),
            "🟢 OM: Paging RSSILOG (2 entries) to mesh...|P1: OM RSSI Log:\n932d,0/3,-40,10.5,2d,0s\n932e,1/3,-41,10.5,2d,7s\n"
        );
        assert!(run(&mut context, "/nexus-local RSSILOG 99")
            .starts_with("🟢 OM: Paging RSSILOG (3 entries)"));
        assert!(run(&mut context, "/nexus-local RSSILOG -4")
            .starts_with("🟢 OM: Paging RSSILOG (0 entries)"));
    }

    #[test]
    fn sigstats_and_lcs() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local SS"),
            "🟢 OM SIG-STATS:\nTotal Wire: 0\nPrivate: 0 (0%)\nKnown/Dec: 0 (0%)\nNoise Floor: -97 dBm"
        );
        assert_eq!(run(&mut context, "/nexus-local LCS"), "🟢 OM LCS: no radio");
        context.chip_states = Some([0; 8]);
        assert_eq!(
            run(&mut context, "/nexus-local LCS"),
            "🟢 OM LCS: no samples yet"
        );
        context.chip_states = Some([3, 990, 7, 0, 0, 0, 0, 0]);
        assert_eq!(
            run(&mut context, "/nexus-local LORACHIPSTATS"),
            "🟢 OM LCS: n=1000 (~0d)\nTX 0.3% (3)\nRX 99.0% (990)\nSTBY 0.7% (7)\nFS 0.0% (0)\nSLP 0.0% (0)\nBUSY 0.0% (0)\nERR 0.0% (0)\nUNK 0.0% (0)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local LCS reset"),
            "🟢 OM LCS: counters reset"
        );
        assert_eq!(context.chip_states, Some([0; 8]));
    }

    #[test]
    fn scans_start_or_refuse() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local NETSCAN"),
            "🟢 OM: NETSCAN started. Collecting for 60s..."
        );
        assert_eq!(run(&mut context, "/nexus-local CLIENTSCAN 30"), "");
        assert_eq!(context.sent[0], "CLIENTSCAN 30: OM: CLIENTSCAN Start (30s)");
        assert_eq!(
            run(&mut context, "/nexus-local CLIENTSCAN 0"),
            "🟢 OM: Invalid ClientScan duration (1-600s)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local NOISE"),
            "🟢 OM: Noise snapshot started..."
        );
        context.scan_result = ScanStart::Busy(42);
        assert_eq!(
            run(&mut context, "/nexus-local NETSCAN"),
            "🟢 OM: Scan already in progress (42s left)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local CLIENTSCAN"),
            "🟢 OM: ClientScan in progress (42s left)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local NOISE"),
            "🟢 OM: Noise sampling already in progress."
        );
    }

    #[cfg(not(feature = "no-cmd-presetscan"))]
    #[test]
    fn a_sweep_takes_every_link_once() {
        let names = |radio: &str| {
            (0..)
                .map_while(|index| sweep_preset(radio, index))
                .collect::<std::vec::Vec<_>>()
        };
        let sub_ghz = names("SX1262");
        assert_eq!(sub_ghz.len(), 38);
        assert!(sub_ghz.iter().all(|preset| preset.freq_mhz < 1_000.0));
        assert_eq!(names("LR2021").len(), 52);
        assert!(sub_ghz.iter().any(|preset| preset.name == "SFNARROW"));
        assert!(sub_ghz.iter().all(|preset| preset.name.len() > 3));
        for (at, preset) in sub_ghz.iter().enumerate() {
            assert!(!sub_ghz[..at].iter().any(|earlier| {
                (earlier.sf, earlier.bw, earlier.freq_mhz.to_bits())
                    == (preset.sf, preset.bw, preset.freq_mhz.to_bits())
            }));
        }
    }

    #[cfg(not(feature = "no-cmd-presetscan"))]
    #[test]
    fn preset_scan_checks_its_arguments_and_who_asks() {
        let mut context = TestContext::default();
        for (text, answer) in [
            ("PRESETSCAN", "OM: Usage: PRESETSCAN"),
            ("PRESETSCAN NOPE", "OM: Unknown Preset 'NOPE'"),
            ("PRESETSCAN SFNARROW 0", "OM: Usage: PRESETSCAN"),
            ("PRESETSCAN SFNARROW 61", "OM: Usage: PRESETSCAN"),
            ("PRESETSCAN CANCEL", "OM: No preset scan running."),
            ("PRESETSWEEP cancel", "OM: No preset scan running."),
            ("PRESETSWEEP x", "OM: Usage: PRESETSCAN"),
            (
                "PRESETSCAN SFNARROW",
                "OM: PresetScan SFNARROW START. Off the mesh for 5 min.",
            ),
            ("FREQSCAN", "OM: Usage: FREQSCAN"),
            ("FREQSCAN 872", "OM: Usage: FREQSCAN"),
            ("FREQSCAN 872 300", "OM: Usage: FREQSCAN"),
            ("FREQSCAN 872 500 4", "OM: Usage: FREQSCAN"),
            ("FREQSCAN 872 500 7 61", "OM: Usage: FREQSCAN"),
            ("FREQSCAN cancel", "OM: No preset scan running."),
        ] {
            let reply = run(&mut context, &std::format!("/nexus-local {text}"));
            assert!(reply.contains(answer), "{text}: {reply}");
        }
        for spec in [&PRESETSCAN, &PRESETSWEEP, &FREQSCAN] {
            assert!(!spec.scope.permits(Origin::Mesh, false));
            assert!(spec.scope.permits(Origin::Mesh, true));
        }
    }

    #[cfg(not(feature = "no-cmd-presetscan"))]
    #[test]
    fn freqscan_listens_on_any_link() {
        let mut context = TestContext::default();
        context.system.board.radio = "LR2021";
        assert_eq!(
            run(&mut context, "/nexus-local FREQSCAN 872.000 1000"),
            "🟢 OM: FreqScan 872.000M/1000k SF7 START. Off the mesh for 5 min."
        );
        assert_eq!(context.sent[0], "SCAN  872 1000 SF7 5m None");
        run(&mut context, "/nexus-local FREQSCAN 869.618 62.5  12  1");
        assert_eq!(context.sent[1], "SCAN  869.618 62 SF12 1m None");
        run(&mut context, "/nexus-local FREQSCAN 2450 800 9");
        assert_eq!(context.sent[2], "SCAN  2450 800 SF9 5m None");
        context.system.board.radio = "SX1262";
        for (text, answer) in [("872 1000", "need an LR2021"), ("2450 800", "single-band")] {
            let reply = run(&mut context, &std::format!("/nexus-local FREQSCAN {text}"));
            assert!(reply.contains(answer), "{reply}");
        }
        assert_eq!(context.sent.len(), 3);
        context.scan_result = ScanStart::Busy(1);
        assert!(run(&mut context, "/nexus-local FREQSCAN 868 125").contains("already running"));
    }
}
