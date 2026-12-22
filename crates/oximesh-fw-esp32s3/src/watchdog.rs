// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! RTC watchdog.
//!
//! The watchdog is fed from an executor task. If a task stops yielding, or
//! the executor stops running for any other reason, the feed stops and the
//! chip resets instead of staying frozen until someone presses the button.

use embassy_time::{Duration, Timer};
use esp_hal::rtc_cntl::{Rtc, RwdtStage};

/// Time without a feed before the chip resets.
const TIMEOUT_SECS: u64 = 60;

/// How often the watchdog is fed.
const FEED_INTERVAL_SECS: u64 = 5;

/// Enables the RTC watchdog and feeds it forever.
#[embassy_executor::task]
pub async fn run(mut rtc: Rtc<'static>) {
    rtc.rwdt.set_timeout(
        RwdtStage::Stage0,
        esp_hal::time::Duration::from_secs(TIMEOUT_SECS),
    );
    rtc.rwdt.enable();
    loop {
        rtc.rwdt.feed();
        Timer::after(Duration::from_secs(FEED_INTERVAL_SECS)).await;
    }
}
