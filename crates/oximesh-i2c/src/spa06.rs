// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! SPA06-003 temperature and barometric pressure sensor (Goertek), as C++
//! Nexus reads it on the Mesh-Tracker X1: Adafruit's `Adafruit_SPA06_003`
//! driver configured by `SPA06Sensor::initDevice` (8x oversampling and one
//! measurement per second for both, continuous mode), the same coefficient
//! layout and compensation formulas.
//!
//! Blocking `embedded-hal` I2C; the caller does the waiting between
//! [`reset`] and [`Spa06::start`] (C++ polls every 10 ms).

use embedded_hal::i2c::I2c;

/// The addresses the sensor answers on (SDO high, low).
pub const ADDRESSES: [u8; 2] = [0x77, 0x76];

const REG_PSR_B2: u8 = 0x00;
const REG_PRS_CFG: u8 = 0x06;
const REG_TMP_CFG: u8 = 0x07;
const REG_MEAS_CFG: u8 = 0x08;
const REG_CFG_REG: u8 = 0x09;
const REG_RESET: u8 = 0x0C;
const REG_ID: u8 = 0x0D;
const REG_COEF: u8 = 0x10;

const CHIP_ID: u8 = 0x11;
/// Rate code 0 (1 measurement/s) in bits 7:4, oversampling code 3 (8x) in
/// bits 3:0.
const CFG_1HZ_8X: u8 = 0x03;
/// The 8x oversampling scale factor (datasheet table; Adafruit
/// `getScalingFactor`).
const SCALE_8X: f32 = 7_864_320.0;
/// MEAS_CFG: continuous pressure and temperature.
const MEAS_CONTINUOUS_BOTH: u8 = 0x07;
/// CFG_REG: the pressure (bit 2) and temperature (bit 3) result shifts,
/// only for oversampling above 8x.
const CFG_SHIFTS: u8 = 0x0C;

/// True when a SPA06 answers at `address` (chip ID 0x11, as the C++ I2C
/// scan and Adafruit `_init` check).
pub fn is_present<B: I2c>(bus: &mut B, address: u8) -> bool {
    read_u8(bus, address, REG_ID).is_ok_and(|id| id == CHIP_ID)
}

/// Soft reset (Adafruit `reset`: SOFT_RST = 0b1001).
pub fn reset<B: I2c>(bus: &mut B, address: u8) -> Result<(), B::Error> {
    bus.write(address, &[REG_RESET, 0x09])
}

/// True once the coefficients and the sensor are ready after a reset.
pub fn ready<B: I2c>(bus: &mut B, address: u8) -> bool {
    read_u8(bus, address, REG_MEAS_CFG).is_ok_and(|meas| meas & 0xC0 == 0xC0)
}

/// The calibration coefficients (datasheet names).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Coefficients {
    c0: i32,
    c1: i32,
    c00: i32,
    c10: i32,
    c01: i32,
    c11: i32,
    c20: i32,
    c21: i32,
    c30: i32,
    c31: i32,
    c40: i32,
}

/// Sign-extends the low `bits` of `value`.
fn signed(value: u32, bits: u32) -> i32 {
    let shift = 32 - bits;
    ((value << shift) as i32) >> shift
}

impl Coefficients {
    /// Parses the 21 bytes from 0x10 (Adafruit `readCoefficients`).
    pub fn parse(c: &[u8; 21]) -> Self {
        let b = |i: usize| u32::from(c[i]);
        Self {
            c0: signed((b(0) << 4) | (b(1) >> 4), 12),
            c1: signed(((b(1) & 0x0F) << 8) | b(2), 12),
            c00: signed((b(3) << 12) | (b(4) << 4) | (b(5) >> 4), 20),
            c10: signed(((b(5) & 0x0F) << 16) | (b(6) << 8) | b(7), 20),
            c01: signed((b(8) << 8) | b(9), 16),
            c11: signed((b(10) << 8) | b(11), 16),
            c20: signed((b(12) << 8) | b(13), 16),
            c21: signed((b(14) << 8) | b(15), 16),
            c30: signed((b(16) << 8) | b(17), 16),
            c31: signed((b(18) << 4) | (b(19) >> 4), 12),
            c40: signed(((b(19) & 0x0F) << 8) | b(20), 12),
        }
    }

