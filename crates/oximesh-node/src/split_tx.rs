// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `SPLIT` and `APC` on the transmit side (C++ `NexusTxHook` with
//! `NexusModule`'s relay and client hooks): which link and power each
//! queued frame goes out with.
//!
//! - ROOF: a relay heard from an indoor node (zero-hop relay byte, or a
//!   favourite as sender or destination) goes to the mesh as usual, with an
//!   optional echo on the second preset; every other relay goes to the
//!   indoor nodes on the second preset.
//! - CLIENT: everything we send goes out on the second preset.
//! - APC: a unicast to a direct peer heard above 4 dB SNR goes out with
//!   less power (1 dB per dB above 4, not below the floor).
//!
//! Unlike C++, an echo is the same frame (same id) queued twice: C++ gives
//! the copy a new id, which no longer matches the encryption nonce.

use core::cell::{Cell, RefCell};

use critical_section::Mutex;
use oximesh_mesh::PacketHeader;
use oximesh_nexus::commands::radio::split::{
    SplitConfig, SplitMode, FLAG_APC, FLAG_ECHO, FLAG_ZERO_HOP,
};
use oximesh_radio::{LinkConfig, Modulation};
use oximesh_store::nexus_vault::fields;

use crate::state;

/// A queued frame's link and power, when not the configured ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TxOverride {
    /// Link for this frame.
    pub link: LinkConfig,
    /// dBm.
    pub power_dbm: i8,
}

/// The packet being received, while its relay is queued: who we heard it
/// from (C++ `rxp` in the relay hook).
#[derive(Clone, Copy)]
struct Heard {
    from: u32,
    id: u32,
    to: u32,
    relay_node: u8,
}

static HEARD: Mutex<Cell<Option<Heard>>> = Mutex::new(Cell::new(None));

/// The receive path sets this for each frame before it may queue a relay.
pub fn set_heard(header: &PacketHeader) {
    let heard = Heard {
        from: header.from.as_u32(),
        id: header.id.as_u32(),
        to: header.to.as_u32(),
        relay_node: header.relay_node,
    };
    critical_section::with(|cs| HEARD.borrow(cs).set(Some(heard)));
}

fn split_config() -> SplitConfig {
    state::with_nexus_vault(|vault| SplitConfig::decode(vault.bytes(fields::SPLIT_CONFIG)))
}

/// The second preset as a link: the configured one with the SPLIT SF,
/// and the SPLIT bandwidth, CR and frequency when those differ (C++ fast
/// and full paths).
fn alt_link(config: &SplitConfig, home: &LinkConfig) -> LinkConfig {
    let mut link = *home;
    if let Modulation::Lora(params) = &mut link.modulation {
        params.spreading_factor = config.alt_sf;
        let home_bw =
            oximesh_nexus::commands::radio::split::bw_code(params.bandwidth_hz as f32 / 1000.0);
        let home_mhz = home.frequency_hz as f32 / 1_000_000.0;
        let same = config.alt_freq == home_mhz
            && config.alt_bw == home_bw
            && Some(config.alt_cr) == home.coding_number();
        if !same {
            params.bandwidth_hz = match config.alt_bw {
                31 => 31_250,
                62 => 62_500,
                other => u32::from(other) * 1000,
            };
            // f32 MHz, as C++ keeps it: 866.3 is 866.2999878 (12 Hz low, the
            // frequency C++ tunes too).
            link.frequency_hz = (f64::from(config.alt_freq) * 1_000_000.0 + 0.5) as u32;
            return link.with_coding_number(config.alt_cr);
        }
    }
    link
}

/// The second preset's power, held to the region's limit and to that of a
/// wide channel (the Maxi presets).
fn alt_power(config: &SplitConfig) -> i8 {
    let power = state::limit_tx_power(config.alt_tx_power);
    let khz = oximesh_mesh::region::bw_code_to_khz(config.alt_bw);
    let wide = oximesh_mesh::region::wide_channel_limit_dbm(
        state::lora_config().region,
        config.alt_freq,
        khz,
    );
    match wide {
        Some(limit) if !state::owner_is_licensed() => power.min(limit),
        _ => power,
    }
}

