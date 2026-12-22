// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Sleep.
//!
//! Deep sleep for `VOLT` hibernation (C++ `doDeepSleep(60000)`): the node
//! sleeps 60 s, wakes by resetting, checks its voltage rules, and sleeps
//! again while it stays hibernating. The hibernation flag is kept in RTC
//! RAM across the sleep (C++ `RTC_DATA_ATTR rtc_nexus_hibernating`).
//!
//! Super deep sleep (`SDS`, `BATSLEEP`, `WINTER`; `oximesh_node::deep_sleep`
//! decides when): the same deep sleep, with the radio asleep and its chip
//! select held high (C++ `doDeepSleep`), the button as a wake source, and
//! the wall clock carried across in RTC RAM.
//!
//! Light sleep with power saving on (C++ LS state); `oximesh_node::light_sleep`
//! decides when.

use embassy_time::{Duration, Timer};
use esp_hal::rtc_cntl::sleep::{LowPower, RtcSleepConfig};
use esp_hal::rtc_cntl::WakeupSource;
use oximesh_node::deep_sleep;
use oximesh_node::light_sleep::{Planner, Step, Wake};

use crate::state;

/// Marks a flag written by this firmware (RTC RAM holds garbage after
/// power-on).
const MAGIC: u32 = 0x4849_4245;

#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut HIBERNATE_FLAG: u32 = 0;
/// The `VOLT` debounce state, kept with the flag.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut VOLT_STATE: [u8; 8] = [0; 8];
/// The wall clock at sleep: `CLOCK_MAGIC`, epoch seconds, and the RTC
/// timer in microseconds (low, high word). The RTC timer keeps counting
/// through deep sleep, so the boot after it knows the time again.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut CLOCK: [u32; 4] = [0; 4];
const CLOCK_MAGIC: u32 = 0x434C_4B31;

/// Microseconds on the RTC timer, which runs through deep sleep and resets
/// only at power-on.
fn rtc_micros() -> u64 {
    // SAFETY: only reads the RTC timer; the watchdog task owns the
    // peripheral for its own registers, which this does not touch.
    let rtc = esp_hal::rtc_cntl::Rtc::new(unsafe { esp_hal::peripherals::RTC_TIMER::steal() });
    rtc.time_since_power_up().as_micros()
}

/// At boot: hibernation survives only a deep-sleep wake (not a reboot or
/// power-on), and this board can deep sleep.
pub fn restore() {
    use esp_hal::rtc_cntl::SocResetReason;
    let woke = esp_hal::rtc_cntl::reset_reason(esp_hal::system::Cpu::ProCpu)
        == Some(SocResetReason::CoreDeepSleep);
    // SAFETY: read and written only here and in `run`, before and from one
    // task; the value is a plain u32.
    let flag = unsafe { core::ptr::read_volatile(&raw const HIBERNATE_FLAG) };
    unsafe { core::ptr::write_volatile(&raw mut HIBERNATE_FLAG, 0) };
    let hibernating = woke && flag == MAGIC + 1;
    state::set_hibernating(hibernating);
    if hibernating {
        // SAFETY: as above.
        let bytes = unsafe { core::ptr::read_volatile(&raw const VOLT_STATE) };
        state::with_volt_runtime(|runtime| {
            *runtime = oximesh_nexus::commands::volt::Runtime::from_bytes(bytes);
        });
    }
    state::set_deep_sleep_supported();
    // The chip select the last deep sleep held high (see `hold_radio_cs`):
    // a held pad ignores its driver, so release it before the radio starts.
    if let Some(pin) = crate::board::PIN_RADIO_CS {
        // SAFETY: the radio driver takes this pin later in boot; nothing
        // owns it yet.
        let mut pad = esp_hal::gpio::Flex::new(unsafe { esp_hal::gpio::AnyPin::steal(pin) });
        pad.set_pad_hold(false);
    }
    if woke {
        let cause = esp_hal::rtc_cntl::wakeup_cause();
        let by_button = cause.contains(WakeupSource::Ext0)
            || cause.contains(WakeupSource::Ext1)
            || cause.contains(WakeupSource::Gpio);
        deep_sleep::set_woke_by_button(by_button);
        // SAFETY: as above.
        let clock = unsafe { core::ptr::read_volatile(&raw const CLOCK) };
        if clock[0] == CLOCK_MAGIC {
            let at = u64::from(clock[2]) | (u64::from(clock[3]) << 32);
            let slept = rtc_micros().saturating_sub(at) / 1_000_000;
            let epoch = u64::from(clock[1]) + slept;
            state::set_wall_clock(
                state::ClockQuality::Device,
                u32::try_from(epoch).unwrap_or(u32::MAX),
                false,
            );
            esp_println::println!(
                "sleep: woke by {} after {} s, clock kept",
                if by_button { "button" } else { "timer" },
                slept
            );
        }
    }
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile(&raw mut CLOCK, [0; 4]) };
}

