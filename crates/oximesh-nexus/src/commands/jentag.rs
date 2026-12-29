// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `JENTAG`: the node as a tag of the owner's OpenHaystack app (C++
//! `JenTag.h`). It takes turns with the node's own Bluetooth advertising
//! while no phone is connected.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::{fields, NexusVault};

use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;
use crate::zero_hop::base64_decode;

/// Bytes of the tag's public key (P-224); the owner keeps the private one.
pub const KEY_LEN: usize = 28;

// Never for a whole mesh: every node would answer to the same tag.
command!(
    JENTAG,
    ["JENTAG"],
    System,
    "JENTAG [ON|OFF|STATUS|CLEAR|!<base64>|KEY <base64>]",
    "Be a tag of your OpenHaystack app",
    jentag,
    Targeted
);

/// The key of the tag while it is on.
pub fn active_key(vault: &NexusVault) -> Option<[u8; KEY_LEN]> {
    (vault.u8(fields::JENTAG_ENABLED) != 0).then_some(key(vault)?)
}

/// The stored key; all zeros means none.
fn key(vault: &NexusVault) -> Option<[u8; KEY_LEN]> {
    let key: [u8; KEY_LEN] = vault.bytes(fields::JENTAG_KEY).try_into().ok()?;
    (key != [0; KEY_LEN]).then_some(key)
}

/// The whole advertisement OpenHaystack's ESP32 firmware sends.
pub fn advertisement(key: &[u8; KEY_LEN]) -> [u8; 31] {
    let mut advert = [0; 31];
    // Length, manufacturer data, Apple, offline finding and its length; then
    // a status byte of zero.
    advert[..6].copy_from_slice(&[0x1E, 0xFF, 0x4C, 0x00, 0x12, 0x19]);
    advert[7..29].copy_from_slice(&key[6..]);
    advert[29] = key[0] >> 6;
    advert
}

/// The random address that carries the rest of the key, first byte first.
pub fn address(key: &[u8; KEY_LEN]) -> [u8; 6] {
    let mut address = [0; 6];
    address.copy_from_slice(&key[..6]);
    address[0] |= 0xC0;
    address
}

fn jentag(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim();
    let is = |word: &str| args.eq_ignore_ascii_case(word);
    let mut stored = None;
    let mut on = false;
    context.with_vault(&mut |vault| {
        stored = key(vault);
        on = vault.u8(fields::JENTAG_ENABLED) != 0;
    });
    let mut switch = |on: bool| {
        context.with_vault(&mut |vault| vault.set_u8(fields::JENTAG_ENABLED, on.into()));
    };
    if args.is_empty() || is("STATUS") {
        match stored {
            None => write!(out, "OM JENTAG: OFF (no key)")?,
            Some([a, b, c, d, ..]) => write!(
                out,
                "OM JENTAG: {} key={a:02x}{b:02x}{c:02x}{d:02x}...",
                if on { "ON" } else { "OFF" }
            )?,
        }
    } else if is("OFF") {
        switch(false);
        write!(out, "OM: JenTag beacon DISABLED")?;
    } else if is("ON") {
        if stored.is_some() {
            switch(true);
            write!(out, "OM: JenTag beacon ENABLED")?;
        } else {
            write!(
                out,
                "OM: JenTag error - no key set (use JENTAG !<base64> or KEY <base64>)"
            )?;
        }
    } else if is("CLEAR") || is("RESET") {
        context.with_vault(&mut |vault| {
            vault.set_bytes(fields::JENTAG_KEY, &[0; KEY_LEN]);
            vault.set_u8(fields::JENTAG_ENABLED, 0);
        });
        write!(out, "OM: JenTag key cleared; save with /nexus SAVE")?;
    } else if let Some(text) = key_argument(args) {
        let mut key = [0; KEY_LEN];
        if base64_decode(text, &mut key) != Some(KEY_LEN) || key == [0; KEY_LEN] {
            write!(out, "OM: JenTag error - need a 28-byte base64 key")?;
            return Ok(());
        }
        context.with_vault(&mut |vault| {
            vault.set_bytes(fields::JENTAG_KEY, &key);
            vault.set_u8(fields::JENTAG_ENABLED, 1);
        });
        write!(
            out,
            "OM: JenTag key SET and beacon ENABLED (save with /nexus SAVE)"
        )?;
    } else {
        write!(
            out,
            "OM: JenTag usage: JENTAG ON|OFF|STATUS|CLEAR|!<base64>|KEY <base64>"
        )?;
    }
    Ok(())
}

/// The key of `!<key>` or `KEY <key>`.
fn key_argument(args: &str) -> Option<&str> {
    if let Some(text) = args.strip_prefix('!') {
        return Some(text);
    }
    let (word, rest) = args.split_once(' ').unwrap_or((args, ""));
    word.eq_ignore_ascii_case("KEY").then_some(rest)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;
    use std::string::String as StdString;

    fn run(context: &mut TestContext, line: &str) -> StdString {
        let mut response = Response::new();
        let _ = (JENTAG.run)(&parse(line).unwrap(), context, &mut response);
        response.reply().into()
    }

    fn sample() -> [u8; KEY_LEN] {
        core::array::from_fn(|index| 0x81 + index as u8)
    }

    #[test]
    fn the_key_is_split_between_the_address_and_the_advert() {
        let key = sample();
        assert_eq!(address(&key), [0xC1, 0x82, 0x83, 0x84, 0x85, 0x86]);
        let advert = advertisement(&key);
        assert_eq!(advert[..7], [0x1E, 0xFF, 0x4C, 0x00, 0x12, 0x19, 0]);
        assert_eq!(advert[7], 0x87);
        assert_eq!(advert[28..], [0x9C, 0x02, 0]);
    }

    #[test]
    fn a_key_switches_it_on_and_clear_forgets_it() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local JENTAG"),
            "OM JENTAG: OFF (no key)"
        );
        assert!(run(&mut context, "/nexus-local JENTAG ON").contains("no key set"));
        let mut text = heapless::String::<64>::new();
        crate::zero_hop::base64_encode(&sample(), &mut text);
        let line = std::format!("/nexus-local JENTAG !{text}");
        assert!(run(&mut context, &line).contains("beacon ENABLED"));
        assert_eq!(
            run(&mut context, "/nexus-local JENTAG"),
            "OM JENTAG: ON key=81828384..."
        );
        let mut active = None;
        context.with_vault(&mut |vault| active = active_key(vault));
        assert_eq!(active, Some(sample()));
        run(&mut context, "/nexus-local JENTAG OFF");
        context.with_vault(&mut |vault| active = active_key(vault));
        assert_eq!(active, None);
        assert!(run(&mut context, "/nexus-local JENTAG KEY AAEC").contains("28-byte"));
        run(&mut context, "/nexus-local JENTAG CLEAR");
        assert!(run(&mut context, "/nexus-local JENTAG").contains("no key"));
    }
}
