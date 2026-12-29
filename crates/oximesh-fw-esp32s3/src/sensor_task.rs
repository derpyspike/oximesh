// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Optional I2C sensor polling.
//!
//! On the board's `sensors` bus where it has one (Heltec V4), else on the
//! display's, shared through a critical-section device. Sensors are probed on their common addresses; a missing sensor is a
//! normal configuration and never blocks the radio or phone tasks.

use embassy_time::{Duration, Timer};
use embedded_hal_bus::i2c::CriticalSectionDevice;
use esp_hal::i2c::master::I2c;
use esp_hal::Blocking;
use oximesh_node::sensors::{wait_for_next_reading, Reader, OFF_SECS};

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
    use oximesh_i2c::bmx280::{Bmx280, MEASURE_MS};

    let mut device = CriticalSectionDevice::new(bus);
    let sensor = loop {
        if let Some(sensor) = Bmx280::find(&mut device) {
            break sensor;
        }
        crate::logln!("sensors: no BME280/BMP280 found");
        Timer::after(Duration::from_secs(60)).await;
    };

    loop {
        if !state::environment_measurement_enabled() {
            wait_for_next_reading(Reader::Climate, OFF_SECS).await;
            continue;
        }
        let started = sensor.start(&mut device);
        Timer::after(Duration::from_millis(MEASURE_MS)).await;
        match started.and_then(|()| sensor.read(&mut device)) {
            Ok(Some(reading)) => oximesh_node::sensors::store_climate(
                reading.temperature,
                reading.pressure,
                reading.humidity,
            ),
            _ => crate::logln!("sensors: environment read failed"),
        }
        wait_for_next_reading(Reader::Climate, state::environment_interval_secs().max(30)).await;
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
            let Some(interval) = oximesh_node::sensors::power_monitor_interval() else {
                wait_for_next_reading(Reader::Power, OFF_SECS).await;
                continue;
            };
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
            wait_for_next_reading(Reader::Power, interval).await;
        }
    }
}

#[allow(dead_code)]
fn _device_type_check(_: Device) {}
