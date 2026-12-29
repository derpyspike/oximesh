// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus commands over LoRaWAN, our own addition.
//!
//! Down: a number the network chose, then the command as text. Up, once or
//! more: the same number, the number of the part (from 0) with [`LAST_PART`]
//! when nothing more waits, then the text.

/// The port of commands and of their answers.
pub const COMMAND_PORT: u8 = 11;
/// The longest command in bytes, so that it fits every data rate.
pub const COMMAND_MAX: usize = 48;
/// In the part number of an answer: nothing more waits. A late answer, like
/// that of `SAVE`, can still follow with the next number.
pub const LAST_PART: u8 = 0x80;
