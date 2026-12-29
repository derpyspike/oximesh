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

use core::cell::RefCell;

use critical_section::Mutex;
use embassy_futures::select::{select, select3, Either, Either3};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, pipe::Pipe};
use embassy_time::{Duration, Instant, Timer};
use embedded_io_async::{Read, Write};
use esp_hal::{
    uart::{Uart, UartInterrupt},
    Async, Blocking,
};
use oximesh_node::phone_service::PhoneSession;
use oximesh_phone::{Decoder, FRAME_STALLED_MS};

use crate::state::{self, PhoneEvent, PHONE_EVENTS};

/// UART0, shared by the interrupt that receives and the task that sends.
static UART: Mutex<RefCell<Option<Uart<'static, Blocking>>>> = Mutex::new(RefCell::new(None));

/// What the app sent. The hardware holds only 128 bytes (11 ms): without this
/// a frame that came while the node was sending, or busy with the key of a
/// DM, was cut. Twice the 256 bytes of the Arduino core C++ uses.
static UART_RX: Pipe<CriticalSectionRawMutex, 512> = Pipe::new();

#[esp_hal::handler]
fn uart_received() {
    critical_section::with(|cs| {
        let mut uart = UART.borrow_ref_mut(cs);
        let Some(uart) = uart.as_mut() else { return };
        uart.clear_interrupts(UartInterrupt::RxFifoFull | UartInterrupt::RxTimeout);
        let mut bytes = [0u8; 32];
        while uart.read_ready() {
            // An error (line noise, overflow) is told once; the bytes follow.
            if let Ok(count) = uart.read_buffered(&mut bytes) {
                // A write stops at the end of the ring: go on at its start.
                let mut rest = &bytes[..count];
                while let Ok(written @ 1..) = UART_RX.try_write(rest) {
                    rest = &rest[written..];
                }
            }
        }
    });
}

/// Runs the serial phone API on UART0 forever.
#[embassy_executor::task]
pub async fn run_uart(mut uart: Uart<'static, Blocking>) {
    uart.set_interrupt_handler(uart_received);
    uart.listen(UartInterrupt::RxFifoFull | UartInterrupt::RxTimeout);
    critical_section::with(|cs| UART.borrow_ref_mut(cs).replace(uart));
    serve(UartWriter, UartReader).await
}

/// Reads what the interrupt received.
struct UartReader;

impl embedded_io_async::ErrorType for UartReader {
    type Error = embedded_io_async::ErrorKind;
}

impl Read for UartReader {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Self::Error> {
        Ok(UART_RX.read(buffer).await)
    }
}

/// Sends on UART0 as its FIFO empties.
struct UartWriter;

impl embedded_io_async::ErrorType for UartWriter {
    type Error = embedded_io_async::ErrorKind;
}

impl Write for UartWriter {
    async fn write(&mut self, data: &[u8]) -> Result<usize, Self::Error> {
        loop {
            let sent = critical_section::with(|cs| {
                let mut uart = UART.borrow_ref_mut(cs);
                let uart = uart.as_mut().filter(|uart| uart.write_ready())?;
                Some(uart.write(data))
            });
            match sent {
                Some(sent) => return sent.map_err(|_| embedded_io_async::ErrorKind::Other),
                None => Timer::after_millis(1).await,
            }
        }
    }
}

/// Runs the serial phone API on the native USB-Serial-JTAG forever.
#[embassy_executor::task]
pub async fn run_usb(
    tx: esp_hal::usb::usb_serial_jtag::UsbSerialJtagTx<'static, Async>,
    rx: esp_hal::usb::usb_serial_jtag::UsbSerialJtagRx<'static, Async>,
) {
    serve(
        UsbWriter {
            tx,
            host_reads: true,
        },
        rx,
    )
    .await
}

/// Writes to the native USB port without esp-hal's async `write`. That one
/// waits for an "IN empty" interrupt which does not always come when an app
/// left in the middle of a frame: the task then never read again, and the
/// next app hung. This one looks at the FIFO itself, and drops the frame when
/// the host does not read it (as the Arduino core C++ uses).
struct UsbWriter {
    tx: esp_hal::usb::usb_serial_jtag::UsbSerialJtagTx<'static, Async>,
    /// The host took the last packet, so the next one is worth a wait.
    host_reads: bool,
}

