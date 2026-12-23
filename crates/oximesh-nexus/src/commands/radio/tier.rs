// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `TIER`: the LR2021 multi-SF tier table, as C++ `NexusCommands.cpp`.
//!
//! The table lives in the Nexus vault in RAM (`multi_sf` and
//! `tier_channels`, laid out as C++), so `/nexus SAVE` persists it
//! and a C++ vault's table survives OxiMesh. The radio side (switching the
//! main LoRa link for a preset, `APPLY`, clearing the side detectors) goes
//! through [`NexusContext::tier_radio`].
//!
//! The command itself is built only with the `tier` feature (LR2021
//! boards); the vault hook always is.
#![cfg_attr(not(any(test, feature = "tier")), allow(dead_code, unused_imports))]

use core::fmt::Write as _;

use oximesh_hybrid::multi_sf::{
    self, parse_protocol, protocol, protocol_name, validate, MultiSfConfig, Preset, TierChannels,
    TierConfig, DEFAULT_POWER, MAIN_TX_SLOT, NO_TX_SLOT,
};
use oximesh_store::nexus_vault::{fields, NexusVault};

use crate::args::{atoi, skip_token};
use crate::command::{Category, CommandSpec, Scope};
use crate::commands::channels::find_channel_by_name_or_index;
use crate::context::{NexusContext, TierRadio};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// C++ `MAX_NUM_CHANNELS`.
const MAX_CHANNELS: u8 = crate::commands::channels::MAX_CHANNELS;

/// The usage of `TIER`, for its replies too.
const TIER_USAGE: &str = "TIER [STATUS|MADRID|CAT|EU868|MAIN <proto> <sync>|SIDE <1-3> <SF5-12> <proto> <sync>|SIDE <1-3> OFF|CLEAR|OFF|APPLY|SAVE|TX <MAIN|1-3|SF5-12>|TXCHANNEL <ch> <1-3|SF5-12|OFF>|CR <MAIN|1-3|SF5-12> <5-14|OFF>|MCTX <MAIN|1-3|SF5-12|AUTO>]";

/// `TIER`.
pub const TIER: CommandSpec = CommandSpec {
    names: &["TIER"],
    usage: help_text!(TIER_USAGE),
    summary: help_text!("LR2021 multi-SF protocol tiers"),
    category: Category::Radio,
    scope: Scope::Any,
    run: tier,
};

/// The table from the vault in RAM.
fn load(context: &mut dyn NexusContext) -> (MultiSfConfig, TierChannels) {
    let mut config = MultiSfConfig::default();
    let mut channels = TierChannels::default();
    context.with_vault(&mut |vault| {
        config = read_config(vault);
        channels = read_channels(vault);
    });
    (config, channels)
}

fn read_config(vault: &NexusVault) -> MultiSfConfig {
    MultiSfConfig::decode(vault.bytes(fields::MULTI_SF).try_into().expect("25 bytes"))
}

fn read_channels(vault: &NexusVault) -> TierChannels {
    TierChannels::decode(
        vault
            .bytes(fields::TIER_CHANNELS)
            .try_into()
            .expect("36 bytes"),
        MAX_CHANNELS,
    )
}

#[inline(never)]
fn store_config(context: &mut dyn NexusContext, config: &MultiSfConfig) {
    context.with_vault(&mut |vault| vault.set_bytes(fields::MULTI_SF, &config.encode()));
}

fn store_channels(context: &mut dyn NexusContext, channels: &TierChannels) {
    context.with_vault(&mut |vault| vault.set_bytes(fields::TIER_CHANNELS, &channels.encode()));
}

/// `splitConfig.mode = NEXUS_SPLIT_OFF`: TIER and SPLIT share the TX hook.
fn split_off(vault: &mut NexusVault) {
    let mut split = [0u8; 12];
    split.copy_from_slice(vault.bytes(fields::SPLIT_CONFIG));
    split[0] = 0;
    vault.set_bytes(fields::SPLIT_CONFIG, &split);
}

/// C++ `loadVault` for the TIER fields: an enabled table that does not fit
/// the configured LoRa link is switched off (and SPLIT off whenever TIER is
/// on); the channel overrides are rebuilt, dropping bad entries. Called at
/// boot and by `LOAD`.
pub fn on_vault_loaded(vault: &mut NexusVault, lora_sf: u32, lora_bw_code: u32) {
    let mut config = read_config(vault);
    if config.enabled != 0 {
        split_off(vault);
        let bw_khz = multi_sf::bw_code_to_khz(lora_bw_code as u16);
        if validate(&config, lora_sf as u8, bw_khz).is_err() {
            config.enabled = 0;
            vault.set_bytes(fields::MULTI_SF, &config.encode());
        }
    }
    let channels = read_channels(vault);
    vault.set_bytes(fields::TIER_CHANNELS, &channels.encode());
}

