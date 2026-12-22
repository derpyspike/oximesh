// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `SPLIT` (transmit some packets on a second preset), `APC` (less power
//! for close direct peers) and `SETFSK`/`SETFLRC` (alternative modems),
//! with the C++ texts. The node applies SPLIT and APC per packet.
//!
//! `ROOF_MSF` needs an LR2021 (concurrent receive on two SFs) and is
//! refused, as C++ does without one. `SETFLRC` needs an LR2021 too; no
//! OxiMesh driver has FSK, so `SETFSK` is refused (C++ accepts it on an
//! SX126x but its driver never switches modem).

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::args::{atof, atoi, skip_token};
use crate::context::{FlrcSetting, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

command!(
    SPLIT,
    ["SPLIT"],
    Radio,
    "SPLIT [OFF|ROOF|CLIENT|MSF <PRESET|SF> [PWR=<dBm>] [ECHO] [MESHRELAY] [NOZH]]",
    "Transmit some packets on a second preset",
    split
);
command!(
    APC,
    ["APC"],
    Radio,
    "APC [ON [MIN=<dBm>]|OFF|STATUS]",
    "Lower TX power for close direct peers",
    apc
);
command!(
    SETFSK,
    ["SETFSK", "SETFLRC"],
    Radio,
    "SETFSK|SETFLRC [OFF|<br_kbps> <cr 2|3|4> [bt 0|1|2] [preamble_bits]]",
    "Alternative modem: FLRC on an LR2021",
    setfsk
);

/// C++ `NexusSplitMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitMode {
    /// Off.
    Off,
    /// Rooftop: downlinks to indoor nodes on the second preset.
    Roof,
    /// Indoor client: everything we send on the second preset.
    Client,
    /// LR2021 concurrent receive (refused here).
    RoofMsf,
}

/// `USE_ZH_MASK`: only zero-hop nodes count as indoor.
pub const FLAG_ZERO_HOP: u8 = 1 << 0;
/// `INDOOR_ECHO`: also echo indoor uplinks on the indoor preset.
pub const FLAG_ECHO: u8 = 1 << 1;
/// `MESH_RELAY` (ROOF_MSF).
pub const FLAG_MESH_RELAY: u8 = 1 << 2;
/// `APC_EN`.
pub const FLAG_APC: u8 = 1 << 3;

/// C++ `NexusSplitConfig` (12 packed bytes in the vault).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitConfig {
    /// Mode byte.
    pub mode: u8,
    /// `FLAG_*`.
    pub flags: u8,
    /// Second preset.
    pub alt_sf: u8,
    /// See `alt_sf`.
    pub alt_cr: u8,
    /// Bandwidth code in kHz (31, 62, 125 ...).
    pub alt_bw: u16,
    /// MHz.
    pub alt_freq: f32,
    /// dBm on the second preset.
    pub alt_tx_power: i8,
    /// APC floor, dBm.
    pub apc_min_power: i8,
}

impl SplitConfig {
    /// From the vault bytes.
    pub fn decode(bytes: &[u8]) -> Self {
        let byte = |index: usize| bytes.get(index).copied().unwrap_or(0);
        Self {
            mode: byte(0),
            flags: byte(1),
            alt_sf: byte(2),
            alt_cr: byte(3),
            alt_bw: u16::from_le_bytes([byte(4), byte(5)]),
            alt_freq: f32::from_le_bytes([byte(6), byte(7), byte(8), byte(9)]),
            alt_tx_power: byte(10) as i8,
            apc_min_power: byte(11) as i8,
        }
    }

    /// The vault bytes.
    pub fn encode(&self) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0] = self.mode;
        out[1] = self.flags;
        out[2] = self.alt_sf;
        out[3] = self.alt_cr;
        out[4..6].copy_from_slice(&self.alt_bw.to_le_bytes());
        out[6..10].copy_from_slice(&self.alt_freq.to_le_bytes());
        out[10] = self.alt_tx_power as u8;
        out[11] = self.apc_min_power as u8;
        out
    }

    /// The mode, as C++ reads the byte.
    pub fn mode(&self) -> SplitMode {
        match self.mode {
            1 => SplitMode::Roof,
            2 => SplitMode::Client,
            3 => SplitMode::RoofMsf,
            _ => SplitMode::Off,
        }
    }

    /// Reads it from the vault.
    pub fn load(context: &mut dyn NexusContext) -> Self {
        let mut config = Self::decode(&[]);
        context.with_vault(&mut |vault| config = Self::decode(vault.bytes(fields::SPLIT_CONFIG)));
        config
    }

    fn store(&self, context: &mut dyn NexusContext) {
        let bytes = self.encode();
        context.with_vault(&mut |vault| vault.set_bytes(fields::SPLIT_CONFIG, &bytes));
    }
}