impl UsbWriter {
    /// Bytes in one full-speed USB packet, and in the FIFO.
    const PACKET: usize = 64;

    /// Waits until the FIFO is free; false when the host does not read.
    async fn ready(&mut self) -> bool {
        let limit = Duration::from_millis(if self.host_reads { 1_000 } else { 20 });
        let start = Instant::now();
        loop {
            let conf = esp_hal::peripherals::USB_DEVICE::regs().ep1_conf().read();
            self.host_reads = conf.serial_in_ep_data_free().bit_is_set();
            if self.host_reads || start.elapsed() > limit {
                return self.host_reads;
            }
            Timer::after_micros(200).await;
        }
    }
}

impl embedded_io_async::ErrorType for UsbWriter {
    type Error = embedded_io_async::ErrorKind;
}

impl Write for UsbWriter {
    /// Sends one packet.
    async fn write(&mut self, data: &[u8]) -> Result<usize, Self::Error> {
        if !self.ready().await {
            return Err(embedded_io_async::ErrorKind::TimedOut);
        }
        let len = data.len().min(Self::PACKET);
        for &byte in &data[..len] {
            let _ = self.tx.write_byte_nb(byte);
        }
        let _ = self.tx.flush_tx_nb();
        if len == Self::PACKET && data.len() == len && self.ready().await {
            // The host waits for a short packet before it hands on a full
            // one: end the frame with an empty packet.
            let _ = self.tx.flush_tx_nb();
        }
        Ok(len)
    }
}

async fn serve<W: Write, R: Read>(mut tx: W, mut rx: R) {
    let mut session = PhoneSession::new();
    let mut decoder = Decoder::new();
    // More than arrives while one frame goes out, or the input falls behind.
    let mut buffer = [0u8; 256];
    let mut frame = [0u8; 520];
    let mut stalled_at = Instant::MAX;
    let mut sending = false;

    loop {
        // One frame, then a look at what the app sent: the node list takes
        // seconds on a UART, and the app does not wait for its end.
        if sending {
            match session.next_frame(&mut frame) {
                Some(Ok(len)) => write_all(&mut tx, &frame[..len]).await,
                Some(Err(error)) => crate::logln!("phone: encode error: {error:?}"),
                None => sending = false,
            }
        }
        // Polled in this order: bytes that wait come before the time limit.
        let event = if sending {
            match select(rx.read(&mut buffer), core::future::ready(())).await {
                Either::First(read) => Either3::First(read),
                Either::Second(()) => continue,
            }
        } else {
            select3(
                rx.read(&mut buffer),
                PHONE_EVENTS.receive(),
                Timer::at(stalled_at),
            )
            .await
        };
        match event {
            Either3::Third(()) => {
                crate::logln!("phone: frame stopped halfway");
                decoder.reset();
                stalled_at = Instant::MAX;
            }
            Either3::First(Ok(count)) => {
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
                sending = true;
                stalled_at = if decoder.mid_frame() {
                    Instant::now() + Duration::from_millis(FRAME_STALLED_MS)
                } else {
                    Instant::MAX
                };
            }
            Either3::First(Err(error)) => {
                crate::logln!(
                    "phone: serial read error: {:?}",
                    embedded_io_async::Error::kind(&error)
                );
            }
            Either3::Second(PhoneEvent::Packet(packet)) => {
                if session.is_active() && !session.push_packet(packet) {
                    crate::logln!("phone: packet queue full");
                }
                sending = true;
            }
            Either3::Second(PhoneEvent::Log(text)) => {
                sending = session.push_log(text.as_str());
            }
            Either3::Second(PhoneEvent::Notice(notice)) => {
                sending = session.push_notification(notice);
            }
            #[cfg(feature = "xmodem")]
            Either3::Second(PhoneEvent::Xmodem(packet)) => {
                sending = session.push_xmodem(packet);
            }
        }
    }
}

async fn write_all<W: Write>(tx: &mut W, mut data: &[u8]) {
    while !data.is_empty() {
        match tx.write(data).await {
            Ok(0) => break,
            Ok(written) => data = &data[written..],
            // Nobody reads: no log line either, it would come back here.
            Err(error)
                if embedded_io_async::Error::kind(&error)
                    == embedded_io_async::ErrorKind::TimedOut =>
            {
                break;
            }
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
