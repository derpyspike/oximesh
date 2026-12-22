// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The Nexus packet firewall.
//!
//! A firewall is a set of **drop masks**: 64-bit words where each bit is one
//! rule, switched on with `DROP <tag>` and stored in the Nexus vault. This
//! crate holds the parts every protocol shares (named tags and mask
//! helpers) and one module per protocol with its tag tables and the rules
//! that decide whether a packet is dropped:
//!
//! - [`meshtastic`]: the C++ Nexus firewall, bit for bit, so masks saved by
//!   C++ mean the same here.
//! - A MeshCore module can join later with its own tags and packet summary.
//!
//! The rules are pure functions over a packet summary the caller fills in,
//! so they can be tested without a radio.

#![forbid(unsafe_code)]
#![no_std]

pub mod meshtastic;
pub mod rate_limit;

/// One named rule: a bit in a drop mask and the names `DROP` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tag {
    /// Bit number in the mask.
    pub bit: u8,
    /// The long name, e.g. `NODEINFO`.
    pub name: &'static str,
    /// Short names, e.g. `NI`.
    pub aliases: &'static [&'static str],
}

impl Tag {
    /// True when `word` is this tag's name or an alias, in any case.
    pub fn matches(&self, word: &str) -> bool {
        self.name.eq_ignore_ascii_case(word)
            || self
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(word))
    }

    /// The mask with only this tag's bit set.
    pub const fn mask(&self) -> u64 {
        1 << self.bit
    }

    /// True when this tag's bit is set in `mask`.
    pub const fn is_set(&self, mask: u64) -> bool {
        mask & self.mask() != 0
    }
}

/// The tag in `table` called `word`, if any.
pub fn find(table: &'static [Tag], word: &str) -> Option<&'static Tag> {
    table.iter().find(|tag| tag.matches(word))
}

/// `mask` with `tag` switched on or off.
pub const fn with(mask: u64, tag: &Tag, on: bool) -> u64 {
    if on {
        mask | tag.mask()
    } else {
        mask & !tag.mask()
    }
}
