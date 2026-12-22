// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus Zero-Hop: relays whose packets an infrastructure node passes on
//! without spending a hop (C++ `Router::shouldDecrementHopLimit` and
//! `NexusModule` `isZeroHopNode`).
//!
//! Three 256-bit masks keyed by relay byte: the manual one in the vault
//! (`ZH ADD`/`DEL`/`SYNC`/`IMPORT`), and two RAM-only auto masks filled from
//! routers and client bases heard directly over LoRa.

use oximesh_store::nexus_vault::{fields, NexusVault};

/// `zero_hop_config` bits.
pub mod config {
    /// Zero-Hop on.
    pub const ENABLED: u8 = 0x01;
    /// Keep the hop limit for telemetry too.
    pub const TELEMETRY: u8 = 0x02;
    /// Keep the hop limit for positions too.
    pub const POSITION: u8 = 0x04;
    /// Consult the auto router mask.
    pub const AUTO_ROUTER: u8 = 0x08;
    /// Consult the auto client-base mask.
    pub const AUTO_CLIENT: u8 = 0x10;
}

/// One bit per relay byte.
pub type Mask = [u8; 32];

/// The RAM-only auto masks (C++ `zero_hop_auto_router_mask` /
/// `zero_hop_auto_client_mask`). Set-only; `ZH CLEAR ROUTER|CLIENT` empties
/// them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutoMasks {
    /// ROUTER and ROUTER_LATE neighbours.
    pub router: Mask,
    /// CLIENT_BASE neighbours.
    pub client: Mask,
}

/// True when `id` is in `mask`.
pub fn has(mask: &Mask, id: u8) -> bool {
    mask[usize::from(id / 8)] & (1 << (id % 8)) != 0
}

/// Sets or clears `id` in `mask`.
pub fn set(mask: &mut Mask, id: u8, on: bool) {
    let bit = 1 << (id % 8);
    if on {
        mask[usize::from(id / 8)] |= bit;
    } else {
        mask[usize::from(id / 8)] &= !bit;
    }
}

/// Members of a mask.
pub fn count(mask: &Mask) -> u32 {
    mask.iter().map(|byte| byte.count_ones()).sum()
}

/// The manual mask from the vault.
pub fn manual(vault: &NexusVault) -> Mask {
    vault
        .bytes(fields::ZERO_HOP_MASK)
        .try_into()
        .expect("32 bytes")
}

/// `isZeroHopNode`: the manual mask, then each enabled auto mask.
pub fn is_zero_hop_node(config: u8, manual: &Mask, auto: &AutoMasks, id: u8) -> bool {
    has(manual, id)
        || (config & config::AUTO_ROUTER != 0 && has(&auto.router, id))
        || (config & config::AUTO_CLIENT != 0 && has(&auto.client, id))
}

/// Zero-Hop's part of `shouldDecrementHopLimit` for an infrastructure
/// node: true keeps the hop limit for a packet last relayed by `relay`.
/// `port` is `None` while the payload is still encrypted.
pub fn keeps_hop_limit(
    config: u8,
    manual: &Mask,
    auto: &AutoMasks,
    relay: u8,
    port: Option<u32>,
) -> bool {
    const POSITION_APP: u32 = 3;
    const TELEMETRY_APP: u32 = 67;
    if config & config::ENABLED == 0 || !is_zero_hop_node(config, manual, auto, relay) {
        return false;
    }
    // Positions and telemetry keep it only with their own switch.
    let dropped_position = port == Some(POSITION_APP) && config & config::POSITION == 0;
    let dropped_telemetry = port == Some(TELEMETRY_APP) && config & config::TELEMETRY == 0;
    !dropped_position && !dropped_telemetry
}

