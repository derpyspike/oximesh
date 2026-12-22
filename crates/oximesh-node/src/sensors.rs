// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Sensor readings into the node's telemetry, shared by the chips' sensor
//! tasks.

/// Waits until a sensor is read again: the telemetry interval, or a minute
/// while a phone is connected (it gets a fresh reading every minute, as
/// C++ reads the sensor for each telemetry it sends).
pub async fn wait_for_next_reading(interval_secs: u32) {
    use embassy_time::{Duration, Timer};
    let mut left = interval_secs.max(30);
    while left > 0 {
        let step = left.min(60);
        Timer::after(Duration::from_secs(u64::from(step))).await;
        left -= step;
        if crate::state::phone_streaming() {
            return;
        }
    }
}

/// C++ `INA*Sensor::getPowerMetrics`: channel n's bus voltage and current
/// as `ch<n>_voltage` / `ch<n>_current`, given as (volts, milliamps).
pub fn store_power(channels: &[(f32, f32)]) {
    crate::state::update_power_metrics(|metrics| {
        for (index, &(volts, milliamps)) in channels.iter().enumerate() {
            match index {
                0 => metrics.set_ch1_voltage(volts).set_ch1_current(milliamps),
                1 => metrics.set_ch2_voltage(volts).set_ch2_current(milliamps),
                _ => metrics.set_ch3_voltage(volts).set_ch3_current(milliamps),
            };
        }
    });
}
