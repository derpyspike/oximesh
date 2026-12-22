// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The user button on boards without a screen (C++ `InputBroker::Init`,
//! `userConfigNoScreen`, driven by OneButton through `ButtonThread`).
//!
//! [`Button`] turns sampled pin levels into OneButton's gestures (clicks
//! counted 250 ms apart, a long press from 500 ms); [`headless_action`] maps
//! them as C++ does without a screen:
//!
//! - double press: send our position, or our NodeInfo without one
//!   (`INPUT_BROKER_SEND_PING`);
//! - triple press: GPS on/off (`INPUT_BROKER_GPS_TOGGLE`);
//! - four presses: mute the external notification;
//! - held 3.9 s or more, released after the 30 s boot hold-off: shut down
//!   (`INPUT_BROKER_SHUTDOWN`).
//!
//! A single press is C++ `INPUT_BROKER_USER_PRESS`, which does nothing
//! without a screen beyond the buzzer's beep. Any press first silences a
//! nagging external notification instead of acting.

/// OneButton click window (C++ `BUTTON_CLICK_MS`).
pub const CLICK_MS: u32 = 250;
/// OneButton long-press threshold (`userConfigNoScreen.longPressTime`).
pub const LONG_PRESS_MS: u32 = 500;
/// Hold needed for the shutdown (`ButtonConfig::longLongPressTime`).
pub const LONG_LONG_PRESS_MS: u32 = 3_900;
/// No shutdown from a press before this uptime (`c_holdOffTime`), so a
/// floating pin at boot cannot power the node off.
pub const BOOT_HOLD_OFF_MS: u32 = 30_000;

/// What the button did, as OneButton reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// `n` short presses, each within [`CLICK_MS`] of the last release.
    Clicks(u8),
    /// Held past [`LONG_PRESS_MS`].
    LongStart,
    /// Released after a long press that began at `pressed_at_ms`.
    LongRelease {
        /// When the press began (C++ `buttonPressStartTime`).
        pressed_at_ms: u32,
        /// How long it was held.
        held_ms: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Down,
    Counting,
    Long,
}

/// OneButton's state machine, fed with the pin level and the time.
#[derive(Clone, Copy, Debug)]
pub struct Button {
    phase: Phase,
    since_ms: u32,
    pressed_at_ms: u32,
    clicks: u8,
}

impl Default for Button {
    fn default() -> Self {
        Self::new()
    }
}

impl Button {
    /// A released button.
    pub const fn new() -> Self {
        Self {
            phase: Phase::Idle,
            since_ms: 0,
            pressed_at_ms: 0,
            clicks: 0,
        }
    }

    /// True when nothing is in progress (the caller may sleep on the pin).
    pub fn idle(&self) -> bool {
        self.phase == Phase::Idle
    }

    /// Feeds one sample; returns a gesture when one completes.
    pub fn update(&mut self, pressed: bool, now_ms: u32) -> Option<Gesture> {
        let waited = now_ms.wrapping_sub(self.since_ms);
        match self.phase {
            Phase::Idle => {
                if pressed {
                    self.phase = Phase::Down;
                    self.since_ms = now_ms;
                    self.pressed_at_ms = now_ms;
                    self.clicks = 0;
                }
                None
            }
            Phase::Down => {
                if !pressed {
                    self.clicks = self.clicks.saturating_add(1);
                    self.phase = Phase::Counting;
                    self.since_ms = now_ms;
                    None
                } else if waited > LONG_PRESS_MS {
                    self.phase = Phase::Long;
                    Some(Gesture::LongStart)
                } else {
                    None
                }
            }
            Phase::Counting => {
                if pressed {
                    self.phase = Phase::Down;
                    self.since_ms = now_ms;
                    self.pressed_at_ms = now_ms;
                    None
                } else if waited >= CLICK_MS {
                    self.phase = Phase::Idle;
                    Some(Gesture::Clicks(self.clicks))
                } else {
                    None
                }
            }
            Phase::Long => {
                if pressed {
                    None
                } else {
                    self.phase = Phase::Idle;
                    Some(Gesture::LongRelease {
                        pressed_at_ms: self.pressed_at_ms,
                        held_ms: now_ms.wrapping_sub(self.pressed_at_ms),
                    })
                }
            }
        }
    }
}

/// What a gesture asks for on a screenless board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `INPUT_BROKER_USER_PRESS`: nothing to do without a screen.
    UserPress,
    /// Position, or NodeInfo without a position, to everyone.
    SendPing,
    /// GPS on/off.
    ToggleGps,
    /// External notification mute on/off.
    ToggleMute,
    /// Power off.
    Shutdown,
}

