// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! A LoRaWAN 1.0 class A end device, without the radio: what to send, on
//! which link, and what an answer means.
//!
//! [`join_request`] and [`join_accept`] make a [`Session`]; its
//! [`Session::uplink`] frame goes out on [`Session::tx_link`] and the network
//! may answer on [`Session::rx1_link`], then on [`Session::rx2_link`].
#![no_std]

#[cfg(test)]
extern crate std;

mod command;
mod crypto;
mod join;
#[cfg(feature = "network")]
pub mod network;
mod region;
mod session;

pub use command::{COMMAND_MAX, COMMAND_PORT, LAST_PART};
pub use join::{join_accept, join_request, Credentials, JOIN_DELAY_SECS};
pub use region::{Link, Region};
pub use session::{Downlink, Frame, Session, SESSION_LEN, UPLINKS_PER_SAVE};

/// The syncword of public LoRaWAN networks.
pub const SYNC_WORD: u8 = 0x34;
/// Preamble symbols in every region here.
pub const PREAMBLE_SYMBOLS: u16 = 8;
