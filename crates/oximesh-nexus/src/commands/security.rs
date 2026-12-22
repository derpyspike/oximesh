// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Security commands with the C++ texts: `SECURITY`/`SEC`, `SKEY`,
//! `TRUSTED`, `FEATURES` and `CHECKSIG`. Settings live in the vault (RAM
//! until `SAVE`).

use core::fmt::Write as _;

use heapless::String;
use oximesh_store::nexus_vault::{fields, NexusVault};

use crate::args::{atoi, strtol};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};
use crate::security::{bit, skey_base64, skey_hex, REPLAY_RING_SIZE};

command!(
    SECURITY,
    ["SECURITY", "SEC"],
    Security,
    "SEC [<bit> ON|OFF|AFX <0-7>|ON|OFF]",
    "Command security switches",
    security
);
command!(
    SKEY,
    ["SKEY"],
    Security,
    "SKEY <1-4> <hex64|base64|OFF>",
    "Secondary trusted keys",
    skey
);
command!(
    TRUSTED,
    ["TRUSTED"],
    Security,
    "TRUSTED [<0-1> [<channel>|OFF]]",
    "Extra trusted (Nexus) channels",
    trusted
);
command!(
    FEATURES,
    ["FEATURES"],
    Security,
    "FEATURES [LIST|OFF|0x<hex>|<name> [ON|OFF]]",
    "Feature switches",
    features
);
command!(
    CHECKSIG,
    ["CHECKSIG"],
    Security,
    "CHECKSIG",
    "Show the command packet's signature",
    checksig
);

fn unknown(invocation: &Invocation<'_>, out: &mut Response) -> Result<(), CommandError> {
    write!(out, "OM: Unknown command '{}'", invocation.line)?;
    Err(CommandError::UnknownCommand)
}

/// A token of at most `max` bytes, then the text after it.
fn token(text: &str, max: usize) -> (&str, &str) {
    let end = text.find(' ').unwrap_or(text.len());
    let take = floor_char_boundary(&text[..end], max);
    (&text[..take], &text[take..])
}

fn on_off(value: bool) -> &'static str {
    if value {
        "ON "
    } else {
        "off"
    }
}

/// The bit names and their aliases.
const BITS: [(&str, &[&str], u32); 7] = [
    ("REQ_SIG", &["REQ_SIG", "RSIG", "RS"], bit::REQUIRE_SIG),
    ("ALLOW_DM", &["ALLOW_DM", "AD", "ADM"], bit::ALLOW_DM),
    ("SILENT_LOG", &["SILENT_LOG", "SL", "SIL"], bit::SILENT_LOG),
    (
        "AUTO_FAV_NEXUS",
        &["AUTO_FAV_NEXUS", "AFN", "AN"],
        bit::AUTO_FAV_NEXUS,
    ),
    (
        "AUTO_FAV_TRUSTED",
        &["AUTO_FAV_TRUSTED", "AFT", "AT"],
        bit::AUTO_FAV_TRUSTED,
    ),
    (
        "AUTO_FAV_EXTRA",
        &["AUTO_FAV_EXTRA", "AFX"],
        bit::AUTO_FAV_EXTRA,
    ),
    ("BYPASS_RP", &["BYPASS_RP", "BRP"], bit::BYPASS_RP),
];

