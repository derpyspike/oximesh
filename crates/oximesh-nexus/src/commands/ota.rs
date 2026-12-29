// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! ESP32 firmware updates: `WIFIOTA`, `OTAMODE` and `ROLLBACK`.
//!
//! `WIFIOTA` reports the `app1` slot as C++ does, plus two OxiMesh lines (the
//! update mode and the running slot). `OTAMODE` and `ROLLBACK` are OxiMesh
//! only: C++ always updates through the loader.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
#[cfg(any(test, feature = "app-slots"))]
use crate::context::{AppSlot, OtaMode};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// The three commands on a board without app slots (nRF52): one answer, and
/// none of their report in the image.
#[cfg(not(feature = "app-slots"))]
pub const NO_SLOTS: CommandSpec = CommandSpec {
    names: &["WIFIOTA", "OTA", "OTAINFO", "OTAMODE", "ROLLBACK"],
    usage: help_text!("WIFIOTA"),
    summary: help_text!("ESP32 only"),
    category: Category::System,
    scope: Scope::Any,
    run: no_slots,
};

#[cfg(not(feature = "app-slots"))]
fn no_slots(
    _invocation: &Invocation<'_>,
    _context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    write!(out, "OM WIFIOTA:\nOnly available on ESP32")?;
    Ok(())
}

/// `WIFIOTA` / `OTA` / `OTAINFO`.
#[cfg(any(test, feature = "app-slots"))]
pub const WIFIOTA: CommandSpec = CommandSpec {
    names: &["WIFIOTA", "OTA", "OTAINFO"],
    usage: help_text!("WIFIOTA"),
    summary: help_text!("ESP32 OTA loader info, update mode and running slot"),
    category: Category::System,
    scope: Scope::Any,
    run: wifiota,
};

/// `OTAMODE`.
#[cfg(any(test, feature = "app-slots"))]
pub const OTAMODE: CommandSpec = CommandSpec {
    names: &["OTAMODE"],
    usage: help_text!("OTAMODE [MT|AB]"),
    summary: help_text!("Show or set how updates are taken: OTA loader (MT) or A/B slots"),
    category: Category::System,
    scope: Scope::Any,
    run: otamode,
};

/// `ROLLBACK`.
#[cfg(any(test, feature = "app-slots"))]
pub const ROLLBACK: CommandSpec = CommandSpec {
    names: &["ROLLBACK"],
    usage: help_text!("ROLLBACK"),
    summary: help_text!("Boot the firmware in the other app slot"),
    category: Category::System,
    scope: Scope::Any,
    run: rollback,
};

/// `OXIOTA`.
#[cfg(feature = "radio-ota")]
pub const OXIOTA: CommandSpec = CommandSpec {
    names: &["OXIOTA"],
    usage: help_text!("OXIOTA [OFFER [ch]|QUERY [ch]|STOP]"),
    summary: help_text!(
        "Updates in checked blocks: status, offer to or ask radio neighbours, stop"
    ),
    category: Category::System,
    scope: Scope::Any,
    run: ota,
};

#[cfg(feature = "radio-ota")]
fn ota(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    write!(out, "OM OXIOTA: ")?;
    if !context.radio_ota(invocation.args.trim(), out) {
        write!(out, "usage: OXIOTA [OFFER [ch]|QUERY [ch]|STOP]")?;
    }
    Ok(())
}

#[cfg(any(test, feature = "app-slots"))]
fn wifiota(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(status) = context.ota_status() else {
        write!(out, "OM WIFIOTA:\nOnly available on ESP32")?;
        return Ok(());
    };
    write!(out, "OM: Paging WiFiOTA info...")?;
    out.start_report("WiFiOTA Info");
    let report = out.report();
    let slot = &status.app1;
    match &slot.app {
        None => write!(
            report,
            "  Partition: 0x{:x} (size {})\n  Available: error\n  OTA partition present but app descriptor unreadable\n  (corrupt? wrong firmware type?)",
            slot.address, slot.size
        )?,
        Some(app) => {
            let kind = match app.project.as_str() {
                "MeshtasticOTA" => "Combined BLE+WiFi (since fw 2.7.18)",
                "MeshtasticOTA-BLE" => "BLE-only",
                "MeshtasticOTA-WiFi" => "WiFi-only",
                _ => "Unknown",
            };
            write!(
                report,
                "  Partition: 0x{:x} (size {})\n  Available: yes\n  Kind:      {kind}\n  Project:   {}\n  Version:   {}\n  Built:     {}\n  IDF:       {}\n  SHA256:    ",
                slot.address, slot.size, app.project, app.version, app.time, app.idf
            )?;
            for byte in &app.elf_sha256[..16] {
                write!(report, "{byte:02x}")?;
            }
            write!(report, "... (first 16/32 bytes)")?;
        }
    }
    let mode = match status.mode {
        OtaMode::Loader => "MT",
        OtaMode::AB => "A/B",
    };
    let booted = if status.app1.booted { "app1" } else { "app0" };
    write!(report, "\n  Mode:      {mode}\n  Booted:    {booted}")?;
    Ok(())
}

