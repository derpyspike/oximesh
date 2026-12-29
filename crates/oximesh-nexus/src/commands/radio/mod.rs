// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Radio and modulation commands.
//!
//! TIER lives in its own submodule because it carries preset tables and a
//! multi-line status renderer. Add further radio commands here as small files,
//! not as another arm in a central dispatcher.

pub mod adsb;
pub mod chutil;
pub mod convolutional;
pub mod setters;
pub mod sf_relay;
pub mod split;
pub mod tier;

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::rebroadcast_mode_name;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

pub use adsb::SETADSB;
pub use chutil::{CHUTIL, MSF};
pub use convolutional::CONVOLUTIONAL;
pub use sf_relay::{SETREBROADCASTSF, SETROLESF};
pub use split::{APC, SETFSK, SPLIT};
pub use tier::TIER;

/// `LORA`.
pub const LORA: CommandSpec = CommandSpec {
    names: &["LORA", "LR"],
    usage: help_text!("LORA"),
    summary: help_text!("Current LoRa modem summary"),
    category: Category::Radio,
    scope: Scope::Any,
    run: lora,
};

fn lora(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let info = context.lora();
    writeln!(out, "OM LORA:")?;
    writeln!(
        out,
        "SF:{} BW:{} CR:{}",
        info.spread_factor, info.bandwidth, info.coding_rate
    )?;
    let preset = if info.use_preset { "ACTIVE" } else { "OFF" };
    writeln!(out, "Preset:{} ({preset})", info.modem_preset)?;
    writeln!(
        out,
        "Freq:{:.4}MHz",
        crate::fixed::Fixed(info.override_frequency_mhz)
    )?;
    writeln!(out, "Power:{}dBm", info.tx_power_dbm)?;
    writeln!(out, "IgnoreMQTT:{}", u8::from(info.ignore_mqtt))?;
    writeln!(
        out,
        "Rebroadcast:{}",
        rebroadcast_mode_name(info.rebroadcast_mode)
    )?;
    Ok(())
}

/// `OKTOMQTT`.
pub const OKTOMQTT: CommandSpec = CommandSpec {
    names: &["OKTOMQTT", "OKMQTT", "OMQ"],
    usage: help_text!("OKTOMQTT [ON|OFF|STATUS]"),
    summary: help_text!("Show or change the outgoing OK-to-MQTT bit"),
    category: Category::Radio,
    scope: Scope::Any,
    run: ok_to_mqtt,
};

fn ok_to_mqtt(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let arg = invocation.args.trim();
    let is = |names: &[&str]| names.iter().any(|name| arg.eq_ignore_ascii_case(name));
    if arg.is_empty() || is(&["STATUS", "STAT"]) {
        let state = if context.lora().ok_to_mqtt {
            "ON"
        } else {
            "OFF"
        };
        writeln!(
            out,
            "OM OKTOMQTT: {state} (LoRa config bit 105, ok_to_mqtt on outgoing packets)"
        )?;
    } else if is(&["ON", "TRUE", "ENABLE", "1"]) {
        context.set_ok_to_mqtt(true);
        writeln!(
            out,
            "OM: OKTOMQTT set to ON (saved; next outgoing packet will carry ok_to_mqtt=1)"
        )?;
    } else if is(&["OFF", "FALSE", "DISABLE", "0"]) {
        context.set_ok_to_mqtt(false);
        writeln!(
            out,
            "OM: OKTOMQTT set to OFF (saved; next outgoing packet will carry ok_to_mqtt=0)"
        )?;
    } else {
        writeln!(out, "OM OKTOMQTT: unknown arg '{arg}'")?;
        writeln!(out, "Usage: OKTOMQTT [ON|OFF|STATUS]")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::LORA;
    use crate::context::NexusContext;
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    #[test]
    fn ok_to_mqtt_reads_and_writes_the_config_bit() {
        let invocation = parse("/nexus-local OKTOMQTT").unwrap();
        let mut context = TestContext::default();
        let mut response = Response::new();
        (super::OKTOMQTT.run)(&invocation, &mut context, &mut response).unwrap();
        assert!(response.reply().contains("OFF"));

        let invocation = parse("/nexus-local OKTOMQTT ON").unwrap();
        let mut response = Response::new();
        (super::OKTOMQTT.run)(&invocation, &mut context, &mut response).unwrap();
        assert!(context.lora().ok_to_mqtt);
        assert_eq!(context.saves, 1);
    }

    #[test]
    fn lora_reports_modem_settings() {
        let invocation = parse("/nexus-local LORA").unwrap();
        let mut context = TestContext::default();
        let mut response = Response::new();
        LORA.answer(&invocation, &mut context, &mut response)
            .unwrap();
        // Same layout and values as C++ `LORA` on Phantump.
        assert_eq!(
            response.reply(),
            "OM LORA:\nSF:6 BW:62 CR:5\nPreset:0 (OFF)\nFreq:869.6180MHz\nPower:21dBm\nIgnoreMQTT:0\nRebroadcast:ALL\n"
        );
    }
}