fn security(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    if !p.is_empty() {
        let (sub, rest) = token(p, 23);
        let (arg, _) = token(rest.trim_start_matches(' '), 7);
        let target = BITS
            .iter()
            .find(|(_, names, _)| names.iter().any(|name| name.eq_ignore_ascii_case(sub)))
            .map(|&(_, _, flag)| Some(flag))
            .or_else(|| {
                // Bare SEC ON|OFF: every bit at once (`None`).
                (arg.is_empty()
                    && (sub.eq_ignore_ascii_case("on") || sub.eq_ignore_ascii_case("off")))
                .then_some(None)
            });
        match target {
            Some(flag) => {
                let mut extra_channel = None;
                let turn = if arg.eq_ignore_ascii_case("on") {
                    Some(true)
                } else if arg.eq_ignore_ascii_case("off") {
                    Some(false)
                } else if flag == Some(bit::AUTO_FAV_EXTRA) && !arg.is_empty() {
                    match arg.as_bytes() {
                        [digit @ b'0'..=b'7'] => {
                            extra_channel = Some(u32::from(digit - b'0'));
                            Some(true)
                        }
                        _ => {
                            write!(out, "OM SECURITY: AUTO_FAV_EXTRA channel must be 0-7")?;
                            return Ok(());
                        }
                    }
                } else if flag.is_none() {
                    Some(sub.eq_ignore_ascii_case("on"))
                } else {
                    None
                };
                context.with_vault(&mut |vault| {
                    let mut mask = vault.u32(fields::NEXUS_SECURITY_BITMASK);
                    match (flag, turn) {
                        (None, Some(true)) => {
                            mask = bit::REQUIRE_SIG
                                | bit::ALLOW_DM
                                | bit::SILENT_LOG
                                | bit::AUTO_FAV_NEXUS
                                | bit::AUTO_FAV_TRUSTED;
                        }
                        (None, _) => mask = 0,
                        (Some(flag), turn) => {
                            if let Some(channel) = extra_channel {
                                mask &= !bit::AUTO_FAV_EXTRA_CH_MASK;
                                mask |= channel << bit::AUTO_FAV_EXTRA_CH_SHIFT;
                            }
                            match turn {
                                Some(true) => mask |= flag,
                                Some(false) => mask &= !flag,
                                None => {}
                            }
                        }
                    }
                    vault.set_u32(fields::NEXUS_SECURITY_BITMASK, mask);
                });
                // A change answers with the confirmation C++ writes (and
                // then overwrites with the overview); OxiMesh keeps it.
                if turn.is_some() {
                    let mut mask = 0;
                    context.with_vault(&mut |vault| {
                        mask = vault.u32(fields::NEXUS_SECURITY_BITMASK);
                    });
                    match extra_channel {
                        Some(channel) => write!(
                            out,
                            "OM SECURITY: AUTO_FAV_EXTRA ON ch{channel} -> 0x{mask:08X} (run /nexus SAVE to persist)"
                        )?,
                        None => {
                            let name = BITS
                                .iter()
                                .find(|&&(_, _, bit)| Some(bit) == flag)
                                .map_or("ALL", |&(name, _, _)| name);
                            write!(
                                out,
                                "OM SECURITY: {name} -> 0x{mask:08X} (run /nexus SAVE to persist)"
                            )?;
                        }
                    }
                    return Ok(());
                }
            }
            None => {
                write!(
                    out,
                    "OM SECURITY: unknown bit '{sub}' (valid: REQ_SIG/RSIG/RS, ALLOW_DM/AD/ADM, SILENT_LOG/SL/SIL, AUTO_FAV_NEXUS/AFN/AN, AUTO_FAV_TRUSTED/AFT/AT, AUTO_FAV_EXTRA/AFX, BYPASS_RP/BRP)"
                )?;
                return Ok(());
            }
        }
    }
    // C++ answers every accepted form with the overview.
    let mut mask = 0;
    context.with_vault(&mut |vault| mask = vault.u32(fields::NEXUS_SECURITY_BITMASK));
    let on = |flag: u32| mask & flag != 0;
    write!(
        out,
        "OM SECURITY:\n REQ_SIG:{}\n ALLOW_DM:{}\n SILENT:{}\n FAV_NX:{}\n FAV_TR:{}\n FAV_XT:{} ch{}\n BYPASS_RP:{} ({}/{REPLAY_RING_SIZE})",
        on_off(on(bit::REQUIRE_SIG)),
        on_off(on(bit::ALLOW_DM)),
        on_off(on(bit::SILENT_LOG)),
        on_off(on(bit::AUTO_FAV_NEXUS)),
        on_off(on(bit::AUTO_FAV_TRUSTED)),
        if on(bit::AUTO_FAV_EXTRA) { "ON" } else { "off" },
        (mask & bit::AUTO_FAV_EXTRA_CH_MASK) >> bit::AUTO_FAV_EXTRA_CH_SHIFT,
        on_off(on(bit::BYPASS_RP)),
        context.replay_count(),
    )?;
    Ok(())
}

