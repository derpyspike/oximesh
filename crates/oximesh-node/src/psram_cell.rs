// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Buffers that live in PSRAM on boards that have it (Jenny, 2026-12-07).
//!
//! On an ESP32-S3 every static in internal RAM is taken off the main stack
//! (the stack is the DRAM left after `.bss` and the heap), so the larger
//! node buffers move to PSRAM there: [`psram_static!`] declares a
//! `critical_section`-guarded `RefCell` that, with the `psram-buffers`
//! feature, is placed in PSRAM by [`PsramCell::place`] at boot (or on first
//! use) and, without it, stays an ordinary static. Call sites are the same
//! either way: `NAME.borrow(cs).borrow_mut()`.

use core::cell::RefCell;

use critical_section::{CriticalSection, Mutex};

/// A `Mutex<RefCell<T>>` whose storage is a plain static, or PSRAM with the
/// `psram-buffers` feature. Declare it with [`psram_static!`].
pub struct PsramCell<T: 'static> {
    #[cfg(not(feature = "psram-buffers"))]
    inner: Mutex<RefCell<T>>,
    #[cfg(feature = "psram-buffers")]
    slot: Mutex<core::cell::Cell<Option<&'static RefCell<T>>>>,
    #[cfg(feature = "psram-buffers")]
    init: fn() -> T,
}

// SAFETY: as `critical_section::Mutex<RefCell<T>>`, which is `Sync` for
// `T: Send`: the `RefCell` is reached only through `borrow`, which takes a
// `CriticalSection` token, so no two contexts touch it at once; the slot
// pointer itself sits in a critical-section `Mutex`.
#[cfg(feature = "psram-buffers")]
unsafe impl<T: Send> Sync for PsramCell<T> {}

impl<T: 'static> PsramCell<T> {
    /// A cell kept in internal RAM.
    #[cfg(not(feature = "psram-buffers"))]
    pub const fn new(value: T) -> Self {
        Self {
            inner: Mutex::new(RefCell::new(value)),
        }
    }

    /// A cell placed in PSRAM, built by `init` when first placed.
    #[cfg(feature = "psram-buffers")]
    pub const fn new(init: fn() -> T) -> Self {
        Self {
            slot: Mutex::new(core::cell::Cell::new(None)),
            init,
        }
    }

    /// The value, behind its `RefCell`.
    #[cfg(not(feature = "psram-buffers"))]
    pub fn borrow<'cs>(&'cs self, cs: CriticalSection<'cs>) -> &'cs RefCell<T> {
        self.inner.borrow(cs)
    }

    /// The value, behind its `RefCell`; placed on first use if boot has not
    /// done it ([`Self::place`]).
    #[cfg(feature = "psram-buffers")]
    pub fn borrow<'cs>(&'cs self, cs: CriticalSection<'cs>) -> &'cs RefCell<T> {
        let slot = self.slot.borrow(cs);
        match slot.get() {
            Some(cell) => cell,
            None => {
                // PSRAM when the board brought it up, else the heap
                // (`place_for_good`); never freed.
                let cell: &'static RefCell<T> =
                    crate::state::place_for_good(RefCell::new((self.init)()));
                slot.set(Some(cell));
                cell
            }
        }
    }

    /// Places the value now (at boot, right after PSRAM is up, where the
    /// one-off temporary sits on a shallow stack). A no-op without the
    /// `psram-buffers` feature or once placed.
    pub fn place(&self) {
        critical_section::with(|cs| {
            let _ = self.borrow(cs);
        });
    }
}

/// Declares a [`PsramCell`] static: in PSRAM with the `psram-buffers`
/// feature, an ordinary static otherwise. `$init` must be a `const`
/// expression.
macro_rules! psram_static {
    ($(#[$meta:meta])* $vis:vis static $name:ident: $ty:ty = $init:expr;) => {
        $(#[$meta])*
        #[cfg(not(feature = "psram-buffers"))]
        $vis static $name: $crate::psram_cell::PsramCell<$ty> =
            $crate::psram_cell::PsramCell::new($init);
        $(#[$meta])*
        #[cfg(feature = "psram-buffers")]
        $vis static $name: $crate::psram_cell::PsramCell<$ty> =
            $crate::psram_cell::PsramCell::new(|| $init);
    };
}
pub(crate) use psram_static;
