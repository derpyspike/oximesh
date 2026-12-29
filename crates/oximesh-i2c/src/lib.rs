// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Modular I2C bus sharing.
//!
//! A board can own several independent I2C peripherals, and each peripheral
//! can carry several devices (for example an OLED, a BME280 and an INA219 on
//! the same SDA/SCL pair). This crate gives every bus one async lock and lets
//! device drivers hold a cheap [`Device`] handle into it.
//!
//! The board code decides which devices live on which bus. A driver only sees
//! its own address and a shared bus; it never touches the HAL type directly.

#![forbid(unsafe_code)]
#![no_std]

pub mod bmx280;
pub mod drv2605;
pub mod ina;
pub mod scan;
pub mod spa06;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embedded_hal_async::i2c::{I2c, Operation};

/// A bus that can be shared by several device drivers.
pub struct SharedBus<B> {
    bus: Mutex<CriticalSectionRawMutex, B>,
}

impl<B> SharedBus<B> {
    /// Wraps one hardware I2C peripheral.
    pub const fn new(bus: B) -> Self {
        Self {
            bus: Mutex::new(bus),
        }
    }
}

impl<B: I2c> SharedBus<B> {
    /// Runs one I2C transaction while holding the bus lock.
    pub async fn transaction(
        &self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), B::Error> {
        self.bus.lock().await.transaction(address, operations).await
    }
}

/// A device address on a shared bus.
pub struct Device<'bus, B> {
    bus: &'bus SharedBus<B>,
    address: u8,
}

impl<'bus, B> Device<'bus, B> {
    /// Binds a device address to a bus.
    pub const fn new(bus: &'bus SharedBus<B>, address: u8) -> Self {
        Self { bus, address }
    }

    /// The 7-bit device address.
    pub const fn address(&self) -> u8 {
        self.address
    }
}

impl<B: I2c> Device<'_, B> {
    /// Writes a byte slice.
    pub async fn write(&self, bytes: &[u8]) -> Result<(), B::Error> {
        self.bus
            .transaction(self.address, &mut [Operation::Write(bytes)])
            .await
    }

    /// Reads into a byte slice.
    pub async fn read(&self, bytes: &mut [u8]) -> Result<(), B::Error> {
        self.bus
            .transaction(self.address, &mut [Operation::Read(bytes)])
            .await
    }

    /// Writes a register address and reads the response in one transaction.
    pub async fn write_read(&self, write: &[u8], read: &mut [u8]) -> Result<(), B::Error> {
        let mut operations = [Operation::Write(write), Operation::Read(read)];
        self.bus.transaction(self.address, &mut operations).await
    }
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;
    use core::sync::atomic::{AtomicUsize, Ordering};

    use embedded_hal_async::i2c::{ErrorType, I2c, Operation};

    use super::{Device, SharedBus};

    static TRANSACTIONS: AtomicUsize = AtomicUsize::new(0);

    struct FakeBus;

    impl ErrorType for FakeBus {
        type Error = Infallible;
    }

    impl I2c for FakeBus {
        async fn transaction(
            &mut self,
            _address: u8,
            operations: &mut [Operation<'_>],
        ) -> Result<(), Self::Error> {
            for operation in operations {
                match operation {
                    Operation::Read(buffer) => buffer.fill(0x5A),
                    Operation::Write(_) => {}
                }
            }
            TRANSACTIONS.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    #[test]
    fn devices_on_one_bus_share_the_lock() {
        TRANSACTIONS.store(0, Ordering::Relaxed);
        let bus = SharedBus::new(FakeBus);
        let screen = Device::new(&bus, 0x3C);
        let sensor = Device::new(&bus, 0x76);

        futures::executor::block_on(async {
            screen.write(&[0x00, 0xAF]).await.unwrap();
            let mut value = [0u8; 2];
            sensor.write_read(&[0xD0], &mut value).await.unwrap();
            assert_eq!(value, [0x5A, 0x5A]);
        });

        assert_eq!(TRANSACTIONS.load(Ordering::Relaxed), 2);
        assert_eq!(screen.address(), 0x3C);
        assert_eq!(sensor.address(), 0x76);
    }
}
