// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! GPS UART reader for boards with a serial NMEA receiver, as on nRF52.
//!
//! The board code owns the UART and the receiver's enable/standby/reset
//! lines; this task only turns bytes into positions in the node state.

use esp_hal::uart::UartRx;
use esp_hal::Async;
use oximesh_node::gps::Parser;

use crate::state;

/// Reads NMEA sentences and publishes valid fixes.
#[embassy_executor::task]
pub async fn run(mut rx: UartRx<'static, Async>) {
    let mut parser = Parser::new();
    let mut buffer = [0u8; 64];

    loop {
        match rx.read_async(&mut buffer).await {
            Ok(count) => {
                for &byte in &buffer[..count] {
                    if let Some(position) = parser.push(byte) {
                        // Switched off (gps_mode): a receiver without a
                        // power line keeps talking, its fixes are dropped.
                        if state::gps_on() {
                            if position.time > 0 {
                                state::set_wall_clock(
                                    state::ClockQuality::Gps,
                                    position.time,
                                    false,
                                );
                            }
                            state::set_last_position(position);
                        }
                    }
                    if let Some(status) = parser.take_status_update() {
                        state::set_gps_status(status);
                    }
                }
            }
            Err(error) => {
                crate::logln!("gps: read error: {error:?}");
                embassy_time::Timer::after(embassy_time::Duration::from_secs(1)).await;
            }
        }
    }
}

/// Drives the GPS power lines from [`state::gps_on`] (gps_mode), as the
/// nRF52's: the enable line (`enable_active_low` as C++ `GPS_EN_ACTIVE`)
/// and the standby line (high awake), as C++ `GPS::setPowerState`.
#[embassy_executor::task]
pub async fn power(
    mut enable: Option<esp_hal::gpio::Output<'static>>,
    enable_active_low: bool,
    mut standby: Option<esp_hal::gpio::Output<'static>>,
) {
    state::set_gps_fitted();
    loop {
        let on = state::gps_on();
        if let Some(pin) = enable.as_mut() {
            pin.set_level((on != enable_active_low).into());
        }
        if let Some(pin) = standby.as_mut() {
            pin.set_level(on.into());
        }
        state::GPS_POWER_CHANGED.wait().await;
    }
}
