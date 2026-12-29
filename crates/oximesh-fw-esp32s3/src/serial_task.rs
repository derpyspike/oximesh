// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The UART of the serial module (`oximesh_node::serial_module`), on UART2
//! and the two pins of its config.

use embassy_futures::select::{select3, Either3};
use embassy_time::{with_timeout, Duration, Instant, Timer};
use embedded_io_async::Write;
use esp_hal::{
    peripherals::UART2,
    uart::{Config, Uart, UartRx, UartTx},
    Async,
};
use oximesh_node::serial_module::{self, Settings, OUTPUT, PAYLOAD};

use crate::{gpio, state};

/// How often a changed config is looked for.
const CONFIG_CHECK: Duration = Duration::from_secs(2);

/// Runs the UART while the module is on.
#[embassy_executor::task]
pub async fn run(mut uart: UART2<'static>) {
    let mut refused = None;
    loop {
        Timer::after(CONFIG_CHECK).await;
        let Some(settings) = serial_module::settings() else {
            continue;
        };
        if refused == Some(settings) {
            continue;
        }
        let (Ok(rx), Ok(tx)) = (gpio::free_pin(settings.rx), gpio::free_pin(settings.tx)) else {
            refuse(&settings);
            refused = Some(settings);
            continue;
        };
        let config = Config::default().with_baudrate(settings.baud);
        let Ok(opened) = Uart::new(uart.reborrow(), config) else {
            refuse(&settings);
            refused = Some(settings);
            continue;
        };
        state::log(format_args!(
            "serial: rx {} tx {} at {}",
            settings.rx, settings.tx, settings.baud
        ));
        let (rx, tx) = opened.with_rx(rx).with_tx(tx).into_async().split();
        serve(&settings, rx, tx).await;
    }
}

fn refuse(settings: &Settings) {
    let mut text = heapless::String::<80>::new();
    let _ = core::fmt::Write::write_fmt(
        &mut text,
        format_args!(
            "Serial module off: pins {}/{} at {} baud can't be used.",
            settings.rx, settings.tx, settings.baud
        ),
    );
    state::notify_phone(
        oximesh_proto::meshtastic::LogRecord_::Level::Error,
        oximesh_phone::NotificationKind::Plain,
        0,
        &text,
    );
}

/// Until the config changes.
async fn serve(settings: &Settings, mut rx: UartRx<'_, Async>, mut tx: UartTx<'_, Async>) {
    let mut packet = [0u8; PAYLOAD];
    let mut last_report = Instant::now();
    while serial_module::settings().as_ref() == Some(settings) {
        match select3(
            rx.read_async(&mut packet[..1]),
            OUTPUT.receive(),
            Timer::after(CONFIG_CHECK),
        )
        .await
        {
            Either3::First(Ok(1..)) if settings.reads() => {
                let len = 1 + fill(&mut rx, &mut packet[1..], settings.timeout_ms).await;
                if settings.send(&packet[..len]) {
                    let _ = tx.write_all(&packet[..len]).await;
                }
            }
            // A break or an overrun: the next bytes are good again.
            Either3::First(_) => Timer::after_millis(1).await,
            Either3::Second(bytes) => {
                let _ = tx.write_all(&bytes).await;
            }
            Either3::Third(()) => {}
        }
        let due = settings
            .report_every_ms()
            .is_some_and(|every| last_report.elapsed() >= Duration::from_millis(every.into()));
        if due {
            last_report = Instant::now();
            let mut index = 0;
            while let Some(line) = settings.report(index) {
                let _ = tx.write_all(line.as_bytes()).await;
                index += 1;
            }
        }
    }
}

/// Reads on until the line is silent or the packet full.
async fn fill(rx: &mut UartRx<'_, Async>, buffer: &mut [u8], timeout_ms: u32) -> usize {
    let silence = Duration::from_millis(timeout_ms.into());
    let mut len = 0;
    while len < buffer.len() {
        match with_timeout(silence, rx.read_async(&mut buffer[len..])).await {
            Ok(Ok(count)) => len += count,
            _ => break,
        }
    }
    len
}
