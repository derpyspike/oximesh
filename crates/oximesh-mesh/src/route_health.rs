// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! RAM-only route health for learned next hops.
//!
//! The NodeDB remembers one next-hop byte per destination. That byte can go
//! stale when a relay moves or disappears, so this table tracks how recently
//! the route was learned/succeeded and how many directed attempts failed.
//! It is deliberately not persisted: it is a cache in front of the persisted
//! `NodeInfoLite.next_hop` value.

use oximesh_time::Millis;

/// Route is considered stale after 30 minutes without a success
/// (C++ `ROUTE_TTL_MSEC`).
pub const ROUTE_STALE_MS: u32 = 30 * 60 * 1000;
/// Failed directed attempts before falling back to flooding.
pub const MAX_ROUTE_FAILURES: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Health {
    destination: u32,
    next_hop: u8,
    refreshed_at: Millis,
    failures: u8,
}

/// A bounded route-health table.
#[derive(Clone, Debug)]
pub struct RouteHealth<const N: usize> {
    entries: [Option<Health>; N],
}

impl<const N: usize> RouteHealth<N> {
    /// Creates an empty table.
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }

    /// Records a newly learned next hop and resets its failure count.
    pub fn learned(&mut self, destination: u32, next_hop: u8, now: Millis) {
        if next_hop == 0 {
            return;
        }
        if let Some(entry) = self.entry_mut(destination) {
            if entry.next_hop != next_hop {
                entry.failures = 0;
            }
            entry.next_hop = next_hop;
            entry.refreshed_at = now;
            return;
        }

        // C++ `getOrAllocRouteHealth`: the first free slot, else the
        // record refreshed longest ago (not simply the next in turn, which
        // could evict a route used a second ago while a slot was free).
        let free = self.entries.iter().position(Option::is_none);
        let oldest = || {
            self.entries
                .iter()
                .enumerate()
                .max_by_key(|(_, entry)| {
                    entry.map_or(0, |entry| now.elapsed_since(entry.refreshed_at))
                })
                .map_or(0, |(index, _)| index)
        };
        let Some(index) = free.or_else(|| (N > 0).then(oldest)) else {
            return;
        };
        self.entries[index] = Some(Health {
            destination,
            next_hop,
            refreshed_at: now,
            failures: 0,
        });
    }

    /// Marks a directed delivery as successful.
    pub fn succeeded(&mut self, destination: u32, now: Millis) {
        if let Some(entry) = self.entry_mut(destination) {
            entry.failures = 0;
            entry.refreshed_at = now;
        }
    }

    /// Marks a directed attempt as failed.
    pub fn failed(&mut self, destination: u32) {
        if let Some(entry) = self.entry_mut(destination) {
            entry.failures = entry.failures.saturating_add(1);
        }
    }

    /// C++ `isRouteStale` for the record matching `next_hop`: three
    /// failures in a row, or no success for [`ROUTE_STALE_MS`]. Routes
    /// without a matching record (set another way) are not stale.
    pub fn is_stale(&self, destination: u32, next_hop: u8, now: Millis) -> bool {
        self.entry(destination).is_some_and(|entry| {
            entry.next_hop == next_hop
                && (entry.failures >= MAX_ROUTE_FAILURES
                    || now.elapsed_since(entry.refreshed_at) >= ROUTE_STALE_MS)
        })
    }

    /// Forgets the record of `destination`.
    pub fn forget(&mut self, destination: u32) {
        for slot in &mut self.entries {
            if slot.is_some_and(|entry| entry.destination == destination) {
                *slot = None;
            }
        }
    }

    /// Failure count for a destination, for diagnostics.
    pub fn failures(&self, destination: u32) -> Option<u8> {
        self.entry(destination).map(|entry| entry.failures)
    }

    fn entry(&self, destination: u32) -> Option<&Health> {
        self.entries
            .iter()
            .flatten()
            .find(|entry| entry.destination == destination)
    }

    fn entry_mut(&mut self, destination: u32) -> Option<&mut Health> {
        self.entries
            .iter_mut()
            .flatten()
            .find(|entry| entry.destination == destination)
    }
}

impl<const N: usize> Default for RouteHealth<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use oximesh_time::Millis;

    use super::{RouteHealth, MAX_ROUTE_FAILURES, ROUTE_STALE_MS};

    #[test]
    fn routes_go_stale_after_failures_or_thirty_minutes() {
        let mut health = RouteHealth::<2>::new();
        let now = Millis::from_millis(1_000);
        health.learned(0xAA, 0x11, now);
        assert!(!health.is_stale(0xAA, 0x11, now));
        // Another byte (set by traceroute, say) has no matching record.
        assert!(!health.is_stale(0xAA, 0x12, now));

        for _ in 0..MAX_ROUTE_FAILURES {
            health.failed(0xAA);
        }
        assert!(health.is_stale(0xAA, 0x11, now));

        health.succeeded(0xAA, now);
        assert!(!health.is_stale(0xAA, 0x11, now));
        assert!(health.is_stale(0xAA, 0x11, now.wrapping_add(ROUTE_STALE_MS)));

        health.forget(0xAA);
        assert_eq!(health.failures(0xAA), None);
    }

    #[test]
    fn a_new_route_takes_a_free_slot_else_the_oldest() {
        let mut table = RouteHealth::<2>::new();
        let at = Millis::from_millis;
        table.learned(1, 0x11, at(0));
        table.learned(2, 0x22, at(10));
        table.forget(1);
        // A free slot: route 2 stays.
        table.learned(3, 0x33, at(20));
        assert!(table.failures(2).is_some() && table.failures(3).is_some());
        // Full: route 2 was refreshed after 3 went in, so 3 goes.
        table.succeeded(2, at(30));
        table.learned(4, 0x44, at(40));
        assert!(table.failures(2).is_some());
        assert!(table.failures(3).is_none());
        assert!(table.failures(4).is_some());
    }
}
