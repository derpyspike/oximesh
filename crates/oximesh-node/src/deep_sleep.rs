// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Super deep sleep (C++ SDS, `doDeepSleep`): what sends the node there and
//! for how long. The platform does the sleep itself (radio off, chip
//! asleep, wake on the timer or the button, a normal boot after it).
//!
//! Three ways in:
//! - Nexus `SDS [seconds]`.
//! - `BATSLEEP ON`: a flat battery (C++ `updateLowVoltageCounter`: on
//!   battery, below 3100 mV for more than 10 readings in a row).
//! - `WINTER hh:mm-hh:mm`: sleeps through a daily window, local time when
//!   `device.tzdef` is set, otherwise UTC. Needs a valid clock; the button
//!   keeps it awake for the rest of that window.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;
use oximesh_store::oxi_vault::fields;
use oximesh_time::tz::Tz;

use crate::state;

/// `sds_secs` meaning "until the button" (C++ `UINT32_MAX`, the default
/// for every role but the routers).
pub const FOREVER_SECS: u32 = u32::MAX;
/// C++ `OCV[NUM_OCV_POINTS - 1]` for one Li-ion cell: the empty voltage.
pub const LOW_BATTERY_MV: u32 = 3_100;
/// C++ `LOW_VOLTAGE_READINGS_BEFORE_SHUTDOWN`.
pub const LOW_BATTERY_READINGS: u8 = 10;
/// Below this a reading means no battery (C++ `noBatVolt`).
const NO_BATTERY_MV: u32 = 2_500;
/// Winter mode waits this long after boot and after the clock becomes
/// valid, so a node that wakes inside the window can still be reached.
pub const WINTER_GRACE_MS: u64 = 120_000;
/// A window this close to its end is not worth a sleep.
const WINTER_MIN_SLEEP_SECS: u32 = 60;

/// The radio task puts the radio to sleep while this is set.
static RADIO_OFF: AtomicBool = AtomicBool::new(false);
/// The radio task confirmed the radio is asleep.
static RADIO_ASLEEP: AtomicBool = AtomicBool::new(false);
/// The last deep sleep ended by the button (set by the platform at boot).
static WOKE_BY_BUTTON: AtomicBool = AtomicBool::new(false);
/// The board's button can wake a deep sleep (set by the platform).
static BUTTON_WAKE: AtomicBool = AtomicBool::new(false);
/// Readings below [`LOW_BATTERY_MV`] in a row.
static LOW_READINGS: AtomicU8 = AtomicU8::new(0);

/// Asks the radio task to put the radio to sleep (before a deep sleep).
pub fn request_radio_off() {
    RADIO_OFF.store(true, Ordering::Relaxed);
    state::request_screen_wake();
    let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::CheckPower);
}

/// True once a deep sleep is being prepared: radio and screen go off.
pub fn powering_down() -> bool {
    RADIO_OFF.load(Ordering::Relaxed)
}

/// For the radio task: the radio went to sleep.
pub fn set_radio_asleep() {
    RADIO_ASLEEP.store(true, Ordering::Relaxed);
}

/// The radio is asleep, ready for the deep sleep.
pub fn radio_asleep() -> bool {
    RADIO_ASLEEP.load(Ordering::Relaxed)
}

/// Set by the platform when its button can wake a deep sleep.
pub fn set_button_wake(can: bool) {
    BUTTON_WAKE.store(can, Ordering::Relaxed);
}

/// The button can wake a deep sleep.
pub fn button_wake() -> bool {
    BUTTON_WAKE.load(Ordering::Relaxed)
}

/// Set by the platform at boot when the button ended a deep sleep.
pub fn set_woke_by_button(woke: bool) {
    WOKE_BY_BUTTON.store(woke, Ordering::Relaxed);
}

/// The configured `sds_secs`, or the C++ default (routers a day, others
/// until the button).
pub fn sds_secs() -> u32 {
    let config = state::config();
    let configured = config.power().map_or(0, |power| power.sds_secs);
    if configured > 0 {
        return configured;
    }
    let role = config.device().map_or(Role::Client, |device| device.role);
    crate::role_defaults::if_router(role, 24 * 60 * 60, FOREVER_SECS)
}

