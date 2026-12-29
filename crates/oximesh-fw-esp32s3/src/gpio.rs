// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `GPIO` on the ESP32-S3: raw pin access by GPIO number. Pins the
//! board manifest assigns, and the chip's own (USB, flash/PSRAM, console
//! UART), are refused.

use esp_hal::gpio::{AnyPin, Flex, InputConfig, Level, OutputConfig, Pull};
use oximesh_nexus::context::{GpioError, GpioMode};

include!(concat!(env!("OUT_DIR"), "/board_pins.rs"));

/// USB D-/D+, the SPI flash/PSRAM bus and the UART0 console. Boards with
/// octal PSRAM add GPIO 33-37 to `BOARD_PINS`.
const CHIP_PINS: &[u8] = &[19, 20, 26, 27, 28, 29, 30, 31, 32, 43, 44];

/// The ESP32-S3 pin access.
pub struct EspGpio;

fn pin(number: u8) -> Result<Flex<'static>, GpioError> {
    free_pin(number).map(Flex::new)
}

/// A pin that neither the board nor the chip needs.
pub(crate) fn free_pin(number: u8) -> Result<AnyPin<'static>, GpioError> {
    // GPIO 22-25 do not exist on the S3.
    if number > 48 || (22..=25).contains(&number) {
        return Err(GpioError::Unavailable);
    }
    if BOARD_PINS.contains(&number) || CHIP_PINS.contains(&number) {
        return Err(GpioError::Reserved);
    }
    // SAFETY: the pin is none of the ones the firmware drives (checked
    // above), and GPIO commands run one at a time.
    Ok(unsafe { AnyPin::steal(number) })
}

fn input(flex: &mut Flex<'_>, pull: Pull) {
    flex.set_output_enable(false);
    flex.apply_input_config(&InputConfig::default().with_pull(pull));
    flex.set_input_enable(true);
}

impl oximesh_node::state::GpioDriver for EspGpio {
    fn read(&self, number: u8) -> Result<bool, GpioError> {
        let mut flex = pin(number)?;
        input(&mut flex, Pull::Up);
        Ok(flex.is_high())
    }

    fn level(&self, number: u8) -> Result<bool, GpioError> {
        // The input buffer reads an output's level too.
        let mut flex = pin(number)?;
        flex.set_input_enable(true);
        Ok(flex.is_high())
    }

    fn write(&self, number: u8, high: bool) -> Result<(), GpioError> {
        let mut flex = pin(number)?;
        flex.apply_output_config(&OutputConfig::default());
        flex.set_level(if high { Level::High } else { Level::Low });
        flex.set_output_enable(true);
        // `Flex::new` switched the input buffer off; keep it on so the pin
        // still reads its own level (`GPIO R`, and the watch's edges).
        flex.set_input_enable(true);
        Ok(())
    }

    fn mode(&self, number: u8, mode: GpioMode) -> Result<(), GpioError> {
        let mut flex = pin(number)?;
        match mode {
            GpioMode::Input => input(&mut flex, Pull::None),
            GpioMode::PullUp => input(&mut flex, Pull::Up),
            GpioMode::Output => {
                flex.apply_output_config(&OutputConfig::default());
                flex.set_output_enable(true);
                // An output still reads its level (input buffer on).
                flex.set_input_enable(true);
            }
        }
        Ok(())
    }
}

/// A watched pin keeps the mode `GPIO WATCH` gave it; only its input buffer
/// must be on for the level and the edge interrupt.
fn with_input(mut flex: Flex<'static>) -> Flex<'static> {
    flex.set_input_enable(true);
    flex
}

/// Most pins the GPIO watch follows at once.
const WATCH_MAX: usize = 16;

/// Nexus `GPIO WATCH`, driven by pin edges: sleeps until a watched pin
/// changes, the watched set changes or the reporter's quiet window ends,
/// then hands the levels to the node (which reports and rate-limits).
#[embassy_executor::task]
pub async fn watch_task() {
    use embassy_futures::select::{select3, select_slice, Either3};
    use embassy_time::{Duration, Timer};
    // The pins are taken once per watched set: esp-hal's `Flex::new` resets
    // a pin (output off), which would undo `GPIO W` on a watched pin.
    loop {
        // A loaded vault's watched pins get their pull-ups back first.
        oximesh_node::state::gpio_watch_restore();
        let mask = oximesh_node::state::gpio_watch_mask();
        let mut pins: heapless::Vec<(u8, Flex<'static>), WATCH_MAX> = heapless::Vec::new();
        for number in (0..64u8).filter(|&number| mask & (1 << number) != 0) {
            if let Ok(flex) = pin(number) {
                let _ = pins.push((number, with_input(flex)));
            }
        }
        loop {
            let levels = pins.iter().fold(0u64, |levels, (number, flex)| {
                if flex.is_high() {
                    levels | 1 << number
                } else {
                    levels
                }
            });
            let deadline = oximesh_node::nexus::automation::gpio_watch_levels(levels);
            let mut edges: heapless::Vec<_, WATCH_MAX> = pins
                .iter_mut()
                .map(|(_, flex)| flex.wait_for_any_edge())
                .collect();
            let edge = async {
                if edges.is_empty() {
                    core::future::pending::<()>().await;
                } else {
                    // SAFETY: `edges` stays in place until this select ends.
                    let edges = unsafe { core::pin::Pin::new_unchecked(edges.as_mut_slice()) };
                    select_slice(edges).await;
                }
            };
            let quiet_end = async {
                match deadline {
                    Some(at) => {
                        let wait = at.saturating_sub(oximesh_node::state::now_ms64());
                        Timer::after(Duration::from_millis(wait)).await;
                    }
                    None => core::future::pending::<()>().await,
                }
            };
            let woke = select3(
                edge,
                oximesh_node::state::GPIO_WATCH_CHANGED.wait(),
                quiet_end,
            )
            .await;
            if matches!(woke, Either3::Second(())) {
                break;
            }
        }
    }
}

/// Registers the pin access with the node.
pub fn install() {
    static GPIO: EspGpio = EspGpio;
    oximesh_node::state::set_gpio_driver(&GPIO);
}
