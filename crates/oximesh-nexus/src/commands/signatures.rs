// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `FSIG`: the signature firewall. Up to 8 byte strings (16 bytes each);
//! decoded payloads containing one are dropped. Stored in the vault as C++
//! `NexusSignature[8]`: 16 bytes, length, display type.
//!
//! Values are given as hex, base64 or text, detected like C++: hex when
//! only hex digits, base64 when it has `+`, `/` or `=` (so a plain word
//! stays text). Unlike C++, base64 may use every letter (C++ only took
//! a-f) and is shown back with its `=` padding.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::{fields, NexusVault};

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::limits::atoi;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `FSIG`.
pub const FSIG: CommandSpec = CommandSpec {
    names: &["FSIG"],
    usage: help_text!("FSIG [LIST|SET <1-8> <hex|base64|text>|OFF <1-8>]"),
    summary: help_text!("Drop payloads containing a byte signature"),
    category: Category::Firewall,
    scope: Scope::Any,
    run: fsig,
};

const SLOTS: usize = 8;
const SLOT_LEN: usize = 18;
const MAX_BYTES: usize = 16;

/// How a signature was entered; only changes how LIST shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Hex = 0,
    Base64 = 1,
    Text = 2,
}

#[derive(Clone, Copy)]
struct Slot {
    bytes: [u8; MAX_BYTES],
    len: usize,
    format: u8,
}

fn read_slot(vault: &NexusVault, index: usize) -> Slot {
    let slot = &vault.bytes(fields::SIGNATURES)[index * SLOT_LEN..][..SLOT_LEN];
    let mut bytes = [0; MAX_BYTES];
    bytes.copy_from_slice(&slot[..MAX_BYTES]);
    Slot {
        bytes,
        len: usize::from(slot[16]).min(MAX_BYTES),
        format: slot[17],
    }
}

fn write_slot(vault: &mut NexusVault, index: usize, slot: Option<(&[u8], Format)>) {
    let mut all = [0u8; SLOTS * SLOT_LEN];
    all.copy_from_slice(vault.bytes(fields::SIGNATURES));
    let target = &mut all[index * SLOT_LEN..][..SLOT_LEN];
    target.fill(0);
    if let Some((bytes, format)) = slot {
        target[..bytes.len()].copy_from_slice(bytes);
        target[16] = bytes.len() as u8;
        target[17] = format as u8;
    }
    vault.set_bytes(fields::SIGNATURES, &all);
}

