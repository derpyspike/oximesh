// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Fixed-point printing of floats without core's float formatting (Grisu,
//! Dragon and their tables: about 6.7 KB of nRF52 flash).
//!
//! `write!(out, "{:.1}", Fixed(snr))` prints what `{:.1}` of the float
//! prints: an `f32` scaled by 10^N (N <= 12) is exact in `f64`, so rounding
//! it half to even gives Rust's correctly rounded digits. Width, fill,
//! alignment, `+` and `0` flags are honoured as for a number.

use core::fmt::{self, Alignment, Display, Formatter, Write as _};

/// A float printed with the format's precision (0 decimals without one).
#[derive(Clone, Copy, Debug)]
pub struct Fixed<T>(pub T);

impl Display for Fixed<f32> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fixed(f64::from(self.0), f)
    }
}

/// An `f64` scaled by 10^N is not always exact: a value a hair off a
/// rounding tie may round the other way than `{:.N}`. Exact for the `f32`s
/// and short decimals Nexus prints.
impl Display for Fixed<f64> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fixed(self.0, f)
    }
}

/// A reference prints as its value.
impl<T: Copy> Display for Fixed<&T>
where
    Fixed<T>: Display,
{
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Fixed(*self.0).fmt(f)
    }
}

const POW10: [u64; 13] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
];

fn fixed(value: f64, f: &mut Formatter<'_>) -> fmt::Result {
    let mut text: heapless::String<56> = heapless::String::new();
    let negative = value.is_sign_negative() && !value.is_nan();
    if value.is_nan() {
        let _ = text.push_str("NaN");
    } else if value.is_infinite() {
        let _ = text.push_str("inf");
    } else {
        let decimals = f.precision().unwrap_or(0).min(POW10.len() - 1);
        let scale = u128::from(POW10[decimals]);
        let abs = value.abs();
        // (whole part, decimals as an integer below `scale`)
        let (int, frac) = if abs >= 4_503_599_627_370_496.0 {
            // From 2^52 up a float is a whole number: printed as it is.
            (abs as u128, 0)
        } else {
            let scaled = abs * scale as f64;
            // Half to even, as Rust's (correctly rounded) float formatting.
            let mut n = scaled as u128;
            let rest = scaled - n as f64;
            if rest > 0.5 || (rest == 0.5 && n % 2 == 1) {
                n += 1;
            }
            (n / scale, n % scale)
        };
        let _ = write!(text, "{int}");
        if decimals > 0 {
            let _ = write!(text, ".{frac:0width$}", width = decimals);
        }
    }
    let sign = if negative {
        "-"
    } else if f.sign_plus() {
        "+"
    } else {
        ""
    };
    let len = sign.len() + text.len();
    let pad = f.width().unwrap_or(0).saturating_sub(len);
    if f.sign_aware_zero_pad() {
        f.write_str(sign)?;
        for _ in 0..pad {
            f.write_char('0')?;
        }
        return f.write_str(&text);
    }
    let (before, after) = match f.align() {
        Some(Alignment::Left) => (0, pad),
        Some(Alignment::Center) => (pad / 2, pad - pad / 2),
        Some(Alignment::Right) | None => (pad, 0),
    };
    let fill = f.fill();
    for _ in 0..before {
        f.write_char(fill)?;
    }
    f.write_str(sign)?;
    f.write_str(&text)?;
    for _ in 0..after {
        f.write_char(fill)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::format;

    use super::Fixed;

    #[test]
    fn prints_what_rust_prints_for_f32() {
        // A deterministic spread of f32 values, ties and edge cases.
        let mut values: std::vec::Vec<f32> = std::vec![
            0.0,
            -0.0,
            0.5,
            1.5,
            2.5,
            -0.5,
            0.25,
            0.35,
            0.05,
            -0.04,
            1e-7,
            123.455,
            -7.25,
            99.95,
            // Just below 99.95.
            f32::from_bits(99.95f32.to_bits() - 1),
            1_000_000.5,
            16_777_216.0,
            4.0e9,
            f32::MAX,
            f32::MIN_POSITIVE,
        ];
        let mut x: u32 = 0x1234_5678;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let v = f32::from_bits(x);
            if v.is_finite() && v.abs() < 1.0e12 {
                values.push(v);
            }
            // Short decimals, as sensors give.
            values.push((x % 2_000_001) as f32 / 1000.0 - 1000.0);
        }
        for v in values {
            for d in 0..=5 {
                assert_eq!(
                    format!("{:.*}", d, Fixed(v)),
                    format!("{:.*}", d, v),
                    "{v:?} with {d} decimals"
                );
            }
        }
    }

    #[test]
    fn width_fill_and_flags_as_for_a_number() {
        let v = -3.25f32;
        for (ours, rust) in [
            (format!("{:8.1}", Fixed(v)), format!("{:8.1}", v)),
            (format!("{:<8.1}|", Fixed(v)), format!("{:<8.1}|", v)),
            (format!("{:^9.2}|", Fixed(v)), format!("{:^9.2}|", v)),
            (format!("{:08.1}", Fixed(v)), format!("{:08.1}", v)),
            (format!("{:+.1}", Fixed(2.0f32)), format!("{:+.1}", 2.0f32)),
            (
                format!("{:*>7.0}", Fixed(12.5f32)),
                format!("{:*>7.0}", 12.5f32),
            ),
            (
                format!("{:.1}", Fixed(f32::NAN)),
                format!("{:.1}", f32::NAN),
            ),
            (
                format!("{:.1}", Fixed(f32::INFINITY)),
                format!("{:.1}", f32::INFINITY),
            ),
            (
                format!("{:.1}", Fixed(f32::NEG_INFINITY)),
                format!("{:.1}", f32::NEG_INFINITY),
            ),
        ] {
            assert_eq!(ours, rust);
        }
    }
}
