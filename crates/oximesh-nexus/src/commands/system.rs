// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Identity, health and memory commands.

use core::fmt::Write as _;

use crate::args::Args;
use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::{role_name, write_uptime_line};
use crate::context::{CpuInfo, CpuSetError, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `INFO`.
pub const INFO: CommandSpec = CommandSpec {
    names: &["INFO"],
    usage: help_text!("INFO"),
    summary: help_text!("Node identity, firmware version, hardware and role"),
    category: Category::System,
    scope: Scope::Any,
    run: info,
};

/// `VERSION`.
pub const VERSION: CommandSpec = CommandSpec {
    names: &["VERSION", "V"],
    usage: help_text!("VERSION"),
    summary: help_text!("Firmware version string"),
    category: Category::System,
    scope: Scope::Any,
    run: version,
};

/// `SYS`.
pub const SYS: CommandSpec = CommandSpec {
    names: &["SYS"],
    usage: help_text!("SYS"),
    summary: help_text!("System health: chip temperature, heap and uptime"),
    category: Category::System,
    scope: Scope::Any,
    run: sys,
};

/// `UPTIME`.
pub const UPTIME: CommandSpec = CommandSpec {
    names: &["UPTIME", "UP"],
    usage: help_text!("UPTIME"),
    summary: help_text!("Time since boot"),
    category: Category::System,
    scope: Scope::Any,
    run: uptime,
};

/// `ROLE`.
pub const ROLE: CommandSpec = CommandSpec {
    names: &["ROLE"],
    usage: help_text!("ROLE"),
    summary: help_text!("Active device role"),
    category: Category::System,
    scope: Scope::Any,
    run: role,
};

/// `HEAP`.
pub const HEAP: CommandSpec = CommandSpec {
    names: &["HEAP"],
    usage: help_text!("HEAP"),
    summary: help_text!("Heap usage and free bytes"),
    category: Category::System,
    scope: Scope::Any,
    run: heap,
};

/// `RAM` / `MEM`.
pub const RAM: CommandSpec = CommandSpec {
    names: &["RAM", "MEM"],
    usage: help_text!("RAM"),
    summary: help_text!("Heap, static RAM and free stack at its high-water mark"),
    category: Category::System,
    scope: Scope::Any,
    run: ram,
};

/// C++ layout. Differences: `MB` (largest free block) is followed by the
/// smallest value measured since boot, and is `--` where the platform cannot
/// measure it; `NEXUS bss` is all static RAM rather than one module's; the
/// stack line is the main stack, free at its deepest use since boot, in
/// 4-byte words.
fn ram(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let info = context.system();
    let ram = context.ram();
    let stack_free_words = ram.stack_total.saturating_sub(ram.stack_used) / 4;
    write!(
        out,
        "HEAP U:{} F:{} T:{} ",
        info.heap_used, info.heap_free, info.heap_total
    )?;
    match ram.heap_largest {
        Some((now, low)) => writeln!(out, "MB:{now} (min {low})")?,
        None => writeln!(out, "MB:--")?,
    }
    // C++: "PSRAM U:.. F:.. T:.." when the board has it.
    if ram.psram_total > 0 {
        writeln!(
            out,
            "PSRAM U:{} F:{} T:{}",
            ram.psram_used,
            ram.psram_total.saturating_sub(ram.psram_used),
            ram.psram_total
        )?;
    } else {
        writeln!(out, "PSRAM n/a")?;
    }
    write!(
        out,
        "NEXUS bss:{}\nSTACK main free:{} words",
        ram.static_used, stack_free_words
    )?;
    Ok(())
}

/// The usage of `CPU`, for its replies too.
const CPU_USAGE: &str = "CPU [80|160|240]";

/// `CPU`. OxiMesh-only: the C++ oracle has no CPU command; upstream only
/// switches the clock internally (`sleep.cpp` `setCPUFast`).
pub const CPU: CommandSpec = CommandSpec {
    names: &["CPU", "CPUFREQ"],
    usage: help_text!(CPU_USAGE),
    summary: help_text!("Show or set the CPU clock (SAVE keeps it)"),
    category: Category::System,
    scope: Scope::Any,
    run: cpu,
};

/// `FAULTS`. OxiMesh-only: what is broken and why. A failing radio,
/// storage or sensor degrades the node instead of taking it down; this
/// says which.
pub const FAULTS: CommandSpec = CommandSpec {
    names: &["FAULTS", "HEALTH"],
    usage: help_text!("FAULTS"),
    summary: help_text!("Show subsystems that are degraded or failed"),
    category: Category::System,
    scope: Scope::Any,
    run: faults,
};

fn faults(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let faults = context.faults();
    if faults.is_empty() {
        write!(out, "OM FAULTS: none, all subsystems ok")?;
        return Ok(());
    }
    write!(out, "OM FAULTS:")?;
    for fault in &faults {
        write!(
            out,
            "\n{}: {} {}",
            fault.subsystem, fault.health, fault.note
        )?;
    }
    Ok(())
}

/// `FSFORMAT`. OxiMesh-only: erases and formats a preference partition that
/// cannot be read (the node then runs on RAM defaults and never wipes it on
/// its own). Refused while storage reads fine; needs `CONFIRM`.
pub const FSFORMAT: CommandSpec = CommandSpec {
    names: &["FSFORMAT"],
    usage: help_text!("FSFORMAT CONFIRM"),
    summary: help_text!("Erase and format unreadable storage on the next boot"),
    category: Category::System,
    scope: Scope::Targeted,
    run: fsformat,
};

fn fsformat(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !context.storage_unreadable() {
        write!(
            out,
            "OM FSFORMAT: storage is readable, nothing to format\n\
             (a factory reset clears settings without erasing)"
        )?;
        return Ok(());
    }
    let mut args = Args::new(invocation.args);
    let confirmed = args
        .next_token()
        .is_some_and(|token| token.eq_ignore_ascii_case("CONFIRM"));
    if !confirmed || !args.is_empty() {
        write!(
            out,
            "OM FSFORMAT: storage is unreadable; the node runs on RAM defaults\n\
             This ERASES the prefs partition (keys, settings, nodes).\n\
             Back it up first if it matters. Then: FSFORMAT CONFIRM"
        )?;
        return Ok(());
    }
    match context.format_storage() {
        Ok(()) => write!(out, "OM FSFORMAT: erasing and formatting, rebooting")?,
        Err(reason) => write!(out, "OM FSFORMAT: not started: {reason}")?,
    }
    Ok(())
}

/// `AUTOFORMAT`. OxiMesh-only: `FSFORMAT CONFIRM` without the user, for a
/// filesystem that does not mount at all. ON (the default) formats it at
/// boot and takes config, channels and identity from the Oxi Backup where
/// that has them; OFF leaves it untouched for `FSFORMAT CONFIRM`. (A
/// filesystem that still partly reads is always rescued, whatever this
/// says.) Lives in the Oxi vault: `/nexus SAVE` keeps it, and
/// `OXIBACKUP NOW` copies it to the backup page, where a node whose
/// filesystem broke still finds it.
pub const AUTOFORMAT: CommandSpec = CommandSpec {
    names: &["AUTOFORMAT"],
    usage: help_text!("AUTOFORMAT [ON|OFF]"),
    summary: help_text!("Format unreadable storage at boot (default ON)"),
    category: Category::System,
    scope: Scope::Any,
    run: autoformat,
};

fn autoformat(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut args = Args::new(invocation.args);
    let on = match args.next_token() {
        None => {
            let state = if context.autoformat() { "ON" } else { "OFF" };
            write!(out, "OM AUTOFORMAT: {state}")?;
            return Ok(());
        }
        Some(token) if token.eq_ignore_ascii_case("ON") => true,
        Some(token) if token.eq_ignore_ascii_case("OFF") => false,
        Some(_) => {
            write!(out, "OM AUTOFORMAT: ON or OFF")?;
            return Ok(());
        }
    };
    context.set_autoformat(on);
    write!(
        out,
        "OM AUTOFORMAT: {} (run /nexus SAVE to keep it, OXIBACKUP NOW to back it up)",
        if on { "ON" } else { "OFF" }
    )?;
    Ok(())
}

/// The usage of `OXIBACKUP`, for its replies too.
const OXIBACKUP_USAGE: &str = "OXIBACKUP [NOW|RESTORE [CONFIRM]]";

/// `OXIBACKUP` (alias `NBACKUP`). OxiMesh-only: the identity and settings
/// backup in its own flash page (keys, node number, owner, role, LoRa,
/// channels, BLE bonds, Oxi and Nexus vaults), kept outside the filesystem.
pub const OXIBACKUP: CommandSpec = CommandSpec {
    names: &["OXIBACKUP", "NBACKUP"],
    usage: help_text!(OXIBACKUP_USAGE),
    summary: help_text!("Show, write or restore the identity/settings backup"),
    category: Category::System,
    scope: Scope::Any,
    run: oxibackup,
};

fn oxibackup(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    use crate::context::BackupProblem;
    let mut args = Args::new(invocation.args);
    let first = args.next_token();
    let second = args.next_token();
    if !args.is_empty() {
        write!(out, "Usage: {}", OXIBACKUP_USAGE)?;
        return Err(CommandError::InvalidArgument);
    }
    let problem = |out: &mut Response, problem: BackupProblem| -> Result<(), CommandError> {
        match problem {
            BackupProblem::Unsupported => {
                write!(out, "OM OXIBACKUP: no backup page on this board")?
            }
            BackupProblem::NoBackup(why) => write!(out, "OM OXIBACKUP: no valid backup ({why})")?,
            BackupProblem::Frozen => write!(
                out,
                "OM OXIBACKUP: FREEZE is on, not written (only SAVE and DBFLUSH write)"
            )?,
        }
        Ok(())
    };
    let is = |token: Option<&str>, word: &str| token.is_some_and(|t| t.eq_ignore_ascii_case(word));
    match (first, second) {
        (None, None) => match context.backup_status() {
            Ok(info) => {
                write!(
                    out,
                    "OM OXIBACKUP: #{} {}/4096 B\n\
                     !{:08x} [{}] key {}\n\
                     {} ch, {} bonds",
                    info.sequence,
                    info.bytes,
                    info.node_num,
                    info.short_name,
                    if info.node_matches_key {
                        "ok"
                    } else {
                        "MISMATCH"
                    },
                    info.channels,
                    info.bonds,
                )?;
                for (name, bytes, left_out, newer) in [
                    (
                        "Nexus",
                        info.nexus_bytes,
                        info.nexus_left_out,
                        info.nexus_newer,
                    ),
                    ("Oxi", info.oxi_bytes, info.oxi_left_out, info.oxi_newer),
                ] {
                    if left_out {
                        write!(out, "\n🔴 {name} vault NOT KEPT (too large)")?;
                    } else if let Some(version) = newer {
                        write!(out, "\n🔴 {name} vault v{version} newer: not restored")?;
                    } else {
                        write!(out, "\n{name} vault {bytes} B")?;
                    }
                }
                if info.bonds_left_out {
                    write!(out, "\n🔴 BLE bonds NOT KEPT (too many)")?;
                }
                if info.fields_defaulted {
                    write!(out, "\n🔴 some settings restore as defaults")?;
                }
                Ok(())
            }
            Err(error) => problem(out, error),
        },
        (Some(_), None) if is(first, "NOW") => match context.backup_now() {
            Ok(()) => {
                write!(out, "OM OXIBACKUP: writing now")?;
                Ok(())
            }
            Err(error) => problem(out, error),
        },
        (Some(_), None) if is(first, "RESTORE") => match context.backup_status() {
            Ok(info) => {
                write!(
                    out,
                    "OM OXIBACKUP: restore #{} (!{:08x} [{}], {} ch) over the\n\
                     current settings and reboot? OXIBACKUP RESTORE CONFIRM",
                    info.sequence, info.node_num, info.short_name, info.channels
                )?;
                Ok(())
            }
            Err(error) => problem(out, error),
        },
        (Some(_), Some(_)) if is(first, "RESTORE") && is(second, "CONFIRM") => {
            match context.backup_restore() {
                Ok(()) => {
                    write!(out, "OM OXIBACKUP: restoring, rebooting")?;
                    Ok(())
                }
                Err(error) => problem(out, error),
            }
        }
        _ => {
            write!(out, "Usage: {}", OXIBACKUP_USAGE)?;
            Err(CommandError::InvalidArgument)
        }
    }
}

fn info(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let info = context.system();
    writeln!(out, "OM INFO:")?;
    writeln!(out, "!{:08x} [{}]", info.node_num, info.short_name)?;
    writeln!(out, "Ver: {}", info.firmware_version)?;
    writeln!(out, "Role: {}", role_name(info.role_id))?;
    write!(out, "MAC: ")?;
    let id = context.device_id();
    for (index, byte) in id.iter().enumerate() {
        if index > 0 {
            write!(out, ":")?;
        }
        write!(out, "{byte:02x}")?;
    }
    writeln!(out)?;
    Ok(())
}

fn version(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    writeln!(out, "OM VERSION: {}", context.system().firmware_version)?;
    Ok(())
}

fn sys(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let info = context.system();
    writeln!(out, "OM SYS:")?;
    match info.cpu_temp_tenths {
        Some(tenths) => writeln!(out, "DieTemp: {}.{}C", tenths / 10, (tenths % 10).abs())?,
        None => writeln!(out, "DieTemp: --")?,
    }
    writeln!(out, "Boot: {}", info.boot_reason.unwrap_or("unknown"))?;
    writeln!(out, "Heap: {}/{}", info.heap_free, info.heap_total)?;
    Ok(())
}

fn uptime(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let seconds = context.system().uptime_secs;
    write!(out, "OM UPTIME: ")?;
    write_uptime_line(out, seconds)
}

fn role(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let info = context.system();
    writeln!(
        out,
        "OM ROLE: {} ({})",
        role_name(info.role_id),
        info.role_id
    )?;
    Ok(())
}

fn heap(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let info = context.system();
    let used_percent = info
        .heap_used
        .saturating_mul(100)
        .checked_div(info.heap_total)
        .unwrap_or(0);
    writeln!(out, "OM HEAP:")?;
    writeln!(
        out,
        "U:{}({}%) F:{}",
        info.heap_used, used_percent, info.heap_free
    )?;
    writeln!(out, "MaxBlk:--")?;
    writeln!(out, "Frag:-- (Contig)")?;
    Ok(())
}

fn cpu(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut args = Args::new(invocation.args);
    let Some(token) = args.next_token() else {
        return write_cpu_status(context.cpu(), out);
    };
    let Ok(mhz) = token.parse::<u16>() else {
        writeln!(out, "Usage: {}", CPU_USAGE)?;
        return Err(CommandError::InvalidArgument);
    };
    if !args.is_empty() {
        writeln!(out, "Usage: {}", CPU_USAGE)?;
        return Err(CommandError::InvalidArgument);
    }
    let before = context.cpu().map(|info| info.mhz);
    match context.set_cpu_mhz(mhz) {
        Ok(now) => {
            write!(out, "OM CPU: {now} MHz")?;
            if let Some(before) = before {
                write!(out, " (was {before})")?;
            }
            writeln!(out)?;
            writeln!(out, "Run /nexus SAVE to persist")?;
            Ok(())
        }
        Err(CpuSetError::Unsupported) => {
            writeln!(out, "OM CPU: clock is fixed on this board")?;
            Ok(())
        }
        Err(CpuSetError::InvalidSpeed) => {
            write!(out, "OM CPU: choose")?;
            for option in context.cpu().map(|info| info.selectable_mhz).unwrap_or(&[]) {
                write!(out, " {option}")?;
            }
            writeln!(out)?;
            Err(CommandError::InvalidArgument)
        }
        Err(CpuSetError::WifiActive) => {
            writeln!(out, "OM CPU: Wi-Fi on, keeping 240 MHz")?;
            Ok(())
        }
    }
}

fn write_cpu_status(info: Option<CpuInfo>, out: &mut Response) -> Result<(), CommandError> {
    let Some(info) = info else {
        writeln!(out, "OM CPU: not reported on this board")?;
        return Ok(());
    };
    writeln!(out, "OM CPU:")?;
    writeln!(out, "Clock: {} MHz", info.mhz)?;
    if let Some(measured) = info.measured_mhz {
        writeln!(out, "Measured: {measured} MHz")?;
    }
    writeln!(
        out,
        "Cores: {}/{} running",
        info.cores_running, info.cores_total
    )?;
    if info.selectable_mhz.is_empty() {
        writeln!(out, "Fixed clock")?;
    } else {
        write!(out, "Set:")?;
        for option in info.selectable_mhz {
            write!(out, " {option}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use heapless::String;

    use super::{AUTOFORMAT, CPU, FAULTS, FSFORMAT, HEAP, INFO, OXIBACKUP, RAM, SYS, UPTIME};
    use crate::context::{BackupInfo, BackupProblem, CpuInfo, FaultLine, RamInfo, TestContext};
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(
        spec: crate::command::CommandSpec,
        line: &str,
        context: &mut TestContext,
    ) -> String<1024> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        spec.answer(&invocation, context, &mut response).unwrap();
        let mut text = String::new();
        text.push_str(response.reply()).unwrap();
        text
    }

    const S3: CpuInfo = CpuInfo {
        mhz: 240,
        measured_mhz: Some(239),
        cores_running: 1,
        cores_total: 2,
        selectable_mhz: &[80, 160, 240],
    };

    fn run_result(line: &str, context: &mut TestContext) -> (bool, String<1024>) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let ok = CPU.answer(&invocation, context, &mut response).is_ok();
        let mut text = String::new();
        text.push_str(response.reply()).unwrap();
        (ok, text)
    }

    #[test]
    fn ram_shows_the_largest_block_where_measured() {
        let mut context = TestContext::default();
        context.system.heap_used = 90_000;
        context.system.heap_free = 37_000;
        context.system.heap_total = 127_000;
        context.ram = RamInfo {
            static_used: 200_000,
            stack_used: 4_000,
            stack_total: 40_000,
            psram_total: 0,
            psram_used: 0,
            heap_largest: None,
        };
        assert_eq!(
            run(RAM, "/nexus-local RAM", &mut context).as_str(),
            "HEAP U:90000 F:37000 T:127000 MB:--\nPSRAM n/a\nNEXUS bss:200000\nSTACK main free:9000 words"
        );
        context.ram.heap_largest = Some((12_288, 2_944));
        context.ram.psram_total = 8_388_608;
        context.ram.psram_used = 180_000;
        assert_eq!(
            run(RAM, "/nexus-local RAM", &mut context).as_str(),
            "HEAP U:90000 F:37000 T:127000 MB:12288 (min 2944)\nPSRAM U:180000 F:8208608 T:8388608\nNEXUS bss:200000\nSTACK main free:9000 words"
        );
    }

    #[test]
    fn autoformat_shows_and_sets_the_vault_switch() {
        let mut context = TestContext::default();
        assert_eq!(
            run(AUTOFORMAT, "/nexus-local AUTOFORMAT", &mut context).as_str(),
            "OM AUTOFORMAT: ON"
        );
        assert_eq!(
            run(AUTOFORMAT, "/nexus-local AUTOFORMAT off", &mut context).as_str(),
            "OM AUTOFORMAT: OFF (run /nexus SAVE to keep it, OXIBACKUP NOW to back it up)"
        );
        assert!(!context.autoformat);
        assert_eq!(
            run(AUTOFORMAT, "/nexus-local AUTOFORMAT maybe", &mut context).as_str(),
            "OM AUTOFORMAT: ON or OFF"
        );
        assert!(!context.autoformat);
        run(AUTOFORMAT, "/nexus-local AUTOFORMAT ON", &mut context);
        assert!(context.autoformat);
    }

    #[test]
    fn cpu_shows_clock_cores_and_choices() {
        let mut context = TestContext {
            cpu: Some(S3),
            ..TestContext::default()
        };
        let text = run(CPU, "/nexus-local CPU", &mut context);
        assert!(text.contains("Clock: 240 MHz"));
        assert!(text.contains("Measured: 239 MHz"));
        assert!(text.contains("Cores: 1/2 running"));
        assert!(text.contains("Set: 80 160 240"));
    }

    #[test]
    fn cpu_sets_a_listed_speed() {
        let mut context = TestContext {
            cpu: Some(S3),
            ..TestContext::default()
        };
        let text = run(CPU, "/nexus-local CPU 80", &mut context);
        assert!(text.contains("OM CPU: 80 MHz (was 240)"));
        assert!(text.contains("Run /nexus SAVE to persist"));
        assert_eq!(context.cpu.unwrap().mhz, 80);
    }

    #[test]
    fn cpu_rejects_unlisted_speeds_and_garbage() {
        let mut context = TestContext {
            cpu: Some(S3),
            ..TestContext::default()
        };
        let (ok, text) = run_result("/nexus-local CPU 40", &mut context);
        assert!(!ok);
        assert!(text.contains("choose 80 160 240"));
        let (ok, _) = run_result("/nexus-local CPU fast", &mut context);
        assert!(!ok);
        assert_eq!(context.cpu.unwrap().mhz, 240);
    }

    #[test]
    fn cpu_keeps_240_while_wifi_is_enabled() {
        let mut context = TestContext {
            cpu: Some(S3),
            wifi_enabled: true,
            ..TestContext::default()
        };
        let text = run(CPU, "/nexus-local CPU 80", &mut context);
        assert!(text.contains("Wi-Fi on, keeping 240 MHz"));
        assert_eq!(context.cpu.unwrap().mhz, 240);
    }

    #[test]
    fn cpu_reports_fixed_clock_boards() {
        let mut context = TestContext::default();
        let text = run(CPU, "/nexus-local CPU", &mut context);
        assert!(text.contains("not reported"));
        let text = run(CPU, "/nexus-local CPU 80", &mut context);
        assert!(text.contains("fixed on this board"));
    }

    #[test]
    fn info_includes_identity_and_version() {
        let mut context = TestContext::default();
        let text = run(INFO, "/nexus-local INFO", &mut context);
        assert!(text.contains("!1b2c3de4 [oxi]"));
        assert!(text.contains("Ver: 2.8.3-Oxi_7bddacf"));
        assert!(text.contains("Role: CLIENT"));
        assert!(text.contains("MAC: 3c:0f:02:ed:51:dc"));
    }

    #[test]
    fn sys_and_uptime_are_bounded() {
        let mut context = TestContext::default();
        let text = run(SYS, "/nexus-local SYS", &mut context);
        assert!(text.contains("DieTemp: 42.5C"));
        assert!(text.contains("Boot: unknown"));
        assert!(text.contains("Heap: 52000/64000"));

        let text = run(UPTIME, "/nexus-local UPTIME", &mut context);
        assert_eq!(text, "OM UPTIME: 0d 1h 1m 40s\n");
    }

    #[test]
    fn heap_reports_percentage() {
        let mut context = TestContext::default();
        let text = run(HEAP, "/nexus-local HEAP", &mut context);
        assert!(text.contains("U:12000(18%) F:52000"));
    }

    #[test]
    fn faults_lists_what_is_broken_or_says_all_ok() {
        let mut context = TestContext::default();
        assert_eq!(
            run(FAULTS, "/nexus-local FAULTS", &mut context).as_str(),
            "OM FAULTS: none, all subsystems ok"
        );
        let mut note = heapless::String::new();
        note.push_str("mount failed (Corrupt), RAM defaults")
            .unwrap();
        context
            .faults
            .push(FaultLine {
                subsystem: "Storage",
                health: "DEGRADED",
                note,
            })
            .unwrap();
        let mut note = heapless::String::new();
        note.push_str("init: Timeout").unwrap();
        context
            .faults
            .push(FaultLine {
                subsystem: "Radio",
                health: "FAILED",
                note,
            })
            .unwrap();
        assert_eq!(
            run(FAULTS, "/nexus-local HEALTH", &mut context).as_str(),
            "OM FAULTS:\nStorage: DEGRADED mount failed (Corrupt), RAM defaults\nRadio: FAILED init: Timeout"
        );
    }

    #[test]
    fn fsformat_refuses_healthy_storage_and_needs_confirm() {
        let mut context = TestContext::default();
        let reply = run(FSFORMAT, "/nexus-local FSFORMAT CONFIRM", &mut context);
        assert!(reply.starts_with("OM FSFORMAT: storage is readable"));
        assert!(!context.formatted);

        context.storage_unreadable = true;
        let reply = run(FSFORMAT, "/nexus-local FSFORMAT", &mut context);
        assert!(reply.contains("ERASES"), "{reply}");
        assert!(!context.formatted);
        let reply = run(FSFORMAT, "/nexus-local FSFORMAT yes", &mut context);
        assert!(reply.contains("FSFORMAT CONFIRM"), "{reply}");
        assert!(!context.formatted);

        let reply = run(FSFORMAT, "/nexus-local FSFORMAT confirm", &mut context);
        assert_eq!(
            reply.as_str(),
            "OM FSFORMAT: erasing and formatting, rebooting"
        );
        assert!(context.formatted);
    }

    fn run_any(
        spec: crate::command::CommandSpec,
        line: &str,
        context: &mut TestContext,
    ) -> String<1024> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = spec.answer(&invocation, context, &mut response);
        let mut text = String::new();
        text.push_str(response.reply()).unwrap();
        text
    }

    #[test]
    fn oxibackup_shows_writes_and_restores_only_with_confirm() {
        let mut context = TestContext::default();
        assert_eq!(
            run_any(OXIBACKUP, "/nexus-local OXIBACKUP", &mut context).as_str(),
            "OM OXIBACKUP: no backup page on this board"
        );
        context.backup = Err(BackupProblem::NoBackup("damaged"));
        assert_eq!(
            run_any(
                OXIBACKUP,
                "/nexus-local NBACKUP RESTORE CONFIRM",
                &mut context
            )
            .as_str(),
            "OM OXIBACKUP: no valid backup (damaged)"
        );
        assert!(context.backup_calls.is_empty());

        let mut short = String::new();
        short.push_str("Gast").unwrap();
        context.backup = Ok(BackupInfo {
            sequence: 12,
            bytes: 3717,
            node_num: 0x3D4E_5F9F,
            node_matches_key: true,
            short_name: short,
            channels: 8,
            bonds: 2,
            nexus_bytes: 2711,
            oxi_bytes: 8,
            nexus_left_out: false,
            oxi_left_out: false,
            nexus_newer: None,
            oxi_newer: None,
            bonds_left_out: false,
            fields_defaulted: false,
        });
        assert_eq!(
            run_any(OXIBACKUP, "/nexus-local OXIBACKUP", &mut context).as_str(),
            "OM OXIBACKUP: #12 3717/4096 B\n!3d4e5f9f [Gast] key ok\n8 ch, 2 bonds\nNexus vault 2711 B\nOxi vault 8 B"
        );
        if let Ok(info) = context.backup.as_mut() {
            info.oxi_left_out = true;
        }
        let shown = run_any(OXIBACKUP, "/nexus-local OXIBACKUP", &mut context);
        assert!(
            shown.ends_with("🔴 Oxi vault NOT KEPT (too large)"),
            "{shown}"
        );
        let ask = run_any(OXIBACKUP, "/nexus-local OXIBACKUP RESTORE", &mut context);
        assert!(ask.contains("RESTORE CONFIRM"), "{ask}");
        assert!(context.backup_calls.is_empty());
        assert_eq!(
            run_any(OXIBACKUP, "/nexus-local nbackup now", &mut context).as_str(),
            "OM OXIBACKUP: writing now"
        );
        assert_eq!(
            run_any(
                OXIBACKUP,
                "/nexus-local OXIBACKUP RESTORE CONFIRM",
                &mut context
            )
            .as_str(),
            "OM OXIBACKUP: restoring, rebooting"
        );
        assert_eq!(context.backup_calls.as_slice(), &["now", "restore"]);
    }
}
