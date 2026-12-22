// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Position reports: uncompressed (APRS101 ch. 8) and compressed base91
//! (ch. 9), decoding and building.
//!
//! CA2RXU's tracker and iGate send the compressed form
//! (`APRSPacketLib::generateBase91GPSBeaconPacket`, `"=" + table + data`) and
//! decode both forms plus `/A=` altitude (`APRSPacketLib_decoder.cpp`).
//!
//! Coordinates are in 1e-7 degrees (as Meshtastic's `latitude_i`), speed in
//! knots and altitude in feet, the units on the wire. No floating point.

use crate::text::{is_info_byte, parse_decimal, Writer};
use crate::Error;

/// A decoded position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position<'a> {
    /// Latitude in 1e-7 degrees, north positive.
    pub latitude_e7: i32,
    /// Longitude in 1e-7 degrees, east positive.
    pub longitude_e7: i32,
    /// Symbol table: `/`, `\` or an overlay (`0-9`, `A-Z`).
    pub symbol_table: u8,
    /// Symbol code within the table.
    pub symbol_code: u8,
    /// Whether the report was in the compressed format.
    pub compressed: bool,
    /// Whether the station says it can receive messages (`=` and `@`).
    pub messaging: bool,
    /// The raw seven-byte timestamp of `/` and `@` reports and of objects
    /// (`DDHHMMz`, `DDHHMM/` or `HHMMSSh`).
    pub timestamp: Option<&'a [u8]>,
    /// Digits blanked for position ambiguity, 0 to 4 (uncompressed only).
    /// Blanked digits decode as zero.
    pub ambiguity: u8,
    /// Course in degrees, when sent.
    pub course_deg: Option<u16>,
    /// Speed in knots, when sent.
    pub speed_knots: Option<u16>,
    /// Altitude in feet: from the compressed `csT` bytes or from `/A=` in
    /// the comment.
    pub altitude_ft: Option<i32>,
    /// The free text after the position. An uncompressed `CSE/SPD` extension
    /// is removed from it; `/A=` stays.
    pub comment: &'a [u8],
}

const E7: i32 = 10_000_000;

/// Decodes a position report from its data type identifier and what follows.
pub(crate) fn decode_report(dti: u8, body: &[u8]) -> Option<Position<'_>> {
    let (timestamp, body) = if matches!(dti, b'/' | b'@') {
        let (timestamp, body) = split_timestamp(body)?;
        (Some(timestamp), body)
    } else {
        (None, body)
    };
    let mut position = decode_body(body)?;
    position.messaging = matches!(dti, b'=' | b'@');
    position.timestamp = timestamp;
    Some(position)
}

/// Splits off `DDHHMMz`, `DDHHMM/` or `HHMMSSh`.
pub(crate) fn split_timestamp(body: &[u8]) -> Option<(&[u8], &[u8])> {
    let (timestamp, rest) = body.split_at_checked(7)?;
    let (zone, digits) = timestamp.split_last()?;
    let valid = digits.iter().all(u8::is_ascii_digit) && matches!(zone, b'z' | b'/' | b'h');
    valid.then_some((timestamp, rest))
}

/// Decodes the position itself, in either format, and the text after it.
pub(crate) fn decode_body(body: &[u8]) -> Option<Position<'_>> {
    let mut position = if body.first()?.is_ascii_digit() {
        decode_uncompressed(body)?
    } else {
        decode_compressed(body)?
    };
    if position.altitude_ft.is_none() {
        position.altitude_ft = comment_altitude(position.comment);
    }
    Some(position)
}

/// `DDMM.hhN/DDDMM.hhW$` and an optional `CSE/SPD`.
fn decode_uncompressed(body: &[u8]) -> Option<Position<'_>> {
    let (fixed, comment) = body.split_at_checked(19)?;
    let (latitude, rest) = fixed.split_at_checked(8)?;
    let (&symbol_table, rest) = rest.split_first()?;
    let (longitude, rest) = rest.split_at_checked(9)?;
    let (latitude_e7, ambiguity) = parse_degrees(latitude, 2, 90, b'N', b'S')?;
    let (longitude_e7, _) = parse_degrees(longitude, 3, 180, b'E', b'W')?;
    let symbol_code = *rest.first()?;
    if !valid_symbol(symbol_table, symbol_code) {
        return None;
    }

    let (course_deg, speed_knots, comment) = match course_speed(comment) {
        Some((course, speed, rest)) => (Some(course), Some(speed), rest),
        None => (None, None, comment),
    };
    Some(Position {
        latitude_e7,
        longitude_e7,
        symbol_table,
        symbol_code,
        compressed: false,
        messaging: false,
        timestamp: None,
        ambiguity,
        course_deg,
        speed_knots,
        altitude_ft: None,
        comment,
    })
}

