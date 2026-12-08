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

/// Assumed shunt resistor for an attached INA219/INA260.
///
/// A future board manifest will carry this per board; 0.1 ohm is the common
/// breakout default and is only used for the power telemetry estimate.
#[cfg(feature = "module-power-telemetry")]
const SHUNT_MICRO_OHM: i32 = 100_000;

/// Runs all enabled sensor loops.
#[embassy_executor::task]
pub async fn run(bus: &'static SharedI2c) {
    #[cfg(all(
        feature = "module-environment-telemetry",
        feature = "module-power-telemetry"
    ))]
    {
        embassy_futures::join::join(environment_loop(bus), power_loop(bus)).await;
    }
    #[cfg(all(
        feature = "module-environment-telemetry",
        not(feature = "module-power-telemetry")
    ))]
    {
        environment_loop(bus).await;
    }
    #[cfg(all(
        feature = "module-power-telemetry",
        not(feature = "module-environment-telemetry")
    ))]
    {
        power_loop(bus).await;
    }
}

#[cfg(feature = "module-environment-telemetry")]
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
        Timer::after(Duration::from_secs(u64::from(interval.max(30)))).await;
    }
}

#[cfg(feature = "module-power-telemetry")]
async fn power_loop(bus: &'static SharedI2c) -> ! {
    use ina219::address::Address;
    use ina219::SyncIna219;

    loop {
        let Ok(mut sensor) = SyncIna219::new(CriticalSectionDevice::new(bus), Address::default())
        else {
            Timer::after(Duration::from_secs(60)).await;
            continue;
        };

        loop {
            let interval = state::power_interval_secs();
            if interval == 0 || !state::power_measurement_enabled() {
                Timer::after(Duration::from_secs(30)).await;
                continue;
            }
            if let (Ok(bus_voltage), Ok(shunt)) = (sensor.bus_voltage(), sensor.shunt_voltage()) {
                let current = shunt.shunt_voltage_uv() as f32 / SHUNT_MICRO_OHM as f32;
                state::update_power_metrics(|metrics| {
                    metrics
                        .set_ch1_voltage(f32::from(bus_voltage.voltage_mv()) / 1000.0)
                        .set_ch1_current(current);
                });
            }
            Timer::after(Duration::from_secs(u64::from(interval.max(30)))).await;
        }
    }
}

#[allow(dead_code)]
fn _device_type_check(_: Device) {}
