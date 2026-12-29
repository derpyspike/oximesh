// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Pins read, written and watched over the mesh (C++
//! `RemoteHardwareModule`).
//!
//! Only packets on a channel named `gpio` count, and only while the module
//! is enabled. Pins outside `available_pins` need
//! `allow_undefined_pin_access`; pins the board itself uses are refused
//! either way (`GpioDriver`).

use core::cell::Cell;

use critical_section::Mutex;
use embassy_time::{Duration, Timer};
use micropb::{MessageDecode, MessageEncode, PbEncoder};
use oximesh_proto::meshtastic::{
    Data, HardwareMessage, HardwareMessage_::Type, ModuleConfig_::RemoteHardwareConfig, PortNum,
};

use crate::state::{self, GpioDriver, RadioCommand, RADIO_COMMANDS};

/// C++ `Channels::gpioChannel`.
const CHANNEL: &str = "gpio";
const POLL: Duration = Duration::from_secs(2);
/// At most one change report in this time (C++ `WATCH_INTERVAL_MSEC`).
const REPORT_GAP: Duration = Duration::from_secs(30);

/// The last `WATCH_GPIOS`.
#[derive(Clone, Copy)]
struct Watch {
    /// 0: nothing to watch.
    mask: u64,
    channel: u8,
    /// Just asked for: report the pins even if they did not change.
    new: bool,
}

const NO_WATCH: Watch = Watch {
    mask: 0,
    channel: 0,
    new: false,
};
static WATCH: Mutex<Cell<Watch>> = Mutex::new(Cell::new(NO_WATCH));

/// Carries out a request heard on `channel`; the answer, for a read.
pub fn on_packet(data: &Data, channel: usize) -> Option<Data> {
    let config = state::remote_hardware_config().filter(|config| config.enabled)?;
    if data.portnum != PortNum::RemoteHardwareApp || !is_gpio_channel(channel) {
        return None;
    }
    let mut request = HardwareMessage::default();
    request.decode_from_bytes(&data.payload).ok()?;
    let driver = state::gpio_driver()?;
    let mask = request.gpio_mask & allowed(&config);
    match request.r#type {
        Type::WriteGpios => {
            write(driver, mask, request.gpio_value);
            None
        }
        Type::ReadGpios => encode(HardwareMessage {
            r#type: Type::ReadGpiosReply,
            gpio_mask: request.gpio_mask,
            gpio_value: read(driver, mask),
        }),
        Type::WatchGpios => {
            let watch = Watch {
                mask: request.gpio_mask,
                channel: channel as u8,
                new: true,
            };
            critical_section::with(|cs| WATCH.borrow(cs).set(watch));
            None
        }
        _ => None,
    }
}

fn is_gpio_channel(index: usize) -> bool {
    state::channel_name_for(index).eq_ignore_ascii_case(CHANNEL)
}

/// The pins the config lets the mesh use.
fn allowed(config: &RemoteHardwareConfig) -> u64 {
    if config.allow_undefined_pin_access {
        return u64::MAX;
    }
    config
        .available_pins
        .iter()
        .filter(|pin| pin.gpio_pin < 64)
        .fold(0, |mask, pin| mask | 1 << pin.gpio_pin)
}

fn pins(mask: u64) -> impl Iterator<Item = u8> {
    (0..64).filter(move |pin| mask & (1 << pin) != 0)
}

fn write(driver: &dyn GpioDriver, mask: u64, value: u64) {
    for pin in pins(mask) {
        if driver.write(pin, value & (1 << pin) != 0).is_err() {
            state::log(format_args!("gpio: pin {pin} refused"));
        }
    }
}

/// The pins that read high, each made an input with pull-up. A pin the
/// board refuses reads low.
fn read(driver: &dyn GpioDriver, mask: u64) -> u64 {
    pins(mask)
        .filter(|&pin| driver.read(pin) == Ok(true))
        .fold(0, |value, pin| value | 1 << pin)
}

fn encode(message: HardwareMessage) -> Option<Data> {
    let mut data = Data::default();
    data.set_portnum(PortNum::RemoteHardwareApp);
    message
        .encode(&mut PbEncoder::new(&mut data.payload))
        .ok()?;
    Some(data)
}

/// Reports the watched pins when asked to, then whenever they change.
#[embassy_executor::task]
pub async fn watch_task() {
    let mut reported = 0;
    loop {
        Timer::after(POLL).await;
        let watch = critical_section::with(|cs| WATCH.borrow(cs).get());
        let config = state::remote_hardware_config().filter(|config| config.enabled);
        let (Some(config), Some(driver)) = (config, state::gpio_driver()) else {
            continue;
        };
        if watch.mask == 0 {
            continue;
        }
        let value = read(driver, watch.mask & allowed(&config));
        if value == reported && !watch.new {
            continue;
        }
        // C++ leaves the mask out; with it the reader knows which pins
        // these are. The report goes where the request came from, not on
        // the primary channel.
        let report = encode(HardwareMessage {
            r#type: Type::GpiosChanged,
            gpio_mask: watch.mask,
            gpio_value: value,
        });
        if let Some(data) = report {
            let _ = RADIO_COMMANDS.try_send(RadioCommand::SendOnChannel(data, watch.channel));
        }
        reported = value;
        critical_section::with(|cs| {
            WATCH.borrow(cs).set(Watch {
                new: false,
                ..watch
            })
        });
        Timer::after(REPORT_GAP).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use oximesh_nexus::context::{GpioError, GpioMode};
    use oximesh_proto::meshtastic::RemoteHardwarePin;

    /// Pin 9 belongs to the board; every write is noted.
    struct Pins(critical_section::Mutex<RefCell<std::vec::Vec<(u8, bool)>>>);

    impl GpioDriver for Pins {
        fn read(&self, pin: u8) -> Result<bool, GpioError> {
            if pin == 9 {
                return Err(GpioError::Reserved);
            }
            Ok(pin % 2 == 1)
        }
        fn level(&self, pin: u8) -> Result<bool, GpioError> {
            self.read(pin)
        }
        fn write(&self, pin: u8, high: bool) -> Result<(), GpioError> {
            if pin == 9 {
                return Err(GpioError::Reserved);
            }
            critical_section::with(|cs| self.0.borrow(cs).borrow_mut().push((pin, high)));
            Ok(())
        }
        fn mode(&self, _pin: u8, _mode: GpioMode) -> Result<(), GpioError> {
            Ok(())
        }
    }

    #[test]
    fn only_listed_pins_are_open_unless_all_are() {
        let mut config = RemoteHardwareConfig::default();
        assert_eq!(allowed(&config), 0);
        for pin in [3, 40, 200] {
            let mut entry = RemoteHardwarePin::default();
            entry.set_gpio_pin(pin);
            let _ = config.available_pins.push(entry);
        }
        assert_eq!(allowed(&config), 1 << 3 | 1 << 40);
        config.set_allow_undefined_pin_access(true);
        assert_eq!(allowed(&config), u64::MAX);
    }

    #[test]
    fn pins_the_board_uses_stay_untouched() {
        let driver = Pins(Mutex::new(RefCell::new(std::vec::Vec::new())));
        assert_eq!(read(&driver, 0b11_1100_0000), 1 << 7);
        write(&driver, 1 << 4 | 1 << 9 | 1 << 5, 1 << 5 | 1 << 9);
        let written = critical_section::with(|cs| driver.0.borrow(cs).borrow().clone());
        assert_eq!(written, [(4, false), (5, true)]);
    }
}
