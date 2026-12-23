// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Crash record that survives a reset (`crash-capture` feature).
//!
//! A panic, a HardFault or a watchdog timeout writes a small record into RAM
//! that the startup code does not initialise, and the MCU then resets. The
//! next boot reads the record, clears it and reports it over USB, so a failure
//! can be diagnosed without a debug probe and without relying on an LED.
//!
//! For a panic the record holds the message and location. For a HardFault or a
//! watchdog timeout it holds the program counter and link register of the code
//! that was running; `arm-none-eabi-addr2line -e firmware.elf <pc>` turns that
//! into a function and line.
//!
//! RAM contents survive a soft or watchdog reset on the nRF52840, but nothing
//! guarantees that the bootloader leaves this region alone on the way through.
//! The record therefore carries a magic value and a checksum, and a record
//! that fails either check is ignored.
//!
//! Strictly, reading a `MaybeUninit` static that Rust never wrote is not
//! covered by the language's rules, even though the hardware always holds some
//! value there. This is the usual way retained RAM is done on Cortex-M; the
//! fully rigorous form reserves the region in the linker script and reads it
//! through a raw pointer to a linker symbol.

use core::fmt::Write as _;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

/// Longest panic message kept, in bytes.
///
/// 160 bytes truncates the `nrf-softdevice` peripheral-fault message before
/// the PREGION value; keep enough room for the PC and PREGION fields.
pub const MESSAGE_LEN: usize = 240;

const MAGIC: u32 = 0x4F58_4352; // "OXCR"

/// What ended the previous run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A Rust panic.
    Panic,
    /// A Cortex-M HardFault.
    HardFault,
    /// The watchdog fired: the executor stopped feeding it.
    Watchdog,
    /// An assertion inside the S140 SoftDevice failed.
    SoftDeviceAssert,
    /// The app touched memory or a peripheral that belongs to the S140.
    SoftDeviceMemory,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Record {
    magic: u32,
    checksum: u32,
    kind: u32,
    pc: u32,
    lr: u32,
    len: u32,
    message: [u8; MESSAGE_LEN],
}

/// The crash record. `.uninit` is not zeroed by `cortex-m-rt`.
#[link_section = ".uninit.OXIMESH_CRASH"]
static mut RECORD: MaybeUninit<Record> = MaybeUninit::uninit();

/// Set once a handler has started, so a fault inside a handler does not
/// overwrite the first record.
static HANDLING: AtomicBool = AtomicBool::new(false);

/// A crash read back after the reset it caused.
#[derive(Clone, Debug)]
pub struct Report {
    /// What ended the previous run.
    pub kind: Kind,
    /// Program counter of the interrupted code (zero for a panic).
    pub pc: u32,
    /// Link register of the interrupted code (zero for a panic; the S140's
    /// `info` for its faults).
    pub lr: u32,
    /// Panic message and location, truncated to [`MESSAGE_LEN`]. ASCII only.
    pub message: heapless::String<MESSAGE_LEN>,
}

struct Truncating {
    bytes: [u8; MESSAGE_LEN],
    len: usize,
}

impl Truncating {
    const fn new() -> Self {
        Self {
            bytes: [0; MESSAGE_LEN],
            len: 0,
        }
    }
}