/// Degrees and decimal minutes (`DDMM.hh` or `DDDMM.hh`) with a hemisphere
/// letter; returns 1e-7 degrees and the number of blanked digits.
fn parse_degrees(
    text: &[u8],
    degree_digits: usize,
    max_degrees: u32,
    positive: u8,
    negative: u8,
) -> Option<(i32, u8)> {
    let (whole, rest) = text.split_at_checked(degree_digits + 2)?;
    let [b'.', tenths, hundredths, hemisphere] = rest else {
        return None;
    };
    let mut value = 0u32;
    let mut ambiguity = 0u8;
    for &byte in whole.iter().chain([tenths, hundredths]) {
        let digit = match byte {
            // Ambiguity blanks digits from the right only (APRS101 ch. 6).
            b'0'..=b'9' if ambiguity == 0 => byte - b'0',
            b' ' => {
                ambiguity += 1;
                0
            }
            _ => return None,
        };
        value = value * 10 + u32::from(digit);
    }
    // `value` reads DDMMhh: the last four digits are hundredths of a minute.
    let (degrees, minutes_x100) = (value / 10_000, value % 10_000);
    let in_range = degrees < max_degrees || (degrees == max_degrees && minutes_x100 == 0);
    if ambiguity > 4 || minutes_x100 >= 6000 || !in_range {
        return None;
    }
    // One hundredth of a minute is 1e7 / 6000 = 5000 / 3 units.
    let magnitude = degrees * E7 as u32 + (minutes_x100 * 5000 + 1) / 3;
    let magnitude = i32::try_from(magnitude).ok()?;
    match *hemisphere {
        byte if byte == positive => Some((magnitude, ambiguity)),
        byte if byte == negative => Some((-magnitude, ambiguity)),
        _ => None,
    }
}

/// The seven-byte `CSE/SPD` data extension (APRS101 ch. 7).
fn course_speed(comment: &[u8]) -> Option<(u16, u16, &[u8])> {
    let (extension, rest) = comment.split_at_checked(7)?;
    let (course, speed) = (extension.get(..3)?, extension.get(4..)?);
    if extension.get(3) != Some(&b'/') {
        return None;
    }
    let course = u16::try_from(parse_decimal(course)?).ok()?;
    let speed = u16::try_from(parse_decimal(speed)?).ok()?;
    Some((course, speed, rest))
}

/// `/A=nnnnnn` anywhere in the comment: altitude in feet (APRS101 ch. 6).
fn comment_altitude(comment: &[u8]) -> Option<i32> {
    let start = comment.windows(3).position(|window| window == b"/A=")?;
    let digits = comment.get(start + 3..start + 9)?;
    match digits.split_first()? {
        (b'-', digits) => Some(-i32::try_from(parse_decimal(digits)?).ok()?),
        _ => i32::try_from(parse_decimal(digits)?).ok(),
    }
}

/// `/YYYYXXXX$csT`: thirteen bytes.
fn decode_compressed(body: &[u8]) -> Option<Position<'_>> {
    let (fixed, comment) = body.split_at_checked(13)?;
    let &[table, y0, y1, y2, y3, x0, x1, x2, x3, symbol_code, c, s, t] = fixed else {
        return None;
    };
    // Overlay digits travel as a-j, so the byte is never read as the first
    // digit of an uncompressed latitude (APRS101 ch. 9).
    let symbol_table = match table {
        b'a'..=b'j' => table - b'a' + b'0',
        b'/' | b'\\' | b'A'..=b'Z' => table,
        _ => return None,
    };
    if !valid_symbol(symbol_table, symbol_code) {
        return None;
    }
    let y = u64::from(base91(&[y0, y1, y2, y3])?);
    let x = u64::from(base91(&[x0, x1, x2, x3])?);
    // lat = 90 - y / 380926, lon = -180 + x / 190463 (APRS101 ch. 9), here
    // as the distance from the north pole and from 180° west.
    let from_north = i32::try_from(y * E7 as u64 / 380_926).ok()?;
    let from_west = u32::try_from(x * E7 as u64 / 190_463).ok()?;
    if from_north > 180 * E7 || from_west > 360 * E7 as u32 {
        return None;
    }
    let latitude_e7 = 90 * E7 - from_north;
    let longitude_e7 = i32::try_from(i64::from(from_west) - 180 * i64::from(E7)).ok()?;

    let mut position = Position {
        latitude_e7,
        longitude_e7,
        symbol_table,
        symbol_code,
        compressed: true,
        messaging: false,
        timestamp: None,
        ambiguity: 0,
        course_deg: None,
        speed_knots: None,
        altitude_ft: None,
        comment,
    };
    // A space in `c` means the three bytes carry nothing.
    if let (Some(c), Some(s), Some(t)) = (base91(&[c]), base91(&[s]), base91(&[t])) {
        if t & 0x18 == 0x10 {
            // Compression type says the fix came from a GGA sentence:
            // altitude = 1.002 ^ (c * 91 + s) feet.
            position.altitude_ft =
                i32::try_from(power_q32(ALTITUDE_BASE_Q32, c * 91 + s) >> 32).ok();
        } else if c <= 89 {
            position.course_deg = Some(c as u16 * 4);
            // speed = 1.08 ^ s - 1 knots, rounded.
            let speed = (power_q32(SPEED_BASE_Q32, s) - (1 << 32) + (1 << 31)) >> 32;
            position.speed_knots = u16::try_from(speed).ok();
        }
        // c = 90 ('{') is a pre-calculated radio range: not decoded.
    }
    Some(position)
}

