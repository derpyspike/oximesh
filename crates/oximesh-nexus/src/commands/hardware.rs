// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Sensors and power with the C++ texts: `ENV`, `POWER`, `PMGT`, `INALM`,
//! `SENSORS`, `TM` and `ACC`; and the screen's `BRIGHTNESS` (OxiMesh only).

use core::fmt::Write as _;

use oximesh_store::nexus_vault::fields;

use crate::args::skip_token;
#[cfg(any(test, feature = "traffic-management"))]
use crate::context::TrafficSetting;
use crate::context::{NexusContext, PowerChange};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{Deferred, Response};

command!(
    BRIGHTNESS,
    ["BRIGHTNESS"],
    System,
    "BRIGHTNESS [1-255]",
    "Show or set the screen brightness",
    brightness
);
command!(
    ENV,
    ["ENV"],
    Telemetry,
    "ENV",
    "Latest environment sensor reading",
    env
);
command!(
    POWER,
    ["POWER"],
    Telemetry,
    "POWER",
    "Power sensor channels and airtime",
    power
);
command!(
    PMGT,
    ["PMGT*"],
    System,
    "PMGT [SAVING ON|OFF|SHUTDOWN|BT_WAIT|SDS|LS|MIN_WAKE <s>|ADC <x>]",
    "Power management settings",
    pmgt
);
command!(
    INALM,
    ["INALM"],
    Telemetry,
    "INALM [ON|OFF]",
    "INA legacy math switch",
    inalm
);
command!(
    SENSORS,
    ["SENSORS"],
    Telemetry,
    "SENSORS",
    "I2C devices, live power/environment, GPS",
    sensors
);
command!(
    TM,
    ["TM*"],
    Routing,
    "TM [CONFIG|RESET|...]",
    "Traffic management module",
    tm
);
command!(ACC, ["ACC"], Telemetry, "ACC", "Accelerometer sample", acc);

/// `BRIGHTNESS [1-255]` (OxiMesh only; C++ changes it from its on-device
/// menu): the screen's `DeviceUIConfig.screen_brightness`, saved and applied
/// at once.
fn brightness(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(current) = context.screen_brightness() else {
        write!(out, "OM: No screen on this board")?;
        return Ok(());
    };
    let arg = invocation.args.trim();
    if arg.is_empty() {
        write!(out, "OM Screen brightness: {current}/255")?;
        return Ok(());
    }
    match arg.parse::<u16>() {
        Ok(level @ 1..=255) => {
            context.set_screen_brightness(level as u8);
            write!(out, "OM: Screen brightness set to {level}/255")?;
        }
        _ => write!(out, "OM: Invalid brightness (1-255)")?,
    }
    Ok(())
}

/// The commands that show what the sensors say, and so read them first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// `TELEMETRY`.
    Telemetry,
    /// `ENV`.
    Env,
    /// `POWER`.
    Power,
    /// `SENSORS`.
    Sensors,
}

impl Reading {
    /// Answers now, or once the sensors have been read.
    pub(super) fn answer(
        self,
        context: &mut dyn NexusContext,
        out: &mut Response,
    ) -> Result<(), CommandError> {
        if context.wait_for_readings() {
            out.defer(Deferred::Reading(self));
            return Ok(());
        }
        self.show(context, out)
    }

    /// Writes the answer from the latest readings.
    pub fn show(
        self,
        context: &mut dyn NexusContext,
        out: &mut Response,
    ) -> Result<(), CommandError> {
        match self {
            Reading::Telemetry => super::telemetry::show(context, out),
            Reading::Env => show_env(context, out),
            Reading::Power => show_power(context, out),
            Reading::Sensors => show_sensors(context, out),
        }
    }
}

fn env(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.is_empty() {
        return Err(CommandError::Usage);
    }
    Reading::Env.answer(context, out)
}

fn show_env(context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    let Some(reading) = context.environment() else {
        write!(out, "OM ENV: No sensor data available")?;
        return Ok(());
    };
    writeln!(out, "OM ENV:")?;
    if let Some(value) = reading.temperature {
        write!(out, "Temp:{value:.1}C ", value = crate::fixed::Fixed(value))?;
    }
    if let Some(value) = reading.humidity {
        write!(out, "Hum:{value:.0}% ", value = crate::fixed::Fixed(value))?;
    }
    if let Some(value) = reading.pressure {
        writeln!(
            out,
            "Pres:{value:.2}hPa",
            value = crate::fixed::Fixed(value)
        )?;
    }
    if let Some(value) = reading.lux {
        write!(out, "Lux:{value:.0} ", value = crate::fixed::Fixed(value))?;
    }
    if let Some(value) = reading.uv_lux {
        write!(
            out,
            "UV Index:{value:.0}",
            value = crate::fixed::Fixed(value)
        )?;
    }
    Ok(())
}