/// Asks for a super deep sleep of `secs` ([`FOREVER_SECS`]: until the
/// button).
pub fn request(secs: u32) {
    let ms = if secs == FOREVER_SECS {
        u32::MAX
    } else {
        secs.saturating_mul(1000).min(u32::MAX - 1)
    };
    state::request_deep_sleep(ms);
}

/// `BATSLEEP`.
pub fn bat_sleep() -> bool {
    state::with_oxi_vault(|vault| vault.u8(fields::BAT_SLEEP) != 0)
}

/// Sets `BATSLEEP` (RAM; SAVE keeps it).
pub fn set_bat_sleep(on: bool) {
    state::with_oxi_vault(|vault| vault.set_u8(fields::BAT_SLEEP, u8::from(on)));
    LOW_READINGS.store(0, Ordering::Relaxed);
}

/// One battery reading (the platform's battery task, once a minute).
/// Returns true when the node should go to super deep sleep now (C++
/// `updateLowVoltageCounter`; a reading at or above the empty voltage, or
/// no battery, starts the count over).
pub fn battery_reading(mv: u32) -> bool {
    if !bat_sleep() || !(NO_BATTERY_MV..LOW_BATTERY_MV).contains(&mv) {
        LOW_READINGS.store(0, Ordering::Relaxed);
        return false;
    }
    let count = LOW_READINGS.load(Ordering::Relaxed).saturating_add(1);
    LOW_READINGS.store(count, Ordering::Relaxed);
    count > LOW_BATTERY_READINGS
}

/// A daily window in minutes after local midnight; it may cross midnight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// Sleep starts at this minute.
    pub start: u16,
    /// And ends at this one (exclusive).
    pub end: u16,
}

impl Window {
    /// A window; `None` unless both ends are in a day and differ.
    pub fn new(start: u16, end: u16) -> Option<Self> {
        (start < 1440 && end < 1440 && start != end).then_some(Self { start, end })
    }

    /// The saved `WINTER` window, when winter mode is on.
    pub fn saved() -> Option<Self> {
        state::with_oxi_vault(|vault| {
            (vault.u8(fields::WINTER_ON) != 0).then(|| {
                Self::new(
                    vault.u16(fields::WINTER_START),
                    vault.u16(fields::WINTER_END),
                )
            })
        })
        .flatten()
    }

    /// Saves the window (`None`: winter mode off). RAM; SAVE keeps it.
    pub fn save(window: Option<Self>) {
        state::with_oxi_vault(|vault| {
            vault.set_u8(fields::WINTER_ON, u8::from(window.is_some()));
            if let Some(window) = window {
                vault.set_u16(fields::WINTER_START, window.start);
                vault.set_u16(fields::WINTER_END, window.end);
            }
        });
    }

    /// Whether `minute` (after local midnight) is inside.
    pub fn contains(&self, minute: u16) -> bool {
        if self.start < self.end {
            (self.start..self.end).contains(&minute)
        } else {
            minute >= self.start || minute < self.end
        }
    }

    /// Seconds from `utc` to the end of the window, if `utc` is inside it.
    /// A daylight saving change during the night moves the end with the
    /// local clock.
    pub fn remaining_secs(&self, tz: &Tz, utc: i64) -> Option<u32> {
        let local = tz.local(utc).rem_euclid(86_400);
        let minute = (local / 60) as u16;
        if !self.contains(minute) {
            return None;
        }
        let minutes = (i64::from(self.end) - i64::from(minute)).rem_euclid(1440);
        let mut secs = minutes * 60 - local % 60;
        // The local clock jumps between now and the end: follow it.
        secs -= i64::from(tz.offset_at(utc + secs) - tz.offset_at(utc));
        u32::try_from(secs.max(0)).ok()
    }
}

/// The node's zone: `device.tzdef` when it parses, otherwise UTC. The
/// second value says whether that is local time.
pub fn zone() -> (Tz, bool) {
    let config = state::config();
    match config
        .device()
        .and_then(|device| Tz::parse(device.tzdef.as_str()))
    {
        Some(tz) => (tz, true),
        None => (Tz::UTC, false),
    }
}

