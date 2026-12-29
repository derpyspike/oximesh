// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Super deep sleep (OxiMesh only): `SDS`, `BATSLEEP` and `WINTER`.
//!
//! C++ Nexus sleeps only on a flat battery or a shutdown (`doDeepSleep`);
//! these make it something the user starts, switches on, or schedules.

use core::fmt::Write as _;

use crate::context::{NexusContext, SleepView};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `sds_secs` meaning "until the button".
const FOREVER: u32 = u32::MAX;

/// The longest timed sleep: the node keeps the deadline in milliseconds in a
/// `u32`, so this is 4,294,967 s, about 49.7 days (review NX-08).
const MAX_SECS: u32 = (u32::MAX - 1) / 1000;

command!(
    SDS,
    ["SDS"],
    System,
    "SDS [seconds]",
    "Super deep sleep now (radio off; timer or button wakes it)",
    sds,
    Targeted
);
command!(
    BATSLEEP,
    ["BATSLEEP"],
    System,
    "BATSLEEP [ON|OFF]",
    "Super deep sleep on a flat battery",
    batsleep
);
command!(
    WINTER,
    ["WINTER"],
    System,
    "WINTER [hh:mm-hh:mm|OFF]",
    "Super deep sleep through a daily window",
    winter
);

/// `1h 30m`, `45m`, `20s`; or "until the button".
fn write_duration(out: &mut Response, secs: u32) -> core::fmt::Result {
    if secs == FOREVER {
        return write!(out, "until the button");
    }
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (h, m) {
        (0, 0) => write!(out, "{s}s"),
        (0, _) => write!(out, "{m}m"),
        _ => write!(out, "{h}h {m}m"),
    }
}

fn not_here(name: &str, view: &SleepView, out: &mut Response) -> Result<bool, CommandError> {
    if view.supported {
        return Ok(false);
    }
    write!(out, "OM {name}: not on this board")?;
    Ok(true)
}

fn sds(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let view = context.sleep_view();
    if not_here("SDS", &view, out)? {
        return Ok(());
    }
    let arg = invocation.args.trim();
    let secs = if arg.is_empty() {
        view.sds_secs
    } else {
        match arg.parse::<u32>() {
            Ok(secs @ 1..=MAX_SECS) => secs,
            _ => {
                write!(out, "OM SDS: give the seconds (1 to {MAX_SECS})")?;
                return Err(CommandError::InvalidArgument);
            }
        }
    };
    if secs == FOREVER && !view.button_wake {
        write!(
            out,
            "OM SDS: no wake button on this board; give the seconds"
        )?;
        return Ok(());
    }
    context.enter_deep_sleep(secs);
    write!(out, "OM SDS: radio off, sleeping ")?;
    write_duration(out, secs)?;
    if secs != FOREVER && view.button_wake {
        write!(out, " (or until the button)")?;
    }
    Ok(())
}

fn batsleep(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let view = context.sleep_view();
    if not_here("BATSLEEP", &view, out)? {
        return Ok(());
    }
    let arg = invocation.args.trim();
    let on = if arg.is_empty() {
        view.bat_sleep
    } else if arg.eq_ignore_ascii_case("ON") {
        context.set_bat_sleep(true);
        true
    } else if arg.eq_ignore_ascii_case("OFF") {
        context.set_bat_sleep(false);
        false
    } else {
        write!(out, "OM BATSLEEP: ON or OFF")?;
        return Err(CommandError::InvalidArgument);
    };
    write!(out, "OM BATSLEEP: {}", if on { "ON" } else { "OFF" })?;
    if on {
        write!(out, "\nOn battery below 3100 mV for 10 min: sleeps ")?;
        write_duration(out, view.sds_secs)?;
    }
    if !arg.is_empty() {
        write!(out, "\nRun /nexus SAVE to persist")?;
    }
    Ok(())
}

