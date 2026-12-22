// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Channel edits and contact links with the C++ texts: `ADDCH`,
//! `DELCH`/`UDELCH`, `SETCHNAME`/`USETCHNAME`, `SETCHPSK`/`USETCHPSK`,
//! `SHARE` and `DU`/`DECODEURL`/`ADDURL`.
//!
//! The `U` forms skip the protection of the trusted Nexus channels. `DU`
//! reads URL-safe base64, which C++ does not (deliberate difference).

use core::fmt::Write as _;

use heapless::{String, Vec};

use crate::commands::channels::find_channel_by_name_or_index;
use crate::commands::format::role_name;
use crate::commands::node_lists::find_node;
use crate::context::{ChannelSlot, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};
use crate::zero_hop::base64_decode;

command!(
    ADDCH,
    ["ADDCH"],
    Channels,
    "ADDCH <name> [base64 PSK]",
    "Add a secondary channel",
    add_channel
);
command!(
    DELCH,
    ["DELCH", "UDELCH"],
    Channels,
    "DELCH <ch>",
    "Disable a channel slot",
    delete_channel
);
command!(
    SETCHNAME,
    ["SETCHNAME", "USETCHNAME"],
    Channels,
    "SETCHNAME <ch> <name>",
    "Rename a channel",
    set_channel_name
);
command!(
    SETCHPSK,
    ["SETCHPSK", "USETCHPSK"],
    Channels,
    "SETCHPSK <ch> <base64 PSK>",
    "Set a channel key",
    set_channel_psk
);
command!(
    SHARE,
    ["SHARE"],
    Nodes,
    "SHARE <node>",
    "A meshtastic.org contact link for a node",
    share
);
command!(
    DU,
    ["DU", "DECODEURL", "ADDURL"],
    Nodes,
    "DU <contact URL>",
    "Decode a contact link (ADDURL adds the node)",
    decode_url
);

fn unknown(invocation: &Invocation<'_>, out: &mut Response) -> Result<(), CommandError> {
    write!(out, "OM: Unknown command '{}'", invocation.line)?;
    Err(CommandError::UnknownCommand)
}

/// The argument C++ reads after `"NAME "`; a bare name is unknown there.
fn required<'a>(
    invocation: &Invocation<'a>,
    out: &mut Response,
) -> Result<Option<&'a str>, CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        unknown(invocation, out)?;
        return Ok(None);
    }
    Ok(Some(args))
}

fn unprotected(invocation: &Invocation<'_>) -> bool {
    invocation.command.starts_with(['U', 'u'])
}

/// `settings.name[12]`: at most 11 bytes.
fn slot_name(text: &str) -> String<12> {
    let mut name = String::new();
    let _ = name.push_str(&text[..floor_char_boundary(text, 11)]);
    name
}

/// The slot a command may change: found, and not a trusted channel unless
/// the `U` form was used. Writes the C++ error otherwise.
fn editable_slot(
    context: &dyn NexusContext,
    out: &mut Response,
    index: Option<u8>,
    unprotected: bool,
) -> Result<Option<ChannelSlot>, CommandError> {
    let Some(slot) = index.and_then(|index| context.channel_slot(index)) else {
        write!(out, "OM: Invalid channel")?;
        return Ok(None);
    };
    if !unprotected && context.is_trusted_channel_name(&slot.name) {
        write!(out, "OM: Error - Trusted channel protected.")?;
        return Ok(None);
    }
    Ok(Some(slot))
}

fn add_channel(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(args) = required(invocation, out)? else {
        return Ok(());
    };
    // C++ reads up to 15 characters of the name token.
    let token_end = args.find(' ').unwrap_or(args.len());
    let name = &args[..floor_char_boundary(&args[..token_end], 15)];
    // C++ continues right after those characters: a longer token spills
    // into the PSK.
    let psk_text = args[name.len()..].trim_start_matches(' ');
    let free = (0..8u8).find_map(|index| context.channel_slot(index).filter(|slot| slot.role == 0));
    let Some(mut slot) = free else {
        write!(out, "OM: No free channel slots")?;
        return Ok(());
    };
    slot.role = 2;
    slot.name = slot_name(name);
    if psk_text.is_empty() {
        slot.psk = Vec::from_slice(&[1]).expect("one byte");
    } else {
        // C++ kept the freed slot's old key for an undecodable PSK and
        // accepted any length (review NX-13).
        let Some(psk) = channel_psk(psk_text) else {
            write!(out, "{INVALID_PSK}")?;
            return Ok(());
        };
        slot.psk = psk;
    }
    if !context.write_channel_slot(&slot) {
        write!(out, "OM: Ch {} could not be saved", slot.index)?;
        return Ok(());
    }
    write!(out, "OM: Added Ch {} '{name}'", slot.index)?;
    Ok(())
}

