//! `tcxo_optional`: a module with a TCXO or with a crystal.

use std::vec::Vec;

use embedded_hal::spi::Operation;
use embedded_hal_async::spi::SpiDevice;

use super::*;
use crate::LoRa;
use crate::test_fixtures::{Delayer, DummyVariant, SpiError};

/// Answers GetDeviceErrors with `errors` and keeps the command bytes sent.
struct Chip {
    errors: [u8; 2],
    sent: Vec<u8>,
}

impl embedded_hal::spi::ErrorType for Chip {
    type Error = SpiError;
}

impl SpiDevice<u8> for Chip {
    async fn transaction(&mut self, operations: &mut [Operation<'_, u8>]) -> Result<(), SpiError> {
        let mut command = 0;
        for operation in operations {
            match operation {
                Operation::Write(bytes) => {
                    command = bytes[0];
                    self.sent.push(command);
                }
                // The status byte, then the errors.
                Operation::Read(bytes) if command == 0x17 && bytes.len() == 2 => {
                    bytes.copy_from_slice(&self.errors);
                }
                Operation::Read(bytes) => bytes.fill(0),
                _ => unimplemented!(),
            }
        }
        Ok(())
    }
}

/// The chip after its set-up, and the TCXO commands sent for it.
fn started(errors: [u8; 2], optional: bool) -> (LoRa<Sx126x<Chip, DummyVariant, Sx1262>, Delayer>, usize) {
    let chip = Chip {
        errors,
        sent: Vec::new(),
    };
    let config = Config {
        chip: Sx1262,
        tcxo_ctrl: Some(TcxoCtrlVoltage::Ctrl1V8),
        tcxo_optional: optional,
        use_dcdc: true,
        rx_boost: true,
    };
    let radio = Sx126x::new(chip, DummyVariant, config);
    let mut lora = embassy_futures::block_on(LoRa::with_syncword(radio, 0x12, Delayer))
        .ok()
        .unwrap();
    let count = tcxo_commands(&mut lora);
    (lora, count)
}

/// Takes the commands sent so far and counts SetTcxoMode.
fn tcxo_commands(lora: &mut LoRa<Sx126x<Chip, DummyVariant, Sx1262>, Delayer>) -> usize {
    let sent = core::mem::take(&mut lora.radio_kind.intf.spi.sent);
    assert!(!sent.is_empty());
    sent.iter().filter(|command| **command == 0x97).count()
}

#[test]
fn a_clock_that_does_not_start_is_a_crystal() {
    let (mut lora, count) = started([0x00, 0x20], true);
    assert_eq!(count, 1);
    assert!(lora.radio_kind.config.tcxo_ctrl.is_none());
    // Later resets go straight to the crystal.
    embassy_futures::block_on(lora.init()).unwrap();
    assert_eq!(tcxo_commands(&mut lora), 0);
}

#[test]
fn a_tcxo_that_starts_stays() {
    // Another error, of the PLL, says nothing about the clock.
    let (mut lora, count) = started([0x00, 0x40], true);
    assert_eq!(count, 1);
    embassy_futures::block_on(lora.init()).unwrap();
    assert_eq!(tcxo_commands(&mut lora), 1);
}

#[test]
fn other_boards_are_not_asked() {
    let (lora, count) = started([0x00, 0x20], false);
    assert_eq!(count, 1);
    assert!(lora.radio_kind.config.tcxo_ctrl.is_some());
}
