// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! A pin that reports to the mesh, for a motion sensor or a door switch
//! (C++ `DetectionSensorModule`).
//!
//! "NAME detected" goes out when the pin triggers, at most once every
//! `minimum_broadcast_secs`; "NAME state: 0|1" goes out every
//! `state_broadcast_secs` (0: never). Nothing is sent while the primary
//! channel is the default one: the public mesh is no place for a doorbell.

use core::fmt::Write as _;

use embassy_time::{Duration, Timer};
use oximesh_nexus::context::GpioMode;
use oximesh_proto::meshtastic::{
    Data, ModuleConfig_::DetectionSensorConfig, ModuleConfig_::DetectionSensorConfig_::TriggerType,
    PortNum,
};

use crate::state::{self, RadioCommand, RADIO_COMMANDS};

const POLL: Duration = Duration::from_millis(100);
/// After a message, and while the module is off.
const PAUSE: Duration = Duration::from_secs(1);
/// The mesh needs a moment after boot (C++ `setStartDelay`).
const START_DELAY: Duration = Duration::from_secs(30);

/// What the pin says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Detected,
    State(bool),
}

/// C++ `handlers`: a level trigger reports while the pin is active, a
/// single edge when it becomes active, and either edge both changes.
fn on_level(trigger: TriggerType, before: bool, active: bool) -> Option<Report> {
    match trigger {
        TriggerType::FallingEdge | TriggerType::RisingEdge => {
            (active && !before).then_some(Report::Detected)
        }
        TriggerType::EitherEdgeActiveLow | TriggerType::EitherEdgeActiveHigh => {
            match (before, active) {
                (false, true) => Some(Report::Detected),
                (true, false) => Some(Report::State(false)),
                _ => None,
            }
        }
        // The two levels; an unknown value counts as the first, as C++.
        _ => active.then_some(Report::Detected),
    }
}

/// Whether the pin's level means "detected".
fn is_active(trigger: TriggerType, high: bool) -> bool {
    let active_high = matches!(
        trigger,
        TriggerType::LogicHigh | TriggerType::RisingEdge | TriggerType::EitherEdgeActiveHigh
    );
    high == active_high
}

fn message(config: &DetectionSensorConfig, report: Report) -> Data {
    let mut text = heapless::String::<40>::new();
    let _ = match report {
        Report::Detected => write!(text, "{} detected", config.name),
        Report::State(active) => write!(text, "{} state: {}", config.name, u8::from(active)),
    };
    if report == Report::Detected && config.send_bell {
        let _ = text.push('\u{7}');
    }
    let mut data = Data::default();
    data.set_portnum(PortNum::DetectionSensorApp);
    let _ = data.payload.extend_from_slice(text.as_bytes());
    data
}

/// Watches the configured pin.
#[embassy_executor::task]
pub async fn task() {
    Timer::after(START_DELAY).await;
    let mut pin_ready = None;
    let mut before = false;
    let mut sent_ms = 0;
    loop {
        let Some((config, default_secs)) = state::detection_sensor_config() else {
            pin_ready = None;
            Timer::after(PAUSE).await;
            continue;
        };
        let Some(driver) = state::gpio_driver() else {
            return;
        };
        let pin = config.monitor_pin;
        let mode = if config.use_pullup {
            GpioMode::PullUp
        } else {
            GpioMode::Input
        };
        if pin_ready != Some((pin, config.use_pullup)) {
            if let Err(error) = driver.mode(pin, mode) {
                state::log(format_args!("detection: pin {pin} refused ({error:?})"));
            }
            pin_ready = Some((pin, config.use_pullup));
        }
        let Ok(high) = driver.level(pin) else {
            Timer::after(PAUSE).await;
            continue;
        };
        let active = is_active(config.detection_trigger_type, high);
        let quiet_ms = state::now_ms().wrapping_sub(sent_ms);
        let mut report = None;
        // As C++: a change inside the quiet time shows once it is over.
        if quiet_ms >= or_default(config.minimum_broadcast_secs, default_secs) {
            report = on_level(config.detection_trigger_type, before, active);
            before = active;
        }
        if report.is_none()
            && config.state_broadcast_secs > 0
            && quiet_ms >= config.state_broadcast_secs.saturating_mul(1000)
        {
            report = Some(Report::State(active));
        }
        let Some(report) = report else {
            Timer::after(POLL).await;
            continue;
        };
        sent_ms = state::now_ms();
        if !state::primary_is_default_channel() {
            let data = message(&config, report);
            let _ = RADIO_COMMANDS.try_send(RadioCommand::SendBroadcast(data));
        }
        Timer::after(PAUSE).await;
    }
}

/// C++ `getConfiguredOrDefaultMs`.
fn or_default(secs: u32, default_secs: u32) -> u32 {
    let secs = if secs == 0 { default_secs } else { secs };
    secs.saturating_mul(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_trigger_reports_what_cpp_reports() {
        use Report::{Detected, State};
        // (before, active): (0,0) (0,1) (1,0) (1,1)
        let all = |trigger| {
            [(false, false), (false, true), (true, false), (true, true)]
                .map(|(before, active)| on_level(trigger, before, active))
        };
        for level in [
            TriggerType::LogicLow,
            TriggerType::LogicHigh,
            TriggerType(77),
        ] {
            assert_eq!(all(level), [None, Some(Detected), None, Some(Detected)]);
        }
        for edge in [TriggerType::FallingEdge, TriggerType::RisingEdge] {
            assert_eq!(all(edge), [None, Some(Detected), None, None]);
        }
        for either in [
            TriggerType::EitherEdgeActiveLow,
            TriggerType::EitherEdgeActiveHigh,
        ] {
            assert_eq!(
                all(either),
                [None, Some(Detected), Some(State(false)), None]
            );
        }
        assert!(is_active(TriggerType::LogicLow, false));
        assert!(is_active(TriggerType::RisingEdge, true));
        assert!(!is_active(TriggerType::EitherEdgeActiveLow, true));
    }

    #[test]
    fn the_texts_are_those_of_cpp() {
        let mut config = DetectionSensorConfig::default();
        config.set_name(heapless::String::try_from("Puerta").unwrap());
        let text = |config: &DetectionSensorConfig, report| message(config, report).payload;
        assert_eq!(
            text(&config, Report::Detected).as_slice(),
            b"Puerta detected"
        );
        assert_eq!(
            text(&config, Report::State(true)).as_slice(),
            b"Puerta state: 1"
        );
        config.set_send_bell(true);
        assert_eq!(
            text(&config, Report::Detected).as_slice(),
            b"Puerta detected\x07"
        );
    }
}
