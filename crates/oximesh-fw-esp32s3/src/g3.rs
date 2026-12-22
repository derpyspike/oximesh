// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Station G3 PA (GPIO9, active high) and LNA (GPIO10, active low), as C++
//! `NexusModule` drives them: detected at boot after the vault loads, then
//! switched by `/nexus G3`.

use core::cell::RefCell;

use critical_section::Mutex;
use esp_hal::gpio::{Flex, InputConfig, Level, OutputConfig, Pull};
use oximesh_nexus::commands::g3::vault_on;
use oximesh_nexus::context::{G3Frontend, G3Part, G3Pin};

static PINS: Mutex<RefCell<Option<(Flex<'static>, Flex<'static>)>>> =
    Mutex::new(RefCell::new(None));

/// Takes the PA and LNA pins and runs the boot detection.
pub fn install(pa: Flex<'static>, lna: Flex<'static>) {
    critical_section::with(|cs| PINS.borrow(cs).replace(Some((pa, lna))));
    oximesh_node::state::install_g3(oximesh_node::state::G3Hooks { detect, set });
}

/// C++: `digitalWrite(LOW)` (clears a stale output latch), `pinMode(INPUT)`
/// with no pulls, 1 ms, read. High means a jumper holds the pin.
fn jumper(pin: &mut Flex<'static>) -> bool {
    pin.set_level(Level::Low);
    pin.set_output_enable(false);
    pin.apply_input_config(&InputConfig::default().with_pull(Pull::None));
    pin.set_input_enable(true);
    esp_hal::delay::Delay::new().delay_millis(1);
    pin.is_high()
}

fn drive(part: G3Part, pin: &mut Flex<'static>, on: bool) {
    match part {
        // ON: output high. OFF: input, Hi-Z.
        G3Part::Pa if on => {
            pin.set_level(Level::High);
            pin.apply_output_config(&OutputConfig::default());
            pin.set_output_enable(true);
        }
        G3Part::Pa => pin.set_output_enable(false),
        // Active low; OFF drives high (bypassed) so the net never floats.
        G3Part::Lna => {
            pin.set_level(if on { Level::Low } else { Level::High });
            pin.apply_output_config(&OutputConfig::default());
            pin.set_output_enable(true);
        }
    }
}

fn detect_one(part: G3Part, pin: &mut Flex<'static>, bits: u64) -> G3Pin {
    if jumper(pin) {
        return G3Pin::Disabled;
    }
    let on = vault_on(bits, part);
    drive(part, pin, on);
    if on {
        G3Pin::On
    } else {
        G3Pin::Off
    }
}

fn detect(bits: u64) -> G3Frontend {
    critical_section::with(|cs| match PINS.borrow(cs).borrow_mut().as_mut() {
        Some((pa, lna)) => G3Frontend {
            pa: detect_one(G3Part::Pa, pa, bits),
            lna: detect_one(G3Part::Lna, lna, bits),
        },
        None => G3Frontend {
            pa: G3Pin::Disabled,
            lna: G3Pin::Disabled,
        },
    })
}

fn set(part: G3Part, on: bool) {
    critical_section::with(|cs| {
        if let Some((pa, lna)) = PINS.borrow(cs).borrow_mut().as_mut() {
            match part {
                G3Part::Pa => drive(part, pa, on),
                G3Part::Lna => drive(part, lna, on),
            }
        }
    });
}
