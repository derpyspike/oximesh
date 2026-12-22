// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Remembers, across a reset, which risky boot step was running. If the
//! node resets in the middle of one (watchdog, panic, lockup, or the reset
//! button pressed on a hung node), the next boot skips that step and runs
//! degraded, so BLE and USB still come up and say why.
//!
//! The mark lives in RAM that `cortex-m-rt` does not zero (`.uninit`): it
//! survives every reset except power-on, where the check word fails.

use core::mem::MaybeUninit;

/// A boot step that may hang or crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Mounting and reading the preference filesystem.
    Storage,
    /// Bringing up the LoRa radio.
    Radio,
    /// Not a step: Nexus `FSFORMAT CONFIRM` (or a factory reset on
    /// unreadable storage) asked the next boot to erase and format.
    Format,
    /// Not a step: `OXIBACKUP RESTORE CONFIRM` asked the next boot to put
    /// the Oxi Backup over the stored settings.
    Restore,
}

impl Phase {
    const fn code(self) -> u32 {
        match self {
            Phase::Storage => 1,
            Phase::Radio => 2,
            Phase::Format => 3,
            Phase::Restore => 4,
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        match code {
            1 => Some(Phase::Storage),
            2 => Some(Phase::Radio),
            3 => Some(Phase::Format),
            4 => Some(Phase::Restore),
            _ => None,
        }
    }
}

const MAGIC: u32 = 0x0B00_7FA5;

#[derive(Clone, Copy)]
#[repr(C)]
struct Mark {
    magic: u32,
    phase: u32,
    /// Bitwise complement of `phase`.
    check: u32,
}

#[link_section = ".uninit.OXIMESH_BOOT_PHASE"]
static mut MARK: MaybeUninit<Mark> = MaybeUninit::uninit();

fn read() -> Option<Phase> {
    // SAFETY: only the boot path touches the mark, on the executor thread;
    // every field is validated and `Mark` has no invalid bit patterns.
    let mark = unsafe { core::ptr::addr_of!(MARK).read_volatile().assume_init() };
    (mark.magic == MAGIC && mark.check == !mark.phase)
        .then(|| Phase::from_code(mark.phase))
        .flatten()
}

fn write(phase: u32) {
    let mark = Mark {
        magic: MAGIC,
        phase,
        check: !phase,
    };
    // SAFETY: see `read`.
    unsafe { core::ptr::addr_of_mut!(MARK).write_volatile(MaybeUninit::new(mark)) };
}

/// What the mark said at boot: 0xFF until first read, else a phase code
/// (0 for none). The later steps overwrite the mark, so keep the first read.
static AT_BOOT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0xFF);

/// The step the previous boot was in when it reset, if any. The first call
/// reads the mark; call it before the first [`enter`].
pub fn interrupted() -> Option<Phase> {
    use core::sync::atomic::Ordering;
    let mut code = AT_BOOT.load(Ordering::Relaxed);
    if code == 0xFF {
        code = read().map_or(0, Phase::code);
        AT_BOOT.store(code, Ordering::Relaxed);
    }
    Phase::from_code(code)
}

/// Marks `phase` as running.
pub fn enter(phase: Phase) {
    write(phase.code());
}

/// Marks the running step as finished.
pub fn leave() {
    write(0);
}

/// Whether to skip `phase` this boot: the previous boot reset inside it,
/// and this boot is not from power-on (`reset` as `SYS` prints it).
pub fn skip(phase: Phase, interrupted: Option<Phase>, reset: &str) -> bool {
    interrupted == Some(phase) && reset != "POR"
}

/// Asks the next boot to erase and format the preference partition, then
/// resets. Installed as the node's format hook while storage is unreadable.
pub fn format_on_next_boot() {
    enter(Phase::Format);
    crate::state::request_reset(1);
}

/// Asks the next boot to restore the Oxi Backup, then resets.
pub fn restore_on_next_boot() {
    enter(Phase::Restore);
    crate::state::request_reset(1);
}
