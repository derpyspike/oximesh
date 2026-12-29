// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Channel listing commands.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// C++ `MAX_NUM_CHANNELS`.
pub const MAX_CHANNELS: u8 = 8;

/// C++ `findChannelByNameOrIndex`: an enabled slot by index, else an enabled
/// slot by name (case-insensitive). Also returns the text after the token.
pub fn find_channel_by_name_or_index<'a>(
    context: &dyn NexusContext,
    input: &'a str,
) -> (Option<u8>, &'a str) {
    let text = input.trim_start_matches(' ');
    let end = text.find(' ').unwrap_or(text.len());
    // C++ copies at most 15 characters of the token.
    let target = crate::args::capped(&text[..end], 15);
    let next = text[end..].trim_start_matches(' ');
    if target.is_empty() {
        return (None, next);
    }
    let channels = context.channels();
    let enabled = |index: u8| {
        channels
            .iter()
            .any(|channel| channel.index == index && channel.role_id != 0)
    };
    if target.starts_with(|c: char| c.is_ascii_digit()) {
        let index = crate::args::int(target);
        if (0..i32::from(MAX_CHANNELS)).contains(&index) && enabled(index as u8) {
            return (Some(index as u8), next);
        }
    }
    let by_name = channels
        .iter()
        .find(|channel| channel.role_id != 0 && channel.name.eq_ignore_ascii_case(target))
        .map(|channel| channel.index);
    (by_name, next)
}

/// A slot's name as stored (C++ `channels.getByIndex(i).settings.name`),
/// empty for an unset slot.
pub fn channel_name(context: &dyn NexusContext, index: u8) -> heapless::String<12> {
    context
        .channels()
        .into_iter()
        .find(|channel| channel.index == index)
        .map(|channel| channel.name)
        .unwrap_or_default()
}

/// `CHASH` / `CH` / `CHANNELS`.
pub const CHASH: CommandSpec = CommandSpec {
    names: &["CHASH", "CH", "CHANNELS", "CHHASHES"],
    usage: help_text!("CHASH"),
    summary: help_text!("List channel slots, names, roles and hashes"),
    category: Category::Channels,
    scope: Scope::Any,
    run: chash,
};

fn chash(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let channels = context.channels();
    let show_hashes = !invocation.command.eq_ignore_ascii_case("CH");
    writeln!(
        out,
        "OM {}:",
        if show_hashes { "CHASH" } else { "CHANNELS" }
    )?;
    for channel in channels {
        if show_hashes {
            write!(
                out,
                "{}:{}(0x{:02X}/{}) ",
                channel.index, channel.name, channel.hash, channel.hash
            )?;
        } else {
            write!(
                out,
                "{}:{}({}) ",
                channel.index, channel.name, channel.role_id
            )?;
        }
    }
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::CHASH;
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    #[test]
    fn lists_channel_names_roles_and_hashes() {
        let invocation = parse("/nexus-local CHASH").unwrap();
        let mut context = TestContext::default();
        let mut response = Response::new();
        CHASH
            .answer(&invocation, &mut context, &mut response)
            .unwrap();
        let text = response.reply();
        assert!(text.contains("0:NarrowPlus(0x0F/15) 1:Nexus(0x7A/122)"));

        let invocation = parse("/nexus-local CH").unwrap();
        let mut response = Response::new();
        CHASH
            .answer(&invocation, &mut context, &mut response)
            .unwrap();
        assert!(response.reply().contains("0:NarrowPlus(1) 1:Nexus(2)"));
    }
}
