// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `HOPMASK`, `CH-HOPMASK`/`CHM` and `PORT-HOPMASK`/`PHM`, with the C++
//! texts. They change the vault in RAM; `SAVE` persists them. The masks
//! themselves are applied in [`crate::hop_masks`].

use core::fmt::Write as _;

use heapless::String;

use crate::args::skip_token;
use crate::command::{Category, CommandSpec, Scope};
use crate::commands::channels::{channel_name, find_channel_by_name_or_index, MAX_CHANNELS};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::hop_masks::{self, HopMask, PORT_NAMES};
use crate::invocation::Invocation;
use crate::response::Response;

/// C++ `NEXUS_MAX_REPLY` minus the terminating NUL.
const REPLY_MAX: usize = 199;

/// `HOPMASK`.
pub const HOPMASK: CommandSpec = CommandSpec {
    names: &["HOPMASK"],
    usage: help_text!("HOPMASK [<start> <limit>|OFF]"),
    summary: help_text!("Hop start/limit for every packet this node sends"),
    category: Category::Routing,
    scope: Scope::Any,
    run: hopmask,
};

/// `CH-HOPMASK` / `CHM`.
pub const CHM: CommandSpec = CommandSpec {
    names: &["CH-HOPMASK", "CHM"],
    usage: help_text!("CHM [<ch> <start> <limit>|<ch> OFF]"),
    summary: help_text!("Hop start/limit for packets this node sends on a channel"),
    category: Category::Routing,
    scope: Scope::Any,
    run: chm,
};

/// `PORT-HOPMASK` / `PHM`.
pub const PHM: CommandSpec = CommandSpec {
    names: &["PORT-HOPMASK", "PHM"],
    usage: help_text!("PHM [<NI|TL|PO|TR|TX> <start> <limit>|<port> OFF]"),
    summary: help_text!("Hop start/limit for packets this node sends on a port"),
    category: Category::Routing,
    scope: Scope::Any,
    run: phm,
};

/// `<start> <limit>`, both required and 0..=7. C++ `atoi` turned a missing
/// or garbage value into 0 and applied it (review NX-10).
fn start_limit(text: &str) -> Option<HopMask> {
    let second = skip_token(text);
    let start = crate::args::number_in(text, 0..=7)?;
    let limit = crate::args::number_in(second, 0..=7).filter(|_| skip_token(second).is_empty())?;
    Some(HopMask {
        active: true,
        start: start as u8,
        limit: limit as u8,
    })
}

fn hopmask(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        let mut mask = HopMask::default();
        context.with_vault(&mut |vault| mask = hop_masks::global(vault));
        write!(
            out,
            "OM Hop Masking: {} (S:{}, L:{})",
            if mask.active { "ACTIVE" } else { "OFF" },
            mask.start,
            mask.limit
        )?;
    } else if args.eq_ignore_ascii_case("OFF") {
        // C++ keeps start and limit; only the switch goes off.
        context.with_vault(&mut |vault| {
            let mask = hop_masks::global(vault);
            hop_masks::set_global(
                vault,
                HopMask {
                    active: false,
                    ..mask
                },
            );
        });
        write!(out, "OM: Hop Masking DISABLED.")?;
    } else if let Some(mask) = start_limit(args) {
        context.with_vault(&mut |vault| hop_masks::set_global(vault, mask));
        write!(
            out,
            "OM: Hop Masking ACTIVE (Start:{}, Limit:{})",
            mask.start, mask.limit
        )?;
    } else {
        write!(out, "OM: Invalid Hop Mask (0-7)")?;
    }
    Ok(())
}

