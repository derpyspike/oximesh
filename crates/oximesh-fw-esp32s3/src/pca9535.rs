// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Wio-LR2021 Dev Kit's PCA9535 I/O expander, at 0x21 on the OLED bus.
//!
//! The kit gates the OLED, camera and audio rails, the OLED and radio
//! resets and the user LED behind the expander, and every line comes up as
//! an input at power-on, so none of them is driven until the firmware
//! configures them ([`init`](self::init) does, before the I2C scan). The
//! radio's NRESET (P13, active low) is the one line the radio driver needs
//! again after boot, at every re-init: [`RadioReset`] is the `OutputPin`
//! the driver's `InterfaceVariant` toggles, over the shared I2C bus
//! instead of through a GPIO.
//!
//! Register map (the PCA9535 data sheet): 0x00/0x01 input, 0x02/0x03
//! output latch, 0x06/0x07 configuration, where a 0 bit drives the line.
//! Latches are loaded before the direction switch so no line glitches.

use embedded_hal::i2c::I2c;

use crate::SharedI2c;

/// The expander's 7-bit I2C address.
const ADDRESS: u8 = 0x21;

const OUTPUT_P0: u8 = 0x02;
const OUTPUT_P1: u8 = 0x03;
const CONFIG_P0: u8 = 0x06;
const CONFIG_P1: u8 = 0x07;

// Port 0 lines: the camera (P01) and audio (P02) rails, off; the OLED rail
// (P03, active high); the OLED reset (P05, active low); the user LED (P06,
// active low).
const P0_CAMERA: u8 = 1 << 1;
const P0_AUDIO: u8 = 1 << 2;
const P0_OLED_RAIL: u8 = 1 << 3;
const P0_OLED_RESET: u8 = 1 << 5;
const P0_LED: u8 = 1 << 6;

// Port 1: the radio's NRESET (P13, active low).
const P1_RADIO_RESET: u8 = 1 << 3;

/// An expander register.
fn read<B: I2c>(bus: &mut B, register: u8) -> Result<u8, B::Error> {
    let mut byte = [0u8; 1];
    bus.write_read(ADDRESS, &[register], &mut byte)?;
    Ok(byte[0])
}

/// Loads a latch bit, leaving the others as they are, and switches the
/// line(s) to outputs. `on` drives the bit high, off low; the latch is
/// written first, then the direction, so the line never glitches through
/// the wrong level.
fn drive<B: I2c>(bus: &mut B, output: u8, config: u8, mask: u8, on: bool) -> Result<(), B::Error> {
    let mut latch = read(bus, output)?;
    if on {
        latch |= mask;
    } else {
        latch &= !mask;
    }
    bus.write(ADDRESS, &[output, latch])?;
    let mut direction = read(bus, config)?;
    direction &= !mask;
    bus.write(ADDRESS, &[config, direction])
}

/// Brings up the expander's lines before the I2C scan and the radio init:
/// the camera and audio rails off, the OLED rail on with its reset released
/// (so the panel answers the scan and the display driver finds it), the
/// user LED off, and the radio held in reset until the driver releases it
/// at its first init.
pub async fn init<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    drive(bus, OUTPUT_P0, CONFIG_P0, P0_CAMERA, false)?;
    drive(bus, OUTPUT_P0, CONFIG_P0, P0_AUDIO, false)?;
    drive(bus, OUTPUT_P0, CONFIG_P0, P0_OLED_RAIL, true)?;
    drive(bus, OUTPUT_P0, CONFIG_P0, P0_OLED_RESET, false)?;
    drive(bus, OUTPUT_P0, CONFIG_P0, P0_LED, true)?;
    drive(bus, OUTPUT_P1, CONFIG_P1, P1_RADIO_RESET, false)?;
    // The OLED rail starts in 100 ms (Seeed's Zephyr startup delay); the
    // panel's reset is released after it.
    embassy_time::Timer::after(embassy_time::Duration::from_millis(100)).await;
    drive(bus, OUTPUT_P0, CONFIG_P0, P0_OLED_RESET, true)?;
    embassy_time::Timer::after(embassy_time::Duration::from_millis(10)).await;
    Ok(())
}

/// The radio's NRESET (expander P13, active low) as an `OutputPin`, so the
/// radio driver's `InterfaceVariant` can reset the chip the way it toggles
/// a GPIO on every other board: each level change is one I2C
/// read-modify-write of the port's latch on the shared bus.
pub struct RadioReset {
    bus: &'static SharedI2c,
}

impl RadioReset {
    /// The reset line, driven through the shared I2C bus.
    pub fn new(bus: &'static SharedI2c) -> Self {
        Self { bus }
    }

    fn set(&mut self, on: bool) -> Result<(), ResetError> {
        critical_section::with(|cs| {
            let mut bus = self.bus.borrow(cs).borrow_mut();
            let mut latch = read(&mut *bus, OUTPUT_P1).map_err(|_| ResetError)?;
            if on {
                latch |= P1_RADIO_RESET;
            } else {
                latch &= !P1_RADIO_RESET;
            }
            bus.write(ADDRESS, &[OUTPUT_P1, latch])
                .map_err(|_| ResetError)
        })
    }
}

/// The reset line could not be written: the I2C bus to the expander failed.
#[derive(Debug)]
pub struct ResetError;

impl embedded_hal::digital::Error for ResetError {
    fn kind(&self) -> embedded_hal::digital::ErrorKind {
        embedded_hal::digital::ErrorKind::Other
    }
}

impl embedded_hal::digital::ErrorType for RadioReset {
    type Error = ResetError;
}

impl embedded_hal::digital::OutputPin for RadioReset {
    fn set_low(&mut self) -> Result<(), ResetError> {
        self.set(false)
    }

    fn set_high(&mut self) -> Result<(), ResetError> {
        self.set(true)
    }
}
