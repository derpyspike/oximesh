// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Run-time CPU clock control for the Nexus `CPU` command.
//!
//! esp-hal only exposes the CPU clock as an init-time option, but its unstable
//! `clock::ll` module publishes the same clock-tree calls `esp_hal::init`
//! uses. On the ESP32-S3, `configure_cpu_clk` raises the core voltage, writes
//! the CPU divider, tells the ROM the new frequency and lowers the voltage
//! again (esp-hal 1.2.2 `soc/esp32s3/clocks.rs`). APB stays at 80 MHz from the
//! PLL, so UART, SPI, I2C and the embassy timer keep their rates.
//!
//! Both cores share one CPU clock, so there is no per-core speed. The second
//! (APP) core is never started by this firmware; `read` reports whether it is
//! running so that can be checked on hardware.

use esp_hal::clock::ll::{self, ClockTree, CpuClkConfig, CpuPllDivOutConfig};
use esp_hal::system::{is_running, Cpu};

use crate::state::{self, CpuInfo, CpuSetError};

/// Speeds the PLL presets support. 80 MHz is esp-radio's minimum for
/// BLE/Wi-Fi, so nothing lower is offered.
const SELECTABLE_MHZ: &[u16] = &[80, 160, 240];

/// Current clock and core state.
pub fn read() -> CpuInfo {
    CpuInfo {
        mhz: esp_hal::clock::cpu_clock().as_mhz() as u16,
        measured_mhz: Some(measure_mhz()),
        cores_running: 1 + u8::from(is_running(Cpu::AppCpu)),
        cores_total: 2,
        selectable_mhz: SELECTABLE_MHZ,
    }
}

/// Switches the CPU clock and returns the clock the clock tree reports.
pub fn set(mhz: u16) -> Result<u16, CpuSetError> {
    let divider = match mhz {
        80 => CpuPllDivOutConfig::_80,
        160 => CpuPllDivOutConfig::_160,
        240 => CpuPllDivOutConfig::_240,
        _ => return Err(CpuSetError::InvalidSpeed),
    };
    // Mirrors `setCPUFast()` in Nexus v2.8.202 `sleep.cpp`: Wi-Fi stays at
    // 240 MHz because the ESP32 Wi-Fi stack is unstable below it.
    if mhz < 240 && wifi_enabled() {
        return Err(CpuSetError::WifiActive);
    }
    ClockTree::with(|clocks| {
        // The divider only takes effect when the CPU clock source is
        // reprogrammed, so select the PLL again after changing it.
        ll::configure_cpu_pll_div_out(clocks, divider);
        ll::configure_cpu_clk(clocks, CpuClkConfig::Pll);
    });
    Ok(read().mhz)
}

/// Wi-Fi is running, or will be after the next boot. The config is read
/// only at boot, so a node whose Wi-Fi was switched off keeps it running
/// until it reboots.
fn wifi_enabled() -> bool {
    let network = state::config().network().cloned().unwrap_or_default();
    (network.wifi_enabled && !network.wifi_ssid.is_empty())
        || state::WIFI_STARTED.load(core::sync::atomic::Ordering::Relaxed)
}

/// Applies the clock saved with `CPU` and SAVE (OxiMesh vault `CPU_MHZ`);
/// call once Wi-Fi has started or stayed off.
pub fn apply_saved() {
    let saved = state::saved_cpu_mhz();
    let mhz = u16::from(saved);
    if saved == 0 || mhz == read().mhz {
        return;
    }
    match set(mhz) {
        Ok(now) => crate::logln!("cpu: saved clock {now} MHz"),
        Err(error) => crate::logln!("cpu: saved clock {mhz} MHz not applied: {error:?}"),
    }
}

/// Counts CPU cycles (Xtensa `CCOUNT`) across 2 ms of the system timer.
///
/// The system timer runs from the crystal, independent of the CPU clock, so
/// this shows what the core is really running at, not what the clock tree
/// believes. Busy-waits 2 ms; only called from the `CPU` command.
fn measure_mhz() -> u16 {
    const WINDOW_US: u64 = 2_000;
    let start = esp_hal::time::Instant::now();
    let start_cycles = esp_hal::xtensa_lx::timer::get_cycle_count();
    while start.elapsed().as_micros() < WINDOW_US {}
    let cycles = esp_hal::xtensa_lx::timer::get_cycle_count().wrapping_sub(start_cycles);
    let elapsed_us = start.elapsed().as_micros().max(1);
    (u64::from(cycles) / elapsed_us) as u16
}
