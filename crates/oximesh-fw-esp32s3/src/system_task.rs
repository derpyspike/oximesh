// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Platform metrics task for the status screen.

use embassy_time::{Duration, Timer};

use crate::state;

/// Samples heap usage and the internal chip temperature forever.
#[embassy_executor::task]
pub async fn run() {
    let mut temperature = crate::temp::CpuTemperature::new();

    loop {
        // Internal RAM only: the PSRAM spill region is reported apart.
        let (used, size) = crate::heap::internal();
        state::set_memory_stats(used, size, size.saturating_sub(used));
        let (spill_used, spill_size) = crate::heap::spill();
        state::set_psram_heap(spill_used, spill_size);
        if let Some(tenths) = temperature.read_tenths() {
            state::set_cpu_temp_celsius(tenths);
        }
        Timer::after(Duration::from_secs(1)).await;
    }
}