/// Saves the wall clock for the boot after the sleep.
fn keep_clock() {
    let Some(epoch) = state::epoch_now() else {
        return;
    };
    let now = rtc_micros();
    // SAFETY: see `restore`.
    unsafe {
        core::ptr::write_volatile(
            &raw mut CLOCK,
            [CLOCK_MAGIC, epoch, now as u32, (now >> 32) as u32],
        );
    }
}

/// Drives the radio chip select high and holds it through the sleep: a
/// floating select would wake the sleeping radio (C++ `gpio_hold_en(LORA_CS)`).
fn hold_radio_cs() {
    if let Some(pin) = crate::board::PIN_RADIO_CS {
        // SAFETY: the radio is asleep and the chip goes down next; the SPI
        // driver that owns the pin never runs again.
        let mut pad = esp_hal::gpio::Flex::new(unsafe { esp_hal::gpio::AnyPin::steal(pin) });
        pad.set_high();
        pad.set_output_enable(true);
        pad.set_pad_hold(true);
    }
}

/// Super deep sleep for `ms` (`u32::MAX`: until the button).
async fn enter_deep_sleep(low_power: &mut LowPower<'static>, ms: u32) {
    let flag = if state::hibernating() { MAGIC + 1 } else { 0 };
    let bytes = state::with_volt_runtime(|runtime| runtime.to_bytes());
    // SAFETY: see `restore`.
    unsafe {
        core::ptr::write_volatile(&raw mut VOLT_STATE, bytes);
        core::ptr::write_volatile(&raw mut HIBERNATE_FLAG, flag);
    }
    if ms == u32::MAX {
        crate::logln!("sleep: deep sleep until the button");
    } else {
        crate::logln!("sleep: deep sleep for {} ms", ms);
    }
    // The reply that asked for it, queued frames and flash writes go
    // first (at most 10 s), then the radio sleeps.
    Timer::after(Duration::from_millis(1000)).await;
    let start = state::now_ms64();
    while (oximesh_node::radio_task::tx_queued() || state::saves_pending())
        && state::now_ms64() - start < 10_000
    {
        Timer::after(Duration::from_millis(100)).await;
    }
    deep_sleep::request_radio_off();
    let start = state::now_ms64();
    while !deep_sleep::radio_asleep() && state::now_ms64() - start < 2_000 {
        Timer::after(Duration::from_millis(50)).await;
    }
    // The screen switches off on the same signal.
    Timer::after(Duration::from_millis(300)).await;
    keep_clock();
    hold_radio_cs();
    if ms != u32::MAX {
        low_power.set_wakeup_deadline(
            esp_hal::time::Instant::now() + esp_hal::time::Duration::from_millis(u64::from(ms)),
        );
    } else if !deep_sleep::button_wake() {
        // Nothing could wake it; `SDS` refuses this, so only a bad request
        // gets here. Start over rather than sleep for good.
        esp_println::println!("sleep: nothing can wake a deep sleep, rebooting");
        esp_hal::system::software_reset();
    }
    low_power.sleep_deep(RtcSleepConfig::deep());
}

/// How often winter mode looks at the clock.
const WINTER_CHECK_MS: u64 = 10_000;

