// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Drives the status LED (`oximesh_node::status_led`, C++ `LED_POWER`): a
//! heartbeat on battery, the charge on external power. The ESP boards wire no
//! power-detect pin, so a battery above the charging voltage means external
//! power, as on the nRF boards without one. A board may have a second status
//! LED (`led_power_2`), which blinks in step with the first.

use embassy_time::{Duration, Timer};
use esp_hal::gpio::{Level, Output};
use oximesh_node::status_led::{power_state, StatusLed, CHARGING_MV};

use crate::state;

/// One LED and its polarity.
pub struct Led {
    /// The pin.
    pub pin: Output<'static>,
    /// The LED lights on a low level.
    pub active_low: bool,
}

impl Led {
    /// `pin`, dark from the start.
    pub fn new(pin: Output<'static>, active_low: bool) -> Self {
        let mut led = Self { pin, active_low };
        led.set(false);
        led
    }

    fn set(&mut self, on: bool) {
        self.pin.set_level(Level::from(on != self.active_low));
    }
}

/// The status LED, and the second one where the board has it.
#[embassy_executor::task]
pub async fn run(mut led: Led, mut second: Option<Led>) {
    let mut pattern = StatusLed::new();
    loop {
        let telemetry = state::device_telemetry();
        let has_usb = telemetry.voltage_mv.is_some_and(|mv| mv > CHARGING_MV);
        let step = pattern.step(power_state(has_usb, has_usb, telemetry.battery_level));
        led.set(step.on);
        if let Some(second) = second.as_mut() {
            second.set(step.on);
        }
        Timer::after(Duration::from_millis(u64::from(step.next_ms))).await;
    }
}
