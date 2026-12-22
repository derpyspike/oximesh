// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The INVALID filters (C++ `shouldInvalidatePacket`): packets whose
//! content is implausible. Each filter is a bit in the vault `invalid_mask`.

use super::{port, Decoded};

/// Bits of `invalid_mask`, in C++ order.
pub mod rule {
    /// Position at (or within 0.01° of) 0,0.
    pub const NULL_ISLAND: u8 = 0;
    /// Position outside mainland Spain and the Canary Islands.
    pub const SPAIN: u8 = 1;
    /// Position outside Germany.
    pub const GERMANY: u8 = 2;
    /// NodeInfo with hardware model UNSET.
    pub const HW_UNSET: u8 = 3;
    /// NodeInfo whose user id names another node than the sender.
    pub const ID_MISMATCH: u8 = 4;
}

/// What the INVALID filters need from a NodeInfo payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserFacts {
    /// The node number in `User.id` ("!0a1b2c67"), or 0 when it has none.
    pub id_number: u32,
    /// `User.hw_model` is UNSET.
    pub hw_model_unset: bool,
}

impl UserFacts {
    /// Reads the node number from a user id like C++: after a leading '!',
    /// the hex digits that follow (`strtoul`), saturating on overflow.
    pub fn id_number(id: &str) -> u32 {
        let Some(hex) = id.strip_prefix('!') else {
            return 0;
        };
        let hex = hex.trim_start();
        let hex = hex
            .strip_prefix("0x")
            .or_else(|| hex.strip_prefix("0X"))
            .unwrap_or(hex);
        let end = hex
            .find(|c: char| !c.is_ascii_hexdigit())
            .unwrap_or(hex.len());
        match u32::from_str_radix(&hex[..end], 16) {
            Ok(number) => number,
            Err(_) if end > 0 => u32::MAX,
            Err(_) => 0,
        }
    }
}

/// The first INVALID rule in `mask` that `data` from `from` breaks.
pub(super) fn check(mask: u32, from: u32, data: &Decoded) -> Option<u8> {
    let on = |rule: u8| mask & (1 << rule) != 0;
    if data.port == port::NODEINFO {
        let user = data.user?;
        if on(rule::ID_MISMATCH) && user.id_number != 0 && user.id_number != from {
            return Some(rule::ID_MISMATCH);
        }
        if on(rule::HW_UNSET) && user.hw_model_unset {
            return Some(rule::HW_UNSET);
        }
    }
    if data.port == port::POSITION {
        let (latitude_i, longitude_i) = data.position?;
        let lat = latitude_i as f32 / 1e7;
        let lon = longitude_i as f32 / 1e7;
        let near_zero = lat.abs() < 0.01 && lon.abs() < 0.01;
        if on(rule::NULL_ISLAND) && near_zero {
            return Some(rule::NULL_ISLAND);
        }
        let peninsula = (35.0..=44.0).contains(&lat) && (-10.0..=5.0).contains(&lon);
        let canary = (27.0..=30.0).contains(&lat) && (-19.0..=-13.0).contains(&lon);
        if on(rule::SPAIN) && !peninsula && !canary {
            return Some(rule::SPAIN);
        }
        let germany = (47.0..=55.5).contains(&lat) && (5.5..=15.5).contains(&lon);
        if on(rule::GERMANY) && !germany {
            return Some(rule::GERMANY);
        }
    }
    None
}
