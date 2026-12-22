// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! An `Option` for statics, empty when all its bytes are zero.
//!
//! `Option<T>` marks `None` with a non-zero byte whenever `T` has a spare
//! bit pattern (a `bool`, an enum). One non-zero byte puts a whole static
//! into `.data`: its full size in flash, to be copied to RAM at boot. An
//! empty `Slot` is zeroed, so the static lives in `.bss` and costs no flash.

/// One optional value.
pub struct Slot<T>(heapless::Vec<T, 1>);

impl<T> Slot<T> {
    /// An empty slot.
    pub const fn new() -> Self {
        Self(heapless::Vec::new())
    }

    /// True when it holds a value.
    pub fn is_some(&self) -> bool {
        !self.0.is_empty()
    }

    /// The value.
    pub fn as_ref(&self) -> Option<&T> {
        self.0.first()
    }

    /// The value, to change it.
    pub fn as_mut(&mut self) -> Option<&mut T> {
        self.0.first_mut()
    }

    /// Takes the value out.
    pub fn take(&mut self) -> Option<T> {
        self.0.pop()
    }

    /// Puts `value` in, dropping the one before.
    pub fn set(&mut self, value: T) {
        self.0.clear();
        let _ = self.0.push(value);
    }

    /// The value, made by `make` when the slot is empty.
    pub fn get_or_insert_with(&mut self, make: impl FnOnce() -> T) -> &mut T {
        if self.0.is_empty() {
            let _ = self.0.push(make());
        }
        &mut self.0[0]
    }
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::Slot;

    #[test]
    fn a_slot_behaves_like_an_option() {
        let mut slot: Slot<u32> = Slot::new();
        assert!(!slot.is_some());
        assert_eq!(slot.as_ref(), None);
        assert_eq!(slot.take(), None);
        slot.set(1);
        slot.set(2);
        assert_eq!(slot.as_ref(), Some(&2));
        *slot.as_mut().unwrap() += 1;
        assert_eq!(*slot.get_or_insert_with(|| 9), 3);
        assert_eq!(slot.take(), Some(3));
        assert_eq!(*slot.get_or_insert_with(|| 9), 9);
    }
}
