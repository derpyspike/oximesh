// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Small, allocation-free argument reader for command handlers.
//!
//! Commands are whitespace separated. The reader hands out borrowed tokens so
//! handlers do not need to slice strings by hand and cannot accidentally split
//! UTF-8 in the middle of a character.

use crate::error::CommandError;

/// Borrowed command arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Args<'a> {
    rest: &'a str,
}

impl<'a> Args<'a> {
    /// Creates a reader over the argument text.
    pub const fn new(rest: &'a str) -> Self {
        Self { rest }
    }

    /// True when no non-whitespace argument remains.
    pub fn is_empty(&self) -> bool {
        self.rest.trim().is_empty()
    }

    /// Returns the next whitespace-delimited token.
    pub fn next_token(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..end];
        self.rest = &rest[end..];
        Some(token)
    }

    /// Returns the remaining text after trimming leading whitespace.
    pub fn rest(&self) -> &'a str {
        self.rest.trim_start()
    }

    /// Parses the next token as an unsigned decimal number.
    pub fn next_u32(&mut self) -> Result<u32, CommandError> {
        let token = self.next_token().ok_or(CommandError::MissingArgument)?;
        token.parse().map_err(|_| CommandError::InvalidArgument)
    }

    /// Parses the next token as a signed decimal number.
    pub fn next_i32(&mut self) -> Result<i32, CommandError> {
        let token = self.next_token().ok_or(CommandError::MissingArgument)?;
        token.parse().map_err(|_| CommandError::InvalidArgument)
    }

    /// Parses the next token as a decimal number.
    pub fn next_f32(&mut self) -> Result<f32, CommandError> {
        let token = self.next_token().ok_or(CommandError::MissingArgument)?;
        token.parse().map_err(|_| CommandError::InvalidArgument)
    }

    /// Parses the next token as hex, with or without a `0x` prefix.
    pub fn next_hex_u32(&mut self) -> Result<u32, CommandError> {
        let token = self.next_token().ok_or(CommandError::MissingArgument)?;
        parse_hex_u32(token)
    }

    /// Parses a node id (`!1b2c3de4` or `1b2c3de4`).
    pub fn next_node_id(&mut self) -> Result<u32, CommandError> {
        let token = self.next_token().ok_or(CommandError::MissingArgument)?;
        parse_node_id(token)
    }
}

/// Parses a hex integer with an optional `0x` prefix.
pub fn parse_hex_u32(token: &str) -> Result<u32, CommandError> {
    let token = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
        .unwrap_or(token);
    u32::from_str_radix(token, 16).map_err(|_| CommandError::InvalidArgument)
}

/// Parses a node id with an optional `!` prefix.
pub fn parse_node_id(token: &str) -> Result<u32, CommandError> {
    parse_hex_u32(token.strip_prefix('!').unwrap_or(token))
}

/// C `strtoul(text, NULL, 0)`: base from the prefix (`0x` hex, `0`
/// octal, else decimal), digits up to the first other character.
pub fn strtoul_base0(text: &str) -> u64 {
    let text = text.trim_start_matches([' ', '\t']);
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_hexdigit()));
    let (radix, digits) = match hex {
        Some(rest) => (16, rest),
        None if text.starts_with('0') => (8, text),
        None => (10, text),
    };
    let mut value: u64 = 0;
    for digit in digits.chars().map_while(|c| c.to_digit(radix)) {
        value = value
            .wrapping_mul(u64::from(radix))
            .wrapping_add(u64::from(digit));
    }
    if negative {
        value.wrapping_neg()
    } else {
        value
    }
}

