// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Our own position on the air, as C++ 2.8 `PositionModule` and
//! `PositionPrecision`.
//!
//! - **Precision per channel.** A channel shares positions only when its
//!   `module_settings.position_precision` is set (no module settings: 0,
//!   "fail closed"); a channel anyone can decrypt (no key, a one-byte key,
//!   the default key) gets at most 15 bits. Everything we send ourselves is
//!   cut to the precision of the channel it goes out on; at 0 the
//!   coordinates are left out.
//! - **Broadcasts** go on the first channel that shares positions, every
//!   `position_broadcast_secs` (default 1 h, 12 h for routers), held to a
//!   6 h 6 min floor while the position stays in the same precision cell,
//!   and early when smart broadcast sees a move of at least
//!   `broadcast_smart_minimum_distance` (100 m) after
//!   `broadcast_smart_minimum_interval_secs` (5 min).
//! - **The phone** gets our own position at full precision every minute,
//!   never on the air.
//!
//! Not ported: C++'s interval scaling by the number of online nodes and per
//! region, and the tracker's sleep after a send.

use oximesh_proto::meshtastic::{Channel, Channel_, Config_::DeviceConfig_::Role, Position};

/// C++ `MAX_POSITION_PRECISION_PUBLIC_KEY`.
pub const MAX_PRECISION_PUBLIC_KEY: u32 = 15;
/// C++ `default_position_stationary_broadcast_secs`: the traffic-management
/// window for identical positions (6 h) plus one tick (6 min).
pub const STATIONARY_FLOOR_MS: u32 = (6 * 60 * 60 + 6 * 60) * 1000;
/// C++ `sendToPhoneIntervalMs`.
pub const PHONE_INTERVAL_MS: u32 = 60 * 1000;
/// C++ smart broadcast defaults.
const SMART_MIN_DISTANCE_M: u32 = 100;
const SMART_MIN_INTERVAL_SECS: u32 = 5 * 60;

/// C++ `defaultpsk` (the first 15 bytes name the public family).
const DEFAULT_PSK: [u8; 16] = oximesh_mesh::channel::DEFAULT_PSK;

/// C++ `channelFileUsesPublicKey`: anyone can decrypt this channel.
pub fn uses_public_key(channels: &[Channel], index: usize) -> bool {
    let Some(channel) = channels.get(index) else {
        return false;
    };
    let Some(settings) = channel.settings() else {
        return false;
    };
    if channel.role == Channel_::Role::Disabled {
        return false;
    }
    match settings.psk.len() {
        // Unset: a secondary channel inherits the primary's key; a primary
        // without one is unencrypted.
        0 if channel.role == Channel_::Role::Secondary => channels
            .iter()
            .position(|other| other.role == Channel_::Role::Primary)
            .is_none_or(|primary| primary == index || uses_public_key(channels, primary)),
        0 | 1 => true,
        16 => settings.psk[..15] == DEFAULT_PSK[..15],
        _ => false,
    }
}

/// C++ `getPositionPrecisionForChannel(channel)`: the configured precision,
/// 0 without module settings.
pub fn configured_precision(channel: &Channel) -> u32 {
    channel
        .settings()
        .and_then(|settings| settings.module_settings())
        .map_or(0, |module| module.position_precision)
}

/// C++ `getPositionPrecisionForChannel(index)`: what goes on the air on this
/// channel (0: no position at all).
pub fn precision_for_channel(channels: &[Channel], index: usize) -> u32 {
    let Some(channel) = channels.get(index) else {
        return 0;
    };
    if channel.role == Channel_::Role::Disabled {
        return 0;
    }
    let precision = configured_precision(channel);
    if precision > MAX_PRECISION_PUBLIC_KEY && uses_public_key(channels, index) {
        MAX_PRECISION_PUBLIC_KEY
    } else {
        precision
    }
}