/// C++ `copyCommandToken`: the next token, or `None` when missing or not
/// shorter than `cap`.
fn token<'a>(rest: &mut &'a str, cap: usize) -> Option<&'a str> {
    let text = rest.trim_start_matches([' ', '\t']);
    let end = text.find([' ', '\t']).unwrap_or(text.len());
    *rest = &text[end..];
    (end > 0 && end < cap).then_some(&text[..end])
}

/// C++ `strtol(text, &end, base)` that must consume the whole token.
fn strtol_whole(text: &str, base: u32) -> Option<i64> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (radix, digits) = if base == 0 {
        if let Some(hex) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            (16, hex)
        } else if digits.len() > 1 && digits.starts_with('0') {
            (8, &digits[1..])
        } else {
            (10, digits)
        }
    } else {
        (base, digits)
    };
    if digits.is_empty() {
        return None;
    }
    let value = i64::from_str_radix(digits, radix).ok()?;
    Some(if negative { -value } else { value })
}

/// `strncasecmp(sub, word, n) == 0 && (sub[n] == '\0' || sub[n] == ' ')`.
fn word_rest<'a>(sub: &'a str, word: &str) -> Option<&'a str> {
    let head = sub.get(..word.len())?;
    let rest = &sub[word.len()..];
    (head.eq_ignore_ascii_case(word) && (rest.is_empty() || rest.starts_with(' '))).then_some(rest)
}

fn syncword(text: &str) -> Option<u8> {
    strtol_whole(text, 0)
        .filter(|value| (1..=255).contains(value))
        .map(|value| value as u8)
}

fn tier(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++ matches `TIER CHUTIL` before its TIER command, on every board.
    if invocation.args.trim().eq_ignore_ascii_case("CHUTIL") {
        return super::chutil::chutil(context, out);
    }
    // C++ compiles TIER only for LR2021 boards (`#if USE_LR2021`); anywhere
    // else it is an unknown command. Builds without the `tier` feature (the
    // other radios) leave the code out too.
    if !cfg!(any(test, feature = "tier")) || context.system().board.radio != "LR2021" {
        writeln!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Err(CommandError::UnknownCommand);
    }
    #[cfg(any(test, feature = "tier"))]
    {
        tier_lr2021(invocation, context, out)
    }
    #[cfg(not(any(test, feature = "tier")))]
    {
        unreachable!()
    }
}

