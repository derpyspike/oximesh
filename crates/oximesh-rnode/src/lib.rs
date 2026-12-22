// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! OxiRNode: an RNode (Reticulum LoRa modem) built into OxiMesh.
//!
//! Follows Mark Qvist's RNode_Firmware 1.85 as RNS 1.6.0 `RNodeInterface`
//! talks to it; see `docs/rnode/`. Two independent halves:
//!
//! - [`ota`]: the over-the-air format (header byte, split packets);
//! - [`host`] with [`kiss`]: the KISS host link that RNS drives.
//!
//! They only meet in the caller, so a local Reticulum stack could later take
//! the host's place without touching the radio side.
#![forbid(unsafe_code)]
#![no_std]

pub mod host;
pub mod kiss;
pub mod ota;
