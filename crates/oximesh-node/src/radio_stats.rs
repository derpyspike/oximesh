// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Radio-level statistics C++ keeps in `RadioLibInterface`: the noise
//! floor (an average of 20 instant-RSSI readings, one per 5 s while the
//! receiver idles) and the chip-state counts behind `LCS` (one sample per
//! second; TX from our own transmits, the rest from a status read).

use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_radio::{ChipMode, Radio, RadioError};

/// C++ `NOISE_FLOOR_SAMPLES`.
const NOISE_SAMPLES: usize = 20;
/// C++ `NOISE_FLOOR_DEFAULT`: reported before any sample.
pub const NOISE_FLOOR_DEFAULT: i32 = -120;
/// C++ `NOISE_FLOOR_UPDATE_INTERVAL_MS`.
const NOISE_INTERVAL_MS: u32 = 5_000;
/// C++ `CHIP_STATE_SAMPLE_INTERVAL_MS`.
const CHIP_INTERVAL_MS: u32 = 1_000;

/// Samples in a row that find an armed receiver in standby before it counts
/// as deaf.
const DEAF_SAMPLES: u8 = 10;

/// `LCS` buckets, in the C++ order: TX, RX, STBY, FS, SLP, BUSY, ERR, UNK.
pub const CHIP_STATES: usize = 8;
const TX: usize = 0;
const RX: usize = 1;
const STANDBY: usize = 2;
const SYNTH: usize = 3;
const SLEEP: usize = 4;
const UNKNOWN: usize = 7;

struct Stats {
    noise: [i32; NOISE_SAMPLES],
    noise_len: usize,
    noise_next: usize,
    last_noise_ms: Option<u32>,
    chip: [u32; CHIP_STATES],
    last_chip_ms: Option<u32>,
    /// Samples in a row, up to [`DEAF_SAMPLES`], with the armed receiver in
    /// standby.
    standby_run: u8,
}

static STATS: Mutex<RefCell<Stats>> = Mutex::new(RefCell::new(Stats {
    noise: [0; NOISE_SAMPLES],
    noise_len: 0,
    noise_next: 0,
    last_noise_ms: None,
    chip: [0; CHIP_STATES],
    last_chip_ms: None,
    standby_run: 0,
}));

fn with<R>(f: impl FnOnce(&mut Stats) -> R) -> R {
    critical_section::with(|cs| f(&mut STATS.borrow(cs).borrow_mut()))
}

fn due(last: Option<u32>, now_ms: u32, interval: u32) -> bool {
    last.is_none_or(|last| now_ms.wrapping_sub(last) >= interval)
}

/// One maintenance step from the radio loop while it is not transmitting.
/// `receiving` is false while the receiver sleeps (VOLT hibernation) or a
/// frame is arriving (the preamble hold); then no SPI read is made.
pub async fn sample<R>(radio: &mut R, now_ms: u32, receiving: bool, asleep: bool)
where
    R: Radio<Error = RadioError>,
{
    let (noise_due, chip_due) = with(|stats| {
        (
            due(stats.last_noise_ms, now_ms, NOISE_INTERVAL_MS),
            due(stats.last_chip_ms, now_ms, CHIP_INTERVAL_MS),
        )
    });
    if chip_due {
        let state = if asleep {
            SLEEP
        } else {
            match radio.chip_mode().await {
                Ok(Some(ChipMode::Rx)) => RX,
                Ok(Some(ChipMode::Tx)) => TX,
                Ok(Some(ChipMode::Standby)) => STANDBY,
                Ok(Some(ChipMode::Synth)) => SYNTH,
                _ => UNKNOWN,
            }
        };
        with(|stats| {
            stats.chip[state] = stats.chip[state].saturating_add(1);
            stats.last_chip_ms = Some(now_ms);
        });
        if radio.receiving() {
            match note_armed(state) {
                Some(true) => crate::faults::report(
                    crate::faults::Subsystem::Radio,
                    crate::faults::Health::Failed,
                    format_args!("stays in standby, hears nothing"),
                ),
                Some(false) => crate::faults::clear(crate::faults::Subsystem::Radio),
                None => {}
            }
        }
    }
    // Away on a PRESETSCAN every reading is the scan's.
    let scanning = crate::preset_scan::listening();
    if (noise_due || scanning) && receiving && !asleep {
        let reading = radio.instant_rssi().await.ok().flatten();
        if scanning {
            crate::preset_scan::noise(reading.unwrap_or(0));
            return;
        }
        with(|stats| {
            stats.last_noise_ms = Some(now_ms);
            // C++ skips -128 (invalid), anything >= 0 and below -127.
            if let Some(rssi) = reading
                .map(i32::from)
                .filter(|rssi| (-127..0).contains(rssi))
            {
                stats.noise[stats.noise_next] = rssi;
                stats.noise_next = (stats.noise_next + 1) % NOISE_SAMPLES;
                stats.noise_len = (stats.noise_len + 1).min(NOISE_SAMPLES);
            }
        });
    }
}

