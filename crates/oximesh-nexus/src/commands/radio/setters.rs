// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Radio setters with the C++ texts: `SETROLE`, `SETPOWER`/`SETPWR`/
//! `SETTXPOWER`, `GETTXPOWER`, `IGNOREMQTT`/`IGNORMQTT`,
//! `SETPREAMBLE`/`SETPRE`, `SETSYNCWORD`/`SETSW`, `SETLORA`,
//! `PRESET`/`SETPRESET` and `LORA-STATUS`/`LRS`.
//!
//! LoRa changes are staged and applied 5 s later, as C++ does, so the reply
//! still goes out on the old settings.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::args::{atof, int, skip_token};
#[cfg(not(feature = "no-cmd-lna"))]
use crate::context::LnaControl;
use crate::context::{AltModem, LoraStage, NexusContext, ScanPreset};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

command!(
    SETROLE,
    ["SETROLE"],
    Radio,
    "SETROLE <role> [RAM]",
    "Set the device role",
    set_role
);
command!(
    SETPOWER,
    ["SETPOWER", "SETTXPOWER", "SETPWR"],
    Radio,
    "SETPOWER <-9..31>",
    "Set the LoRa TX power",
    set_power
);
command!(
    GETTXPOWER,
    ["GETTXPOWER"],
    Radio,
    "GETTXPOWER",
    "Configured and chip TX power",
    get_tx_power
);
command!(
    IGNOREMQTT,
    ["IGNOREMQTT", "IGNORMQTT"],
    Radio,
    "IGNOREMQTT [ON|OFF]",
    "Ignore packets that came via MQTT",
    ignore_mqtt
);
command!(
    SETPREAMBLE,
    ["SETPREAMBLE", "SETPRE"],
    Radio,
    "SETPREAMBLE [6..1024]",
    "Preamble length override",
    set_preamble
);
command!(
    SETSYNCWORD,
    ["SETSYNCWORD", "SETSW"],
    Radio,
    "SETSYNCWORD [0xNN|RESET]",
    "LoRa sync word override",
    set_syncword
);
command!(
    SETLORA,
    ["SETLORA"],
    Radio,
    "SETLORA <SF> <BW> <CR> <MHz>",
    "Manual LoRa modem settings",
    set_lora
);
command!(
    PRESET,
    ["PRESET", "SETPRESET"],
    Radio,
    "PRESET <name>",
    "Nexus LoRa presets (LF, MADRID24, MINI-1, ...)",
    preset
);
#[cfg(not(feature = "no-cmd-lna"))]
command!(LNA, ["LNA"], Radio, "LNA", "Front-end LNA state", lna);
#[cfg(not(feature = "no-cmd-lna"))]
command!(
    SETLNA,
    ["SETLNA"],
    Radio,
    "SETLNA <ON|OFF|BYPASS>",
    "Front-end LNA on or bypassed",
    set_lna
);
command!(
    LORA_STATUS,
    ["LORA-STATUS", "LRS"],
    Radio,
    "LORA-STATUS",
    "The radio as configured",
    lora_status
);

fn args<'a>(invocation: &Invocation<'a>) -> &'a str {
    invocation.args.trim_start_matches(' ')
}

/// C++ `SETROLE` names (and digits 0..13).
fn role_number(name: &str) -> Option<u8> {
    let is = |names: &[&str]| {
        names
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
    };
    Some(if is(&["CLIENT"]) {
        0
    } else if is(&["SENS", "SENSOR"]) {
        6
    } else if is(&["RTR", "ROUTER"]) {
        2
    } else if is(&["RTR_CLIENT"]) {
        3
    } else if is(&["ROUTER_LATE"]) {
        11
    } else if is(&["BASE", "CLIENT_BASE"]) {
        12
    } else if is(&["MUTE", "CLIENT_MUTE"]) {
        1
    } else if is(&["HIDDEN", "CLIENT_HIDDEN"]) {
        8
    } else if is(&["LOST", "LOST_AND_FOUND"]) {
        9
    } else if is(&["TAK"]) {
        7
    } else if is(&["TAK_TRACKER"]) {
        10
    } else if name.starts_with(|c: char| c.is_ascii_digit()) {
        u8::try_from(int(name)).ok().filter(|role| *role <= 13)?
    } else {
        return None;
    })
}

fn set_role(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        return Err(CommandError::Usage);
    }
    // C++ copies the role token into a 32-byte buffer.
    let end = text.find(' ').unwrap_or(text.len());
    let name = crate::args::capped(&text[..end], 31);
    let ram = text[end..]
        .trim_start_matches(' ')
        .eq_ignore_ascii_case("RAM");
    match role_number(name) {
        // The admin path turns these two into CLIENT (C++ too).
        Some(3 | 4) => write!(
            out,
            "OM: Role not set: {name} is retired, use ROUTER or CLIENT."
        )?,
        Some(role) if ram => {
            context.set_role(role, true);
            write!(out, "OM: Role set to {name} ({role}) in RAM (no reboot).")?;
        }
        Some(role) => {
            context.set_role(role, false);
            write!(out, "OM: Role updated to {name} ({role}).")?;
        }
        None => write!(out, "OM: Invalid role '{name}'")?,
    }
    Ok(())
}

fn set_power(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        return Err(CommandError::Usage);
    }
    // C++ narrows int() to an int8_t before its range check, so 286 set
    // 30 dBm and "abc" set 0 (the region maximum). Check the whole number,
    // and want digits (review NX-09).
    match int(text) {
        power @ -9..=31 => {
            let power = power as i8;
            context.set_tx_power(power);
            // The region, the radio and an amplifier cap it; 0 asks for the
            // maximum. Say what the chip runs at.
            let chip = context.chip_power();
            if chip == i32::from(power) {
                write!(out, "OM: TX Power set to {power} dBm.")?;
            } else {
                write!(
                    out,
                    "OM: TX Power {power} dBm saved; radio chip at {chip} dBm."
                )?;
            }
        }
        _ => write!(out, "OM: Invalid Power (-9 to 31)")?,
    }
    Ok(())
}

