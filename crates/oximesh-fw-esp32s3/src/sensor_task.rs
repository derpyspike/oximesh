// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Optional I2C sensor polling for the V3 board.
//!
//! The display and sensors share one blocking bus through a critical-section
//! device. Sensors are probed on their common addresses; a missing sensor is a
//! normal configuration and never blocks the radio or phone tasks.

use embassy_time::{Duration, Timer};
use embedded_hal_bus::i2c::CriticalSectionDevice;
use esp_hal::i2c::master::I2c;
use esp_hal::Blocking;

use crate::state;
use crate::SharedI2c;

type Device = CriticalSectionDevice<'static, I2c<'static, Blocking>>;

/// Runs all enabled sensor loops.
#[embassy_executor::task]
pub async fn run(bus: &'static SharedI2c) {
    #[cfg(all(feature = "sensor-bme280", feature = "sensor-ina"))]
    {
        embassy_futures::join::join(environment_loop(bus), power_loop(bus)).await;
    }
    #[cfg(all(feature = "sensor-bme280", not(feature = "sensor-ina")))]
    {
        environment_loop(bus).await;
    }
    #[cfg(all(feature = "sensor-ina", not(feature = "sensor-bme280")))]
    {
        power_loop(bus).await;
    }
}

#[cfg(feature = "sensor-bme280")]
async fn environment_loop(bus: &'static SharedI2c) -> ! {
    use bme280::i2c::BME280;

    let mut delay = embassy_time::Delay;
    let mut sensor = loop {
        let mut primary = BME280::new_primary(CriticalSectionDevice::new(bus));
        if primary.init(&mut delay).is_ok() {
            break primary;
        }
        let mut secondary = BME280::new_secondary(CriticalSectionDevice::new(bus));
        if secondary.init(&mut delay).is_ok() {
            break secondary;
        }
        crate::logln!("sensors: no BME280/BMP280 found");
        Timer::after(Duration::from_secs(60)).await;
    };

    loop {
        let interval = state::environment_interval_secs();
        if interval == 0 || !state::environment_measurement_enabled() {
            Timer::after(Duration::from_secs(30)).await;
            continue;
        }
        match sensor.measure(&mut delay) {
            Ok(measurements) => {
                state::update_environment(|metrics| {
                    metrics
                        .set_temperature(measurements.temperature)
                        .set_barometric_pressure(measurements.pressure / 100.0);
                    if measurements.humidity > 0.0 {
                        metrics.set_relative_humidity(measurements.humidity);
                    }
                });
            }
            Err(error) => crate::logln!("sensors: environment read failed: {error:?}"),
        }
        oximesh_node::sensors::wait_for_next_reading(interval).await;
    }
}

#[cfg(feature = "sensor-ina")]
async fn power_loop(bus: &'static SharedI2c) -> ! {
    let mut device = CriticalSectionDevice::new(bus);
    loop {
        // C++'s INA219/INA226/INA3221 at their addresses.
        let found = oximesh_i2c::ina::ADDRESSES
            .into_iter()
            .chain([oximesh_i2c::ina::INA3221_ADDRESS])
            .find_map(|address| {
                oximesh_i2c::ina::detect(&mut device, address).map(|kind| (kind, address))
            });
        let Some((kind, address)) = found else {
            Timer::after(Duration::from_secs(60)).await;
            continue;
        };
        crate::logln!("sensors: {kind:?} at 0x{address:02X}");
        loop {
            let interval = state::power_interval_secs();
            if interval == 0 || !state::power_measurement_enabled() {
                Timer::after(Duration::from_secs(30)).await;
                continue;
            }
            match oximesh_i2c::ina::read(&mut device, kind, address) {
                Ok(channels) => {
                    let pairs: heapless::Vec<(f32, f32), 3> = channels
                        .iter()
                        .map(|channel| (channel.volts, channel.milliamps))
                        .collect();
                    oximesh_node::sensors::store_power(&pairs);
                }
                Err(error) => crate::logln!("sensors: power read failed: {error:?}"),
            }
            oximesh_node::sensors::wait_for_next_reading(interval).await;
        }
    }
}

#[allow(dead_code)]
fn _device_type_check(_: Device) {}
