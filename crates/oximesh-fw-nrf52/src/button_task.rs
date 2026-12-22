// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The user button on boards without a screen: samples the pin and hands
//! gestures to `oximesh_node::button` (C++ `ButtonThread` with
//! `userConfigNoScreen`).

use embassy_nrf::gpio::Input;
use embassy_time::{Duration, Timer};
use oximesh_node::button::{headless_action, perform, Button};

use crate::state;

/// Polls every 10 ms while a gesture is in progress and sleeps on the pin
/// edge otherwise. `active_high` is C++ `BUTTON_ACTIVE_LOW false`.
#[embassy_executor::task]
pub async fn run(mut pin: Input<'static>, active_high: bool) {
    let mut button = Button::new();
    loop {
        if button.idle() {
            if active_high {
                pin.wait_for_high().await;
            } else {
                pin.wait_for_low().await;
            }
        }
        let pressed = pin.is_high() == active_high;
        let now = state::now_ms();
        if let Some(action) = button
            .update(pressed, now)
            .and_then(|gesture| headless_action(gesture, now))
        {
            perform(action);
        }
        Timer::after(Duration::from_millis(10)).await;
    }
}
