// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Bosch BME280 (temperature, pressure, humidity) and BMP280 (without
//! humidity), as C++ Nexus reads them (`BME280Sensor`, `BMP280Sensor`):
//! one forced measurement at a time, 1x oversampling, no filter. The
//! compensation is the datasheets' floating-point one.
//!
//! Blocking `embedded-hal` I2C; the caller waits [`MEASURE_MS`] between
//! [`Bmx280::start`] and [`Bmx280::read`]. Nothing is kept from the chip, so
//! one that lost power in between reads right again.

use embedded_hal::i2c::I2c;

/// The addresses the sensor answers on (SDO low, high).
pub const ADDRESSES: [u8; 2] = [0x76, 0x77];
/// Longer than a measurement of all three takes (9.3 ms).
pub const MEASURE_MS: u64 = 20;

const REG_CALIB: u8 = 0x88;
const REG_CALIB_H1: u8 = 0xA1;
const REG_ID: u8 = 0xD0;
const REG_CALIB_H2: u8 = 0xE1;
const REG_CTRL_HUM: u8 = 0xF2;
const REG_CTRL_MEAS: u8 = 0xF4;
const REG_CONFIG: u8 = 0xF5;
const REG_DATA: u8 = 0xF7;

const ID_BMP280: u8 = 0x58;
const ID_BME280: u8 = 0x60;
/// 1x temperature, 1x pressure, forced mode.
const MEASURE_ONCE: u8 = 0x25;
/// What a measurement that did not run reads as.
const NO_DATA: u32 = 0x80000;

/// A sensor found on the bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bmx280 {
    address: u8,
    humidity: bool,
}

/// One measurement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    /// °C.
    pub temperature: f32,
    /// hPa.
    pub pressure: f32,
    /// Percent; a BME280 only.
    pub humidity: Option<f32>,
}

impl Bmx280 {
    /// Looks for a sensor, by its chip ID.
    pub fn find<B: I2c>(bus: &mut B) -> Option<Self> {
        ADDRESSES.into_iter().find_map(|address| {
            let [id] = read(bus, address, REG_ID).ok()?;
            matches!(id, ID_BMP280 | ID_BME280).then_some(Self {
                address,
                humidity: id == ID_BME280,
            })
        })
    }

    /// Starts one measurement.
    pub fn start<B: I2c>(&self, bus: &mut B) -> Result<(), B::Error> {
        // Register and value in turn; CTRL_HUM counts from CTRL_MEAS on.
        bus.write(
            self.address,
            &[REG_CONFIG, 0, REG_CTRL_HUM, 1, REG_CTRL_MEAS, MEASURE_ONCE],
        )
    }

    /// Reads the measurement; `Ok(None)` when there is none.
    pub fn read<B: I2c>(&self, bus: &mut B) -> Result<Option<Reading>, B::Error> {
        let calib: [u8; 24] = read(bus, self.address, REG_CALIB)?;
        let data: [u8; 8] = read(bus, self.address, REG_DATA)?;
        let raw = |i: usize| {
            (u32::from(data[i]) << 12)
                | (u32::from(data[i + 1]) << 4)
                | (u32::from(data[i + 2]) >> 4)
        };
        let (raw_pressure, raw_temperature) = (raw(0), raw(3));
        if raw_temperature == NO_DATA || raw_pressure == NO_DATA {
            return Ok(None);
        }
        let t_fine = t_fine(&calib, raw_temperature);
        let Some(pascal) = pressure(&calib, raw_pressure, t_fine) else {
            return Ok(None);
        };
        let humidity = if self.humidity {
            let [h1] = read(bus, self.address, REG_CALIB_H1)?;
            let calib = read(bus, self.address, REG_CALIB_H2)?;
            let raw = u16::from_be_bytes([data[6], data[7]]);
            Some(humidity(h1, &calib, raw, t_fine))
        } else {
            None
        };
        Ok(Some(Reading {
            temperature: t_fine / 5120.0,
            pressure: pascal / 100.0,
            humidity,
        }))
    }
}

/// The n-th 16-bit coefficient, unsigned (T1, P1) and signed (the others).
fn unsigned(calib: &[u8], n: usize) -> f32 {
    f32::from(u16::from_le_bytes([calib[2 * n], calib[2 * n + 1]]))
}

fn signed(calib: &[u8], n: usize) -> f32 {
    f32::from(i16::from_le_bytes([calib[2 * n], calib[2 * n + 1]]))
}

/// The temperature, in 1/5120 °C (T1..T3).
fn t_fine(calib: &[u8; 24], raw: u32) -> f32 {
    let t = raw as f32 / 16384.0 - unsigned(calib, 0) / 1024.0;
    t * signed(calib, 1) + t * t / 64.0 * signed(calib, 2)
}

/// The pressure in Pa (P1..P9 from coefficient 3 on).
fn pressure(calib: &[u8; 24], raw: u32, t_fine: f32) -> Option<f32> {
    let p = |n: usize| signed(calib, 2 + n);
    let t = t_fine / 2.0 - 64000.0;
    let offset = (t * t * p(6) / 32768.0 + t * p(5) * 2.0) / 4.0 + p(4) * 65536.0;
    let slope = (p(3) * t * t / 524_288.0 + p(2) * t) / 524_288.0;
    let slope = (1.0 + slope / 32768.0) * unsigned(calib, 3);
    if slope == 0.0 {
        return None;
    }
    let value = (1_048_576.0 - raw as f32 - offset / 4096.0) * 6250.0 / slope;
    let correction = p(9) * value * value / 2_147_483_648.0 + value * p(8) / 32768.0 + p(7);
    Some(value + correction / 16.0)
}

