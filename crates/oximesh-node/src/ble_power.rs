// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Bluetooth TX power for `/nexus BLE` (Nexus 2.8.301), through hooks the
//! firmware installs when it runs a BLE stack. Not saved: the stack's boot
//! power returns on restart, as on C++.

/// The platform's BLE TX power control.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// The power in effect, dBm.
    pub get: fn() -> i8,
    /// Applies `dbm` until reboot and returns the power now in effect, or
    /// `None` when the stack does not take that value. `None` here: the
    /// stack cannot change it while running.
    pub set: Option<fn(i32) -> Option<i8>>,
    /// The values `set` takes, for the usage text.
    pub help: &'static str,
}

static HOOKS: critical_section::Mutex<core::cell::Cell<Option<&'static Hooks>>> =
    critical_section::Mutex::new(core::cell::Cell::new(None));

/// Installs the hooks (builds with Bluetooth).
pub fn install(hooks: &'static Hooks) {
    critical_section::with(|cs| HOOKS.borrow(cs).set(Some(hooks)));
}

/// The installed hooks; `None` on a build without Bluetooth.
pub fn hooks() -> Option<&'static Hooks> {
    critical_section::with(|cs| HOOKS.borrow(cs).get())
}
