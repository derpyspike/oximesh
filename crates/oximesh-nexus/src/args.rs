// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Small, allocation-free argument reader for command handlers.
//!
//! Commands are whitespace separated. The reader hands out borrowed tokens so
//! handlers do not need to slice strings by hand and cannot accidentally split
//! UTF-8 in the middle of a character.

use core::fmt::Write as _;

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
    hex(token, 8)
        .map(|value| value as u32)
        .ok_or(CommandError::InvalidArgument)
}

/// Parses a node id with an optional `!` prefix.
pub fn parse_node_id(token: &str) -> Result<u32, CommandError> {
    parse_hex_u32(token)
}

/// C++ `nexus::parseHex`: 1 to `max_digits` hex digits after an optional
/// `!`, `*` or `0x`, and nothing else.
pub fn hex(text: &str, max_digits: usize) -> Option<u64> {
    let text = text.trim_matches(' ');
    let digits = ["!", "*", "0x", "0X"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .unwrap_or(text);
    let valid = digits.len() <= max_digits && !digits.starts_with('+');
    u64::from_str_radix(digits, 16).ok().filter(|_| valid)
}

/// The relay byte in `text`, always hex as the replies show it; a whole node
/// ID stands for its last byte.
pub fn relay_id(text: &str) -> Option<u8> {
    hex(text, 8).map(|id| id as u8)
}

/// The reply to what [`relay_id`] refuses (C++ text).
pub fn not_a_relay(out: &mut crate::response::Response, text: &str) -> core::fmt::Result {
    write!(out, "OM: '{}' is not a hex relay ID", capped(text, 20))
}

/// A whole number and nothing else, spaces around it aside; base 0 takes
/// `0x` hex, leading-0 octal or decimal, as C.
pub fn whole_number(text: &str, base: u32) -> Option<i64> {
    let text = text.trim_matches(' ');
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (radix, digits) = if base != 0 {
        (base, digits)
    } else if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, hex)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, &digits[1..])
    } else {
        (10, digits)
    };
    // `from_str_radix` would take a second sign.
    if digits.starts_with(['+', '-']) {
        return None;
    }
    let value = i64::from_str_radix(digits, radix).ok()?;
    Some(if negative { -value } else { value })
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

/// The first word of `text` as a whole number in `range`.
pub fn number_in(text: &str, range: core::ops::RangeInclusive<i64>) -> Option<i64> {
    let word = text.trim_start_matches(' ').split(' ').next()?;
    whole_number(word, 10).filter(|value| range.contains(value))
}

/// `ON`/`1` or `OFF`/`0`. Anything else gets an error and `None`: C++ took
/// a typo as OFF.
pub fn on_off(out: &mut crate::response::Response, text: &str) -> Option<bool> {
    let is = |name: &str| text.eq_ignore_ascii_case(name);
    if is("ON") || is("1") {
        return Some(true);
    }
    if is("OFF") || is("0") {
        return Some(false);
    }
    let _ = write!(out, "OM: '{text}' is not ON or OFF. Not set.");
    None
}

/// The first word of `text` as a whole number. Anything else is
/// `i32::MIN`, which every range check refuses: C++ `atoi` made a typo 0 and
/// the command applied it.
pub fn int(text: &str) -> i32 {
    number_in(text, i64::from(i32::MIN)..=i64::from(i32::MAX)).map_or(i32::MIN, |v| v as i32)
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
    fn a_typo_is_no_number() {
        use super::{hex, int, number_in, relay_id, whole_number};
        assert_eq!(int("  42 abc"), 42);
        assert_eq!(int("-7"), -7);
        assert_eq!(int("2147483647"), i32::MAX);
        for wrong in ["", "abc", "42abc", "0x10", "--5", "-+5", "99999999999"] {
            assert_eq!(int(wrong), i32::MIN, "{wrong}");
        }
        assert_eq!(number_in("5 7", 0..=7), Some(5));
        assert_eq!(number_in("8", 0..=7), None);

        assert_eq!(whole_number(" 0x2B ", 0), Some(0x2B));
        assert_eq!(whole_number("022", 0), Some(18));
        assert_eq!(whole_number("18", 0), Some(18));
        for wrong in ["", "0x", "0xZZ", "7a", "1 2", "-"] {
            assert_eq!(whole_number(wrong, 0), None, "{wrong}");
        }

        assert_eq!(hex("0x1F", 16), Some(0x1F));
        assert_eq!(hex("!0a1b2c67", 8), Some(0x0a1b_2c67));
        for wrong in ["", "zz", "ffzz", "+f", "-1", "1ffffffffffffffff"] {
            assert_eq!(hex(wrong, 16), None, "{wrong}");
        }
        assert_eq!(relay_id("*a4"), Some(0xA4));
        assert_eq!(relay_id("!0a1b2c67"), Some(0x67));
        assert_eq!(relay_id("240"), Some(0x40));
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
