// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! When the CPU may light sleep: C++ `PowerFSM` states DARK, LS and NB
//! (`PowerFSM.cpp`, `lsIdle()`), on boards that can light sleep (ESP32).
//!
//! Only with `power.is_power_saving` on: no role sleeps without it (C++ also
//! sleeps every ROUTER). The platform asks [`Planner::next`] what to do,
//! sleeps or waits, and reports each sleep back with [`Planner::woke`].
//!
//! The cycle, with the `power` settings (0 = the C++ default):
//! - Dark: the screen is off and nothing keeps the node awake. It stays up
//!   `wait_bluetooth_secs` so a phone can connect, then sleeps.
//! - Sleep: light sleep in chunks. Radio DIO1 and the button wake it.
//! - Awake after mesh traffic (a frame received or sent): `min_wake_secs`,
//!   for relays, ACKs and replies. A radio interrupt that brings no frame
//!   (a preamble that went nowhere) sleeps again at once.
//! - After `ls_secs` of sleep: a Dark window again, so a phone gets its
//!   chance to connect.

use core::sync::atomic::Ordering;

use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;

use crate::state;

/// Longest single sleep. C++ sleeps 30 s chunks; ESP32 keeps its RTC
/// watchdog (60 s) counting while it sleeps.
pub const CHUNK_MS: u64 = 20_000;
/// Awake after a timer wake, for the tasks whose timers expired meanwhile.
const AFTER_TIMER_MS: u64 = 200;
/// Awake after a pin wake, for the task that waits on the pin to run and
/// for a frame to show up in the counters.
const AFTER_PIN_MS: u64 = 300;
/// Awake after the hardware refused a sleep (a wake pin already active).
const AFTER_REFUSED_MS: u64 = 1_000;
/// How often an ineligible node checks again.
const RECHECK_MS: u64 = 250;

/// The `power` settings, with the C++ defaults for 0 (`Default.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// `ls_secs`: sleep this long between Dark windows.
    pub ls_ms: u64,
    /// `min_wake_secs`: awake after mesh traffic.
    pub min_wake_ms: u64,
    /// `wait_bluetooth_secs`: the Dark window before sleeping.
    pub wait_bluetooth_ms: u64,
}

impl Settings {
    /// From the config's power settings and role.
    pub fn from_config(
        ls_secs: u32,
        min_wake_secs: u32,
        wait_bluetooth_secs: u32,
        role: Role,
    ) -> Self {
        let or =
            |value: u32, default: u32| u64::from(if value > 0 { value } else { default }) * 1000;
        let if_router = |router, normal| crate::role_defaults::if_router(role, router, normal);
        Self {
            ls_ms: or(ls_secs, if_router(24 * 60 * 60, 5 * 60)),
            min_wake_ms: or(min_wake_secs, 10),
            wait_bluetooth_ms: or(wait_bluetooth_secs, if_router(1, 60)),
        }
    }

    /// The node's current settings.
    pub fn current() -> Self {
        let config = state::config();
        let power = config.power().cloned().unwrap_or_default();
        let role = config.device().map_or(Role::Client, |device| device.role);
        Self::from_config(
            power.ls_secs,
            power.min_wake_secs,
            power.wait_bluetooth_secs,
            role,
        )
    }
}

/// Why the node stays awake, or `None` when it may sleep.
pub fn veto() -> Option<&'static str> {
    if !state::power_saving() {
        return Some("power saving off");
    }
    if state::WIFI_STARTED.load(Ordering::Relaxed) {
        return Some("Wi-Fi");
    }
    if !state::screen_dark() {
        return Some("screen on");
    }
    if state::BLE_CONNECTED.load(Ordering::Relaxed) {
        return Some("BLE phone");
    }
    if state::PHONE_ACTIVE.load(Ordering::Relaxed) {
        return Some("serial phone");
    }
    if state::hibernating() {
        return Some("hibernating");
    }
    if crate::radio_task::tx_queued() {
        return Some("TX queued");
    }
    if state::saves_pending() {
        return Some("flash write");
    }
    None
}

