// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `GPIO` on the nRF52840. Pin numbers are the C++ variant's digital
//! pins (`g_ADigitalPinMap`, from the board manifest) where the variant has
//! one, and port * 32 + pin on boards without such a map. Pins the board
//! manifest assigns and the LFXO crystal pins are refused.

use embassy_nrf::gpio::{AnyPin, Flex, OutputDrive, Pull};
use oximesh_nexus::context::{GpioError, GpioMode};

include!(concat!(env!("OUT_DIR"), "/board_pins.rs"));

/// A Nexus `GPIO` number as port * 32 + pin: through the C++ variant's
/// digital pin map when the board manifest has one (`[gpio] digital_map`),
/// otherwise taken as port * 32 + pin directly.
fn port_pin(number: u8) -> Option<u8> {
    match crate::board::DIGITAL_PINS {
        Some(map) => map.get(usize::from(number)).copied(),
        None => (number < 48).then_some(number),
    }
}

fn pin(number: u8) -> Result<Flex<'static>, GpioError> {
    let port_pin = port_pin(number).ok_or(GpioError::Unavailable)?;
    // P0.00/P0.01 carry the 32.768 kHz crystal (LFXO), which every S140
    // build runs (bin/firmware.rs, ble_s140::enable): driving one would
    // stop the clock S140 and embassy run on (review H-25.2, Jenny,
    // 2026-12-22).
    let lfxo = cfg!(feature = "ble-s140") && port_pin <= 1;
    if lfxo || BOARD_PINS.contains(&port_pin) {
        return Err(GpioError::Reserved);
    }
    // SAFETY: the pin is none of the ones the firmware drives (checked
    // above), and GPIO commands run one at a time.
    Ok(Flex::new(unsafe { AnyPin::steal(port_pin) }))
}

/// The nRF52840 pin access.
pub struct NrfGpio;

impl oximesh_node::state::GpioDriver for NrfGpio {
    fn read(&self, number: u8) -> Result<bool, GpioError> {
        let mut flex = pin(number)?;
        flex.set_as_input(Pull::Up);
        let high = flex.is_high();
        flex.persist();
        Ok(high)
    }

    fn level(&self, number: u8) -> Result<bool, GpioError> {
        // Wrapping the pin changes nothing; IN reads its level.
        let flex = pin(number)?;
        let high = flex.is_high();
        flex.persist();
        Ok(high)
    }

    fn write(&self, number: u8, high: bool) -> Result<(), GpioError> {
        let mut flex = pin(number)?;
        if high {
            flex.set_high();
        } else {
            flex.set_low();
        }
        flex.set_as_output(OutputDrive::Standard);
        flex.persist();
        Ok(())
    }

    fn mode(&self, number: u8, mode: GpioMode) -> Result<(), GpioError> {
        let mut flex = pin(number)?;
        match mode {
            GpioMode::Input => flex.set_as_input(Pull::None),
            GpioMode::PullUp => flex.set_as_input(Pull::Up),
            GpioMode::Output => flex.set_as_output(OutputDrive::Standard),
        }
        flex.persist();
        Ok(())
    }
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
    loop {
        // A loaded vault's watched pins get their pull-ups back first.
        oximesh_node::state::gpio_watch_restore();
        let mask = oximesh_node::state::gpio_watch_mask();
        let mut pins: heapless::Vec<(u8, Flex<'static>), WATCH_MAX> = heapless::Vec::new();
        for number in (0..64u8).filter(|&number| mask & (1 << number) != 0) {
            if let Ok(flex) = pin(number) {
                let _ = pins.push((number, flex));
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
        // Keep each pin's mode: a dropped Flex would disconnect it.
        for (_, flex) in pins {
            flex.persist();
        }
    }
}

/// Registers the pin access with the node.
pub fn install() {
    static GPIO: NrfGpio = NrfGpio;
    oximesh_node::state::set_gpio_driver(&GPIO);
}