fn skey(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++ only knows "SKEY <...>".
    if !invocation.line.contains(' ') {
        return unknown(invocation, out);
    }
    let p = invocation.args.trim_start_matches(' ');
    let index = atoi(p);
    let input = p[p.find(' ').unwrap_or(p.len())..].trim_start_matches(' ');
    if !(1..=4).contains(&index) {
        write!(out, "OM: Invalid SKEY index (1-4)")?;
        return Ok(());
    }
    let slot = (index - 1) as usize;
    let key = if input.eq_ignore_ascii_case("OFF") || input.eq_ignore_ascii_case("WIPE") {
        Some([0u8; 32])
    } else {
        let input = input.strip_prefix('!').unwrap_or(input);
        if input.len() == 64 {
            skey_hex(input)
        } else {
            skey_base64(input)
        }
    };
    let Some(key) = key else {
        write!(out, "OM: SKEY Error - Invalid Hex (64) or Base64 format")?;
        return Ok(());
    };
    context.with_vault(&mut |vault| {
        let mut keys = [0u8; 128];
        keys.copy_from_slice(vault.bytes(fields::SECONDARY_KEYS));
        keys[slot * 32..slot * 32 + 32].copy_from_slice(&key);
        vault.set_bytes(fields::SECONDARY_KEYS, &keys);
    });
    if key == [0u8; 32] && (input.eq_ignore_ascii_case("OFF") || input.eq_ignore_ascii_case("WIPE"))
    {
        write!(out, "OM: SKEY {index} wiped.")?;
    } else {
        write!(out, "OM: SKEY {index} updated.")?;
    }
    Ok(())
}

/// Trusted channel slot `slot`: (on, name).
pub fn trusted_slot(vault: &NexusVault, slot: usize) -> (bool, String<16>) {
    let names = vault.bytes(fields::TRUSTED_CH_NAMES);
    let raw = &names[slot * 16..slot * 16 + 16];
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    (
        vault.bytes(fields::TRUSTED_CH_ACTIVE)[slot] != 0,
        String::try_from(core::str::from_utf8(&raw[..end]).unwrap_or("")).unwrap_or_default(),
    )
}

fn trusted(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut slots: [(bool, String<16>); 2] = Default::default();
    context.with_vault(&mut |vault| slots = [trusted_slot(vault, 0), trusted_slot(vault, 1)]);
    let state = |on: bool| if on { "ON" } else { "OFF" };
    let p = invocation.args.trim_start_matches(' ');
    if p.is_empty() {
        write!(
            out,
            "OM TRUSTED Slots:\n[0] {} ({})\n[1] {} ({})",
            slots[0].1,
            state(slots[0].0),
            slots[1].1,
            state(slots[1].0)
        )?;
        return Ok(());
    }
    let (slot_text, rest) = token(p, 7);
    let name = rest.trim_start_matches(' ');
    // Not a number is no slot, not slot 0 as C++ `atoi` (review M-15).
    let slot = strtol(slot_text).0.map_or(-1, |slot| slot.clamp(-1, 2));
    if !(0..2).contains(&slot) {
        write!(out, "OM: Invalid slot (0-1)")?;
        return Ok(());
    }
    let slot = slot as usize;
    if name.is_empty() {
        write!(
            out,
            "OM TRUSTED [{slot}]: {} ({})",
            slots[slot].1,
            state(slots[slot].0)
        )?;
        return Ok(());
    }
    let disable = name.eq_ignore_ascii_case("OFF");
    let name = &name[..floor_char_boundary(name, 15)];
    context.with_vault(&mut |vault| {
        let mut active = [0u8; 2];
        active.copy_from_slice(vault.bytes(fields::TRUSTED_CH_ACTIVE));
        active[slot] = u8::from(!disable);
        vault.set_bytes(fields::TRUSTED_CH_ACTIVE, &active);
        if !disable {
            let mut names = [0u8; 32];
            names.copy_from_slice(vault.bytes(fields::TRUSTED_CH_NAMES));
            let entry = &mut names[slot * 16..slot * 16 + 16];
            entry.fill(0);
            entry[..name.len()].copy_from_slice(name.as_bytes());
            vault.set_bytes(fields::TRUSTED_CH_NAMES, &names);
        }
    });
    if disable {
        write!(out, "OM: Trusted Slot {slot} DISABLED")?;
    } else {
        write!(out, "OM: Trusted Slot {slot} -> '{name}'")?;
    }
    Ok(())
}