/// C++ `findPositionChannel`: the first channel that shares positions.
pub fn position_channel(channels: &[Channel]) -> Option<usize> {
    (0..channels.len()).find(|&index| precision_for_channel(channels, index) != 0)
}

/// C++ `truncateCoordinate`: the top `precision` bits, then the middle of
/// that cell.
pub fn truncate(coordinate: i32, precision: u32) -> i32 {
    if precision == 0 || precision >= 32 {
        return coordinate;
    }
    let bits = coordinate as u32 & (u32::MAX << (32 - precision));
    bits.wrapping_add(1 << (31 - precision)) as i32
}

/// C++ `applyPositionPrecision`: cut to `precision` bits; at 0 nothing but
/// the time is left.
pub fn apply_precision(position: &mut Position, precision: u32) {
    if precision == 0 {
        *position = Position {
            time: position.time,
            ..Position::default()
        };
        return;
    }
    let precision = precision.min(32);
    position.precision_bits = precision;
    if precision < 32 {
        let latitude = truncate(position.latitude_i, precision);
        let longitude = truncate(position.longitude_i, precision);
        position.set_latitude_i(latitude);
        position.set_longitude_i(longitude);
    }
}

/// The altitude as a `PositionLite` keeps it, which has no presence flag:
/// 0 is "no altitude", so a real 0 m is stored as 1 m (Meshtastic 2.8.3).
pub fn lite_altitude(position: &Position) -> i32 {
    match position.altitude() {
        None => 0,
        Some(0) => 1,
        Some(&altitude) => altitude,
    }
}

/// C++ `positionWithinPrecisionCell`: both points truncate to the same cell
/// (never at 0 or full precision).
pub fn same_cell(a: (i32, i32), b: (i32, i32), precision: u32) -> bool {
    precision != 0
        && precision < 32
        && truncate(a.0, precision) == truncate(b.0, precision)
        && truncate(a.1, precision) == truncate(b.1, precision)
}

const EARTH_RADIUS_M: f32 = 6_366_000.0;

/// C++ `GeoCoord::latLongToMeter` (equirectangular, `cos_52` for the mean
/// latitude), as the squared angle between the points. In `f32` on the
/// coordinate differences (the nRF52's FPU is single precision; f64 is
/// soft-float).
fn squared_angle(a: (i32, i32), b: (i32, i32)) -> f32 {
    const TO_RAD: f32 = core::f32::consts::PI / 180.0 * 1e-7;
    const FULL_TURN: i64 = 3_600_000_000;
    let mean = (a.0 as f32 + b.0 as f32) / 2.0 * TO_RAD;
    let mut d_lon = i64::from(b.1) - i64::from(a.1);
    if d_lon > FULL_TURN / 2 {
        d_lon -= FULL_TURN;
    } else if d_lon < -FULL_TURN / 2 {
        d_lon += FULL_TURN;
    }
    let x2 = mean * mean;
    let cos = 0.999_993_3 + x2 * (-0.499_912_44 + x2 * (0.041_487_75 + -0.001_271_21 * x2));
    let x = d_lon as f32 * TO_RAD * cos;
    let y = (i64::from(b.0) - i64::from(a.0)) as f32 * TO_RAD;
    x * x + y * y
}

/// At least `meters` apart (compared squared: no `sqrt` here).
pub fn at_least_apart(a: (i32, i32), b: (i32, i32), meters: u32) -> bool {
    if a == b {
        return meters == 0;
    }
    let limit = meters as f32 / EARTH_RADIUS_M;
    squared_angle(a, b) >= limit * limit
}

/// The distance in whole meters.
#[cfg(feature = "module-waypoint")]
pub fn distance_m(a: (i32, i32), b: (i32, i32)) -> u32 {
    let squared = squared_angle(a, b) * EARTH_RADIUS_M * EARTH_RADIUS_M;
    (squared as u64).isqrt() as u32
}