fn indoor(config: &SplitConfig, heard: &Heard) -> bool {
    if config.flags & FLAG_ZERO_HOP == 0 {
        return false;
    }
    let (zh_config, manual) = state::with_nexus_vault(|vault| {
        (
            vault.u8(fields::ZERO_HOP_CONFIG),
            oximesh_nexus::zero_hop::manual(vault),
        )
    });
    let auto = state::with_zero_hop_auto(|masks| *masks);
    oximesh_nexus::zero_hop::is_zero_hop_node(zh_config, &manual, &auto, heard.relay_node)
        || state::is_favorite(heard.from)
        || state::is_favorite(heard.to)
}

/// One of our packets sent at a chosen SF on purpose (`TRACESF`; C++
/// `NexusTxHook::setOverride(..., pinned)`). TIER and SPLIT leave it alone.
pub use oximesh_nexus::context::TxPin as Pin;

#[derive(Clone, Copy)]
struct PinSlot {
    id: u32,
    pin: Pin,
    set_ms: u32,
}

/// A pin outlives the first transmission by at most this long, for the
/// packet's retransmissions (C++ `PINNED_TTL_MS`).
const PIN_TTL_MS: u32 = 120_000;
/// Pins kept at once; a new one replaces the oldest.
const PIN_SLOTS: usize = 4;

static PINS: Mutex<RefCell<[Option<PinSlot>; PIN_SLOTS]>> =
    Mutex::new(RefCell::new([None; PIN_SLOTS]));

/// Pins our packet `id` (not yet queued) to `pin`.
pub fn pin(id: u32, pin: Pin) {
    let now = state::now_ms();
    critical_section::with(|cs| {
        let mut pins = PINS.borrow(cs).borrow_mut();
        let slot = pins
            .iter()
            .position(|slot| slot.is_none_or(|slot| slot.id == id))
            .unwrap_or_else(|| {
                // The oldest goes.
                (0..PIN_SLOTS)
                    .max_by_key(|&i| pins[i].map_or(0, |slot| now.wrapping_sub(slot.set_ms)))
                    .unwrap_or(0)
            });
        pins[slot] = Some(PinSlot {
            id,
            pin,
            set_ms: now,
        });
    });
}

/// Our packet `id` is pinned (C++ `NexusTxHook::isPinned`).
pub fn is_pinned(id: u32) -> bool {
    pinned(id).is_some()
}

/// The pin of our packet `id`, while it lasts.
fn pinned(id: u32) -> Option<Pin> {
    let now = state::now_ms();
    critical_section::with(|cs| {
        let mut pins = PINS.borrow(cs).borrow_mut();
        let mut found = None;
        for slot in pins.iter_mut() {
            match *slot {
                Some(pinned) if now.wrapping_sub(pinned.set_ms) >= PIN_TTL_MS => *slot = None,
                Some(pinned) if pinned.id == id => found = Some(pinned.pin),
                _ => {}
            }
        }
        found
    })
}

fn pinned_override(pin: Pin, home: &LinkConfig) -> TxOverride {
    TxOverride {
        link: crate::tier_radio::pinned_link(home, pin.sf, pin.sync_byte.unwrap_or(0)),
        power_dbm: pin
            .power_dbm
            .map(state::limit_tx_power)
            .unwrap_or_else(state::tx_power_dbm),
    }
}

/// On the tier at `sf`; `None` when there is none (or `sf` is 0).
#[inline(never)] // nRF flash
fn on_tier(sf: u8, home: &LinkConfig) -> Option<TxOverride> {
    if sf == 0 {
        return None;
    }
    crate::tier_radio::pin_at(sf).map(|pin| pinned_override(pin, home))
}