/// C++ `SigFmt::detectType`.
fn detect(text: &str) -> Format {
    let body = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    let (mut hex_only, mut hex_len) = (true, 0usize);
    let (mut base64_only, mut base64_len) = (true, 0usize);
    let mut marked = false;
    for byte in body.bytes() {
        if byte.is_ascii_hexdigit() {
            hex_len += 1;
            base64_len += 1;
        } else if byte.is_ascii_alphabetic() {
            hex_only = false;
            base64_len += 1;
        } else if matches!(byte, b'+' | b'/' | b'=') {
            hex_only = false;
            hex_len = 0;
            base64_len += 1;
            marked = true;
        } else {
            hex_only = false;
            base64_only = false;
        }
    }
    if body.is_empty() {
        Format::Text
    } else if hex_only && hex_len.is_multiple_of(2) && hex_len >= 2 {
        Format::Hex
    } else if base64_only && marked && base64_len.is_multiple_of(4) {
        Format::Base64
    } else {
        Format::Text
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// C++ `SigFmt::decode`: the bytes, or `None` when malformed or too long.
fn decode(text: &str, format: Format, out: &mut [u8; MAX_BYTES]) -> Option<usize> {
    match format {
        Format::Hex => {
            let hex = text
                .strip_prefix("0x")
                .or_else(|| text.strip_prefix("0X"))
                .unwrap_or(text);
            if !hex.len().is_multiple_of(2) || hex.len() / 2 > MAX_BYTES {
                return None;
            }
            for (byte, pair) in out.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
                *byte = u8::from_str_radix(core::str::from_utf8(pair).ok()?, 16).ok()?;
            }
            Some(hex.len() / 2)
        }
        Format::Base64 => {
            let text = text.as_bytes();
            if !text.len().is_multiple_of(4) {
                return None;
            }
            // C++ counts '=' in each of the last two characters.
            let pad = text.iter().rev().take(2).filter(|&&c| c == b'=').count();
            let len = (text.len() / 4 * 3).checked_sub(pad)?;
            if len > MAX_BYTES {
                return None;
            }
            let value = |c: u8| BASE64.iter().position(|&b| b == c).map(|v| v as u32);
            let mut written = 0;
            for quad in text.chunks_exact(4) {
                let v2 = if quad[2] == b'=' {
                    Some(0)
                } else {
                    value(quad[2])
                };
                let v3 = if quad[3] == b'=' {
                    Some(0)
                } else {
                    value(quad[3])
                };
                let triple = (value(quad[0])? << 18) | (value(quad[1])? << 12) | (v2? << 6) | v3?;
                for shift in [16, 8, 0] {
                    if written < len {
                        out[written] = (triple >> shift) as u8;
                        written += 1;
                    }
                }
            }
            Some(len)
        }
        Format::Text => {
            let bytes = text.as_bytes();
            if bytes.len() > MAX_BYTES {
                return None;
            }
            out[..bytes.len()].copy_from_slice(bytes);
            Some(bytes.len())
        }
    }
}

/// C++ `SigFmt::render` into its 64-byte buffer.
fn render(slot: &Slot, out: &mut heapless::String<64>) {
    let bytes = &slot.bytes[..slot.len];
    match slot.format {
        0 => {
            for byte in bytes {
                let _ = write!(out, "{byte:02X}");
            }
        }
        1 => {
            // With '=' padding (C++ pads with zero bytes, shown as 'A').
            for chunk in bytes.chunks(3) {
                let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
                let triple = at(0) << 16 | at(1) << 8 | at(2);
                for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                    let symbol = if index > chunk.len() {
                        '='
                    } else {
                        char::from(BASE64[(triple >> shift) as usize & 0x3F])
                    };
                    let _ = out.push(symbol);
                }
            }
        }
        _ => {
            for &byte in bytes {
                if out.len() >= 62 {
                    break;
                }
                if (0x20..0x7F).contains(&byte) {
                    let _ = out.push(char::from(byte));
                } else {
                    // snprintf truncation at the end of the 64-byte buffer.
                    let mut escape = heapless::String::<4>::new();
                    let _ = write!(escape, "\\x{byte:02X}");
                    let room = 63 - out.len();
                    let _ = out.push_str(&escape[..escape.len().min(room)]);
                }
            }
        }
    }
}