/// A base91 number of up to four digits (`!` is 0, `{` is 90).
fn base91(digits: &[u8]) -> Option<u32> {
    digits.iter().try_fold(0u32, |value, &byte| {
        matches!(byte, b'!'..=b'{').then(|| value * 91 + u32::from(byte - b'!'))
    })
}

/// 1.002 as a 32.32 fixed-point number: the base of compressed altitudes.
const ALTITUDE_BASE_Q32: u64 = 4_303_557_231;
/// 1.08 as a 32.32 fixed-point number: the base of compressed speeds.
const SPEED_BASE_Q32: u64 = 4_638_564_680;

/// `base ^ exponent` in 32.32 fixed point, by squaring.
///
/// Called with 1.002 (exponent up to 8280, result below 2^24) and 1.08
/// (exponent up to 90, result below 2^10), so the result fits.
fn power_q32(base_q32: u64, exponent: u32) -> u64 {
    let multiply = |a: u64, b: u64| ((u128::from(a) * u128::from(b)) >> 32) as u64;
    let mut square = base_q32;
    let mut result: u64 = 1 << 32;
    let mut remaining = exponent;
    while remaining > 0 {
        if remaining & 1 == 1 {
            result = multiply(result, square);
        }
        remaining >>= 1;
        if remaining > 0 {
            square = multiply(square, square);
        }
    }
    result
}

