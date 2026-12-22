// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The protocol a radio frame belongs to, shared by the persona, hybrid and
//! radio layers.

#![forbid(unsafe_code)]
#![no_std]

/// Protocols a frame can belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// Meshtastic packets.
    Meshtastic,
    /// MeshCore / JenCore frames.
    MeshCore,
    /// Reticulum RNode frames.
    RNode,
    /// JenWAN LoRaWAN frames.
    JenWan,
    /// A protocol not classified yet.
    Unknown,
}
