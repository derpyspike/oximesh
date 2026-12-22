// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Minimal NMEA 0183 position parser.
//!
//! The firmware feeds raw GPS bytes through [`Parser::push`]. A complete and
//! checksummed GGA/RMC sentence updates the current fix; callers send the
//! returned `Position` through the normal position module. The parser keeps no
//! heap state and accepts both `GP` and `GN` talkers.

use core::mem;

use heapless::String;
use oximesh_proto::meshtastic::{Position, Position_};

/// Longest NMEA sentence we accept, including the checksum.
pub const MAX_SENTENCE_LEN: usize = 120;

/// Satellites used and visible for one GNSS constellation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConstellationCounts {
    /// Satellites contributing to the current fix.
    pub used: u8,
    /// Satellites visible to the receiver.
    pub visible: u8,
}

/// Receiver status used by the status screen and diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpsStatus {
    /// GSA fix type: 1 none, 2 2D, 3 3D.
    pub fix_type: u8,
    /// GGA fix quality (0 invalid, 1 GPS, 2 DGPS, ...).
    pub fix_quality: u8,
    /// HDOP in hundredths.
    pub hdop_centi: u16,
    /// GPS satellites.
    pub gps: ConstellationCounts,
    /// Galileo satellites.
    pub galileo: ConstellationCounts,
    /// GLONASS satellites.
    pub glonass: ConstellationCounts,
    /// BeiDou satellites.
    pub beidou: ConstellationCounts,
    /// Total satellites used.
    pub total_used: u8,
    /// Total satellites visible.
    pub total_visible: u8,
}

impl GpsStatus {
    fn recompute_totals(&mut self) {
        self.total_visible = self
            .gps
            .visible
            .saturating_add(self.galileo.visible)
            .saturating_add(self.glonass.visible)
            .saturating_add(self.beidou.visible);
        let used = u16::from(self.gps.used)
            + u16::from(self.galileo.used)
            + u16::from(self.glonass.used)
            + u16::from(self.beidou.used);
        self.total_used = used.min(u16::from(u8::MAX)) as u8;
    }
}

/// Incremental NMEA parser.
pub struct Parser {
    line: String<MAX_SENTENCE_LEN>,
    fix: Position,
    valid: bool,
    status: GpsStatus,
    status_dirty: bool,
}

impl Parser {
    /// Creates an idle parser.
    pub fn new() -> Self {
        Self {
            line: String::new(),
            fix: Position {
                location_source: Position_::LocSource::LocExternal,
                altitude_source: Position_::AltSource::AltExternal,
                ..Position::default()
            },
            valid: false,
            status: GpsStatus::default(),
            status_dirty: false,
        }
    }

    /// Pushes one byte and returns the updated fix on a valid sentence boundary.
    pub fn push(&mut self, byte: u8) -> Option<Position> {
        match byte {
            b'\r' => None,
            b'\n' => {
                if self.line.is_empty() {
                    return None;
                }
                let mut sentence = String::<MAX_SENTENCE_LEN>::new();
                let _ = sentence.push_str(self.line.as_str());
                self.line.clear();
                let updated = self.parse_sentence(sentence.as_str());
                updated.then_some(self.fix)
            }
            // NMEA is ASCII. A byte above 0x7F (UART noise, a baud mismatch,
            // UBX binary) drops the line: kept as a char it would be two
            // UTF-8 bytes and break the byte-indexed parsing below. What
            // follows it no longer starts with '$', so the rest is ignored.
            byte if !byte.is_ascii() => {
                self.line.clear();
                None
            }
            _ => {
                if self.line.push(byte as char).is_err() {
                    self.line.clear();
                }
                None
            }
        }
    }

    /// Latest decoded fix, if the receiver has produced one.
    pub fn fix(&self) -> Option<Position> {
        self.valid.then_some(self.fix)
    }

    /// Returns the latest satellite/fix status once per changed sentence.
    pub fn take_status_update(&mut self) -> Option<GpsStatus> {
        mem::take(&mut self.status_dirty).then_some(self.status)
    }

    /// Latest satellite/fix status without clearing the update flag.
    pub fn status(&self) -> GpsStatus {
        self.status
    }

