// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Wio-LR2021 Dev Kit's PCA9535 I/O expander, at 0x21 on the OLED bus.
//!
//! The kit gates the OLED, camera and audio rails, the OLED and radio
//! resets and the user LED behind the expander, and every line comes up as
//! an input at power-on, so none of them is driven until the firmware
//! configures them ([`init`](self::init) does, before the I2C scan). The
//! radio driver toggles NRESET (P13, active low) through [`RadioReset`].
//! The battery monitor enables the divider with P10, also on the shared bus.
//!
//! Register map (the PCA9535 data sheet): 0x00/0x01 input, 0x02/0x03
//! output latch, 0x06/0x07 configuration, where a 0 bit drives the line.
//! Latches are loaded before the direction switch so no line glitches.

use embedded_hal::i2c::I2c;

#[cfg(feature = "firmware")]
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
#[cfg(any(test, oximesh_pin = "battery_ctrl_pca9535-p10"))]
const P1_BATTERY_ENABLE: u8 = 1 << 0;

/// An expander register.
fn read<B: I2c>(bus: &mut B, register: u8) -> Result<u8, B::Error> {
    let mut byte = [0u8; 1];
    bus.write_read(ADDRESS, &[register], &mut byte)?;
    Ok(byte[0])
}

fn write_latch<B: I2c>(bus: &mut B, output: u8, mask: u8, high: bool) -> Result<(), B::Error> {
    let mut latch = read(bus, output)?;
    if high {
        latch |= mask;
    } else {
        latch &= !mask;
    }
    bus.write(ADDRESS, &[output, latch])
}

/// Set the output level before enabling the output drivers.
fn drive<B: I2c>(
    bus: &mut B,
    output: u8,
    config: u8,
    mask: u8,
    high: bool,
) -> Result<(), B::Error> {
    write_latch(bus, output, mask, high)?;
    let mut direction = read(bus, config)?;
    direction &= !mask;
    bus.write(ADDRESS, &[config, direction])
}

fn assert_radio_reset<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    drive(bus, OUTPUT_P1, CONFIG_P1, P1_RADIO_RESET, false)
}

#[cfg(any(test, oximesh_pin = "battery_ctrl_pca9535-p10"))]
fn drive_battery_divider<B: I2c>(bus: &mut B, enabled: bool) -> Result<(), B::Error> {
    drive(bus, OUTPUT_P1, CONFIG_P1, P1_BATTERY_ENABLE, enabled)
}

/// Switches the battery divider without changing the radio reset or charge flags.
#[cfg(all(feature = "firmware", oximesh_pin = "battery_ctrl_pca9535-p10"))]
pub fn battery_divider(bus: &SharedI2c, enabled: bool) -> Result<(), esp_hal::i2c::master::Error> {
    critical_section::with(|cs| drive_battery_divider(&mut *bus.borrow(cs).borrow_mut(), enabled))
}

fn init_outputs<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    assert_radio_reset(bus)?;
    drive(
        bus,
        OUTPUT_P0,
        CONFIG_P0,
        P0_CAMERA | P0_AUDIO | P0_OLED_RESET,
        false,
    )?;
    drive(bus, OUTPUT_P0, CONFIG_P0, P0_OLED_RAIL | P0_LED, true)
}

/// Brings up the expander's lines before the I2C scan and the radio init:
/// the camera and audio rails off, the OLED rail on with its reset released
/// (so the panel answers the scan and the display driver finds it), the
/// user LED off, and the radio held in reset until the driver releases it
/// at its first init.
#[cfg(feature = "firmware")]
pub async fn init<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    init_outputs(bus)?;
    // The OLED rail starts in 100 ms (Seeed's Zephyr startup delay); the
    // panel's reset is released after it.
    embassy_time::Timer::after(embassy_time::Duration::from_millis(100)).await;
    write_latch(bus, OUTPUT_P0, P0_OLED_RESET, true)?;
    embassy_time::Timer::after(embassy_time::Duration::from_millis(10)).await;
    Ok(())
}

/// The radio's NRESET (expander P13, active low) as an `OutputPin`, so the
/// radio driver's `InterfaceVariant` can pulse it over the shared I2C bus.
#[cfg(feature = "firmware")]
pub struct RadioReset {
    bus: &'static SharedI2c,
}

