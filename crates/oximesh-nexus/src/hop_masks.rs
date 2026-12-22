// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus hop masks: `hop_start`/`hop_limit` overrides for packets this node
//! originates, as C++ `NexusModule::interceptOutgoing`.
//!
//! Three layers, later ones win: the global mask (`HOPMASK`), one per
//! channel slot (`CH-HOPMASK`) and one per port (`PORT-HOPMASK`: NodeInfo,
//! Telemetry, Position, Traceroute, Text). All live in the vault; commands
//! change the RAM copy and `SAVE` writes it.

use oximesh_store::nexus_vault::{fields, NexusVault};

/// One `NexusHopMask` (active, start, limit).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HopMask {
    /// The mask applies.
    pub active: bool,
    /// `hop_start` to send with.
    pub start: u8,
    /// `hop_limit` to send with.
    pub limit: u8,
}

/// Channel slots with a mask.
pub const CHANNEL_MASKS: usize = 8;
/// Ports with a mask, in vault order.
pub const PORT_NAMES: [&str; 5] = ["NI", "TL", "PO", "TR", "TX"];

/// Port numbers of [`PORT_NAMES`]: NODEINFO_APP, TELEMETRY_APP,
/// POSITION_APP, TRACEROUTE_APP, TEXT_MESSAGE_APP.
const PORTS: [u32; 5] = [4, 67, 3, 70, 1];

/// The vault slot of a port number.
pub fn port_slot(port: u32) -> Option<usize> {
    PORTS.iter().position(|&candidate| candidate == port)
}

/// The global mask.
pub fn global(vault: &NexusVault) -> HopMask {
    HopMask {
        active: vault.u8(fields::HOP_MASK_ACTIVE) != 0,
        start: vault.u8(fields::HOP_MASK_START),
        limit: vault.u8(fields::HOP_MASK_LIMIT),
    }
}

/// Sets the global mask.
pub fn set_global(vault: &mut NexusVault, mask: HopMask) {
    vault.set_u8(fields::HOP_MASK_ACTIVE, u8::from(mask.active));
    vault.set_u8(fields::HOP_MASK_START, mask.start);
    vault.set_u8(fields::HOP_MASK_LIMIT, mask.limit);
}

fn read(bytes: &[u8], index: usize) -> HopMask {
    let b = &bytes[index * 3..index * 3 + 3];
    HopMask {
        active: b[0] != 0,
        start: b[1],
        limit: b[2],
    }
}

fn write(
    vault: &mut NexusVault,
    field: oximesh_store::nexus_vault::Field,
    index: usize,
    mask: HopMask,
) {
    let mut bytes = [0u8; 24];
    let bytes = &mut bytes[..field.len];
    bytes.copy_from_slice(vault.bytes(field));
    bytes[index * 3..index * 3 + 3].copy_from_slice(&[
        u8::from(mask.active),
        mask.start,
        mask.limit,
    ]);
    vault.set_bytes(field, bytes);
}

/// The mask of channel slot `index` (0..8).
pub fn channel(vault: &NexusVault, index: usize) -> HopMask {
    read(vault.bytes(fields::PER_CH_HOPMASK), index)
}

/// Sets the mask of channel slot `index`.
pub fn set_channel(vault: &mut NexusVault, index: usize, mask: HopMask) {
    write(vault, fields::PER_CH_HOPMASK, index, mask);
}

/// The mask of port slot `index` (0..5, see [`PORT_NAMES`]).
pub fn port(vault: &NexusVault, index: usize) -> HopMask {
    read(vault.bytes(fields::PER_PORT_HOPMASK), index)
}

/// Sets the mask of port slot `index`.
pub fn set_port(vault: &mut NexusVault, index: usize, mask: HopMask) {
    write(vault, fields::PER_PORT_HOPMASK, index, mask);
}

/// `(hop_start, hop_limit)` for a packet we originate on channel slot
/// `channel` with port number `port` (`None` while still encrypted), or
/// `None` when no mask applies. As C++, the masks are not checked here; the
/// vault load keeps them in 0..=7.
pub fn outgoing(vault: &NexusVault, channel: u8, port: Option<u32>) -> Option<(u8, u8)> {
    let mut result = None;
    let apply = |mask: HopMask, result: &mut Option<(u8, u8)>| {
        if mask.active {
            *result = Some((mask.start, mask.limit));
        }
    };
    apply(global(vault), &mut result);
    if usize::from(channel) < CHANNEL_MASKS {
        apply(self::channel(vault, usize::from(channel)), &mut result);
    }
    if let Some(slot) = port.and_then(port_slot) {
        apply(self::port(vault, slot), &mut result);
    }
    result
}

