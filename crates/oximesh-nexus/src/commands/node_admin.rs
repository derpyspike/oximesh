// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Node actions with the C++ texts: `REBOOT`, `TX ON|OFF`, `NAME`, `OWNER`,
//! `FIXMYINFO`/`FMI`, `FAKEHW`, `GOODPRACTICES`, `BSAVE` and `BLOAD`.

use core::fmt::Write as _;

use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Deferred, Response};

command!(
    REBOOT,
    ["REBOOT"],
    System,
    "REBOOT",
    "Reboot in 20 s",
    reboot,
    Targeted
);
#[cfg(not(feature = "no-cmd-bleota"))]
command!(
    BLEOTA,
    ["BLEOTA", "BLEDFU"],
    System,
    "BLEOTA",
    "nRF52: reboot into the bootloader's Bluetooth update mode in 20 s",
    ble_ota,
    Targeted
);
command!(
    TX,
    ["TX"],
    Radio,
    "TX ON|OFF",
    "Allow or stop LoRa transmit",
    tx
);
command!(
    NAME,
    ["NAME"],
    Nodes,
    "NAME <long name>",
    "Set the long name (RAM)",
    name
);
command!(
    OWNER,
    ["OWNER"],
    Nodes,
    "OWNER <short> <long>",
    "Set the short and long name (RAM)",
    owner
);
command!(
    FIXMYINFO,
    ["FIXMYINFO", "FMI"],
    Nodes,
    "FIXMYINFO",
    "Copy the owner into our own NodeDB record",
    fix_my_info
);
command!(
    FAKEHW,
    ["FAKEHW"],
    Unlisted,
    "FAKEHW [<model 0-254>]",
    "Show or set the hardware model NodeInfo names (0 = the board's own); saved",
    fake_hw
);
command!(
    GOODPRACTICES,
    ["GOODPRACTICES", "BUENASPRACTICAS", "GP", "BP"],
    System,
    "GOODPRACTICES",
    "Airtime best practices: NodeInfo/position 72 h, telemetry 24 h",
    good_practices
);
command!(
    SETCONFIG,
    ["SETCONFIG"],
    System,
    "SETCONFIG NI|TEL_D|TEL_E|TEL_P|POS|SMART|FIXED|GPS <val> | LOC lat,lon",
    "Change one config value",
    set_config
);
command!(
    BSAVE,
    ["BSAVE"],
    Storage,
    "BSAVE",
    "Save a config snapshot to flash",
    backup
);
command!(
    BLOAD,
    ["BLOAD"],
    Storage,
    "BLOAD",
    "Restore the config snapshot and reboot",
    restore
);

fn exact(invocation: &Invocation<'_>) -> Result<(), CommandError> {
    if invocation.args.trim_start_matches(' ').is_empty() {
        Ok(())
    } else {
        Err(CommandError::Usage)
    }
}

fn reboot(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    exact(invocation)?;
    context.reboot(20);
    write!(out, "OM: Rebooting in 20s...")?;
    Ok(())
}

/// `BLEOTA`: the bootloader takes the update from nRF Connect. It is open to
/// anyone in Bluetooth range, and starts the old firmware again after 6
/// minutes without an upload.
#[cfg(not(feature = "no-cmd-bleota"))]
fn ble_ota(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    exact(invocation)?;
    if context.ble_dfu(20) {
        write!(
            out,
            "OM: Bluetooth update mode in 20s, for 6 min. Send the .zip with nRF Connect"
        )?;
    } else {
        write!(out, "OM BLEOTA:\nOnly available on nRF52")?;
    }
    Ok(())
}

fn tx(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.eq_ignore_ascii_case("ON") {
        context.set_tx_enabled(true);
        write!(out, "OM: LoRa TX ENABLED")?;
    } else if args.eq_ignore_ascii_case("OFF") {
        context.set_tx_enabled(false);
        write!(out, "OM: LoRa TX DISABLED (Silent)")?;
    } else {
        return Err(CommandError::Usage);
    }
    Ok(())
}