/// Counts one sample of the armed receiver. `Some(true)` when it turns out
/// deaf, `Some(false)` when it receives again after that.
fn note_armed(state: usize) -> Option<bool> {
    with(|stats| {
        let was_deaf = stats.standby_run == DEAF_SAMPLES;
        match state {
            STANDBY if !was_deaf => {
                stats.standby_run += 1;
                (stats.standby_run == DEAF_SAMPLES).then_some(true)
            }
            RX => {
                stats.standby_run = 0;
                was_deaf.then_some(false)
            }
            _ => None,
        }
    })
}

/// The driver armed the receiver, but the chip stays in standby (a clock
/// that does not start). Only seeing it receive ends this. The LR2021 does
/// not tell its state.
pub fn deaf() -> bool {
    with(|stats| stats.standby_run == DEAF_SAMPLES)
}

/// A transmit from `start_ms` to `end_ms`: the 1 s samples C++ would have
/// taken meanwhile count as TX.
pub fn transmitted(start_ms: u32, end_ms: u32) {
    with(|stats| {
        let Some(last) = stats.last_chip_ms else {
            return;
        };
        let missed = end_ms.wrapping_sub(last) / CHIP_INTERVAL_MS;
        let during = end_ms.wrapping_sub(start_ms) / CHIP_INTERVAL_MS;
        let count = missed.min(during);
        if count > 0 {
            stats.chip[TX] = stats.chip[TX].saturating_add(count);
            stats.last_chip_ms = Some(last.wrapping_add(count * CHIP_INTERVAL_MS));
        }
    });
}

/// The average of the samples; `None` before the first one.
pub fn measured_noise_floor() -> Option<i32> {
    with(|stats| {
        let samples = &stats.noise[..stats.noise_len];
        (!samples.is_empty()).then(|| samples.iter().sum::<i32>() / samples.len() as i32)
    })
}

/// C++ `getAverageNoiseFloor`.
pub fn noise_floor() -> i32 {
    measured_noise_floor().unwrap_or(NOISE_FLOOR_DEFAULT)
}

/// The `LCS` counts.
pub fn chip_counts() -> [u32; CHIP_STATES] {
    with(|stats| stats.chip)
}

/// `LCS RESET`.
pub fn reset_chip_counts() {
    with(|stats| stats.chip = [0; CHIP_STATES]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transmit_counts_the_seconds_it_covered() {
        reset_chip_counts();
        with(|stats| stats.last_chip_ms = Some(10_000));
        // 2.5 s on air ending 3.2 s after the last sample: two samples.
        transmitted(10_700, 13_200);
        assert_eq!(chip_counts()[TX], 2);
        assert_eq!(with(|stats| stats.last_chip_ms), Some(12_000));
        // A short burst between samples counts nothing.
        transmitted(12_100, 12_400);
        assert_eq!(chip_counts()[TX], 2);
    }

    #[test]
    fn a_receiver_that_stays_in_standby_is_deaf() {
        for _ in 1..DEAF_SAMPLES {
            assert_eq!(note_armed(STANDBY), None);
        }
        // One look at it receiving starts the count anew.
        assert_eq!(note_armed(RX), None);
        for _ in 1..DEAF_SAMPLES {
            assert_eq!(note_armed(STANDBY), None);
        }
        assert!(!deaf());
        assert_eq!(note_armed(STANDBY), Some(true));
        // Said once, and an unknown state changes nothing.
        assert_eq!(note_armed(STANDBY), None);
        assert_eq!(note_armed(UNKNOWN), None);
        assert!(deaf());
        assert_eq!(note_armed(RX), Some(false));
        assert!(!deaf());
    }

    #[test]
    fn the_noise_floor_is_the_average_of_the_samples() {
        let before = with(|stats| (stats.noise, stats.noise_len));
        with(|stats| stats.noise_len = 0);
        assert_eq!(measured_noise_floor(), None);
        assert_eq!(noise_floor(), NOISE_FLOOR_DEFAULT);
        with(|stats| {
            stats.noise[..2].copy_from_slice(&[-100, -110]);
            stats.noise_len = 2;
        });
        assert_eq!(measured_noise_floor(), Some(-105));
        assert_eq!(noise_floor(), -105);
        with(|stats| (stats.noise, stats.noise_len) = before);
    }
}