/// `populateAutoZeroHopMasks` for a sender heard directly over LoRa.
pub fn learn(auto: &mut AutoMasks, from: u32, router: bool, client_base: bool) {
    let id = from as u8;
    if router {
        set(&mut auto.router, id, true);
    } else if client_base {
        set(&mut auto.client, id, true);
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// C++ `nexus_base64_encode` (standard alphabet, padded).
pub fn base64_encode<const N: usize>(input: &[u8], out: &mut heapless::String<N>) {
    for chunk in input.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        let symbol = |shift: u32| char::from(ALPHABET[((value >> shift) & 0x3F) as usize]);
        let _ = out.push(symbol(18));
        let _ = out.push(symbol(12));
        let _ = out.push(if chunk.len() > 1 { symbol(6) } else { '=' });
        let _ = out.push(if chunk.len() > 2 { symbol(0) } else { '=' });
    }
}

/// Bytes `input` decodes to (alphabet characters × 6 / 8).
pub fn base64_len(input: &str) -> usize {
    input.bytes().filter(|byte| ALPHABET.contains(byte)).count() * 6 / 8
}

/// C++ `nexus_base64_decode`: characters outside the alphabet (padding,
/// spaces) are skipped. `None` when the result does not fit `out`.
pub fn base64_decode(input: &str, out: &mut [u8]) -> Option<usize> {
    let mut value: u32 = 0;
    let mut bits: i32 = -8;
    let mut written = 0;
    for byte in input.bytes() {
        let Some(symbol) = ALPHABET.iter().position(|&c| c == byte) else {
            continue;
        };
        value = (value << 6) + symbol as u32;
        bits += 6;
        if bits >= 0 {
            *out.get_mut(written)? = (value >> bits) as u8;
            written += 1;
            bits -= 8;
        }
    }
    Some(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_set_and_port_overrides() {
        let mut manual = [0u8; 32];
        set(&mut manual, 0xA4, true);
        let mut auto = AutoMasks::default();
        learn(&mut auto, 0x1234_56C1, true, false);
        learn(&mut auto, 0x1234_56C2, false, true);
        learn(&mut auto, 0x1234_56C3, false, false);
        assert!(has(&auto.router, 0xC1) && has(&auto.client, 0xC2));
        assert_eq!(count(&auto.router) + count(&auto.client), 2);

        let on = config::ENABLED;
        assert!(keeps_hop_limit(on, &manual, &auto, 0xA4, Some(1)));
        // Auto masks count only when switched on.
        assert!(!keeps_hop_limit(on, &manual, &auto, 0xC1, Some(1)));
        assert!(keeps_hop_limit(
            on | config::AUTO_ROUTER,
            &manual,
            &auto,
            0xC1,
            Some(1)
        ));
        assert!(keeps_hop_limit(
            on | config::AUTO_CLIENT,
            &manual,
            &auto,
            0xC2,
            None
        ));
        // Positions and telemetry only with their bits.
        assert!(!keeps_hop_limit(on, &manual, &auto, 0xA4, Some(3)));
        assert!(keeps_hop_limit(
            on | config::POSITION,
            &manual,
            &auto,
            0xA4,
            Some(3)
        ));
        assert!(!keeps_hop_limit(on, &manual, &auto, 0xA4, Some(67)));
        // Off: nothing.
        assert!(!keeps_hop_limit(0, &manual, &auto, 0xA4, Some(1)));
    }

    #[test]
    fn base64_round_trips_like_cpp() {
        let mut mask = [0u8; 32];
        mask[0] = 0x01;
        mask[31] = 0x80;
        let mut text = heapless::String::<48>::new();
        base64_encode(&mask, &mut text);
        assert_eq!(text.len(), 44);
        assert_eq!(
            text.as_str(),
            "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIA="
        );
        let mut back = [0u8; 32];
        assert_eq!(base64_decode(&text, &mut back), Some(32));
        assert_eq!(back, mask);
        // Spaces and missing padding are fine; too much is not.
        assert_eq!(
            base64_decode(text.trim_end_matches('='), &mut back),
            Some(32)
        );
        let mut three = [0u8; 3];
        assert_eq!(base64_decode(" AQ A A ", &mut three), Some(3));
        assert_eq!(three, [1, 0, 0]);
        let mut small = [0u8; 2];
        assert_eq!(base64_decode("AQAAAA==", &mut small), None);
    }
}
