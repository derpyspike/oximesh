// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Meshtastic packet, routing and NodeDB types.
//!
//! Phase 1 fills in the actual codec, router and node table. The newtypes in
//! [`packet`] exist now so hop limits, node numbers and channel hashes cannot
//! be mixed up at call sites. They also give the tests a place to pin the
//! protocol ranges before the router depends on them.

#![no_std]

pub mod channel;
pub mod channel_table;
pub mod frame;
pub mod node_db;
pub mod packet;
pub mod payload;
pub mod region;
pub mod relay;
pub mod route_health;

pub use channel::{channel_hash, expand_psk, xor_hash, DEFAULT_PSK};
pub use channel_table::{
    normalize as normalize_channels, ChannelEntry, ChannelTable, ChannelTableError, MAX_CHANNELS,
};
pub use frame::{decode_frame, encode_frame, replace_header, FrameError};
pub use node_db::{
    satellite_slots_in, slots_in, NodeRecord, NodeSlot, NodeTable, Protection, Satellite,
    SatelliteSlot, EMPTY_SLOT, MAX_NODES, MAX_PROTECTED,
};
pub use packet::{
    ChannelHash, HopLimit, HopStart, NodeNum, PacketError, PacketHeader, PacketId, HEADER_LEN,
};
pub use payload::{
    ack_data, decode_admin, decode_routing, decode_user, encode_admin, encode_routing, encode_text,
    encode_user, nak_data, PayloadError,
};
pub use region::{RadioPlan, RegionInfo};
pub use route_health::{RouteHealth, MAX_ROUTE_FAILURES, ROUTE_STALE_MS};
