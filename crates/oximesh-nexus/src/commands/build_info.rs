// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Hardware and build information.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};

use crate::context::{McuFacts, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `HW`.
pub const HW: CommandSpec = CommandSpec {
    names: &["HW"],
    usage: help_text!("HW"),
    summary: help_text!("Board, MCU and radio chip"),
    category: Category::System,
    scope: Scope::Any,
    run: hw,
};

/// `MCUINFO` / `MCU`.
pub const MCUINFO: CommandSpec = CommandSpec {
    names: &["MCUINFO", "MCU"],
    usage: help_text!("MCUINFO"),
    summary: help_text!("MCU identity, device id, heap and uptime"),
    category: Category::System,
    scope: Scope::Any,
    run: mcuinfo,
};

/// `COMPILATION` / `COMP`.
pub const COMPILATION: CommandSpec = CommandSpec {
    names: &["COMPILATION", "COMP"],
    usage: help_text!("COMPILATION"),
    summary: help_text!("Firmware build target and version"),
    category: Category::Help,
    scope: Scope::Any,
    run: compilation,
};

fn hw(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let board = context.system().board;
    writeln!(out, "OM HW:")?;
    writeln!(out, "Board: {}", board.env)?;
    writeln!(out, "MCU: {}", board.mcu)?;
    let clock = if board.radio_tcxo { "TCXO" } else { "XTAL" };
    writeln!(out, "Radio: {} ({clock})", board.radio)?;
    Ok(())
}

fn mcuinfo(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // As C++: a short reply, the body paged as "MCU Info".
    out.line("OM: Paging MCU info...")?;
    out.start_report("MCU Info");
    let info = context.system();
    let facts = context.mcu_facts();
    let cpu_mhz = context.cpu().map(|cpu| cpu.mhz);
    let rng = context.random_sample();
    write_mcu_info(out.report(), &info, facts, cpu_mhz, rng)?;
    Ok(())
}

/// C++ `formatMCUInfo` for the platform `facts` describe.
fn write_mcu_info(
    out: &mut impl core::fmt::Write,
    info: &crate::context::SystemInfo,
    facts: Option<McuFacts>,
    cpu_mhz: Option<u16>,
    rng: u32,
) -> core::fmt::Result {
    let boot = info.boot_reason.unwrap_or("UNKNOWN");
    let min_ever = info.heap_total.saturating_sub(info.heap_high_water);
    match facts {
        Some(McuFacts::Esp32 {
            model,
            cores,
            features,
            flash_bytes,
            sdk,
            mac,
        }) => {
            writeln!(out, "  Platform:  {model} ({cores} cores)")?;
            writeln!(out, "  Features:  {features}")?;
            writeln!(out, "  Flash:     {} MB", flash_bytes / (1024 * 1024))?;
            writeln!(out, "  IDF:       {sdk}")?;
            writeln!(out, "  CPU:       {} MHz", cpu_mhz.unwrap_or(0))?;
            // One heap here, so the 8-bit-capable minimum is the same one.
            writeln!(
                out,
                "  Heap:      {} B free (min-ever {min_ever}, min 8-bit-cap {min_ever})",
                info.heap_free
            )?;
            write!(out, "  DieTemp:   ")?;
            write_die_temp(out, info.cpu_temp_tenths)?;
            writeln!(out, "  Boot:      {boot}")?;
            writeln!(
                out,
                "  MAC:       {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
            )?;
            writeln!(out, "  RNG:       0x{rng:08X}")?;
            write!(out, "  Up-time:   ")?;
            write_mcu_uptime(out, info.uptime_secs)
        }
        Some(McuFacts::Nrf52 {
            part,
            variant,
            package,
            ram_kb,
            flash_kb,
            device_id,
            uicr_bl,
            uicr_mbr,
        }) => {
            // C++ decodes all three wrongly (`nRF5228`, `0DAA`, raw bytes):
            // PART is the number in hex, VARIANT ASCII most significant byte
            // first, PACKAGE a code.
            write!(out, "  Platform:  ")?;
            if part == u32::MAX {
                write!(out, "Unknown")?;
            } else {
                write!(out, "nRF{part:x}")?;
            }
            if let Some(variant) = ascii4(variant) {
                write!(out, " {variant}")?;
            }
            write!(out, " / ")?;
            match package {
                0x2000 => write!(out, "QF")?,
                0x2004 => write!(out, "QI")?,
                0x2005 => write!(out, "CK")?,
                u32::MAX | 0 => write!(out, "?")?,
                other => write!(out, "0x{other:X}")?,
            }
            writeln!(out, " / {ram_kb} KB RAM / {flash_kb} KB Flash")?;
            // C++ shows the largest free block; the Rust heap reports none,
            // so its low-water mark stands in.
            writeln!(
                out,
                "  Heap:       {} B free, min-ever {min_ever} B",
                info.heap_free
            )?;
            write!(out, "  DieTemp:    ")?;
            write_die_temp(out, info.cpu_temp_tenths)?;
            writeln!(out, "  Boot:       {boot}")?;
            writeln!(
                out,
                "  DeviceID:   !{:08X} {:08X}",
                device_id[1], device_id[0]
            )?;
            writeln!(out, "  UICR BL:    0x{uicr_bl:08X}")?;
            writeln!(out, "  UICR MBR:   0x{uicr_mbr:08X}")?;
            write!(out, "  Up-time:    ")?;
            write_mcu_uptime(out, info.uptime_secs)
        }
        // A board that reported no chip facts.
        None => {
            writeln!(out, "  Platform:  {}", info.board.mcu)?;
            writeln!(
                out,
                "  Heap:      {} B free (min-ever {min_ever})",
                info.heap_free
            )?;
            writeln!(out, "  Boot:      {boot}")?;
            write!(out, "  Up-time:   ")?;
            write_mcu_uptime(out, info.uptime_secs)
        }
    }
}

fn write_die_temp(out: &mut impl core::fmt::Write, tenths: Option<i16>) -> core::fmt::Result {
    match tenths {
        Some(tenths) => {
            let sign = if tenths < 0 { "-" } else { "" };
            let abs = tenths.unsigned_abs();
            writeln!(out, "{sign}{}.{}C", abs / 10, abs % 10)
        }
        None => writeln!(out, "n/a"),
    }
}

/// C++ `writeUptime`: `Dd HHh MMm SSs` from one day on, else `Hh MMm SSs`.
fn write_mcu_uptime(out: &mut impl core::fmt::Write, secs: u32) -> core::fmt::Result {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (hours, minutes, seconds) = (rest / 3600, rest % 3600 / 60, rest % 60);
    if days > 0 {
        write!(out, "{days}d {hours:02}h {minutes:02}m {seconds:02}s")
    } else {
        write!(out, "{hours}h {minutes:02}m {seconds:02}s")
    }
}

/// A FICR code of four ASCII bytes, most significant first (`AAD0` is
/// 0x41414430); `None` when unset.
fn ascii4(raw: u32) -> Option<heapless::String<4>> {
    if raw == 0 || raw == u32::MAX {
        return None;
    }
    let mut text = heapless::String::new();
    for byte in raw.to_be_bytes() {
        let _ = text.push(char::from(byte));
    }
    Some(text)
}

fn compilation(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let info = context.system();
    writeln!(out, "OM COMPILATION:")?;
    writeln!(out, "Ver: {}", info.firmware_version)?;
    // A release's version names no commit (not in C++, whose version
    // always carries it).
    if !info.firmware_version.ends_with(info.commit) {
        writeln!(out, "Commit: {}", info.commit)?;
    }
    writeln!(out, "Tgt: {} ({})", info.board.env, info.board.arch)?;
    // C++ prints its APP_REPO build variable here; OxiMesh names the project
    // rather than sending a private git remote over the mesh.
    writeln!(out, "Repo: OxiMesh")?;
    writeln!(out, "Built: {}", info.board.build_date)?;
    // C++ joins its optional build features with '+' (JENTAG, ADV); ours
    // are the cargo features this image was built with.
    out.start_report("Flags");
    let mut before = "";
    for (_, name) in info.board.flags.iter().filter(|(on, _)| *on) {
        write!(out.report(), "{before}{name}")?;
        before = "+";
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{COMPILATION, HW, MCUINFO};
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
        spec.answer(&invocation, context, &mut response).unwrap();
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn hw_and_mcuinfo_report_board_details() {
        let mut context = TestContext::default();
        // Layout of C++ `HW` on a Heltec V3 (Phantump, 2.8.202).
        let text = run(HW, "/nexus-local HW", &mut context);
        assert_eq!(
            text,
            "OM HW:\nBoard: heltec-v3\nMCU: ESP32\nRadio: SX1262 (TCXO)\n"
        );

        let invocation = parse("/nexus-local MCUINFO").unwrap();
        let mut response = Response::new();
        MCUINFO
            .answer(&invocation, &mut context, &mut response)
            .unwrap();
        assert_eq!(response.reply(), "OM: Paging MCU info...\n");
        assert!(response
            .report_text()
            .starts_with("OM MCU Info:\n  Platform:  ESP32\n"));
    }

    #[test]
    fn mcuinfo_matches_cpp_on_esp32_and_nrf52() {
        use super::{write_mcu_info, McuFacts};
        let mut info = TestContext::default().system.clone();
        // Phantump (C++ V3) on 2026-11-29: heap 62728 free, min-ever 40152.
        info.heap_total = 100_000;
        info.heap_high_water = 100_000 - 40_152;
        info.heap_free = 62_728;
        info.cpu_temp_tenths = Some(513);
        info.boot_reason = Some("POWER_ON");
        info.uptime_secs = 3 * 3600 + 49 * 60 + 35;
        let esp = McuFacts::Esp32 {
            model: "ESP32-S3",
            cores: 2,
            features: "WiFi,BLE",
            flash_bytes: 8 * 1024 * 1024,
            sdk: "none (Rust, esp-hal 1.2)",
            mac: [0x10, 0x51, 0xdb, 0x29, 0x6c, 0x84],
        };
        let mut text = heapless::String::<512>::new();
        write_mcu_info(&mut text, &info, Some(esp), Some(240), 0xE967_9A92).unwrap();
        // The C++ capture, apart from IDF (no ESP-IDF here) and the MAC
        // (C++ prints "n/a (sdk missing)").
        assert_eq!(
            text,
            "  Platform:  ESP32-S3 (2 cores)\n  Features:  WiFi,BLE\n  Flash:     8 MB\n\
             \x20 IDF:       none (Rust, esp-hal 1.2)\n  CPU:       240 MHz\n\
             \x20 Heap:      62728 B free (min-ever 40152, min 8-bit-cap 40152)\n\
             \x20 DieTemp:   51.3C\n  Boot:      POWER_ON\n  MAC:       10:51:db:29:6c:84\n\
             \x20 RNG:       0xE9679A92\n  Up-time:   3h 49m 35s"
        );

        let nrf = McuFacts::Nrf52 {
            part: 0x0005_2840,
            variant: 0x4141_4430,
            package: 0x2004,
            ram_kb: 256,
            flash_kb: 1024,
            device_id: [0x1122_3344, 0x5566_7788],
            uicr_bl: 0x000F_4000,
            uicr_mbr: 0x000F_E000,
        };
        info.uptime_secs = 86_400 + 61;
        let mut text = heapless::String::<512>::new();
        write_mcu_info(&mut text, &info, Some(nrf), None, 0).unwrap();
        // Values as an nRF52840 QIAA reports them.
        assert!(text.starts_with("  Platform:  nRF52840 AAD0 / QI / 256 KB RAM / 1024 KB Flash\n"));
        assert!(text.contains("  DeviceID:   !55667788 11223344\n"));
        assert!(text.contains("  UICR BL:    0x000F4000\n"));
        assert!(text.ends_with("  Up-time:    1d 00h 01m 01s"));
    }

    #[test]
    fn compilation_reports_version_and_target() {
        let mut context = TestContext::default();
        let text = run(COMPILATION, "/nexus-local COMPILATION", &mut context);
        assert_eq!(
            text,
            "OM COMPILATION:\nVer: 2.8.3-Oxi_7bddacf\nTgt: heltec-v3 (esp32)\nRepo: OxiMesh\nBuilt: 2026-11-27\n"
        );
        let mut response = Response::new();
        let line = parse("/nexus-local COMP").unwrap();
        (COMPILATION.run)(&line, &mut context, &mut response).unwrap();
        assert_eq!(response.report_text(), "OM Flags:\nWIFI+OXICORE");
    }

    #[test]
    fn a_release_names_its_commit_too() {
        let mut context = TestContext::default();
        context.system.firmware_version = "2.8.3-Oxi_0.2.0";
        let text = run(COMPILATION, "/nexus-local COMPILATION", &mut context);
        assert!(
            text.starts_with("OM COMPILATION:\nVer: 2.8.3-Oxi_0.2.0\nCommit: 7bddacf\nTgt: "),
            "{text}"
        );
    }
}