/// TIER on an LR2021 board.
#[cfg(any(test, feature = "tier"))]
fn tier_lr2021(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_start_matches(' ');
    let is = |word: &str| sub.eq_ignore_ascii_case(word);
    let (main_sf, bw_khz) = context.tier_link();
    let (mut config, mut channels) = load(context);

    if sub.is_empty() || is("STATUS") {
        write_status(out, &config, &channels, main_sf, bw_khz)?;
    } else if is("MADRID") {
        stage_preset(context, out, &multi_sf::MADRID)?;
    } else if is("CAT") || is("CATALONIA") || is("CATALUNYA") {
        stage_preset(context, out, &multi_sf::CATALONIA)?;
    } else if is("EU868") || is("EU") || is("DE") {
        stage_preset(context, out, &multi_sf::EU868)?;
    } else if let Some(mut rest) = word_rest(sub, "MAIN") {
        let protocol = token(&mut rest, 24).and_then(parse_protocol);
        let sync = token(&mut rest, 16);
        match (protocol, sync) {
            (Some(protocol), Some(sync)) => match syncword(sync) {
                None => write!(out, "OM TIER: invalid syncword (use 0xNN)")?,
                Some(sync) => {
                    config.enabled = 1;
                    config.main_protocol = protocol;
                    config.main_syncword = sync;
                    config.main_tx_power = DEFAULT_POWER;
                    config.set_main_cr(0);
                    config.set_meshcore_tx(config.meshcore_tx());
                    if config.meshtastic_tx_slot == 0 && config.side_count == 0 {
                        config.meshtastic_tx_slot = NO_TX_SLOT;
                    }
                    // TX on main needs a main tier that carries Meshtastic.
                    if config.meshtastic_tx_slot == MAIN_TX_SLOT
                        && !multi_sf::carries(protocol, multi_sf::protocol::MESHTASTIC)
                    {
                        config.meshtastic_tx_slot = NO_TX_SLOT;
                    }
                    store_config(context, &config);
                    write!(
                        out,
                        "OM TIER: main = SF{main_sf}/{}:0x{sync:02X} (main SF comes from SETLORA; run TIER APPLY)",
                        protocol_name(protocol)
                    )?;
                }
            },
            _ => write!(
                out,
                "OM TIER: usage: MAIN <MESHTASTIC|RNODE|MESHCORE|DOUBLESHARED|TRIPLESHARED> <syncword>"
            )?,
        }
    } else if let Some(rest) = word_rest(sub, "SIDE") {
        side(context, out, &mut config, rest, main_sf)?;
    } else if is("CLEAR") {
        config = MultiSfConfig {
            meshtastic_tx_slot: NO_TX_SLOT,
            ..MultiSfConfig::default()
        };
        store_config(context, &config);
        store_channels(context, &TierChannels::default());
        context.with_vault(&mut split_off);
        context.tier_radio(TierRadio::Clear);
        write!(out, "OM TIER: table cleared (main LoRa config unchanged)")?;
    } else if is("OFF") {
        config.enabled = 0;
        store_config(context, &config);
        context.with_vault(&mut split_off);
        context.tier_radio(TierRadio::Clear);
        write!(
            out,
            "OM TIER: OFF (side detectors cleared; main LoRa config unchanged)."
        )?;
    } else if is("APPLY") {
        match validate(&config, main_sf, bw_khz) {
            Err(reason) => write!(out, "OM TIER: rejected: {reason}")?,
            Ok(()) => {
                let ok = context.tier_radio(TierRadio::Apply);
                write!(
                    out,
                    "OM TIER: {}",
                    if ok { "applied" } else { "apply failed" }
                )?;
            }
        }
    } else if is("SAVE") {
        // The vault is only ever written by /nexus SAVE (Jenny, 2026-11-30):
        // TIER keeps its settings in RAM until then.
        write!(out, "OM TIER: not saved here; /nexus SAVE keeps the vault")?;
    } else if let Some(rest) = word_rest(sub, "TXCHANNEL") {
        tx_channel(
            context,
            out,
            &config,
            &mut channels,
            rest.trim_start_matches(' '),
        )?;
    } else if let Some(rest) = word_rest(sub, "CR") {
        if !set_coding_rate(&mut config, rest, main_sf) {
            write!(
                out,
                "OM TIER: CR <MAIN|1-3|SF> <5-8|9|10|12 (long)|13|14 (LR2021 only)|OFF>"
            )?;
            return Ok(());
        }
        store_config(context, &config);
        write_status(out, &config, &channels, main_sf, bw_khz)?;
    } else if let Some(rest) = word_rest(sub, "MCTX") {
        let rest = rest.trim();
        let tier = tier_target(&config, rest, main_sf);
        config.set_meshcore_tx(tier);
        if config.meshcore_tx().is_none() && !rest.eq_ignore_ascii_case("AUTO") {
            write!(out, "OM TIER: MCTX needs a MeshCore tier or AUTO")?;
            return Ok(());
        }
        store_config(context, &config);
        write_status(out, &config, &channels, main_sf, bw_khz)?;
    } else if let Some(arg) = sub
        .get(..3)
        .filter(|head| head.eq_ignore_ascii_case("TX "))
        .map(|_| sub[3..].trim_start_matches(' '))
    {
        let main = arg.eq_ignore_ascii_case("MAIN")
            || arg.trim_end() == "0"
            || atoi(arg) == i32::from(main_sf);
        if main {
            // OxiMesh only (Jenny, 2026-12-21): C++ accepts sides only.
            if config.enabled != 0
                && multi_sf::carries(config.main_protocol, multi_sf::protocol::MESHTASTIC)
            {
                config.meshtastic_tx_slot = MAIN_TX_SLOT;
                store_config(context, &config);
                write!(out, "OM TIER: Meshtastic TX tier = main / SF{main_sf}")?;
            } else {
                write!(
                    out,
                    "OM TIER: TX on main needs a MESHTASTIC or TRIPLESHARED main tier"
                )?;
            }
            return Ok(());
        }
        match config.meshtastic_side(atoi(arg)) {
            Some((slot, sf)) => {
                config.meshtastic_tx_slot = slot as u8;
                store_config(context, &config);
                write!(out, "OM TIER: Meshtastic TX tier = {} / SF{sf}", slot + 1)?;
            }
            None => write!(
                out,
                "OM TIER: TX target must be MAIN, side 1-{} or an SF5-12 Meshtastic side",
                config.side_count
            )?,
        }
    } else {
        write!(out, "OM TIER: usage: {}", TIER_USAGE)?;
    }
    Ok(())
}

