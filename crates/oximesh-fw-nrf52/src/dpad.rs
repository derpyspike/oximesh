// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Wio L1 five-way D-pad.
//!
//! The five switches are active-low with internal pull-ups. The pure state
//! machine is kept separate from the GPIO task so debounce and repeat
//! behaviour can be tested on the host.

/// Raw up-switch bit.
pub const UP: u8 = 1 << 0;
/// Raw down-switch bit.
pub const DOWN: u8 = 1 << 1;
/// Raw left-switch bit.
pub const LEFT: u8 = 1 << 2;
/// Raw right-switch bit.
pub const RIGHT: u8 = 1 << 3;
/// Raw center-switch bit.
pub const CENTER: u8 = 1 << 4;

const ALL: u8 = UP | DOWN | LEFT | RIGHT | CENTER;
const DEBOUNCE_TICKS: u8 = 2;
const LONG_PRESS_MS: u32 = 800;
const REPEAT_DELAY_MS: u32 = 500;
const REPEAT_INTERVAL_MS: u32 = 150;

/// One debounced D-pad action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpadEvent {
    /// Up was pressed.
    Up,
    /// Down was pressed.
    Down,
    /// Left was pressed.
    Left,
    /// Right was pressed.
    Right,
    /// Center was released before the long-press deadline.
    Center,
    /// Center was held past the long-press deadline.
    CenterLong,
}

/// Debounce and repeat state for the five-way switch.
pub struct DpadState {
    stable: u8,
    candidate: u8,
    candidate_ticks: u8,
    direction: Option<u8>,
    direction_since: u32,
    next_repeat: u32,
    center_active: bool,
    center_since: u32,
    center_long: bool,
}

impl Default for DpadState {
    fn default() -> Self {
        Self::new()
    }
}

impl DpadState {
    /// Creates an idle state machine.
    pub const fn new() -> Self {
        Self {
            stable: 0,
            candidate: 0,
            candidate_ticks: DEBOUNCE_TICKS,
            direction: None,
            direction_since: 0,
            next_repeat: 0,
            center_active: false,
            center_since: 0,
            center_long: false,
        }
    }

    /// True when nothing is pressed, pending debounce, or waiting on a
    /// long-press/repeat deadline, so the task may sleep until a pin edge.
    pub fn is_idle(&self) -> bool {
        self.stable == 0 && self.candidate == 0 && self.direction.is_none() && !self.center_active
    }

    fn debounce(&mut self, raw: u8) {
        let raw = raw & ALL;
        if raw != self.candidate {
            self.candidate = raw;
            self.candidate_ticks = 1;
        } else if self.candidate_ticks < DEBOUNCE_TICKS {
            self.candidate_ticks += 1;
            if self.candidate_ticks >= DEBOUNCE_TICKS {
                self.stable = raw;
            }
        }
    }

    fn direction(raw: u8) -> Option<u8> {
        if raw & UP != 0 {
            Some(UP)
        } else if raw & DOWN != 0 {
            Some(DOWN)
        } else if raw & LEFT != 0 {
            Some(LEFT)
        } else if raw & RIGHT != 0 {
            Some(RIGHT)
        } else {
            None
        }
    }

    fn event_for(bit: u8) -> DpadEvent {
        match bit {
            UP => DpadEvent::Up,
            DOWN => DpadEvent::Down,
            LEFT => DpadEvent::Left,
            RIGHT => DpadEvent::Right,
            _ => unreachable!(),
        }
    }

    fn reached(now: u32, deadline: u32) -> bool {
        now.wrapping_sub(deadline) < 0x8000_0000
    }

    /// Feeds one raw sample and returns at most one action.
    pub fn tick(&mut self, now: u32, raw: u8) -> Option<DpadEvent> {
        self.debounce(raw);

        let mut event = None;
        let center = self.stable & CENTER != 0;

        if center != self.center_active {
            if center {
                self.center_active = true;
                self.center_since = now;
                self.center_long = false;
            } else {
                self.center_active = false;
                if !self.center_long {
                    event = Some(DpadEvent::Center);
                }
                self.center_long = false;
            }
        }

        if center
            && !self.center_long
            && Self::reached(now, self.center_since)
            && now.wrapping_sub(self.center_since) >= LONG_PRESS_MS
        {
            self.center_long = true;
            event.get_or_insert(DpadEvent::CenterLong);
        }

        let direction = Self::direction(self.stable);
        if direction != self.direction {
            self.direction = direction;
            if let Some(direction) = direction {
                event.get_or_insert(Self::event_for(direction));
                self.direction_since = now;
                self.next_repeat = now.wrapping_add(REPEAT_DELAY_MS);
            }
        } else if let Some(direction) = direction {
            if now.wrapping_sub(self.direction_since) >= REPEAT_DELAY_MS
                && Self::reached(now, self.next_repeat)
            {
                event.get_or_insert(Self::event_for(direction));
                self.next_repeat = now.wrapping_add(REPEAT_INTERVAL_MS);
            }
        }

        event
    }
}