/// SPLIT-only preset spellings `PRESET` does not take.
const EXTRA_NAMES: &[(&str, &str)] = &[
    ("LONGMOD", "LM"),
    ("MEDIUMFAST", "MF"),
    ("MEDIUMSLOW", "MS"),
    ("SHORTPRO", "SP"),
    ("VERYLONGSLOW", "LS"),
    ("VLS", "LS"),
];

fn split(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    let mut config = SplitConfig::load(context);
    if p.is_empty() || p.eq_ignore_ascii_case("STATUS") {
        let mode = match config.mode() {
            SplitMode::RoofMsf => "ROOF_MSF",
            SplitMode::Roof => "ROOF_SPLIT",
            SplitMode::Client => "CLIENT_SPLIT",
            SplitMode::Off => "OFF",
        };
        write!(
            out,
            "OM SPLIT: Mode={mode} Alt=SF{}/{:.1}k/{:.3}MHz Pwr={} dBm Flags=0x{:02X}",
            config.alt_sf,
            crate::fixed::Fixed(f32::from(config.alt_bw)),
            crate::fixed::Fixed(config.alt_freq),
            config.alt_tx_power,
            config.flags
        )?;
        return Ok(());
    }
    if p.eq_ignore_ascii_case("OFF") {
        config.mode = 0;
        config.store(context);
        write!(out, "OM SPLIT: OFF (RAM). Run /nexus SAVE to persist.")?;
        return Ok(());
    }
    let mut tier_on = false;
    context.with_vault(&mut |vault| tier_on = vault.u8(fields::MULTI_SF) != 0);
    if tier_on {
        write!(out, "OM SPLIT: disable TIER first (/nexus TIER OFF)")?;
        return Ok(());
    }
    let (word, rest) = p.split_once(' ').unwrap_or((p, ""));
    let sub_mode = &word[..crate::response::floor_char_boundary(word, 15)];
    let mode = if sub_mode.eq_ignore_ascii_case("MSF") {
        SplitMode::RoofMsf
    } else if sub_mode.eq_ignore_ascii_case("ROOF") {
        SplitMode::Roof
    } else if sub_mode.eq_ignore_ascii_case("CLIENT") {
        SplitMode::Client
    } else {
        write!(
            out,
            "OM SPLIT: Unknown mode '{sub_mode}'. Use MSF, ROOF, CLIENT, or OFF."
        )?;
        return Ok(());
    };
    let rest = rest.trim_start_matches(' ');
    let (target, options) = rest.split_once(' ').unwrap_or((rest, ""));
    if target.is_empty() {
        write!(
            out,
            "OM SPLIT: Missing target preset/SF. Usage: SPLIT {sub_mode} <PRESET|SF> [PWR=<dBm>] [ECHO] [MESHRELAY]"
        )?;
        return Ok(());
    }
    let radio = context.radio_status();
    let on_24 = context.lora().region == 13; // RegionCode LORA_24
    let numeric = target.bytes().all(|b| b.is_ascii_digit()) && (5..=12).contains(&atoi(target));
    let sf_word = target.len() > 2
        && crate::args::starts_ci(target, "SF")
        && target.as_bytes()[2].is_ascii_digit()
        && !target.eq_ignore_ascii_case("SF24")
        && !target.eq_ignore_ascii_case("SF868");
    let (sf, bw, cr, freq) = if numeric || sf_word {
        let sf = atoi(if numeric { target } else { &target[2..] });
        (sf, bw_code(radio.bw_khz), radio.cr, radio.freq_mhz)
    } else {
        let name = EXTRA_NAMES
            .iter()
            .find(|(extra, _)| target.eq_ignore_ascii_case(extra))
            .map_or(target, |(_, alias)| alias);
        match super::setters::preset_link(name, on_24) {
            Some((sf, bw, cr, freq)) => (i32::from(sf), bw, cr, freq),
            None => {
                write!(out, "OM SPLIT: Unknown target preset '{target}'")?;
                return Ok(());
            }
        }
    };
    if !(5..=12).contains(&sf) {
        write!(out, "OM SPLIT: Invalid SF{} (must be 5..12)", sf as u8)?;
        return Ok(());
    }
    let mut power: i8 = -9;
    let mut flags = FLAG_ZERO_HOP;
    for token in options.split(' ').filter(|token| !token.is_empty()) {
        if crate::args::starts_ci(token, "PWR=") {
            // Range-checked before narrowing (review NX-09); the node also
            // holds it to the region limit when it transmits.
            power = atoi(&token[4..]).clamp(-9, 31) as i8;
        } else if token.eq_ignore_ascii_case("ECHO") {
            flags |= FLAG_ECHO;
        } else if token.eq_ignore_ascii_case("MESHRELAY") {
            flags |= FLAG_MESH_RELAY;
        } else if token.eq_ignore_ascii_case("NOZH") {
            flags &= !FLAG_ZERO_HOP;
        }
    }
    if mode == SplitMode::RoofMsf {
        write!(out, "OM SPLIT: ROOF_MSF requires LR2021 hardware.")?;
        return Ok(());
    }
    // C++ replaces the flags, so an APC setting goes with them.
    config.mode = if mode == SplitMode::Roof { 1 } else { 2 };
    config.flags = flags;
    config.alt_sf = sf as u8;
    config.alt_bw = bw;
    config.alt_cr = cr;
    config.alt_freq = freq;
    config.alt_tx_power = power;
    config.store(context);
    write!(
        out,
        "OM SPLIT: {sub_mode} configured (Alt=SF{sf}/{:.1}k/{freq:.3}MHz Pwr={power} dBm, RAM). Run /nexus SAVE to persist.",
        crate::fixed::Fixed(f32::from(bw)), freq = crate::fixed::Fixed(freq)
    )?;
    Ok(())
}

