// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `PPING`: the public ping responder's switches, with the C++ texts. The
//! responder itself (`/ping`, `/test`, `/prueba`) runs in the node.
//!
//! The vault keeps them in `PING_MASK`: bit 0 on, bits 1-8 channels 0-7,
//! 9 RSSI, 10 SNR, 11 frequency error, 12 flags, 13 ignore direct, 14
//! ignore remote, 15 allow DMs. `SETHEX`/`GETHEX` use the C++ console
//! layout instead: 0 on, 1 RSSI, 2 SNR, 3 frequency error, 4 ignore
//! direct, 5 ignore remote, 6 flags, 7-14 channels, 15 allow DMs.

use core::fmt::Write as _;

use heapless::String;
use oximesh_store::nexus_vault::{fields, NexusVault};

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::channels::{channel_name, find_channel_by_name_or_index};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};

/// `PPING ...` (C++ matches any command starting with PPING).
pub const PPING: CommandSpec = CommandSpec {
    names: &["PPING*"],
    usage: help_text!("PPING [ON|OFF|RSSI|SNR|FREQERR|FLAGS|CHAN|EMOJI|HEADER|SETHEX|GETHEX ...]"),
    summary: help_text!("Public ping responder (/ping, /test, /prueba)"),
    category: Category::Text,
    scope: Scope::Any,
    run: pping,
};

/// Vault `PING_MASK` bits.
pub mod bit {
    /// The responder is on.
    pub const ON: u16 = 1 << 0;
    /// Channel 0; channel n is `CHANNEL0 << n`.
    pub const CHANNEL0: u16 = 1 << 1;
    /// Report RSSI.
    pub const RSSI: u16 = 1 << 9;
    /// Report SNR.
    pub const SNR: u16 = 1 << 10;
    /// Report frequency error and coding rate.
    pub const FREQERR: u16 = 1 << 11;
    /// Report the OK-to-MQTT, MQTT, UDP and signature flags.
    pub const FLAGS: u16 = 1 << 12;
    /// Do not answer direct (0-hop) pings.
    pub const IGNORE_DIRECT: u16 = 1 << 13;
    /// Do not answer relayed pings.
    pub const IGNORE_REMOTE: u16 = 1 << 14;
    /// Answer pings sent as DMs.
    pub const ALLOW_DM: u16 = 1 << 15;
}

/// The console (`SETHEX`/`GETHEX`) bit for each vault bit, channels apart.
const HEX_BITS: [(u16, u16); 8] = [
    (bit::ON, 1 << 0),
    (bit::RSSI, 1 << 1),
    (bit::SNR, 1 << 2),
    (bit::FREQERR, 1 << 3),
    (bit::IGNORE_DIRECT, 1 << 4),
    (bit::IGNORE_REMOTE, 1 << 5),
    (bit::FLAGS, 1 << 6),
    (bit::ALLOW_DM, 1 << 15),
];

/// The vault mask in the console layout.
pub fn to_hex(mask: u16) -> u16 {
    let mut hex = 0;
    for (vault, console) in HEX_BITS {
        if mask & vault != 0 {
            hex |= console;
        }
    }
    for channel in 0..8 {
        if mask & (bit::CHANNEL0 << channel) != 0 {
            hex |= 1 << (channel + 7);
        }
    }
    hex
}

/// A console-layout mask as the vault keeps it.
pub fn from_hex(hex: u16) -> u16 {
    let mut mask = 0;
    for (vault, console) in HEX_BITS {
        if hex & console != 0 {
            mask |= vault;
        }
    }
    for channel in 0..8 {
        if hex & (1 << (channel + 7)) != 0 {
            mask |= bit::CHANNEL0 << channel;
        }
    }
    mask
}