/// Reads the Wio L1 D-pad and translates actions into UI navigation.
///
/// While idle the task sleeps on the five pin interrupts. Only while a switch
/// is held does it sample every 20 ms, for debounce, long press and repeat.
#[cfg(all(feature = "firmware", oximesh_pin = "dpad_up"))]
#[embassy_executor::task]
pub async fn run(
    mut up: embassy_nrf::gpio::Input<'static>,
    mut down: embassy_nrf::gpio::Input<'static>,
    mut left: embassy_nrf::gpio::Input<'static>,
    mut right: embassy_nrf::gpio::Input<'static>,
    mut center: embassy_nrf::gpio::Input<'static>,
) -> ! {
    use embassy_futures::select::select5;
    use embassy_time::{Duration, Timer};

    let mut state = DpadState::new();
    loop {
        let mut raw = 0;
        if up.is_low() {
            raw |= UP;
        }
        if down.is_low() {
            raw |= DOWN;
        }
        if left.is_low() {
            raw |= LEFT;
        }
        if right.is_low() {
            raw |= RIGHT;
        }
        if center.is_low() {
            raw |= CENTER;
        }

        let event = state.tick(crate::state::now_ms(), raw);
        if event.is_some() && crate::state::screen_dark() {
            // A press on a dark screen only wakes it.
            crate::state::request_screen_wake();
        } else if let Some(event) = event {
            match event {
                DpadEvent::Up => {
                    crate::state::select_previous_channel();
                    crate::state::request_chat_screen();
                }
                DpadEvent::Down => {
                    crate::state::select_next_channel();
                    crate::state::request_chat_screen();
                }
                DpadEvent::Left => crate::state::request_previous_screen(),
                DpadEvent::Right => crate::state::request_next_screen(),
                DpadEvent::Center => crate::state::request_next_screen(),
                DpadEvent::CenterLong => {
                    crate::state::select_next_channel();
                    crate::state::request_chat_screen();
                }
            }
        }

        if raw == 0 && state.is_idle() {
            // nRF SENSE + PORT event: no GPIOTE channel per pin is used.
            select5(
                up.wait_for_low(),
                down.wait_for_low(),
                left.wait_for_low(),
                right.wait_for_low(),
                center.wait_for_low(),
            )
            .await;
        }
        Timer::after(Duration::from_millis(20)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{DpadEvent, DpadState, CENTER, DOWN, LEFT, RIGHT, UP};

    fn tick_twice(state: &mut DpadState, now: &mut u32, raw: u8) -> Option<DpadEvent> {
        let first = state.tick(*now, raw);
        *now = now.wrapping_add(20);
        let second = state.tick(*now, raw);
        first.or(second)
    }

    #[test]
    fn debounces_direction_presses() {
        let mut state = DpadState::new();
        let mut now = 0;
        assert_eq!(state.tick(now, LEFT), None);
        now += 20;
        assert_eq!(state.tick(now, LEFT), Some(DpadEvent::Left));
        assert_eq!(tick_twice(&mut state, &mut now, 0), None);
    }

    #[test]
    fn center_short_press_is_released_as_center() {
        let mut state = DpadState::new();
        let mut now = 0;
        assert_eq!(tick_twice(&mut state, &mut now, CENTER), None);
        assert_eq!(tick_twice(&mut state, &mut now, 0), Some(DpadEvent::Center));
    }

    #[test]
    fn center_long_press_fires_once() {
        let mut state = DpadState::new();
        let mut now = 0;
        assert_eq!(tick_twice(&mut state, &mut now, CENTER), None);
        now += 900;
        assert_eq!(state.tick(now, CENTER), Some(DpadEvent::CenterLong));
        now += 20;
        assert_eq!(state.tick(now, CENTER), None);
        assert_eq!(tick_twice(&mut state, &mut now, 0), None);
    }

    #[test]
    fn held_direction_repeats_after_delay() {
        let mut state = DpadState::new();
        let mut now = 0;
        assert_eq!(
            tick_twice(&mut state, &mut now, LEFT),
            Some(DpadEvent::Left)
        );
        now += 500;
        assert_eq!(state.tick(now, LEFT), Some(DpadEvent::Left));
        now += 150;
        assert_eq!(state.tick(now, LEFT), Some(DpadEvent::Left));
    }

    #[test]
    fn idle_only_once_everything_is_released_and_settled() {
        let mut state = DpadState::new();
        let mut now = 0;
        assert!(state.is_idle());
        state.tick(now, LEFT);
        assert!(!state.is_idle(), "pending debounce must keep sampling");
        tick_twice(&mut state, &mut now, LEFT);
        assert!(!state.is_idle(), "held direction must keep sampling");
        tick_twice(&mut state, &mut now, 0);
        assert!(state.is_idle());
        tick_twice(&mut state, &mut now, CENTER);
        assert!(!state.is_idle(), "held center must keep sampling");
        tick_twice(&mut state, &mut now, 0);
        assert!(state.is_idle());
    }

    #[test]
    fn directions_have_a_stable_priority() {
        let mut state = DpadState::new();
        let mut now = 0;
        assert_eq!(
            tick_twice(&mut state, &mut now, UP | DOWN),
            Some(DpadEvent::Up)
        );
        assert_eq!(
            tick_twice(&mut state, &mut now, RIGHT | DOWN),
            Some(DpadEvent::Down)
        );
    }
}