/// What the platform does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Light sleep for at most this long.
    Sleep(u64),
    /// Stay awake (let the other tasks run) this long, then ask again.
    Wait(u64),
}

/// What ended a sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// The chunk ran out.
    Timer,
    /// A pin a task waits on (radio DIO1, the button).
    Pin,
    /// The hardware refused the sleep: a wake source was already active.
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Something keeps the node awake.
    Ineligible,
    /// Screen dark, waiting for a phone until this time.
    Dark { until: u64 },
    /// Light sleeping; `slept` since the last Dark window.
    Sleeping { slept: u64 },
    /// Briefly awake between sleeps, until this time.
    Awake { until: u64, slept: u64 },
}

/// The light sleep state machine. Times are milliseconds since boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Planner {
    phase: Phase,
    /// Frames received plus sent at the last check.
    traffic: u32,
}

impl Default for Planner {
    fn default() -> Self {
        Self::new()
    }
}

impl Planner {
    /// A node that has not been eligible yet.
    pub const fn new() -> Self {
        Self {
            phase: Phase::Ineligible,
            traffic: 0,
        }
    }

    /// Decides the next step. `eligible` is `veto().is_none()`, `traffic`
    /// the count of frames received and sent so far.
    pub fn next(&mut self, now: u64, eligible: bool, traffic: u32, settings: &Settings) -> Step {
        let new_traffic = traffic != self.traffic;
        self.traffic = traffic;
        if !eligible {
            self.phase = Phase::Ineligible;
            return Step::Wait(RECHECK_MS);
        }
        let slept = match self.phase {
            Phase::Ineligible => {
                self.phase = Phase::Dark {
                    until: now + settings.wait_bluetooth_ms,
                };
                return Step::Wait(RECHECK_MS.min(settings.wait_bluetooth_ms));
            }
            Phase::Dark { until } if now < until => {
                return Step::Wait(RECHECK_MS.max(1).min(until - now));
            }
            Phase::Dark { .. } => 0,
            Phase::Sleeping { slept } => slept,
            Phase::Awake { slept, .. } if new_traffic => {
                // Mesh traffic: stay up for relays, ACKs and replies.
                self.phase = Phase::Awake {
                    until: now + settings.min_wake_ms,
                    slept,
                };
                return Step::Wait(RECHECK_MS);
            }
            Phase::Awake { until, .. } if now < until => {
                return Step::Wait(RECHECK_MS.min(until - now));
            }
            Phase::Awake { slept, .. } => slept,
        };
        if slept >= settings.ls_ms {
            // C++ "Reached ls_secs": a Dark window so a phone can connect.
            self.phase = Phase::Dark {
                until: now + settings.wait_bluetooth_ms,
            };
            return Step::Wait(RECHECK_MS.min(settings.wait_bluetooth_ms));
        }
        self.phase = Phase::Sleeping { slept };
        Step::Sleep(CHUNK_MS.min(settings.ls_ms - slept))
    }