/// C++ `bwKHzToCode` (`MeshRadio.h`): the odd LoRa bandwidths by name,
/// the rest rounded.
pub fn bw_code(khz: f32) -> u16 {
    const ODD: [(f32, f32, u16); 11] = [
        (7.7, 7.9, 8),
        (10.3, 10.5, 10),
        (15.5, 15.7, 16),
        (20.7, 20.9, 21),
        (31.24, 31.26, 31),
        (41.6, 41.8, 42),
        (62.49, 62.51, 62),
        (203.12, 203.13, 200),
        (406.24, 406.26, 400),
        (812.49, 812.51, 800),
        (1624.99, 1625.01, 1600),
    ];
    ODD.iter()
        .find(|(low, high, _)| khz > *low && khz < *high)
        .map_or((khz + 0.5) as u16, |(_, _, code)| *code)
}

fn apc(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_start_matches(' ');
    let mut config = SplitConfig::load(context);
    if sub.is_empty() || sub.eq_ignore_ascii_case("STATUS") {
        write!(
            out,
            "OM APC: {} (Min: {} dBm)",
            if config.flags & FLAG_APC != 0 {
                "ON"
            } else {
                "OFF"
            },
            config.apc_min_power
        )?;
    } else if crate::args::starts_ci(sub, "ON") {
        config.flags |= FLAG_APC;
        // MIN= in any case, as every other keyword here (review NX-09).
        let at = sub
            .as_bytes()
            .windows(4)
            .position(|word| word.eq_ignore_ascii_case(b"MIN="));
        if let Some(at) = at {
            config.apc_min_power = atoi(&sub[at + 4..]).clamp(-9, 31) as i8;
        }
        config.store(context);
        write!(
            out,
            "OM APC: ON (Min: {} dBm, RAM). Run /nexus SAVE to persist.",
            config.apc_min_power
        )?;
    } else if sub.eq_ignore_ascii_case("OFF") {
        config.flags &= !FLAG_APC;
        config.store(context);
        write!(out, "OM APC: OFF (RAM). Run /nexus SAVE to persist.")?;
    } else {
        write!(out, "OM APC: Usage: APC [ON [MIN=<dBm>] | OFF | STATUS]")?;
    }
    Ok(())
}

