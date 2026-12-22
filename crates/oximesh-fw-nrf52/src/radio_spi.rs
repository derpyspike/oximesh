// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The radio's SPI device: every transaction runs whole.
//!
//! A transaction (CS low, its transfers, CS high) has no `.await` inside: the
//! transfers are blocking, so dropping the future can never cut a command
//! to the chip in half. Only the waits between commands (BUSY, the IRQ pin)
//! can be abandoned, and those leave the chip between two complete commands.
//!
//! Before, `ExclusiveDevice` raised CS only after its last awaited transfer
//! and embassy-nrf's SPIM kept its DMA running when a transfer future was
//! dropped: a cancelled receive left CS low (an LR11xx then holds BUSY and
//! every later command waits on it) and the DMA writing into memory the next
//! future owned. At 8 MHz a transfer is about 1 us a byte, 0.3 ms for the
//! longest frame; the SoftDevice runs at interrupt priority and is not held up.

use embassy_nrf::gpio::Output;
use embassy_nrf::spim::{self, Spim};
use embedded_hal_async::spi::{ErrorType, Operation, SpiDevice};

/// The radio's SPI bus and chip select.
pub struct RadioSpi {
    bus: Spim<'static>,
    cs: Output<'static>,
}

impl RadioSpi {
    /// The radio's bus and its chip select (idle high).
    pub fn new(bus: Spim<'static>, cs: Output<'static>) -> Self {
        Self { bus, cs }
    }
}

impl ErrorType for RadioSpi {
    type Error = spim::Error;
}

impl SpiDevice<u8> for RadioSpi {
    async fn transaction(
        &mut self,
        operations: &mut [Operation<'_, u8>],
    ) -> Result<(), Self::Error> {
        // No await from CS low to CS high: the transaction cannot be cut off.
        self.cs.set_low();
        let mut result = Ok(());
        for operation in operations {
            result = match operation {
                Operation::Read(buffer) => self.bus.blocking_read(buffer),
                Operation::Write(buffer) => self.bus.blocking_write(buffer),
                Operation::Transfer(read, write) => self.bus.blocking_transfer(read, write),
                Operation::TransferInPlace(buffer) => self.bus.blocking_transfer_in_place(buffer),
                Operation::DelayNs(ns) => {
                    embassy_time::block_for(embassy_time::Duration::from_nanos(u64::from(*ns)));
                    Ok(())
                }
            };
            if result.is_err() {
                break;
            }
        }
        self.cs.set_high();
        result
    }
}
