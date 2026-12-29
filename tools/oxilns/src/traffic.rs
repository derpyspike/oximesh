// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! How many messages went over each channel, at each spreading factor.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::server::FrameLine;

/// The messages of one node on one channel at one spreading factor.
#[derive(Clone, Copy, Serialize)]
pub struct Cell<'a> {
    pub hz: u32,
    pub sf: u8,
    pub down: bool,
    /// Empty for strangers.
    pub eui: &'a str,
    pub count: u32,
    pub airtime_ms: f64,
    /// Averages; `None` for what the gateway sent.
    pub rssi: Option<f64>,
    pub snr: Option<f64>,
}

#[derive(Default)]
struct Sums {
    count: u32,
    airtime_ms: f64,
    rssi: Option<f64>,
    snr: Option<f64>,
}

#[derive(Default)]
pub struct Traffic {
    /// Time of the first message.
    pub since: Option<u64>,
    sums: BTreeMap<(u32, u8, bool, String), Sums>,
}

impl Traffic {
    pub fn add(&mut self, frame: &FrameLine) {
        self.since.get_or_insert(frame.time);
        let hz = (frame.mhz * 1e6).round() as u32;
        let key = (hz, frame.sf, frame.down, frame.eui.clone());
        let sums = self.sums.entry(key).or_default();
        sums.count += 1;
        sums.airtime_ms += frame.airtime_ms();
        for (sum, value) in [(&mut sums.rssi, frame.rssi), (&mut sums.snr, frame.snr)] {
            if let Some(value) = value {
                *sum = Some(sum.unwrap_or(0.0) + value);
            }
        }
    }

    pub fn cells(&self) -> impl Iterator<Item = Cell<'_>> {
        self.sums.iter().map(|((hz, sf, down, eui), sums)| {
            let average = |sum: Option<f64>| sum.map(|sum| sum / f64::from(sums.count));
            Cell {
                hz: *hz,
                sf: *sf,
                down: *down,
                eui,
                count: sums.count,
                airtime_ms: sums.airtime_ms,
                rssi: average(sums.rssi),
                snr: average(sums.snr),
            }
        })
    }
}