/// C++ copies into `owner.long_name[40]`: at most 39 bytes.
fn long_name(text: &str) -> &str {
    &text[..floor_char_boundary(text, 39)]
}

fn name(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        return Err(CommandError::Usage);
    }
    let long = long_name(args);
    context.set_owner_names(None, long);
    write!(out, "OM: Name set to '{long}'.")?;
    Ok(())
}

fn owner(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let args = invocation.args.trim_start_matches(' ');
    if args.is_empty() {
        return Err(CommandError::Usage);
    }
    // The short name is the first token, at most 4 bytes.
    let token_end = args.find(' ').unwrap_or(args.len());
    let short_end = floor_char_boundary(&args[..token_end], 4);
    let short = &args[..short_end];
    let long = args[short_end..].trim_start_matches(' ');
    if short.is_empty() || long.is_empty() {
        write!(out, "OM: Usage - OWNER <short> <long>")?;
        return Ok(());
    }
    let long = long_name(long);
    context.set_owner_names(Some(short), long);
    write!(out, "OM: Owner updated to {short} / {long}.")?;
    Ok(())
}

fn fix_my_info(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    exact(invocation)?;
    match context.fix_own_record() {
        None => write!(out, "OM FMI Error: Local node not found in NodeDB!")?,
        Some(fixed) if fixed.is_empty() => write!(out, "OM FMI: Info already in sync.")?,
        Some(fixed) => write!(out, "OM FMI: Fixed fields: {fixed}")?,
    }
    Ok(())
}

/// C++ `FAKEHW` (private build): `owner.hw_model` lives in the device
/// state, not in the vault, and survives a reboot. C++ stores 0 and names
/// the board's own model from the next boot on; here 0 takes it at once.
fn fake_hw(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let arg = invocation.args.trim_start_matches(' ');
    let real = context.system().board.hw_model;
    let old = context.owner_hw_model();
    if arg.is_empty() {
        write!(
            out,
            "OM FAKEHW: owner.hw_model={old} (real={real}). Persisted in device state. /nexus FAKEHW <int> to change."
        )?;
        return Ok(());
    }
    match arg.parse::<i32>() {
        Ok(model @ 0..=254) => {
            let model = if model == 0 { real } else { model };
            context.set_owner_hw_model(model);
            write!(
                out,
                "OM FAKEHW: hw_model {old} -> {model} (persisted in device state)"
            )?;
        }
        _ => write!(
            out,
            "OM FAKEHW: invalid model '{arg}' (valid 0..254, 0=real)"
        )?,
    }
    Ok(())
}

fn good_practices(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    exact(invocation)?;
    let bumped = context.apply_good_practices();
    write!(
        out,
        "OM: Good Practices applied: NI=72h, POS=72h, SmartPos=OFF, TelemBumped={bumped} (to 24h)"
    )?;
    Ok(())
}

/// Degrees as Meshtastic stores them: whole 1e-7 steps, within `max`
/// degrees.
fn degrees_e7(text: &str, max: i32) -> Option<i32> {
    let value = (crate::args::parse_decimal(text)? * 1e7) as i32;
    (value.unsigned_abs() <= max as u32 * 10_000_000).then_some(value)
}