/// How a newly queued frame goes out: its own override, and an echo copy
/// to queue too. `tier_sfs`: where a relay goes with `TIER SPLIT`
/// ([`crate::tier_radio::split_targets`]).
pub fn plan(
    header: &PacketHeader,
    home: &LinkConfig,
    tier_sfs: u8,
) -> (Option<TxOverride>, Option<TxOverride>) {
    // FLRC: everything goes out on the one FLRC link.
    if crate::alt_modem::is_alt(home) {
        return (None, None);
    }
    if header.from.as_u32() == state::our_num() {
        if let Some(pin) = pinned(header.id.as_u32()) {
            return (Some(pinned_override(pin, home)), None);
        }
    }
    let mut tier_on = false;
    state::with_nexus_vault(|vault| tier_on = vault.u8(fields::MULTI_SF) != 0);
    if tier_on {
        // TIER (C++ `onClientSendPacket` / `onRebroadcastPacket`): our
        // frames and relays go out on the channel's Meshtastic tier, or a
        // relay where `TIER SPLIT` takes it; SPLIT and APC stay off.
        let sfs = if tier_sfs != 0 {
            tier_sfs
        } else {
            crate::tier_radio::meshtastic_tx_sf(crate::routing::channel_slot(header.channel))
        };
        return (on_tier(sfs & 0x0F, home), on_tier(sfs >> 4, home));
    }
    let config = split_config();
    let alt = || TxOverride {
        link: alt_link(&config, home),
        power_dbm: alt_power(&config),
    };
    let ours = header.from.as_u32() == state::our_num();
    let (main, echo) = match config.mode() {
        SplitMode::Client if ours => (Some(alt()), None),
        SplitMode::Roof if !ours => {
            let heard = critical_section::with(|cs| HEARD.borrow(cs).get()).filter(|heard| {
                heard.from == header.from.as_u32() && heard.id == header.id.as_u32()
            });
            match heard {
                Some(heard) if indoor(&config, &heard) => {
                    (None, (config.flags & FLAG_ECHO != 0).then(alt))
                }
                _ => (Some(alt()), None),
            }
        }
        _ => (None, None),
    };
    let main = main.or_else(|| apc(&config, header, home));
    (main, echo)
}

/// C++ APC: SNR above 4 dB from a direct peer lowers the power of a unicast
/// to it by the excess, down to the floor.
fn apc(config: &SplitConfig, header: &PacketHeader, home: &LinkConfig) -> Option<TxOverride> {
    if config.flags & FLAG_APC == 0 || header.to.is_broadcast() || header.to.as_u32() == 0 {
        return None;
    }
    let to = header.to.as_u32();
    let (snr_q4, hops_away) = critical_section::with(|cs| {
        state::NODES
            .borrow(cs)
            .borrow()
            .iter()
            .find(|record| record.num.as_u32() == to)
            .map(|record| (record.snr_q4, record.hops_away))
    })?;
    let snr = f32::from(snr_q4) / 4.0;
    if snr <= 4.0 || hops_away != Some(0) {
        return None;
    }
    let default = state::tx_power_dbm();
    let target = (default - (snr - 4.0) as i8).max(config.apc_min_power);
    (target < default).then_some(TxOverride {
        link: *home,
        power_dbm: target,
    })
}

#[cfg(test)]
mod tests {
    use oximesh_mesh::{ChannelHash, HopLimit, HopStart, NodeNum, PacketHeader, PacketId};
    use oximesh_nexus::commands::radio::split::{SplitConfig, FLAG_ECHO, FLAG_ZERO_HOP};
    use oximesh_radio::{LinkConfig, LoRaParams};
    use oximesh_store::nexus_vault::fields;

    use super::{plan, set_heard};
    use crate::state;

    fn header(from: u32, id: u32) -> PacketHeader {
        PacketHeader {
            to: NodeNum::BROADCAST,
            from: NodeNum::from_u32(from),
            id: PacketId::from_u32(id),
            hop_limit: HopLimit::new(3).unwrap(),
            hop_start: HopStart::new(3).unwrap(),
            channel: ChannelHash::from_u8(8),
            next_hop: 0,
            relay_node: 0x42,
            want_ack: false,
            via_mqtt: false,
        }
    }

    #[test]
    fn a_pinned_packet_goes_out_on_its_sf_with_every_retry() {
        let home = LinkConfig::lora(
            869_525_000,
            LoRaParams {
                spreading_factor: 11,
                bandwidth_hz: 250_000,
                coding_rate: 5,
            },
            0x24B4,
            16,
        );
        let id = 0x7E57_0001;
        super::pin(
            id,
            super::Pin {
                sf: 8,
                sync_byte: Some(0x12),
                power_dbm: Some(5),
            },
        );
        for _ in 0..2 {
            let (main, echo) = plan(&header(state::our_num(), id), &home, 0);
            let main = main.expect("pinned");
            assert_eq!(main.link.spreading_factor(), Some(8));
            assert_eq!(main.link.lora_sync_word(), Some(0x1424));
            assert_eq!(main.link.frequency_hz, home.frequency_hz);
            assert_eq!(main.power_dbm, 5);
            assert!(echo.is_none());
        }
        // Only our own packet with that id.
        assert_ne!(
            plan(&header(0x1234, id), &home, 0)
                .0
                .map(|o| o.link.spreading_factor()),
            Some(Some(8))
        );
    }

