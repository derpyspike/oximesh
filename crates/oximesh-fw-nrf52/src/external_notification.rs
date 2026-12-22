// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! nRF52 notification output wrapper for the module bus.

use embassy_nrf::gpio::Output;
use oximesh_module::NotificationOutput;

/// Drives an nRF52 GPIO as a logical notification output.
pub struct LedOutput {
    output: Output<'static>,
    active_high: bool,
}

impl LedOutput {
    /// Creates an output with the board's active level.
    pub fn new(output: Output<'static>, active_high: bool) -> Self {
        Self {
            output,
            active_high,
        }
    }
}

impl NotificationOutput for LedOutput {
    fn set(&mut self, on: bool) {
        let high = if self.active_high { on } else { !on };
        if high {
            self.output.set_high();
        } else {
            self.output.set_low();
        }
    }
}