#[cfg(any(test, feature = "app-slots"))]
fn otamode(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let wanted = invocation.args.trim();
    let mode = if wanted.eq_ignore_ascii_case("AB") || wanted.eq_ignore_ascii_case("A/B") {
        OtaMode::AB
    } else if wanted.eq_ignore_ascii_case("MT") {
        OtaMode::Loader
    } else if wanted.is_empty() {
        match context.ota_status() {
            Some(status) if status.mode == OtaMode::AB => write!(out, "OM OTAMODE: A/B")?,
            Some(_) => write!(out, "OM OTAMODE: MT")?,
            None => write!(out, "OM OTAMODE:\nOnly available on ESP32")?,
        }
        return Ok(());
    } else {
        return Err(CommandError::Usage);
    };
    match context.set_ota_mode(mode) {
        Ok(()) if mode == OtaMode::AB => {
            write!(out, "OM OTAMODE: A/B - updates go to the other slot")?
        }
        Ok(()) => write!(out, "OM OTAMODE: MT - updates reboot into the OTA loader")?,
        Err(error) => write!(out, "OM: OTAMODE Error - {error}")?,
    }
    Ok(())
}

#[cfg(any(test, feature = "app-slots"))]
fn rollback(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let target = context.ota_status().map(|status| {
        if status.app0.booted {
            ("app1", status.app1)
        } else {
            ("app0", status.app0)
        }
    });
    match context.rollback() {
        Ok(()) => {
            let (label, slot) = target.unwrap_or(("other slot", AppSlot::default()));
            write!(out, "OM ROLLBACK: booting {label}")?;
            if let Some(app) = slot.app {
                write!(out, " ({} {})", app.project, app.version)?;
            }
            write!(out, " in 2s")?;
        }
        Err(error) => write!(out, "OM: ROLLBACK Error - {error}")?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use heapless::String;

    use super::*;
    use crate::context::{AppDescriptor, OtaStatus, TestContext};
    use crate::invocation::parse;

    fn run(spec: CommandSpec, line: &str, context: &mut TestContext) -> Response {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = spec.answer(&invocation, context, &mut response);
        response
    }

    fn app(project: &str, version: &str) -> AppDescriptor {
        AppDescriptor {
            project: String::try_from(project).unwrap(),
            version: String::try_from(version).unwrap(),
            time: String::try_from("17:50:55").unwrap(),
            idf: String::try_from("5.5.0").unwrap(),
            elf_sha256: [0xab; 32],
        }
    }

    fn esp32() -> TestContext {
        TestContext {
            ota: Some(OtaStatus {
                mode: OtaMode::Loader,
                app0: AppSlot {
                    address: 0x10000,
                    size: 0x33_0000,
                    booted: true,
                    app: Some(app("oximesh-fw-esp32s3", "0.1.0")),
                },
                app1: AppSlot {
                    address: 0x34_0000,
                    size: 0x33_0000,
                    booted: false,
                    app: Some(app("MeshtasticOTA", "1.0.2")),
                },
            }),
            ..TestContext::default()
        }
    }

    #[test]
    fn wifiota_reports_the_loader_like_cpp() {
        let response = run(WIFIOTA, "/nexus-local WIFIOTA", &mut esp32());
        assert_eq!(response.reply(), "OM: Paging WiFiOTA info...");
        assert_eq!(
            response.report_text(),
            "OM WiFiOTA Info:\n  Partition: 0x340000 (size 3342336)\n  Available: yes\n  Kind:      Combined BLE+WiFi (since fw 2.7.18)\n  Project:   MeshtasticOTA\n  Version:   1.0.2\n  Built:     17:50:55\n  IDF:       5.5.0\n  SHA256:    abababababababababababababababab... (first 16/32 bytes)\n  Mode:      MT\n  Booted:    app0"
        );
    }

    #[test]
    fn wifiota_without_slots_says_esp32_only() {
        let response = run(WIFIOTA, "/nexus-local OTA", &mut TestContext::default());
        assert_eq!(response.reply(), "OM WIFIOTA:\nOnly available on ESP32");
    }

    #[test]
    fn otamode_shows_and_switches() {
        let mut context = esp32();
        assert_eq!(
            run(OTAMODE, "/nexus-local OTAMODE", &mut context).reply(),
            "OM OTAMODE: MT"
        );
        assert_eq!(
            run(OTAMODE, "/nexus-local OTAMODE ab", &mut context).reply(),
            "OM OTAMODE: A/B - updates go to the other slot"
        );
        assert_eq!(
            run(OTAMODE, "/nexus-local OTAMODE", &mut context).reply(),
            "OM OTAMODE: A/B"
        );
        assert_eq!(
            run(OTAMODE, "/nexus-local OTAMODE x", &mut context).reply(),
            "OM: Usage: OTAMODE [MT|AB]"
        );
    }

    #[test]
    fn rollback_names_the_other_slot() {
        let mut context = esp32();
        assert_eq!(
            run(ROLLBACK, "/nexus-local ROLLBACK", &mut context).reply(),
            "OM ROLLBACK: booting app1 (MeshtasticOTA 1.0.2) in 2s"
        );
        assert!(context.rolled_back);
    }
}
