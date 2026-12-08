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
    next: usize,
}

impl<const N: usize> RouteHealth<N> {
    /// Creates an empty table.
    pub const fn new() -> Self {
        Self {
            entries: [None; N],
            next: 0,
        }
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

        let index = self.next % N;
        self.entries[index] = Some(Health {
            destination,
            next_hop,
            refreshed_at: now,
            failures: 0,
        });
        self.next = self.next.wrapping_add(1);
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
}