fn chm(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        let mut text = String::<256>::new();
        let _ = text.push_str("OM Ch Hopmasks:\n");
        for index in 0..MAX_CHANNELS {
            let mut mask = HopMask::default();
            context.with_vault(&mut |vault| mask = hop_masks::channel(vault, usize::from(index)));
            // C++ adds a line only while 40 bytes of its 200 are left.
            if mask.active && text.len() < 200 - 40 {
                let _ = writeln!(
                    text,
                    "Ch {index} ({}): S:{} L:{}",
                    channel_name(context, index),
                    mask.start,
                    mask.limit
                );
            }
        }
        write_capped(out, &text)?;
        return Ok(());
    }

    let (channel, next) = find_channel_by_name_or_index(context, args);
    let Some(channel) = channel else {
        write!(out, "OM: Invalid Channel")?;
        return Ok(());
    };
    let name = channel_name(context, channel);
    let index = usize::from(channel);
    if next.eq_ignore_ascii_case("OFF") {
        context.with_vault(&mut |vault| {
            let mask = hop_masks::channel(vault, index);
            hop_masks::set_channel(
                vault,
                index,
                HopMask {
                    active: false,
                    ..mask
                },
            );
        });
        write!(out, "OM: Ch {channel} ({name}) Hopmask DISABLED")?;
    } else if let Some(mask) = start_limit(next) {
        context.with_vault(&mut |vault| hop_masks::set_channel(vault, index, mask));
        write!(
            out,
            "OM: Ch {channel} ({name}) Hopmask ACTIVE (S:{}, L:{})",
            mask.start, mask.limit
        )?;
    } else {
        write!(out, "OM: Invalid Hop Mask (0-7)")?;
    }
    Ok(())
}

/// The port slot for a `PHM` name.
fn port_index(name: &str) -> Option<usize> {
    let is = |long: &str, short: &str| {
        name.eq_ignore_ascii_case(long) || name.eq_ignore_ascii_case(short)
    };
    if is("NODEINFO", "NI") {
        Some(0)
    } else if is("TELEMETRY", "TL") {
        Some(1)
    } else if is("POSITION", "PO") {
        Some(2)
    } else if is("TRACEROUTE", "TR") {
        Some(3)
    } else if is("TEXT", "TX") {
        Some(4)
    } else {
        None
    }
}

fn phm(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        let mut text = String::<256>::new();
        let _ = text.push_str("OM Port Hopmasks:\n");
        for (index, name) in PORT_NAMES.iter().enumerate() {
            let mut mask = HopMask::default();
            context.with_vault(&mut |vault| mask = hop_masks::port(vault, index));
            if mask.active && text.len() < 200 - 25 {
                let _ = writeln!(text, "{name}: S:{} L:{}", mask.start, mask.limit);
            }
        }
        write_capped(out, &text)?;
        return Ok(());
    }

    // C++ copies up to 15 characters of the port token.
    let end = args.find(' ').unwrap_or(args.len());
    let port = crate::args::capped(&args[..end], 15);
    let rest = args[end..].trim_start_matches(' ');
    let Some(index) = port_index(port) else {
        write!(out, "OM: Invalid Port (NI|TL|PO|TR|TX)")?;
        return Ok(());
    };
    if rest.eq_ignore_ascii_case("OFF") {
        context.with_vault(&mut |vault| {
            let mask = hop_masks::port(vault, index);
            hop_masks::set_port(
                vault,
                index,
                HopMask {
                    active: false,
                    ..mask
                },
            );
        });
        write!(out, "OM: Port {port} Hopmask DISABLED")?;
    } else if let Some(mask) = start_limit(rest) {
        context.with_vault(&mut |vault| hop_masks::set_port(vault, index, mask));
        write!(
            out,
            "OM: Port {port} Hopmask ACTIVE (S:{}, L:{})",
            mask.start, mask.limit
        )?;
    } else {
        write!(out, "OM: Invalid Hop Mask (0-7)")?;
    }
    Ok(())
}