fn set_config(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    use crate::args::skip_token;
    use crate::context::ConfigValue;
    let key = invocation.args.trim_start_matches(' ');
    let value = skip_token(key);
    let starts = |prefix: &str| {
        key.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    // C++ casts atoi into a uint32_t: a missing value was 0 and -1 became
    // 4294967295; a switch took anything but ON as OFF (review NX-12/21).
    let interval = ["NI", "TEL_D", "TEL_E", "TEL_P", "POS"]
        .iter()
        .any(|key| starts(key));
    let number = crate::args::number_in(value, 0..=i64::from(u32::MAX));
    if interval && number.is_none() {
        write!(out, "OM SETCONFIG: give a number of seconds (0 = default)")?;
        return Ok(());
    }
    let number = number.unwrap_or(0) as u32;
    let switch = ["SMART", "FIXED", "GPS"].iter().any(|k| starts(k));
    let on = value.eq_ignore_ascii_case("ON");
    if switch && !on && !value.eq_ignore_ascii_case("OFF") {
        write!(out, "OM SETCONFIG: ON or OFF")?;
        return Ok(());
    }
    let change = if starts("NI") {
        Some(ConfigValue::NodeInfo(number))
    } else if starts("TEL_D") {
        Some(ConfigValue::DeviceTelemetry(number))
    } else if starts("TEL_E") {
        Some(ConfigValue::EnvironmentTelemetry(number))
    } else if starts("TEL_P") {
        Some(ConfigValue::PowerTelemetry(number))
    } else if starts("POS") {
        Some(ConfigValue::Position(number))
    } else if starts("SMART") {
        Some(ConfigValue::SmartPosition(on))
    } else if starts("FIXED") {
        Some(ConfigValue::FixedPosition(on))
    } else if starts("GPS") {
        Some(ConfigValue::Gps(on))
    } else if starts("LOC") {
        value.split_once(',').and_then(|(lat, lon)| {
            let lat = degrees_e7(lat, 90)?;
            let lon = degrees_e7(lon.trim_matches(' '), 180)?;
            write!(
                out,
                "OM: Manual location set to {:.5},{:.5}",
                crate::fixed::Fixed(lat as f32 / 1e7),
                crate::fixed::Fixed(lon as f32 / 1e7)
            )
            .ok();
            Some(ConfigValue::Location(lat, lon))
        })
    } else {
        None
    };
    match change {
        Some(change) => {
            context.apply_config_value(change);
            if out.reply().is_empty() {
                let stored = context.config_view().node_info_secs;
                if starts("NI") && stored > number {
                    write!(out, "OM: NI set to {stored}s, the minimum.")?;
                } else {
                    write!(out, "OM: Config updated.")?;
                }
            }
        }
        None => write!(
            out,
            "OM SETCONFIG: NI|TEL_D|TEL_E|TEL_P|POS|SMART|FIXED|GPS <val> | LOC lat,lon"
        )?,
    }
    Ok(())
}

fn backup(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    exact(invocation)?;
    context.request_backup();
    out.defer(Deferred::Backup);
    Ok(())
}

fn restore(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    exact(invocation)?;
    context.request_restore();
    out.defer(Deferred::Restore);
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use super::*;
    use crate::command::CommandSpec;
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> String {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = spec.answer(&invocation, context, &mut response);
        response.reply().into()
    }

    #[test]
    fn fakehw_shows_sets_and_reverts() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &FAKEHW, "/nexus-local FAKEHW"),
            "OM FAKEHW: owner.hw_model=43 (real=43). Persisted in device state. /nexus FAKEHW <int> to change."
        );
        assert_eq!(
            run(&mut context, &FAKEHW, "/nexus-local FAKEHW 110"),
            "OM FAKEHW: hw_model 43 -> 110 (persisted in device state)"
        );
        assert_eq!(context.owner_hw_model, 110);
        assert_eq!(
            run(&mut context, &FAKEHW, "/nexus-local FAKEHW"),
            "OM FAKEHW: owner.hw_model=110 (real=43). Persisted in device state. /nexus FAKEHW <int> to change."
        );
        for bad in ["255", "-1", "12x", "4 4", "x", "99999999999"] {
            assert_eq!(
                run(
                    &mut context,
                    &FAKEHW,
                    &std::format!("/nexus-local FAKEHW {bad}")
                ),
                std::format!("OM FAKEHW: invalid model '{bad}' (valid 0..254, 0=real)")
            );
        }
        assert_eq!(context.owner_hw_model, 110);
        // 0 names the board's own model again, at once.
        assert_eq!(
            run(&mut context, &FAKEHW, "/nexus-local FAKEHW 0"),
            "OM FAKEHW: hw_model 110 -> 43 (persisted in device state)"
        );
        assert_eq!(context.owner_hw_model, 43);
    }

    #[test]
    fn forms_as_cpp() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, &REBOOT, "/nexus-local REBOOT"),
            "OM: Rebooting in 20s..."
        );
        assert_eq!(
            run(&mut context, &REBOOT, "/nexus-local REBOOT now"),
            "OM: Usage: REBOOT"
        );
        assert_eq!(
            run(&mut context, &TX, "/nexus-local TX off"),
            "OM: LoRa TX DISABLED (Silent)"
        );
        assert_eq!(
            run(&mut context, &TX, "/nexus-local TX"),
            "OM: Usage: TX ON|OFF"
        );
        assert_eq!(
            run(&mut context, &NAME, "/nexus-local NAME Jenny's node"),
            "OM: Name set to 'Jenny's node'."
        );
        assert_eq!(
            run(&mut context, &OWNER, "/nexus-local OWNER Abcdef Long name"),
            "OM: Owner updated to Abcd / ef Long name."
        );
        assert_eq!(
            run(&mut context, &OWNER, "/nexus-local OWNER Ab"),
            "OM: Usage - OWNER <short> <long>"
        );
        assert_eq!(
            run(&mut context, &FIXMYINFO, "/nexus-local FMI"),
            "OM FMI Error: Local node not found in NodeDB!"
        );
        assert_eq!(
            run(&mut context, &GOODPRACTICES, "/nexus-local GP"),
            "OM: Good Practices applied: NI=72h, POS=72h, SmartPos=OFF, TelemBumped=0 (to 24h)"
        );
        assert_eq!(
            run(&mut context, &SETCONFIG, "/nexus-local SETCONFIG NI 7200"),
            "OM: Config updated."
        );
        assert_eq!(
            run(
                &mut context,
                &SETCONFIG,
                "/nexus-local SETCONFIG LOC 40.4168,-3.7038"
            ),
            "OM: Manual location set to 40.41680,-3.70380"
        );
        assert_eq!(
            run(&mut context, &SETCONFIG, "/nexus-local SETCONFIG LOC 40"),
            "OM SETCONFIG: NI|TEL_D|TEL_E|TEL_P|POS|SMART|FIXED|GPS <val> | LOC lat,lon"
        );
        // Review NX-12/21: no number, a negative one, a switch word other
        // than ON/OFF and an impossible location change nothing.
        for (line, reply) in [
            (
                "SETCONFIG TEL_D",
                "OM SETCONFIG: give a number of seconds (0 = default)",
            ),
            (
                "SETCONFIG POS -1",
                "OM SETCONFIG: give a number of seconds (0 = default)",
            ),
            ("SETCONFIG GPS", "OM SETCONFIG: ON or OFF"),
            ("SETCONFIG GPS MAYBE", "OM SETCONFIG: ON or OFF"),
        ] {
            let line = std::format!("/nexus-local {line}");
            assert_eq!(run(&mut context, &SETCONFIG, &line), reply, "{line}");
        }
        assert!(run(
            &mut context,
            &SETCONFIG,
            "/nexus-local SETCONFIG LOC 999,999"
        )
        .starts_with("OM SETCONFIG: NI|"));
        let invocation = parse("/nexus-local BLOAD").unwrap();
        let mut response = Response::new();
        BLOAD
            .answer(&invocation, &mut context, &mut response)
            .unwrap();
        assert_eq!(response.deferred(), Some(&Deferred::Restore));
        let mut done = Response::new();
        Deferred::Backup.finish(false, &mut done);
        assert_eq!(done.reply(), "OM: BSAVE Error - Flash write failed.");
    }
}