    fn set_split(config: SplitConfig) {
        state::with_nexus_vault(|vault| vault.set_bytes(fields::SPLIT_CONFIG, &config.encode()));
    }

    /// `SPLIT CLIENT MAXIFAST` from SFNarrow: 1000 kHz with the convolutional
    /// rate, and 25 mW although EU_868 allows more.
    #[test]
    fn a_maxi_preset_as_the_second_one_keeps_its_rate_and_power() {
        let home = LinkConfig::lora(
            869_618_000,
            LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 62_500,
                coding_rate: 5,
            },
            0x24B4,
            16,
        );
        let mut config = SplitConfig::decode(&[]);
        config.alt_sf = 7;
        config.alt_bw = 1000;
        config.alt_cr = 13;
        config.alt_freq = 863.5;
        config.alt_tx_power = 22;
        let link = super::alt_link(&config, &home);
        assert_eq!(
            (link.frequency_hz, link.bandwidth_hz()),
            (863_500_000, Some(1_000_000))
        );
        assert_eq!(link.coding_number(), Some(13));
        assert_eq!(super::alt_power(&config), 14);
        // And back: the plain rate of the second preset, not home's.
        config.alt_bw = 62;
        config.alt_cr = 5;
        config.alt_freq = 869.618;
        let narrow = super::alt_link(&config, &link);
        assert_eq!(
            (narrow.packet.tx_coding, narrow.coding_rate()),
            (None, Some(5))
        );
    }

    #[test]
    fn split_moves_frames_to_the_second_preset() {
        let home = LinkConfig::lora(
            869_618_000,
            LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 62_500,
                coding_rate: 5,
            },
            0x24B4,
            16,
        );
        let mut config = SplitConfig::decode(&[]);
        config.mode = 2; // CLIENT
        config.alt_sf = 6;
        config.alt_bw = 62;
        config.alt_cr = 5;
        config.alt_freq = 869.618;
        config.alt_tx_power = -3;
        set_split(config);
        // Ours: the second preset, same frequency (fast path: SF only).
        let (main, echo) = plan(&header(state::our_num(), 1), &home, 0);
        let main = main.expect("CLIENT moves our frames");
        assert_eq!(main.link.spreading_factor(), Some(6));
        assert_eq!(main.link.frequency_hz, 869_618_000);
        assert_eq!(main.power_dbm, -3);
        assert!(echo.is_none());
        // A relay stays home in CLIENT mode.
        assert_eq!(plan(&header(0x1234, 2), &home, 0), (None, None));

        // ROOF on another frequency: relays from outside go indoors.
        config.mode = 1;
        config.alt_freq = 866.3;
        config.alt_bw = 125;
        config.flags = FLAG_ZERO_HOP | FLAG_ECHO;
        set_split(config);
        let outside = header(0x1234, 3);
        set_heard(&outside);
        let (main, echo) = plan(&outside, &home, 0);
        let main = main.expect("ROOF downlink");
        assert_eq!(main.link.frequency_hz, 866_299_988);
        assert_eq!(main.link.bandwidth_hz(), Some(125_000));
        assert!(echo.is_none());
        // Heard from a zero-hop (indoor) relay: the mesh as usual, echoed
        // indoors.
        let zero_hop = |on: bool| {
            state::with_nexus_vault(|vault| {
                let mut mask = oximesh_nexus::zero_hop::manual(vault);
                oximesh_nexus::zero_hop::set(&mut mask, 0x42, on);
                vault.set_bytes(fields::ZERO_HOP_MASK, &mask);
            })
        };
        zero_hop(true);
        set_heard(&outside);
        let (main, echo) = plan(&outside, &home, 0);
        assert!(main.is_none());
        assert_eq!(echo.map(|echo| echo.link.frequency_hz), Some(866_299_988));
        zero_hop(false);
        set_split(SplitConfig::decode(&[]));
    }
}