/// FEATURES bits (C++ `FEATURE_*`): bit, reply name, accepted names.
const FEATURE_BITS: [(u64, &str, &[&str]); 7] = [
    (
        1 << 0,
        "FORWARD_OPAQUE_TO_PHONE",
        &["FORWARD_OPAQUE_TO_PHONE", "OPAQUE", "OPAQ"],
    ),
    (
        1 << 1,
        "FORWARD_FOREIGN_PKI_TO_PHONE",
        &["FORWARD_FOREIGN_PKI_TO_PHONE", "FOREIGN_PKI", "PKI"],
    ),
    (
        1 << 2,
        "DISABLE_AGC_RESET",
        &["DISABLE_AGC_RESET", "DISABLEAGCRESET", "AGCRESET", "AGC"],
    ),
    (1 << 3, "LATEBASE", &["LATEBASE", "LBASE", "LB"]),
    (
        1 << 4,
        "RAW_TUNNEL_TO_PHONE",
        &["RAW_TUNNEL_TO_PHONE", "RAW_TUNNEL", "RAW"],
    ),
    (1 << 5, "BASEFILL", &["BASEFILL", "BFILL"]),
    (1 << 6, "BASEEARLY", &["BASEEARLY", "BEARLY"]),
];

fn hex64(mask: u64) -> String<20> {
    let mut text = String::new();
    let _ = write!(text, "0x{:08X}{:08X}", mask >> 32, mask & 0xFFFF_FFFF);
    text
}

/// C++ `strtoull(text, &end, 16)`: digits read and overflow.
fn hex_prefix(text: &str) -> (usize, Option<u64>) {
    let digits = text
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(text.len());
    (digits, u64::from_str_radix(&text[..digits], 16).ok())
}

