// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! CayenneLPP payloads (C++ `JenWANPayload`). TTN's own decoder does not know
//! all the types: `docs/oxiwan-decoder.js` does.

use heapless::Vec;
use oximesh_proto::meshtastic::{DeviceMetrics, EnvironmentMetrics, Position, PowerMetrics};

/// The most a payload of ours takes: all sources together are about 75 bytes.
pub const PAYLOAD_MAX: usize = 96;
/// One uplink. The slowest data rates carry 51 bytes.
pub type Payload = Vec<u8, PAYLOAD_MAX>;

const ANALOG: u8 = 0x02;
const GENERIC: u8 = 0x64;
const GPS: u8 = 0x88;
const TEMPERATURE: u8 = 0x67;
const HUMIDITY: u8 = 0x68;
const BAROMETER: u8 = 0x73;
const VOLTAGE: u8 = 0x74;
const CURRENT: u8 = 0x75;
const PERCENTAGE: u8 = 0x78;

const POSITION_CHANNEL: u8 = 1;
const DEVICE_CHANNEL: u8 = 2;
const ENVIRONMENT_CHANNEL: u8 = 3;
const POWER_CHANNEL: u8 = 4;
// C++ has the power bank on 5 to 11.
const NOISE_CHANNEL: u8 = 12;
const WIFI_CHANNEL: u8 = 13;
const BUSY_CHANNEL: u8 = 14;
const AIRTIME_CHANNEL: u8 = 15;
const BAD_CHANNEL: u8 = 16;
const MEMORY_CHANNEL: u8 = 17;

/// How the mesh radio and the node are doing. CayenneLPP has no type for
/// most of it: they are analog inputs, signed and in steps of 0.01.
#[derive(Clone, Copy, Debug, Default)]
pub struct Health {
    /// Noise on the mesh channel, dBm.
    pub noise_dbm: Option<i32>,
    pub wifi_dbm: Option<i8>,
    /// Airtime heard and sent, percent.
    pub channel_use: Option<f32>,
    pub airtime: Option<f32>,
    /// Frames received damaged since the last report, percent.
    pub bad: Option<f32>,
    pub free_heap: usize,
    pub uptime_s: u32,
}

/// Collects records up to `budget` bytes; one that does not fit is left out.
pub struct Writer {
    payload: Payload,
    budget: usize,
}

impl Writer {
    pub fn new(budget: usize) -> Self {
        Self {
            payload: Payload::new(),
            budget: budget.min(PAYLOAD_MAX),
        }
    }

    pub fn finish(self) -> Payload {
        self.payload
    }

    fn add(&mut self, channel: u8, kind: u8, data: &[u8]) {
        if self.payload.len() + 2 + data.len() <= self.budget {
            let _ = self.payload.extend_from_slice(&[channel, kind]);
            let _ = self.payload.extend_from_slice(data);
        }
    }

    /// `value` in steps of 1/`scale`; `as` stops at the ends of the range.
    fn add_u16(&mut self, channel: u8, kind: u8, value: f32, scale: f32) {
        let steps = (value * scale + 0.5) as u16;
        self.add(channel, kind, &steps.to_be_bytes());
    }

    pub fn position(&mut self, position: &Position) {
        let (Some(&latitude), Some(&longitude)) = (position.latitude_i(), position.longitude_i())
        else {
            return;
        };
        let altitude = position.altitude().copied().unwrap_or(0);
        let altitude = altitude.saturating_mul(100).clamp(-0x80_0000, 0x7F_FFFF);
        let mut data = [0; 9];
        // 0.0001 degree, as 24-bit numbers.
        data[..3].copy_from_slice(&(latitude / 1000).to_be_bytes()[1..]);
        data[3..6].copy_from_slice(&(longitude / 1000).to_be_bytes()[1..]);
        // 0.01 m in 24 bits as well. C++ writes 16 bits and the accuracy, which
        // ends at 327 m and which no decoder reads that way.
        data[6..].copy_from_slice(&altitude.to_be_bytes()[1..]);
        self.add(POSITION_CHANNEL, GPS, &data);
    }

    /// The node itself: battery, and the chip's temperature in tenths.
    pub fn device(&mut self, metrics: &DeviceMetrics, chip_tenths: Option<i16>) {
        if let Some(&level) = metrics.battery_level().filter(|&&level| level <= 100) {
            self.add(DEVICE_CHANNEL, PERCENTAGE, &[level as u8]);
        }
        if let Some(&volts) = metrics.voltage().filter(|&&volts| volts > 0.0) {
            self.add_u16(DEVICE_CHANNEL, VOLTAGE, volts, 100.0);
        }
        if let Some(tenths) = chip_tenths {
            self.add(DEVICE_CHANNEL, TEMPERATURE, &tenths.to_be_bytes());
        }
    }