fn write_status(
    out: &mut Response,
    config: &MultiSfConfig,
    channels: &TierChannels,
    main_sf: u8,
    bw_khz: f32,
) -> core::fmt::Result {
    write!(
        out,
        "OM TIER: {} main=SF{main_sf}/{}:0x{:02X}",
        if config.enabled != 0 { "ON" } else { "OFF" },
        protocol_name(config.main_protocol),
        config.main_syncword,
    )?;
    write_cr(out, config.reserved)?;
    write!(out, " sides={} tx=", config.side_count)?;
    match config.meshtastic_tx_slot {
        NO_TX_SLOT => write!(out, "0")?,
        MAIN_TX_SLOT => write!(out, "main")?,
        slot => write!(out, "{}", i32::from(slot) + 1)?,
    }
    // OxiMesh only, so shown only when set.
    match config.meshcore_tx() {
        None => {}
        Some(0) => write!(out, " mctx=main")?,
        Some(side) => write!(out, " mctx={side}")?,
    }
    write!(out, " txch={}", channels.len())?;
    // C++ loops over side_count, which a stored table may set above 3.
    for (index, tier) in config.sides().iter().enumerate() {
        write!(
            out,
            " | {}:SF{}/{}:0x{:02X}",
            index + 1,
            tier.sf,
            protocol_name(tier.protocol),
            tier.syncword
        )?;
        write_cr(out, tier.flags)?;
    }
    if config.enabled != 0 {
        match validate(config, main_sf, bw_khz) {
            Ok(()) => write!(out, " [OK]")?,
            Err(reason) => write!(out, " [{reason}]")?,
        }
    }
    Ok(())
}

/// A tier's `TIER CR` in `STATUS`, when it has one.
fn write_cr(out: &mut Response, bits: u8) -> core::fmt::Result {
    match multi_sf::tier_cr(bits) {
        Some(cr) => write!(out, "/CR{cr}"),
        None => Ok(()),
    }
}

/// The tier a `CR` or `MCTX` target names: 0 the main one, 1..=3 a side.
fn tier_target(config: &MultiSfConfig, target: &str, main_sf: u8) -> Option<u8> {
    if config.enabled == 0 {
        return None;
    }
    if target.eq_ignore_ascii_case("MAIN") {
        return Some(0);
    }
    config.tier_at(sf_number(target)? as i32, main_sf)
}

/// `8` or `SF8`.
fn sf_number(text: &str) -> Option<i64> {
    let digits = match text.get(..2) {
        Some(head) if head.eq_ignore_ascii_case("SF") => &text[2..],
        _ => text,
    };
    strtol_whole(digits, 10)
}

/// `TIER CR <MAIN|1-3|SF5-12> <5-14|OFF>` (OxiMesh only, Jenny,
/// 2026-12-23): the coding rate everything sent on that tier has. False when
/// there is no such tier or rate.
fn set_coding_rate(config: &mut MultiSfConfig, mut rest: &str, main_sf: u8) -> bool {
    let tier = token(&mut rest, 8).and_then(|target| tier_target(config, target, main_sf));
    let cr = token(&mut rest, 8).and_then(|cr| {
        if cr.eq_ignore_ascii_case("OFF") {
            return Some(0);
        }
        multi_sf::tier_cr(strtol_whole(cr, 10).filter(|cr| (5..=14).contains(cr))? as u8)
    });
    let (Some(tier), Some(cr)) = (tier, cr) else {
        return false;
    };
    match tier.checked_sub(1) {
        None => config.set_main_cr(cr),
        Some(side) => config.side[usize::from(side)].flags = cr,
    }
    true
}

/// `stageTierPreset`.
fn stage_preset(
    context: &mut dyn NexusContext,
    out: &mut Response,
    preset: &Preset,
) -> core::fmt::Result {
    let mut config = preset.config;
    context.with_vault(&mut split_off);
    if let Err(reason) = validate(&config, preset.sf, preset.bw_khz) {
        config.enabled = 0;
        store_config(context, &config);
        return write!(out, "OM TIER: {} rejected: {reason}", preset.label);
    }
    store_config(context, &config);
    context.tier_radio(TierRadio::StageLora {
        sf: preset.sf,
        bw_khz: preset.bw_khz,
        freq_mhz: preset.freq_mhz,
        bridges: preset.bridges,
    });
    write!(
        out,
        "OM TIER: {} staged ({}). Applying in 5s. Run /nexus SAVE.",
        preset.label, preset.description
    )
}