fn features(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_start_matches(' ');
    let mut mask = 0;
    context.with_vault(&mut |vault| mask = vault.u64(fields::FEATURES_MASK));
    let set = |context: &mut dyn NexusContext, value: u64| {
        context.with_vault(&mut |vault| vault.set_u64(fields::FEATURES_MASK, value));
    };
    if sub.is_empty() || sub.eq_ignore_ascii_case("LIST") {
        let state = |flag: u64| if mask & flag != 0 { "ON" } else { "off" };
        write!(
            out,
            "OM FEATURES: {}\nOPAQUE:{} PKI:{} DISABLE_AGC_RESET:{} RAW:{}\nLATEBASE:{} BASEFILL:{} BASEEARLY:{}",
            hex64(mask),
            state(1 << 0),
            state(1 << 1),
            state(1 << 2),
            state(1 << 4),
            state(1 << 3),
            state(1 << 5),
            state(1 << 6),
        )?;
        return Ok(());
    }
    if sub.eq_ignore_ascii_case("OFF") {
        set(context, 0);
        write!(out, "OM FEATURES: off (mask=0x0)")?;
        return Ok(());
    }
    let hex = if let Some(digits) = sub.strip_prefix("0x").or_else(|| sub.strip_prefix("0X")) {
        // All of it must be hex (C++ strtoull takes "0x12zz" as 0x12).
        let (count, value) = hex_prefix(digits);
        Some(if count == 0 || count != digits.len() {
            None
        } else {
            value
        })
    } else if !sub.is_empty() && sub.len() <= 16 && sub.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex_prefix(sub).1)
    } else {
        None
    };
    match hex {
        Some(Some(value)) => {
            set(context, value);
            write!(out, "OM FEATURES: {}", hex64(value))?;
            return Ok(());
        }
        Some(None) => {
            write!(out, "OM FEATURES: bad hex '{sub}'")?;
            return Ok(());
        }
        None => {}
    }
    let (name, verb) = match sub.find(' ') {
        Some(space) => (
            &sub[..floor_char_boundary(&sub[..space], 47)],
            Some(sub[space + 1..].trim_start_matches(' ')),
        ),
        None => (&sub[..floor_char_boundary(sub, 47)], None),
    };
    let Some(&(flag, display, _)) = FEATURE_BITS
        .iter()
        .find(|(_, _, names)| names.iter().any(|known| known.eq_ignore_ascii_case(name)))
    else {
        write!(
            out,
            "OM FEATURES: unknown name '{name}' (try OPAQUE / PKI / AGC / RAW / LATEBASE / BASEFILL / BASEEARLY)"
        )?;
        return Ok(());
    };
    let turn_on = match verb.filter(|verb| !verb.is_empty()) {
        None => true,
        Some(verb) if verb.eq_ignore_ascii_case("ON") => true,
        Some(verb) if verb.eq_ignore_ascii_case("OFF") => false,
        // C++ returns here without replying; OxiMesh answers (Jenny,
        // 2026-11-28: FEATURES and SECURITY always answer).
        Some(verb) => {
            write!(out, "OM FEATURES: bad verb '{verb}' (ON|OFF)")?;
            return Ok(());
        }
    };
    let value = if turn_on { mask | flag } else { mask & !flag };
    set(context, value);
    write!(
        out,
        "OM FEATURES: {display} {} (mask={})",
        if turn_on { "ON" } else { "off" },
        hex64(value)
    )?;
    Ok(())
}

