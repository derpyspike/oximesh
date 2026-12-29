// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Battery voltage monitor.
//!
//! The divided battery voltage is read on the board's battery pin; the
//! manifest gives the divider (C++ `ADC_MULTIPLIER`) and, on boards that
//! switch the divider, the control pin and its level (C++ `ADC_CTRL`). The
//! app's `power.adc_multiplier_override` replaces the divider while it is
//! above 0, as in C++. The SAADC runs at its default 3.6 V full scale, 12
//! bits.

use embassy_nrf::gpio::Output;
use embassy_nrf::saadc::Saadc;
use embassy_time::{Duration, Timer};
use oximesh_node::sensors;

use crate::{board, state};

const FULL_SCALE_MV: u32 = 3_600;
const EMPTY_MV: u32 = 3_300;
const FULL_MV: u32 = 4_200;
const NO_BATTERY_MV: u32 = 2_500;

/// Samples the battery every 30 seconds. `enable` switches the divider on
/// boards that have one switched.
#[embassy_executor::task]
pub async fn run(mut enable: Option<Output<'static>>, mut adc: Saadc<'static, 1>) -> ! {
    if let Some(enable) = enable.as_mut() {
        if board::BATTERY_CTRL_ACTIVE_LOW {
            enable.set_low();
        } else {
            enable.set_high();
        }
        Timer::after(Duration::from_millis(10)).await;
    }

    loop {
        let mut samples = [0i16; 1];
        adc.sample(&mut samples).await;

        let raw = samples[0].max(0) as u32;
        let multiplier_milli = state::adc_multiplier_override()
            .map(|multiplier| (multiplier * 1000.0 + 0.5) as u32)
            .unwrap_or(board::BATTERY_MULTIPLIER_MILLI);
        let pack_mv = raw
            .saturating_mul(FULL_SCALE_MV)
            .saturating_div(4096)
            .saturating_mul(multiplier_milli)
            / 1000;

        if pack_mv >= NO_BATTERY_MV {
            let percent = pack_mv
                .saturating_sub(EMPTY_MV)
                .saturating_mul(100)
                .saturating_div(FULL_MV - EMPTY_MV)
                .min(100);
            state::set_battery(percent as u8, pack_mv);
        }

        sensors::wait(sensors::Reader::Battery, Duration::from_secs(30)).await;
    }
}