fn starts(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// `<name> ON|OFF` switches: (spelling, other spelling, bit, reply label).
const SWITCHES: [(&str, &str, u16, &str); 7] = [
    ("RSSI", "", bit::RSSI, "Ping RSSI reporting"),
    ("SNR", "", bit::SNR, "Ping SNR reporting"),
    ("FREQERR", "", bit::FREQERR, "Ping FreqErr reporting"),
    (
        "DIRECT IGNORE",
        "IGNORE DIRECT",
        bit::IGNORE_DIRECT,
        "Public Ping Direct Ignore",
    ),
    ("FLAGS", "", bit::FLAGS, "Ping Flags reporting"),
    ("ALLOWDM", "", bit::ALLOW_DM, "Ping DM replies"),
    (
        "IGNORE REMOTE",
        "REMOTE IGNORE",
        bit::IGNORE_REMOTE,
        "Ping IGNORE REMOTE",
    ),
];

fn mask_of(context: &mut dyn NexusContext) -> u16 {
    let mut mask = 0;
    context.with_vault(&mut |vault| mask = vault.u16(fields::PING_MASK));
    mask
}

fn set_mask(context: &mut dyn NexusContext, mask: u16) {
    context.with_vault(&mut |vault| vault.set_u16(fields::PING_MASK, mask));
}

/// The custom header, when on and set.
pub fn custom_header(vault: &NexusVault) -> Option<String<64>> {
    if vault.u8(fields::CUSTOM_PPING_ACTIVE) == 0 {
        return None;
    }
    let bytes = vault.bytes(fields::PPING_HEADER);
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = core::str::from_utf8(&bytes[..end]).ok()?;
    (!text.is_empty()).then(|| String::try_from(text).unwrap_or_default())
}

fn pping(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++: everything after the five letters, spaces skipped.
    let p = invocation
        .line
        .get(5..)
        .unwrap_or("")
        .trim_start_matches(' ');
    let mask = mask_of(context);
    let on = |bit: u16| u8::from(mask & bit != 0);

    if p.is_empty() {
        let mut emoji = 0;
        let mut custom = 0;
        context.with_vault(&mut |vault| {
            emoji = vault.u8(fields::PING_EMOJI_MODE);
            custom = vault.u8(fields::CUSTOM_PPING_ACTIVE);
        });
        let mut channels = String::<32>::new();
        for channel in 0..8 {
            if mask & (bit::CHANNEL0 << channel) != 0 {
                let _ = write!(channels, "{channel} ");
            }
        }
        write!(
            out,
            "OM PPING:\nGlobal:{} RSSI:{} SNR:{} FE:{} Flags:{} DI:{} RI:{} DM:{} EM:{emoji}\nChans:{channels} Custom:{custom}",
            on(bit::ON),
            on(bit::RSSI),
            on(bit::SNR),
            on(bit::FREQERR),
            on(bit::FLAGS),
            on(bit::IGNORE_DIRECT),
            on(bit::IGNORE_REMOTE),
            on(bit::ALLOW_DM),
        )?;
        return Ok(());
    }
    if starts(p, "HEADER ") {
        let header = p[7..].trim_start_matches(' ');
        if header.eq_ignore_ascii_case("OFF") {
            context.with_vault(&mut |vault| vault.set_u8(fields::CUSTOM_PPING_ACTIVE, 0));
            write!(out, "OM: Custom PPING Header DISABLED.")?;
        } else {
            let header = &header[..floor_char_boundary(header, 63)];
            context.with_vault(&mut |vault| {
                let mut stored = [0u8; 64];
                stored[..header.len()].copy_from_slice(header.as_bytes());
                vault.set_bytes(fields::PPING_HEADER, &stored);
                vault.set_u8(fields::CUSTOM_PPING_ACTIVE, 1);
            });
            write!(out, "OM: Custom PPING Header set to '{header}'")?;
        }
        return Ok(());
    }
    if starts(p, "EMOJI ") {
        let mode = p[6..].trim_start_matches(' ');
        let (value, text) = if mode.eq_ignore_ascii_case("OFF") {
            (0, "OM: Ping response in TEXT mode.")
        } else if mode.eq_ignore_ascii_case("INDIRECT") || mode.eq_ignore_ascii_case("INDR") {
            (1, "OM: Ping response in EMOJI mode for INDIRECT pings.")
        } else if mode.eq_ignore_ascii_case("ALWAYS") || mode.eq_ignore_ascii_case("ALW") {
            (2, "OM: Ping response in ALWAYS-EMOJI mode.")
        } else {
            write!(out, "OM: PPING EMOJI <OFF|INDIRECT|ALWAYS>")?;
            return Ok(());
        };
        context.with_vault(&mut |vault| vault.set_u8(fields::PING_EMOJI_MODE, value));
        write!(out, "{text}")?;
        return Ok(());
    }
    if p.eq_ignore_ascii_case("ON") || p.eq_ignore_ascii_case("OFF") {
        let enable = p.eq_ignore_ascii_case("ON");
        set_mask(
            context,
            if enable {
                mask | bit::ON
            } else {
                mask & !bit::ON
            },
        );
        write!(
            out,
            "OM: Public Ping {}",
            if enable { "ENABLED" } else { "DISABLED" }
        )?;
        return Ok(());
    }
    for (name, other, flag, label) in SWITCHES {
        for state in ["ON", "OFF"] {
            let matches = |spelling: &str| {
                !spelling.is_empty()
                    && p.len() == spelling.len() + 1 + state.len()
                    && starts(p, spelling)
                    && p.as_bytes()[spelling.len()] == b' '
                    && p[spelling.len() + 1..].eq_ignore_ascii_case(state)
            };
            if matches(name) || matches(other) {
                let enable = state == "ON";
                set_mask(context, if enable { mask | flag } else { mask & !flag });
                write!(
                    out,
                    "OM: {label} {}",
                    if enable { "ENABLED" } else { "DISABLED" }
                )?;
                return Ok(());
            }
        }
    }
    if p.eq_ignore_ascii_case("OM ON") {
        set_mask(context, mask | bit::FLAGS);
        write!(out, "OM: Ping OM reporting ENABLED (via FLAGS)")?;
        return Ok(());
    }
    if p.eq_ignore_ascii_case("OM OFF") {
        write!(
            out,
            "OM: Use 'PPING FLAGS OFF' to disable OM/MQTT reporting"
        )?;
        return Ok(());
    }
    if starts(p, "CHAN ") {
        let mut rest = &p[5..];
        let mut enable = true;
        if starts(rest, "ON ") {
            rest = &rest[3..];
        } else if starts(rest, "OFF ") {
            enable = false;
            rest = &rest[4..];
        }
        match find_channel_by_name_or_index(context, rest).0 {
            Some(channel) => {
                let flag = bit::CHANNEL0 << channel;
                set_mask(context, if enable { mask | flag } else { mask & !flag });
                write!(
                    out,
                    "OM: Ping on Ch {channel} ({}) set to {}",
                    channel_name(context, channel),
                    u8::from(enable)
                )?;
            }
            None => write!(out, "OM: Channel '{rest}' not found")?,
        }
        return Ok(());
    }
    if starts(p, "SETHEX ") {
        let hex = strtoul_base16(&p[7..]);
        set_mask(context, from_hex(hex as u16));
        write!(out, "OM: PPING hex updated to 0x{:04X}", hex & 0xFFFF)?;
        return Ok(());
    }
    if p.eq_ignore_ascii_case("GETHEX") {
        write!(out, "OM: PPING hex mask: 0x{:04X}", to_hex(mask))?;
        return Ok(());
    }
    write!(
        out,
        "OM PPING: ON|OFF|RSSI|SNR|FREQERR|FLAGS|OM|DIRECT IGNORE|IGNORE REMOTE|ALLOWDM|SETHEX|GETHEX"
    )?;
    Ok(())
}

/// C++ `strtoul(text, NULL, 16)`: an optional `0x`, then hex digits.
fn strtoul_base16(text: &str) -> u32 {
    let text = text.trim_start_matches(' ');
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_hexdigit()))
        .unwrap_or(text);
    let end = digits
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(digits.len());
    // strtoul saturates; the mask keeps 16 bits anyway.
    u32::from_str_radix(&digits[..end], 16).unwrap_or(if end > 0 { u32::MAX } else { 0 })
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
        response.reply().into()
    }

    #[test]
    fn hex_layouts_round_trip() {
        // C++ default vault mask: channel 0 and flags.
        let mask = bit::CHANNEL0 | bit::FLAGS;
        assert_eq!(to_hex(mask), (1 << 6) | (1 << 7));
        assert_eq!(from_hex(to_hex(mask)), mask);
        assert_eq!(from_hex(0xFFFF), 0xFFFF);
    }

    #[test]
    fn switches() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local PPING"),
            "OM PPING:\nGlobal:0 RSSI:0 SNR:0 FE:0 Flags:1 DI:0 RI:0 DM:0 EM:0\nChans:0  Custom:0"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING ON"),
            "OM: Public Ping ENABLED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING rssi on"),
            "OM: Ping RSSI reporting ENABLED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING IGNORE DIRECT ON"),
            "OM: Public Ping Direct Ignore ENABLED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING REMOTE IGNORE OFF"),
            "OM: Ping IGNORE REMOTE DISABLED"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING CHAN OFF 0"),
            "OM: Ping on Ch 0 (NarrowPlus) set to 0"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING CHAN nexus"),
            "OM: Ping on Ch 1 (Nexus) set to 1"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING CHAN zz"),
            "OM: Channel 'zz' not found"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING GETHEX"),
            "OM: PPING hex mask: 0x0153"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING SETHEX 0x8001"),
            "OM: PPING hex updated to 0x8001"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING GETHEX"),
            "OM: PPING hex mask: 0x8001"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING EMOJI indr"),
            "OM: Ping response in EMOJI mode for INDIRECT pings."
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING EMOJI x"),
            "OM: PPING EMOJI <OFF|INDIRECT|ALWAYS>"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPING HEADER Hola!"),
            "OM: Custom PPING Header set to 'Hola!'"
        );
        assert_eq!(custom_header(&context.vault).as_deref(), Some("Hola!"));
        assert_eq!(
            run(&mut context, "/nexus-local PPING OM OFF"),
            "OM: Use 'PPING FLAGS OFF' to disable OM/MQTT reporting"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PPINGX"),
            "OM PPING: ON|OFF|RSSI|SNR|FREQERR|FLAGS|OM|DIRECT IGNORE|IGNORE REMOTE|ALLOWDM|SETHEX|GETHEX"
        );
    }
}