    pub fn environment(&mut self, metrics: &EnvironmentMetrics) {
        if let Some(&celsius) = metrics.temperature() {
            let half = if celsius < 0.0 { -0.5 } else { 0.5 };
            let tenths = (celsius * 10.0 + half) as i16;
            self.add(ENVIRONMENT_CHANNEL, TEMPERATURE, &tenths.to_be_bytes());
        }
        if let Some(&percent) = metrics.relative_humidity() {
            self.add(
                ENVIRONMENT_CHANNEL,
                HUMIDITY,
                &[(percent * 2.0 + 0.5) as u8],
            );
        }
        if let Some(&pressure) = metrics.barometric_pressure() {
            self.add_u16(ENVIRONMENT_CHANNEL, BAROMETER, pressure, 10.0);
        }
    }

    pub fn health(&mut self, health: &Health) {
        let values = [
            (NOISE_CHANNEL, health.noise_dbm.map(|dbm| dbm as f32)),
            (WIFI_CHANNEL, health.wifi_dbm.map(f32::from)),
            (BUSY_CHANNEL, health.channel_use),
            (AIRTIME_CHANNEL, health.airtime),
            (BAD_CHANNEL, health.bad),
            (MEMORY_CHANNEL, Some(health.free_heap as f32 / 1024.0)),
        ];
        for (channel, value) in values {
            if let Some(value) = value {
                let half = if value < 0.0 { -0.5 } else { 0.5 };
                let steps = (value * 100.0 + half) as i16;
                self.add(channel, ANALOG, &steps.to_be_bytes());
            }
        }
        self.add(NOISE_CHANNEL, GENERIC, &health.uptime_s.to_be_bytes());
    }

    pub fn power(&mut self, metrics: &PowerMetrics) {
        if let Some(&volts) = metrics.ch1_voltage() {
            self.add_u16(POWER_CHANNEL, VOLTAGE, volts, 100.0);
        }
        if let Some(&milliamps) = metrics.ch1_current() {
            self.add_u16(POWER_CHANNEL, CURRENT, milliamps, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_have_the_bytes_of_cayenne() {
        let mut writer = Writer::new(51);
        let mut position = Position::default();
        position
            .set_latitude_i(404_168_000)
            .set_longitude_i(-37_038_000)
            .set_altitude(650);
        writer.position(&position);
        let mut device = DeviceMetrics::default();
        device.set_battery_level(87).set_voltage(3.92);
        writer.device(&device, Some(305));
        let mut environment = EnvironmentMetrics::default();
        environment
            .set_temperature(-4.1)
            .set_relative_humidity(55.5)
            .set_barometric_pressure(1013.2);
        writer.environment(&environment);
        assert_eq!(
            writer.finish(),
            [
                1, 0x88, 0x06, 0x2A, 0xC8, 0xFF, 0x6F, 0x52, 0x00, 0xFD, 0xE8, // GPS
                2, 0x78, 87, 2, 0x74, 0x01, 0x88, // battery
                2, 0x67, 0x01, 0x31, // chip
                3, 0x67, 0xFF, 0xD7, 3, 0x68, 111, 3, 0x73, 0x27, 0x94 // weather
            ]
        );
    }

    #[test]
    fn current_goes_out_in_milliamps() {
        let mut writer = Writer::new(51);
        let mut power = PowerMetrics::default();
        power.set_ch1_voltage(5.12).set_ch1_current(1234.0);
        writer.power(&power);
        assert_eq!(writer.finish(), [4, 0x74, 0x02, 0x00, 4, 0x75, 0x04, 0xD2]);
    }

    #[test]
    fn health_is_signed_hundredths() {
        let mut writer = Writer::new(51);
        writer.health(&Health {
            noise_dbm: Some(-117),
            wifi_dbm: Some(-61),
            channel_use: Some(12.34),
            airtime: Some(0.05),
            bad: None,
            free_heap: 37_478,
            uptime_s: 93_200,
        });
        assert_eq!(
            writer.finish(),
            [
                12, 2, 0xD2, 0x4C, 13, 2, 0xE8, 0x2C, 14, 2, 0x04, 0xD2, 15, 2, 0, 5, // radio
                17, 2, 0x0E, 0x4C, 12, 0x64, 0, 1, 0x6C, 0x10 // memory, uptime
            ]
        );
    }

    #[test]
    fn what_does_not_fit_stays_out() {
        let mut writer = Writer::new(5);
        let mut device = DeviceMetrics::default();
        // 101 means "on external power".
        device.set_battery_level(101).set_voltage(4.2);
        writer.device(&device, None);
        writer.device(&device, None);
        assert_eq!(writer.finish(), [2, 0x74, 0x01, 0xA4]);
    }
}