    /// Temperature in °C from the raw 24-bit reading (Adafruit
    /// `calculateTemperature`).
    pub fn temperature(&self, raw_temp: i32) -> f32 {
        let t = raw_temp as f32 / SCALE_8X;
        self.c0 as f32 * 0.5 + self.c1 as f32 * t
    }

    /// Pressure in hPa from the raw 24-bit readings (Adafruit
    /// `calculatePressure`).
    pub fn pressure(&self, raw_pres: i32, raw_temp: i32) -> f32 {
        let p = raw_pres as f32 / SCALE_8X;
        let t = raw_temp as f32 / SCALE_8X;
        let (p2, p3) = (p * p, p * p * p);
        let p4 = p3 * p;
        let pa = self.c00 as f32
            + self.c10 as f32 * p
            + self.c20 as f32 * p2
            + self.c30 as f32 * p3
            + self.c40 as f32 * p4
            + t * (self.c01 as f32
                + self.c11 as f32 * p
                + self.c21 as f32 * p2
                + self.c31 as f32 * p3);
        pa / 100.0
    }
}

/// A started sensor.
#[derive(Clone, Copy, Debug)]
pub struct Spa06 {
    address: u8,
    coefficients: Coefficients,
}

impl Spa06 {
    /// Reads the coefficients and starts continuous measurement as C++
    /// configures it. Call once [`ready`] after a [`reset`].
    pub fn start<B: I2c>(bus: &mut B, address: u8) -> Result<Self, B::Error> {
        let mut raw = [0u8; 21];
        bus.write_read(address, &[REG_COEF], &mut raw)?;
        bus.write(address, &[REG_PRS_CFG, CFG_1HZ_8X])?;
        bus.write(address, &[REG_TMP_CFG, CFG_1HZ_8X])?;
        let cfg = read_u8(bus, address, REG_CFG_REG)?;
        bus.write(address, &[REG_CFG_REG, cfg & !CFG_SHIFTS])?;
        let meas = read_u8(bus, address, REG_MEAS_CFG)?;
        bus.write(
            address,
            &[REG_MEAS_CFG, (meas & !0x07) | MEAS_CONTINUOUS_BOTH],
        )?;
        Ok(Self {
            address,
            coefficients: Coefficients::parse(&raw),
        })
    }

    /// The latest temperature (°C) and pressure (hPa); `Ok(None)` before
    /// the first measurement (both results still 0, which would give the
    /// coefficients alone: c0/2 °C and c00/100 hPa).
    pub fn read<B: I2c>(&self, bus: &mut B) -> Result<Option<(f32, f32)>, B::Error> {
        let mut raw = [0u8; 6];
        bus.write_read(self.address, &[REG_PSR_B2], &mut raw)?;
        let word = |i: usize| {
            signed(
                (u32::from(raw[i]) << 16) | (u32::from(raw[i + 1]) << 8) | u32::from(raw[i + 2]),
                24,
            )
        };
        let (pres, temp) = (word(0), word(3));
        if pres == 0 && temp == 0 {
            return Ok(None);
        }
        Ok(Some((
            self.coefficients.temperature(temp),
            self.coefficients.pressure(pres, temp),
        )))
    }
}