/// Minutes after (local or UTC) midnight now, if the clock is valid.
pub fn minute_now(tz: &Tz) -> Option<u16> {
    let utc = i64::from(state::epoch_now()?);
    Some((tz.local(utc).rem_euclid(86_400) / 60) as u16)
}

/// Decides when winter mode sleeps. Times are milliseconds since boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Winter {
    /// When the clock became valid this boot.
    clock_since: Option<u64>,
    /// Awake until this UTC second (the button woke the node in the window).
    skip_until: Option<i64>,
    /// A button wake not yet turned into `skip_until`.
    button_pending: bool,
}

impl Winter {
    /// After a boot; `woke_by_button` from the platform.
    pub const fn new(woke_by_button: bool) -> Self {
        Self {
            clock_since: None,
            skip_until: None,
            button_pending: woke_by_button,
        }
    }

    /// For the node: [`Self::check`] with the live state.
    pub fn check_now(&mut self, uptime_ms: u64, busy: bool) -> Option<u32> {
        let (tz, _) = zone();
        self.check(
            uptime_ms,
            state::epoch_now().map(i64::from),
            Window::saved(),
            &tz,
            busy,
        )
    }

    /// Seconds to sleep now, or `None` to stay awake. `busy`: frames to
    /// send, a flash write or a phone keeps the node up for now.
    pub fn check(
        &mut self,
        uptime_ms: u64,
        utc: Option<i64>,
        window: Option<Window>,
        tz: &Tz,
        busy: bool,
    ) -> Option<u32> {
        let window = window?;
        let Some(utc) = utc else {
            self.clock_since = None;
            return None;
        };
        let clock_since = *self.clock_since.get_or_insert(uptime_ms);
        let Some(remaining) = window.remaining_secs(tz, utc) else {
            self.button_pending = false;
            self.skip_until = None;
            return None;
        };
        if core::mem::take(&mut self.button_pending) {
            self.skip_until = Some(utc + i64::from(remaining));
        }
        if self.skip_until.is_some_and(|until| utc < until) {
            return None;
        }
        let settled = uptime_ms >= WINTER_GRACE_MS && uptime_ms - clock_since >= WINTER_GRACE_MS;
        (settled && !busy && remaining >= WINTER_MIN_SLEEP_SECS).then_some(remaining)
    }