#[cfg(feature = "firmware")]
impl RadioReset {
    /// The reset line, driven through the shared I2C bus.
    pub fn new(bus: &'static SharedI2c) -> Self {
        Self { bus }
    }
}

/// The reset line could not be written: the I2C bus to the expander failed.
#[cfg(feature = "firmware")]
#[derive(Debug)]
pub struct ResetError;

#[cfg(feature = "firmware")]
impl embedded_hal::digital::Error for ResetError {
    fn kind(&self) -> embedded_hal::digital::ErrorKind {
        embedded_hal::digital::ErrorKind::Other
    }
}

#[cfg(feature = "firmware")]
impl embedded_hal::digital::ErrorType for RadioReset {
    type Error = ResetError;
}

#[cfg(feature = "firmware")]
impl embedded_hal::digital::OutputPin for RadioReset {
    fn set_low(&mut self) -> Result<(), ResetError> {
        critical_section::with(|cs| {
            // Retry the direction write if expander setup failed at boot.
            assert_radio_reset(&mut *self.bus.borrow(cs).borrow_mut()).map_err(|_| ResetError)
        })
    }

    fn set_high(&mut self) -> Result<(), ResetError> {
        critical_section::with(|cs| {
            write_latch(
                &mut *self.bus.borrow(cs).borrow_mut(),
                OUTPUT_P1,
                P1_RADIO_RESET,
                true,
            )
            .map_err(|_| ResetError)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};

    struct Expander {
        registers: [u8; 8],
        fail_write: Option<u8>,
    }

    impl ErrorType for Expander {
        type Error = ErrorKind;
    }

    impl I2c for Expander {
        fn transaction(
            &mut self,
            address: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), Self::Error> {
            assert_eq!(address, ADDRESS);
            match operations {
                [Operation::Write([register]), Operation::Read(byte)] => {
                    byte[0] = self.registers[usize::from(*register)];
                }
                [Operation::Write([register, value])] => {
                    if self.fail_write == Some(*register) {
                        self.fail_write = None;
                        return Err(ErrorKind::Bus);
                    }
                    self.registers[usize::from(*register)] = *value;
                }
                _ => panic!("unexpected expander transaction"),
            }
            Ok(())
        }
    }

    #[test]
    fn battery_divider_preserves_other_port_one_lines() {
        let mut bus = Expander {
            registers: [0xff; 8],
            fail_write: None,
        };
        assert_radio_reset(&mut bus).unwrap();
        drive_battery_divider(&mut bus, true).unwrap();
        assert_eq!(bus.registers[usize::from(OUTPUT_P1)], !P1_RADIO_RESET);
        assert_eq!(
            bus.registers[usize::from(CONFIG_P1)],
            !(P1_RADIO_RESET | P1_BATTERY_ENABLE)
        );

        write_latch(&mut bus, OUTPUT_P1, P1_RADIO_RESET, true).unwrap();
        drive_battery_divider(&mut bus, false).unwrap();
        assert_eq!(bus.registers[usize::from(OUTPUT_P1)], !P1_BATTERY_ENABLE);
        assert_eq!(
            bus.registers[usize::from(CONFIG_P1)],
            !(P1_RADIO_RESET | P1_BATTERY_ENABLE)
        );
    }

    #[test]
    fn radio_reset_recovers_after_a_failed_direction_write() {
        let mut bus = Expander {
            registers: [0; 8],
            fail_write: Some(CONFIG_P1),
        };
        bus.registers[usize::from(OUTPUT_P1)] = 0xff;
        bus.registers[usize::from(CONFIG_P1)] = 0xff;

        assert_eq!(init_outputs(&mut bus), Err(ErrorKind::Bus));
        assert_eq!(bus.registers[usize::from(OUTPUT_P1)], !P1_RADIO_RESET);
        assert_eq!(bus.registers[usize::from(CONFIG_P1)], 0xff);

        assert_radio_reset(&mut bus).unwrap();
        assert_eq!(bus.registers[usize::from(CONFIG_P1)], !P1_RADIO_RESET);
        assert_eq!(bus.registers[usize::from(OUTPUT_P1)], !P1_RADIO_RESET);
        write_latch(&mut bus, OUTPUT_P1, P1_RADIO_RESET, true).unwrap();
        assert_eq!(bus.registers[usize::from(OUTPUT_P1)], 0xff);
    }
}