/// C++ `userConfigNoScreen`, with `ButtonThread`'s shutdown guard.
pub fn headless_action(gesture: Gesture, now_ms: u32) -> Option<Action> {
    match gesture {
        Gesture::Clicks(1) => Some(Action::UserPress),
        Gesture::Clicks(2) => Some(Action::SendPing),
        Gesture::Clicks(3) => Some(Action::ToggleGps),
        Gesture::Clicks(4) => Some(Action::ToggleMute),
        Gesture::Clicks(_) | Gesture::LongStart => None,
        Gesture::LongRelease {
            pressed_at_ms,
            held_ms,
        } => (now_ms > BOOT_HOLD_OFF_MS
            && pressed_at_ms > BOOT_HOLD_OFF_MS
            && held_ms >= LONG_LONG_PRESS_MS)
            .then_some(Action::Shutdown),
    }
}

/// Carries out a screenless button action (C++ `InputBroker` and
/// `SystemCommandsModule`).
pub fn perform(action: Action) {
    // InputBroker::handleInputEvent: a press first stops a nagging
    // notification, and does nothing else.
    if oximesh_module::notification_nagging() {
        oximesh_module::stop_notification();
        return;
    }
    match action {
        Action::UserPress => {}
        Action::SendPing => crate::state::send_ping(),
        Action::ToggleGps => crate::state::toggle_gps(),
        Action::ToggleMute => {
            if oximesh_module::notification_present() {
                oximesh_module::set_notification_muted(!oximesh_module::notification_muted());
            }
        }
        Action::Shutdown => {
            let _ = crate::state::request_shutdown(0);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// Feeds `(pressed, from_ms, to_ms)` spans in 10 ms samples.
    fn run(spans: &[(bool, u32, u32)]) -> Vec<(u32, Gesture)> {
        let mut button = Button::new();
        let mut out = Vec::new();
        for &(pressed, from, to) in spans {
            let mut now = from;
            while now < to {
                if let Some(gesture) = button.update(pressed, now) {
                    out.push((now, gesture));
                }
                now += 10;
            }
        }
        out
    }

    #[test]
    fn a_short_press_is_one_click_after_the_click_window() {
        let got = run(&[(false, 0, 100), (true, 100, 200), (false, 200, 1_000)]);
        assert_eq!(got, vec![(450, Gesture::Clicks(1))]);
    }

    #[test]
    fn presses_inside_the_window_count_together() {
        let got = run(&[
            (true, 0, 100),
            (false, 100, 300),
            (true, 300, 400),
            (false, 400, 600),
            (true, 600, 700),
            (false, 700, 1_500),
        ]);
        assert_eq!(got, vec![(950, Gesture::Clicks(3))]);
        assert_eq!(
            headless_action(Gesture::Clicks(3), 950),
            Some(Action::ToggleGps)
        );
    }

    #[test]
    fn a_gap_longer_than_the_window_splits_the_clicks() {
        let got = run(&[
            (true, 0, 100),
            (false, 100, 400),
            (true, 400, 500),
            (false, 500, 1_000),
        ]);
        assert_eq!(
            got,
            vec![(350, Gesture::Clicks(1)), (750, Gesture::Clicks(1))]
        );
    }

    #[test]
    fn a_hold_is_a_long_press_then_a_release() {
        let got = run(&[(true, 40_000, 44_000), (false, 44_000, 44_100)]);
        assert_eq!(
            got,
            vec![
                (40_510, Gesture::LongStart),
                (
                    44_000,
                    Gesture::LongRelease {
                        pressed_at_ms: 40_000,
                        held_ms: 4_000
                    }
                ),
            ]
        );
        assert_eq!(headless_action(got[1].1, 44_000), Some(Action::Shutdown));
    }

    #[test]
    fn shutdown_needs_the_full_hold_and_the_boot_hold_off() {
        let short = Gesture::LongRelease {
            pressed_at_ms: 40_000,
            held_ms: 3_800,
        };
        assert_eq!(headless_action(short, 43_800), None);
        let early = Gesture::LongRelease {
            pressed_at_ms: 29_000,
            held_ms: 5_000,
        };
        assert_eq!(headless_action(early, 34_000), None);
    }

    #[test]
    fn double_and_quad_presses_map_like_cpp() {
        assert_eq!(
            headless_action(Gesture::Clicks(2), 0),
            Some(Action::SendPing)
        );
        assert_eq!(
            headless_action(Gesture::Clicks(4), 0),
            Some(Action::ToggleMute)
        );
        assert_eq!(headless_action(Gesture::Clicks(5), 0), None);
        assert_eq!(headless_action(Gesture::LongStart, 0), None);
    }
}
