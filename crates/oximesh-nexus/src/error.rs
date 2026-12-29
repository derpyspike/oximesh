// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Errors shared by the command engine.

use core::fmt;

/// A command could not be parsed, run or rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandError {
    /// No registered command matches the invocation.
    UnknownCommand,
    /// The command exists, its arguments do not fit: the answer is its usage
    /// ([`crate::command::CommandTable::dispatch`] writes it).
    Usage,
    /// A required argument is missing.
    MissingArgument,
    /// An argument has the wrong syntax or value.
    InvalidArgument,
    /// The command exists but this build or interface cannot run it.
    Unsupported,
    /// A fixed response or page buffer is full.
    Capacity,
    /// A formatter failed while writing a response.
    Write,
}

impl CommandError {
    /// Plain words for a reply (`{:?}` prints nothing on the nRF52).
    pub fn text(self) -> &'static str {
        match self {
            Self::UnknownCommand => "unknown command",
            Self::Usage => "a value is missing or not known",
            Self::MissingArgument => "missing argument",
            Self::InvalidArgument => "invalid argument",
            Self::Unsupported => "not supported here",
            Self::Capacity => "reply too long",
            Self::Write => "could not write the reply",
        }
    }
}

impl From<fmt::Error> for CommandError {
    fn from(_: fmt::Error) -> Self {
        Self::Write
    }
}