impl core::fmt::Write for Truncating {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let room = MESSAGE_LEN - self.len;
        let take = text.len().min(room);
        self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

fn checksum(record: &Record) -> u32 {
    let mut sum = record.kind ^ record.pc.rotate_left(7) ^ record.lr.rotate_left(13) ^ record.len;
    for &byte in &record.message {
        sum = sum.rotate_left(5) ^ u32::from(byte);
    }
    sum ^ MAGIC
}

fn store(kind: Kind, pc: u32, lr: u32, message: &Truncating) {
    let mut record = Record {
        magic: MAGIC,
        checksum: 0,
        kind: match kind {
            Kind::Panic => 1,
            Kind::HardFault => 2,
            Kind::Watchdog => 3,
            Kind::SoftDeviceAssert => 4,
            Kind::SoftDeviceMemory => 5,
        },
        pc,
        lr,
        len: message.len as u32,
        message: message.bytes,
    };
    record.checksum = checksum(&record);
    // SAFETY: interrupts are disabled by the caller and this is the only
    // writer; the pointer is to a static of the right type.
    unsafe {
        core::ptr::addr_of_mut!(RECORD).write_volatile(MaybeUninit::new(record));
    }
}

/// True the first time a handler calls it; false on a nested crash.
fn enter() -> bool {
    cortex_m::interrupt::disable();
    !HANDLING.swap(true, Ordering::Relaxed)
}

/// Records a panic. Call from the panic handler, then reset.
pub fn record_panic(info: &core::panic::PanicInfo<'_>) {
    if !enter() {
        return;
    }
    let mut message = Truncating::new();
    let _ = write!(message, "{info}");
    store(Kind::Panic, 0, 0, &message);
}

/// Records a HardFault. Call from the fault handler, then reset.
pub fn record_hard_fault(pc: u32, lr: u32) {
    if !enter() {
        return;
    }
    store(Kind::HardFault, pc, lr, &Truncating::new());
}

/// Records a fault the S140 reported. Call from its fault handler, then
/// reset. That handler runs inside a HardFault: nothing here may panic.
///
/// `info` (Nordic's: 0 = RAM, else the PREGION bits) goes where LR would.
pub fn record_softdevice(assert: bool, pc: u32, info: u32) {
    if !enter() {
        return;
    }
    let kind = if assert {
        Kind::SoftDeviceAssert
    } else {
        Kind::SoftDeviceMemory
    };
    store(kind, pc, info, &Truncating::new());
}

/// Records where the CPU was when the watchdog fired.
///
/// Call from the watchdog interrupt. The chip resets about 60 microseconds
/// after that interrupt is raised, so this must stay short.
pub fn record_watchdog(pc: u32, lr: u32) {
    if !enter() {
        return;
    }
    store(Kind::Watchdog, pc, lr, &Truncating::new());
}

/// Returns the crash that caused the last reset, if any, and clears it.
///
/// Call once, early in boot, before anything else can crash.
pub fn take() -> Option<Report> {
    // SAFETY: called once from the single boot path before tasks run. The
    // bytes may be arbitrary, which is why every field is validated before
    // use; `Record` has no invalid bit patterns. See the module docs for the
    // caveat about reading memory Rust never initialised.
    let record = unsafe { core::ptr::addr_of!(RECORD).read_volatile().assume_init() };
    if record.magic != MAGIC {
        return None;
    }
    // SAFETY: as above; overwrite the magic so the record is reported once.
    unsafe {
        let mut cleared = record;
        cleared.magic = 0;
        core::ptr::addr_of_mut!(RECORD).write_volatile(MaybeUninit::new(cleared));
    }
    if record.checksum != checksum(&record) {
        return None;
    }
    let kind = match record.kind {
        1 => Kind::Panic,
        2 => Kind::HardFault,
        3 => Kind::Watchdog,
        4 => Kind::SoftDeviceAssert,
        5 => Kind::SoftDeviceMemory,
        _ => return None,
    };
    let len = (record.len as usize).min(MESSAGE_LEN);
    let mut message = heapless::String::new();
    for &byte in &record.message[..len] {
        // Keep the report printable whatever the bytes were. Every character
        // pushed is ASCII, so any byte offset is a character boundary.
        let character = if byte.is_ascii_graphic() || byte == b' ' {
            byte as char
        } else {
            '?'
        };
        let _ = message.push(character);
    }
    Some(Report {
        kind,
        pc: record.pc,
        lr: record.lr,
        message,
    })
}

const STREAK_MAGIC: u32 = 0x4F58_534B; // "OXSK"

#[repr(C)]
#[derive(Clone, Copy)]
struct Streak {
    magic: u32,
    count: u32,
    /// Bitwise complement of `count`, as a cheap integrity check.
    check: u32,
}

/// Number of abnormal resets in a row, kept across resets like [`RECORD`].
#[link_section = ".uninit.OXIMESH_STREAK"]
static mut STREAK: MaybeUninit<Streak> = MaybeUninit::uninit();

fn read_streak() -> u32 {
    // SAFETY: only the boot path and the feeder task touch this, both on the
    // executor thread; every field is validated and `Streak` has no invalid
    // bit patterns.
    let streak = unsafe { core::ptr::addr_of!(STREAK).read_volatile().assume_init() };
    if streak.magic == STREAK_MAGIC && streak.check == !streak.count {
        streak.count
    } else {
        0
    }
}

fn write_streak(count: u32) {
    let streak = Streak {
        magic: STREAK_MAGIC,
        count,
        check: !count,
    };
    // SAFETY: see `read_streak`.
    unsafe {
        core::ptr::addr_of_mut!(STREAK).write_volatile(MaybeUninit::new(streak));
    }
}

/// Updates the abnormal-reset streak at boot and returns the new value.
///
/// Pass `true` when this boot follows a crash, a watchdog reset or a lockup.
/// Any other boot starts the streak again from zero.
pub fn note_boot(abnormal: bool) -> u32 {
    let count = if abnormal {
        read_streak().saturating_add(1)
    } else {
        0
    };
    write_streak(count);
    count
}

/// Forgets the streak once the node has stayed up long enough to be trusted.
pub fn clear_streak() {
    write_streak(0);
}
