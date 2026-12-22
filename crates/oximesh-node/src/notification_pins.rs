// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! External notification outputs on the GPIO pins the module config names
//! (C++ `output`, `output_vibra`, `output_buzzer`), for boards without
//! their own: driven through the board's GPIO driver (Nexus `GPIO`), which
//! refuses the pins the board itself uses. Pins are read at boot, as C++
//! sets them up in its constructor.

use oximesh_module::{ExternalNotification, NotificationOutput};

/// One configured pin; `active_high` follows C++ `active` for the LED
/// output (vibration and buzzer pins are always active high).
struct PinOutput {
    pin: u8,
    active_high: bool,
}

impl NotificationOutput for PinOutput {
    fn set(&mut self, on: bool) {
        if let Some(driver) = crate::state::gpio_driver() {
            let _ = driver.write(self.pin, on == self.active_high);
        }
    }
}

static LED: static_cell::StaticCell<PinOutput> = static_cell::StaticCell::new();
static VIBRA: static_cell::StaticCell<PinOutput> = static_cell::StaticCell::new();
static BUZZER: static_cell::StaticCell<PinOutput> = static_cell::StaticCell::new();

fn output(
    cell: &'static static_cell::StaticCell<PinOutput>,
    pin: u32,
    active_high: bool,
) -> Option<&'static mut dyn NotificationOutput> {
    let pin = u8::try_from(pin).ok().filter(|&pin| pin != 0)?;
    // `try_init`: built once at boot; a second call gets nothing.
    let output: &'static mut PinOutput = cell.try_init(PinOutput { pin, active_high })?;
    Some(output)
}

/// The notification module on the configured pins; `None` when no pin is
/// set (C++ then drives nothing).
pub fn module() -> Option<ExternalNotification> {
    let config = crate::state::module_config()
        .external_notification()
        .copied()
        .unwrap_or_default();
    let led = output(&LED, config.output, config.active);
    let vibra = output(&VIBRA, config.output_vibra.into(), true);
    // With `use_pwm` the buzzer plays the ringtone on the board's own
    // buzzer, not on a plain pin.
    let buzzer = if config.use_pwm {
        None
    } else {
        output(&BUZZER, config.output_buzzer.into(), true)
    };
    if led.is_none() && vibra.is_none() && buzzer.is_none() {
        return None;
    }
    Some(ExternalNotification::with_buzzer(
        led, vibra, buzzer, &config,
    ))
}
