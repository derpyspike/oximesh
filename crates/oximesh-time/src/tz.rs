// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! POSIX `TZ` strings, as Meshtastic's `device.tzdef` holds them
//! (`CET-1CEST,M3.5.0,M10.5.0/3`): the UTC offset at a given moment,
//! daylight saving included.
//!
//! Format (POSIX.1, `TZ` environment variable): `std offset [dst [offset]
//! [,start[/time],end[/time]]]`. Names are three or more letters or quoted
//! in `<>`; offsets are hours west of UTC (`-1` is UTC+1); the DST offset
//! defaults to one hour ahead of standard time; dates are `Mm.w.d`, `Jn`
//! (1-365, February 29 never counted) or `n` (0-365); times default to
//! 02:00 and may be negative or past 24 h. DST without rules uses the US
//! rules (`M3.2.0,M11.1.0`), as glibc does.

/// A parsed zone. Offsets are seconds east of UTC (local = UTC + offset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tz {
    std_offset: i32,
    dst: Option<Dst>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dst {
    offset: i32,
    start: Rule,
    end: Rule,
}

/// A transition: a date and a local time (seconds) on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rule {
    date: Date,
    time: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Date {
    /// `Jn`: day 1-365, February 29 never counted.
    Julian(u16),
    /// `n`: day 0-365, February 29 counted in leap years.
    Zero(u16),
    /// `Mm.w.d`: day `d` (0 = Sunday) of week `w` (5 = last) of month `m`.
    Month { month: u8, week: u8, day: u8 },
}

impl Tz {
    /// UTC.
    pub const UTC: Self = Self {
        std_offset: 0,
        dst: None,
    };

    /// Parses a POSIX `TZ` string; `None` if it is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let mut p = Parser {
            s: text.as_bytes(),
            i: 0,
        };
        p.name()?;
        let std_offset = -p.offset()?;
        if p.done() {
            return Some(Self {
                std_offset,
                dst: None,
            });
        }
        p.name()?;
        let offset = if p.peek().is_some_and(|c| c != b',') {
            -p.offset()?
        } else {
            std_offset + 3600
        };
        let (start, end) = if p.done() {
            (
                Rule {
                    date: Date::Month {
                        month: 3,
                        week: 2,
                        day: 0,
                    },
                    time: 7200,
                },
                Rule {
                    date: Date::Month {
                        month: 11,
                        week: 1,
                        day: 0,
                    },
                    time: 7200,
                },
            )
        } else {
            p.expect(b',')?;
            let start = p.rule()?;
            p.expect(b',')?;
            let end = p.rule()?;
            (start, end)
        };
        p.done().then_some(Self {
            std_offset,
            dst: Some(Dst { offset, start, end }),
        })
    }

    /// The offset east of UTC, in seconds, at `utc` (Unix seconds).
    pub fn offset_at(&self, utc: i64) -> i32 {
        let Some(dst) = self.dst else {
            return self.std_offset;
        };
        let year = civil_from_days((utc + i64::from(self.std_offset)).div_euclid(86_400)).0;
        // The start is in local standard time, the end in local DST time.
        let start = dst.start.local_seconds(year) - i64::from(self.std_offset);
        let end = dst.end.local_seconds(year) - i64::from(dst.offset);
        let summer = if start < end {
            start <= utc && utc < end
        } else {
            // Southern hemisphere: DST spans the new year.
            utc < end || start <= utc
        };
        if summer {
            dst.offset
        } else {
            self.std_offset
        }
    }

    /// Local time at `utc`, as seconds on the local clock since the epoch.
    pub fn local(&self, utc: i64) -> i64 {
        utc + i64::from(self.offset_at(utc))
    }
}

