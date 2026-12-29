// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! USB CDC phone transport.
//!
//! The nRF52840 enumerates as a CDC-ACM serial port. The StreamAPI session is
//! the same `PhoneSession` used by the ESP32 serial, BLE and TCP transports.

use core::fmt::Write as _;

use embassy_futures::select::{select3, Either3};
use embassy_nrf::bind_interrupts;
use embassy_nrf::peripherals;
use embassy_nrf::usb::vbus_detect::SoftwareVbusDetect;
use embassy_nrf::usb::{Driver, InterruptHandler};
use embassy_time::{Duration, Instant, Timer};
use embassy_usb::class::cdc_acm::{CdcAcmClass, State};
use embassy_usb::{Builder, Config, UsbDevice};
use oximesh_node::phone_service::PhoneSession;
use oximesh_phone::{Decoder, FRAME_STALLED_MS};
use static_cell::StaticCell;

use crate::state::{self, PhoneEvent, PHONE_EVENTS};

bind_interrupts!(struct Irqs {
    USBD => crate::isr_crumbs::IsrEnter<{ crate::isr_crumbs::USBD }>, InterruptHandler<peripherals::USBD>, crate::isr_crumbs::IsrExit;
});

static CONFIG_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
static BOS_DESCRIPTOR: StaticCell<[u8; 16]> = StaticCell::new();
static MSOS_DESCRIPTOR: StaticCell<[u8; 1]> = StaticCell::new();
static CONTROL_BUFFER: StaticCell<[u8; 64]> = StaticCell::new();
static CDC_STATE: StaticCell<State<'static>> = StaticCell::new();
static SERIAL: StaticCell<heapless::String<16>> = StaticCell::new();
static VBUS: StaticCell<SoftwareVbusDetect> = StaticCell::new();

/// Concrete USB driver used by the nRF52840.
pub type PhoneDriver = Driver<'static, &'static SoftwareVbusDetect>;

/// USB device handle, driven by [`usb_device_task`].
pub type PhoneUsb = UsbDevice<'static, PhoneDriver>;

/// CDC-ACM class handle, driven by [`phone_task`].
pub type PhoneCdc = CdcAcmClass<'static, PhoneDriver>;

/// Builds the USB device and CDC-ACM class.
///
/// The caller spawns [`usb_device_task`] and [`phone_task`] with the returned
/// handles.
pub fn build(usbd: embassy_nrf::Peri<'static, peripherals::USBD>) -> (PhoneUsb, PhoneCdc) {
    let vbus = VBUS.init(SoftwareVbusDetect::new(true, true));
    let driver = Driver::new(usbd, Irqs, &*vbus);

    let mut serial = heapless::String::<16>::new();
    for byte in state::device_id() {
        let _ = write!(serial, "{byte:02X}");
    }
    let serial = SERIAL.init(serial);

    let mut config = Config::new(0x1209, 0x0001);
    config.manufacturer = Some("oximesh");
    config.product = Some("oximesh");
    config.serial_number = Some(serial.as_str());
    config.max_power = 100;
    config.max_packet_size_0 = 64;

    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESCRIPTOR.init([0; 256]),
        BOS_DESCRIPTOR.init([0; 16]),
        MSOS_DESCRIPTOR.init([0; 1]),
        CONTROL_BUFFER.init([0; 64]),
    );

    let state = CDC_STATE.init(State::new());
    let class = CdcAcmClass::new(&mut builder, state, 64);
    let device = builder.build();

    (device, class)
}

/// Runs the USB device stack forever.
#[embassy_executor::task]
pub async fn usb_device_task(mut device: PhoneUsb) {
    device.run().await
}

/// Runs the StreamAPI phone session over USB CDC.
#[embassy_executor::task]
pub async fn phone_task(mut class: PhoneCdc) {
    let mut session = PhoneSession::new();
    let mut decoder = Decoder::new();
    let mut buffer = [0u8; 64];
    let mut stalled_at = Instant::MAX;

    loop {
        // Polled in this order: bytes that wait come before the time limit.
        match select3(
            class.read_packet(&mut buffer),
            PHONE_EVENTS.receive(),
            Timer::at(stalled_at),
        )
        .await
        {
            Either3::Third(()) => {
                crate::logln!("usb: frame stopped halfway");
                decoder.reset();
                stalled_at = Instant::MAX;
            }
            Either3::First(Ok(0)) => {}
            Either3::First(Ok(count)) => {
                for &byte in &buffer[..count] {
                    match decoder.push(byte) {
                        Ok(Some(payload)) => session.handle_frame(payload),
                        Ok(None) => {}
                        Err(error) => {
                            crate::logln!("usb: frame error: {error:?}");
                            decoder.reset();
                        }
                    }
                }
                drain(&mut class, &mut session).await;
                stalled_at = if decoder.mid_frame() {
                    Instant::now() + Duration::from_millis(FRAME_STALLED_MS)
                } else {
                    Instant::MAX
                };
            }
            Either3::First(Err(error)) => {
                crate::logln!("usb: read error: {error:?}");
                Timer::after(Duration::from_millis(100)).await;
            }
            Either3::Second(PhoneEvent::Packet(packet)) => {
                if session.is_active() && !session.push_packet(packet) {
                    crate::logln!("usb: packet queue full");
                }
                drain(&mut class, &mut session).await;
            }
            Either3::Second(PhoneEvent::Log(text)) => {
                if session.push_log(text.as_str()) {
                    drain(&mut class, &mut session).await;
                }
            }
            Either3::Second(PhoneEvent::Notice(notice)) => {
                if session.push_notification(notice) {
                    drain(&mut class, &mut session).await;
                }
            }
            #[cfg(feature = "xmodem")]
            Either3::Second(PhoneEvent::Xmodem(packet)) => {
                if session.push_xmodem(packet) {
                    drain(&mut class, &mut session).await;
                }
            }
        }
    }
}

async fn drain(class: &mut PhoneCdc, session: &mut PhoneSession) {
    let mut frame = [0u8; 520];

    while let Some(result) = session.next_frame(&mut frame) {
        match result {
            Ok(len) => write_all(class, &frame[..len]).await,
            Err(error) => crate::logln!("usb: encode error: {error:?}"),
        }
    }
}

async fn write_all(class: &mut PhoneCdc, mut data: &[u8]) {
    let packet_size = class.max_packet_size() as usize;

    while !data.is_empty() {
        let len = data.len().min(packet_size);
        match class.write_packet(&data[..len]).await {
            Ok(()) => {
                let full_packet = len == packet_size;
                data = &data[len..];
                if full_packet && data.is_empty() {
                    let _ = class.write_packet(&[]).await;
                }
            }
            Err(error) => {
                crate::logln!("usb: write error: {error:?}");
                break;
            }
        }
    }
}