/// C++ `SETFSK`/`SETFLRC`: RAM only, on until turned off, applied 5 s
/// later. OxiMesh has FLRC on the LR2021 and no FSK.
fn setfsk(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let flrc = invocation.command.eq_ignore_ascii_case("SETFLRC");
    let sub = invocation.args.trim_start_matches(' ');
    let has_flrc = context.system().board.radio == "LR2021";
    let current = context.flrc();
    if sub.eq_ignore_ascii_case("OFF")
        || sub.eq_ignore_ascii_case("RESET")
        || sub.eq_ignore_ascii_case("DEFAULT")
    {
        if current.is_none() {
            write!(out, "OM: Alt modem already off (LoRa).")?;
        } else {
            context.stage_flrc(None);
            write!(
                out,
                "OM: Alt modem disabled (back to LoRa). Applying in 5s..."
            )?;
        }
    } else if sub.is_empty() {
        let (mode, br, pre) = match current {
            Some(setting) => (
                "FLRC",
                f32::from(setting.bitrate_kbps),
                setting.preamble_bits,
            ),
            None => ("LORA", 0.0, 0),
        };
        write!(
            out,
            "OM Alt Modem: {mode} BR:{:.1}k dev:0.0k bw:0.0k pre:{pre} | caps:{}",
            crate::fixed::Fixed(br),
            if has_flrc { "FLRC " } else { "none" }
        )?;
    } else if !flrc || !has_flrc {
        write!(
            out,
            "OM: {} not supported on this radio",
            if flrc { "SETFLRC" } else { "SETFSK" }
        )?;
    } else {
        // SETFLRC <br_kbps> <cr 2|3|4> [bt 0|1|2] [preamble_bits], each
        // read as C's atof/atoi would; bt defaults to 2, the preamble to 16.
        let br = atof(sub);
        let rest = skip_token(sub);
        let cr = if rest.is_empty() { 0 } else { atoi(rest) };
        let rest = skip_token(rest);
        let bt = if rest.is_empty() { 2 } else { atoi(rest) };
        let rest = skip_token(rest);
        let pre = if rest.is_empty() { 16 } else { atoi(rest) };
        let whole = |value: f32| {
            value >= 0.0 && value <= f32::from(u16::MAX) && value == (value as u16) as f32
        };
        let setting = (whole(br) && (0..=255).contains(&cr) && (0..=255).contains(&bt))
            .then(|| FlrcSetting {
                bitrate_kbps: br as u16,
                cr: cr as u8,
                bt: bt as u8,
                preamble_bits: pre.clamp(0, i32::from(u16::MAX)) as u16,
            })
            .filter(FlrcSetting::valid);
        match setting {
            Some(setting) if context.stage_flrc(Some(setting)) => {
                write!(
                    out,
                    "OM: FLRC accepted. BR:{:.1}k CR:{} BT:{} PRE:{}. Applying LIVE in 5s.",
                    crate::fixed::Fixed(br),
                    setting.cr_name(),
                    setting.bt,
                    setting.preamble_bits
                )?;
            }
            Some(_) => write!(out, "OM: SETFLRC not supported on this radio")?,
            None => write!(
                out,
                "OM: Invalid FLRC params (LR2021 BR:260|325|520|650|1040|1300|2080|2600k, CR:2|3|4, BT:0|1|2, PRE:4-32 step 4)"
            )?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        response.reply().into()
    }

    #[test]
    fn split_texts() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT"),
            "OM SPLIT: Mode=OFF Alt=SF0/0.0k/0.000MHz Pwr=0 dBm Flags=0x00"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT ROOF"),
            "OM SPLIT: Missing target preset/SF. Usage: SPLIT ROOF <PRESET|SF> [PWR=<dBm>] [ECHO] [MESHRELAY]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT UP 7"),
            "OM SPLIT: Unknown mode 'UP'. Use MSF, ROOF, CLIENT, or OFF."
        );
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT ROOF NOPE"),
            "OM SPLIT: Unknown target preset 'NOPE'"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT ROOF SF13"),
            "OM SPLIT: Invalid SF13 (must be 5..12)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT MSF 9"),
            "OM SPLIT: ROOF_MSF requires LR2021 hardware."
        );
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT ROOF P7 PWR=-3 ECHO"),
            "OM SPLIT: ROOF configured (Alt=SF6/62.0k/869.618MHz Pwr=-3 dBm, RAM). Run /nexus SAVE to persist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT"),
            "OM SPLIT: Mode=ROOF_SPLIT Alt=SF6/62.0k/869.618MHz Pwr=-3 dBm Flags=0x03"
        );
        assert!(run(&mut context, "/nexus-local SPLIT CLIENT VLS NOZH")
            .starts_with("OM SPLIT: CLIENT configured (Alt=SF12/125.0k/869.525MHz Pwr=-9 dBm"));
        assert_eq!(
            run(&mut context, "/nexus-local SPLIT OFF"),
            "OM SPLIT: OFF (RAM). Run /nexus SAVE to persist."
        );
    }

    #[test]
    fn apc_and_alt_modems() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local APC"),
            "OM APC: OFF (Min: 0 dBm)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local APC ON MIN=2"),
            "OM APC: ON (Min: 2 dBm, RAM). Run /nexus SAVE to persist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local APC STATUS"),
            "OM APC: ON (Min: 2 dBm)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local APC X"),
            "OM APC: Usage: APC [ON [MIN=<dBm>] | OFF | STATUS]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local APC OFF"),
            "OM APC: OFF (RAM). Run /nexus SAVE to persist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETFSK"),
            "OM Alt Modem: LORA BR:0.0k dev:0.0k bw:0.0k pre:0 | caps:none"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETFLRC 650"),
            "OM: SETFLRC not supported on this radio"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETFSK 50"),
            "OM: SETFSK not supported on this radio"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETFSK OFF"),
            "OM: Alt modem already off (LoRa)."
        );
        assert_eq!(context.flrc, None);
    }

    #[test]
    fn setflrc_on_an_lr2021() {
        let mut context = TestContext::default();
        context.system.board.radio = "LR2021";
        assert_eq!(
            run(&mut context, "/nexus-local SETFLRC"),
            "OM Alt Modem: LORA BR:0.0k dev:0.0k bw:0.0k pre:0 | caps:FLRC "
        );
        // no FSK on any OxiMesh radio
        assert_eq!(
            run(&mut context, "/nexus-local SETFSK 50"),
            "OM: SETFSK not supported on this radio"
        );
        let invalid = "OM: Invalid FLRC params (LR2021 BR:260|325|520|650|1040|1300|2080|2600k, CR:2|3|4, BT:0|1|2, PRE:4-32 step 4)";
        for bad in [
            "SETFLRC 650",
            "SETFLRC 1000 3",
            "SETFLRC 650 5",
            "SETFLRC 650 3 3",
            "SETFLRC 650 3 2 36",
            "SETFLRC 650 3 2 18",
            "SETFLRC 650.5 3",
        ] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local {bad}")),
                invalid,
                "{bad}"
            );
        }
        assert_eq!(context.flrc, None);
        assert_eq!(
            run(&mut context, "/nexus-local SETFLRC 650 3"),
            "OM: FLRC accepted. BR:650.0k CR:3/4 BT:2 PRE:16. Applying LIVE in 5s."
        );
        assert_eq!(
            context.flrc,
            Some(FlrcSetting {
                bitrate_kbps: 650,
                cr: 3,
                bt: 2,
                preamble_bits: 16
            })
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETFLRC 2600 4 0 32"),
            "OM: FLRC accepted. BR:2600.0k CR:1/1 BT:0 PRE:32. Applying LIVE in 5s."
        );
        assert_eq!(
            run(&mut context, "/nexus-local SETFLRC"),
            "OM Alt Modem: FLRC BR:2600.0k dev:0.0k bw:0.0k pre:32 | caps:FLRC "
        );
        assert!(run(&mut context, "/nexus-local LRS").starts_with(
            "OM LORA Status:\nMode: FLRC\nFreq: 0.000MHz\nBR:2600.0k CR:1/1 BT:0\nPre:32 bits\n"
        ));
        assert!(run(&mut context, "/nexus-local LRS").ends_with("\nSpeed:2600000 b/s"));
        // SETFSK OFF turns FLRC off too, as in C++
        assert_eq!(
            run(&mut context, "/nexus-local SETFSK OFF"),
            "OM: Alt modem disabled (back to LoRa). Applying in 5s..."
        );
        assert_eq!(context.flrc, None);
    }
}