/// A coordinate in degrees with six decimals, as C++ `%f` (rounded), without
/// float formatting.
pub fn write_degrees(out: &mut impl core::fmt::Write, value: i32) -> core::fmt::Result {
    let micro = (i64::from(value).abs() + 5) / 10;
    let sign = if value < 0 { "-" } else { "" };
    write!(out, "{sign}{}.{:06}", micro / 1_000_000, micro % 1_000_000)
}

/// C++ `applyPositionPrecision(packet, precision)`: a position payload cut
/// to `precision`; false when it does not decode (C++ drops the packet).
pub fn cut_data(data: &mut oximesh_proto::meshtastic::Data, precision: u32) -> bool {
    let Ok(mut position) = oximesh_mesh::payload::decode_position(data) else {
        return false;
    };
    apply_precision(&mut position, precision);
    oximesh_mesh::payload::encode_position(&position, data).is_ok()
}

/// C++ `centerOfCell` for smart broadcast: the coordinate as the precision
/// shows it (full precision unchanged).
fn as_sent(point: (i32, i32), precision: u32) -> (i32, i32) {
    (truncate(point.0, precision), truncate(point.1, precision))
}

/// The settings the scheduler needs, read fresh each tick.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// `position_broadcast_secs` resolved to milliseconds (default applied).
    pub interval_ms: u32,
    /// `fixed_position`.
    pub fixed: bool,
    /// The device role.
    pub role: Role,
    /// `position_broadcast_smart_enabled`.
    pub smart: bool,
    /// `broadcast_smart_minimum_distance`, metres (0: default).
    pub smart_distance_m: u32,
    /// `broadcast_smart_minimum_interval_secs` (0: default).
    pub smart_interval_secs: u32,
    /// On-air precision of the broadcast channel.
    pub precision: u32,
    /// Configured (unclamped) precision of that channel, for trackers.
    pub configured_precision: u32,
}

/// What to send now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Send {
    /// A broadcast on the position channel. It never asks for replies
    /// (Jenny, 2026-12-17): C++ sets `want_response` on the first one after
    /// boot, and then every node that hears it answers with its position.
    Broadcast,
}

/// C++ `PositionModule::runOnce` as a pure state machine.
#[derive(Debug, Default)]
pub struct Scheduler {
    last_send_ms: Option<u32>,
    last_sent: Option<(i32, i32)>,
    phone_ms: Option<u32>,
}

impl Scheduler {
    /// One tick (C++ every 5 s). `position` is ours (None without one), on
    /// a channel that shares positions; `util_ok` the channel-utilisation
    /// gate. Returns a broadcast to make; call [`Self::sent`] when it went
    /// out.
    pub fn tick(
        &mut self,
        now: u32,
        position: Option<(i32, i32)>,
        settings: Settings,
        util_ok: bool,
    ) -> Option<Send> {
        let position = position?;
        if !util_ok {
            return None;
        }
        let tracker = matches!(settings.role, Role::Tracker | Role::TakTracker);
        let stationary = settings.fixed
            || (settings.role != Role::LostAndFound
                && self.last_sent.is_some_and(|last| {
                    let precision = if tracker {
                        settings.configured_precision
                    } else {
                        settings.precision
                    };
                    same_cell(position, last, precision)
                }));
        let interval = if stationary {
            settings.interval_ms.max(STATIONARY_FLOOR_MS)
        } else {
            settings.interval_ms
        };
        let due = self
            .last_send_ms
            .is_none_or(|last| now.wrapping_sub(last) >= interval);
        if due {
            return Some(Send::Broadcast);
        }
        if settings.smart {
            let distance = if settings.smart_distance_m == 0 {
                SMART_MIN_DISTANCE_M
            } else {
                settings.smart_distance_m
            };
            let min_ms = (if settings.smart_interval_secs == 0 {
                SMART_MIN_INTERVAL_SECS
            } else {
                settings.smart_interval_secs
            })
            .saturating_mul(1000);
            let last = self.last_sent.unwrap_or(position);
            let moved = at_least_apart(
                as_sent(last, settings.precision),
                as_sent(position, settings.precision),
                distance,
            );
            let waited = self
                .last_send_ms
                .is_none_or(|last| now.wrapping_sub(last) >= min_ms);
            if moved && waited {
                return Some(Send::Broadcast);
            }
        }
        None
    }