/// Enters the deep sleep the node asks for, and light sleeps when it may.
#[embassy_executor::task]
pub async fn run(mut low_power: LowPower<'static>) {
    let mut planner = Planner::new();
    let mut last_veto = None;
    let mut winter = deep_sleep::Winter::after_boot();
    let mut last_winter_check = 0u64;
    loop {
        if let Some(ms) = state::take_deep_sleep_request() {
            enter_deep_sleep(&mut low_power, ms).await;
        }
        let now = state::now_ms64();
        if now.wrapping_sub(last_winter_check) >= WINTER_CHECK_MS {
            last_winter_check = now;
            let busy = oximesh_node::radio_task::tx_queued()
                || state::saves_pending()
                || state::BLE_CONNECTED.load(core::sync::atomic::Ordering::Relaxed)
                || state::PHONE_ACTIVE.load(core::sync::atomic::Ordering::Relaxed);
            if let Some(secs) = winter.check_now(now, busy) {
                crate::logln!("sleep: winter window, {} s to its end", secs);
                deep_sleep::request(secs);
                continue;
            }
        }
        let veto = oximesh_node::light_sleep::veto().or_else(usb_host_veto);
        if veto != last_veto {
            // Says why a node with power saving on stays awake.
            if state::power_saving() {
                crate::logln!("sleep: {}", veto.unwrap_or("may light sleep"));
            }
            last_veto = veto;
        }
        match planner.next(
            state::now_ms64(),
            veto.is_none(),
            traffic(),
            &oximesh_node::light_sleep::Settings::current(),
        ) {
            Step::Sleep(ms) => {
                let (slept, wake) = light_sleep(&mut low_power, ms);
                planner.woke(state::now_ms64(), slept, wake);
            }
            Step::Wait(ms) => Timer::after(Duration::from_millis(ms)).await,
        }
    }
}

/// A USB host reading the console: no shipping ESP32-S3 keeps the
/// USB-Serial-JTAG port alive through a light sleep, and the host gives up
/// on it (C++ `usbConsoleHostAttached()` veto). A host sends a start of
/// frame every millisecond; a charger sends none.
#[cfg(oximesh_console = "usb")]
fn usb_host_veto() -> Option<&'static str> {
    use core::sync::atomic::{AtomicU32, Ordering};
    static LAST_FRAME: AtomicU32 = AtomicU32::new(u32::MAX);
    // SAFETY: a read of USB_SERIAL_JTAG FRAM_NUM (ESP32-S3 TRM, 0x6003_8024),
    // the 11-bit number of the last start of frame; reading has no effect.
    let frame = unsafe { core::ptr::read_volatile(0x6003_8024 as *const u32) } & 0x7FF;
    let moved = LAST_FRAME.swap(frame, Ordering::Relaxed) != frame;
    moved.then_some("USB host")
}

/// Boards with a USB-serial chip keep their console through a sleep.
#[cfg(not(oximesh_console = "usb"))]
fn usb_host_veto() -> Option<&'static str> {
    None
}

/// Frames received plus sent: a change means mesh traffic.
fn traffic() -> u32 {
    use core::sync::atomic::Ordering;
    state::PACKETS_RX
        .load(Ordering::Relaxed)
        .wrapping_add(state::PACKETS_TX.load(Ordering::Relaxed))
}

/// One light sleep of at most `ms`; returns how long it slept and why it
/// woke.
///
/// The CPU stops until a pin a task waits on (radio DIO1, the button)
/// changes or the timer runs out. esp-hal moves the embassy clock forward
/// by the time slept, so timers that expired meanwhile fire right after.
fn light_sleep(low_power: &mut LowPower<'static>, ms: u64) -> (u64, Wake) {
    let before = state::now_ms64();
    low_power.set_wakeup_deadline(
        esp_hal::time::Instant::now() + esp_hal::time::Duration::from_millis(ms),
    );
    low_power.sleep_light(RtcSleepConfig::default());
    low_power.clear_wakeup_deadline();
    let slept = state::now_ms64().saturating_sub(before);
    let cause = esp_hal::rtc_cntl::wakeup_cause();
    let wake = if cause.contains(WakeupSource::Gpio) {
        Wake::Pin
    } else if cause.contains(WakeupSource::Timer) {
        Wake::Timer
    } else {
        Wake::Refused
    };
    if wake != Wake::Timer {
        crate::logln!("sleep: light {} ms, woke by {:?}", slept, wake);
    }
    (slept, wake)
}
