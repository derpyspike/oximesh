// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Serial phone API task.
//!
//! The serial console carries the StreamAPI: UART0 on boards with a USB-UART
//! chip (the V3's CP2102), the S3's own USB-Serial-JTAG on boards with only
//! native USB (`console = "usb"` in the manifest: Heltec V4, XIAO S3). The
//! task feeds bytes through the StreamAPI decoder and writes framed
//! `FromRadio` messages back; the protocol work itself lives in the shared
//! [`oximesh_node::phone_service::PhoneSession`].

use embassy_futures::select::{select, Either};
use embedded_io_async::{Read, Write};
use esp_hal::Async;
use oximesh_node::phone_service::PhoneSession;
use oximesh_phone::Decoder;

use crate::state::{self, PhoneEvent, PHONE_EVENTS};

/// Runs the serial phone API on UART0 forever.
#[embassy_executor::task]
pub async fn run_uart(
    tx: esp_hal::uart::UartTx<'static, Async>,
    rx: esp_hal::uart::UartRx<'static, Async>,
) {
    serve(tx, rx).await
}

/// Runs the serial phone API on the native USB-Serial-JTAG forever.
#[embassy_executor::task]
pub async fn run_usb(
    tx: esp_hal::usb::usb_serial_jtag::UsbSerialJtagTx<'static, Async>,
    rx: esp_hal::usb::usb_serial_jtag::UsbSerialJtagRx<'static, Async>,
) {
    serve(tx, rx).await
}

async fn serve<W: Write, R: Read>(mut tx: W, mut rx: R) {
    let mut session = PhoneSession::new();
    let mut decoder = Decoder::new();
    let mut buffer = [0u8; 64];

    loop {
        match select(rx.read(&mut buffer), PHONE_EVENTS.receive()).await {
            Either::First(Ok(count)) => {
                for &byte in &buffer[..count] {
                    match decoder.push(byte) {
                        Ok(Some(payload)) => session.handle_frame(payload),
                        Ok(None) => {}
                        Err(error) => {
                            crate::logln!("phone: frame error: {error:?}");
                            decoder.reset();
                        }
                    }
                }
                state::set_phone_active(session.is_active());
                drain(&mut session, &mut tx).await;
            }
            Either::First(Err(error)) => {
                crate::logln!(
                    "phone: serial read error: {:?}",
                    embedded_io_async::Error::kind(&error)
                );
            }
            Either::Second(PhoneEvent::Packet(packet)) => {
                if session.is_active() && !session.push_packet(packet) {
                    crate::logln!("phone: packet queue full");
                }
                drain(&mut session, &mut tx).await;
            }
            Either::Second(PhoneEvent::Log(text)) => {
                if session.push_log(text.as_str()) {
                    drain(&mut session, &mut tx).await;
                }
            }
            Either::Second(PhoneEvent::Notice(notice)) => {
                if session.push_notification(notice) {
                    drain(&mut session, &mut tx).await;
                }
            }
            #[cfg(feature = "xmodem")]
            Either::Second(PhoneEvent::Xmodem(packet)) => {
                if session.push_xmodem(packet) {
                    drain(&mut session, &mut tx).await;
                }
            }
        }
    }
}

async fn drain<W: Write>(session: &mut PhoneSession, tx: &mut W) {
    let mut frame = [0u8; 520];

    while let Some(result) = session.next_frame(&mut frame) {
        match result {
            Ok(len) => write_all(tx, &frame[..len]).await,
            Err(error) => crate::logln!("phone: encode error: {error:?}"),
        }
    }
}

async fn write_all<W: Write>(tx: &mut W, mut data: &[u8]) {
    while !data.is_empty() {
        match tx.write(data).await {
            Ok(0) => break,
            Ok(written) => data = &data[written..],
            Err(error) => {
                crate::logln!(
                    "phone: serial write error: {:?}",
                    embedded_io_async::Error::kind(&error)
                );
                break;
            }
        }
    }
}
