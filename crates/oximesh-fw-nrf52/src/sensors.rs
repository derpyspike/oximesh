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
#[cfg(feature = "module-environment-telemetry")]
#[embassy_executor::task]
pub async fn spa06_task() {
    use embassy_time::{Duration, Timer};

    let sensor = loop {
        if let Some(sensor) = find_spa06().await {
            break sensor;
        }
        crate::logln!("sensors: no SPA06 found");
        Timer::after(Duration::from_secs(60)).await;
    };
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
        Timer::after(Duration::from_secs(u64::from(interval.max(30)))).await;
    }
}

/// Finds and starts the SPA06 (C++ `SPA06Sensor::initDevice`).
#[cfg(feature = "module-environment-telemetry")]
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