fn checksig(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.is_empty() {
        return unknown(invocation, out);
    }
    let signature = context.request_signature();
    let full = signature.size == 64;
    let upstream = match (signature.size, full) {
        (0, _) => "📄",
        (_, true) if signature.upstream_verified => "✅",
        (_, true) => "🚫",
        _ => "📄",
    };
    let mut trusted = String::<40>::new();
    match &signature.trusted {
        Some(label) => {
            let _ = write!(trusted, "✅ {label}");
        }
        None => {
            let _ = trusted.push_str(if full { "🚫" } else { "📄" });
        }
    }
    // C++ means the upstream emoji here, but compares a failed check
    // against ❌ and so shows 📄; OxiMesh shows 🚫.
    let prefix = upstream;
    out.set_bare();
    write!(
        out,
        "{prefix} OM CHECKSIG:\n  {} B\n  Upstream: {upstream}\n  Trusted:  {trusted}",
        signature.size
    )?;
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

    fn run(context: &mut TestContext, line: &str) -> StdString {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        let first = response
            .pages(crate::Signature::Unsigned)
            .next()
            .map(|m| StdString::from(m.as_str()))
            .unwrap_or_default();
        first
    }

    const OFF: &str = "🔴 OM SECURITY:\n REQ_SIG:off\n ALLOW_DM:off\n SILENT:off\n FAV_NX:off\n FAV_TR:off\n FAV_XT:off ch0\n BYPASS_RP:off (0/256)";

    #[test]
    fn security_switches() {
        let mut context = TestContext::default();
        assert_eq!(run(&mut context, "/nexus-local SEC"), OFF);
        assert_eq!(
            run(&mut context, "/nexus-local SECURITY rs on"),
            "🔴 OM SECURITY: REQ_SIG -> 0x00000001 (run /nexus SAVE to persist)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SEC AFX 3"),
            "🔴 OM SECURITY: AUTO_FAV_EXTRA ON ch3 -> 0x000001C1 (run /nexus SAVE to persist)"
        );
        // A bit without ON/OFF shows the overview.
        assert!(run(&mut context, "/nexus-local SEC RS").contains(" FAV_XT:ON ch3\n"));
        assert_eq!(
            run(&mut context, "/nexus-local SEC AFX 9"),
            "🔴 OM SECURITY: AUTO_FAV_EXTRA channel must be 0-7"
        );
        assert!(run(&mut context, "/nexus-local SEC BOGUS on")
            .starts_with("🔴 OM SECURITY: unknown bit 'BOGUS'"));
        assert_eq!(
            run(&mut context, "/nexus-local SEC on"),
            "🔴 OM SECURITY: ALL -> 0x0000001F (run /nexus SAVE to persist)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local SEC off"),
            "🔴 OM SECURITY: ALL -> 0x00000000 (run /nexus SAVE to persist)"
        );
        assert_eq!(run(&mut context, "/nexus-local SEC"), OFF);
    }

    #[test]
    fn keys_channels_features() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local SKEY 5 x"),
            "🔴 OM: Invalid SKEY index (1-4)"
        );
        let hex = "00".repeat(31) + "01";
        assert_eq!(
            run(&mut context, &std::format!("/nexus-local SKEY 2 !{hex}")),
            "🔴 OM: SKEY 2 updated."
        );
        assert_eq!(context.vault.bytes(fields::SECONDARY_KEYS)[63], 1);
        assert_eq!(
            run(&mut context, "/nexus-local SKEY 2 wipe"),
            "🔴 OM: SKEY 2 wiped."
        );
        assert_eq!(
            run(&mut context, "/nexus-local SKEY 1 abc"),
            "🔴 OM: SKEY Error - Invalid Hex (64) or Base64 format"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRUSTED 1 Ops"),
            "🔴 OM: Trusted Slot 1 -> 'Ops'"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRUSTED 1"),
            "🔴 OM TRUSTED [1]: Ops (ON)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRUSTED 1 off"),
            "🔴 OM: Trusted Slot 1 DISABLED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRUSTED 2"),
            "🔴 OM: Invalid slot (0-1)"
        );
        // Not a number is no slot, not slot 0 (M-15).
        assert_eq!(
            run(&mut context, "/nexus-local TRUSTED ops Admins"),
            "🔴 OM: Invalid slot (0-1)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local TRUSTED"),
            "🔴 OM TRUSTED Slots:\n[0]  (OFF)\n[1] Ops (OFF)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES agc"),
            "🔴 OM FEATURES: DISABLE_AGC_RESET ON (mask=0x0000000000000004)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES bfill"),
            "🔴 OM FEATURES: BASEFILL ON (mask=0x0000000000000024)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES BASEEARLY ON"),
            "🔴 OM FEATURES: BASEEARLY ON (mask=0x0000000000000064)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES"),
            "🔴 OM FEATURES: 0x0000000000000064\nOPAQUE:off PKI:off DISABLE_AGC_RESET:ON RAW:off\nLATEBASE:off BASEFILL:ON BASEEARLY:ON"
        );
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES 0x18"),
            "🔴 OM FEATURES: 0x0000000000000018"
        );
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES 0xZZ"),
            "🔴 OM FEATURES: bad hex '0xZZ'"
        );
        // Only all-hex values (C++ takes "0x12zz" as 0x12).
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES 0x12zz"),
            "🔴 OM FEATURES: bad hex '0x12zz'"
        );
        // A typo in a 64-digit SKEY is refused (C++ stores another key).
        let typo = "0".repeat(63) + "g";
        assert_eq!(
            run(&mut context, &std::format!("/nexus-local SKEY 1 {typo}")),
            "🔴 OM: SKEY Error - Invalid Hex (64) or Base64 format"
        );
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES raw maybe"),
            "🔴 OM FEATURES: bad verb 'maybe' (ON|OFF)"
        );
        assert!(run(&mut context, "/nexus-local FEATURES nope")
            .starts_with("🔴 OM FEATURES: unknown name 'nope'"));
        assert_eq!(
            run(&mut context, "/nexus-local FEATURES OFF"),
            "🔴 OM FEATURES: off (mask=0x0)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local CHECKSIG"),
            "📄 OM CHECKSIG:\n  0 B\n  Upstream: 📄\n  Trusted:  📄"
        );
    }
}