fn power(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.is_empty() {
        return Err(CommandError::Usage);
    }
    Reading::Power.answer(context, out)
}

fn show_power(context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    let channels = context
        .power_reading()
        .map(|reading| reading.channels)
        .unwrap_or_default()
        .map(|(volts, milliamps)| (volts.unwrap_or(0.0), milliamps.unwrap_or(0.0)));
    let live = |(volts, milliamps): (f32, f32)| volts > 0.0 || milliamps != 0.0;
    writeln!(out, "OM POWER:")?;
    if live(channels[0]) {
        for (index, &channel) in channels.iter().enumerate() {
            // C++ shows channels 2 and 3 only when they read something.
            if index == 0 || live(channel) {
                let n = index + 1;
                writeln!(
                    out,
                    "V{n}:{:.2}V I{n}:{:.0}mA",
                    crate::fixed::Fixed(channel.0),
                    crate::fixed::Fixed(channel.1)
                )?;
            }
        }
    } else {
        writeln!(out, "No Sensor Data")?;
    }
    let telemetry = context.telemetry();
    write!(
        out,
        "ChU:{:.1}% TxU:{:.1}%",
        crate::fixed::Fixed(telemetry.channel_utilization.unwrap_or(0.0)),
        crate::fixed::Fixed(telemetry.air_util_tx.unwrap_or(0.0))
    )?;
    Ok(())
}

