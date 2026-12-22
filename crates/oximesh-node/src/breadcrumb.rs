// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Breadcrumbs: where the firmware was when a watchdog reset hit.
//!
//! Two bytes in RAM that a reset leaves alone (nRF52 `.uninit`): the last
//! spot normal code passed ([`mark`]), and the interrupt handler currently
//! running ([`isr_enter`] / [`isr_exit`], 0 outside one). On the nRF52 the
//! watchdog interrupt shares priority P2 with every peripheral interrupt
//! (S140 keeps P0, P1 and P4), so a hang inside one of them, or in a long
//! critical section, resets without a hang record; the breadcrumbs still
//! say where it was. The next boot reads them once ([`take`]).
//!
//! A magic word tells them from the random RAM of a power-on. Elsewhere
//! (ESP32) they are ordinary statics and only show the current run.

use core::mem::MaybeUninit;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

/// A place the firmware passes. The boot report prints its number (`last=`
/// normal code, `isr=` the interrupt that was running); the numbers are
/// these, 128 and up the interrupt handlers. No name table: the nRF TRACE
/// build has no flash left for one.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Spot {
    None = 0,
    // Normal code.
    RadioWait = 1,
    RadioRx = 2,
    RadioTx = 3,
    RadioCad = 4,
    RadioArm = 5,
    RadioRecover = 6,
    RadioLink = 7,
    RadioCommand = 8,
    RadioTick = 9,
    StorageSave = 10,
    StorageDone = 11,
    BleEvent = 12,
    BleAdvertise = 13,
    GpsRead = 14,
    GpsError = 15,
    WatchdogFeed = 16,
    JenCoreTx = 17,
    // Interrupt handlers.
    IsrSpim = 128,
    IsrUarte = 129,
    IsrUsbd = 130,
    IsrQspi = 131,
    IsrSaadc = 132,
    IsrTwim = 133,
    IsrTemp = 134,
}

const MAGIC: u32 = 0x4F58_4243; // "OXBC"

#[repr(C)]
struct Crumbs {
    magic: u32,
    task: u8,
    isr: u8,
    /// PC and LR the watchdog interrupt found (0: it did not run).
    wdt_pc: u32,
    wdt_lr: u32,
}

/// What a run left behind (see [`take`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Left {
    /// Last [`Spot`] of normal code.
    pub task: u8,
    /// The interrupt handler that was running, or 0.
    pub isr: u8,
    /// PC and LR from the watchdog interrupt, when it ran.
    pub watchdog: Option<(u32, u32)>,
}

#[cfg_attr(
    all(target_arch = "arm", target_os = "none"),
    link_section = ".uninit.OXIMESH_BREADCRUMB"
)]
static mut CRUMBS: MaybeUninit<Crumbs> = MaybeUninit::uninit();

fn crumbs() -> *mut Crumbs {
    // Only a pointer is taken; every access is a volatile byte or word
    // access, as for any retained-RAM location.
    addr_of_mut!(CRUMBS).cast::<Crumbs>()
}

/// Normal code passed `spot`. One byte store.
#[inline(always)]
pub fn mark(spot: Spot) {
    // SAFETY: a single-byte volatile store to our own static.
    unsafe { write_volatile(addr_of_mut!((*crumbs()).task), spot as u8) }
}

/// An interrupt handler starts.
#[inline(always)]
pub fn isr_enter(spot: Spot) {
    isr_enter_code(spot as u8);
}

/// [`isr_enter`] by the spot's number (for const-generic handlers).
#[inline(always)]
pub fn isr_enter_code(code: u8) {
    // SAFETY: as in `mark`.
    unsafe { write_volatile(addr_of_mut!((*crumbs()).isr), code) }
}

/// The interrupt handler ends.
#[inline(always)]
pub fn isr_exit() {
    // SAFETY: as in `mark`.
    unsafe { write_volatile(addr_of_mut!((*crumbs()).isr), 0) }
}

/// From the watchdog interrupt, first thing: where it found the CPU. Two
/// word stores, done long before the reset ~60 µs after the interrupt
/// (the full crash record may not be).
#[inline(always)]
pub fn watchdog(pc: u32, lr: u32) {
    // SAFETY: as in `mark`.
    unsafe {
        write_volatile(addr_of_mut!((*crumbs()).wdt_pc), pc);
        write_volatile(addr_of_mut!((*crumbs()).wdt_lr), lr);
    }
}

/// The previous run's breadcrumbs, when it left some; starts this run's.
/// Call once, first thing at boot.
pub fn take() -> Option<Left> {
    let crumbs = crumbs();
    // SAFETY: volatile reads of our own static; garbage is filtered by the
    // magic word.
    let previous = unsafe {
        (read_volatile(addr_of!((*crumbs).magic)) == MAGIC).then(|| {
            let pc = read_volatile(addr_of!((*crumbs).wdt_pc));
            Left {
                task: read_volatile(addr_of!((*crumbs).task)),
                isr: read_volatile(addr_of!((*crumbs).isr)),
                watchdog: (pc != 0).then(|| (pc, read_volatile(addr_of!((*crumbs).wdt_lr)))),
            }
        })
    };
    // SAFETY: as above.
    unsafe {
        write_volatile(addr_of_mut!((*crumbs).task), 0);
        write_volatile(addr_of_mut!((*crumbs).isr), 0);
        write_volatile(addr_of_mut!((*crumbs).wdt_pc), 0);
        write_volatile(addr_of_mut!((*crumbs).wdt_lr), 0);
        write_volatile(addr_of_mut!((*crumbs).magic), MAGIC);
    }
    previous
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_leaves_its_last_spot_and_interrupt() {
        // One test owns the static: the first take starts a run.
        let _ = take();
        mark(Spot::RadioTx);
        isr_enter(Spot::IsrUarte);
        watchdog(0x0004_1234, 0x0004_5679);
        assert_eq!(
            take(),
            Some(Left {
                task: Spot::RadioTx as u8,
                isr: Spot::IsrUarte as u8,
                watchdog: Some((0x0004_1234, 0x0004_5679)),
            })
        );
        // A finished handler leaves 0; no watchdog, no PC.
        mark(Spot::GpsRead);
        isr_enter(Spot::IsrSpim);
        isr_exit();
        assert_eq!(
            take(),
            Some(Left {
                task: Spot::GpsRead as u8,
                isr: 0,
                watchdog: None,
            })
        );
    }
}