fn fsig(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start();
    let has_prefix = |prefix: &str| {
        args.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };

    if args.is_empty() || args.eq_ignore_ascii_case("LIST") {
        let mut slots = [None; SLOTS];
        context.with_vault(&mut |vault| {
            for (index, slot) in slots.iter_mut().enumerate() {
                *slot = Some(read_slot(vault, index));
            }
        });
        out.start_report("Signatures");
        for (index, slot) in slots.iter().flatten().enumerate() {
            let number = index + 1;
            if slot.len == 0 {
                writeln!(out.report(), "S{number}: OFF")?;
                continue;
            }
            let mut shown = heapless::String::<64>::new();
            render(slot, &mut shown);
            let kind = match slot.format {
                0 => " (hex)",
                1 => " (b64)",
                _ => " (text)",
            };
            writeln!(out.report(), "S{number}: {shown}{kind} ({}B)", slot.len)?;
        }
        write!(out, "OM: Paging signatures...")?;
    } else if has_prefix("SET ") {
        let rest = args[4..].trim_start();
        let slot = atoi(rest);
        if !(1..=8).contains(&slot) {
            write!(out, "OM: Slot must be 1-8.")?;
            return Ok(());
        }
        let value = rest
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start();
        if value.is_empty() {
            write!(out, "OM: FSIG SET <1-8> <hex|base64|text>")?;
            return Ok(());
        }
        let format = detect(value);
        let mut bytes = [0; MAX_BYTES];
        match decode(value, format, &mut bytes) {
            None => write!(out, "OM: Invalid format or too long (max 16B).")?,
            Some(0) => write!(out, "OM: Empty signature not allowed.")?,
            Some(len) => {
                let index = slot as usize - 1;
                context.with_vault(&mut |vault| {
                    write_slot(vault, index, Some((&bytes[..len], format)))
                });
                let name = match format {
                    Format::Hex => "hex",
                    Format::Base64 => "base64",
                    Format::Text => "text",
                };
                write!(out, "OM: S{slot} set ({name}, {len}B).")?;
            }
        }
    } else if has_prefix("OFF ") {
        let slot = atoi(&args[4..]);
        if (1..=8).contains(&slot) {
            context.with_vault(&mut |vault| write_slot(vault, slot as usize - 1, None));
            write!(out, "OM: S{slot} cleared.")?;
        } else {
            write!(out, "OM: Slot must be 1-8.")?;
        }
    } else {
        write!(out, "OM: FSIG [LIST|SET <1-8> <value>|OFF <1-8>]")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(line: &str, context: &mut TestContext) -> Response {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (FSIG.run)(&invocation, context, &mut response);
        response
    }

    #[test]
    fn set_list_and_clear() {
        let mut context = TestContext::default();
        assert_eq!(
            run("/nexus-local FSIG SET 1 0xDEADbeef", &mut context).reply(),
            "OM: S1 set (hex, 4B)."
        );
        assert_eq!(
            run("/nexus-local FSIG SET 2 AQ==", &mut context).reply(),
            "OM: S2 set (base64, 1B)."
        );
        assert_eq!(
            run("/nexus-local FSIG SET 3 12+/", &mut context).reply(),
            "OM: S3 set (base64, 3B)."
        );
        assert_eq!(
            run("/nexus-local FSIG SET 4 buy now", &mut context).reply(),
            "OM: S4 set (text, 7B)."
        );
        assert_eq!(
            run("/nexus-local FSIG SET 9 x", &mut context).reply(),
            "OM: Slot must be 1-8."
        );
        assert_eq!(
            run("/nexus-local FSIG SET 5", &mut context).reply(),
            "OM: FSIG SET <1-8> <hex|base64|text>"
        );
        assert_eq!(
            run(
                "/nexus-local FSIG SET 5 0123456789abcdef0123456789abcdef00",
                &mut context
            )
            .reply(),
            "OM: Invalid format or too long (max 16B)."
        );
        assert_eq!(
            &context.vault.bytes(fields::SIGNATURES)[..18],
            b"\xDE\xAD\xBE\xEF\0\0\0\0\0\0\0\0\0\0\0\0\x04\x00"
        );
        let list = run("/nexus-local FSIG", &mut context);
        assert_eq!(list.reply(), "OM: Paging signatures...");
        assert_eq!(
            list.report_text(),
            "OM Signatures:\nS1: DEADBEEF (hex) (4B)\nS2: AQ== (b64) (1B)\nS3: 12+/ (b64) (3B)\nS4: buy now (text) (7B)\nS5: OFF\nS6: OFF\nS7: OFF\nS8: OFF\n"
        );
        assert_eq!(
            run("/nexus-local FSIG OFF 1", &mut context).reply(),
            "OM: S1 cleared."
        );
        assert_eq!(
            run("/nexus-local FSIG OFF", &mut context).reply(),
            "OM: FSIG [LIST|SET <1-8> <value>|OFF <1-8>]"
        );
    }

    #[test]
    fn base64_renders_with_padding() {
        let mut bytes = [0; MAX_BYTES];
        assert_eq!(decode("AQ==", Format::Base64, &mut bytes), Some(1));
        let slot = Slot {
            bytes,
            len: 1,
            format: 1,
        };
        let mut shown = heapless::String::new();
        render(&slot, &mut shown);
        assert_eq!(shown, "AQ==");
    }
}
