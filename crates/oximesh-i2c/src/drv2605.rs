// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! DRV2605 haptic (vibration) driver, as C++ Nexus sets it up on boards
//! with `HAS_DRV2605` (the Mesh-Tracker X1): Adafruit `Adafruit_DRV2605`
//! `init()`, then `main.cpp` (LRA feedback 0xB6 with `DRV2605_USE_LRA`,
//! library 1, internal-trigger mode). `go` plays the waveform sequence
//! `init` set (effect 1, strong click); `stop` ends it.

use embedded_hal::i2c::I2c;

/// The DRV2605's fixed address.
pub const ADDRESS: u8 = 0x5A;

const REG_MODE: u8 = 0x01;
const REG_RTPIN: u8 = 0x02;
const REG_LIBRARY: u8 = 0x03;
const REG_WAVESEQ1: u8 = 0x04;
const REG_WAVESEQ2: u8 = 0x05;
const REG_GO: u8 = 0x0C;
const REG_OVERDRIVE: u8 = 0x0D;
const REG_SUSTAINPOS: u8 = 0x0E;
const REG_SUSTAINNEG: u8 = 0x0F;
const REG_BREAK: u8 = 0x10;
const REG_AUDIOMAX: u8 = 0x13;
const REG_FEEDBACK: u8 = 0x1A;
const REG_CONTROL3: u8 = 0x1D;

/// LRA mode, 4x brake, medium loop gain, back-EMF gain 2 (C++ `main.cpp`).
const FEEDBACK_LRA: u8 = 0xB6;
/// `DRV2605_MODE_INTTRIG`.
const MODE_INTERNAL_TRIGGER: u8 = 0x00;

/// Sets the driver up as C++ does (`drv.begin()`, LRA feedback, library 1,
/// internal trigger). An error means no DRV2605 answered.
pub fn init_lra<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    // Adafruit init(): out of standby, no real-time playback, the waveform
    // sequence "strong click, end", no time offsets, audio max 0x64.
    for (register, value) in [
        (REG_MODE, 0x00),
        (REG_RTPIN, 0x00),
        (REG_WAVESEQ1, 1),
        (REG_WAVESEQ2, 0),
        (REG_OVERDRIVE, 0),
        (REG_SUSTAINPOS, 0),
        (REG_SUSTAINNEG, 0),
        (REG_BREAK, 0),
        (REG_AUDIOMAX, 0x64),
    ] {
        bus.write(ADDRESS, &[register, value])?;
    }
    // ...then ERM open loop: N_ERM_LRA off, ERM_OPEN_LOOP on.
    let feedback = read_u8(bus, REG_FEEDBACK)?;
    bus.write(ADDRESS, &[REG_FEEDBACK, feedback & 0x7F])?;
    let control3 = read_u8(bus, REG_CONTROL3)?;
    bus.write(ADDRESS, &[REG_CONTROL3, control3 | 0x20])?;
    // C++ main.cpp: the LRA feedback, library 1, internal trigger.
    bus.write(ADDRESS, &[REG_FEEDBACK, FEEDBACK_LRA])?;
    bus.write(ADDRESS, &[REG_LIBRARY, 1])?;
    bus.write(ADDRESS, &[REG_MODE, MODE_INTERNAL_TRIGGER])
}

/// A message alert (C++ `triggerVibraOutput`): the sequence 16, 0, 16, 0,
/// ... (effect 16, "1000 ms alert 100%"; the first 0 ends it), then go.
/// Later `go`s in the nag cycle play it again.
pub fn alert<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    for slot in 0..8u8 {
        let effect = if slot % 2 == 0 { 16 } else { 0 };
        bus.write(ADDRESS, &[REG_WAVESEQ1 + slot, effect])?;
    }
    go(bus)
}

/// Plays the waveform sequence (`drv.go()`).
pub fn go<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    bus.write(ADDRESS, &[REG_GO, 1])
}

/// Stops playback (`drv.stop()`).
pub fn stop<B: I2c>(bus: &mut B) -> Result<(), B::Error> {
    bus.write(ADDRESS, &[REG_GO, 0])
}

fn read_u8<B: I2c>(bus: &mut B, register: u8) -> Result<u8, B::Error> {
    let mut value = [0u8];
    bus.write_read(ADDRESS, &[register], &mut value)?;
    Ok(value[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal::i2c::{ErrorType, Operation};

    struct Fake {
        registers: [u8; 0x23],
        writes: heapless::Vec<(u8, u8), 32>,
    }

    impl ErrorType for Fake {
        type Error = core::convert::Infallible;
    }

    impl I2c for Fake {
        fn transaction(
            &mut self,
            address: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), Self::Error> {
            assert_eq!(address, ADDRESS);
            let mut pointer = 0usize;
            for operation in operations {
                match operation {
                    Operation::Write(bytes) => {
                        pointer = usize::from(bytes[0]);
                        if bytes.len() == 2 {
                            self.registers[pointer] = bytes[1];
                            self.writes.push((bytes[0], bytes[1])).unwrap();
                        }
                    }
                    Operation::Read(buffer) => buffer[0] = self.registers[pointer],
                }
            }
            Ok(())
        }
    }

    #[test]
    fn init_writes_the_cpp_sequence() {
        let mut fake = Fake {
            registers: [0; 0x23],
            writes: heapless::Vec::new(),
        };
        // Reset values: FEEDBACK 0x36, CONTROL3 0xA0.
        fake.registers[0x1A] = 0x36;
        fake.registers[0x1D] = 0xA0;
        init_lra(&mut fake).unwrap();
        assert_eq!(
            fake.writes.as_slice(),
            &[
                (0x01, 0x00),
                (0x02, 0x00),
                (0x04, 0x01),
                (0x05, 0x00),
                (0x0D, 0x00),
                (0x0E, 0x00),
                (0x0F, 0x00),
                (0x10, 0x00),
                (0x13, 0x64),
                (0x1A, 0x36),
                (0x1D, 0xA0),
                (0x1A, 0xB6),
                (0x03, 0x01),
                (0x01, 0x00),
            ]
        );
        go(&mut fake).unwrap();
        stop(&mut fake).unwrap();
        assert_eq!(&fake.writes[14..], &[(0x0C, 1), (0x0C, 0)]);
        alert(&mut fake).unwrap();
        assert_eq!(
            &fake.writes[16..],
            &[
                (0x04, 16),
                (0x05, 0),
                (0x06, 16),
                (0x07, 0),
                (0x08, 16),
                (0x09, 0),
                (0x0A, 16),
                (0x0B, 0),
                (0x0C, 1)
            ]
        );
    }
}