    /// For `WOKE_BY_BUTTON` read at boot.
    pub fn after_boot() -> Self {
        Self::new(WOKE_BY_BUTTON.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60;
    const HOUR: i64 = 3600;
    /// 2026-12-05 00:00 UTC.
    const DAY: i64 = 1_796_428_800;

    fn night() -> Window {
        Window::new(22 * 60, 7 * 60).unwrap()
    }

    #[test]
    fn windows_cross_midnight_or_not() {
        let w = night();
        assert!(
            w.contains(22 * 60)
                && w.contains(23 * 60 + 59)
                && w.contains(0)
                && w.contains(6 * 60 + 59)
        );
        assert!(!w.contains(7 * 60) && !w.contains(12 * 60) && !w.contains(21 * 60 + 59));
        let day = Window::new(9 * 60, 17 * 60).unwrap();
        assert!(day.contains(9 * 60) && !day.contains(17 * 60) && !day.contains(8 * 60));
        assert_eq!(Window::new(60, 60), None);
        assert_eq!(Window::new(1440, 60), None);
    }

    #[test]
    fn remaining_runs_to_the_end_in_utc_without_a_zone() {
        let w = night();
        assert_eq!(
            w.remaining_secs(&Tz::UTC, DAY + 22 * HOUR),
            Some((9 * HOUR) as u32)
        );
        assert_eq!(
            w.remaining_secs(&Tz::UTC, DAY + 23 * HOUR + 30 * MIN + 15),
            Some((7 * HOUR + 29 * MIN + 45) as u32)
        );
        assert_eq!(w.remaining_secs(&Tz::UTC, DAY + 12 * HOUR), None);
    }

    #[test]
    fn local_time_and_a_dst_change_during_the_night() {
        let berlin = Tz::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // 5 Dec 2026, 22:00 CET = 21:00 UTC: nine hours to 07:00 CET.
        assert_eq!(
            night().remaining_secs(&berlin, DAY + 21 * HOUR),
            Some((9 * HOUR) as u32)
        );
        assert_eq!(
            night().remaining_secs(&berlin, DAY + 22 * HOUR),
            Some((8 * HOUR) as u32)
        );
        // 28 March 2026, 22:00 CET; clocks go forward at 02:00, so 07:00
        // CEST comes after eight real hours.
        let march = 1_774_656_000 + 21 * HOUR; // 2026-03-28 21:00 UTC
        assert_eq!(
            night().remaining_secs(&berlin, march),
            Some((8 * HOUR) as u32)
        );
    }

    #[test]
    fn sleeps_only_with_a_clock_after_the_grace_and_when_idle() {
        let mut winter = Winter::new(false);
        let inside = Some(DAY + 23 * HOUR);
        let w = Some(night());
        assert_eq!(winter.check(300_000, None, w, &Tz::UTC, false), None);
        // The clock just became valid: grace first.
        assert_eq!(winter.check(300_000, inside, w, &Tz::UTC, false), None);
        assert_eq!(
            winter.check(300_000 + WINTER_GRACE_MS, inside, w, &Tz::UTC, true),
            None
        );
        assert_eq!(
            winter.check(300_000 + WINTER_GRACE_MS, inside, w, &Tz::UTC, false),
            Some((8 * HOUR) as u32)
        );
        // Off: never.
        assert_eq!(winter.check(900_000, inside, None, &Tz::UTC, false), None);
        // Outside the window: never.
        assert_eq!(
            winter.check(900_000, Some(DAY + 12 * HOUR), w, &Tz::UTC, false),
            None
        );
    }

    #[test]
    fn the_button_keeps_it_awake_for_the_rest_of_the_window() {
        let w = Some(night());
        let mut winter = Winter::new(true);
        let t = DAY + 23 * HOUR;
        winter.check(0, Some(t), w, &Tz::UTC, false);
        assert_eq!(
            winter.check(600_000, Some(t + HOUR), w, &Tz::UTC, false),
            None
        );
        assert_eq!(
            winter.check(600_000, Some(t + 7 * HOUR + 59 * MIN), w, &Tz::UTC, false),
            None
        );
        // The next night it sleeps again.
        winter.check(
            700_000,
            Some(DAY + 12 * HOUR + 24 * HOUR),
            w,
            &Tz::UTC,
            false,
        );
        assert!(winter
            .check(
                800_000,
                Some(DAY + 23 * HOUR + 24 * HOUR),
                w,
                &Tz::UTC,
                false
            )
            .is_some());
    }

    #[test]
    fn a_flat_battery_counts_more_than_ten_readings_only_when_on() {
        set_bat_sleep(false);
        for _ in 0..20 {
            assert!(!battery_reading(3_000));
        }
        set_bat_sleep(true);
        for _ in 0..LOW_BATTERY_READINGS {
            assert!(!battery_reading(3_000));
        }
        // A good reading (or none: no battery) starts over.
        assert!(!battery_reading(3_700));
        for _ in 0..LOW_BATTERY_READINGS {
            assert!(!battery_reading(3_050));
        }
        assert!(!battery_reading(1_000));
        for _ in 0..LOW_BATTERY_READINGS {
            assert!(!battery_reading(3_099));
        }
        assert!(battery_reading(3_099));
        set_bat_sleep(false);
    }

    #[test]
    fn a_button_wake_outside_the_window_changes_nothing() {
        let w = Some(night());
        let mut winter = Winter::new(true);
        winter.check(0, Some(DAY + 12 * HOUR), w, &Tz::UTC, false);
        assert!(winter
            .check(600_000, Some(DAY + 23 * HOUR), w, &Tz::UTC, false)
            .is_some());
    }
}