    /// Records a sleep of `slept_ms` that `wake` ended, at `now`.
    pub fn woke(&mut self, now: u64, slept_ms: u64, wake: Wake) {
        let Phase::Sleeping { slept } = self.phase else {
            return;
        };
        let slept = slept + slept_ms;
        let awake = match wake {
            Wake::Timer => AFTER_TIMER_MS,
            Wake::Pin => AFTER_PIN_MS,
            Wake::Refused => AFTER_REFUSED_MS,
        };
        self.phase = Phase::Awake {
            until: now + awake,
            slept,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Settings = Settings {
        ls_ms: 60_000,
        min_wake_ms: 10_000,
        wait_bluetooth_ms: 5_000,
    };

    /// Runs `next` until it asks to sleep; returns that time and the sleep.
    fn until_sleep(planner: &mut Planner, mut now: u64, traffic: u32) -> (u64, u64) {
        for _ in 0..1000 {
            match planner.next(now, true, traffic, &S) {
                Step::Sleep(ms) => return (now, ms),
                Step::Wait(ms) => now += ms,
            }
        }
        panic!("never slept");
    }

    #[test]
    fn defaults_follow_cpp_and_the_role() {
        let client = Settings::from_config(0, 0, 0, Role::Client);
        assert_eq!(client.ls_ms, 300_000);
        assert_eq!(client.min_wake_ms, 10_000);
        assert_eq!(client.wait_bluetooth_ms, 60_000);
        let router = Settings::from_config(0, 0, 0, Role::Router);
        assert_eq!(router.ls_ms, 86_400_000);
        assert_eq!(router.wait_bluetooth_ms, 1_000);
        assert_eq!(Settings::from_config(30, 5, 2, Role::Router).ls_ms, 30_000);
    }

    #[test]
    fn sleeps_only_after_the_dark_window() {
        let mut planner = Planner::new();
        let (at, ms) = until_sleep(&mut planner, 0, 0);
        assert_eq!(at, S.wait_bluetooth_ms);
        assert_eq!(ms, CHUNK_MS);
    }

    #[test]
    fn ineligible_never_sleeps_and_restarts_the_window() {
        let mut planner = Planner::new();
        assert_eq!(planner.next(0, false, 0, &S), Step::Wait(RECHECK_MS));
        let (at, _) = until_sleep(&mut planner, 1_000, 0);
        assert_eq!(at, 1_000 + S.wait_bluetooth_ms);
        // The screen comes on mid-sleep cycle: the next sleep waits a full
        // Dark window again.
        planner.woke(at + 3_000, 3_000, Wake::Pin);
        assert_eq!(
            planner.next(at + 3_100, false, 0, &S),
            Step::Wait(RECHECK_MS)
        );
        let (again, _) = until_sleep(&mut planner, at + 4_000, 0);
        assert_eq!(again, at + 4_000 + S.wait_bluetooth_ms);
    }

    #[test]
    fn a_pin_wake_without_traffic_sleeps_again_quickly() {
        let mut planner = Planner::new();
        let (at, _) = until_sleep(&mut planner, 0, 0);
        planner.woke(at + 2_000, 2_000, Wake::Pin);
        let (next, _) = until_sleep(&mut planner, at + 2_000, 0);
        assert!(next - (at + 2_000) <= AFTER_PIN_MS);
    }

    #[test]
    fn traffic_keeps_it_awake_min_wake() {
        let mut planner = Planner::new();
        let (at, _) = until_sleep(&mut planner, 0, 0);
        planner.woke(at + 2_000, 2_000, Wake::Pin);
        // A frame arrived: counters moved.
        let (next, _) = until_sleep(&mut planner, at + 2_000, 1);
        assert!(next - (at + 2_000) >= S.min_wake_ms);
        assert!(next - (at + 2_000) <= S.min_wake_ms + RECHECK_MS);
    }

    #[test]
    fn after_ls_secs_a_dark_window_comes_back() {
        let mut planner = Planner::new();
        let (mut now, mut ms) = until_sleep(&mut planner, 0, 0);
        let mut total = 0;
        while total + ms < S.ls_ms {
            total += ms;
            now += ms;
            planner.woke(now, ms, Wake::Timer);
            (now, ms) = until_sleep(&mut planner, now, 0);
        }
        // The last chunk is cut to end at ls_secs.
        assert_eq!(total + ms, S.ls_ms);
        now += ms;
        planner.woke(now, ms, Wake::Timer);
        let (after, _) = until_sleep(&mut planner, now, 0);
        assert!(after - now >= S.wait_bluetooth_ms);
    }

    #[test]
    fn a_refused_sleep_backs_off() {
        let mut planner = Planner::new();
        let (at, _) = until_sleep(&mut planner, 0, 0);
        planner.woke(at, 0, Wake::Refused);
        let (next, _) = until_sleep(&mut planner, at, 0);
        assert!(next - at >= AFTER_REFUSED_MS);
    }
}
