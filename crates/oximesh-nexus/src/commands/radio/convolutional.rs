// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `CONVOLUTIONAL` (C++ Nexus `93ee8a325`): an LR2021 sends every LoRa
//! packet with the long interleaver and convolutional coding (ON/CR8 = 4/6,
//! CR9 = 4/8). Only LR20xx chips decode it; receiving is unaffected, as the
//! header carries the rate. RAM until reboot.

use core::fmt::Write as _;

use crate::context::{ConvolutionalChange, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

command!(
    CONVOLUTIONAL,
    ["CONVOLUTIONAL", "CONV"],
    Radio,
    "CONVOLUTIONAL [ON [8|9]|OFF]",
    "LR2021: send with long interleaver + convolutional coding",
    convolutional
);

/// Raw coding rate 8: long interleaver + convolutional 4/6 ("CR8").
pub const CR8: u8 = 0x08;
/// Raw coding rate 9: long interleaver + convolutional 4/8 ("CR9").
pub const CR9: u8 = 0x09;

/// C++ `lr2021ConvolutionalArg`: "ON" or "8" = CR8, "9" = CR9, "OFF" = 0,
/// anything else `None`.
pub fn parse_arg(arg: &str) -> Option<u8> {
    if arg.eq_ignore_ascii_case("ON") || arg.eq_ignore_ascii_case("ON 8") || arg == "8" {
        Some(CR8)
    } else if arg.eq_ignore_ascii_case("ON 9") || arg == "9" {
        Some(CR9)
    } else if arg.eq_ignore_ascii_case("OFF") {
        Some(0)
    } else {
        None
    }
}

fn convolutional(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let arg = invocation.args.trim();
    let show = arg.is_empty() || arg.eq_ignore_ascii_case("STATUS");
    if !show {
        let Some(raw) = parse_arg(arg) else {
            write!(out, "JT CONVOLUTIONAL: usage CONVOLUTIONAL [ON [8|9]|OFF]")?;
            return Ok(());
        };
        match context.set_convolutional(raw) {
            ConvolutionalChange::Done => {}
            ConvolutionalChange::Unsupported => {
                write!(out, "JT CONVOLUTIONAL: LR2021 only, not on this radio")?;
                return Ok(());
            }
            ConvolutionalChange::AltModem => {
                write!(
                    out,
                    "JT CONVOLUTIONAL: LoRa only, turn SETFSK/SETFLRC off first"
                )?;
                return Ok(());
            }
        }
    }
    match context.convolutional() {
        0 => write!(
            out,
            "JT CONVOLUTIONAL: OFF (TX on the configured coding rate)"
        )?,
        now => write!(
            out,
            "JT CONVOLUTIONAL: ON CR{now} (LI + convolutional {}) on every TX\nOnly LR2021 nodes can decode it. RAM until reboot",
            if now == CR9 { "4/8" } else { "4/6" }
        )?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::{AltModem, FlrcSetting, TestContext};
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        response.reply().into()
    }

    /// C++ test_lr2021ConvolutionalArg_onIsCR8_9IsCR9_offIs0
    #[test]
    fn arguments_follow_cpp() {
        assert_eq!(parse_arg("ON"), Some(8));
        assert_eq!(parse_arg("on 8"), Some(8));
        assert_eq!(parse_arg("8"), Some(8));
        assert_eq!(parse_arg("ON 9"), Some(9));
        assert_eq!(parse_arg("9"), Some(9));
        assert_eq!(parse_arg("off"), Some(0));
        assert_eq!(parse_arg("7"), None);
        assert_eq!(parse_arg("ONN"), None);
        assert_eq!(parse_arg(""), None);
    }

    #[test]
    fn texts_follow_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local CONVOLUTIONAL ON"),
            "JT CONVOLUTIONAL: LR2021 only, not on this radio"
        );
        context.system.board.radio = "LR2021";
        assert_eq!(
            run(&mut context, "/nexus-local CONVOLUTIONAL"),
            "JT CONVOLUTIONAL: OFF (TX on the configured coding rate)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local CONV ON"),
            "JT CONVOLUTIONAL: ON CR8 (LI + convolutional 4/6) on every TX\nOnly LR2021 nodes can decode it. RAM until reboot"
        );
        assert_eq!(context.convolutional, 8);
        assert_eq!(
            run(&mut context, "/nexus-local CONVOLUTIONAL 9"),
            "JT CONVOLUTIONAL: ON CR9 (LI + convolutional 4/8) on every TX\nOnly LR2021 nodes can decode it. RAM until reboot"
        );
        assert_eq!(
            run(&mut context, "/nexus-local CONVOLUTIONAL STATUS"),
            "JT CONVOLUTIONAL: ON CR9 (LI + convolutional 4/8) on every TX\nOnly LR2021 nodes can decode it. RAM until reboot"
        );
        assert_eq!(
            run(&mut context, "/nexus-local CONVOLUTIONAL 10"),
            "JT CONVOLUTIONAL: usage CONVOLUTIONAL [ON [8|9]|OFF]"
        );
        assert_eq!(context.convolutional, 9);
        assert_eq!(
            run(&mut context, "/nexus-local CONVOLUTIONAL OFF"),
            "JT CONVOLUTIONAL: OFF (TX on the configured coding rate)"
        );
        // LoRa only: not while FLRC runs, but OFF still works
        context.alt_modem = Some(AltModem::Flrc(FlrcSetting {
            bitrate_kbps: 650,
            cr: 3,
            bt: 2,
            preamble_bits: 16,
        }));
        assert_eq!(
            run(&mut context, "/nexus-local CONVOLUTIONAL ON"),
            "JT CONVOLUTIONAL: LoRa only, turn SETFSK/SETFLRC off first"
        );
        assert_eq!(context.convolutional, 0);
    }
}
