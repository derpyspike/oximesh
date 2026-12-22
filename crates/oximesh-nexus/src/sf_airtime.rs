// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Air time per spreading factor (Nexus 2.8.301 `NexusSfAirtime.h`), in the
//! same windows as the totals: channel use (RX, TX and noise) over the last
//! 60 s in 10 s buckets, TX over the last hour in 1 min buckets. Fed with the
//! same milliseconds as the totals, so the per-SF figures add up to them.
//! Frames whose SF is unknown (failed before the header) go to the
//! [`UNKNOWN`] slot.

/// Lowest SF with its own slot.
pub const SF_MIN: u8 = 5;
/// Highest SF with its own slot.
pub const SF_MAX: u8 = 12;
/// The slot after SF5..SF12, for frames of unknown SF.
pub const UNKNOWN: usize = (SF_MAX - SF_MIN + 1) as usize;
/// Slots.
pub const SLOTS: usize = UNKNOWN + 1;
const CH_BUCKETS: usize = 6; // x 10 s
const TX_BUCKETS: usize = 60; // x 60 s

/// The slot of `sf`.
pub const fn slot_for_sf(sf: u8) -> usize {
    if sf >= SF_MIN && sf <= SF_MAX {
        (sf - SF_MIN) as usize
    } else {
        UNKNOWN
    }
}

/// C++ `SfAirtime`.
#[derive(Clone, Debug)]
pub struct SfAirtime {
    // u16: a 10 s bucket holds at most 10000 ms and a 1 min bucket 60000 ms
    ch: [[u16; CH_BUCKETS]; SLOTS],
    tx: [[u16; TX_BUCKETS]; SLOTS],
    last_sec: u32,
    started: bool,
}

impl Default for SfAirtime {
    fn default() -> Self {
        Self::new()
    }
}

impl SfAirtime {
    /// Empty.
    pub const fn new() -> Self {
        Self {
            ch: [[0; CH_BUCKETS]; SLOTS],
            tx: [[0; TX_BUCKETS]; SLOTS],
            last_sec: 0,
            started: false,
        }
    }

    /// `ms` of air time at `sf` (0: unknown), transmitted when `tx`.
    pub fn log(&mut self, tx: bool, sf: u8, ms: u32, sec_now: u32) {
        self.advance(sec_now);
        let slot = slot_for_sf(sf);
        let ch = &mut self.ch[slot][(sec_now / 10) as usize % CH_BUCKETS];
        *ch = sat(u32::from(*ch) + ms);
        if tx {
            let tx = &mut self.tx[slot][(sec_now / 60) as usize % TX_BUCKETS];
            *tx = sat(u32::from(*tx) + ms);
        }
    }

    /// Percent of the last 60 s this slot kept the channel busy.
    pub fn ch_percent(&mut self, slot: usize, sec_now: u32) -> f32 {
        self.advance(sec_now);
        let sum: u32 = self.ch[slot].iter().map(|&v| u32::from(v)).sum();
        sum as f32 * 100.0 / (CH_BUCKETS as f32 * 10.0 * 1000.0)
    }

    /// Percent of the last hour this slot transmitted.
    pub fn tx_percent(&mut self, slot: usize, sec_now: u32) -> f32 {
        self.advance(sec_now);
        let sum: u32 = self.tx[slot].iter().map(|&v| u32::from(v)).sum();
        sum as f32 * 100.0 / (TX_BUCKETS as f32 * 60.0 * 1000.0)
    }

    // Zero the buckets that rolled out of each window since the last call.
    fn advance(&mut self, sec_now: u32) {
        if !self.started {
            self.started = true;
            self.last_sec = sec_now;
            return;
        }
        if sec_now <= self.last_sec {
            return;
        }
        let ch_steps = sec_now / 10 - self.last_sec / 10;
        for i in 1..=ch_steps.min(CH_BUCKETS as u32) {
            let bucket = (self.last_sec / 10 + i) as usize % CH_BUCKETS;
            for slot in &mut self.ch {
                slot[bucket] = 0;
            }
        }
        let tx_steps = sec_now / 60 - self.last_sec / 60;
        for i in 1..=tx_steps.min(TX_BUCKETS as u32) {
            let bucket = (self.last_sec / 60 + i) as usize % TX_BUCKETS;
            for slot in &mut self.tx {
                slot[bucket] = 0;
            }
        }
        self.last_sec = sec_now;
    }
}

fn sat(v: u32) -> u16 {
    v.min(u32::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_and_tx_use_per_sf() {
        let mut air = SfAirtime::new();
        air.log(false, 7, 600, 100); // RX at SF7
        air.log(true, 7, 600, 101); // TX at SF7
        air.log(false, 0, 300, 102); // failed before its SF was known
        assert!((air.ch_percent(slot_for_sf(7), 102) - 2.0).abs() < 1e-4);
        assert!((air.tx_percent(slot_for_sf(7), 102) - 600.0 * 100.0 / 3_600_000.0).abs() < 1e-6);
        assert!((air.ch_percent(UNKNOWN, 102) - 0.5).abs() < 1e-4);
        assert_eq!(air.ch_percent(slot_for_sf(8), 102), 0.0);
    }

    #[test]
    fn old_buckets_roll_out_of_each_window() {
        let mut air = SfAirtime::new();
        air.log(true, 9, 1000, 0);
        // 60 s later the channel window is empty, the hour still holds it.
        assert_eq!(air.ch_percent(slot_for_sf(9), 60), 0.0);
        assert!(air.tx_percent(slot_for_sf(9), 60) > 0.0);
        assert_eq!(air.tx_percent(slot_for_sf(9), 3600), 0.0);
    }

    #[test]
    fn slots() {
        assert_eq!(slot_for_sf(5), 0);
        assert_eq!(slot_for_sf(12), 7);
        assert_eq!(slot_for_sf(4), UNKNOWN);
        assert_eq!(slot_for_sf(0), UNKNOWN);
    }
}