    /// Clears the current fix.
    pub fn clear(&mut self) {
        self.line.clear();
        self.fix = Position {
            location_source: Position_::LocSource::LocExternal,
            altitude_source: Position_::AltSource::AltExternal,
            ..Position::default()
        };
        self.valid = false;
        self.status = GpsStatus::default();
        self.status_dirty = false;
    }

    fn parse_sentence(&mut self, line: &str) -> bool {
        let Some(payload) = line.strip_prefix('$') else {
            return false;
        };
        let (body, checksum) = match payload.split_once('*') {
            Some((body, checksum)) => (body, checksum),
            None => (payload, ""),
        };
        if !checksum.is_empty() {
            let Ok(expected) = u8::from_str_radix(checksum.get(..2).unwrap_or(""), 16) else {
                return false;
            };
            if nmea_checksum(body) != expected {
                return false;
            }
        }

        let mut fields = body.split(',');
        let sentence = fields.next().unwrap_or("");
        if sentence.len() < 5 {
            return false;
        }
        let (Some(talker), Some(kind)) = (sentence.get(..2), sentence.get(2..)) else {
            return false;
        };
        match kind {
            "GGA" => self.parse_gga(fields),
            "RMC" => self.parse_rmc(fields),
            "GSA" => self.parse_gsa(talker, fields),
            "GSV" => self.parse_gsv(talker, fields),
            _ => false,
        }
    }

    fn parse_gsv<'a>(&mut self, talker: &str, mut fields: impl Iterator<Item = &'a str>) -> bool {
        let _messages = fields.next();
        let _number = fields.next();
        let visible = fields
            .next()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(0);
        let counts = self.counts_for_talker(talker);
        if let Some(counts) = counts {
            counts.visible = counts.visible.max(visible);
            self.status.recompute_totals();
            self.status_dirty = true;
        }
        false
    }

    fn parse_gsa<'a>(&mut self, talker: &str, mut fields: impl Iterator<Item = &'a str>) -> bool {
        let _mode = fields.next();
        let fix_type = fields
            .next()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(0);
        if (1..=3).contains(&fix_type) {
            self.status.fix_type = fix_type;
        }
        let mut used = 0u8;
        for _ in 0..12 {
            if fields.next().is_some_and(|prn| !prn.is_empty()) {
                used = used.saturating_add(1);
            }
        }
        if let Some(counts) = self.counts_for_talker(talker) {
            counts.used = used;
            self.status.recompute_totals();
            self.status_dirty = true;
        }
        false
    }

    fn counts_for_talker(&mut self, talker: &str) -> Option<&mut ConstellationCounts> {
        match talker {
            "GP" | "GN" => Some(&mut self.status.gps),
            "GL" => Some(&mut self.status.glonass),
            "GA" => Some(&mut self.status.galileo),
            "GB" | "BD" => Some(&mut self.status.beidou),
            _ => None,
        }
    }

    fn parse_gga<'a>(&mut self, mut fields: impl Iterator<Item = &'a str>) -> bool {
        let _time = fields.next();
        let Some(lat) = fields.next().and_then(parse_coord) else {
            return false;
        };
        let Some(lat_dir) = fields.next() else {
            return false;
        };
        let Some(lon) = fields.next().and_then(parse_coord) else {
            return false;
        };
        let Some(lon_dir) = fields.next() else {
            return false;
        };
        let quality = fields
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        self.status.fix_quality = quality.min(u32::from(u8::MAX)) as u8;
        self.status_dirty = true;
        if quality == 0 {
            self.valid = false;
            self.status.fix_type = 1;
            return false;
        }
        let sats = fields
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        let hdop = fields
            .next()
            .and_then(|value| oximesh_nexus::args::parse_decimal(value).map(|v| v as f32))
            .unwrap_or(0.0);
        let altitude = fields
            .next()
            .and_then(|value| oximesh_nexus::args::parse_decimal(value).map(|v| v as f32));

        self.status.total_used = sats.min(255) as u8;
        self.status.hdop_centi = (hdop * 100.0 + 0.5) as u16;
        self.fix
            .set_latitude_i(apply_hemisphere(lat, lat_dir))
            .set_longitude_i(apply_hemisphere(lon, lon_dir))
            .set_location_source(Position_::LocSource::LocExternal)
            .set_fix_quality(quality)
            .set_sats_in_view(sats)
            .set_HDOP(u32::from(self.status.hdop_centi));
        // A fix without an altitude is not one at 0 m.
        if let Some(altitude) = altitude {
            self.fix
                .set_altitude(round_i32(f64::from(altitude)))
                .set_altitude_source(Position_::AltSource::AltExternal);
        } else {
            self.fix.clear_altitude();
            self.fix.set_altitude_source(Position_::AltSource::AltUnset);
        }
        self.valid = true;
        true
    }

    fn parse_rmc<'a>(&mut self, mut fields: impl Iterator<Item = &'a str>) -> bool {
        let time = fields.next();
        let status = fields.next().unwrap_or("");
        if status != "A" {
            return false;
        }
        let Some(lat) = fields.next().and_then(parse_coord) else {
            return false;
        };
        let Some(lat_dir) = fields.next() else {
            return false;
        };
        let Some(lon) = fields.next().and_then(parse_coord) else {
            return false;
        };
        let Some(lon_dir) = fields.next() else {
            return false;
        };
        let _speed = fields.next();
        let _course = fields.next();
        let date = fields.next();

        if let (Some(time), Some(date)) = (time, date) {
            if let Some(epoch) = nmea_epoch(date, time) {
                self.fix.set_time(epoch).set_timestamp(epoch);
            }
        }
        self.fix
            .set_latitude_i(apply_hemisphere(lat, lat_dir))
            .set_longitude_i(apply_hemisphere(lon, lon_dir))
            .set_location_source(Position_::LocSource::LocExternal);
        self.valid = true;
        true
    }
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

