// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! OxiAPRS: APRS over LoRa, wire-compatible with CA2RXU's firmware.
//!
//! LoRa-APRS is plain APRS text in TNC2 "monitor" format
//! (`SOURCE>DEST,PATH:information`) sent as one LoRa packet behind the three
//! bytes `0x3C 0xFF 0x01`. It is not AX.25 on the air; AX.25 only appears on
//! the KISS link to a phone app such as APRSdroid.
//!
//! The behaviour reference is Ricardo Guzman's (CA2RXU) `LoRa_APRS_Tracker`,
//! `LoRa_APRS_iGate` and `APRSPacketLib` as read on 2026-12-07 (`main`
//! branches, `APRSPacketLib` 1.0.10), together with the APRS Protocol
//! Reference 1.0.1 ("APRS101"). Each module names the source file it follows.
//!
//! - [`frame`]: the LoRa prefix and the TNC2 header. [`Frame`] and
//!   [`is_aprs`] are the strict check for a LoRa tier shared with
//!   Meshtastic, MeshCore and RNode; [`RawFrame`] takes whatever CA2RXU's
//!   receiver takes. Text may be UTF-8.
//! - [`info`], [`position`], [`message`]: the information field.
//! - [`digi`]: CA2RXU's digipeater modes and its 25 s duplicate window.
//! - [`kiss`] and [`ax25`]: the host link for KISS apps.
//!
//! Nothing here allocates, uses floating point or panics on any input.
//!
//! # A manual-position beacon
//!
//! ```
//! use oximesh_aprs::position::PositionReport;
//! use oximesh_aprs::{Address, Frame, Path, PathEntry};
//!
//! let report = PositionReport {
//!     latitude_e7: 404_168_000,
//!     longitude_e7: -37_038_000,
//!     symbol_table: b'/',
//!     symbol_code: b'#',
//!     messaging: false,
//!     altitude_ft: None,
//!     comment: b"OxiMesh",
//! };
//! let mut info = [0u8; 64];
//! let info_len = report.write_uncompressed(&mut info)?;
//!
//! let mut path = Path::new();
//! let wide1_1 = PathEntry::new(Address::parse(b"WIDE1-1")?);
//! path.push(wide1_1).map_err(|_| oximesh_aprs::Error::Path)?;
//! let frame = Frame {
//!     source: Address::parse(b"ED4OXI-10")?,
//!     destination: Address::parse(oximesh_aprs::TOCALL)?,
//!     path,
//!     info: &info[..info_len],
//! };
//! let mut lora = [0u8; 255];
//! let len = frame.write_lora(&mut lora)?;
//! assert_eq!(
//!     &lora[..len],
//!     b"\x3c\xff\x01ED4OXI-10>APZOXI,WIDE1-1:!4025.01N/00342.23W#OxiMesh"
//! );
//! assert!(oximesh_aprs::is_aprs(&lora[..len]));
//! # Ok::<(), oximesh_aprs::Error>(())
//! ```
//!
//! # Not supported
//!
//! Mic-E, telemetry, weather and query decoding (they come out as
//! [`info::Info::Unsupported`]), SmartBeacon, GPS, the APRS-IS side of an
//! iGate, and CA2RXU's cross-frequency digipeater.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![no_std]

pub mod ax25;
pub mod digi;
pub mod frame;
pub mod info;
pub mod kiss;
pub mod message;
pub mod position;

mod text;

pub use frame::{is_aprs, Address, Frame, Path, PathEntry, RawFrame, TOCALL};

/// Why a frame or a field was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The LoRa payload does not start with `0x3C 0xFF 0x01`.
    Prefix,
    /// No `>` followed by `:` in the TNC2 header.
    Header,
    /// A callsign is not 1 to 6 characters of `A-Z` and `0-9`.
    Callsign,
    /// An SSID is not a number from 0 to 15.
    Ssid,
    /// A path element is malformed, or there are more than eight.
    Path,
    /// The information field is empty or holds a control byte.
    Info,
    /// The frame is longer than its transport allows.
    TooLong,
    /// The caller's buffer is too small.
    NoSpace,
    /// A position is out of range or its symbol is not valid.
    Position,
    /// A message field (addressee, text or number) is not valid.
    Message,
    /// An AX.25 frame is not a well-formed APRS UI frame.
    Ax25,
}