/// The largest `n` with `1.002 ^ n <= feet`, 0 for anything below 1 foot:
/// `floor(log(feet) / log(1.002))` without logarithms.
fn altitude_steps(feet: i32) -> u32 {
    let feet_q32 = u64::from(feet.max(0).unsigned_abs()) << 32;
    // 1.002 ^ 8280 is above any altitude `check` lets through.
    let (mut low, mut high) = (0u32, 8280u32);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if power_q32(ALTITUDE_BASE_Q32, middle) <= feet_q32 {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

fn valid_symbol(table: u8, code: u8) -> bool {
    matches!(table, b'/' | b'\\' | b'0'..=b'9' | b'A'..=b'Z') && matches!(code, b'!'..=b'~')
}

/// A position to send: the manual-position beacon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionReport<'a> {
    /// Latitude in 1e-7 degrees, north positive, within ±90°.
    pub latitude_e7: i32,
    /// Longitude in 1e-7 degrees, east positive, within ±180°.
    pub longitude_e7: i32,
    /// Symbol table: `/`, `\` or an overlay (`0-9`, `A-Z`).
    pub symbol_table: u8,
    /// Symbol code within the table.
    pub symbol_code: u8,
    /// Sends `=` (can receive messages) instead of `!`.
    pub messaging: bool,
    /// Altitude in feet. Uncompressed: `/A=nnnnnn` in front of the comment.
    /// Compressed: in the `csT` bytes, as CA2RXU's tracker (`sendAltitude`),
    /// which cannot say less than 1 foot.
    pub altitude_ft: Option<i32>,
    /// Free text after the position.
    pub comment: &'a [u8],
}

impl PositionReport<'_> {
    /// Writes the information field in the default format: compressed.
    ///
    /// It is what CA2RXU's firmware sends by default: the tracker's
    /// `STATION_Utils::sendBeacon` uses `generateBase91GPSBeaconPacket`
    /// unless a Mic-E type is configured (`micE` is `""` in
    /// `data/tracker_conf.json`), and the iGate's `GPS_Utils::generateBeacons`
    /// always does. Thirteen bytes instead of nineteen on a slow link.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, Error> {
        self.write_compressed(out)
    }

    /// Writes the information field in the uncompressed format,
    /// `!DDMM.hhN/DDDMM.hhW$comment`; returns the length.
    pub fn write_uncompressed(&self, out: &mut [u8]) -> Result<usize, Error> {
        self.check()?;
        let mut writer = Writer::new(out);
        writer.push(if self.messaging { b'=' } else { b'!' })?;
        write_degrees(&mut writer, self.latitude_e7, 2, b'N', b'S')?;
        writer.push(self.symbol_table)?;
        write_degrees(&mut writer, self.longitude_e7, 3, b'E', b'W')?;
        writer.push(self.symbol_code)?;
        self.write_tail(&mut writer)?;
        Ok(writer.len())
    }

    /// Writes the information field in the compressed format,
    /// `=/YYYYXXXX$csTcomment`; returns the length.
    ///
    /// The three bytes after the symbol are CA2RXU's
    /// (`APRSPacketLib::encodeGPSIntoBase91`). Without an altitude: ` !G`,
    /// the "standing update" of the iGate beacon (space for the course, `!`
    /// for speed 0, compression type `G`). With one: the altitude as
    /// `floor(log(feet) / log(1.002))` in two base91 bytes and `Q`, as the
    /// tracker with `sendAltitude`; zero or less is sent as `!!`.
    pub fn write_compressed(&self, out: &mut [u8]) -> Result<usize, Error> {
        self.check()?;
        let mut writer = Writer::new(out);
        writer.push(if self.messaging { b'=' } else { b'!' })?;
        writer.push(match self.symbol_table {
            digit @ b'0'..=b'9' => digit - b'0' + b'a',
            other => other,
        })?;
        // Truncated, as the APRS101 ch. 9 example (72°45' W gives "<*e7").
        // `check` has put both within range, so neither distance is negative.
        let from_north = (90 * i64::from(E7) - i64::from(self.latitude_e7)).unsigned_abs();
        let from_west = (180 * i64::from(E7) + i64::from(self.longitude_e7)).unsigned_abs();
        write_base91(&mut writer, (from_north * 380_926 / E7 as u64) as u32)?;
        write_base91(&mut writer, (from_west * 190_463 / E7 as u64) as u32)?;
        writer.push(self.symbol_code)?;
        match self.altitude_ft {
            None => writer.extend(b" !G")?,
            Some(feet) => {
                let steps = altitude_steps(feet);
                writer.push(b'!' + (steps / 91) as u8)?;
                writer.push(b'!' + (steps % 91) as u8)?;
                writer.push(b'Q')?;
            }
        }
        writer.extend(self.comment)?;
        Ok(writer.len())
    }

    fn check(&self) -> Result<(), Error> {
        let in_range = (-90 * E7..=90 * E7).contains(&self.latitude_e7)
            && (-180 * E7..=180 * E7).contains(&self.longitude_e7)
            && self
                .altitude_ft
                .is_none_or(|feet| (-99_999..=999_999).contains(&feet));
        if !in_range || !valid_symbol(self.symbol_table, self.symbol_code) {
            return Err(Error::Position);
        }
        if !self.comment.iter().copied().all(is_info_byte) {
            return Err(Error::Info);
        }
        Ok(())
    }

    fn write_tail(&self, writer: &mut Writer<'_>) -> Result<(), Error> {
        if let Some(feet) = self.altitude_ft {
            writer.extend(b"/A=")?;
            if feet < 0 {
                writer.push(b'-')?;
                writer.decimal(feet.unsigned_abs(), 5)?;
            } else {
                writer.decimal(feet.unsigned_abs(), 6)?;
            }
        }
        writer.extend(self.comment)
    }
}

fn write_degrees(
    writer: &mut Writer<'_>,
    value_e7: i32,
    degree_digits: usize,
    positive: u8,
    negative: u8,
) -> Result<(), Error> {
    let magnitude = value_e7.unsigned_abs();
    let mut degrees = magnitude / E7 as u32;
    // Hundredths of a minute, rounded to nearest: fraction * 6000 / 1e7.
    let mut minutes_x100 = (magnitude % E7 as u32 * 3 + 2500) / 5000;
    if minutes_x100 == 6000 {
        degrees += 1;
        minutes_x100 = 0;
    }
    writer.decimal(degrees, degree_digits)?;
    writer.decimal(minutes_x100 / 100, 2)?;
    writer.push(b'.')?;
    writer.decimal(minutes_x100 % 100, 2)?;
    writer.push(if value_e7 < 0 { negative } else { positive })
}