fn get_tx_power(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !args(invocation).is_empty() {
        return Err(CommandError::Usage);
    }
    let active = context.lora().tx_power_dbm;
    let chip = context.chip_power();
    write!(out, "OM TX Power:\nActive: {active} dBm\nChip: {chip} dBm")?;
    Ok(())
}

fn ignore_mqtt(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        let on = context.lora().ignore_mqtt;
        write!(
            out,
            "OM: LoRa Ignore MQTT is {}",
            if on { "ON" } else { "OFF" }
        )?;
        return Ok(());
    }
    let Some(on) = crate::args::on_off(out, text) else {
        return Ok(());
    };
    context.set_ignore_mqtt(on);
    write!(
        out,
        "OM: LoRa Ignore MQTT set to {}",
        if on { "ON" } else { "OFF" }
    )?;
    Ok(())
}

fn set_preamble(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        let mut current = 0;
        context.with_vault(&mut |vault| current = vault.u16(fields::PREAMBLE_OVERRIDE));
        write!(out, "OM Preamble Override: {current}")?;
        return Ok(());
    }
    let value = int(text);
    if (6..=1024).contains(&value) {
        context.with_vault(&mut |vault| vault.set_u16(fields::PREAMBLE_OVERRIDE, value as u16));
        context.stage_lora(LoraStage::Reapply);
        write!(out, "OM: Preamble Length set to {value}. Applying in 5s...")?;
    } else {
        write!(out, "OM: Invalid Preamble (6-1024)")?;
    }
    Ok(())
}

fn set_syncword(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let text = args(invocation);
    if text.is_empty() {
        let mut current = 0;
        context.with_vault(&mut |vault| current = vault.u8(fields::SYNCWORD_OVERRIDE));
        if current == 0 {
            write!(out, "OM Sync Word: 0x2B (Meshtastic default)")?;
        } else {
            write!(out, "OM Sync Word: 0x{current:02X} (override)")?;
        }
        return Ok(());
    }
    let is = |names: &[&str]| names.iter().any(|name| text.eq_ignore_ascii_case(name));
    let value = crate::args::whole_number(text, 0).filter(|value| (0..=0xFF).contains(value));
    if value == Some(0) || is(&["RESET", "DEFAULT", "DEF"]) {
        context.with_vault(&mut |vault| vault.set_u8(fields::SYNCWORD_OVERRIDE, 0));
        context.stage_lora(LoraStage::Reapply);
        write!(
            out,
            "OM: Sync Word reset to default 0x2B. Applying in 5s..."
        )?;
        return Ok(());
    }
    match value {
        None => write!(out, "OM: Invalid SyncWord (0x00-0xFF, RESET)")?,
        Some(value) => {
            let byte = value as u8;
            context.with_vault(&mut |vault| vault.set_u8(fields::SYNCWORD_OVERRIDE, byte));
            context.stage_lora(LoraStage::Reapply);
            write!(out, "OM: Sync Word set to 0x{byte:02X}. Applying in 5s...")?;
        }
    }
    Ok(())
}

fn set_lora(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut text = args(invocation);
    if text.is_empty() {
        return Err(CommandError::Usage);
    }
    let sf = int(text);
    text = skip_token(text);
    let bw = int(text);
    text = skip_token(text);
    let cr = int(text);
    text = skip_token(text);
    let freq = atof(text);
    let ghz24 = (2400.0..=2500.0).contains(&freq);
    let freq_ok = (863.0..=873.0).contains(&freq) || ghz24;
    let bw_ok = if ghz24 {
        matches!(bw, 200 | 400 | 800 | 1600)
    } else {
        matches!(bw, 31 | 62 | 125 | 250 | 500)
    };
    // The radio's bands, as PRESET checks them: SETLORA 2450 on an SX1262
    // was accepted, saved and left the node on an unusable link (NX-07).
    let (cap_24, cap_sub, no_mini) = bands(context.system().board.radio);
    let params_ok = (5..=12).contains(&sf) && (5..=8).contains(&cr) && bw_ok && freq_ok;
    if params_ok && ghz24 && !cap_24 {
        write!(out, "OM: Cannot set 2.4GHz LoRa on this single-band radio.")?;
    } else if params_ok && !ghz24 && !cap_sub {
        write!(
            out,
            "OM: Cannot set Sub-GHz LoRa on this single-band radio."
        )?;
    } else if params_ok && bw == 31 && no_mini {
        write!(out, "OM: BW 31.25 kHz is not supported on this radio.")?;
    } else if params_ok && bw == 1600 && context.system().board.radio.eq_ignore_ascii_case("LR2021")
    {
        // The LR2021 ends at 1000 kHz.
        write!(out, "OM: BW 1625 kHz is not supported on this radio.")?;
    } else if params_ok {
        context.stage_lora(LoraStage::Manual {
            sf: sf as u8,
            bw: bw as u16,
            cr: cr as u8,
            freq_mhz: freq,
            region: None,
        });
        write!(
            out,
            "OM: LoRa accepted. SF:{sf} BW:{bw} CR:{cr} Freq:{freq:.4}MHz. Applying LIVE in 5s.",
            freq = crate::fixed::Fixed(freq)
        )?;
    } else if ghz24 {
        write!(
            out,
            "OM: Invalid 2.4GHz params (SF:5-12, CR:5-8, BW:200|400|800|1600, Freq:2400-2500)"
        )?;
    } else {
        write!(
            out,
            "OM: Invalid sub-GHz params (SF:5-12, CR:5-8, BW:31|62|125|250|500, Freq:863-873)"
        )?;
    }
    Ok(())
}