/// C++ `loadVault`: starts above 7 become 0, limits above 7 or below the
/// start become 7.
pub fn on_vault_loaded(vault: &mut NexusVault) {
    let fix = |mask: HopMask| {
        let start = if mask.start <= 7 { mask.start } else { 0 };
        let limit = if mask.limit <= 7 && mask.limit >= mask.start {
            mask.limit
        } else {
            7
        };
        HopMask {
            active: mask.active,
            start,
            limit,
        }
    };
    // The global mask's active byte stays as stored; C++ only reads it as
    // a bool and writes 0/1 back.
    let g = global(vault);
    vault.set_u8(fields::HOP_MASK_START, fix(g).start);
    vault.set_u8(fields::HOP_MASK_LIMIT, fix(g).limit);
    for index in 0..CHANNEL_MASKS {
        let mask = channel(vault, index);
        set_channel(vault, index, fix(mask));
    }
    for index in 0..PORT_NAMES.len() {
        let mask = port(vault, index);
        set_port(vault, index, fix(mask));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_layers_win() {
        let mut vault = NexusVault::default();
        set_global(&mut vault, HopMask::default());
        assert_eq!(outgoing(&vault, 0, Some(1)), None);
        set_global(
            &mut vault,
            HopMask {
                active: true,
                start: 5,
                limit: 2,
            },
        );
        assert_eq!(outgoing(&vault, 0, Some(1)), Some((5, 2)));
        set_channel(
            &mut vault,
            1,
            HopMask {
                active: true,
                start: 3,
                limit: 3,
            },
        );
        assert_eq!(outgoing(&vault, 1, Some(4)), Some((3, 3)));
        assert_eq!(outgoing(&vault, 0, Some(4)), Some((5, 2)));
        set_port(
            &mut vault,
            0,
            HopMask {
                active: true,
                start: 7,
                limit: 0,
            },
        );
        assert_eq!(outgoing(&vault, 1, Some(4)), Some((7, 0)));
        assert_eq!(outgoing(&vault, 1, None), Some((3, 3)));
        // Inactive masks keep their values but do nothing.
        set_channel(
            &mut vault,
            1,
            HopMask {
                active: false,
                start: 3,
                limit: 3,
            },
        );
        assert_eq!(outgoing(&vault, 1, Some(1)), Some((5, 2)));
        assert_eq!(channel(&vault, 1).start, 3);
    }

    #[test]
    fn load_fixes_out_of_range_values() {
        let mut vault = NexusVault::default();
        vault.set_u8(fields::HOP_MASK_ACTIVE, 1);
        vault.set_u8(fields::HOP_MASK_START, 9);
        vault.set_u8(fields::HOP_MASK_LIMIT, 3);
        let mut per_channel = [0u8; 24];
        per_channel[..3].copy_from_slice(&[1, 4, 2]); // limit below start
        vault.set_bytes(fields::PER_CH_HOPMASK, &per_channel);
        let mut per_port = [0u8; 15];
        per_port[12..].copy_from_slice(&[1, 2, 8]); // limit above 7
        vault.set_bytes(fields::PER_PORT_HOPMASK, &per_port);
        on_vault_loaded(&mut vault);
        assert_eq!(
            global(&vault),
            HopMask {
                active: true,
                start: 0,
                // C++ compares the limit with the raw start (9).
                limit: 7
            }
        );
        assert_eq!(channel(&vault, 0).limit, 7);
        assert_eq!(port(&vault, 4).limit, 7);
        assert_eq!(port(&vault, 4).start, 2);
    }

    #[test]
    fn ports_in_vault_order() {
        assert_eq!(port_slot(4), Some(0));
        assert_eq!(port_slot(67), Some(1));
        assert_eq!(port_slot(3), Some(2));
        assert_eq!(port_slot(70), Some(3));
        assert_eq!(port_slot(1), Some(4));
        assert_eq!(port_slot(5), None);
    }
}
