// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Crash record that survives the reset (ESP32-S3), as nRF `crash-capture`.
//!
//! A panic resets the chip (C++ does the same), and after the reset the boot
//! reason only says `SOFTWARE`, which is also what an intended restart
//! leaves. So the panic handler writes the panic's location and message into
//! RTC fast memory, which a software reset keeps; the next boot reads it
//! once, logs it and reports it in `FAULTS` (Jenny, 2026-12-07: Arcanine
//! restarted at 18:29 with nobody asking it to). An unhandled CPU exception
//! reaches the same handler: esp-hal turns it into a panic.
//!
//! The record is plain `u32` words (esp-hal zeroes them on a cold boot and
//! keeps them across resets) with a magic value and a checksum, so stale or
//! half-written contents are ignored.

use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, Ordering};

use esp_hal::ram;

/// Longest message kept, in bytes.
pub const MESSAGE_LEN: usize = 192;

const MAGIC: u32 = 0x4F58_4352; // "OXCR"
const HEADER: usize = 3; // magic, checksum, length
const WORDS: usize = HEADER + MESSAGE_LEN / 4;

#[ram(unstable(rtc_fast, persistent))]
static mut RECORD: [u32; WORDS] = [0; WORDS];

/// Set by the first panic, so a panic inside the handler keeps the first.
static HANDLING: AtomicBool = AtomicBool::new(false);

struct Truncating {
    bytes: [u8; MESSAGE_LEN],
    len: usize,
}

impl core::fmt::Write for Truncating {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let take = text.len().min(MESSAGE_LEN - self.len);
        self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

fn checksum(len: u32, message: &[u32]) -> u32 {
    message
        .iter()
        .fold(len.rotate_left(11) ^ MAGIC, |sum, &word| {
            sum.rotate_left(5) ^ word
        })
}

/// Records a panic: `file:line: message`, the file without its directories.
/// Call from the panic handler, then reset.
pub fn record_panic(info: &core::panic::PanicInfo<'_>) {
    if HANDLING.swap(true, Ordering::Relaxed) {
        return;
    }
    let mut text = Truncating {
        bytes: [0; MESSAGE_LEN],
        len: 0,
    };
    if let Some(location) = info.location() {
        let file = location.file();
        let file = file.rsplit('/').next().unwrap_or(file);
        let _ = write!(text, "{file}:{}: ", location.line());
    }
    let _ = write!(text, "{}", info.message());
    let mut words = [0u32; WORDS];
    for (index, chunk) in text.bytes.chunks(4).enumerate() {
        words[HEADER + index] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    words[0] = MAGIC;
    words[2] = text.len as u32;
    words[1] = checksum(words[2], &words[HEADER..]);
    // SAFETY: the only writer, once (HANDLING), on the panicking core just
    // before it resets; plain words, any bit pattern is valid.
    unsafe { core::ptr::addr_of_mut!(RECORD).write_volatile(words) };
}

/// The panic that caused the last reset, if any, and clears it. Call once,
/// early in boot.
pub fn take() -> Option<heapless::String<MESSAGE_LEN>> {
    // SAFETY: read and cleared once from the boot path before tasks run;
    // plain words, validated below.
    let words = unsafe { core::ptr::addr_of!(RECORD).read_volatile() };
    if words[0] != MAGIC {
        return None;
    }
    // SAFETY: as above.
    unsafe { core::ptr::addr_of_mut!(RECORD).write_volatile([0; WORDS]) };
    if words[1] != checksum(words[2], &words[HEADER..]) {
        return None;
    }
    let len = (words[2] as usize).min(MESSAGE_LEN);
    let mut message = heapless::String::new();
    for &word in &words[HEADER..] {
        for byte in word.to_le_bytes() {
            if message.len() >= len {
                break;
            }
            // Printable whatever the bytes were; every char pushed is ASCII.
            let shown = if byte.is_ascii_graphic() || byte == b' ' {
                byte as char
            } else {
                '?'
            };
            let _ = message.push(shown);
        }
    }
    Some(message)
}

/// Logs the panic that caused the last reset and lists it in `FAULTS`
/// (Boot, degraded). Call once the logger is installed.
pub fn report_previous() {
    let Some(message) = take() else {
        return;
    };
    crate::state::log(format_args!("boot: reset after panic: {message}"));
    oximesh_node::faults::report(
        oximesh_node::faults::Subsystem::Boot,
        oximesh_node::faults::Health::Degraded,
        format_args!("panic {message}"),
    );
}
