// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Heltec V3 battery voltage monitor.
//!
//! GPIO1 is divided down from the battery and enabled by the `ADC_CTRL`
//! pin (GPIO37), whose polarity depends on the board revision. The calibrated ADC returns millivolts; the board
//! divider is the manifest's `battery_multiplier` (C++ `ADC_MULTIPLIER`,
//! `4.9 * 1.045` on the Heltec V3 and V4), or the app's
//! `power.adc_multiplier_override` while that is above 0, as in C++.

use embassy_time::{Duration, Timer};
use esp_hal::analog::adc::{Adc, AdcCalLine, AdcConfig, Attenuation};
use esp_hal::gpio::{Flex, InputConfig, Level, OutputConfig};
use esp_hal::peripherals::{ADC1, GPIO1, GPIO37};
use oximesh_node::sensors;

use crate::{board, state};

/// Battery voltage range used for the simple percentage estimate.
const EMPTY_MV: f32 = 3_300.0;
const FULL_MV: f32 = 4_200.0;
/// Below the C++ `noBatVolt` threshold the reading means "no battery attached".
const NO_BATTERY_MV: f32 = 2_500.0;

/// Samples the battery once a minute.
#[embassy_executor::task]
pub async fn run(adc: ADC1<'static>, pin: GPIO1<'static>, ctrl: GPIO37<'static>) {
    // C++ `battery_adcEnable` for HELTEC_V3: the board revisions differ in
    // ADC_CTRL's polarity, so read the pin's resting level and drive the
    // opposite to switch the divider on. (Always driving it low left the
    // divider off on some boards: 0.16 V read.)
    let mut adc_ctrl = Flex::new(ctrl);
    adc_ctrl.apply_input_config(&InputConfig::default());
    adc_ctrl.set_input_enable(true);
    Timer::after(Duration::from_millis(1)).await;
    let enable = if adc_ctrl.is_high() {
        Level::Low
    } else {
        Level::High
    };
    adc_ctrl.set_input_enable(false);
    crate::logln!(
        "battery: ADC_CTRL enabled {}",
        if enable == Level::High { "high" } else { "low" }
    );
    let mut config = AdcConfig::<ADC1<'static>>::new();
    let mut pin =
        config.enable_pin_with_cal::<_, AdcCalLine<ADC1<'static>>>(pin, Attenuation::_2p5dB);
    let mut adc = Adc::new(adc, config);

    loop {
        // As C++ battery_adcEnable/adcDisable: the divider is switched on
        // only around the reading. Left on, it loads the charger's battery
        // pin and the red charge LED stays lit with no battery attached.
        adc_ctrl.apply_output_config(&OutputConfig::default());
        adc_ctrl.set_level(enable);
        adc_ctrl.set_output_enable(true);
        // Give the divider time to settle before sampling.
        Timer::after(Duration::from_millis(10)).await;
        // read_oneshot starts a conversion and answers WouldBlock until it
        // is done: wait for the result.
        let reading = nb::block!(adc.read_oneshot(&mut pin));
        // Back to the resting (input) state: divider off.
        adc_ctrl.set_output_enable(false);
        match reading {
            Ok(millivolts) => {
                let divider = state::adc_multiplier_override().unwrap_or(board::BATTERY_MULTIPLIER);
                let pack_mv = f32::from(millivolts) * divider;
                if pack_mv >= NO_BATTERY_MV {
                    let percent =
                        ((pack_mv - EMPTY_MV) / (FULL_MV - EMPTY_MV) * 100.0).clamp(0.0, 100.0);
                    state::set_battery(percent as u8, pack_mv as u32);
                }
                // BATSLEEP: a flat battery sends the node to super deep sleep.
                if oximesh_node::deep_sleep::battery_reading(pack_mv as u32) {
                    let secs = oximesh_node::deep_sleep::sds_secs();
                    crate::logln!("battery: {} mV, flat: super deep sleep", pack_mv as u32);
                    oximesh_node::deep_sleep::request(secs);
                }
            }
            Err(()) => {
                crate::logln!("battery: ADC read failed");
            }
        }
        sensors::wait(sensors::Reader::Battery, Duration::from_secs(60)).await;
    }
}