fn delete_channel(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(args) = required(invocation, out)? else {
        return Ok(());
    };
    let (index, _) = find_channel_by_name_or_index(context, args);
    if index == Some(0) {
        write!(out, "OM: Error - Cannot delete Primary (Index 0)")?;
        return Ok(());
    }
    let Some(mut slot) = editable_slot(context, out, index, unprotected(invocation))? else {
        return Ok(());
    };
    // The settings stay; DISABLED is the Meshtastic way of deleting.
    slot.role = 0;
    if !context.write_channel_slot(&slot) {
        write!(out, "OM: Ch {} could not be saved", slot.index)?;
        return Ok(());
    }
    write!(out, "OM: Deleted Ch {}", slot.index)?;
    Ok(())
}

fn set_channel_name(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(args) = required(invocation, out)? else {
        return Ok(());
    };
    let (index, name) = find_channel_by_name_or_index(context, args);
    if index.is_none() {
        write!(out, "OM: Invalid channel")?;
        return Ok(());
    }
    if name.is_empty() {
        write!(out, "OM: Missing new channel name")?;
        return Ok(());
    }
    let Some(mut slot) = editable_slot(context, out, index, unprotected(invocation))? else {
        return Ok(());
    };
    slot.name = slot_name(name);
    if !context.write_channel_slot(&slot) {
        write!(out, "OM: Ch {} could not be saved", slot.index)?;
        return Ok(());
    }
    // C++ echoes the name as typed, before its 11-byte cut.
    write!(out, "OM: Ch {} name set to '{name}'", slot.index)?;
    Ok(())
}

fn set_channel_psk(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(args) = required(invocation, out)? else {
        return Ok(());
    };
    let (index, psk_text) = find_channel_by_name_or_index(context, args);
    if index.is_none() {
        write!(out, "OM: Invalid channel")?;
        return Ok(());
    }
    if psk_text.is_empty() {
        write!(out, "OM: Missing PSK")?;
        return Ok(());
    }
    let Some(mut slot) = editable_slot(context, out, index, unprotected(invocation))? else {
        return Ok(());
    };
    let Some(psk) = channel_psk(psk_text) else {
        write!(out, "{INVALID_PSK}")?;
        return Ok(());
    };
    let len = psk.len();
    slot.psk = psk;
    if !context.write_channel_slot(&slot) {
        write!(out, "OM: Ch {} could not be saved", slot.index)?;
        return Ok(());
    }
    write!(out, "OM: Ch {} PSK updated ({len} bytes)", slot.index)?;
    Ok(())
}

const INVALID_PSK: &str = "OM: Invalid PSK (Base64 of 1, 16 or 32 bytes)";

/// A channel PSK in clean Base64 that Meshtastic can use: a default-key
/// index (1 byte), AES-128 (16) or AES-256 (32). The shared decoder skips
/// characters it does not know, so garbage such as `!!!` decoded to 0 bytes,
/// an unencrypted channel; and C++ stored any length, which no node can
/// decrypt with (review NX-13).
fn channel_psk(text: &str) -> Option<Vec<u8, 32>> {
    let body = text.trim_end_matches('=');
    let clean = text.len() - body.len() <= 2
        && !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'));
    if !clean {
        return None;
    }
    let mut key = [0u8; 32];
    let len = base64_decode(text, &mut key)?;
    matches!(len, 1 | 16 | 32).then(|| Vec::from_slice(&key[..len]).expect("32 bytes at most"))
}

/// URL-safe base64 without padding (C++ `nexus_base64_encode(.., true)`).
fn base64_url(input: &[u8], out: &mut String<400>) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    for chunk in input.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        let symbol = |shift: u32| char::from(ALPHABET[((value >> shift) & 0x3F) as usize]);
        let _ = out.push(symbol(18));
        let _ = out.push(symbol(12));
        if chunk.len() > 1 {
            let _ = out.push(symbol(6));
        }
        if chunk.len() > 2 {
            let _ = out.push(symbol(0));
        }
    }
}

fn share(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(target) = required(invocation, out)? else {
        return Ok(());
    };
    let num = find_node(context, target);
    if num == 0 {
        write!(out, "OM: Share Error - Node '{target}' not found.")?;
        return Ok(());
    }
    let mut buffer = [0u8; 256];
    let Some(len) = context.encode_shared_contact(num, &mut buffer) else {
        write!(out, "OM: Internal NodeDB error.")?;
        return Ok(());
    };
    let mut short = String::<8>::new();
    context.visit_nodes(&mut |node| {
        if node.num == num {
            short = node.short_name.clone();
        }
    });
    let mut encoded = String::<400>::new();
    base64_url(&buffer[..len], &mut encoded);
    write!(
        out,
        "OM SHARE ({}): https://meshtastic.org/v/#{encoded}",
        if short.is_empty() { target } else { &short }
    )?;
    Ok(())
}

