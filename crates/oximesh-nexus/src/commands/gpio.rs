// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `GPIO`: read, write and re-mode pins, and watch up to 64 of them, with
//! the C++ texts. Pin numbers are the board's (on nRF52 the C++ variant's
//! digital pin numbers).
//!
//! Unlike C++, pins the board itself uses (radio, flash, display, buttons,
//! USB) are refused (Jenny, 2026-11-28): a remote `GPIO W` on the radio's
//! chip select would hang the node.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::args::{atoi, skip_token, strtol};
use crate::context::{GpioError, GpioMode, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

command!(
    GPIO,
    ["GPIO"],
    System,
    "GPIO <W|R|M|WATCH> <pin> [H|L|IN|OUT|PU]",
    "Read, write, re-mode or watch a pin",
    gpio
);

fn starts(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// The refusal for a pin the command could not touch.
fn refused(pin: i32, error: GpioError, out: &mut Response) -> Result<(), CommandError> {
    match error {
        GpioError::Reserved => write!(out, "OM: GPIO {pin} is used by the board (refused)")?,
        GpioError::Unavailable => write!(out, "OM: GPIO {pin} is not available on this board")?,
    }
    Ok(())
}

fn gpio(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    if p.is_empty() {
        write!(out, "OM: GPIO <W|R|M|WATCH> <pin> [val]")?;
        return Ok(());
    }
    if starts(p, "WATCH") {
        let sub = skip_token(p);
        if sub.is_empty() {
            let mut mask = 0;
            context.with_vault(&mut |vault| mask = vault.u64(fields::GPIO_WATCH_MASK));
            write!(
                out,
                "OM GPIO Watch Mask: 0x{:08X}{:08X}",
                mask >> 32,
                mask & 0xFFFF_FFFF
            )?;
            return Ok(());
        }
        if sub.eq_ignore_ascii_case("OFF") {
            context.with_vault(&mut |vault| vault.set_u64(fields::GPIO_WATCH_MASK, 0));
            context.gpio_watch_changed();
            write!(out, "OM: GPIO Watching DISABLED")?;
            return Ok(());
        }
        // Not a number is no pin, not pin 0 as C++ `atoi` (review M-15).
        let pin = number(sub);
        if !(0..=63).contains(&pin) {
            write!(out, "OM: Invalid Pin (0-63)")?;
            return Ok(());
        }
        let bit = 1u64 << pin;
        let mut mask = 0;
        context.with_vault(&mut |vault| mask = vault.u64(fields::GPIO_WATCH_MASK));
        if mask & bit != 0 {
            context.with_vault(&mut |vault| vault.set_u64(fields::GPIO_WATCH_MASK, mask & !bit));
            context.gpio_watch_changed();
            write!(out, "OM: Unwatched GPIO {pin}")?;
            return Ok(());
        }
        // C++ makes a watched pin an input with pull-up and notes its level.
        if let Err(error) = context.gpio_mode(pin as u8, GpioMode::PullUp) {
            return refused(pin, error, out);
        }
        context.with_vault(&mut |vault| vault.set_u64(fields::GPIO_WATCH_MASK, mask | bit));
        context.gpio_watch_started(pin as u8);
        context.gpio_watch_changed();
        write!(out, "OM: Watching GPIO {pin}")?;
        return Ok(());
    }
    let op = p.as_bytes()[0].to_ascii_uppercase();
    let p = skip_token(p);
    if p.is_empty() {
        write!(out, "OM: GPIO <W|R|M|WATCH> <pin>")?;
        return Ok(());
    }
    let pin = number(p);
    if !(0..=128).contains(&pin) {
        write!(out, "OM: Invalid Pin (0-128)")?;
        return Ok(());
    }
    let value = skip_token(p);
    match op {
        b'W' => {
            if value.is_empty() {
                write!(out, "OM: Usage: GPIO W <pin> <H|L>")?;
                return Ok(());
            }
            let high = value.eq_ignore_ascii_case("H")
                || value.eq_ignore_ascii_case("HIGH")
                || atoi(value) > 0;
            match context.gpio_write(pin as u8, high) {
                Ok(()) => write!(
                    out,
                    "OM: GPIO {pin} set to {}",
                    if high { "HIGH" } else { "LOW" }
                )?,
                Err(error) => refused(pin, error, out)?,
            }
        }
        b'R' => match context.gpio_read(pin as u8) {
            Ok(high) => write!(
                out,
                "OM: GPIO {pin} is {}",
                if high { "HIGH" } else { "LOW" }
            )?,
            Err(error) => refused(pin, error, out)?,
        },
        b'M' => {
            if value.is_empty() {
                write!(out, "OM: Usage: GPIO M <pin> <IN|OUT|PU>")?;
                return Ok(());
            }
            let word = value.split(' ').next().unwrap_or("");
            let (mode, name) = if word.eq_ignore_ascii_case("IN") {
                (GpioMode::Input, "INPUT")
            } else if word.eq_ignore_ascii_case("OUT") {
                (GpioMode::Output, "OUTPUT")
            } else if word.eq_ignore_ascii_case("PU") {
                (GpioMode::PullUp, "INPUT_PULLUP")
            } else {
                write!(out, "OM: GPIO M invalid mode (IN|OUT|PU)")?;
                return Ok(());
            };
            match context.gpio_mode(pin as u8, mode) {
                Ok(()) => write!(out, "OM: GPIO {pin} mode set to {name}")?,
                Err(error) => refused(pin, error, out)?,
            }
        }
        _ => write!(out, "OM: GPIO [W|R|M|WATCH]")?,
    }
    Ok(())
}

/// The leading number, or -1 when there is none.
fn number(text: &str) -> i32 {
    strtol(text)
        .0
        .map_or(-1, |value| value.clamp(-1, 1_000) as i32)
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
    fn texts_and_board_pins() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local GPIO"),
            "OM: GPIO <W|R|M|WATCH> <pin> [val]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO R"),
            "OM: GPIO <W|R|M|WATCH> <pin>"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO W 4 H"),
            "OM: GPIO 4 set to HIGH"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO R 4"),
            "OM: GPIO 4 is HIGH"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO W 4"),
            "OM: Usage: GPIO W <pin> <H|L>"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO M 4 PU"),
            "OM: GPIO 4 mode set to INPUT_PULLUP"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO M 4 X"),
            "OM: GPIO M invalid mode (IN|OUT|PU)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO X 4"),
            "OM: GPIO [W|R|M|WATCH]"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO R 200"),
            "OM: Invalid Pin (0-128)"
        );
        // Not a number is no pin, not pin 0 (M-15).
        assert_eq!(
            run(&mut context, "/nexus-local GPIO W led H"),
            "OM: Invalid Pin (0-128)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO WATCH led"),
            "OM: Invalid Pin (0-63)"
        );
        // The test board uses pin 8 for its radio.
        assert_eq!(
            run(&mut context, "/nexus-local GPIO W 8 L"),
            "OM: GPIO 8 is used by the board (refused)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO WATCH 8"),
            "OM: GPIO 8 is used by the board (refused)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO WATCH 5"),
            "OM: Watching GPIO 5"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO WATCH"),
            "OM GPIO Watch Mask: 0x0000000000000020"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO WATCH 5"),
            "OM: Unwatched GPIO 5"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO WATCH 64"),
            "OM: Invalid Pin (0-63)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local GPIO WATCH OFF"),
            "OM: GPIO Watching DISABLED"
        );
    }
}
