// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The I2C bus with the sensors: a board's own sensor bus (`[[i2c]] name =
//! "sensors"`), or the screen's bus in an image with a sensor driver. The
//! Mesh-Tracker X1 has the DRV2605 vibration motor driver and the SPA06
//! there, as C++ Nexus (`HAS_DRV2605`, `HAS_SPA06`); a ProMicro what its
//! owner wired (BME280/BMP280, INA219/INA226/INA3221).
//!
//! The bus is shared by the screen, the notification module and the sensor
//! tasks, all on the one executor: a user takes it for one blocking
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

/// Longer than any transfer here, and than a flash page erase, which stops
/// the CPU for 85 ms.
const BUS_TIMEOUT: embassy_time::Duration = embassy_time::Duration::from_millis(200);

/// The shared bus for `embedded-hal` drivers: each transaction borrows it.
/// A device that holds the lines must not stop the node: after
/// [`BUS_TIMEOUT`] the bus is switched off until the next boot.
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
        use embassy_nrf::twim::Error;
        use embedded_hal::i2c::ErrorKind;
        match with_bus(|bus| bus.blocking_transaction_timeout(address, operations, BUS_TIMEOUT)) {
            Some(Ok(())) => Ok(()),
            Some(Err(Error::Timeout)) => {
                // Dropped, not only stopped: the peripheral may still hold
                // a pointer to this transfer's buffer.
                drop(critical_section::with(|cs| {
                    BUS.borrow(cs).borrow_mut().take()
                }));
                oximesh_node::faults::report(
                    oximesh_node::faults::Subsystem::Display,
                    oximesh_node::faults::Health::Degraded,
                    format_args!("I2C bus stuck, off until reboot"),
                );
                Err(ErrorKind::Bus)
            }
            _ => Err(ErrorKind::Other),
        }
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
        if let Some(sensor) = oximesh_i2c::bmx280::Bmx280::find(&mut SensorBus) {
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
    use oximesh_node::sensors::{wait_for_next_reading, Reader, OFF_SECS};
    crate::logln!("sensors: SPA06 started");
    // Two conversions at 1 Hz before the first reading: read at once, the
    // results are still 0 (Jenny's X1 sent 136.5 °C and 832 hPa, the
    // coefficients alone, and the next reading was 12 h later).
    Timer::after(Duration::from_secs(2)).await;
    loop {
        let mut pause = OFF_SECS;
        if crate::state::environment_measurement_enabled() {
            pause = crate::state::environment_interval_secs().max(30);
            match with_bus(|bus| sensor.read(bus)) {
                Some(Ok(Some((temperature, pressure)))) => {
                    oximesh_node::sensors::store_climate(temperature, pressure, None);
                }
                // No measurement yet: try again soon, not an interval later.
                Some(Ok(None)) => pause = 2,
                _ => crate::logln!("sensors: SPA06 read failed"),
            }
        }
        wait_for_next_reading(Reader::Climate, pause).await;
    }
}

/// Reads the BME280/BMP280 (C++ `BME280Sensor`, `BMP280Sensor`) on the
/// telemetry interval, as the ESP32-S3 sensor task.
#[cfg(feature = "sensor-bme280")]
async fn bme280_loop(sensor: oximesh_i2c::bmx280::Bmx280) -> ! {
    use embassy_time::{Duration, Timer};
    use oximesh_node::sensors::{wait_for_next_reading, Reader, OFF_SECS};
    loop {
        if !crate::state::environment_measurement_enabled() {
            wait_for_next_reading(Reader::Climate, OFF_SECS).await;
            continue;
        }
        let started = sensor.start(&mut SensorBus);
        Timer::after(Duration::from_millis(oximesh_i2c::bmx280::MEASURE_MS)).await;
        match started.and_then(|()| sensor.read(&mut SensorBus)) {
            Ok(Some(reading)) => oximesh_node::sensors::store_climate(
                reading.temperature,
                reading.pressure,
                reading.humidity,
            ),
            _ => crate::logln!("sensors: BME280 read failed"),
        }
        wait_for_next_reading(
            Reader::Climate,
            crate::state::environment_interval_secs().max(30),
        )
        .await;
    }
}

/// Power telemetry from an INA219, INA226 or INA3221 on the sensor bus
/// (C++'s `INA*Sensor`), probed at C++'s addresses.
#[cfg(feature = "sensor-ina")]
#[embassy_executor::task]
pub async fn power_task() {
    use embassy_time::{Duration, Timer};
    use oximesh_i2c::ina;
    use oximesh_node::sensors::{wait_for_next_reading, Reader, OFF_SECS};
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
            let Some(interval) = oximesh_node::sensors::power_monitor_interval() else {
                wait_for_next_reading(Reader::Power, OFF_SECS).await;
                continue;
            };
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
            wait_for_next_reading(Reader::Power, interval).await;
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
