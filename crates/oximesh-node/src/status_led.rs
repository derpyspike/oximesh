// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The board LEDs (Jenny's rules, 2026-11-30).
//!
//! - Status LED: a 5 ms heartbeat flash every second. On external power it
//!   shows the charge instead: 1 s on, 1 s off while charging, 800 ms on,
//!   200 ms off once full. Never handed to anything else.
//! - An RGB LED (the X1) shows everything in colour on one spot, by priority
//!   fault > TX > RX > power: a lavender heartbeat on battery, amber while
//!   charging and green once full (30 %), a red flash below 3.4 V, blue while
//!   transmitting, a 50 ms flash per received frame (cyan new, yellow a dupe,
//!   green our own packet repeated by another node), and a magenta flash
//!   every 2 s while `/nexus FAULTS` lists anything.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;

/// The heartbeat's lit time on battery; the flash repeats each second.
pub const HEARTBEAT_ON_MS: u32 = 5;
/// Lit and dark time while charging.
pub const CHARGING_MS: u32 = 1_000;
/// The lit part of each second once fully charged.
pub const CHARGED_ON_MS: u32 = 800;

/// Battery voltage that means external power on boards with no detect pin
/// (C++ `chargingVolt`: the default OCV table's top, 4190 mV, plus 10).
pub const CHARGING_MV: u32 = 4_200;

/// Below this on battery the RGB LED flashes red.
pub const LOW_BATTERY_MV: u32 = 3_400;
/// A received frame's flash on the RGB LED.
pub const RX_FLASH_MS: u32 = 50;

/// What the LED shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    /// On battery (or the charge is unknown): the heartbeat.
    Battery,
    /// External power, battery below 100 %.
    Charging,
    /// External power, battery full.
    Charged,
}

/// Which pattern applies: external power or a charge signal means charging,
/// full at 100 %.
pub fn power_state(has_usb: bool, charging: bool, percent: Option<u8>) -> Power {
    if !(has_usb || charging) {
        Power::Battery
    } else if percent.is_some_and(|percent| percent >= 100) {
        Power::Charged
    } else {
        Power::Charging
    }
}

/// One LED update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    /// The LED is lit.
    pub on: bool,
    /// Milliseconds until the next update.
    pub next_ms: u32,
}

/// The LED pattern.
#[derive(Clone, Copy, Debug, Default)]
pub struct StatusLed {
    on: bool,
}

impl StatusLed {
    /// The LED off.
    pub const fn new() -> Self {
        Self { on: false }
    }

    /// The next state for `power`: lit, then dark, each for its time.
    pub fn step(&mut self, power: Power) -> Step {
        let (lit, dark) = match power {
            Power::Battery => (HEARTBEAT_ON_MS, 1_000 - HEARTBEAT_ON_MS),
            Power::Charging => (CHARGING_MS, CHARGING_MS),
            Power::Charged => (CHARGED_ON_MS, 1_000 - CHARGED_ON_MS),
        };
        self.blink(lit, dark)
    }

    fn blink(&mut self, lit: u32, dark: u32) -> Step {
        self.on = !self.on;
        Step {
            on: self.on,
            next_ms: if self.on { lit } else { dark },
        }
    }
}

/// What kind of frame was received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxKind {
    /// A frame not heard before (or one we cannot decode).
    New,
    /// A packet heard before.
    Dupe,
    /// Our own packet, repeated by another node.
    Echo,
}

/// A LoRa event for the RGB LED.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// A frame received with a good CRC.
    Rx(RxKind),
    /// A transmission started or ended.
    Tx,
}

/// The latest LoRa event; the RGB LED task waits on it. A later event
/// replaces one not yet shown (a frame first counts as new, and the receive
/// path then names it a dupe or an echo a few milliseconds later). Boards
/// without that LED never read it, which costs nothing.
pub static ACTIVITY: Signal<CriticalSectionRawMutex, Activity> = Signal::new();
static TRANSMITTING: AtomicBool = AtomicBool::new(false);

/// A frame was received with a good CRC.
pub fn received() {
    ACTIVITY.signal(Activity::Rx(RxKind::New));
}

/// The receive path found the frame to be a dupe or an echo of ours.
pub fn received_kind(kind: RxKind) {
    ACTIVITY.signal(Activity::Rx(kind));
}