    /// A broadcast went out at `now` from `position`.
    pub fn sent(&mut self, now: u32, position: (i32, i32)) {
        self.last_send_ms = Some(now);
        self.last_sent = Some(position);
    }

    /// C++ `shouldSendPositionToPhone`: our position to the phone once a
    /// minute while it has nothing else queued.
    pub fn phone_due(&mut self, now: u32, has_position: bool, phone_idle: bool) -> bool {
        if !has_position || !phone_idle {
            return false;
        }
        if self
            .phone_ms
            .is_some_and(|last| now.wrapping_sub(last) < PHONE_INTERVAL_MS)
        {
            return false;
        }
        self.phone_ms = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_proto::meshtastic::{ChannelSettings, ModuleSettings};

    fn channel(role: Channel_::Role, psk: &[u8], precision: Option<u32>) -> Channel {
        let mut settings = ChannelSettings {
            psk: heapless::Vec::from_slice(psk).unwrap(),
            ..ChannelSettings::default()
        };
        if let Some(precision) = precision {
            settings.set_module_settings(ModuleSettings {
                position_precision: precision,
                ..ModuleSettings::default()
            });
        }
        let mut channel = Channel {
            role,
            ..Channel::default()
        };
        channel.set_settings(settings);
        channel
    }

    const PRIVATE: [u8; 16] = [7; 16];

    #[test]
    fn precision_fails_closed_and_public_channels_are_clamped() {
        let channels = [
            channel(Channel_::Role::Primary, &[1], Some(32)),
            channel(Channel_::Role::Secondary, &PRIVATE, None),
            channel(Channel_::Role::Secondary, &PRIVATE, Some(32)),
            channel(Channel_::Role::Secondary, &[], Some(20)),
            channel(Channel_::Role::Disabled, &PRIVATE, Some(32)),
        ];
        // Default key: at most 15 bits, whatever was set.
        assert_eq!(precision_for_channel(&channels, 0), 15);
        // No module settings: not shared.
        assert_eq!(precision_for_channel(&channels, 1), 0);
        // A private key keeps full precision.
        assert_eq!(precision_for_channel(&channels, 2), 32);
        // A secondary without a key uses the primary's (public) one.
        assert_eq!(precision_for_channel(&channels, 3), 15);
        assert_eq!(precision_for_channel(&channels, 4), 0);
        assert_eq!(position_channel(&channels), Some(0));
        // The default key with another last byte is still the default family.
        let mut default = DEFAULT_PSK;
        default[15] = 9;
        assert!(uses_public_key(
            &[channel(Channel_::Role::Primary, &default, None)],
            0
        ));
        assert!(!uses_public_key(
            &[channel(Channel_::Role::Primary, &PRIVATE, None)],
            0
        ));
        // Nothing shared anywhere: no position channel.
        assert_eq!(position_channel(&channels[1..2]), None);
    }

    #[test]
    fn coordinates_are_cut_to_the_middle_of_the_cell() {
        // 40.4168 N, -3.7038 E (Madrid).
        let (lat, lon) = (404_168_000, -37_038_000);
        assert_eq!(truncate(lat, 32), lat);
        assert_eq!(truncate(lat, 0), lat);
        let cut = truncate(lat, 13);
        assert_eq!(cut as u32 & ((1 << 19) - 1), 1 << 18);
        assert_eq!(truncate(cut, 13), cut);
        let mut position = Position::default();
        position.set_latitude_i(lat).set_longitude_i(lon);
        position.time = 1_765_000_000;
        apply_precision(&mut position, 13);
        assert_eq!(position.latitude_i, truncate(lat, 13));
        assert_eq!(position.longitude_i, truncate(lon, 13));
        assert_eq!(position.precision_bits, 13);
        apply_precision(&mut position, 0);
        assert_eq!(position.latitude_i(), None);
        assert_eq!(position.time, 1_765_000_000);
    }

    #[test]
    fn degrees_are_written_with_six_decimals() {
        let mut text = heapless::String::<32>::new();
        write_degrees(&mut text, -37_038_005).unwrap();
        assert_eq!(text.as_str(), "-3.703801");
        text.clear();
        write_degrees(&mut text, 404_168_000).unwrap();
        assert_eq!(text.as_str(), "40.416800");
    }

    #[test]
    fn distance_follows_cpp_equirectangular() {
        // 0.001 degrees of latitude is about 111 m.
        let a = (404_168_000, -37_038_000);
        let b = (404_178_000, -37_038_000);
        assert!(at_least_apart(a, b, 100));
        assert!(!at_least_apart(a, b, 120));
        assert!(!at_least_apart(a, a, 1));
        // Across the antimeridian: 179.9999 E to 179.9999 W is ~22 m.
        assert!(!at_least_apart((0, 1_799_999_000), (0, -1_799_999_000), 30));
        assert!(at_least_apart((0, 1_799_999_000), (0, -1_799_999_000), 20));
    }

    fn settings() -> Settings {
        Settings {
            interval_ms: 3_600_000,
            fixed: false,
            role: Role::Client,
            smart: true,
            smart_distance_m: 0,
            smart_interval_secs: 0,
            precision: 32,
            configured_precision: 32,
        }
    }

    #[test]
    fn broadcasts_follow_the_interval_the_floor_and_smart_moves() {
        let mut scheduler = Scheduler::default();
        let home = (404_168_000, -37_038_000);
        // No position: nothing. Busy channel: nothing.
        assert_eq!(scheduler.tick(0, None, settings(), true), None);
        assert_eq!(scheduler.tick(0, Some(home), settings(), false), None);
        assert_eq!(
            scheduler.tick(0, Some(home), settings(), true),
            Some(Send::Broadcast)
        );
        scheduler.sent(0, home);
        // Not moved within a full-precision cell? At 32 bits there is no
        // cell, so the plain interval applies.
        assert_eq!(
            scheduler.tick(3_600_000, Some(home), settings(), true),
            Some(Send::Broadcast)
        );
        // At 13 bits an unchanged position waits for the 6 h 6 min floor.
        let coarse = Settings {
            precision: 13,
            configured_precision: 13,
            smart: false,
            ..settings()
        };
        let mut scheduler = Scheduler::default();
        scheduler.sent(0, home);
        assert_eq!(scheduler.tick(3_600_000, Some(home), coarse, true), None);
        assert!(scheduler
            .tick(STATIONARY_FLOOR_MS, Some(home), coarse, true)
            .is_some());
        // Smart: 111 m moved, after 5 minutes.
        let mut scheduler = Scheduler::default();
        scheduler.sent(0, home);
        let moved = (404_178_000, -37_038_000);
        assert_eq!(scheduler.tick(60_000, Some(moved), settings(), true), None);
        assert!(scheduler
            .tick(300_000, Some(moved), settings(), true)
            .is_some());
    }

    #[test]
    fn the_phone_gets_our_position_once_a_minute_when_idle() {
        let mut scheduler = Scheduler::default();
        assert!(!scheduler.phone_due(0, false, true));
        assert!(!scheduler.phone_due(0, true, false));
        assert!(scheduler.phone_due(0, true, true));
        assert!(!scheduler.phone_due(59_999, true, true));
        assert!(scheduler.phone_due(60_000, true, true));
    }
}