/// A plain decimal number (`-12.345`, `+7`, `.5`): sign, digits, an
/// optional fraction, no exponent; `None` for anything else.
///
/// Used instead of `str::parse::<f64>`, whose tables cost about 14 KiB of
/// the Wio's flash. Up to 15 significant digits are exact: the integer
/// mantissa divided by an exact power of ten rounds correctly, as
/// `str::parse` does; further digits are dropped.
pub fn parse_decimal(text: &str) -> Option<f64> {
    const POW10: [f64; 16] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
    ];
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let mut mantissa: u64 = 0;
    let mut significant = 0usize;
    let mut fraction_digits = 0usize;
    let mut integer_dropped = 0usize;
    let mut seen_digit = false;
    let mut seen_dot = false;
    for byte in digits.bytes() {
        match byte {
            b'0'..=b'9' => {
                seen_digit = true;
                if significant < 15 {
                    mantissa = mantissa * 10 + u64::from(byte - b'0');
                    if mantissa != 0 {
                        significant += 1;
                    }
                    if seen_dot {
                        fraction_digits += 1;
                    }
                } else if !seen_dot {
                    integer_dropped += 1;
                }
            }
            b'.' if !seen_dot => seen_dot = true,
            _ => return None,
        }
    }
    if !seen_digit {
        return None;
    }
    let mut value = mantissa as f64;
    // Leading fraction zeros can take this past the table.
    while fraction_digits > 15 {
        value /= POW10[15];
        fraction_digits -= 15;
    }
    value /= POW10[fraction_digits];
    for _ in 0..integer_dropped {
        value *= 10.0;
    }
    Some(if negative { -value } else { value })
}

/// C `atof`: the longest leading decimal number, 0 without one.
pub fn atof(text: &str) -> f32 {
    let text = text.trim_start_matches([' ', '\t']);
    let mut end = 0;
    let bytes = text.as_bytes();
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        end = 1;
    }
    let mut dot = false;
    while let Some(&byte) = bytes.get(end) {
        if byte.is_ascii_digit() || (byte == b'.' && !dot) {
            dot |= byte == b'.';
            end += 1;
        } else {
            break;
        }
    }
    parse_decimal(&text[..end]).unwrap_or(0.0) as f32
}

/// A number that must be there and in `range`: C `strtol` semantics (leading
/// spaces, a sign, the leading digits), but `None` when there are no digits
/// or the value is out of range, where C++ `atoi` applied 0 or a truncated
/// value (review NX-10).
pub fn number_in(text: &str, range: core::ops::RangeInclusive<i64>) -> Option<i64> {
    strtol(text).0.filter(|value| range.contains(value))
}

/// C `atoi`: leading spaces, an optional sign and the leading digits; 0
/// when there are none. Out-of-range values saturate at `i32::MIN` /
/// `i32::MAX`, as the C++ targets' `strtol` (32-bit `long`) does, so a huge
/// number fails a range check instead of becoming 0 (review NX-11).
pub fn atoi(text: &str) -> i32 {
    let text = text.trim_start_matches(' ');
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let mut value: i64 = 0;
    for digit in digits.bytes().take_while(u8::is_ascii_digit) {
        value = (value * 10 + i64::from(digit - b'0')).min(i64::from(u32::MAX) + 1);
    }
    let value = if negative { -value } else { value };
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// C `strtol` (base 10): leading spaces, an optional sign and the digits.
/// The value (`None` without digits, like C's `end == text`) and the text
/// after the digits. Too many digits saturate; every caller range-checks.
pub fn strtol(text: &str) -> (Option<i64>, &str) {
    let trimmed = text.trim_start_matches(' ');
    let unsigned = trimmed
        .strip_prefix('-')
        .or_else(|| trimmed.strip_prefix('+'))
        .unwrap_or(trimmed);
    let digits = unsigned
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(unsigned.len());
    if digits == 0 {
        return (None, text);
    }
    let end = trimmed.len() - unsigned.len() + digits;
    let value = trimmed[..end]
        .parse::<i64>()
        .unwrap_or(if trimmed.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        });
    (Some(value), &trimmed[end..])
}

