// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Sensor readings into the node's telemetry, shared by the chips' sensor
//! tasks.

use core::sync::atomic::{AtomicU8, Ordering};

use embassy_futures::select::{select, Either};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};

/// The tasks that read something on a timer.
#[derive(Clone, Copy)]
pub enum Reader {
    /// The battery voltage.
    Battery,
    /// Temperature, pressure, humidity.
    Climate,
    /// An INA power monitor.
    Power,
}

static WAKE: [Signal<CriticalSectionRawMutex, ()>; 3] = [const { Signal::new() }; 3];
/// The readers this node has, one bit each: those that waited once.
static PRESENT: AtomicU8 = AtomicU8::new(0);
/// The readers asked for a reading that are not back in [`wait`] yet.
static ASKED: AtomicU8 = AtomicU8::new(0);

/// A reader's pause between readings; true when it was cut short because
/// somebody wants a reading now. Every pause of a reader goes through here:
/// coming back is what says that the reading is done.
pub async fn wait(reader: Reader, pause: Duration) -> bool {
    if came_back(reader) {
        crate::nexus::deferred::readings_done();
    }
    let woken = select(Timer::after(pause), WAKE[reader as usize].wait()).await;
    matches!(woken, Either::Second(()))
}

/// Notes that `reader` is done; true when it was the last one asked.
fn came_back(reader: Reader) -> bool {
    let bit = 1 << reader as u8;
    PRESENT.fetch_or(bit, Ordering::Relaxed);
    ASKED.fetch_and(!bit, Ordering::Relaxed) == bit
}

/// Whether the node has anything to read.
pub fn present() -> bool {
    PRESENT.load(Ordering::Relaxed) != 0
}

/// Asks every reader for a reading now.
pub fn ask() {
    let present = PRESENT.load(Ordering::Relaxed);
    ASKED.fetch_or(present, Ordering::Relaxed);
    for (index, wake) in WAKE.iter().enumerate() {
        if present & 1 << index != 0 {
            wake.signal(());
        }
    }
}

/// Whether every reader that was asked is done.
pub fn done() -> bool {
    ASKED.load(Ordering::Relaxed) == 0
}

/// Reads every sensor now; gives up on a slow one after a second.
pub async fn refresh() {
    ask();
    for _ in 0..100 {
        if done() {
            return;
        }
        Timer::after(Duration::from_millis(10)).await;
    }
}

/// Seconds until a sensor whose telemetry is off looks again.
pub const OFF_SECS: u32 = 30;

/// Waits until a sensor is read again: the telemetry interval, a minute
/// while a phone is connected (it gets a fresh reading every minute), or
/// when somebody asks.
pub async fn wait_for_next_reading(reader: Reader, interval_secs: u32) {
    let mut left = interval_secs;
    while left > 0 {
        let step = left.min(60);
        if wait(reader, Duration::from_secs(u64::from(step))).await
            || crate::state::phone_streaming()
        {
            return;
        }
        left -= step;
    }
}

/// A temperature (°C), pressure (hPa) and maybe humidity (percent) reading.
pub fn store_climate(temperature: f32, pressure: f32, humidity: Option<f32>) {
    crate::state::update_environment(|metrics| {
        metrics
            .set_temperature(temperature)
            .set_barometric_pressure(pressure);
        if let Some(humidity) = humidity {
            metrics.set_relative_humidity(humidity);
        }
    });
}

/// Seconds between readings of a power monitor, `None` while nobody wants
/// them. As C++, it feeds the power and the environment telemetry, each with
/// its own switch and interval.
pub fn power_monitor_interval() -> Option<u32> {
    let power = crate::state::power_measurement_enabled().then(crate::state::power_interval_secs);
    let environment = crate::state::environment_measurement_enabled()
        .then(crate::state::environment_interval_secs);
    power
        .into_iter()
        .chain(environment)
        .min()
        .map(|secs| secs.max(30))
}

/// C++ `INA*Sensor`, channels given as (volts, milliamps): channel n as the
/// power telemetry's `ch<n>_voltage` / `ch<n>_current`, and channel 1 as the
/// environment telemetry's voltage and current.
pub fn store_power(channels: &[(f32, f32)]) {
    if crate::state::environment_measurement_enabled() {
        if let Some(&(volts, milliamps)) = channels.first() {
            crate::state::update_environment(|metrics| {
                metrics.set_voltage(volts).set_current(milliamps);
            });
        }
    }
    if !crate::state::power_measurement_enabled() {
        return;
    }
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The readers are the same for all tests: one test at a time.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Takes the sensors away again.
    pub(crate) struct Sensors(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Drop for Sensors {
        fn drop(&mut self) {
            PRESENT.store(0, Ordering::Relaxed);
            ASKED.store(0, Ordering::Relaxed);
        }
    }

    pub(crate) fn with_climate_sensor() -> Sensors {
        let guard = ONE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        came_back(Reader::Climate);
        Sensors(guard)
    }

    #[cfg_attr(not(feature = "jenwan"), allow(dead_code))]
    pub(crate) fn climate_is_read() {
        came_back(Reader::Climate);
    }

    #[test]
    fn a_reading_is_done_when_the_last_reader_is_back() {
        let _node = with_climate_sensor();
        assert!(!came_back(Reader::Climate), "nobody asked");
        assert!(!came_back(Reader::Battery));
        ask();
        assert!(WAKE[Reader::Climate as usize].signaled());
        assert!(WAKE[Reader::Battery as usize].signaled());
        assert!(!WAKE[Reader::Power as usize].signaled(), "not on this node");
        assert!(!came_back(Reader::Climate));
        assert!(came_back(Reader::Battery));
        assert!(!came_back(Reader::Battery), "once");
    }
}