/// `TIER SIDE <1-3> <SF5-12> <proto> <sync>` and `TIER SIDE <1-3> OFF`.
fn side(
    context: &mut dyn NexusContext,
    out: &mut Response,
    config: &mut MultiSfConfig,
    rest: &str,
    main_sf: u8,
) -> core::fmt::Result {
    let rest = rest.trim_start_matches(' ');
    let slot = atoi(rest);
    let rest = skip_token(rest);
    if !(1..=3).contains(&slot) {
        return write!(out, "OM TIER: side slot must be 1..3");
    }
    let index = (slot - 1) as u8;

    if rest.eq_ignore_ascii_case("OFF") {
        if index >= config.side_count {
            return write!(out, "OM TIER: side {slot} is not configured");
        }
        let count = usize::from(config.side_count).min(multi_sf::MAX_SIDE);
        // MCTX follows its side, or goes back to AUTO with it.
        let meshcore = match config.meshcore_tx() {
            Some(side) if i32::from(side) == slot => None,
            Some(side) if i32::from(side) > slot => Some(side - 1),
            other => other,
        };
        config
            .side
            .copy_within(usize::from(index) + 1..count, usize::from(index));
        config.side_count -= 1;
        config.set_meshcore_tx(meshcore);
        if config.meshtastic_tx_slot == index {
            config.meshtastic_tx_slot = NO_TX_SLOT;
        } else if usize::from(config.meshtastic_tx_slot) < multi_sf::MAX_SIDE
            && config.meshtastic_tx_slot > index
        {
            config.meshtastic_tx_slot -= 1;
        }
        if config.side_count == 0 {
            config.enabled = 0;
        }
        store_config(context, config);
        return write!(out, "OM TIER: side {slot} removed");
    }

    let mut cursor = rest;
    let sf_token = token(&mut cursor, 8);
    let protocol_token = token(&mut cursor, 24);
    let sync_token = token(&mut cursor, 16);
    let parsed = match (sf_token, protocol_token, sync_token) {
        (Some(sf), Some(protocol), Some(sync)) => sf_number(sf)
            .filter(|sf| (5..=12).contains(sf))
            .zip(parse_protocol(protocol))
            .map(|(sf, protocol)| (sf as u8, protocol, sync)),
        _ => None,
    };
    let Some((sf, protocol, sync)) = parsed else {
        return write!(
            out,
            "OM TIER: usage: SIDE <1-3> <SF5-12> <MESHTASTIC|RNODE|MESHCORE|DOUBLESHARED|TRIPLESHARED> <syncword>"
        );
    };
    let Some(sync) = syncword(sync) else {
        return write!(out, "OM TIER: invalid syncword (use 0xNN)");
    };
    if slot > i32::from(config.side_count) + 1 {
        return write!(out, "OM TIER: add sides in order from 1");
    }
    if config.main_protocol == protocol::NONE {
        return write!(out, "OM TIER: set MAIN first");
    }
    if sf <= main_sf {
        return write!(out, "OM TIER: side SF must be higher than main SF{main_sf}");
    }
    let duplicate = config
        .sides()
        .iter()
        .enumerate()
        .any(|(i, tier)| i != usize::from(index) && tier.enabled != 0 && tier.sf == sf);
    if duplicate {
        return write!(out, "OM TIER: duplicate side SF{sf}");
    }
    config.side[usize::from(index)] = TierConfig {
        enabled: 1,
        sf,
        syncword: sync,
        protocol,
        tx_power: DEFAULT_POWER,
        flags: 0,
    };
    if slot as u8 > config.side_count {
        config.side_count = slot as u8;
    }
    config.enabled = 1;
    config.set_meshcore_tx(config.meshcore_tx());
    if config.meshtastic_tx_slot == NO_TX_SLOT && multi_sf::carries(protocol, protocol::MESHTASTIC)
    {
        config.meshtastic_tx_slot = index;
    }
    store_config(context, config);
    write!(
        out,
        "OM TIER: side {slot} = SF{sf}/{}:0x{sync:02X}",
        protocol_name(protocol)
    )
}

