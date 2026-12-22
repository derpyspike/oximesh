// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! INA219, INA226 and INA3221 power monitors, as C++ Nexus finds and reads
//! them (`ScanI2CTwoWire` detection, `INA219Sensor`, `INA226Sensor`,
//! `INA3221Sensor`): bus voltage and current per channel, from the shunt
//! voltage over a 0.1 ohm shunt (C++'s default for all three). The chips
//! are read in their power-on configuration (continuous, all channels).
//!
//! Blocking `embedded-hal` I2C.

use embedded_hal::i2c::I2c;

/// Where C++ looks for an INA219/INA226 (and an INA3221 strapped there).
pub const ADDRESSES: [u8; 3] = [0x40, 0x41, 0x43];
/// The INA3221's usual address (C++ `INA3221_ADDR`).
pub const INA3221_ADDRESS: u8 = 0x42;

/// The shunt C++ assumes, in milliohms.
pub const SHUNT_MILLIOHM: f32 = 100.0;

const REG_MANUFACTURER: u8 = 0xFE;
const REG_DIE: u8 = 0xFF;
const TI: u16 = 0x5449;
const SILERGY: u16 = 0x190F;

/// A power monitor C++ supports and OxiMesh reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// TI INA219 (no ID registers: anything else answering there).
    Ina219,
    /// TI INA226, or a compatible clone (TPA626, Silergy SQ52201).
    Ina226,
    /// TI INA3221, three channels.
    Ina3221,
}

/// C++ `ScanI2CTwoWire` for the INA addresses: the manufacturer and die ID
/// registers tell an INA226 or INA3221; at the INA219 addresses a device
/// without TI or Silergy IDs is taken for an INA219. `None`: nothing there,
/// or an INA260 (not read by OxiMesh).
pub fn detect<B: I2c>(bus: &mut B, address: u8) -> Option<Kind> {
    let manufacturer = read_u16(bus, address, REG_MANUFACTURER).ok()?;
    if address == INA3221_ADDRESS {
        return Some(Kind::Ina3221);
    }
    if manufacturer != TI && manufacturer != SILERGY {
        return Some(Kind::Ina219);
    }
    let die = read_u16(bus, address, REG_DIE).ok()?;
    match (manufacturer, die) {
        (TI, 0x2260) | (SILERGY, 0x0000) => Some(Kind::Ina226),
        (TI, 0x3220) => Some(Kind::Ina3221),
        _ => None,
    }
}

/// One channel: bus volts and milliamps (C++ `getBusVoltage`,
/// `getCurrent_mA`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Channel {
    /// Bus voltage, volts.
    pub volts: f32,
    /// Current, milliamps (positive into the load).
    pub milliamps: f32,
}

/// Reads every channel the chip has (one, or three for the INA3221).
pub fn read<B: I2c>(
    bus: &mut B,
    kind: Kind,
    address: u8,
) -> Result<heapless::Vec<Channel, 3>, B::Error> {
    let mut channels = heapless::Vec::new();
    match kind {
        Kind::Ina219 => {
            // Bus: bits 15:3, 4 mV each. Shunt: signed, 10 uV each.
            let bus_mv = f32::from(read_u16(bus, address, 0x02)? >> 3) * 4.0;
            let shunt_uv = f32::from(read_u16(bus, address, 0x01)? as i16) * 10.0;
            let _ = channels.push(channel(bus_mv, shunt_uv));
        }
        Kind::Ina226 => {
            // Bus: 1.25 mV each. Shunt: signed, 2.5 uV each.
            let bus_mv = f32::from(read_u16(bus, address, 0x02)?) * 1.25;
            let shunt_uv = f32::from(read_u16(bus, address, 0x01)? as i16) * 2.5;
            let _ = channels.push(channel(bus_mv, shunt_uv));
        }
        Kind::Ina3221 => {
            for n in 0..3u8 {
                // Shunt and bus registers per channel: bits 15:3 signed;
                // 40 uV and 8 mV each.
                let shunt = (read_u16(bus, address, 0x01 + 2 * n)? as i16) >> 3;
                let volts = (read_u16(bus, address, 0x02 + 2 * n)? as i16) >> 3;
                let _ = channels.push(channel(f32::from(volts) * 8.0, f32::from(shunt) * 40.0));
            }
        }
    }
    Ok(channels)
}