/// C++ `NexusModule::skipToken`: the text after the first token and the
/// spaces that follow it.
pub fn skip_token(text: &str) -> &str {
    let text = text.trim_start_matches(' ');
    let end = text.find(' ').unwrap_or(text.len());
    text[end..].trim_start_matches(' ')
}

/// The first `max` bytes of `text`, cut back to a character boundary, so a
/// multi-byte character at the cut cannot panic the slice (C++ copies bytes
/// into a fixed buffer; Rust must not split a character).
pub fn capped(text: &str, max: usize) -> &str {
    &text[..crate::response::floor_char_boundary(text, max)]
}

/// Whether `text` starts with the ASCII `prefix`, ignoring case. Unlike
/// `text[..n].eq_ignore_ascii_case(..)`, it cannot panic on a multi-byte
/// character at byte `n`.
pub fn starts_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

#[cfg(test)]
mod tests {
    #[test]
    fn atoi_is_c_atoi_and_saturates() {
        use super::atoi;
        assert_eq!(atoi("  42abc"), 42);
        assert_eq!(atoi("-7"), -7);
        assert_eq!(atoi("+3"), 3);
        assert_eq!(atoi("abc"), 0);
        assert_eq!(atoi(""), 0);
        assert_eq!(atoi("99999999999"), i32::MAX);
        assert_eq!(atoi("-99999999999"), i32::MIN);
        assert_eq!(atoi("-2147483648"), i32::MIN);
        assert_eq!(atoi("2147483647"), i32::MAX);
    }

    #[test]
    fn parse_decimal_matches_str_parse() {
        for text in [
            "0",
            "-0",
            "7",
            "+7",
            ".5",
            "5.",
            "869.525",
            "-12.345",
            "4807.038",
            "01131.000",
            "0.000001",
            "123456789012345",
            "1234567890.12345",
            "3.14159265358979",
        ] {
            assert_eq!(
                super::parse_decimal(text),
                text.parse::<f64>().ok(),
                "{text}"
            );
        }
        for text in ["", "-", ".", "1.2.3", "1e5", "12a", " 1", "inf", "nan"] {
            assert_eq!(super::parse_decimal(text), None, "{text}");
        }
        let tiny = super::parse_decimal("0.0000000000000000012").unwrap();
        assert!((tiny - 1.2e-18).abs() < 1e-30, "{tiny}");
        // Past 15 significant digits the rest is dropped.
        assert_eq!(
            super::parse_decimal("12345678901234567"),
            Some(12345678901234500.0)
        );
    }

    use super::{parse_hex_u32, parse_node_id, Args};

    #[test]
    fn reads_tokens_and_remaining_text() {
        let mut args = Args::new("  TIER   STATUS  now ");
        assert_eq!(args.next_token(), Some("TIER"));
        assert_eq!(args.next_token(), Some("STATUS"));
        assert_eq!(args.rest(), "now ");
        assert_eq!(args.next_token(), Some("now"));
        assert!(args.is_empty());
        assert_eq!(args.next_token(), None);
    }

    #[test]
    fn parses_numbers_and_node_ids() {
        let mut args = Args::new("42 -7 1.5 0x2a !1b2c3de4");
        assert_eq!(args.next_u32().unwrap(), 42);
        assert_eq!(args.next_i32().unwrap(), -7);
        assert_eq!(args.next_f32().unwrap(), 1.5);
        assert_eq!(args.next_hex_u32().unwrap(), 0x2a);
        assert_eq!(args.next_node_id().unwrap(), 0x1b2c_3de4);
    }

    #[test]
    fn rejects_bad_values_without_panicking() {
        assert_eq!(
            parse_hex_u32("nope"),
            Err(crate::CommandError::InvalidArgument)
        );
        assert_eq!(
            parse_node_id("!x"),
            Err(crate::CommandError::InvalidArgument)
        );
        let mut args = Args::new("");
        assert_eq!(args.next_u32(), Err(crate::CommandError::MissingArgument));
    }
}