fn tx_channel(
    context: &mut dyn NexusContext,
    out: &mut Response,
    config: &MultiSfConfig,
    channels: &mut TierChannels,
    rest: &str,
) -> core::fmt::Result {
    if rest.is_empty() || rest.eq_ignore_ascii_case("STATUS") {
        let names = context.channels();
        write!(out, "OM TIER: TXCHANNEL {}", channels.len())?;
        for (i, entry) in channels.iter().enumerate() {
            let name = names
                .iter()
                .find(|channel| channel.index == entry.channel)
                .map(|channel| channel.name.as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("?");
            let separator = if i == 0 { " | " } else { ", " };
            write!(out, "{separator}ch{}({name})=SF{}", entry.channel, entry.sf)?;
        }
        return Ok(());
    }

    let (channel, next) = find_channel_by_name_or_index(context, rest);
    let Some(channel) = channel else {
        return write!(out, "OM TIER: unknown channel");
    };
    let names = context.channels();
    let name = names
        .iter()
        .find(|entry| entry.index == channel)
        .map(|entry| entry.name.clone())
        .unwrap_or_default();
    if name.is_empty() {
        return write!(out, "OM TIER: channel {channel} has no name");
    }
    if next.eq_ignore_ascii_case("OFF") {
        if channels.clear(channel) {
            store_channels(context, channels);
            return write!(out, "OM TIER: TXCHANNEL '{name}' cleared");
        }
        return write!(out, "OM TIER: no override for '{name}'");
    }
    let target = (!next.is_empty())
        .then(|| config.meshtastic_side(atoi(next)))
        .flatten();
    let Some((slot, sf)) = target else {
        return write!(
            out,
            "OM TIER: target must be a Meshtastic side 1-3 or SF5-12"
        );
    };
    if !channels.set(channel, sf) {
        return write!(out, "OM TIER: TXCHANNEL table full");
    }
    store_channels(context, channels);
    write!(
        out,
        "OM TIER: ch {channel} '{name}' -> tier {} / SF{sf}",
        slot + 1
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn lr2021() -> TestContext {
        let mut context = TestContext::default();
        context.system.board.radio = "LR2021";
        context.lora.spread_factor = 5;
        context.lora.bandwidth = 62;
        context
    }

    fn run(context: &mut TestContext, line: &str) -> String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (TIER.run)(&invocation, context, &mut response);
        let mut text = String::new();
        text.push_str(response.reply());
        text
    }

    extern crate std;
    use std::string::String;

    #[test]
    fn tier_is_unknown_without_an_lr2021() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local TIER STATUS"),
            "OM: Unknown command 'TIER STATUS'\n"
        );
    }

    #[test]
    fn madrid_goes_into_the_vault_bytes() {
        let mut context = lr2021();
        assert_eq!(
            run(&mut context, "/nexus-local TIER MADRID"),
            "OM TIER: Madrid staged (SF5 JenRNode main, SF6/7 Meshtastic, SF8 MeshCore; Meshtastic TX SF7). Applying in 5s. Run /nexus SAVE."
        );
        assert_eq!(
            context.vault.bytes(fields::MULTI_SF),
            &multi_sf::MADRID.config.encode()
        );
        assert_eq!(
            context.tier_actions[0],
            TierRadio::StageLora {
                sf: 5,
                bw_khz: 62.5,
                freq_mhz: 869.618,
                bridges: true
            }
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER"),
            "OM TIER: ON main=SF5/RNODE:0x12 sides=3 tx=2 txch=0 | 1:SF6/MESHTASTIC:0x2B | 2:SF7/MESHTASTIC:0x2B | 3:SF8/MESHCORE:0x12/CR8 [OK]"
        );
        // The main SF is the live one: on SF6 the table no longer fits.
        context.lora.spread_factor = 6;
        assert!(run(&mut context, "/nexus-local TIER STATUS")
            .ends_with("[side SF must be higher than the main SF]"));
    }

    #[test]
    fn main_side_tx_and_off_edit_the_table() {
        let mut context = lr2021();
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 1 SF6 MT 0x2B"),
            "OM TIER: set MAIN first"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER MAIN RNODE 0x12"),
            "OM TIER: main = SF5/RNODE:0x12 (main SF comes from SETLORA; run TIER APPLY)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 2 7 MT 0x2B"),
            "OM TIER: add sides in order from 1"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 1 5 MT 0x2B"),
            "OM TIER: side SF must be higher than main SF5"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 1 sf6 mesh 0x2B"),
            "OM TIER: side 1 = SF6/MESHTASTIC:0x2B"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 2 8 MC 18"),
            "OM TIER: side 2 = SF8/MESHCORE:0x12"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 3 8 MT 0x2B"),
            "OM TIER: duplicate side SF8"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 3 9 MT 0x100"),
            "OM TIER: invalid syncword (use 0xNN)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER TX 2"),
            "OM TIER: TX target must be MAIN, side 1-2 or an SF5-12 Meshtastic side"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER TX 6"),
            "OM TIER: Meshtastic TX tier = 1 / SF6"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER"),
            "OM TIER: ON main=SF5/RNODE:0x12 sides=2 tx=1 txch=0 | 1:SF6/MESHTASTIC:0x2B | 2:SF8/MESHCORE:0x12 [OK]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 1 OFF"),
            "OM TIER: side 1 removed"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER"),
            "OM TIER: ON main=SF5/RNODE:0x12 sides=1 tx=0 txch=0 | 1:SF8/MESHCORE:0x12 [OK]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER SIDE 3 OFF"),
            "OM TIER: side 3 is not configured"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER OFF"),
            "OM TIER: OFF (side detectors cleared; main LoRa config unchanged)."
        );
        assert!(run(&mut context, "/nexus-local TIER").starts_with("OM TIER: OFF main="));
        assert_eq!(
            run(&mut context, "/nexus-local TIER CLEAR"),
            "OM TIER: table cleared (main LoRa config unchanged)"
        );
        let mut cleared = [0u8; 25];
        cleared[5] = 0xFF;
        assert_eq!(context.vault.bytes(fields::MULTI_SF), &cleared);
        assert!(run(&mut context, "/nexus-local TIER BOGUS")
            .starts_with("OM TIER: usage: TIER [STATUS|"));
    }

    #[test]
    fn tx_main_needs_a_meshtastic_main_tier() {
        let mut context = lr2021();
        run(&mut context, "/nexus-local TIER MADRID");
        // MADRID's main is RNode only.
        for arg in ["MAIN", "0", "5"] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local TIER TX {arg}")),
                "OM TIER: TX on main needs a MESHTASTIC or TRIPLESHARED main tier"
            );
        }
        assert_eq!(
            run(&mut context, "/nexus-local TIER TX foo"),
            "OM TIER: TX target must be MAIN, side 1-3 or an SF5-12 Meshtastic side"
        );
        run(&mut context, "/nexus-local TIER MAIN TRIPLESHARED 0x1B");
        for arg in ["main", "0", "5"] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local TIER TX {arg}")),
                "OM TIER: Meshtastic TX tier = main / SF5"
            );
        }
        assert_eq!(
            run(&mut context, "/nexus-local TIER"),
            "OM TIER: ON main=SF5/TRIPLESHARED:0x1B sides=3 tx=main txch=0 | 1:SF6/MESHTASTIC:0x2B | 2:SF7/MESHTASTIC:0x2B | 3:SF8/MESHCORE:0x12/CR8 [OK]"
        );
        let config = read_config(&context.vault);
        assert!(config.main_tx());
        assert_eq!(config.tx_tier(), None);
        // Removing a side leaves TX on main.
        run(&mut context, "/nexus-local TIER SIDE 1 OFF");
        assert!(run(&mut context, "/nexus-local TIER").contains(" tx=main "));
        // A main tier without Meshtastic drops it back to the first side.
        run(&mut context, "/nexus-local TIER MAIN RNODE 0x12");
        assert!(run(&mut context, "/nexus-local TIER").contains(" tx=0 "));
    }

    #[test]
    fn cr_sets_each_tiers_coding_rate() {
        let mut context = lr2021();
        const USAGE: &str =
            "OM TIER: CR <MAIN|1-3|SF> <5-8|9|10|12 (long)|13|14 (LR2021 only)|OFF>";
        assert_eq!(run(&mut context, "/nexus-local TIER CR MAIN 8"), USAGE);
        run(&mut context, "/nexus-local TIER MADRID");
        for args in ["MAIN 5", "SF6 9", "7 12"] {
            run(&mut context, &std::format!("/nexus-local TIER CR {args}"));
        }
        // It answers with the new STATUS.
        assert_eq!(
            run(&mut context, "/nexus-local TIER CR 3 13"),
            "OM TIER: ON main=SF5/RNODE:0x12/CR5 sides=3 tx=2 txch=0 | 1:SF6/MESHTASTIC:0x2B/CR9 | 2:SF7/MESHTASTIC:0x2B/CR12 | 3:SF8/MESHCORE:0x12/CR13 [OK]"
        );
        for bad in [
            "", "9 8", "4 8", "x 8", "3", "3 11", "3 4", "3 15", "3 0", "3 21", "3 -3", "3 x",
        ] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local TIER CR {bad}")),
                USAGE,
                "{bad}"
            );
        }
        assert_eq!(read_config(&context.vault).cr_at(8, 5), Some(13));
        assert!(
            run(&mut context, "/nexus-local TIER CR 8 off").ends_with("| 3:SF8/MESHCORE:0x12 [OK]")
        );
        assert_eq!(read_config(&context.vault).cr_at(8, 5), None);
        // A new main tier starts without a CR.
        run(&mut context, "/nexus-local TIER MAIN RNODE 0x12");
        assert_eq!(read_config(&context.vault).cr_at(5, 5), None);
    }

    #[test]
    fn mctx_picks_the_meshcore_tier_and_follows_it() {
        let mut context = lr2021();
        run(&mut context, "/nexus-local TIER MADRID");
        for bad in ["", "MAIN", "7", "1", "9", "x"] {
            assert_eq!(
                run(&mut context, &std::format!("/nexus-local TIER MCTX {bad}")),
                "OM TIER: MCTX needs a MeshCore tier or AUTO",
                "{bad}"
            );
        }
        run(&mut context, "/nexus-local TIER MAIN DOUBLESHARED 0x12");
        assert!(
            run(&mut context, "/nexus-local TIER MCTX main").contains(" tx=2 mctx=main txch=0 ")
        );
        assert!(run(&mut context, "/nexus-local TIER MCTX SF8").contains(" tx=2 mctx=3 txch=0 "));
        // Side 3 becomes side 2, and MCTX with it; its CR too.
        run(&mut context, "/nexus-local TIER SIDE 1 OFF");
        let config = read_config(&context.vault);
        assert_eq!(config.meshcore_tx(), Some(2));
        assert_eq!(config.cr_at(8, 5), Some(8));
        // Its side gone, or no longer MeshCore: AUTO again.
        run(&mut context, "/nexus-local TIER SIDE 2 OFF");
        assert_eq!(read_config(&context.vault).reserved, 0);
        run(&mut context, "/nexus-local TIER MCTX MAIN");
        run(&mut context, "/nexus-local TIER MAIN RNODE 0x12");
        assert_eq!(read_config(&context.vault).reserved, 0);
        run(&mut context, "/nexus-local TIER MAIN DOUBLESHARED 0x12");
        assert!(run(&mut context, "/nexus-local TIER MCTX 0").contains(" mctx=main "));
        assert!(!run(&mut context, "/nexus-local TIER MCTX auto").contains("mctx"));
    }

    #[test]
    fn txchannel_overrides_are_stored() {
        let mut context = lr2021();
        run(&mut context, "/nexus-local TIER MADRID");
        // The test context has channel 0 "NarrowPlus" and channel 1 "Nexus".
        assert_eq!(
            run(&mut context, "/nexus-local TIER TXCHANNEL nexus 6"),
            "OM TIER: ch 1 'Nexus' -> tier 1 / SF6"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER TXCHANNEL 1 3"),
            "OM TIER: target must be a Meshtastic side 1-3 or SF5-12"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER TXCHANNEL"),
            "OM TIER: TXCHANNEL 1 | ch1(Nexus)=SF6"
        );
        assert_eq!(
            &context.vault.bytes(fields::TIER_CHANNELS)[..8],
            &[1, 0, 0, 0, 1, 6, 0, 0]
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER TXCHANNEL Nexus OFF"),
            "OM TIER: TXCHANNEL 'Nexus' cleared"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TIER TXCHANNEL 7 6"),
            "OM TIER: unknown channel"
        );
    }

    #[test]
    fn save_and_apply() {
        let mut context = lr2021();
        // TIER SAVE writes nothing: only /nexus SAVE saves the vault.
        assert_eq!(
            run(&mut context, "/nexus-local TIER SAVE"),
            "OM TIER: not saved here; /nexus SAVE keeps the vault"
        );
        assert_eq!(context.saves, 0);

        assert!(run(&mut context, "/nexus-local TIER MADRID").contains("Madrid staged"));
        assert_eq!(
            run(&mut context, "/nexus-local TIER APPLY"),
            "OM TIER: applied"
        );
        context.tier_radio_ok = false;
        assert_eq!(
            run(&mut context, "/nexus-local TIER APPLY"),
            "OM TIER: apply failed"
        );
        context.lora.spread_factor = 7;
        assert_eq!(
            run(&mut context, "/nexus-local TIER APPLY"),
            "OM TIER: rejected: side SF must be higher than the main SF"
        );
    }

    #[test]
    fn load_switches_off_a_table_that_does_not_fit_and_cleans_overrides() {
        let mut vault = NexusVault::default();
        vault.set_bytes(fields::MULTI_SF, &multi_sf::MADRID.config.encode());
        let mut split = [0u8; 12];
        split[0] = 2;
        vault.set_bytes(fields::SPLIT_CONFIG, &split);
        let mut raw = [0u8; 36];
        raw[0] = 9;
        raw[4..8].copy_from_slice(&[1, 7, 0, 0]);
        raw[8..12].copy_from_slice(&[8, 7, 0, 0]); // channel 8: dropped
        vault.set_bytes(fields::TIER_CHANNELS, &raw);

        // Fits SF5 / 62.5 kHz: kept on; SPLIT goes off.
        let mut fits = vault.clone();
        on_vault_loaded(&mut fits, 5, 62);
        assert_eq!(fits.u8(fields::MULTI_SF), 1);
        assert_eq!(fits.bytes(fields::SPLIT_CONFIG)[0], 0);
        assert_eq!(
            &fits.bytes(fields::TIER_CHANNELS)[..12],
            &[1, 0, 0, 0, 1, 7, 0, 0, 0, 0, 0, 0]
        );

        // SF6 main: disabled, the rest of the table kept.
        on_vault_loaded(&mut vault, 6, 62);
        assert_eq!(vault.u8(fields::MULTI_SF), 0);
        assert_eq!(
            &vault.bytes(fields::MULTI_SF)[1..],
            &multi_sf::MADRID.config.encode()[1..]
        );

        // A disabled table leaves SPLIT alone.
        let mut off = NexusVault::default();
        off.set_bytes(fields::SPLIT_CONFIG, &split);
        on_vault_loaded(&mut off, 6, 62);
        assert_eq!(off.bytes(fields::SPLIT_CONFIG)[0], 2);
    }

    #[test]
    fn c_parsing_helpers() {
        assert_eq!(strtol_whole("0x2B", 0), Some(0x2B));
        assert_eq!(strtol_whole("022", 0), Some(18));
        assert_eq!(strtol_whole("18", 0), Some(18));
        assert_eq!(strtol_whole("0x", 0), None);
        assert_eq!(strtol_whole("7a", 10), None);
        assert_eq!(atoi("12abc"), 12);
        assert_eq!(atoi("x"), 0);
        assert_eq!(skip_token("  1 SF6 MT"), "SF6 MT");
        let mut rest = "MESHTASTIC 0x2B extra";
        assert_eq!(token(&mut rest, 24), Some("MESHTASTIC"));
        assert_eq!(token(&mut rest, 3), None); // too long for the buffer
    }
}
