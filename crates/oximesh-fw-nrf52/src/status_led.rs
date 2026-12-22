// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Drives the board LEDs (`oximesh_node::status_led`): the status LED, or
//! where the board has one (the X1), an RGB LED on PWM.

use embassy_futures::select::{select, Either};
use embassy_nrf::gpio::{Input, Level, Output};
use embassy_nrf::pwm::{DutyCycle, SimplePwm};
use embassy_time::{Duration, Instant, Timer};
use oximesh_node::status_led::{
    is_transmitting, power_state, rgb_frame, Activity, Power, Rgb, StatusLed, ACTIVITY,
    CHARGING_MV, LOW_BATTERY_MV, RGB_FRAME_MS, RX_FLASH_MS,
};

use crate::state;

/// The optional power-detect inputs.
pub struct PowerInputs {
    /// External power present (high), e.g. the T1000-E's P0.05.
    pub power_detect: Option<Input<'static>>,
    /// Charging (low), e.g. the T1000-E's P1.03.
    pub charge_detect: Option<Input<'static>>,
}

impl PowerInputs {
    /// The power state and the battery voltage.
    fn read(&self) -> (Power, Option<u32>) {
        let telemetry = state::device_telemetry();
        let charging_pin = self.charge_detect.as_ref().map(|pin| pin.is_low());
        // External power: the power pin or charging; with neither pin, a
        // battery above the charging voltage.
        let has_usb = match (&self.power_detect, charging_pin) {
            (Some(pin), charging) => pin.is_high() || charging.unwrap_or(false),
            (None, Some(charging)) => charging,
            (None, None) => telemetry.voltage_mv.is_some_and(|mv| mv > CHARGING_MV),
        };
        let charging = charging_pin.unwrap_or(has_usb);
        (
            power_state(has_usb, charging, telemetry.battery_level),
            telemetry.voltage_mv,
        )
    }
}

/// One LED and its polarity.
pub struct Led {
    /// The pin.
    pub pin: Output<'static>,
    /// The LED lights on a low level.
    pub active_low: bool,
}

impl Led {
    fn set(&mut self, on: bool) {
        self.pin.set_level(Level::from(on != self.active_low));
    }
}

/// The status LED: the heartbeat on battery, the charge on external power.
#[embassy_executor::task]
pub async fn run(mut led: Led, power: PowerInputs) {
    let mut pattern = StatusLed::new();
    loop {
        let step = pattern.step(power.read().0);
        led.set(step.on);
        Timer::after(Duration::from_millis(u64::from(step.next_ms))).await;
    }
}

/// An RGB LED on one PWM unit: channels 0, 1, 2 are red, green, blue, each
/// lit while high. The PWM runs only while a colour shows.
pub struct RgbLed {
    pwm: SimplePwm<'static>,
    lit: bool,
}

impl RgbLed {
    /// `pwm` with 255 as its top (the colour levels map one to one).
    pub fn new(pwm: SimplePwm<'static>) -> Self {
        pwm.disable();
        Self { pwm, lit: false }
    }

    fn show(&mut self, colour: Rgb) {
        if colour == Rgb::OFF {
            if self.lit {
                // Disabled, the pins rest at their idle level (low, dark),
                // and the PWM no longer keeps the 16 MHz clock running.
                self.pwm.disable();
                self.lit = false;
            }
            return;
        }
        // Enable first: setting the duties starts the PWM sequence, and a
        // disabled PWM ignores that start (the LED stayed dark).
        if !self.lit {
            self.pwm.enable();
            self.lit = true;
        }
        // Inverted polarity: high while the counter is below the value.
        let duty = |v: u8| DutyCycle::inverted(u16::from(v));
        self.pwm.set_all_duties([
            duty(colour.r),
            duty(colour.g),
            duty(colour.b),
            DutyCycle::inverted(0),
        ]);
    }
}

/// The RGB LED: the power pattern in colour, a fault flash, blue while
/// transmitting and a flash per received frame (`rgb_frame` and
/// `Rgb::for_rx` hold the rules).
#[embassy_executor::task]
pub async fn rgb(mut led: RgbLed, power: PowerInputs) {
    let start = Instant::now();
    // The received frame's flash: its colour and when it ends.
    let mut flash: Option<(Rgb, Instant)> = None;
    loop {
        let now = Instant::now();
        let (state, battery_mv) = power.read();
        let low = state == Power::Battery && battery_mv.is_some_and(|mv| mv < LOW_BATTERY_MV);
        let t = (now.duration_since(start).as_millis() % u64::from(RGB_FRAME_MS)) as u32;
        let (base, base_left, is_fault) = rgb_frame(t, state, low, oximesh_node::faults::any());
        if flash.is_some_and(|(_, until)| until <= now) {
            flash = None;
        }
        let shown = if is_fault {
            base
        } else if is_transmitting() {
            Rgb::BLUE
        } else if let Some((colour, _)) = flash {
            colour
        } else {
            base
        };
        led.show(shown);
        let mut wait = Duration::from_millis(u64::from(base_left));
        if let Some((_, until)) = flash {
            wait = wait.min(until.saturating_duration_since(now));
        }
        if let Either::Second(Activity::Rx(kind)) =
            select(Timer::after(wait), ACTIVITY.wait()).await
        {
            // A later event replaces the flash: a frame first shows as new,
            // then as a dupe or an echo once the receive path knows.
            flash = Some((
                Rgb::for_rx(kind),
                Instant::now() + Duration::from_millis(u64::from(RX_FLASH_MS)),
            ));
        }
    }
}
