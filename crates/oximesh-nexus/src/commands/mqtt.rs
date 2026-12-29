// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `MQTT`: link status and the Nexus uplink override mode.
//!
//! Mode 0 DEFAULT follows the `ok_to_mqtt` bit (not enforced for a private
//! broker), 1 ALWAYS-UPLOAD ignores it, 2 STRICT-PRIVACY enforces it even
//! for a private broker. As C++, a set changes the RAM vault; `SAVE` keeps it.
//!
//! OxiMesh adds `MQTT RAW`, a muxtastic-style raw gateway: every LoRa frame
//! heard goes to `raw/<REGION>/!<sender>` (`ALL`), or only those the normal
//! uplink did not publish (`UNCOVERED`, also `ON`). It lives in the OxiMesh
//! vault (`/oximesh.bin`), written by `SAVE` too. The status gains a `Raw:`
//! line.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `MQTT [DEFAULT|ALWAYS|STRICT]`, `MQTT RAW [OFF|ON|UNCOVERED|ALL]`.
pub const MQTT: CommandSpec = CommandSpec {
    names: &["MQTT"],
    usage: help_text!("MQTT [DEFAULT|ALWAYS|STRICT] | MQTT RAW [OFF|ON|UNCOVERED|ALL]"),
    summary: help_text!("MQTT link status, or set the uplink override mode"),
    category: Category::System,
    scope: Scope::Any,
    run: mqtt,
};

const MODES: [&str; 3] = ["DEFAULT", "ALWAYS-UPLOAD", "STRICT-PRIVACY"];
const RAW_MODES: [&str; 3] = ["OFF", "UNCOVERED", "ALL"];

fn raw(
    argument: &str,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let is = |names: &[&str]| names.iter().any(|name| argument.eq_ignore_ascii_case(name));
    let mode = if argument.is_empty() {
        let mode = context.mqtt_raw_mode();
        let name = RAW_MODES.get(usize::from(mode)).copied().unwrap_or("UNK");
        write!(out, "OM: MQTT Raw is {name}")?;
        return Ok(());
    } else if is(&["OFF", "0"]) {
        0
    } else if is(&["ON", "UNCOVERED", "1"]) {
        1
    } else if is(&["ALL", "2"]) {
        2
    } else {
        write!(out, "OM: Invalid MQTT Raw mode (OFF|UNCOVERED|ALL)")?;
        return Ok(());
    };
    context.set_mqtt_raw_mode(mode);
    write!(out, "OM: MQTT Raw set to {}.", RAW_MODES[usize::from(mode)])?;
    Ok(())
}

fn mqtt(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let argument = invocation.args.trim_start_matches(' ');
    let raw_word = argument
        .get(..3)
        .is_some_and(|word| word.eq_ignore_ascii_case("RAW"));
    if raw_word && (argument.len() == 3 || argument.as_bytes()[3] == b' ') {
        return raw(argument[3..].trim(), context, out);
    }
    if argument.is_empty() {
        let status = context.mqtt_status();
        let mut mode = 0;
        context.with_vault(&mut |vault| mode = vault.u8(fields::MQTT_OVERRIDE_MODE));
        let link = if status.connected {
            "CONNECTED"
        } else if status.proxy {
            "PROXY"
        } else {
            "DISCONNECTED"
        };
        write!(
            out,
            "OM MQTT [{link}]:\nStatus: {}\nMode: {}\nSrv: {}\nMap: {}\nRaw: {}",
            if status.enabled {
                "ENABLED"
            } else {
                "DISABLED"
            },
            MODES.get(usize::from(mode)).copied().unwrap_or("UNK"),
            status.address,
            if status.map_reports { "ON" } else { "OFF" },
            RAW_MODES
                .get(usize::from(context.mqtt_raw_mode()))
                .copied()
                .unwrap_or("UNK")
        )?;
        return Ok(());
    }
    let is = |names: &[&str]| names.iter().any(|name| argument.eq_ignore_ascii_case(name));
    let mode = if is(&["DEFAULT", "0"]) {
        0
    } else if is(&["ALWAYS", "1", "ALWAYS-UPLOAD"]) {
        1
    } else if is(&["STRICT", "2", "STRICT-PRIVACY"]) {
        2
    } else {
        write!(out, "OM: Invalid MQTT Mode (DEFAULT|ALWAYS|STRICT)")?;
        return Ok(());
    };
    context.with_vault(&mut |vault| vault.set_u8(fields::MQTT_OVERRIDE_MODE, mode));
    write!(
        out,
        "OM: MQTT Override set to {}.",
        MODES[usize::from(mode)]
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn reply(line: &str, context: &mut TestContext) -> heapless::String<160> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = MQTT.answer(&invocation, context, &mut response);
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn mqtt_shows_status_and_sets_the_mode_like_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            reply("/nexus-local MQTT", &mut context).as_str(),
            "OM MQTT [DISCONNECTED]:\nStatus: DISABLED\nMode: DEFAULT\nSrv: \nMap: OFF\nRaw: OFF"
        );
        assert_eq!(
            reply("/nexus-local MQTT RAW", &mut context).as_str(),
            "OM: MQTT Raw is OFF"
        );
        assert_eq!(
            reply("/nexus-local MQTT raw on", &mut context).as_str(),
            "OM: MQTT Raw set to UNCOVERED."
        );
        assert_eq!(context.mqtt_raw, 1);
        assert_eq!(
            reply("/nexus-local MQTT RAW all", &mut context).as_str(),
            "OM: MQTT Raw set to ALL."
        );
        assert_eq!(
            reply("/nexus-local MQTT RAW x", &mut context).as_str(),
            "OM: Invalid MQTT Raw mode (OFF|UNCOVERED|ALL)"
        );
        assert_eq!(
            reply("/nexus-local MQTT always", &mut context).as_str(),
            "OM: MQTT Override set to ALWAYS-UPLOAD."
        );
        assert_eq!(context.vault.u8(fields::MQTT_OVERRIDE_MODE), 1);
        assert_eq!(
            reply("/nexus-local MQTT 2", &mut context).as_str(),
            "OM: MQTT Override set to STRICT-PRIVACY."
        );
        assert_eq!(
            reply("/nexus-local MQTT x", &mut context).as_str(),
            "OM: Invalid MQTT Mode (DEFAULT|ALWAYS|STRICT)"
        );
    }
}