/// `hh:mm` as minutes after midnight.
fn clock(text: &str) -> Option<u16> {
    let (h, m) = text.trim().split_once(':')?;
    let (h, m) = (h.parse::<u16>().ok()?, m.parse::<u16>().ok()?);
    (h < 24 && m < 60 && !text.trim().ends_with(':')).then_some(h * 60 + m)
}

fn write_clock(out: &mut Response, minute: u16) -> core::fmt::Result {
    write!(out, "{:02}:{:02}", minute / 60, minute % 60)
}

fn winter(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let view = context.sleep_view();
    if not_here("WINTER", &view, out)? {
        return Ok(());
    }
    let arg = invocation.args.trim();
    let zone = if view.local_time { "local" } else { "UTC" };
    if arg.eq_ignore_ascii_case("OFF") {
        context.set_winter(None);
        write!(out, "OM WINTER: OFF\nRun /nexus SAVE to persist")?;
        return Ok(());
    }
    if !arg.is_empty() {
        let window = arg
            .split_once(['-', ' '])
            .and_then(|(start, end)| Some((clock(start)?, clock(end)?)))
            .filter(|(start, end)| start != end);
        let Some((start, end)) = window else {
            write!(out, "OM WINTER: give the window as hh:mm-hh:mm, or OFF")?;
            return Err(CommandError::InvalidArgument);
        };
        context.set_winter(Some((start, end)));
        write!(out, "OM WINTER: sleeps ")?;
        write_clock(out, start)?;
        write!(out, "-")?;
        write_clock(out, end)?;
        write!(out, " {zone}\nRun /nexus SAVE to persist")?;
        return Ok(());
    }
    let Some((start, end)) = view.winter else {
        write!(out, "OM WINTER: OFF")?;
        return Ok(());
    };
    write!(out, "OM WINTER: sleeps ")?;
    write_clock(out, start)?;
    write!(out, "-")?;
    write_clock(out, end)?;
    write!(out, " {zone}")?;
    let Some(now) = view.minute_now else {
        write!(out, "\nNo valid clock: stays awake")?;
        return Ok(());
    };
    write!(out, "\nNow ")?;
    write_clock(out, now)?;
    let inside = if start < end {
        (start..end).contains(&now)
    } else {
        now >= start || now < end
    };
    if inside {
        write!(out, ", inside the window")?;
    } else {
        let wait = (i32::from(start) - i32::from(now)).rem_euclid(1440) as u32;
        write!(out, ", sleeps in ")?;
        write_duration(out, wait * 60)?;
    }
    if !view.button_wake {
        write!(out, "\nNo wake button: only the window end wakes it")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use heapless::String;

    use super::{BATSLEEP, SDS, WINTER};
    use crate::context::{SleepView, TestContext};
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(
        spec: crate::command::CommandSpec,
        line: &str,
        context: &mut TestContext,
    ) -> String<512> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = spec.answer(&invocation, context, &mut response);
        let mut text = String::new();
        text.push_str(response.reply()).unwrap();
        text
    }

    fn v3() -> TestContext {
        TestContext {
            sleep: SleepView {
                supported: true,
                button_wake: true,
                sds_secs: u32::MAX,
                local_time: true,
                minute_now: Some(21 * 60 + 13),
                ..SleepView::default()
            },
            ..TestContext::default()
        }
    }

    #[test]
    fn sds_sleeps_for_the_default_or_the_given_time() {
        let mut context = v3();
        let text = run(SDS, "/nexus-local SDS", &mut context);
        assert_eq!(
            text.as_str(),
            "OM SDS: radio off, sleeping until the button"
        );
        assert_eq!(context.slept, Some(u32::MAX));
        let text = run(SDS, "/nexus-local SDS 5400", &mut context);
        assert_eq!(
            text.as_str(),
            "OM SDS: radio off, sleeping 1h 30m (or until the button)"
        );
        assert_eq!(context.slept, Some(5400));
        context.slept = None;
        assert!(run(SDS, "/nexus-local SDS soon", &mut context).contains("give the seconds"));
        assert!(run(SDS, "/nexus-local SDS 0", &mut context).contains("give the seconds"));
        assert!(run(SDS, "/nexus-local SDS 4294967294", &mut context).contains("1 to 4294967"));
        assert!(run(SDS, "/nexus-local SDS 4294968", &mut context).contains("give the seconds"));
        assert_eq!(context.slept, None);
    }

    #[test]
    fn sds_needs_a_board_that_sleeps_and_a_way_to_wake() {
        let mut context = TestContext::default();
        assert_eq!(
            run(SDS, "/nexus-local SDS 60", &mut context).as_str(),
            "OM SDS: not on this board"
        );
        let mut context = v3();
        context.sleep.button_wake = false;
        assert!(run(SDS, "/nexus-local SDS", &mut context).contains("no wake button"));
        assert_eq!(context.slept, None);
        assert!(run(SDS, "/nexus-local SDS 60", &mut context).ends_with("sleeping 1m"));
    }

    #[test]
    fn batsleep_shows_and_switches() {
        let mut context = v3();
        assert_eq!(
            run(BATSLEEP, "/nexus-local BATSLEEP", &mut context).as_str(),
            "OM BATSLEEP: OFF"
        );
        assert_eq!(
            run(BATSLEEP, "/nexus-local BATSLEEP on", &mut context).as_str(),
            "OM BATSLEEP: ON\nOn battery below 3100 mV for 10 min: sleeps until the button\nRun /nexus SAVE to persist"
        );
        assert!(context.sleep.bat_sleep);
        assert!(run(BATSLEEP, "/nexus-local BATSLEEP maybe", &mut context).contains("ON or OFF"));
        assert!(context.sleep.bat_sleep);
    }

    #[test]
    fn winter_sets_shows_and_turns_off() {
        let mut context = v3();
        assert_eq!(
            run(WINTER, "/nexus-local WINTER", &mut context).as_str(),
            "OM WINTER: OFF"
        );
        assert_eq!(
            run(WINTER, "/nexus-local WINTER 22:00-07:00", &mut context).as_str(),
            "OM WINTER: sleeps 22:00-07:00 local\nRun /nexus SAVE to persist"
        );
        assert_eq!(context.sleep.winter, Some((1320, 420)));
        assert_eq!(
            run(WINTER, "/nexus-local WINTER", &mut context).as_str(),
            "OM WINTER: sleeps 22:00-07:00 local\nNow 21:13, sleeps in 47m"
        );
        context.sleep.minute_now = Some(23 * 60);
        assert!(run(WINTER, "/nexus-local WINTER", &mut context).ends_with("inside the window"));
        context.sleep.minute_now = None;
        assert!(run(WINTER, "/nexus-local WINTER", &mut context).ends_with("stays awake"));
        run(WINTER, "/nexus-local WINTER 1:5 6:30", &mut context);
        assert_eq!(context.sleep.winter, Some((65, 390)));
        run(WINTER, "/nexus-local WINTER off", &mut context);
        assert_eq!(context.sleep.winter, None);
    }

    #[test]
    fn winter_refuses_bad_windows_and_says_utc_without_a_zone() {
        let mut context = v3();
        for line in [
            "/nexus-local WINTER 24:00-07:00",
            "/nexus-local WINTER 22:00-22:00",
            "/nexus-local WINTER 22-07",
            "/nexus-local WINTER 22:60-07:00",
            "/nexus-local WINTER 22:00",
        ] {
            let text = run(WINTER, line, &mut context);
            assert!(text.contains("hh:mm-hh:mm"), "{line}: {text}");
        }
        assert_eq!(context.sleep.winter, None);
        context.sleep.local_time = false;
        assert!(run(WINTER, "/nexus-local WINTER 22:00-07:00", &mut context).contains(" UTC"));
    }
}