/// Writes at most what fits C++'s 200-byte reply buffer.
fn write_capped(out: &mut Response, text: &str) -> core::fmt::Result {
    let mut end = text.len().min(REPLY_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    out.write_str(&text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> std::string::String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        spec.answer(&invocation, context, &mut response).unwrap();
        response.reply().into()
    }

    extern crate std;

    #[test]
    fn global_mask() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &HOPMASK, "/nexus-local HOPMASK"),
            // A fresh C++ vault holds start 3, limit 3.
            "OM Hop Masking: OFF (S:3, L:3)"
        );
        assert_eq!(
            run(&mut context, &HOPMASK, "/nexus-local HOPMASK 3 2"),
            "OM: Hop Masking ACTIVE (Start:3, Limit:2)"
        );
        assert_eq!(
            crate::hop_masks::outgoing(&context.vault, 0, Some(1)),
            Some((3, 2))
        );
        assert_eq!(
            run(&mut context, &HOPMASK, "/nexus-local HOPMASK 8 2"),
            "OM: Invalid Hop Mask (0-7)"
        );
        // C++ atoi made a missing number 0 and applied it; refused here
        // (review NX-10).
        assert_eq!(
            run(&mut context, &HOPMASK, "/nexus-local HOPMASK x"),
            "OM: Invalid Hop Mask (0-7)"
        );
        assert_eq!(
            run(&mut context, &HOPMASK, "/nexus-local HOPMASK 3"),
            "OM: Invalid Hop Mask (0-7)"
        );
        assert_eq!(
            run(&mut context, &HOPMASK, "/nexus-local HOPMASK off"),
            "OM: Hop Masking DISABLED."
        );
        assert_eq!(
            run(&mut context, &HOPMASK, "/nexus-local HOPMASK"),
            "OM Hop Masking: OFF (S:3, L:2)"
        );
    }

    #[test]
    fn channel_masks() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &CHM, "/nexus-local CHM nexus 2 2"),
            "OM: Ch 1 (Nexus) Hopmask ACTIVE (S:2, L:2)"
        );
        assert_eq!(
            run(&mut context, &CHM, "/nexus-local CH-HOPMASK 0 1 4"),
            "OM: Ch 0 (NarrowPlus) Hopmask ACTIVE (S:1, L:4)"
        );
        assert_eq!(
            run(&mut context, &CHM, "/nexus-local CHM"),
            "OM Ch Hopmasks:\nCh 0 (NarrowPlus): S:1 L:4\nCh 1 (Nexus): S:2 L:2\n"
        );
        assert_eq!(
            run(&mut context, &CHM, "/nexus-local CHM 0 OFF"),
            "OM: Ch 0 (NarrowPlus) Hopmask DISABLED"
        );
        assert_eq!(
            run(&mut context, &CHM, "/nexus-local CHM 5 1 1"),
            "OM: Invalid Channel"
        );
        assert_eq!(
            run(&mut context, &CHM, "/nexus-local CHM 1 9 1"),
            "OM: Invalid Hop Mask (0-7)"
        );
        assert_eq!(
            crate::hop_masks::outgoing(&context.vault, 1, None),
            Some((2, 2))
        );
        assert_eq!(crate::hop_masks::outgoing(&context.vault, 0, None), None);
    }

    #[test]
    fn port_masks() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &PHM, "/nexus-local PHM ni 0 0"),
            "OM: Port ni Hopmask ACTIVE (S:0, L:0)"
        );
        assert_eq!(
            run(&mut context, &PHM, "/nexus-local PORT-HOPMASK TEXT 3 3"),
            "OM: Port TEXT Hopmask ACTIVE (S:3, L:3)"
        );
        assert_eq!(
            run(&mut context, &PHM, "/nexus-local PHM"),
            "OM Port Hopmasks:\nNI: S:0 L:0\nTX: S:3 L:3\n"
        );
        assert_eq!(
            run(&mut context, &PHM, "/nexus-local PHM TX OFF"),
            "OM: Port TX Hopmask DISABLED"
        );
        assert_eq!(
            run(&mut context, &PHM, "/nexus-local PHM ROUTING 1 1"),
            "OM: Invalid Port (NI|TL|PO|TR|TX)"
        );
        assert_eq!(
            crate::hop_masks::outgoing(&context.vault, 3, Some(4)),
            Some((0, 0))
        );
    }
}