/// Region codes the presets use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Region {
    Eu868,
    Lora24,
    Eu866,
    EuN868,
}

impl Region {
    fn code(self) -> u32 {
        match self {
            Region::Eu868 => 3,
            Region::Lora24 => 13,
            Region::Eu866 => 29,
            Region::EuN868 => 32,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Region::Eu868 => "EU_868",
            Region::Lora24 => "LORA_24",
            Region::Eu866 => "EU_866",
            Region::EuN868 => "EU_N_868",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Params {
    sf: u8,
    bw: u16,
    cr: u8,
    freq: f32,
    region: Region,
}

impl Params {
    fn to_scan(self, name: &'static str) -> ScanPreset {
        ScanPreset {
            name,
            sf: self.sf,
            bw: self.bw,
            cr: self.cr,
            freq_mhz: self.freq,
        }
    }
}

const fn p(sf: u8, bw: u16, cr: u8, freq: f32, region: Region) -> Params {
    Params {
        sf,
        bw,
        cr,
        freq,
        region,
    }
}

/// A preset is fixed, or follows the band the node is on now.
#[derive(Clone, Copy, Debug)]
enum Target {
    Fixed(Params),
    Band { ghz24: Params, sub_ghz: Params },
}

/// C++ `PRESET` names and targets, in C++ order (generated from
/// `NexusCommands.cpp`; 57 rows, 159 names), then our own.
// The C++ float literals are kept exactly as written there.
#[allow(clippy::excessive_precision)]
const PRESETS: &[(&[&str], Target)] = &[
    (
        &["MADRID24", "MADRID-24", "MADRID_24"],
        Target::Fixed(p(9, 400, 5, 2482.0000, Region::Lora24)),
    ),
    (
        &["LF24", "LONGFAST24", "LONGFAST_24"],
        Target::Fixed(p(11, 800, 5, 2482.0000, Region::Lora24)),
    ),
    (
        &["MS24", "MEDSLOW24", "MEDSLOW_24"],
        Target::Fixed(p(10, 800, 5, 2482.0000, Region::Lora24)),
    ),
    (
        &["MF24", "MEDFAST24", "MEDFAST_24"],
        Target::Fixed(p(9, 800, 5, 2482.0000, Region::Lora24)),
    ),
    (
        &["SS24", "SHORTSLOW24", "SHORTSLOW_24"],
        Target::Fixed(p(8, 800, 5, 2482.0000, Region::Lora24)),
    ),
    (
        &["SF24", "SHORTFAST24", "SHORTFAST_24"],
        Target::Fixed(p(7, 800, 5, 2482.0000, Region::Lora24)),
    ),
    (
        &["LM24", "LONGMODERATE24", "LONGMODERATE_24"],
        Target::Fixed(p(11, 400, 8, 2482.0000, Region::Lora24)),
    ),
    (
        &["LS24", "LONGSLOW24", "LONGSLOW_24"],
        Target::Fixed(p(12, 400, 8, 2482.0000, Region::Lora24)),
    ),
    (
        &["ST24", "SHORTTURBO24", "SHORTTURBO_24"],
        Target::Fixed(p(7, 1600, 5, 2482.0000, Region::Lora24)),
    ),
    (
        &["LT24", "LONGTURBO24", "LONGTURBO_24"],
        Target::Fixed(p(11, 1600, 8, 2482.0000, Region::Lora24)),
    ),
    (
        &["LF868", "LONGFAST868", "LONGFAST_868"],
        Target::Fixed(p(11, 250, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["MS868", "MEDSLOW868", "MEDSLOW_868"],
        Target::Fixed(p(10, 250, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["MF868", "MEDFAST868", "MEDFAST_868"],
        Target::Fixed(p(9, 250, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["SS868", "SHORTSLOW868", "SHORTSLOW_868"],
        Target::Fixed(p(8, 250, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["SF868", "SHORTFAST868", "SHORTFAST_868"],
        Target::Fixed(p(7, 250, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["LM868", "LONGMODERATE868", "LONGMODERATE_868"],
        Target::Fixed(p(11, 125, 8, 869.5250, Region::Eu868)),
    ),
    (
        &["LS868", "LONGSLOW868", "LONGSLOW_868"],
        Target::Fixed(p(12, 125, 8, 869.5250, Region::Eu868)),
    ),
    (
        &["ST868", "SHORTTURBO868", "SHORTTURBO_868"],
        Target::Fixed(p(7, 500, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["LT868", "LONGTURBO868", "LONGTURBO_868"],
        Target::Fixed(p(11, 500, 8, 869.5250, Region::Eu868)),
    ),
    (
        &["LF", "LONGFAST"],
        Target::Band {
            ghz24: p(11, 800, 5, 2482.0000, Region::Lora24),
            sub_ghz: p(11, 250, 5, 869.5250, Region::Eu868),
        },
    ),
    (
        &["LT", "LONGTURBO"],
        Target::Band {
            ghz24: p(11, 1600, 8, 2482.0000, Region::Lora24),
            sub_ghz: p(11, 500, 8, 869.5250, Region::Eu868),
        },
    ),
    (
        &["LM", "LONGMODERATE"],
        Target::Band {
            ghz24: p(11, 400, 8, 2482.0000, Region::Lora24),
            sub_ghz: p(11, 125, 8, 869.5250, Region::Eu868),
        },
    ),
    (
        &["LS", "LONGSLOW"],
        Target::Band {
            ghz24: p(12, 400, 8, 2482.0000, Region::Lora24),
            sub_ghz: p(12, 125, 8, 869.5250, Region::Eu868),
        },
    ),
    (
        &["MF", "MEDFAST"],
        Target::Band {
            ghz24: p(9, 800, 5, 2482.0000, Region::Lora24),
            sub_ghz: p(9, 250, 5, 869.5250, Region::Eu868),
        },
    ),
    (
        &["MS", "MEDSLOW"],
        Target::Band {
            ghz24: p(10, 800, 5, 2482.0000, Region::Lora24),
            sub_ghz: p(10, 250, 5, 869.5250, Region::Eu868),
        },
    ),
    (
        &["SS", "SHORTSLOW"],
        Target::Band {
            ghz24: p(8, 800, 5, 2482.0000, Region::Lora24),
            sub_ghz: p(8, 250, 5, 869.5250, Region::Eu868),
        },
    ),
    (
        &["SF", "SHORTFAST"],
        Target::Band {
            ghz24: p(7, 800, 5, 2482.0000, Region::Lora24),
            sub_ghz: p(7, 250, 5, 869.5250, Region::Eu868),
        },
    ),
    (
        &["ST", "SHORTTURBO"],
        Target::Band {
            ghz24: p(7, 1600, 5, 2482.0000, Region::Lora24),
            sub_ghz: p(7, 500, 5, 869.5250, Region::Eu868),
        },
    ),
    (
        &["NF", "NARROWFAST", "NARF", "NARROW_FAST", "NARROW-FAST"],
        Target::Fixed(p(7, 62, 6, 869.4417, Region::EuN868)),
    ),
    (
        &["NS", "NARROWSLOW", "NARS", "NARROW_SLOW", "NARROW-SLOW"],
        Target::Fixed(p(8, 62, 6, 869.4417, Region::EuN868)),
    ),
    (
        &["LITEFAST", "LITEF", "LITE_FAST", "LITE-FAST"],
        Target::Fixed(p(9, 125, 5, 866.3000, Region::Eu866)),
    ),
    (
        &["LITESLOW", "LITES", "LITE_SLOW", "LITE-SLOW"],
        Target::Fixed(p(10, 125, 5, 865.7000, Region::Eu866)),
    ),
    (
        &["P1", "SFNARROW"],
        Target::Fixed(p(7, 62, 5, 869.6180, Region::Eu868)),
    ),
    (
        &["P7", "NARROWPLUS"],
        Target::Fixed(p(6, 62, 5, 869.6180, Region::Eu868)),
    ),
    (
        &["NARROWPROMAX", "NARROWPREMIUM"],
        Target::Fixed(p(5, 62, 5, 869.6180, Region::Eu868)),
    ),
    (
        &["SP", "SHORTPLUS"],
        Target::Fixed(p(6, 250, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["SPM", "SHORTPROMAX"],
        Target::Fixed(p(5, 250, 5, 869.5250, Region::Eu868)),
    ),
    (
        &["CZ", "CZECHIA"],
        Target::Fixed(p(7, 62, 5, 869.4320, Region::Eu868)),
    ),
    (
        &["MM", "MADMESH"],
        Target::Fixed(p(8, 62, 5, 869.6180, Region::Eu868)),
    ),
    (
        &["NAP-1", "NAP1"],
        Target::Fixed(p(7, 125, 5, 865.7000, Region::Eu866)),
    ),
    (
        &["NAP-2", "NAP2"],
        Target::Fixed(p(7, 125, 5, 866.3000, Region::Eu866)),
    ),
    (
        &["NAP-3", "NAP3"],
        Target::Fixed(p(7, 125, 5, 866.9000, Region::Eu866)),
    ),
    (
        &["NAP-4", "NAP4"],
        Target::Fixed(p(7, 125, 5, 867.5000, Region::Eu866)),
    ),
    (
        &["NAP-5", "NAP5"],
        Target::Fixed(p(7, 125, 5, 871.0000, Region::Eu866)),
    ),
    (
        &["NAPN-1", "NAPN1"],
        Target::Fixed(p(7, 62, 5, 865.7000, Region::Eu866)),
    ),
    (
        &["NAPN-2", "NAPN2"],
        Target::Fixed(p(7, 62, 5, 866.3000, Region::Eu866)),
    ),
    (
        &["NAPN-3", "NAPN3"],
        Target::Fixed(p(7, 62, 5, 866.9000, Region::Eu866)),
    ),
    (
        &["NAPN-4", "NAPN4"],
        Target::Fixed(p(7, 62, 5, 867.5000, Region::Eu866)),
    ),
    (
        &["NAPN-5", "NAPN5"],
        Target::Fixed(p(7, 62, 5, 871.0000, Region::Eu866)),
    ),
    (
        &["MINI-1", "MINI1", "MICRO-1", "MICRO1"],
        Target::Fixed(p(6, 31, 5, 865.6188, Region::Eu866)),
    ),
    (
        &["MINI-2", "MINI2", "MICRO-2", "MICRO2"],
        Target::Fixed(p(6, 31, 5, 865.7812, Region::Eu866)),
    ),
    (
        &["MINI-3", "MINI3", "MICRO-3", "MICRO3"],
        Target::Fixed(p(6, 31, 5, 866.2188, Region::Eu866)),
    ),
    (
        &["MINI-4", "MINI4", "MICRO-4", "MICRO4"],
        Target::Fixed(p(6, 31, 5, 866.3812, Region::Eu866)),
    ),
    (
        &["MINI-5", "MINI5", "MICRO-5", "MICRO5"],
        Target::Fixed(p(6, 31, 5, 866.8188, Region::Eu866)),
    ),
    (
        &["MINI-6", "MINI6", "MICRO-6", "MICRO6"],
        Target::Fixed(p(6, 31, 5, 866.9812, Region::Eu866)),
    ),
    (
        &["MINI-7", "MINI7", "MICRO-7", "MICRO7"],
        Target::Fixed(p(6, 31, 5, 867.4188, Region::Eu866)),
    ),
    (
        &["MINI-8", "MINI8", "MICRO-8", "MICRO8"],
        Target::Fixed(p(6, 31, 5, 867.5812, Region::Eu866)),
    ),
    // OxiMesh only (Jenny, 2026-12-26): 25 mW in 863 to 868 MHz, LR2021 with
    // convolutional 4/6 (CR 13, as `TIER CR` counts).
    (
        &["MAXIPLAID"],
        Target::Fixed(p(5, 1000, 13, 863.5250, Region::Eu866)),
    ),
    (
        &["MAXIPRO"],
        Target::Fixed(p(6, 1000, 13, 863.5250, Region::Eu866)),
    ),
    (
        &["MAXIFAST"],
        Target::Fixed(p(7, 1000, 13, 863.5250, Region::Eu866)),
    ),
    (
        &["MAXIMEDIUM"],
        Target::Fixed(p(9, 1000, 13, 863.5250, Region::Eu866)),
    ),
    (
        &["MAXISLOW"],
        Target::Fixed(p(11, 1000, 13, 863.5250, Region::Eu866)),
    ),
    (
        &["MAXILONG"],
        Target::Fixed(p(12, 1000, 13, 863.5250, Region::Eu866)),
    ),
];

/// The `PRESET` of that name, with band presets resolved for `on_24`.
fn find_preset(name: &str, on_24: bool) -> Option<Params> {
    PRESETS
        .iter()
        .find(|(names, _)| {
            names
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
        })
        .map(|(_, target)| match *target {
            Target::Fixed(params) => params,
            Target::Band { ghz24, sub_ghz } => {
                if on_24 {
                    ghz24
                } else {
                    sub_ghz
                }
            }
        })
}

/// A `PRESET` name's SF, bandwidth (kHz code), CR and frequency (MHz),
/// with band presets resolved for `on_24` (SPLIT's targets).
pub(crate) fn preset_link(name: &str, on_24: bool) -> Option<(u8, u16, u8, f32)> {
    find_preset(name, on_24).map(|params| (params.sf, params.bw, params.cr, params.freq))
}

/// Why `radio` cannot take a preset, if it cannot.
fn preset_refusal(radio: &str, params: &Params) -> Option<&'static str> {
    let (cap_24, cap_sub, no_mini) = bands(radio);
    let on_24 = params.region == Region::Lora24;
    if on_24 && !cap_24 {
        Some("OM: Cannot set 2.4GHz preset on this single-band radio.")
    } else if !on_24 && !cap_sub {
        Some("OM: Cannot set Sub-GHz preset on this single-band radio.")
    } else if params.bw == 1600 && radio.eq_ignore_ascii_case("LR2021") {
        Some("OM: Turbo 2.4GHz presets (BW 1625 kHz) are not supported on this radio.")
    } else if params.bw == 31 && no_mini {
        Some("OM: Mini presets (BW 31.25 kHz) are not supported on this radio.")
    } else if params.bw == 1000
        && !["LR2021", "SIM"]
            .iter()
            .any(|chip| radio.eq_ignore_ascii_case(chip))
    {
        Some("OM: Maxi presets (BW 1000 kHz) need an LR2021.")
    } else {
        None
    }
}

/// Why `radio` cannot listen on `link` (`FREQSCAN`), as for a preset.
#[cfg(not(feature = "no-cmd-presetscan"))]
pub(crate) fn link_refusal(radio: &str, link: &ScanPreset) -> Option<&'static str> {
    let region = if link.freq_mhz >= 1000.0 {
        Region::Lora24
    } else {
        Region::Eu868
    };
    preset_refusal(radio, &p(link.sf, link.bw, link.cr, link.freq_mhz, region))
}

/// `PRESETSCAN`'s target: the preset of that name, or why not.
#[cfg(not(feature = "no-cmd-presetscan"))]
pub(crate) fn scan_preset(
    name: &str,
    region: u32,
    radio: &str,
) -> Result<Option<ScanPreset>, &'static str> {
    let Some(params) = find_preset(name, region == Region::Lora24.code()) else {
        return Ok(None);
    };
    if let Some(refusal) = preset_refusal(radio, &params) {
        return Err(refusal);
    }
    let known = PRESETS
        .iter()
        .flat_map(|(names, _)| names.iter())
        .find(|candidate| name.eq_ignore_ascii_case(candidate));
    Ok(known.map(|name| params.to_scan(name)))
}

/// The `index`th preset of a `PRESETSWEEP` on `radio`: every link of the
/// table the radio can take, once. Many names share one link; the first
/// row stands for it. The coding rate does not count: a receiver reads it
/// from each frame's header.
pub fn sweep_preset(radio: &str, index: usize) -> Option<ScanPreset> {
    let mut left = index;
    for at in 0..2 * PRESETS.len() {
        let Some(link) = table_link(at) else {
            continue;
        };
        let seen = (0..at).filter_map(table_link).any(|earlier| {
            (earlier.sf, earlier.bw) == (link.sf, link.bw)
                && earlier.freq.to_bits() == link.freq.to_bits()
        });
        if seen || preset_refusal(radio, &link).is_some() {
            continue;
        }
        if left == 0 {
            // The row's first name, or the second where the first is a
            // short code (`P1` is SFNARROW).
            let names = PRESETS[at / 2].0;
            return Some(link.to_scan(names[usize::from(names[0].len() < 4)]));
        }
        left -= 1;
    }
    None
}

/// A link of the preset table: two places per row, its 2.4 GHz link or only
/// one, then the sub-GHz one of a band preset.
#[inline(never)]
fn table_link(at: usize) -> Option<Params> {
    match (PRESETS[at / 2].1, at % 2) {
        (Target::Fixed(params), 0) => Some(params),
        (Target::Fixed(_), _) => None,
        (Target::Band { ghz24, .. }, 0) => Some(ghz24),
        (Target::Band { sub_ghz, .. }, _) => Some(sub_ghz),
    }
}

/// What the radio chip can do (C++ `radioType`), by board radio name.
fn bands(radio: &str) -> (bool, bool, bool) {
    let has = |names: &[&str]| names.iter().any(|name| radio.eq_ignore_ascii_case(name));
    let ghz24 = has(&["SX1280", "LR1121", "LR2021", "SIM", "NONE"]);
    let sub_ghz = has(&[
        "RF95", "SX1262", "SX1268", "LLCC68", "LR1110", "LR1120", "LR1121", "LR2021", "STM32WL",
        "SIM", "NONE",
    ]);
    let no_mini = has(&["LR1110", "LR1120", "LR1121"]);
    (ghz24, sub_ghz, no_mini)
}

fn preset(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let name = args(invocation);
    if name.is_empty() {
        write!(out, "OM: Usage: PRESET <name>. See HELP PRESET for list.")?;
        return Ok(());
    }
    let on_24 = context.lora().region == Region::Lora24.code();
    let target = find_preset(name, on_24);
    let Some(target) = target else {
        write!(out, "OM: Unknown Preset '{name}'")?;
        return Ok(());
    };
    if let Some(refusal) = preset_refusal(context.system().board.radio, &target) {
        write!(out, "{refusal}")?;
    } else {
        context.stage_lora(LoraStage::Manual {
            sf: target.sf,
            bw: target.bw,
            cr: target.cr,
            freq_mhz: target.freq,
            region: Some(target.region.code()),
        });
        write!(
            out,
            "OM: Preset '{name}' accepted ({}). SF:{} BW:{} CR:{} Freq:{:.4}MHz. Applying LIVE in 5s.",
            target.region.name(),
            target.sf,
            target.bw,
            target.cr,
            crate::fixed::Fixed(target.freq)
        )?;
    }
    Ok(())
}

/// The front end's LNA, as C++: a switchable one (Heltec V4.3 KCT8103L)
/// shows ENABLED or BYPASS, a fixed one (V4 GC1109) says so, and boards
/// without a front-end module (C++ `HAS_LORA_FEM` off) answer `NO_FEM`.
#[cfg(not(feature = "no-cmd-lna"))]
fn lna(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !args(invocation).is_empty() {
        return Err(CommandError::Usage);
    }
    match context.lna_control() {
        LnaControl::Switchable { enabled } => write!(
            out,
            "OM LNA: {}",
            if enabled { "ENABLED" } else { "BYPASS" }
        )?,
        LnaControl::Fixed => write!(out, "OM LNA: Hardware does not support LNA control")?,
        LnaControl::NoFem => write!(out, "OM LNA: NO_FEM")?,
    }
    Ok(())
}

/// `SETLNA ON|ENABLED|1` or `OFF|BYPASS|0` sets and saves
/// `lora.fem_lna_mode` on a switchable LNA (C++).
#[cfg(not(feature = "no-cmd-lna"))]
fn set_lna(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let value = args(invocation);
    if value.is_empty() {
        return Err(CommandError::Usage);
    }
    match context.lna_control() {
        LnaControl::Switchable { .. } => {
            let on = ["ON", "ENABLED", "1"]
                .iter()
                .any(|v| value.eq_ignore_ascii_case(v));
            let off = ["OFF", "BYPASS", "0"]
                .iter()
                .any(|v| value.eq_ignore_ascii_case(v));
            if on || off {
                context.set_lna(on);
                write!(
                    out,
                    "OM: LNA set to {}",
                    if on { "ENABLED" } else { "BYPASS" }
                )?;
            } else {
                write!(out, "OM: Invalid LNA param (ON|OFF|BYPASS)")?;
            }
        }
        LnaControl::Fixed => write!(out, "OM LNA: Hardware does not support LNA control")?,
        LnaControl::NoFem => write!(out, "OM LNA: NO_FEM")?,
    }
    Ok(())
}

fn lora_status(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !args(invocation).is_empty() {
        return Err(CommandError::Usage);
    }
    let radio = context.radio_status();
    let mut multi_sf = false;
    context.with_vault(&mut |vault| multi_sf = vault.u8(fields::MULTI_SF) != 0);
    // SETFSK/SETFLRC on: the LoRa values are parked; C++ shows what is on
    // the air (Jenny, 2026-10-16).
    if let Some(modem) = context.alt_modem() {
        let khz = |hz: u32| crate::fixed::Fixed(hz as f32 / 1000.0);
        let freq = crate::fixed::Fixed(radio.freq_mhz);
        let (preamble, bitrate_bps) = match modem {
            #[cfg(feature = "gfsk")]
            AltModem::Fsk(fsk) => {
                write!(
                    out,
                    "OM LORA Status:\nMode: FSK (GFSK)\nFreq: {freq:.3}MHz\nBR:{:.1}k dev:{:.1}k RXBW:{:.1}k",
                    khz(fsk.bitrate_bps),
                    khz(fsk.deviation_hz),
                    khz(fsk.rx_bandwidth_hz),
                )?;
                (fsk.preamble_bits, fsk.bitrate_bps)
            }
            AltModem::Flrc(flrc) => {
                let bitrate_bps = u32::from(flrc.bitrate_kbps) * 1000;
                write!(
                    out,
                    "OM LORA Status:\nMode: FLRC\nFreq: {freq:.3}MHz\nBR:{:.1}k CR:{} BT:{}",
                    khz(bitrate_bps),
                    flrc.cr_name(),
                    flrc.bt,
                )?;
                (flrc.preamble_bits, bitrate_bps)
            }
        };
        write!(
            out,
            "\nPre:{preamble} bits\nChipPwr:{}dBm\nMultiP:{} JC:{} JR:{} MSF:{}\nSpeed:{bitrate_bps} b/s",
            radio.chip_power_dbm,
            on_off(radio.jencore.is_some()),
            on_off(radio.jencore == Some(true)),
            on_off(radio.rnode),
            on_off(multi_sf),
        )?;
        return Ok(());
    }
    let symbol_ms = (1u32 << radio.sf) as f32 / radio.bw_khz;
    let preamble_ms = (f32::from(radio.preamble) * symbol_ms) as u32;
    let speed = (radio.bw_khz * 1000.0 * f32::from(radio.sf) * 4.0
        / ((1u32 << radio.sf) as f32 * f32::from(radio.cr))) as u32;
    let mut hybrid = heapless::String::<16>::new();
    match radio.hybrid {
        Some(on) => {
            let _ = write!(hybrid, "{}/0x14B4", if on { "ON" } else { "OFF" });
        }
        None => {
            let _ = hybrid.push_str("N/A");
        }
    }
    write!(
        out,
        "OM LORA Status:\nFreq: {:.3}MHz\nBW:{:.2}kHz SF:{} CR:{}\nPre:{} ({preamble_ms}ms)\nSlot:{}ms CW:3-8\nSW:0x{:02X} (Hyb:{hybrid})\nChipPwr:{}dBm\nMultiP:{} JC:{} JR:{} MSF:{}\nSpeed:{speed} b/s",
        crate::fixed::Fixed(radio.freq_mhz),
        crate::fixed::Fixed(radio.bw_khz),
        radio.sf,
        radio.cr,
        radio.preamble,
        radio.slot_ms,
        radio.sync_byte,
        radio.chip_power_dbm,
        on_off(radio.jencore.is_some()),
        on_off(radio.jencore == Some(true)),
        on_off(radio.rnode),
        on_off(multi_sf),
    )?;
    Ok(())
}

const fn on_off(on: bool) -> &'static str {
    if on {
        "ON"
    } else {
        "OFF"
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use super::*;
    use crate::command::CommandSpec;
    use crate::context::{RadioStatus, TestContext};
    use crate::invocation::parse;

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = spec.answer(&invocation, context, &mut response);
        response.reply().into()
    }

    #[test]
    fn roles_power_and_mqtt() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &SETROLE, "/nexus-local SETROLE rtr"),
            "OM: Role updated to rtr (2)."
        );
        assert_eq!(
            run(&mut context, &SETROLE, "/nexus-local SETROLE BASE ram"),
            "OM: Role set to BASE (12) in RAM (no reboot)."
        );
        assert_eq!(
            run(&mut context, &SETROLE, "/nexus-local SETROLE 14"),
            "OM: Invalid role '14'"
        );
        assert_eq!(
            run(&mut context, &SETPOWER, "/nexus-local SETPWR 30"),
            "OM: TX Power set to 30 dBm."
        );
        // atoi into int8_t: 300 wraps to 44.
        assert_eq!(
            run(&mut context, &SETPOWER, "/nexus-local SETPOWER 300"),
            "OM: Invalid Power (-9 to 31)"
        );
        assert_eq!(
            run(&mut context, &GETTXPOWER, "/nexus-local GETTXPOWER"),
            "OM TX Power:\nActive: 30 dBm\nChip: 30 dBm"
        );
        assert_eq!(
            run(&mut context, &IGNOREMQTT, "/nexus-local IGNORMQTT"),
            "OM: LoRa Ignore MQTT is OFF"
        );
        assert_eq!(
            run(&mut context, &IGNOREMQTT, "/nexus-local IGNOREMQTT 1"),
            "OM: LoRa Ignore MQTT set to ON"
        );
    }

    #[test]
    fn overrides_and_modem() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &SETPREAMBLE, "/nexus-local SETPRE"),
            "OM Preamble Override: 0"
        );
        assert_eq!(
            run(&mut context, &SETPREAMBLE, "/nexus-local SETPRE 32"),
            "OM: Preamble Length set to 32. Applying in 5s..."
        );
        assert_eq!(
            run(&mut context, &SETPREAMBLE, "/nexus-local SETPRE 5"),
            "OM: Invalid Preamble (6-1024)"
        );
        assert_eq!(
            run(&mut context, &SETSYNCWORD, "/nexus-local SETSW 0x12"),
            "OM: Sync Word set to 0x12. Applying in 5s..."
        );
        assert_eq!(
            run(&mut context, &SETSYNCWORD, "/nexus-local SETSW"),
            "OM Sync Word: 0x12 (override)"
        );
        assert_eq!(
            run(&mut context, &SETSYNCWORD, "/nexus-local SETSW zz"),
            "OM: Invalid SyncWord (0x00-0xFF, RESET)"
        );
        assert_eq!(
            run(&mut context, &SETSYNCWORD, "/nexus-local SETSW def"),
            "OM: Sync Word reset to default 0x2B. Applying in 5s..."
        );
        assert_eq!(
            run(
                &mut context,
                &SETLORA,
                "/nexus-local SETLORA 6 62 5 869.618"
            ),
            "OM: LoRa accepted. SF:6 BW:62 CR:5 Freq:869.6180MHz. Applying LIVE in 5s."
        );
        assert_eq!(
            run(&mut context, &SETLORA, "/nexus-local SETLORA 6 62 5 2450"),
            "OM: Invalid 2.4GHz params (SF:5-12, CR:5-8, BW:200|400|800|1600, Freq:2400-2500)"
        );
        context.system.board.radio = "SX1262";
        assert_eq!(
            run(&mut context, &SETLORA, "/nexus-local SETLORA 9 800 5 2450"),
            "OM: Cannot set 2.4GHz LoRa on this single-band radio."
        );
        context.system.board.radio = "LR2021";
        assert!(
            run(&mut context, &SETLORA, "/nexus-local SETLORA 9 800 5 2450")
                .starts_with("OM: LoRa accepted.")
        );
        assert_eq!(atof("869.618abc"), 869.618);
        assert_eq!(atof("x"), 0.0);
    }

    #[test]
    fn presets_by_band() {
        let mut context = TestContext::default();
        context.system.board.radio = "SX1262";
        assert_eq!(
            run(&mut context, &PRESET, "/nexus-local PRESET lf"),
            "OM: Preset 'lf' accepted (EU_868). SF:11 BW:250 CR:5 Freq:869.5250MHz. Applying LIVE in 5s."
        );
        assert_eq!(
            run(&mut context, &PRESET, "/nexus-local SETPRESET madrid24"),
            "OM: Cannot set 2.4GHz preset on this single-band radio."
        );
        assert_eq!(
            run(&mut context, &PRESET, "/nexus-local PRESET MINI-3"),
            "OM: Preset 'MINI-3' accepted (EU_866). SF:6 BW:31 CR:5 Freq:866.2188MHz. Applying LIVE in 5s."
        );
        assert_eq!(
            run(&mut context, &PRESET, "/nexus-local PRESET MaxiFast"),
            "OM: Maxi presets (BW 1000 kHz) need an LR2021."
        );
        context.system.board.radio = "LR2021";
        assert_eq!(
            run(&mut context, &PRESET, "/nexus-local PRESET MaxiFast"),
            "OM: Preset 'MaxiFast' accepted (EU_866). SF:7 BW:1000 CR:13 Freq:863.5250MHz. Applying LIVE in 5s."
        );
        context.system.board.radio = "SX1262";
        assert_eq!(
            run(&mut context, &PRESET, "/nexus-local PRESET nope"),
            "OM: Unknown Preset 'nope'"
        );
        assert_eq!(
            run(&mut context, &PRESET, "/nexus-local PRESET"),
            "OM: Usage: PRESET <name>. See HELP PRESET for list."
        );
    }

    #[test]
    #[cfg(not(feature = "no-cmd-lna"))]
    fn lna_without_fem() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &LNA, "/nexus-local LNA"),
            "OM LNA: NO_FEM"
        );
        assert_eq!(
            run(&mut context, &SETLNA, "/nexus-local SETLNA ON"),
            "OM LNA: NO_FEM"
        );
        assert_eq!(
            run(&mut context, &SETLNA, "/nexus-local SETLNA"),
            "OM: Usage: SETLNA <ON|OFF|BYPASS>"
        );
    }

    #[test]
    #[cfg(not(feature = "no-cmd-lna"))]
    fn lna_on_a_fixed_front_end() {
        let mut context = TestContext {
            lna: LnaControl::Fixed,
            ..Default::default()
        };
        let fixed = "OM LNA: Hardware does not support LNA control";
        assert_eq!(run(&mut context, &LNA, "/nexus-local LNA"), fixed);
        assert_eq!(run(&mut context, &SETLNA, "/nexus-local SETLNA OFF"), fixed);
    }

    #[test]
    #[cfg(not(feature = "no-cmd-lna"))]
    fn lna_switches_on_a_kct8103l() {
        let mut context = TestContext {
            lna: LnaControl::Switchable { enabled: true },
            ..Default::default()
        };
        assert_eq!(
            run(&mut context, &LNA, "/nexus-local LNA"),
            "OM LNA: ENABLED"
        );
        assert_eq!(
            run(&mut context, &SETLNA, "/nexus-local SETLNA bypass"),
            "OM: LNA set to BYPASS"
        );
        assert_eq!(
            run(&mut context, &LNA, "/nexus-local LNA"),
            "OM LNA: BYPASS"
        );
        assert_eq!(
            run(&mut context, &SETLNA, "/nexus-local SETLNA 1"),
            "OM: LNA set to ENABLED"
        );
        assert_eq!(context.lna, LnaControl::Switchable { enabled: true });
        assert_eq!(
            run(&mut context, &SETLNA, "/nexus-local SETLNA maybe"),
            "OM: Invalid LNA param (ON|OFF|BYPASS)"
        );
        assert_eq!(context.lna, LnaControl::Switchable { enabled: true });
    }

    #[test]
    fn lora_status_layout() {
        let mut context = TestContext {
            radio_status: RadioStatus {
                freq_mhz: 869.618,
                bw_khz: 62.5,
                sf: 6,
                cr: 5,
                preamble: 16,
                slot_ms: 12,
                sync_byte: 0x2B,
                chip_power_dbm: 21,
                hybrid: Some(false),
                jencore: None,
                rnode: false,
            },
            ..TestContext::default()
        };
        assert_eq!(
            run(&mut context, &LORA_STATUS, "/nexus-local LRS"),
            "OM LORA Status:\nFreq: 869.618MHz\nBW:62.50kHz SF:6 CR:5\nPre:16 (16ms)\nSlot:12ms CW:3-8\nSW:0x2B (Hyb:OFF/0x14B4)\nChipPwr:21dBm\nMultiP:OFF JC:OFF JR:OFF MSF:OFF\nSpeed:4687 b/s"
        );
    }
}