fn nmea_checksum(body: &str) -> u8 {
    body.bytes().fold(0, |checksum, byte| checksum ^ byte)
}

fn parse_coord(value: &str) -> Option<f64> {
    if value.is_empty() {
        return None;
    }
    oximesh_nexus::args::parse_decimal(value)
}

fn apply_hemisphere(value: f64, direction: &str) -> i32 {
    let degrees = (value / 100.0) as i32 as f64;
    let minutes = value - degrees * 100.0;
    let decimal = degrees + minutes / 60.0;
    let signed = match direction {
        "S" | "W" => -decimal,
        _ => decimal,
    };
    round_i32(signed * 10_000_000.0)
}

fn round_i32(value: f64) -> i32 {
    if value >= 0.0 {
        (value + 0.5) as i32
    } else {
        (value - 0.5) as i32
    }
}

fn nmea_epoch(date: &str, time: &str) -> Option<u32> {
    if date.len() < 6 || time.len() < 6 {
        return None;
    }
    let day = date.get(0..2)?.parse::<u32>().ok()?;
    let month = date.get(2..4)?.parse::<u32>().ok()?;
    let short_year = date.get(4..6)?.parse::<u32>().ok()?;
    let year = if short_year < 70 {
        2000 + short_year
    } else {
        1900 + short_year
    };
    let hour = time.get(0..2)?.parse::<u32>().ok()?;
    let minute = time.get(2..4)?.parse::<u32>().ok()?;
    let second = time.get(4..6)?.parse::<u32>().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = days_from_civil(year as i64, month as i64, day as i64);
    Some((days * 86_400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64) as u32)
}

