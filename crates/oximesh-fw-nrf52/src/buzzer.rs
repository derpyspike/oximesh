// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The piezo buzzer: plays RTTTL melodies from the module slot
//! (`oximesh_module::rtttl`) with PWM, as C++ `rtttl::begin` on the PWM
//! path. A new melody replaces the one playing after its current note.

use embassy_nrf::pwm::{DutyCycle, SimplePwm};
use embassy_time::Timer;
use oximesh_module::rtttl::{self, Melody};

/// Pin low the whole period: silent (normal polarity at 0 is always high).
const SILENT: DutyCycle = DutyCycle::inverted(0);

fn tone(pwm: &mut SimplePwm<'static>, freq_hz: u16) {
    if freq_hz == 0 {
        pwm.set_duty(0, SILENT);
        return;
    }
    pwm.set_period(u32::from(freq_hz));
    let half = pwm.max_duty() / 2;
    pwm.set_duty(0, DutyCycle::inverted(half));
}

/// Plays melodies as they are asked for.
#[embassy_executor::task]
pub async fn run(mut pwm: SimplePwm<'static>) {
    pwm.set_duty(0, SILENT);
    rtttl::set_buzzer_present();
    let mut next = None;
    loop {
        let Some(text) = next.take().or_else(rtttl::take) else {
            Timer::after_millis(50).await;
            continue;
        };
        for note in Melody::new(&text) {
            tone(&mut pwm, note.freq_hz);
            Timer::after_millis(u64::from(note.ms)).await;
            if let Some(newer) = rtttl::take() {
                next = Some(newer);
                break;
            }
        }
        pwm.set_duty(0, SILENT);
        if next.is_none() {
            rtttl::finished();
        }
    }
}
