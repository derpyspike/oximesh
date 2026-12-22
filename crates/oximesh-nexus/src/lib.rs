// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus command engine.
//!
//! This crate owns the command surface: invocation prefixes, a flat command
//! registry, argument helpers, response formatting and one small module per
//! command domain. It deliberately knows nothing about the phone, the radio or
//! the filesystem. Firmware implements [`NexusContext`] and passes responses
//! to the transport that asked for them.
//!
//! The shape mirrors Nexus commands from the C++ oracle but avoids its single
//! giant dispatcher. Add a command by writing a small `run` function and
//! registering a [`CommandSpec`] in `commands::COMMANDS`; do not grow a central
//! `match`.

#![forbid(unsafe_code)]
#![no_std]

pub mod args;
pub mod command;
pub mod commands;
pub mod context;
pub mod error;
pub mod fixed;
pub mod hop_masks;
pub mod invocation;
pub mod jencore;
pub mod response;
pub mod rnode;
pub mod security;
pub mod sf_airtime;
pub mod sf_relay;
pub mod traffic;
pub mod zero_hop;

pub use command::{Category, CommandSpec, CommandTable, Origin, Scope};
pub use context::{
    BoardInfo, ChannelSummary, CpuInfo, CpuSetError, LoRaInfo, McuFacts, NexusContext, NodeCounts,
    NodeDetail, NodeSummary, PacketStats, PositionInfo, RxSummary, SystemInfo, TelemetryInfo,
    TimeInfo, TransportInfo, MAX_CHANNEL_VIEW, MAX_NODE_VIEW,
};
pub use error::CommandError;
pub use invocation::{Invocation, Root, Target};
pub use response::{Deferred, Message, Redirect, Response, Signature, MAX_MESSAGES};

/// C++ `loadVault`'s fix-ups for a vault just read (at boot and by `LOAD`):
/// hop masks back in range, a TIER table that does not fit the LoRa link
/// switched off. `lora_sf` and `lora_bw_code` are `config.lora`'s.
pub fn on_vault_loaded(
    vault: &mut oximesh_store::nexus_vault::NexusVault,
    lora_sf: u32,
    lora_bw_code: u32,
) {
    hop_masks::on_vault_loaded(vault);
    commands::radio::tier::on_vault_loaded(vault, lora_sf, lora_bw_code);
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_saved_gpio_watch_survives_loading() {
        use oximesh_store::nexus_vault::{fields, NexusVault};
        // Unlike C++ ("DEFAULT-OFF"), a saved watch resumes: the pins C++
        // boot-looped on (flash/PSRAM straps) are refused by the drivers.
        let mut vault = NexusVault::default();
        vault.set_u64(fields::GPIO_WATCH_MASK, 1 << 47);
        super::on_vault_loaded(&mut vault, 7, 250);
        assert_eq!(vault.u64(fields::GPIO_WATCH_MASK), 1 << 47);
    }
}