/// Days since 1970-01-01, Howard Hinnant's civil-from-days inverse.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::Parser;

    fn feed(parser: &mut Parser, sentence: &str) -> Option<oximesh_proto::meshtastic::Position> {
        let mut last = None;
        for byte in sentence.bytes() {
            if let Some(position) = parser.push(byte) {
                last = Some(position);
            }
        }
        if let Some(position) = parser.push(b'\n') {
            last = Some(position);
        }
        last
    }

    #[test]
    fn parses_checksummed_gga_fix() {
        let mut parser = Parser::new();
        let position = feed(
            &mut parser,
            "$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47",
        )
        .expect("GGA fix");
        assert_eq!(position.latitude_i, 481_173_000);
        assert_eq!(position.longitude_i, 115_166_667);
        assert_eq!(position.altitude, 545);
        assert_eq!(position.sats_in_view, 8);
        assert_eq!(position.fix_quality, 1);
        assert_eq!(position.HDOP, 90);
    }

    #[test]
    fn a_fix_without_altitude_has_none() {
        let mut parser = Parser::new();
        let mut position = |altitude: &str| {
            let body =
                std::format!("GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,{altitude},M,46.9,M,,");
            let checksum = body.bytes().fold(0, |sum, byte| sum ^ byte);
            feed(&mut parser, &std::format!("${body}*{checksum:02X}")).expect("fix")
        };
        assert_eq!(position("0.0").altitude(), Some(&0));
        assert_eq!(position("").altitude(), None);
        assert_eq!(crate::position::lite_altitude(&position("0.0")), 1);
        assert_eq!(crate::position::lite_altitude(&position("")), 0);
        assert_eq!(crate::position::lite_altitude(&position("-3.0")), -3);
    }

    #[test]
    fn gga_requires_a_fix_and_a_valid_checksum() {
        let mut parser = Parser::new();
        assert!(feed(
            &mut parser,
            "$GPGGA,123519,4807.038,N,01131.000,E,0,00,99.9,545.4,M,46.9,M,,*7A"
        )
        .is_none());
        assert!(feed(
            &mut parser,
            "$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*00"
        )
        .is_none());
    }

    #[test]
    fn parses_rmc_utc_time() {
        let mut parser = Parser::new();
        let position = feed(
            &mut parser,
            "$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A",
        )
        .expect("RMC fix");
        // 1994-03-23 12:35:19 UTC
        assert_eq!(position.time, 764_426_119);
        assert_eq!(position.latitude_i, 481_173_000);
    }

    #[test]
    fn tracks_per_constellation_used_and_visible_counts() {
        let mut parser = Parser::new();
        feed(
            &mut parser,
            "$GPGSV,1,1,10,01,40,083,46,02,17,308,41,12,07,344,39,14,22,228,45",
        );
        feed(
            &mut parser,
            "$GLGSV,1,1,05,65,10,020,30,66,20,120,35,67,30,220,40",
        );
        feed(
            &mut parser,
            "$GAGSV,1,1,10,11,15,030,42,12,25,130,45,13,35,230,40,14,45,330,38",
        );
        feed(&mut parser, "$GPGSA,A,3,01,02,03,04,05,,,,,,,,,1.0,0.9,1.2");
        feed(&mut parser, "$GLGSA,A,3,65,66,67,,,,,,,,,,1.0,0.9,1.2");
        feed(
            &mut parser,
            "$GAGSA,A,3,11,12,13,14,15,16,17,,,,,,,1.0,0.9,1.2",
        );
        let position = feed(
            &mut parser,
            "$GPGGA,123519,4807.038,N,01131.000,E,1,20,0.9,545.4,M,46.9,M,,",
        )
        .expect("GGA fix");

        let status = parser.status();
        assert_eq!(status.gps.used, 5);
        assert_eq!(status.gps.visible, 10);
        assert_eq!(status.galileo.used, 7);
        assert_eq!(status.galileo.visible, 10);
        assert_eq!(status.glonass.used, 3);
        assert_eq!(status.glonass.visible, 5);
        assert_eq!(status.total_used, 20);
        assert_eq!(status.total_visible, 25);
        assert_eq!(status.fix_type, 3);
        assert_eq!(status.fix_quality, 1);
        assert_eq!(status.hdop_centi, 90);
        assert_eq!(position.sats_in_view, 20);
        assert!(parser.take_status_update().is_some());
        assert!(parser.take_status_update().is_none());
    }

    #[test]
    fn ignores_other_sentences_and_clears_on_overflow() {
        let mut parser = Parser::new();
        assert!(feed(&mut parser, "$GPVTG,054.7,T,034.4,M,005.5,N,010.2,K*48").is_none());
        for _ in 0..(super::MAX_SENTENCE_LEN + 10) {
            let _ = parser.push(b'X');
        }
        assert!(parser.fix().is_none());
    }

    /// Review NP-01: binary or noisy UART bytes must never panic the parser.
    #[test]
    fn non_ascii_bytes_are_dropped_without_panicking() {
        let mut parser = Parser::default();
        for junk in [
            &b"$G\xc3\xa9GGA,1,2\n"[..],
            b"\xb5\x62\x01\x07$GPGGA\n",
            b"$\xff\xfe\xfd\xfc\xfb\n",
        ] {
            for &byte in junk {
                let _ = parser.push(byte);
            }
        }
        // A good sentence after the junk still parses.
        let mut updated = None;
        for &byte in b"$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47\n" {
            updated = parser.push(byte).or(updated);
        }
        assert!(updated.is_some());
    }
}