/// A transmission starts (`true`) or ends (`false`).
pub fn transmitting(on: bool) {
    TRANSMITTING.store(on, Ordering::Relaxed);
    ACTIVITY.signal(Activity::Tx);
}

/// Whether a transmission is under way.
pub fn is_transmitting() -> bool {
    TRANSMITTING.load(Ordering::Relaxed)
}

/// A colour on an RGB LED, 0..=255 per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// Dark.
    pub const OFF: Rgb = Rgb::new(0, 0, 0);
    /// The heartbeat on battery.
    pub const LAVENDER: Rgb = Rgb::new(150, 70, 255);
    /// Charging.
    pub const AMBER: Rgb = Rgb::new(255, 90, 0).scaled(LONG_PATTERN_PERCENT);
    /// Fully charged.
    pub const FULL: Rgb = Rgb::new(0, 255, 0).scaled(LONG_PATTERN_PERCENT);
    /// Battery below [`LOW_BATTERY_MV`].
    pub const RED: Rgb = Rgb::new(255, 0, 0);
    /// Transmitting.
    pub const BLUE: Rgb = Rgb::new(0, 0, 255);
    /// A new frame received.
    pub const CYAN: Rgb = Rgb::new(0, 255, 255);
    /// A dupe received.
    pub const YELLOW: Rgb = Rgb::new(255, 160, 0);
    /// Our own packet repeated by another node.
    pub const GREEN: Rgb = Rgb::new(0, 255, 0);
    /// Something in `/nexus FAULTS`.
    pub const MAGENTA: Rgb = Rgb::new(255, 0, 255);

    /// A colour.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// The colour at `percent` brightness.
    pub const fn scaled(self, percent: u8) -> Self {
        const fn scale(v: u8, percent: u8) -> u8 {
            ((v as u16 * percent as u16) / 100) as u8
        }
        Self::new(
            scale(self.r, percent),
            scale(self.g, percent),
            scale(self.b, percent),
        )
    }

    /// The flash for a received frame.
    pub const fn for_rx(kind: RxKind) -> Self {
        match kind {
            RxKind::New => Self::CYAN,
            RxKind::Dupe => Self::YELLOW,
            RxKind::Echo => Self::GREEN,
        }
    }
}

/// Brightness of the long patterns (charging, full), so they do not glare.
pub const LONG_PATTERN_PERCENT: u8 = 30;
/// The RGB LED's patterns repeat every 2 s.
pub const RGB_FRAME_MS: u32 = 2_000;
/// The fault flash's length.
pub const FAULT_FLASH_MS: u32 = 50;