impl Rule {
    /// Seconds since the epoch, on the local clock, of this rule in `year`.
    fn local_seconds(&self, year: i64) -> i64 {
        let jan1 = days_from_civil(year, 1, 1);
        let day = match self.date {
            Date::Julian(n) => {
                let n = i64::from(n);
                jan1 + n - 1 + i64::from(is_leap(year) && n >= 60)
            }
            Date::Zero(n) => jan1 + i64::from(n),
            Date::Month { month, week, day } => {
                let first = days_from_civil(year, i64::from(month), 1);
                let next = if month == 12 {
                    days_from_civil(year + 1, 1, 1)
                } else {
                    days_from_civil(year, i64::from(month) + 1, 1)
                };
                let mut date = first + (i64::from(day) - weekday(first)).rem_euclid(7);
                date += 7 * (i64::from(week) - 1);
                while date >= next {
                    date -= 7;
                }
                date
            }
        };
        day * 86_400 + i64::from(self.time)
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn done(&self) -> bool {
        self.i == self.s.len()
    }

    fn expect(&mut self, c: u8) -> Option<()> {
        (self.peek() == Some(c)).then(|| self.i += 1)
    }

    /// `ABC` (three or more letters) or `<+03>`.
    fn name(&mut self) -> Option<()> {
        let start = self.i;
        if self.expect(b'<').is_some() {
            while self.peek().is_some_and(|c| c != b'>') {
                self.i += 1;
            }
            self.expect(b'>')?;
            return (self.i - start >= 5).then_some(());
        }
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        (self.i - start >= 3).then_some(())
    }

    fn number(&mut self, max: u32) -> Option<u32> {
        let start = self.i;
        let mut value = 0u32;
        while let Some(c) = self.peek().filter(u8::is_ascii_digit) {
            value = value.checked_mul(10)?.checked_add(u32::from(c - b'0'))?;
            self.i += 1;
        }
        (self.i > start && value <= max).then_some(value)
    }

    /// `[+-]hh[:mm[:ss]]` in seconds, `hours` at most.
    fn hms(&mut self, hours: u32) -> Option<i32> {
        let sign = match self.peek() {
            Some(b'-') => {
                self.i += 1;
                -1
            }
            Some(b'+') => {
                self.i += 1;
                1
            }
            _ => 1,
        };
        let mut seconds = self.number(hours)? * 3600;
        if self.expect(b':').is_some() {
            seconds += self.number(59)? * 60;
            if self.expect(b':').is_some() {
                seconds += self.number(59)?;
            }
        }
        Some(sign * seconds as i32)
    }

    /// A zone offset: hours west of UTC.
    fn offset(&mut self) -> Option<i32> {
        self.hms(24)
    }

    fn rule(&mut self) -> Option<Rule> {
        let date = match self.peek()? {
            b'J' => {
                self.i += 1;
                Date::Julian(self.number(365).filter(|&n| n >= 1)? as u16)
            }
            b'M' => {
                self.i += 1;
                let month = self.number(12).filter(|&m| m >= 1)? as u8;
                self.expect(b'.')?;
                let week = self.number(5).filter(|&w| w >= 1)? as u8;
                self.expect(b'.')?;
                let day = self.number(6)? as u8;
                Date::Month { month, week, day }
            }
            _ => Date::Zero(self.number(365)? as u16),
        };
        let time = if self.expect(b'/').is_some() {
            self.hms(167)?
        } else {
            7200
        };
        Some(Rule { date, time })
    }
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `(year, month, day)` of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// 0 = Sunday.
fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unix seconds of a UTC date and time.
    fn utc(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> i64 {
        days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60
    }

    #[test]
    fn berlin_switches_on_the_last_sundays_of_march_and_october() {
        let tz = Tz::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // 2026: DST from 29 March 01:00 UTC to 25 October 01:00 UTC.
        assert_eq!(tz.offset_at(utc(2026, 1, 15, 12, 0)), 3600);
        assert_eq!(tz.offset_at(utc(2026, 3, 29, 0, 59)), 3600);
        assert_eq!(tz.offset_at(utc(2026, 3, 29, 1, 0)), 7200);
        assert_eq!(tz.offset_at(utc(2026, 7, 1, 12, 0)), 7200);
        assert_eq!(tz.offset_at(utc(2026, 10, 25, 0, 59)), 7200);
        assert_eq!(tz.offset_at(utc(2026, 10, 25, 1, 0)), 3600);
        assert_eq!(tz.offset_at(utc(2026, 12, 5, 21, 0)), 3600);
    }

    #[test]
    fn madrid_has_the_same_rules_and_utc_has_none() {
        assert_eq!(
            Tz::parse("CET-1CEST,M3.5.0,M10.5.0/3"),
            Tz::parse("CET-1CEST,M3.5.0/2,M10.5.0/3")
        );
        assert_eq!(Tz::parse("UTC0"), Some(Tz::UTC));
        assert_eq!(Tz::parse("GMT0").unwrap().offset_at(0), 0);
    }

    #[test]
    fn new_york_and_its_default_rules() {
        let tz = Tz::parse("EST5EDT,M3.2.0,M11.1.0").unwrap();
        assert_eq!(tz, Tz::parse("EST5EDT").unwrap());
        assert_eq!(tz.offset_at(utc(2026, 1, 15, 12, 0)), -5 * 3600);
        // 8 March 2026, 02:00 EST = 07:00 UTC.
        assert_eq!(tz.offset_at(utc(2026, 3, 8, 6, 59)), -5 * 3600);
        assert_eq!(tz.offset_at(utc(2026, 3, 8, 7, 0)), -4 * 3600);
    }

    #[test]
    fn southern_hemisphere_dst_spans_the_new_year() {
        // Sydney: DST from the first Sunday of October to the first of April.
        let tz = Tz::parse("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
        assert_eq!(tz.offset_at(utc(2026, 1, 15, 0, 0)), 11 * 3600);
        assert_eq!(tz.offset_at(utc(2026, 7, 15, 0, 0)), 10 * 3600);
        assert_eq!(tz.offset_at(utc(2026, 12, 15, 0, 0)), 11 * 3600);
    }

    #[test]
    fn quoted_names_minutes_and_julian_days() {
        let tz = Tz::parse("<+0530>-5:30").unwrap();
        assert_eq!(tz.offset_at(0), 5 * 3600 + 1800);
        let tz = Tz::parse("<-03>3").unwrap();
        assert_eq!(tz.local(utc(2026, 1, 1, 2, 0)), utc(2025, 12, 31, 23, 0));
        // J60 is 1 March every year.
        let tz = Tz::parse("XST0XDT,J60/0,J300/0").unwrap();
        assert_eq!(tz.offset_at(utc(2028, 2, 29, 12, 0)), 0);
        assert_eq!(tz.offset_at(utc(2028, 3, 1, 12, 0)), 3600);
    }

    #[test]
    fn garbage_is_refused() {
        for text in [
            "",
            "CET",
            "CE-1",
            "CET-1CEST,M3.5",
            "CET-1CEST,M13.1.0,M10.5.0",
            "CET-x",
        ] {
            assert_eq!(Tz::parse(text), None, "{text}");
        }
    }

    #[test]
    fn civil_round_trips() {
        for days in [-1, 0, 1, 59, 365, 10_957, 20_427, 24_837] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(weekday(days_from_civil(2026, 12, 5)), 6); // Saturday
    }
}
