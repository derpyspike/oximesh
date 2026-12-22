// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Wrap-safe millisecond time.
//!
//! The C++ firmware uses 32-bit `millis()` values and a `Throttle` helper.
//! Both are wraparound-sensitive: comparing `now > deadline` directly gives a
//! wrong answer for roughly half of the 32-bit range.
//!
//! The rule used here is "subtract first". `now.wrapping_sub(start)` is the
//! elapsed time even when the counter wrapped, as long as the interval is
//! shorter than half the range (about 24.8 days at 1 ms per tick). That is
//! true for every timer in the firmware.
//!
//! Protocol code takes a [`Millis`] value instead of reading a clock, so host
//! tests can reproduce a wrap or a missed deadline exactly.

#![forbid(unsafe_code)]
#![no_std]

pub mod tz;

/// A millisecond timestamp from a free-running 32-bit counter.
///
/// The field is private on purpose: callers should use [`Self::from_millis`]
/// and the comparison helpers, not raw arithmetic.
// Deliberately not `Ord`/`PartialOrd`: raw timestamp ordering is not
// wrap-safe. Use `elapsed_since`, `is_within`, `has_elapsed` or
// `deadline_passed` instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Millis(u32);

impl Millis {
    /// Zero milliseconds. This is the boot value of the firmware clock.
    pub const ZERO: Self = Self(0);

    /// Wraps a raw millisecond counter value.
    pub const fn from_millis(value: u32) -> Self {
        Self(value)
    }

    /// Returns the raw counter value, for logging and persistence only.
    pub const fn as_millis(self) -> u32 {
        self.0
    }

    /// Adds an interval, wrapping at the 32-bit boundary.
    pub const fn wrapping_add(self, interval_ms: u32) -> Self {
        Self(self.0.wrapping_add(interval_ms))
    }

    /// Returns the time elapsed since `earlier`, wrapping correctly.
    pub const fn elapsed_since(self, earlier: Self) -> u32 {
        self.0.wrapping_sub(earlier.0)
    }

    /// True while less than `interval_ms` has passed since `start`.
    ///
    /// `start` must be in the past within half the counter range. A zero
    /// interval is never "within"; use [`Self::has_elapsed`] for that case.
    pub const fn is_within(self, start: Self, interval_ms: u32) -> bool {
        self.elapsed_since(start) < interval_ms
    }

    /// True once at least `interval_ms` has passed since `start`.
    ///
    /// This is the complement of [`Self::is_within`] for a start in the past.
    pub const fn has_elapsed(self, start: Self, interval_ms: u32) -> bool {
        self.elapsed_since(start) >= interval_ms
    }

    /// True once an absolute deadline has been reached.
    ///
    /// Deadlines decode "inactive" as zero in several parts of the C++ code.
    /// The caller must test that sentinel before calling this helper; zero is
    /// always far in the past and would look expired.
    ///
    /// The helper uses half the counter range as the past/future split. A
    /// deadline exactly 2^31 ms away is treated as not yet reached, which is
    /// the safe choice for boot and sleep timers.
    pub const fn deadline_passed(self, deadline: Self) -> bool {
        self.0.wrapping_sub(deadline.0) < 0x8000_0000
    }
}

/// A reusable interval timer.
///
/// `Throttle` mirrors the C++ helper of the same name. It records the last
/// time an action fired and answers whether an interval has elapsed since
/// then. It never reads a clock itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct Throttle {
    last: Millis,
}

impl Throttle {
    /// Creates a throttle whose last action was at boot (millisecond zero).
    pub const fn new() -> Self {
        Self { last: Millis::ZERO }
    }

    /// Creates a throttle with an explicit last-action timestamp.
    ///
    /// Useful when the caller restores a deadline from persisted state.
    pub const fn from_millis(last_ms: u32) -> Self {
        Self {
            last: Millis::from_millis(last_ms),
        }
    }

    /// Returns the last-action timestamp.
    pub const fn last(&self) -> Millis {
        self.last
    }

    /// Re-arms the throttle so the next interval starts at `now`.
    pub fn reset(&mut self, now: Millis) {
        self.last = now;
    }

    /// True while the interval has not elapsed yet.
    pub fn is_within(&self, now: Millis, interval_ms: u32) -> bool {
        now.is_within(self.last, interval_ms)
    }

    /// True once the interval has elapsed.
    pub fn has_elapsed(&self, now: Millis, interval_ms: u32) -> bool {
        now.has_elapsed(self.last, interval_ms)
    }

    /// Fires once per interval and updates the timestamp.
    ///
    /// Returns `true` on the call that fired. The caller supplies `now`, which
    /// keeps the helper testable and avoids a hidden clock read.
    pub fn fire(&mut self, now: Millis, interval_ms: u32) -> bool {
        if self.has_elapsed(now, interval_ms) {
            self.last = now;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Millis, Throttle};

    #[test]
    fn elapsed_survives_counter_wrap() {
        let start = Millis::from_millis(0xFFFF_FFF0);
        let now = Millis::from_millis(0x10);

        assert_eq!(now.elapsed_since(start), 0x20);
        assert!(now.is_within(start, 0x21));
        assert!(!now.is_within(start, 0x20));
        assert!(now.has_elapsed(start, 0x20));
        assert!(!now.has_elapsed(start, 0x21));
    }

    #[test]
    fn throttle_fires_once_per_interval_across_wrap() {
        let mut throttle = Throttle::from_millis(0xFFFF_FFF0);

        assert!(!throttle.fire(Millis::from_millis(0x05), 0x20));
        assert!(throttle.fire(Millis::from_millis(0x10), 0x20));
        assert!(!throttle.fire(Millis::from_millis(0x11), 0x20));
        assert!(throttle.fire(Millis::from_millis(0x30), 0x20));
    }

    #[test]
    fn deadline_handles_a_wrapped_counter() {
        let deadline = Millis::from_millis(0xFFFF_FFF0);

        // Before the deadline.
        assert!(!Millis::from_millis(0xFFFF_FFEF).deadline_passed(deadline));

        // At and after the deadline, including the other side of the wrap.
        assert!(Millis::from_millis(0xFFFF_FFF0).deadline_passed(deadline));
        assert!(Millis::from_millis(0x0A).deadline_passed(deadline));
        assert!(Millis::from_millis(0x10).deadline_passed(deadline));

        // A deadline on the far side of the wrap is still in the future.
        let future = Millis::from_millis(0x10);
        assert!(!Millis::from_millis(0xFFFF_FFF0).deadline_passed(future));
    }
}