fn read_u8<B: I2c>(bus: &mut B, address: u8, register: u8) -> Result<u8, B::Error> {
    let mut value = [0u8];
    bus.write_read(address, &[register], &mut value)?;
    Ok(value[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coefficients_unpack_and_sign_extend_as_adafruit() {
        // c0 = 0x123 (291), c1 = 0xF45 (-187), c00 = 0x80001 (-524287),
        // c10 = 0x12345, c01 = 0xFFFE (-2), c11 = 2, c20 = 3, c21 = 4,
        // c30 = 5, c31 = 0x800 (-2048), c40 = 0x7FF.
        let raw = [
            0x12, 0x3F, 0x45, 0x80, 0x00, 0x11, 0x23, 0x45, 0xFF, 0xFE, 0x00, 0x02, 0x00, 0x03,
            0x00, 0x04, 0x00, 0x05, 0x80, 0x07, 0xFF,
        ];
        let c = Coefficients::parse(&raw);
        assert_eq!(
            (c.c0, c.c1, c.c00, c.c10, c.c01, c.c11, c.c20, c.c21, c.c30, c.c31, c.c40),
            (291, -187, -524_287, 0x12345, -2, 2, 3, 4, 5, -2048, 2047)
        );
    }

    #[test]
    fn compensation_follows_the_datasheet_formulas() {
        let c = Coefficients {
            c0: 200,
            c1: -260,
            c00: 80_000,
            c10: -50_000,
            c01: -3_000,
            c11: 1_000,
            c20: -10_000,
            c21: 100,
            c30: -1_000,
            c31: 10,
            c40: 5,
        };
        // Raw values at half and a quarter of the 8x scale.
        let (pres, temp) = (3_932_160, -1_966_080);
        assert!((c.temperature(temp) - (100.0 + 65.0)).abs() < 1e-3);
        // p = 0.5, t = -0.25: 80000 - 25000 - 2500 - 125 + 0.3125
        //   - 0.25 * (-3000 + 500 + 25 + 1.25) = 52993.6875 Pa.
        assert!((c.pressure(pres, temp) - 529.936_9).abs() < 1e-3);
    }

    struct Fake {
        registers: [u8; 0x30],
        writes: heapless::Vec<(u8, u8), 16>,
    }

    impl embedded_hal::i2c::ErrorType for Fake {
        type Error = core::convert::Infallible;
    }

    impl I2c for Fake {
        fn transaction(
            &mut self,
            _address: u8,
            operations: &mut [embedded_hal::i2c::Operation<'_>],
        ) -> Result<(), Self::Error> {
            let mut pointer = 0usize;
            for operation in operations {
                match operation {
                    embedded_hal::i2c::Operation::Write(bytes) => {
                        pointer = usize::from(bytes[0]);
                        if bytes.len() == 2 {
                            self.registers[pointer] = bytes[1];
                            let _ = self.writes.push((bytes[0], bytes[1]));
                        }
                    }
                    embedded_hal::i2c::Operation::Read(buffer) => {
                        for (i, byte) in buffer.iter_mut().enumerate() {
                            *byte = self.registers[pointer + i];
                        }
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn start_configures_as_cpp_and_reads_both_values() {
        let mut fake = Fake {
            registers: [0; 0x30],
            writes: heapless::Vec::new(),
        };
        fake.registers[usize::from(REG_ID)] = CHIP_ID;
        fake.registers[usize::from(REG_MEAS_CFG)] = 0xC0;
        fake.registers[usize::from(REG_CFG_REG)] = 0x3C;
        assert!(is_present(&mut fake, 0x77));
        assert!(ready(&mut fake, 0x77));
        let sensor = Spa06::start(&mut fake, 0x77).unwrap();
        assert_eq!(
            fake.writes.as_slice(),
            &[(0x06, 0x03), (0x07, 0x03), (0x09, 0x30), (0x08, 0xC7)]
        );
        // Before the first measurement the results are 0: no reading.
        assert_eq!(sensor.read(&mut fake).unwrap(), None);
        // c0 = 0 and c1 = 0: 0 °C; c00 = 101325 and c10 = 0: 1013.25 hPa
        // for any raw pressure.
        fake.registers[0x13..0x16].copy_from_slice(&[0x18, 0xBC, 0xD0]);
        let sensor = Spa06::start(&mut fake, 0x77).unwrap_or(sensor);
        fake.registers[0..3].copy_from_slice(&[0x00, 0x10, 0x00]);
        let (temperature, pressure) = sensor.read(&mut fake).unwrap().unwrap();
        assert_eq!(temperature, 0.0);
        assert!((pressure - 1013.25).abs() < 1e-3);
    }
}
