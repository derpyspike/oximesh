// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Token-bucket rate limits, as C++ Nexus `checkRateLimit`.
//!
//! A limit is in packets per hour, and a bucket holds at most one hour's
//! worth. Every check refills all buckets for the time since the last
//! check, then spends one token from the packet's bucket or drops it. The
//! f32 maths is C++'s, so both firmwares drop the same packets.

/// Lifetime counters of one bucket (C++ `rl_seen_*`, `rl_pass_*`, `rl_drop_*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Packets checked against the bucket.
    pub seen: u32,
    /// Packets that had a token.
    pub passed: u32,
    /// Packets dropped for lack of one.
    pub dropped: u32,
}

/// `N` buckets with their tokens and counters. Tokens start at 0, like C++
/// after boot; the first check refills them for the whole uptime.
#[derive(Clone, Copy, Debug)]
pub struct RateLimiter<const N: usize> {
    tokens: [f32; N],
    last_refill_ms: u32,
    counters: [Counters; N],
}

impl<const N: usize> Default for RateLimiter<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> RateLimiter<N> {
    /// Empty buckets, zero counters.
    pub const fn new() -> Self {
        Self {
            tokens: [0.0; N],
            last_refill_ms: 0,
            counters: [Counters {
                seen: 0,
                passed: 0,
                dropped: 0,
            }; N],
        }
    }

    /// Spends a token from `bucket` if it has one. `limits` are every
    /// bucket's packets per hour; `now_ms` is the uptime clock.
    pub fn allow(&mut self, bucket: usize, limits: &[u16; N], now_ms: u32) -> bool {
        let elapsed = now_ms.wrapping_sub(self.last_refill_ms);
        self.last_refill_ms = now_ms;
        let hours = elapsed as f32 / 3_600_000.0;
        for (tokens, &limit) in self.tokens.iter_mut().zip(limits) {
            let limit = f32::from(limit);
            *tokens += hours * limit;
            if *tokens > limit {
                *tokens = limit;
            }
        }

        let counters = &mut self.counters[bucket];
        counters.seen = counters.seen.wrapping_add(1);
        if self.tokens[bucket] >= 1.0 {
            self.tokens[bucket] -= 1.0;
            counters.passed = counters.passed.wrapping_add(1);
            true
        } else {
            counters.dropped = counters.dropped.wrapping_add(1);
            false
        }
    }

    /// Zeroes the seen/passed/dropped counters; the tokens stay (C++
    /// `CLRSTATS`).
    pub fn clear_counters(&mut self) {
        for counters in &mut self.counters {
            *counters = Counters::default();
        }
    }

    /// Fills `bucket` to `limit`, as C++ does when the limit is set.
    pub fn fill(&mut self, bucket: usize, limit: u16) {
        self.tokens[bucket] = f32::from(limit);
    }

    /// Tokens left in `bucket`.
    pub fn tokens(&self, bucket: usize) -> f32 {
        self.tokens[bucket]
    }

    /// The counters of `bucket`.
    pub fn counters(&self, bucket: usize) -> Counters {
        self.counters[bucket]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_refills_over_the_hour_and_caps_at_its_limit() {
        let limits = [60, 0];
        let mut limiter = RateLimiter::<2>::new();
        limiter.fill(0, 60);
        for _ in 0..60 {
            assert!(limiter.allow(0, &limits, 0));
        }
        assert!(!limiter.allow(0, &limits, 0));
        // One minute later: one packet's worth.
        assert!(limiter.allow(0, &limits, 60_000));
        assert!(!limiter.allow(0, &limits, 60_000));
        // Two hours later: capped at one hour (60).
        assert!(limiter.allow(0, &limits, 7_260_000));
        assert_eq!(limiter.tokens(0), 59.0);
        assert_eq!(
            limiter.counters(0),
            Counters {
                seen: 64,
                passed: 62,
                dropped: 2
            }
        );
        // A zero limit never has a token.
        assert!(!limiter.allow(1, &limits, 7_300_000));
    }
}