fn decode_url(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(url) = required(invocation, out)? else {
        return Ok(());
    };
    let add = invocation.command.eq_ignore_ascii_case("ADDURL");
    let label = if add { "ADDURL" } else { "DU" };
    let data = url.split_once('#').map_or(url, |(_, data)| data);
    // Deliberate difference (Jenny, 2026-11-28): read the URL-safe '-' and
    // '_' that SHARE and meshtastic.org links use. C++ skips them, so its DU
    // cannot read most contact links.
    let mut standard = String::<512>::new();
    for c in data.chars() {
        let c = match c {
            '-' => '+',
            '_' => '/',
            other => other,
        };
        if standard.push(c).is_err() {
            break;
        }
    }
    let mut bytes = [0u8; 512];
    let Some(len) = base64_decode(&standard, &mut bytes) else {
        write!(out, "OM: {label} Base64 Decode Failed.")?;
        return Ok(());
    };
    let contact = if add {
        context.add_shared_contact(&bytes[..len])
    } else {
        context.decode_shared_contact(&bytes[..len])
    };
    let Some(contact) = contact else {
        write!(out, "OM: {label} Protobuf Decode Failed.")?;
        return Ok(());
    };
    if add {
        write!(
            out,
            "OM: Added node !{:08x} ({}) from URL",
            contact.num, contact.short_name
        )?;
    } else {
        let key = contact.public_key;
        write!(
            out,
            "OM DU !{:08x}:\nLName: {}\nSName: {}\nHW: {} Role: {}\nPK: {:02x}{:02x}..{:02x}{:02x}",
            contact.num,
            &contact.long_name[..floor_char_boundary(&contact.long_name, 32)],
            contact.short_name,
            contact.hw_model,
            role_name(contact.role),
            key[0],
            key[1],
            key[30],
            key[31]
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::CommandSpec;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> StdString {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = (spec.run)(&invocation, context, &mut response);
        response.reply().into()
    }

    #[test]
    fn channel_edits_as_cpp() {
        let mut context = TestContext::default();
        // Slots: 0 NarrowPlus (primary), 1 Nexus (secondary), rest free.
        assert_eq!(
            run(&mut context, &ADDCH, "/nexus-local ADDCH Friends"),
            "OM: Added Ch 2 'Friends'"
        );
        assert_eq!(context.written_slots[0].psk.as_slice(), &[1]);
        assert_eq!(
            run(&mut context, &DELCH, "/nexus-local DELCH 0"),
            "OM: Error - Cannot delete Primary (Index 0)"
        );
        assert_eq!(
            run(&mut context, &DELCH, "/nexus-local DELCH Nexus"),
            "OM: Error - Trusted channel protected."
        );
        assert_eq!(
            run(&mut context, &DELCH, "/nexus-local UDELCH Nexus"),
            "OM: Deleted Ch 1"
        );
        assert_eq!(
            run(&mut context, &DELCH, "/nexus-local DELCH 7"),
            "OM: Invalid channel"
        );
        assert_eq!(
            run(
                &mut context,
                &SETCHNAME,
                "/nexus-local SETCHNAME 0 A very long name"
            ),
            "OM: Ch 0 name set to 'A very long name'"
        );
        assert_eq!(
            context.written_slots.last().unwrap().name.as_str(),
            "A very long"
        );
        assert_eq!(
            run(&mut context, &SETCHNAME, "/nexus-local SETCHNAME 0"),
            "OM: Missing new channel name"
        );
        assert_eq!(
            run(&mut context, &SETCHPSK, "/nexus-local SETCHPSK 0 AQ=="),
            "OM: Ch 0 PSK updated (1 bytes)"
        );
        assert_eq!(
            run(&mut context, &SETCHPSK, "/nexus-local SETCHPSK 0"),
            "OM: Missing PSK"
        );
        // Review NX-13: 5 bytes is no Meshtastic key; nor is bad Base64.
        for line in [
            "/nexus-local SETCHPSK 0 AAAAAAA=",
            "/nexus-local ADDCH X !!!",
        ] {
            let spec = if line.contains("ADDCH") {
                &ADDCH
            } else {
                &SETCHPSK
            };
            assert_eq!(
                run(&mut context, spec, line),
                "OM: Invalid PSK (Base64 of 1, 16 or 32 bytes)",
                "{line}"
            );
        }
        assert_eq!(
            run(&mut context, &ADDCH, "/nexus-local ADDCH"),
            "OM: Unknown command 'ADDCH'"
        );
    }

    #[test]
    fn contact_links() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &SHARE, "/nexus-local SHARE nobody"),
            "OM: Share Error - Node 'nobody' not found."
        );
        assert_eq!(
            run(
                &mut context,
                &DU,
                "/nexus-local DU https://meshtastic.org/v/#AAAA"
            ),
            "OM: DU Protobuf Decode Failed."
        );
        let mut out = String::<400>::new();
        base64_url(&[0xFB, 0xFF], &mut out);
        assert_eq!(out.as_str(), "-_8");
    }
}