/// The relative humidity in percent (H1; H2..H6 as they lie from 0xE1 on).
fn humidity(h1: u8, calib: &[u8; 7], raw: u16, t_fine: f32) -> f32 {
    let h2 = signed(calib, 0);
    let h3 = f32::from(calib[2]);
    let twelve_bits = |high: u8, low: u8| f32::from((i16::from(high as i8) << 4) | i16::from(low));
    let h4 = twelve_bits(calib[3], calib[4] & 0x0F);
    let h5 = twelve_bits(calib[5], calib[4] >> 4);
    let h6 = f32::from(calib[6] as i8);
    let t = t_fine - 76800.0;
    let value = (f32::from(raw) - (h4 * 64.0 + h5 / 16384.0 * t))
        * (h2 / 65536.0 * (1.0 + h6 / 67_108_864.0 * t * (1.0 + h3 / 67_108_864.0 * t)));
    (value * (1.0 - f32::from(h1) * value / 524_288.0)).clamp(0.0, 100.0)
}

fn read<B: I2c, const N: usize>(
    bus: &mut B,
    address: u8,
    register: u8,
) -> Result<[u8; N], B::Error> {
    let mut value = [0u8; N];
    bus.write_read(address, &[register], &mut value)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal::i2c::{ErrorKind, ErrorType, NoAcknowledgeSource, Operation};

    struct Chip {
        address: u8,
        registers: [u8; 256],
    }

    impl ErrorType for Chip {
        type Error = ErrorKind;
    }

    impl I2c for Chip {
        fn transaction(
            &mut self,
            address: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), Self::Error> {
            if address != self.address {
                return Err(ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address));
            }
            let mut at = 0;
            for operation in operations {
                match operation {
                    Operation::Write([register]) => at = usize::from(*register),
                    Operation::Write(pairs) => {
                        for pair in pairs.chunks(2) {
                            self.registers[usize::from(pair[0])] = pair[1];
                        }
                    }
                    Operation::Read(out) => {
                        out.copy_from_slice(&self.registers[at..at + out.len()])
                    }
                }
            }
            Ok(())
        }
    }

    /// The BMP280 datasheet's worked example (section 3.12), with typical
    /// BME280 humidity coefficients.
    fn chip(address: u8, id: u8) -> Chip {
        let mut registers = [0u8; 256];
        registers[0xD0] = id;
        let calib: [i32; 12] = [
            27504, 26435, -1000, 36477, -10685, 3024, 2855, 140, -7, 15500, -14600, 6000,
        ];
        for (n, value) in calib.into_iter().enumerate() {
            registers[0x88 + 2 * n..][..2].copy_from_slice(&(value as u16).to_le_bytes());
        }
        // H1 = 75, H2 = 367, H3 = 0, H4 = 308, H5 = 50, H6 = 30.
        registers[0xA1] = 75;
        registers[0xE1..0xE8].copy_from_slice(&[0x6F, 0x01, 0x00, 0x13, 0x24, 0x03, 0x1E]);
        // Pressure 415148, temperature 519888, humidity 28000.
        registers[0xF7..0xFF].copy_from_slice(&[0x65, 0x5A, 0xC0, 0x7E, 0xED, 0x00, 0x6D, 0x60]);
        Chip { address, registers }
    }

    #[test]
    fn a_bmp280_reads_as_the_datasheet_example() {
        let mut bus = chip(0x76, ID_BMP280);
        let sensor = Bmx280::find(&mut bus).unwrap();
        sensor.start(&mut bus).unwrap();
        assert_eq!(bus.registers[0xF4], 0x25);
        assert_eq!((bus.registers[0xF2], bus.registers[0xF5]), (1, 0));
        let reading = sensor.read(&mut bus).unwrap().unwrap();
        assert!((reading.temperature - 25.08).abs() < 0.01, "{reading:?}");
        assert!((reading.pressure - 1006.5327).abs() < 0.01, "{reading:?}");
        assert_eq!(reading.humidity, None);
    }

    #[test]
    fn a_bme280_adds_the_humidity() {
        let mut bus = chip(0x77, ID_BME280);
        let sensor = Bmx280::find(&mut bus).unwrap();
        let humidity = sensor.read(&mut bus).unwrap().unwrap().humidity.unwrap();
        // By the datasheet's 32-bit integer formula.
        assert!((humidity - 46.268).abs() < 0.05, "{humidity}");
    }

    #[test]
    fn no_sensor_and_no_measurement_are_not_readings() {
        assert_eq!(Bmx280::find(&mut chip(0x76, 0x61)), None);
        assert_eq!(Bmx280::find(&mut chip(0x40, ID_BMP280)), None);
        let mut bus = chip(0x76, ID_BMP280);
        bus.registers[0xFA..0xFD].copy_from_slice(&[0x80, 0, 0]);
        let sensor = Bmx280::find(&mut bus).unwrap();
        assert_eq!(sensor.read(&mut bus), Ok(None));
    }
}