fn write_base91(writer: &mut Writer<'_>, value: u32) -> Result<(), Error> {
    let mut text = [b'!'; 4];
    let mut rest = value;
    for slot in text.iter_mut().rev() {
        *slot = b'!' + (rest % 91) as u8;
        rest /= 91;
    }
    writer.extend(&text)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec as StdVec;

    use super::*;

    fn degrees(value: f64) -> i32 {
        (value * 1e7).round() as i32
    }

    fn near(actual: i32, expected: f64, tolerance: i32) -> bool {
        (actual - degrees(expected)).abs() <= tolerance
    }

    #[test]
    fn uncompressed_without_timestamp() {
        // APRS101 ch. 8 example (quoted from memory, see the crate report):
        // "!4903.50N/07201.75W-Test 001234".
        let position = decode_report(b'!', b"4903.50N/07201.75W-Test 001234").unwrap();
        assert_eq!(position.latitude_e7, 490_583_333);
        assert_eq!(position.longitude_e7, -720_291_667);
        assert_eq!((position.symbol_table, position.symbol_code), (b'/', b'-'));
        assert!(!position.compressed && !position.messaging);
        assert_eq!(position.timestamp, None);
        assert_eq!(position.ambiguity, 0);
        assert_eq!(position.comment, b"Test 001234");
        assert_eq!(position.course_deg, None);
        assert_eq!(position.altitude_ft, None);
    }

    #[test]
    fn uncompressed_with_timestamp_and_extensions() {
        // APRS101 ch. 8: "@092345/4903.50N/07201.75W>088/036" (from memory).
        let position = decode_report(b'@', b"092345/4903.50N/07201.75W>088/036").unwrap();
        assert!(position.messaging);
        assert_eq!(position.timestamp, Some(&b"092345/"[..]));
        assert_eq!(position.course_deg, Some(88));
        assert_eq!(position.speed_knots, Some(36));
        assert_eq!(position.comment, b"");

        let position = decode_report(b'/', b"092345z4903.50N/07201.75W>Test /A=001234 x").unwrap();
        assert!(!position.messaging);
        assert_eq!(position.timestamp, Some(&b"092345z"[..]));
        assert_eq!(position.altitude_ft, Some(1234));
        assert_eq!(position.comment, b"Test /A=001234 x");

        let position = decode_report(b'=', b"4025.00N\\00342.00E#/A=-00012").unwrap();
        assert_eq!(position.symbol_table, b'\\');
        assert_eq!(position.altitude_ft, Some(-12));
        assert_eq!(position.latitude_e7, 404_166_667);
        assert_eq!(position.longitude_e7, 37_000_000);
    }

    #[test]
    fn position_ambiguity_blanks_digits_from_the_right() {
        let position = decode_report(b'!', b"4903.5 N/07201.7 W-").unwrap();
        assert_eq!(position.ambiguity, 1);
        assert_eq!(position.latitude_e7, 490_583_333);
        let position = decode_report(b'!', b"49  .  N/072  .  W-").unwrap();
        assert_eq!(position.ambiguity, 4);
        assert_eq!(position.latitude_e7, 490_000_000);
        assert_eq!(position.longitude_e7, -720_000_000);
        // A blank left of a digit is not ambiguity.
        assert_eq!(decode_report(b'!', b"49 3.50N/07201.75W-"), None);
        assert_eq!(decode_report(b'!', b"4   .  N/07201.75W-"), None);
    }

    #[test]
    fn malformed_uncompressed_positions() {
        for body in [
            &b""[..],
            b"4903.50N/07201.75W",
            b"4903,50N/07201.75W-",
            b"4903.50X/07201.75W-",
            b"4903.50N/07201.75N-",
            b"4960.00N/07201.75W-",
            b"9000.01N/07201.75W-",
            b"4903.50N/18000.01W-",
            b"4903.50N/07201.75W ",
            b"4903.50N*07201.75W-",
            b"49o3.50N/07201.75W-",
        ] {
            assert_eq!(decode_report(b'!', body), None, "{body:?}");
        }
        assert!(decode_report(b'!', b"9000.00N/18000.00W-").is_some());
        // Timestamps: seven bytes, six digits and a zone letter.
        assert_eq!(decode_report(b'@', b"09234/4903.50N/07201.75W>"), None);
        assert_eq!(decode_report(b'@', b"092345x4903.50N/07201.75W>"), None);
        assert_eq!(decode_report(b'/', b"0923"), None);
    }

    #[test]
    fn compressed_examples_from_the_specification() {
        // APRS101 ch. 9 (from memory): 49°30' N, 72°45' W is "5L!!" "<*e7";
        // "7P[" is course 88°, speed 36.2 knots.
        let position = decode_report(b'=', b"/5L!!<*e7>7P[").unwrap();
        assert!(position.compressed && position.messaging);
        assert_eq!(position.latitude_e7, 495_000_000);
        assert!(near(position.longitude_e7, -72.75, 60));
        assert_eq!((position.symbol_table, position.symbol_code), (b'/', b'>'));
        assert_eq!(position.course_deg, Some(88));
        assert_eq!(position.speed_knots, Some(36));
        assert_eq!(position.altitude_ft, None);

        // "S]" with a GGA compression type: 10004 feet.
        let position = decode_report(b'=', b"/5L!!<*e7OS]S").unwrap();
        assert_eq!(position.altitude_ft, Some(10_004));
        assert_eq!(position.course_deg, None);

        // A space in `c`: nothing in the three bytes.
        let position = decode_report(b'=', b"/5L!!<*e7> sTComment").unwrap();
        assert_eq!(position.course_deg, None);
        assert_eq!(position.altitude_ft, None);
        assert_eq!(position.comment, b"Comment");
    }

    /// `tools/aprs_vectors.json` of CA2RXU's APRSPacketLib 1.0.10
    /// (`fixed_points`): name, latitude, longitude, base91 latitude, base91
    /// longitude, altitude in feet, altitude bytes.
    const FIXED_POINTS: [(&str, f64, f64, &str, &str, i32, &str); 5] = [
        ("Munich", 48.138630, 11.573410, "6/Y`", "QG2.", 1722, "Iz"),
        ("CapeTown", -33.918861, 18.423300, "_[9A", "S.cy", 82, "96"),
        ("Auckland", -36.848460, 174.762189, "a,#\\", "z]Q9", 0, "!!"),
        ("NorthPole", 89.999000, 0.0, "!!%2", "NN!!", 16404, "VC"),
        ("Equator0", 0.0, 0.0, "NN!!", "NN!!", 0, "!!"),
    ];

    #[test]
    fn compressed_decode_matches_ca2rxu_vectors() {
        for (name, latitude, longitude, y, x, feet, altitude) in FIXED_POINTS {
            let body = std::format!("/{y}{x}[{altitude}Q");
            let position = decode_report(b'=', body.as_bytes()).unwrap();
            // One base91 step is 1/380926° (about 26e-7°) in latitude and
            // twice that in longitude.
            assert!(near(position.latitude_e7, latitude, 30), "{name}");
            assert!(near(position.longitude_e7, longitude, 60), "{name}");
            // 1.002 ^ n feet: one step is 0.2 %.
            let decoded = position.altitude_ft.unwrap();
            assert!(
                (decoded - feet.max(1)).abs() <= feet / 400 + 1,
                "{name}: {decoded} ft"
            );
        }
    }

    #[test]
    fn compressed_encode_matches_ca2rxu_vectors() {
        for (name, latitude, longitude, y, x, _, _) in FIXED_POINTS {
            let report = PositionReport {
                latitude_e7: degrees(latitude),
                longitude_e7: degrees(longitude),
                symbol_table: b'/',
                symbol_code: b'[',
                messaging: true,
                altitude_ft: None,
                comment: b"",
            };
            let mut out = [0u8; 32];
            let len = report.write_compressed(&mut out).unwrap();
            assert_eq!((&out[..2], &out[10..len]), (&b"=/"[..], &b"[ !G"[..]));
            // We truncate like the APRS101 example; the vectors are rounded,
            // so the last digit may differ by one.
            let ours = (base91(&out[2..6]).unwrap(), base91(&out[6..10]).unwrap());
            let theirs = (base91(y.as_bytes()).unwrap(), base91(x.as_bytes()).unwrap());
            assert!(ours.0.abs_diff(theirs.0) <= 1, "{name}: latitude");
            assert!(ours.1.abs_diff(theirs.1) <= 1, "{name}: longitude");
        }
    }

    #[test]
    fn course_and_speed_vectors() {
        // `course_vectors` and `speed_vectors` of the same file; speeds are
        // listed there in km/h as CA2RXU decodes them.
        for (byte, course) in [
            (b'!', 0),
            (b'7', 88),
            (b':', 100),
            (b'N', 180),
            (b'S', 200),
            (b'z', 356),
        ] {
            let body = [b"/5L!!<*e7>", &[byte, b'!', b'G'][..]].concat();
            let position = decode_report(b'=', &body).unwrap();
            assert_eq!(position.course_deg, Some(course));
            assert_eq!(position.speed_knots, Some(0));
        }
        for (byte, kmh) in [(b'!', 0), (b'N', 57), (b'P', 67), (b'T', 92), (b']', 186)] {
            let body = [b"/5L!!<*e7>!", &[byte, b'G'][..]].concat();
            let knots = decode_report(b'=', &body).unwrap().speed_knots.unwrap();
            let exact = 1.08f64.powi(i32::from(byte - b'!')) - 1.0;
            assert_eq!(knots, exact.round() as u16);
            assert!(((exact * 1.852).round() as u16).abs_diff(kmh) <= 1);
        }
    }

    #[test]
    fn fixed_point_powers_match_floating_point() {
        for exponent in 0..=90 {
            let exact = 1.08f64.powi(exponent as i32);
            let ours = power_q32(SPEED_BASE_Q32, exponent) as f64 / 4_294_967_296.0;
            assert!((ours / exact - 1.0).abs() < 1e-7, "1.08^{exponent}");
        }
        for exponent in 0..=8280 {
            let exact = 1.002f64.powi(exponent as i32);
            let ours = power_q32(ALTITUDE_BASE_Q32, exponent) as f64 / 4_294_967_296.0;
            assert!((ours / exact - 1.0).abs() < 1e-5, "1.002^{exponent}");
        }
    }

    #[test]
    fn compressed_symbol_tables_and_bad_bytes() {
        let position = decode_report(b'!', b"c5L!!<*e7#  !").unwrap();
        assert_eq!(position.symbol_table, b'2');
        let position = decode_report(b'!', b"L5L!!<*e7#  !").unwrap();
        assert_eq!(position.symbol_table, b'L');
        for body in [
            &b"/5L!!<*e7>7P"[..],
            b"k5L!!<*e7>7P[",
            b"/5L!!<*e\x7f>7P[",
            b"/5L!!<*e7 7P[",
            b"/5L! <*e7>7P[",
            // Below 90° south and beyond 180° east.
            b"/{{{{<*e7>7P[",
            b"/5L!!{{{{>7P[",
        ] {
            assert_eq!(decode_report(b'!', body), None, "{body:?}");
        }
        // Bytes that are not base91 in csT leave the fields empty.
        let position = decode_report(b'!', b"/5L!!<*e7>7~[").unwrap();
        assert_eq!(position.course_deg, None);
        // A radio range ('{') is not decoded.
        let position = decode_report(b'!', b"/5L!!<*e7>{?!").unwrap();
        assert_eq!((position.course_deg, position.speed_knots), (None, None));
    }

    fn madrid() -> PositionReport<'static> {
        PositionReport {
            latitude_e7: 404_168_000,
            longitude_e7: -37_038_000,
            symbol_table: b'/',
            symbol_code: b'#',
            messaging: false,
            altitude_ft: Some(2188),
            comment: b" OxiMesh",
        }
    }

    #[test]
    fn uncompressed_beacon() {
        let mut out = [0u8; 64];
        let len = madrid().write_uncompressed(&mut out).unwrap();
        // 40.4168° = 40° 25.008', 3.7038° = 3° 42.228'.
        assert_eq!(&out[..len], b"!4025.01N/00342.23W#/A=002188 OxiMesh");
        let position = decode_report(out[0], &out[1..len]).unwrap();
        assert!(near(position.latitude_e7, 40.4168, 900));
        assert!(near(position.longitude_e7, -3.7038, 900));
        assert_eq!(position.altitude_ft, Some(2188));
    }

    #[test]
    fn compressed_beacon_round_trip() {
        let report = PositionReport {
            symbol_table: b'7',
            messaging: true,
            altitude_ft: None,
            ..madrid()
        };
        let mut out = [0u8; 64];
        let len = report.write_compressed(&mut out).unwrap();
        assert_eq!(&out[..2], b"=h");
        assert_eq!(&out[10..len], b"# !G OxiMesh");
        let position = decode_report(out[0], &out[1..len]).unwrap();
        assert!(near(position.latitude_e7, 40.4168, 30));
        assert!(near(position.longitude_e7, -3.7038, 60));
        assert_eq!(position.symbol_table, b'7');
        assert_eq!(position.altitude_ft, None);
        assert_eq!(position.speed_knots, None);
        assert_eq!(position.comment, b" OxiMesh");

        // The default format is the compressed one.
        let mut default = [0u8; 64];
        let default_len = report.write(&mut default).unwrap();
        assert_eq!(&default[..default_len], &out[..len]);
    }

    #[test]
    fn compressed_altitude_as_ca2rxu_tracker() {
        // APRSPacketLib tools/aprs_vectors.json: altitude in feet and the
        // two base91 bytes CA2RXU's encoder gives for it.
        for (name, _, _, _, _, feet, bytes) in FIXED_POINTS {
            let report = PositionReport {
                altitude_ft: Some(feet),
                comment: b"",
                ..madrid()
            };
            let mut out = [0u8; 32];
            let len = report.write_compressed(&mut out).unwrap();
            assert_eq!(len, 14);
            assert_eq!(&out[11..13], bytes.as_bytes(), "{name}");
            assert_eq!(out[13], b'Q');
            let decoded = decode_report(out[0], &out[1..len]).unwrap();
            let decoded = decoded.altitude_ft.unwrap();
            // One step is 0.2 %, and the encoder rounds down.
            assert!(
                decoded <= feet.max(1) && feet - decoded <= feet / 400 + 1,
                "{name}"
            );
        }
        // floor(log(feet) / log(1.002)) for every altitude, against floats.
        for feet in (1..=999_999).step_by(37) {
            let exact = (f64::from(feet).ln() / 1.002f64.ln()).floor() as u32;
            let ours = altitude_steps(feet);
            // Right at a power of 1.002 the two may round apart by one.
            assert!(ours.abs_diff(exact) <= 1, "{feet} ft");
            assert!(power_q32(ALTITUDE_BASE_Q32, ours) <= u64::from(feet as u32) << 32);
        }
        assert_eq!(altitude_steps(0), 0);
        assert_eq!(altitude_steps(-30), 0);
        assert_eq!(altitude_steps(1), 0);
    }

    #[test]
    fn encode_then_decode_everywhere() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut corners: StdVec<(i32, i32)> = [-90, 0, 90]
            .iter()
            .flat_map(|&lat| [-180, 0, 180].map(|lon| (lat * E7, lon * E7)))
            .collect();
        for _ in 0..20_000 {
            let latitude = (next() % 1_800_000_001) as i32 - 900_000_000;
            let longitude = (next() % 3_600_000_001) as i64 - 1_800_000_000;
            corners.push((latitude, longitude as i32));
        }
        for (latitude_e7, longitude_e7) in corners {
            let report = PositionReport {
                latitude_e7,
                longitude_e7,
                altitude_ft: None,
                comment: b"",
                ..madrid()
            };
            let mut out = [0u8; 32];
            let len = report.write_compressed(&mut out).unwrap();
            let position = decode_report(out[0], &out[1..len]).unwrap();
            assert!((position.latitude_e7 - latitude_e7).abs() <= 27);
            assert!((position.longitude_e7 - longitude_e7).abs() <= 53);

            let len = report.write_uncompressed(&mut out).unwrap();
            assert_eq!(len, 20);
            let position = decode_report(out[0], &out[1..len]).unwrap();
            // Half of 0.01' is 833e-7°.
            assert!((position.latitude_e7 - latitude_e7).abs() <= 834);
            assert!((position.longitude_e7 - longitude_e7).abs() <= 834);
        }
    }

    #[test]
    fn reports_out_of_range_are_refused() {
        let mut out = [0u8; 64];
        for report in [
            PositionReport {
                latitude_e7: 900_000_001,
                ..madrid()
            },
            PositionReport {
                longitude_e7: -1_800_000_001,
                ..madrid()
            },
            PositionReport {
                symbol_table: b'a',
                ..madrid()
            },
            PositionReport {
                symbol_code: b' ',
                ..madrid()
            },
            PositionReport {
                altitude_ft: Some(1_000_000),
                ..madrid()
            },
        ] {
            assert_eq!(report.write_uncompressed(&mut out), Err(Error::Position));
            assert_eq!(report.write_compressed(&mut out), Err(Error::Position));
        }
        let report = PositionReport {
            comment: b"a\nb",
            ..madrid()
        };
        assert_eq!(report.write_compressed(&mut out), Err(Error::Info));
        assert_eq!(
            madrid().write_uncompressed(&mut [0u8; 10]),
            Err(Error::NoSpace)
        );
    }
}
