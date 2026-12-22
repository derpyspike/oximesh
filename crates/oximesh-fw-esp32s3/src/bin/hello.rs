// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Minimal ESP32-S3 boot/link diagnostic.
//!
//! This intentionally avoids the radio, embassy and esp-rtos. If this does
//! not print over the Heltec UART, the problem is the image, bootloader or
//! clock setup, not the SX1262 code.

#![no_std]
#![no_main]

use esp_backtrace as _;
use esp_hal::delay::Delay;
use esp_println as _;

esp_bootloader_esp_idf::esp_app_desc!();

#[defmt::panic_handler]
fn defmt_panic() -> ! {
    loop {}
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    esp_println::println!("\n!! {info}");
    esp_hal::system::software_reset()
}

#[no_mangle]
extern "Rust" fn custom_halt() -> ! {
    esp_hal::system::software_reset()
}

#[no_mangle]
extern "Rust" fn _esp_println_timestamp() -> u64 {
    0
}

#[esp_hal::main]
fn main() -> ! {
    #[cfg(any(feature = "ble", feature = "storage", feature = "wifi"))]
    esp_alloc::heap_allocator!(size: 96 * 1024);

    let _peripherals = esp_hal::init(esp_hal::Config::default());
    let delay = Delay::new();

    loop {
        esp_println::println!("oximesh hello");
        delay.delay_millis(1_000);
    }
}