fn channel(bus_mv: f32, shunt_uv: f32) -> Channel {
    Channel {
        volts: bus_mv / 1000.0,
        // uV / mOhm = mA.
        milliamps: shunt_uv / SHUNT_MILLIOHM,
    }
}

fn read_u16<B: I2c>(bus: &mut B, address: u8, register: u8) -> Result<u16, B::Error> {
    let mut value = [0u8; 2];
    bus.write_read(address, &[register], &mut value)?;
    Ok(u16::from_be_bytes(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};

    /// Registers of one chip at one address.
    struct Chip {
        address: u8,
        registers: [u16; 256],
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
                return Err(ErrorKind::NoAcknowledge(
                    embedded_hal::i2c::NoAcknowledgeSource::Address,
                ));
            }
            let mut register = 0usize;
            for operation in operations {
                match operation {
                    Operation::Write(bytes) => register = usize::from(bytes[0]),
                    Operation::Read(out) => {
                        out.copy_from_slice(&self.registers[register].to_be_bytes())
                    }
                }
            }
            Ok(())
        }
    }

    fn chip(address: u8, values: &[(u8, u16)]) -> Chip {
        let mut registers = [0u16; 256];
        for &(register, value) in values {
            registers[usize::from(register)] = value;
        }
        Chip { address, registers }
    }

    #[test]
    fn chips_are_told_apart_as_cpp_does() {
        let ina226 = &mut chip(0x40, &[(0xFE, TI), (0xFF, 0x2260)]);
        assert_eq!(detect(ina226, 0x40), Some(Kind::Ina226));
        let clone = &mut chip(0x41, &[(0xFE, SILERGY), (0xFF, 0)]);
        assert_eq!(detect(clone, 0x41), Some(Kind::Ina226));
        let ina3221 = &mut chip(0x40, &[(0xFE, TI), (0xFF, 0x3220)]);
        assert_eq!(detect(ina3221, 0x40), Some(Kind::Ina3221));
        assert_eq!(detect(&mut chip(0x42, &[]), 0x42), Some(Kind::Ina3221));
        let ina260 = &mut chip(0x40, &[(0xFE, TI), (0xFF, 0x2270)]);
        assert_eq!(detect(ina260, 0x40), None);
        // No IDs: an INA219.
        assert_eq!(detect(&mut chip(0x43, &[]), 0x43), Some(Kind::Ina219));
        // Nothing there.
        assert_eq!(detect(&mut chip(0x40, &[]), 0x41), None);
    }

    #[test]
    fn readings_follow_the_datasheet_scales() {
        // INA219: 12.0 V (3000 << 3), 50 mV shunt (5000 x 10 uV) = 500 mA.
        let ina219 = &mut chip(0x40, &[(0x02, 3000 << 3), (0x01, 5000)]);
        let reading = read(ina219, Kind::Ina219, 0x40).unwrap();
        assert_eq!(
            reading[0],
            Channel {
                volts: 12.0,
                milliamps: 500.0
            }
        );
        // INA226: 5.0 V (4000 x 1.25 mV), -10 mV shunt (-4000 x 2.5 uV).
        let ina226 = &mut chip(0x40, &[(0x02, 4000), (0x01, (-4000i16) as u16)]);
        let reading = read(ina226, Kind::Ina226, 0x40).unwrap();
        assert_eq!(
            reading[0],
            Channel {
                volts: 5.0,
                milliamps: -100.0
            }
        );
        // INA3221 channel 2: 3.3 V (412.5 -> 412 x 8 mV), 4 mV shunt.
        let ina3221 = &mut chip(0x42, &[(0x04, 412 << 3), (0x03, 100 << 3)]);
        let reading = read(ina3221, Kind::Ina3221, 0x42).unwrap();
        assert_eq!(reading.len(), 3);
        assert_eq!(
            reading[1],
            Channel {
                volts: 3.296,
                milliamps: 40.0
            }
        );
    }
}
