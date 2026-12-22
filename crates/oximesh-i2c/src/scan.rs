// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Boot-time I2C scan with the C++ `ScanI2C` device names (`SENSORS`).
//!
//! Every 7-bit address answers a one-byte read or not. A few chips are
//! told apart by their ID registers, as C++ does: BME280/BMP280/BME680
//! (0xD0 chip id), INA226/INA260/INA3221 (0xFE maker, 0xFF die id; else
//! INA219). OLEDs show as "OLED (unknown)", as C++ reports the boards'
//! displays; anything else is "Unknown".

use embedded_hal::i2c::I2c;

/// Scans 0x08..=0x77 and calls `found` for each answering address.
pub fn scan<B: I2c>(bus: &mut B, mut found: impl FnMut(u8, &'static str)) {
    for address in 0x08..=0x77u8 {
        let mut byte = [0u8; 1];
        if bus.read(address, &mut byte).is_ok() {
            found(address, identify(bus, address));
        }
    }
}

fn register_u8<B: I2c>(bus: &mut B, address: u8, register: u8) -> Option<u8> {
    let mut value = [0u8; 1];
    bus.write_read(address, &[register], &mut value).ok()?;
    Some(value[0])
}

fn register_u16<B: I2c>(bus: &mut B, address: u8, register: u8) -> Option<u16> {
    let mut value = [0u8; 2];
    bus.write_read(address, &[register], &mut value).ok()?;
    Some(u16::from_be_bytes(value))
}

/// The C++ name of the device at `address`.
pub fn identify<B: I2c>(bus: &mut B, address: u8) -> &'static str {
    match address {
        0x3C | 0x3D => "OLED (unknown)",
        0x76 | 0x77 => match register_u8(bus, address, 0xD0) {
            Some(0x60) => "BME280",
            Some(0x58) => "BMP280",
            Some(0x61) => "BME680",
            _ => "Unknown",
        },
        0x40..=0x4F => match (
            register_u16(bus, address, 0xFE),
            register_u16(bus, address, 0xFF),
        ) {
            (Some(0x5449), Some(0x2260)) => "INA226",
            (Some(0x5449), Some(0x2270)) => "INA260",
            (Some(0x5449), Some(0x3220)) => "INA3221",
            _ => "INA219",
        },
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};

    use super::*;

    /// Answers at 0x3C (OLED), 0x40 (INA226) and 0x76 (BME280).
    struct FakeBus;

    impl ErrorType for FakeBus {
        type Error = ErrorKind;
    }

    impl I2c for FakeBus {
        fn transaction(
            &mut self,
            address: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), ErrorKind> {
            if ![0x3C, 0x40, 0x76].contains(&address) {
                return Err(ErrorKind::NoAcknowledge(
                    embedded_hal::i2c::NoAcknowledgeSource::Address,
                ));
            }
            let mut register = None;
            for operation in operations {
                match operation {
                    Operation::Write(bytes) => register = bytes.first().copied(),
                    Operation::Read(buffer) => {
                        let value: &[u8] = match (address, register) {
                            (0x76, Some(0xD0)) => &[0x60],
                            (0x40, Some(0xFE)) => &[0x54, 0x49],
                            (0x40, Some(0xFF)) => &[0x22, 0x60],
                            _ => &[0, 0],
                        };
                        buffer.copy_from_slice(&value[..buffer.len()]);
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn finds_and_names_devices() {
        let mut found = Vec::new();
        scan(&mut FakeBus, |address, name| found.push((address, name)));
        assert_eq!(
            found,
            [(0x3C, "OLED (unknown)"), (0x40, "INA226"), (0x76, "BME280")]
        );
    }
}