fn starts(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn pmgt(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++: everything after the four letters.
    let p = invocation
        .line
        .get(4..)
        .unwrap_or("")
        .trim_start_matches(' ');
    if p.is_empty() {
        let c = context.power_config();
        write!(
            out,
            "OM PMGT:\nPS:{} SD:{} BT:{}\nSDS:{} LS:{} MW:{}",
            u8::from(c.power_saving),
            c.shutdown_secs,
            c.bluetooth_wait_secs,
            c.sds_secs,
            c.ls_secs,
            c.min_wake_secs
        )?;
        return Ok(());
    }
    let value = skip_token(p);
    let on = value.eq_ignore_ascii_case("ON") || value == "1";
    let number = crate::args::whole_number(value, 10).and_then(|secs| u32::try_from(secs).ok());
    let ratio = crate::args::parse_decimal(value).filter(|ratio| *ratio >= 0.0);
    let valid = if starts(p, "SAVING ") {
        on || value.eq_ignore_ascii_case("OFF") || value == "0"
    } else if starts(p, "ADC ") {
        ratio.is_some()
    } else {
        number.is_some()
    };
    let seconds = number.unwrap_or(0);
    let change = if starts(p, "SAVING ") {
        Some(PowerChange::Saving(on))
    } else if starts(p, "SHUTDOWN ") {
        Some(PowerChange::Shutdown(seconds))
    } else if starts(p, "BT_WAIT ") {
        Some(PowerChange::BluetoothWait(seconds))
    } else if starts(p, "SDS ") {
        Some(PowerChange::Sds(seconds))
    } else if starts(p, "LS ") {
        Some(PowerChange::Ls(seconds))
    } else if starts(p, "MIN_WAKE ") {
        Some(PowerChange::MinWake(seconds))
    } else if starts(p, "ADC ") {
        Some(PowerChange::AdcMultiplier(ratio.unwrap_or(0.0) as f32))
    } else {
        None
    };
    match change {
        Some(_) if !valid => {
            let value = crate::args::capped(value, 20);
            write!(out, "OM PMGT: Invalid value '{value}'. Not set.")?;
        }
        Some(change) => {
            context.set_power_config(change);
            write!(out, "OM: Power Config Updated.")?;
        }
        None => write!(out, "OM PMGT: Unknown sub-command.")?,
    }
    Ok(())
}

fn inalm(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    if p.is_empty() {
        let mut on = false;
        context.with_vault(&mut |vault| on = vault.u8(fields::INA_LEGACY_MATH) != 0);
        write!(out, "OM INA Legacy Math: {}", if on { "ON" } else { "OFF" })?;
        return Ok(());
    }
    let Some(on) = crate::args::on_off(out, p) else {
        return Ok(());
    };
    context.with_vault(&mut |vault| vault.set_u8(fields::INA_LEGACY_MATH, u8::from(on)));
    write!(
        out,
        "OM: INA Legacy Math set to {}.",
        if on { "ON" } else { "OFF" }
    )?;
    Ok(())
}

/// A coordinate × 1e7 as degrees with seven decimals, sign kept for
/// values between -1 and 0 (C++ loses it there).
fn degrees(value: i32, out: &mut dyn core::fmt::Write) {
    let sign = if value < 0 { "-" } else { "" };
    let magnitude = value.unsigned_abs();
    let _ = write!(
        out,
        "{sign}{}.{:07}",
        magnitude / 10_000_000,
        magnitude % 10_000_000
    );
}

fn sensors(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.is_empty() {
        return Err(CommandError::Usage);
    }
    Reading::Sensors.answer(context, out)
}

fn show_sensors(context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    let devices = context.i2c_devices();
    let power = context.power_reading();
    let environment = context.environment();
    let gps = context.gps_status();
    out.start_report("Sensors");
    let report = out.report();
    let _ = writeln!(report, "  I2C ({} detected):", devices.len());
    for device in &devices {
        let _ = writeln!(
            report,
            "  - {:<22} @0x{:02X} (WIRE)",
            device.name, device.address
        );
    }
    match power {
        Some(power) => {
            let _ = write!(report, "  Power (live): ");
            for (index, (volts, milliamps)) in power.channels.iter().enumerate() {
                if let Some(volts) = volts {
                    let _ = write!(
                        report,
                        "V{}:{volts:.2}V ",
                        index + 1,
                        volts = crate::fixed::Fixed(volts)
                    );
                }
                if let Some(milliamps) = milliamps {
                    let _ = write!(
                        report,
                        "I{}:{milliamps:.0}mA ",
                        index + 1,
                        milliamps = crate::fixed::Fixed(milliamps)
                    );
                }
            }
            let _ = writeln!(report);
        }
        None => {
            let _ = writeln!(report, "  Power (live): (none)");
        }
    }
    match environment {
        Some(reading) => {
            let _ = write!(
                report,
                "  Env (live):   T:{:.1}C H:{:.0}% P:{:.0}hPa",
                crate::fixed::Fixed(reading.temperature.unwrap_or(0.0)),
                crate::fixed::Fixed(reading.humidity.unwrap_or(0.0)),
                crate::fixed::Fixed(reading.pressure.unwrap_or(0.0))
            );
            if let Some(lux) = reading.lux {
                let _ = write!(report, " Lux:{lux:.0}", lux = crate::fixed::Fixed(lux));
            }
            if let Some(uv) = reading.uv_lux {
                let _ = write!(report, " UV:{uv:.0}", uv = crate::fixed::Fixed(uv));
            }
            let _ = writeln!(report);
        }
        None => {
            let _ = writeln!(report, "  Env (live):   (none)");
        }
    }
    match gps {
        // Switched off (button, app or `SETCONFIG GPS OFF`): no stale
        // lock or satellites from before.
        Some(gps) if gps.off => {
            let _ = writeln!(report, "  GPS:          off");
        }
        Some(gps) => {
            let _ = write!(
                report,
                "  GPS:          lock={} sats={} PDOP={:.2}",
                if gps.lock { "yes" } else { "no" },
                gps.satellites,
                crate::fixed::Fixed(gps.pdop)
            );
            if gps.lock {
                let _ = write!(report, " lat=");
                degrees(gps.latitude_i, report);
                let _ = write!(report, " lon=");
                degrees(gps.longitude_i, report);
                let _ = write!(report, " alt={}", gps.altitude);
            }
            let _ = writeln!(report);
        }
        None => {
            let _ = writeln!(report, "  GPS:          (none)");
        }
    }
    write!(out, "OM: Paging sensors...")?;
    Ok(())
}

#[cfg(not(any(test, feature = "traffic-management")))]
fn tm(
    _invocation: &Invocation<'_>,
    _context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    write!(out, "OM TM: Module NOT compiled in.")?;
    Ok(())
}

#[cfg(any(test, feature = "traffic-management"))]
fn tm(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(module) = context.traffic_management() else {
        write!(out, "OM TM: Module NOT compiled in.")?;
        return Ok(());
    };
    let args = invocation.args.trim();
    let (name, value) = args.split_once(' ').unwrap_or((args, ""));
    let is = |word: &str| name.eq_ignore_ascii_case(word);
    if name.is_empty() {
        // C++ also shows CH and RP, counters nothing raises any more; the
        // undecodable packets are ours.
        write!(
            out,
            "OM TM Stats:\nDP:{} RL:{} UK:{}",
            module.positions, module.rate_limited, module.unknown
        )?;
        return Ok(());
    }
    if value.is_empty() && is("RESET") {
        context.reset_traffic_management();
        write!(out, "OM TM: Stats reset.")?;
        return Ok(());
    }
    if value.is_empty() && is("CONFIG") {
        write!(
            out,
            "OM TM Config:\nIN:{} RLW:{} RLM:{}\nUK:{}",
            module.position_interval, module.rate_window, module.rate_max, module.unknown_max
        )?;
        return Ok(());
    }
    let setting = if is("DEDUP_INT") {
        TrafficSetting::PositionInterval
    } else if is("RATELIMIT_WIN") {
        TrafficSetting::RateWindow
    } else if is("RATELIMIT_MAX") {
        TrafficSetting::RateMax
    } else if is("UNKNOWN_TH") {
        TrafficSetting::UnknownMax
    } else if is("CACHE_HOPS") {
        write!(
            out,
            "OM TM: CACHE_HOPS is not supported on this build. Not set."
        )?;
        return Ok(());
    } else {
        write!(out, "OM TM: Unknown sub-command.")?;
        return Ok(());
    };
    match value.trim().parse::<u32>() {
        Ok(value) if value <= i32::MAX as u32 => {
            context.set_traffic_management(setting, value);
            write!(out, "OM: TM Config Updated.")?;
        }
        _ => write!(out, "OM TM: Invalid value '{:.20}'. Not set.", value.trim())?,
    }
    Ok(())
}

fn acc(
    invocation: &Invocation<'_>,
    _context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !invocation.args.is_empty() {
        return Err(CommandError::Usage);
    }
    // No accelerometer driver yet: the C++ text of a build without one.
    write!(out, "OM Motion: Feature excluded.")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> (StdString, StdString) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        (response.reply().into(), response.report_text().into())
    }

    #[test]
    fn readings_and_settings() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local ENV").0,
            "OM ENV: No sensor data available"
        );
        assert_eq!(
            run(&mut context, "/nexus-local POWER").0,
            "OM POWER:\nNo Sensor Data\nChU:3.5% TxU:0.8%"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PMGT").0,
            "OM PMGT:\nPS:0 SD:0 BT:0\nSDS:0 LS:0 MW:0"
        );
        assert_eq!(
            run(&mut context, "/nexus-local PMGT LS 300").0,
            "OM: Power Config Updated."
        );
        assert_eq!(
            run(&mut context, "/nexus-local PMGT NOPE 1").0,
            "OM PMGT: Unknown sub-command."
        );
        assert_eq!(
            run(&mut context, "/nexus-local INALM").0,
            "OM INA Legacy Math: OFF"
        );
        assert_eq!(
            run(&mut context, "/nexus-local INALM 1").0,
            "OM: INA Legacy Math set to ON."
        );
        assert_eq!(
            run(&mut context, "/nexus-local TM CONFIG").0,
            "OM TM: Module NOT compiled in."
        );
        assert_eq!(
            run(&mut context, "/nexus-local ACC").0,
            "OM Motion: Feature excluded."
        );
        let (reply, report) = run(&mut context, "/nexus-local SENSORS");
        assert_eq!(reply, "OM: Paging sensors...");
        assert_eq!(
            report,
            "OM Sensors:\n  I2C (0 detected):\n  Power (live): (none)\n  Env (live):   (none)\n  GPS:          (none)\n"
        );

        // A GPS without a fix, then switched off: no numbers from before.
        context.gps = Some(crate::context::GpsStatus {
            satellites: 4,
            pdop: 1.5,
            ..Default::default()
        });
        let (_, report) = run(&mut context, "/nexus-local SENSORS");
        assert!(report.ends_with("  GPS:          lock=no sats=4 PDOP=1.50\n"));
        context.gps = Some(crate::context::GpsStatus {
            off: true,
            ..Default::default()
        });
        let (_, report) = run(&mut context, "/nexus-local SENSORS");
        assert!(report.ends_with("  GPS:          off\n"));
    }

    #[test]
    fn coordinates_keep_their_sign() {
        let mut text = StdString::new();
        degrees(-5_000_000, &mut text);
        assert_eq!(text, "-0.5000000");
        text.clear();
        degrees(405_000_001, &mut text);
        assert_eq!(text, "40.5000001");
    }
}
