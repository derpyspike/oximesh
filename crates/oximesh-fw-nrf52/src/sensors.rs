// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The sensor I2C bus of boards whose manifest has `[[i2c]] name =
//! "sensors"` (the Mesh-Tracker X1): the DRV2605 vibration motor driver and
//! the SPA06 temperature and barometric pressure sensor, as C++ Nexus runs
//! them there (`HAS_DRV2605`, `HAS_SPA06`).
//!
//! The bus is shared by the notification module (radio task) and the
//! SPA06 task, both on the one executor: a user takes it for one blocking
//! transfer and puts it back, never across an `await`.

use core::cell::RefCell;

use embassy_nrf::twim::Twim;
use oximesh_i2c::drv2605;

static BUS: critical_section::Mutex<RefCell<Option<Twim<'static>>>> =
    critical_section::Mutex::new(RefCell::new(None));

/// Hands the bus over at boot.
pub fn install(bus: Twim<'static>) {
    critical_section::with(|cs| *BUS.borrow(cs).borrow_mut() = Some(bus));
}

/// Runs `f` with the bus, taken out for the call so no lock is held during
/// the transfer. `None` when there is no bus (or another user has it,
/// which one executor without an `await` inside cannot produce).
pub fn with_bus<R>(f: impl FnOnce(&mut Twim<'static>) -> R) -> Option<R> {
    let mut bus = critical_section::with(|cs| BUS.borrow(cs).borrow_mut().take())?;
    let result = f(&mut bus);
    critical_section::with(|cs| *BUS.borrow(cs).borrow_mut() = Some(bus));
    Some(result)
}

/// Sets the DRV2605 up as C++ `main.cpp` (its power pin is already high);
/// false when it does not answer.
pub fn init_vibration() -> bool {
    with_bus(|bus| drv2605::init_lra(bus).is_ok()).unwrap_or(false)
}

/// The vibration motor as the notification module's output 1 (C++
/// `setExternalState(1, ...)`). The module decides when it may run, from
/// its live config.
pub struct Vibration;

impl oximesh_module::NotificationOutput for Vibration {
    fn set(&mut self, on: bool) {
        with_bus(|bus| {
            let _ = if on {
                drv2605::go(bus)
            } else {
                drv2605::stop(bus)
            };
        });
    }

    fn alert(&mut self) {
        with_bus(|bus| {
            let _ = drv2605::alert(bus);
        });
    }
}

/// The SPA06 into environment telemetry: found once (both addresses),
/// configured as C++, then read at the module's interval as the ESP32
/// sensor task does. A missing sensor is looked for again every minute.
/// The sensor bus for `embedded-hal` drivers: each transaction borrows the
/// shared bus ([`with_bus`]).
pub struct SensorBus;

impl embedded_hal::i2c::ErrorType for SensorBus {
    type Error = embedded_hal::i2c::ErrorKind;
}

impl embedded_hal::i2c::I2c for SensorBus {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [embedded_hal::i2c::Operation<'_>],
    ) -> Result<(), Self::Error> {
        with_bus(|bus| embedded_hal::i2c::I2c::transaction(bus, address, operations))
            .unwrap_or(Ok(()))
            .map_err(|_| embedded_hal::i2c::ErrorKind::Other)
    }
}

/// Environment telemetry from the sensor the bus has, among those this
/// image supports (`sensor-spa06`, `sensor-bme280`), probed as C++ does.
#[cfg(any(feature = "sensor-spa06", feature = "sensor-bme280"))]
#[embassy_executor::task]
pub async fn environment_task() {
    use embassy_time::{Duration, Timer};

    loop {
        #[cfg(feature = "sensor-spa06")]
        if let Some(sensor) = find_spa06().await {
            spa06_loop(sensor).await;
        }
        #[cfg(feature = "sensor-bme280")]
        if let Some(sensor) = find_bme280() {
            crate::logln!("sensors: BME280/BMP280 started");
            bme280_loop(sensor).await;
        }
        crate::logln!("sensors: no environment sensor found");
        Timer::after(Duration::from_secs(60)).await;
    }
}

/// Reads the SPA06 on the telemetry interval.
#[cfg(feature = "sensor-spa06")]
async fn spa06_loop(sensor: oximesh_i2c::spa06::Spa06) -> ! {
    use embassy_time::{Duration, Timer};
    crate::logln!("sensors: SPA06 started");
    // Two conversions at 1 Hz before the first reading: read at once, the
    // results are still 0 (Jenny's X1 sent 136.5 °C and 832 hPa, the
    // coefficients alone, and the next reading was 12 h later).
    Timer::after(Duration::from_secs(2)).await;
    loop {
        let interval = crate::state::environment_interval_secs();
        if interval == 0 || !crate::state::environment_measurement_enabled() {
            Timer::after(Duration::from_secs(30)).await;
            continue;
        }
        match with_bus(|bus| sensor.read(bus)) {
            Some(Ok(Some((temperature, pressure)))) => {
                crate::state::update_environment(|metrics| {
                    metrics
                        .set_temperature(temperature)
                        .set_barometric_pressure(pressure);
                });
            }
            Some(Ok(None)) => {
                // No measurement yet: try again soon, not an interval later.
                Timer::after(Duration::from_secs(2)).await;
                continue;
            }
            _ => crate::logln!("sensors: SPA06 read failed"),
        }
        oximesh_node::sensors::wait_for_next_reading(interval).await;
    }
}

#[cfg(feature = "sensor-bme280")]
type Bme280 = bme280::i2c::BME280<SensorBus>;

/// A BME280/BMP280 at 0x76, else 0x77 (C++ `BME280Sensor`, `BMP280Sensor`).
#[cfg(feature = "sensor-bme280")]
fn find_bme280() -> Option<Bme280> {
    let mut delay = embassy_time::Delay;
    let mut primary = bme280::i2c::BME280::new_primary(SensorBus);
    if primary.init(&mut delay).is_ok() {
        return Some(primary);
    }
    let mut secondary = bme280::i2c::BME280::new_secondary(SensorBus);
    secondary.init(&mut delay).is_ok().then_some(secondary)
}

/// Reads the BME280/BMP280 on the telemetry interval (humidity only from a
/// BME280), as the ESP32-S3 sensor task.
#[cfg(feature = "sensor-bme280")]
async fn bme280_loop(mut sensor: Bme280) -> ! {
    use embassy_time::{Duration, Timer};
    let mut delay = embassy_time::Delay;
    loop {
        let interval = crate::state::environment_interval_secs();
        if interval == 0 || !crate::state::environment_measurement_enabled() {
            Timer::after(Duration::from_secs(30)).await;
            continue;
        }
        match sensor.measure(&mut delay) {
            Ok(measurements) => crate::state::update_environment(|metrics| {
                metrics
                    .set_temperature(measurements.temperature)
                    .set_barometric_pressure(measurements.pressure / 100.0);
                if measurements.humidity > 0.0 {
                    metrics.set_relative_humidity(measurements.humidity);
                }
            }),
            Err(_) => crate::logln!("sensors: BME280 read failed"),
        }
        oximesh_node::sensors::wait_for_next_reading(interval).await;
    }
}

/// Power telemetry from an INA219, INA226 or INA3221 on the sensor bus
/// (C++'s `INA*Sensor`), probed at C++'s addresses.
#[cfg(feature = "sensor-ina")]
#[embassy_executor::task]
pub async fn power_task() {
    use embassy_time::{Duration, Timer};
    use oximesh_i2c::ina;
    let mut bus = SensorBus;
    loop {
        let found = ina::ADDRESSES
            .into_iter()
            .chain([ina::INA3221_ADDRESS])
            .find_map(|address| ina::detect(&mut bus, address).map(|kind| (kind, address)));
        let Some((kind, address)) = found else {
            Timer::after(Duration::from_secs(60)).await;
            continue;
        };
        crate::logln!("sensors: {:?} at 0x{:02X}", kind, address);
        loop {
            let interval = crate::state::power_interval_secs();
            if interval == 0 || !crate::state::power_measurement_enabled() {
                Timer::after(Duration::from_secs(30)).await;
                continue;
            }
            match ina::read(&mut bus, kind, address) {
                Ok(channels) => {
                    let pairs: heapless::Vec<(f32, f32), 3> = channels
                        .iter()
                        .map(|channel| (channel.volts, channel.milliamps))
                        .collect();
                    oximesh_node::sensors::store_power(&pairs);
                }
                Err(_) => crate::logln!("sensors: power read failed"),
            }
            oximesh_node::sensors::wait_for_next_reading(interval).await;
        }
    }
}

/// Finds and starts the SPA06 (C++ `SPA06Sensor::initDevice`).
#[cfg(feature = "sensor-spa06")]
async fn find_spa06() -> Option<oximesh_i2c::spa06::Spa06> {
    use embassy_time::{Duration, Timer};
    use oximesh_i2c::spa06::{self, Spa06};

    let address = with_bus(|bus| {
        spa06::ADDRESSES
            .into_iter()
            .find(|&address| spa06::is_present(bus, address))
    })??;
    with_bus(|bus| spa06::reset(bus, address))?.ok()?;
    // C++ (Adafruit `_init`): 10 ms, then poll every 10 ms until the
    // coefficients and the sensor are ready; here for at most 1 s.
    for _ in 0..100 {
        Timer::after(Duration::from_millis(10)).await;
        if with_bus(|bus| spa06::ready(bus, address))? {
            return with_bus(|bus| Spa06::start(bus, address))?.ok();
        }
    }
    None
}