/// The RGB LED's power pattern at `t_ms` into its 2 s frame: the colour, how
/// long it stays, and whether it is the fault flash (which outranks TX and
/// RX). Each pattern keeps its own dark gap for the fault flash.
pub fn rgb_frame(t_ms: u32, power: Power, low_battery: bool, fault: bool) -> (Rgb, u32, bool) {
    // (start, end, colour, is the fault flash), in order, within the frame.
    let none = (0, 0, Rgb::OFF, false);
    let fault_at = |start: u32| {
        if fault {
            (start, start + FAULT_FLASH_MS, Rgb::MAGENTA, true)
        } else {
            none
        }
    };
    let segments: [(u32, u32, Rgb, bool); 4] = match power {
        Power::Battery => [
            (0, HEARTBEAT_ON_MS, Rgb::LAVENDER, false),
            if low_battery {
                (500, 550, Rgb::RED, false)
            } else {
                none
            },
            (1_000, 1_000 + HEARTBEAT_ON_MS, Rgb::LAVENDER, false),
            fault_at(1_500),
        ],
        Power::Charging => [
            (0, CHARGING_MS, Rgb::AMBER, false),
            fault_at(1_500),
            none,
            none,
        ],
        Power::Charged => [
            (0, CHARGED_ON_MS, Rgb::FULL, false),
            (1_000, 1_000 + CHARGED_ON_MS, Rgb::FULL, false),
            fault_at(1_850),
            none,
        ],
    };
    let t = t_ms % RGB_FRAME_MS;
    let mut next_change = RGB_FRAME_MS;
    for &(start, end, colour, is_fault) in &segments {
        if start == end {
            continue;
        }
        if (start..end).contains(&t) {
            return (colour, end - t, is_fault);
        }
        if start > t {
            next_change = next_change.min(start);
        }
    }
    (Rgb::OFF, next_change - t, false)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn pattern(power: Power) -> [(bool, u32); 4] {
        let mut led = StatusLed::new();
        core::array::from_fn(|_| {
            let step = led.step(power);
            (step.on, step.next_ms)
        })
    }

    #[test]
    fn battery_is_a_5_ms_heartbeat() {
        assert_eq!(
            pattern(Power::Battery),
            [(true, 5), (false, 995), (true, 5), (false, 995)]
        );
    }

    #[test]
    fn charging_blinks_a_second_and_full_is_800_on_200_off() {
        assert_eq!(
            pattern(Power::Charging),
            [(true, 1000), (false, 1000), (true, 1000), (false, 1000)]
        );
        assert_eq!(
            pattern(Power::Charged),
            [(true, 800), (false, 200), (true, 800), (false, 200)]
        );
    }

    /// The colours over one 2 s frame, sampled every 5 ms.
    fn colours(power: Power, low: bool, fault: bool) -> std::vec::Vec<(u32, Rgb)> {
        let mut out = std::vec::Vec::new();
        let mut last = None;
        for t in (0..RGB_FRAME_MS).step_by(5) {
            let (colour, left, _) = rgb_frame(t, power, low, fault);
            assert!(left > 0 && t + left <= RGB_FRAME_MS, "t={t} left={left}");
            if last != Some(colour) {
                out.push((t, colour));
                last = Some(colour);
            }
        }
        out
    }

    #[test]
    fn the_rgb_led_shows_power_in_colour() {
        use Rgb as C;
        // On battery: two lavender heartbeats a frame, red when low.
        assert_eq!(
            colours(Power::Battery, false, false),
            [
                (0, C::LAVENDER),
                (5, C::OFF),
                (1000, C::LAVENDER),
                (1005, C::OFF)
            ]
        );
        assert_eq!(
            colours(Power::Battery, true, false),
            [
                (0, C::LAVENDER),
                (5, C::OFF),
                (500, C::RED),
                (550, C::OFF),
                (1000, C::LAVENDER),
                (1005, C::OFF)
            ]
        );
        // Charging amber 1 s / 1 s; full green 800/200; both at 30 %.
        assert_eq!(
            colours(Power::Charging, false, false),
            [(0, C::AMBER), (1000, C::OFF)]
        );
        assert_eq!(C::AMBER, Rgb::new(76, 27, 0));
        assert_eq!(
            colours(Power::Charged, false, false),
            [(0, C::FULL), (800, C::OFF), (1000, C::FULL), (1800, C::OFF)]
        );
    }

    #[test]
    fn a_fault_flashes_magenta_in_each_patterns_dark_gap() {
        for (power, at) in [
            (Power::Battery, 1500),
            (Power::Charging, 1500),
            (Power::Charged, 1850),
        ] {
            let (colour, left, is_fault) = rgb_frame(at, power, false, true);
            assert_eq!((colour, left, is_fault), (Rgb::MAGENTA, 50, true));
            assert_eq!(rgb_frame(at + 50, power, false, true).0, Rgb::OFF);
            assert_eq!(rgb_frame(at, power, false, false).0, Rgb::OFF);
        }
    }

    #[test]
    fn each_frame_kind_has_its_colour() {
        assert_eq!(Rgb::for_rx(RxKind::New), Rgb::CYAN);
        assert_eq!(Rgb::for_rx(RxKind::Dupe), Rgb::YELLOW);
        assert_eq!(Rgb::for_rx(RxKind::Echo), Rgb::GREEN);
    }

    #[test]
    fn the_pattern_follows_power_and_charge() {
        assert_eq!(power_state(false, false, Some(3)), Power::Battery);
        assert_eq!(power_state(false, false, None), Power::Battery);
        assert_eq!(power_state(true, false, Some(80)), Power::Charging);
        assert_eq!(power_state(false, true, None), Power::Charging);
        assert_eq!(power_state(true, true, Some(100)), Power::Charged);
    }
}
