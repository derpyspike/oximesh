// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! TIER on the radio (Nexus 2.8.301 on LR2021): the multi-SF side
//! detectors from the vault's `multi_sf` table, as C++
//! `LR2021Interface::applyMultiSFTiers`.
//!
//! The driver keeps the table and writes it after every SetRx (C++
//! `startReceive`); here it is only handed over when the link or the table
//! changes. Radios without side detectors ignore it, and TIER stays off on
//! them (C++ only builds TIER for the LR2021).
//!
//! While TIER is on: the main detector listens with the table's main sync
//! word (C++ `effectiveMainSyncword`), a frame's tier is its detector,
//! Meshtastic goes out on its tier (`split_tx`), replies go back on the
//! tier their request came in on, and RNode/MeshCore frames on theirs.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use oximesh_hybrid::multi_sf::{
    protocol, tx_syncword, MultiSfConfig, TierChannels, TierSplits, CHANNELS_LEN, CONFIG_LEN,
    DEFAULT_POWER, MAX_SIDE, SPLITS_LEN,
};
use oximesh_mesh::PacketHeader;
use oximesh_proto::meshtastic::{Data, PortNum};
use oximesh_radio::{LinkConfig, Modulation, Radio, RadioError, SideDetector, SyncWord};
use oximesh_store::nexus_vault::fields;

use crate::state;

/// The radio has LR2021 side detectors (it took or judged a table).
static SIDE_DETECTORS: AtomicBool = AtomicBool::new(false);

/// C++ `MAX_NUM_CHANNELS`.
const MAX_CHANNELS: u8 = 8;

macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// Why the TIER table cannot go to the radio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// More sides than the LR2021 has.
    TooManySides,
    /// A side within `side_count` is switched off (C++ refuses the table).
    SideOff,
}

/// The side detectors for `config`: none with TIER off. A side's sync word
/// 0 means the main one (`main_sync`, C++ `syncWord`).
pub fn side_detectors(
    config: &MultiSfConfig,
    main_sync: u8,
) -> Result<heapless::Vec<SideDetector, MAX_SIDE>, Refused> {
    let mut sides = heapless::Vec::new();
    if config.enabled == 0 {
        return Ok(sides);
    }
    let count = usize::from(config.side_count);
    if count > MAX_SIDE {
        return Err(Refused::TooManySides);
    }
    for side in &config.side[..count] {
        if side.enabled == 0 {
            return Err(Refused::SideOff);
        }
        let sync_byte = if side.syncword != 0 {
            side.syncword
        } else {
            main_sync
        };
        // `count` <= MAX_SIDE, the capacity.
        let _ = sides.push(SideDetector {
            spreading_factor: side.sf,
            sync_byte,
        });
    }
    Ok(sides)
}

/// The vault's TIER table.
pub fn tier_config() -> MultiSfConfig {
    let mut bytes = [0u8; CONFIG_LEN];
    state::with_nexus_vault(|vault| bytes.copy_from_slice(vault.bytes(fields::MULTI_SF)));
    MultiSfConfig::decode(&bytes)
}

/// Hands the TIER table to the radio for `link` (C++
/// `applyStoredSideDetectors`): after the link is set at boot and on every
/// reload. A table the chip cannot take is logged and the old one kept.
pub async fn apply<R>(radio: &mut R, link: &LinkConfig)
where
    R: Radio<Error = RadioError>,
{
    let config = tier_config();
    let main_sync = link.lora_sync_word().map_or(0x2B, state::sync_byte);
    let sides = match side_detectors(&config, main_sync) {
        Ok(sides) => sides,
        Err(reason) => {
            logln!("radio: TIER side detectors not set ({reason:?}); keeping the old table");
            return;
        }
    };
    let result = radio.set_side_detectors(&sides).await;
    SIDE_DETECTORS.store(!matches!(result, Ok(false)), Ordering::Relaxed);
    match result {
        Ok(false) => {}
        Ok(true) if sides.is_empty() => {}
        Ok(true) => {
            let mut text: heapless::String<48> = heapless::String::new();
            for side in &sides {
                let _ = core::fmt::Write::write_fmt(
                    &mut text,
                    format_args!(" SF{}/0x{:02X}", side.spreading_factor, side.sync_byte),
                );
            }
            logln!(
                "radio: LR2021 multi-SF applied: main SF{} sides{}",
                link.spreading_factor().unwrap_or(0),
                text
            );
        }
        Err(error) => logln!(
            "radio: LR2021 multi-SF rejected at SF{} ({error:?}); keeping the old table",
            link.spreading_factor().unwrap_or(0)
        ),
    }
    // The main detector's sync word follows TIER on and off.
    if let Err(error) = radio.set_link(&rx_link(*link)).await {
        logln!("radio: TIER main sync word not set: {error:?}");
    }
}

/// Tests: the radio has side detectors, or not.
#[cfg(test)]
pub fn test_side_detectors(on: bool) {
    SIDE_DETECTORS.store(on, Ordering::Relaxed);
}

/// The TIER table while TIER is on and the radio has side detectors.
pub fn active() -> Option<MultiSfConfig> {
    // OxiRNode STANDALONE has the radio: no tiers meanwhile. FLRC has no
    // LoRa detectors.
    if !SIDE_DETECTORS.load(Ordering::Relaxed)
        || crate::rnode::standalone()
        || crate::alt_modem::active()
    {
        return None;
    }
    let config = tier_config();
    (config.enabled != 0 && fits(&config, home_sf())).then_some(config)
}

/// False when a side's SF is not above the main one: the chip runs no side
/// then (the driver parks them), so the whole table is ignored and the node
/// is on its plain LoRa settings until they fit again.
fn fits(config: &MultiSfConfig, main_sf: u8) -> bool {
    config.sides().iter().all(|side| side.sf > main_sf)
}

fn with_sync_byte(mut link: LinkConfig, byte: u8) -> LinkConfig {
    if byte != 0 && !crate::alt_modem::is_alt(&link) {
        link.sync_word = SyncWord::Lora(oximesh_radio::lora_sync_register(byte));
    }
    link
}

/// `link` at another SF.
pub fn at_sf(link: LinkConfig, sf: u8) -> LinkConfig {
    with_sf(link, sf)
}

fn with_sf(mut link: LinkConfig, sf: u8) -> LinkConfig {
    if let Modulation::Lora(params) = &mut link.modulation {
        params.spreading_factor = sf;
    }
    link
}

/// The link the receiver listens on: with TIER on, the table's main sync
/// word (C++ `effectiveMainSyncword`), else JenCore's choice.
pub fn rx_link(link: LinkConfig) -> LinkConfig {
    // ADS-B has the radio to itself.
    if crate::adsb::active() {
        return crate::adsb::link();
    }
    if let Some(link) = crate::rnode::standalone_link() {
        return link;
    }
    // PRESETSCAN: away on another preset.
    if let Some(link) = crate::preset_scan::link() {
        return link;
    }
    match active() {
        Some(config) => with_sync_byte(link, config.main_syncword),
        None => crate::jencore::rx_link(link),
    }
}

/// The link of the slowest frame we may be hearing now: [`rx_link`] at the
/// largest SF of the detectors. What a send waits for is timed with it.
pub fn slowest_rx_link(link: LinkConfig) -> LinkConfig {
    let link = rx_link(link);
    // PRESETSCAN listens without the side detectors.
    if crate::preset_scan::link().is_some() {
        return link;
    }
    match (active(), link.spreading_factor()) {
        (Some(config), Some(main)) => with_sf(
            link,
            config
                .sides()
                .iter()
                .map(|side| side.sf)
                .fold(main, u8::max),
        ),
        _ => link,
    }
}

/// The Meshtastic sync word of `home`, our own link: 0x2B or the operator's
/// override.
pub fn meshtastic_sync(home: &LinkConfig) -> u8 {
    home.lora_sync_word().map_or(0x2B, state::sync_byte)
}

/// The link a frame without its own goes out on: the chip's main sync word,
/// which TIER replaces (a hybrid main word is receive only: the Meshtastic
/// word then).
pub fn tx_home(link: LinkConfig) -> LinkConfig {
    match active() {
        Some(config) => {
            let sf = link.spreading_factor().unwrap_or(0);
            link_on(
                &config,
                &link,
                sf,
                config.main_syncword,
                protocol::MESHTASTIC,
            )
        }
        None => link,
    }
}

/// The main SF (C++ `NexusTxHook::homeSf`).
pub fn home_sf() -> u8 {
    state::link_config().spreading_factor().unwrap_or(0)
}

fn tier_channels() -> TierChannels {
    let mut bytes = [0u8; CHANNELS_LEN];
    state::with_nexus_vault(|vault| bytes.copy_from_slice(vault.bytes(fields::TIER_CHANNELS)));
    TierChannels::decode(&bytes, MAX_CHANNELS)
}

/// The SF of the Meshtastic tier a frame on channel slot `channel` goes out
/// on with TIER on (C++ `onClientSendPacket` / `onRebroadcastPacket`). 0:
/// TIER off, no Meshtastic tier, or the main detector's own.
pub fn meshtastic_tx_sf(channel: u8) -> u8 {
    active().map_or(0, |config| {
        config
            .tx_tier_for_channel(&tier_channels(), channel)
            .map_or(0, |tier| tier.sf)
    })
}

/// `home` on the tier at `sf`, whose sync word is `sync` (0 keeps ours), for
/// a frame of protocol `wanted`: never the receive-only hybrid word (C++
/// `meshtasticTierTxSync`), and with that tier's `TIER CR`.
#[inline(never)] // nRF flash
fn link_on(config: &MultiSfConfig, home: &LinkConfig, sf: u8, sync: u8, wanted: u8) -> LinkConfig {
    let sync = tx_syncword(sync, wanted, meshtastic_sync(home));
    let main_sf = home.spreading_factor().unwrap_or(0);
    with_cr(config, with_sync_byte(with_sf(*home, sf), sync), main_sf)
}

/// The link of a Meshtastic frame of ours pinned to `sf` and, when not 0,
/// `sync`.
pub fn pinned_link(home: &LinkConfig, sf: u8, sync: u8) -> LinkConfig {
    let config = active().unwrap_or_default();
    link_on(&config, home, sf, sync, protocol::MESHTASTIC)
}

/// The link an RNode or MeshCore frame goes out on with TIER on (C++
/// `sendRawFrame`): the tier that carries its protocol. `None` leaves the
/// persona's own link.
pub fn raw_link(link: LinkConfig, wanted: u8) -> Option<LinkConfig> {
    raw_tier_link(&active()?, link, wanted, 0)
}

/// [`raw_link`] for the MeshCore frame about to go out, which a `TIER SPLIT`
/// may send at `sf` (0: MeshCore's own tier).
pub fn meshcore_link(link: LinkConfig, sf: u8) -> Option<LinkConfig> {
    raw_tier_link(&active()?, link, protocol::MESHCORE, sf)
}

fn raw_tier_link(
    config: &MultiSfConfig,
    link: LinkConfig,
    wanted: u8,
    split_sf: u8,
) -> Option<LinkConfig> {
    let main_sf = link.spreading_factor().unwrap_or(0);
    let split = if split_sf != 0 {
        config.tier_at(i32::from(split_sf), main_sf)
    } else {
        None
    };
    let (sf, sync) = config.raw_tier(wanted, split)?;
    Some(link_on(config, &link, sf.unwrap_or(main_sf), sync, wanted))
}

/// `link` with the `TIER CR` of the tier at its SF, if that has one; every
/// tier has its own SF.
fn with_cr(config: &MultiSfConfig, mut link: LinkConfig, main_sf: u8) -> LinkConfig {
    if let Modulation::Lora(params) = &mut link.modulation {
        if let Some(coding) = config
            .cr_at(params.spreading_factor, main_sf)
            .and_then(oximesh_radio::TxCoding::new)
        {
            params.coding_rate = coding.denominator();
            link.packet.tx_coding = Some(coding);
        }
    }
    link
}

/// The power of a frame going out on `link` without its own: `TIER PWR` of
/// that tier, else the LoRa config's.
pub fn tx_power(link: &LinkConfig) -> i8 {
    active()
        .and_then(|config| config.power_at(link.spreading_factor()?, home_sf()))
        .map_or_else(state::tx_power_dbm, state::limit_tx_power)
}

/// `TIER SPLIT` / `BRIDGE` / `KEEP`: the SFs a relay of `wanted` heard at
/// `heard_sf` goes out on, as [`oximesh_hybrid::multi_sf::TierSplit::targets`];
/// 0 for the usual tier.
pub fn split_targets(wanted: u8, heard_sf: u8) -> u8 {
    if !cfg!(any(test, feature = "tier")) || heard_sf == 0 {
        return 0;
    }
    let Some(config) = active() else {
        return 0;
    };
    let mut bytes = [0u8; SPLITS_LEN];
    state::with_nexus_vault(|vault| bytes.copy_from_slice(vault.bytes(fields::TIER_SPLIT)));
    let split = *TierSplits::decode(&bytes).of(wanted);
    if config.split_fits(&split, wanted, home_sf()) {
        split.targets(heard_sf)
    } else {
        0
    }
}

/// How a Meshtastic frame goes out on the tier at `sf`.
pub fn pin_at(sf: u8) -> Option<crate::split_tx::Pin> {
    let config = active()?;
    let tier = config.tier_at(i32::from(sf), home_sf())?;
    pin_for(&config, (tier << 4) | sf)
}

/// `SET_RADIO_PARAMS` from the MeshCore app with TIER on: only the SF
/// counts, and only as a choice between tiers that carry MeshCore, kept as
/// `TIER MCTX` does (the vault in RAM). False when no such tier runs at `sf`.
pub fn choose_meshcore_sf(sf: u8) -> bool {
    let Some(mut config) = active() else {
        return false;
    };
    let tier = config.tier_at(i32::from(sf), home_sf());
    // 1..=3 are side numbers there, not SFs.
    if sf < 5 || tier.is_none() {
        return false;
    }
    config.set_meshcore_tx(tier);
    if config.meshcore_tx() != tier {
        return false;
    }
    state::with_nexus_vault(|vault| vault.set_bytes(fields::MULTI_SF, &config.encode()));
    true
}

/// `rxSfTierFor`: the SF a frame came in on, and with TIER on the detector
/// that caught it as the tier (high nibble).
pub fn sf_tier(sf: u8, detector: u8) -> u8 {
    pack_sf_tier(sf, detector, active().is_some())
}

fn pack_sf_tier(sf: u8, detector: u8, tier_on: bool) -> u8 {
    let tier = if tier_on { detector & 0x0F } else { 0 };
    (sf & 0x0F) | (tier << 4)
}

/// The protocol of a frame caught by `detector` with TIER on (C++
/// `multiSFProtocolForDetector`); `None` with TIER off.
pub fn protocol_for_detector(detector: u8) -> Option<u8> {
    active().map(|config| config.protocol_for_detector(detector))
}

/// One request heard on a TIER detector (C++ `TierRequest`).
#[derive(Clone, Copy, Default)]
struct TierRequest {
    id: u32,
    from: u32,
    sf_tier: u8,
}

/// C++ `TIER_REQUEST_RING`.
const REQUEST_RING: usize = 16;

static REQUESTS: Mutex<RefCell<([TierRequest; REQUEST_RING], usize)>> = Mutex::new(RefCell::new((
    [TierRequest {
        id: 0,
        from: 0,
        sf_tier: 0,
    }; REQUEST_RING],
    0,
)));

/// C++ `noteTierRequest`: a request for us (it wants a response or an
/// ACK) or a `/nexus` command, heard with TIER on, so the reply goes back
/// on its tier.
pub fn note_request(header: &PacketHeader, data: &Data, sf_tier: u8) {
    if active().is_none() || sf_tier == 0 || header.id.as_u32() == 0 {
        return;
    }
    let to_us = header.to.as_u32() == state::our_num();
    let wants_response = (data.want_response || header.want_ack) && to_us;
    let nexus_command = data.portnum == PortNum::TextMessageApp
        && data.payload.len() >= 6
        && data.payload[..6].eq_ignore_ascii_case(b"/nexus");
    if !wants_response && !nexus_command {
        return;
    }
    critical_section::with(|cs| {
        let mut ring = REQUESTS.borrow(cs).borrow_mut();
        let next = ring.1;
        ring.0[next] = TierRequest {
            id: header.id.as_u32(),
            from: header.from.as_u32(),
            sf_tier,
        };
        ring.1 = (next + 1) % REQUEST_RING;
    });
}

/// C++ `tierReplyTx`: how a reply to `request_id` for `to` goes out, on
/// the tier the request came in on. `None` when it was not recorded, or
/// the tiers changed since.
pub fn reply_pin(request_id: u32, to: u32) -> Option<crate::split_tx::Pin> {
    let config = active()?;
    if request_id == 0 {
        return None;
    }
    let request = critical_section::with(|cs| {
        REQUESTS
            .borrow(cs)
            .borrow()
            .0
            .iter()
            .copied()
            .find(|request| {
                request.id == request_id
                    && request.sf_tier != 0
                    && (to == u32::MAX || to == request.from)
            })
    })?;
    pin_for(&config, request.sf_tier)
}

/// How a reply goes out on the tier `sf_tier` names.
fn pin_for(config: &MultiSfConfig, sf_tier: u8) -> Option<crate::split_tx::Pin> {
    let sf = sf_tier & 0x0F;
    let (sync, power) = match sf_tier >> 4 {
        0 => (config.main_syncword, config.main_tx_power),
        tier => {
            let side = config.sides().get(usize::from(tier - 1))?;
            (side.syncword, side.tx_power)
        }
    };
    Some(crate::split_tx::Pin {
        sf,
        sync_byte: (sync != 0).then_some(sync),
        power_dbm: (power != DEFAULT_POWER).then_some(power),
    })
}

#[cfg(test)]
mod tests {
    use oximesh_hybrid::multi_sf::{MADRID, MAX_SIDE};

    use super::*;

    /// The link and power of a Meshtastic frame on `channel`; `None`: the
    /// main link.
    fn tier_tx(
        config: &MultiSfConfig,
        channels: &TierChannels,
        channel: u8,
        home: &LinkConfig,
    ) -> Option<(LinkConfig, Option<i8>)> {
        let tier = config.tx_tier_for_channel(channels, channel)?;
        let link = link_on(config, home, tier.sf, tier.syncword, protocol::MESHTASTIC);
        Some((link, config.power_at(tier.sf, 5)))
    }

    fn madrid_home() -> (MultiSfConfig, LinkConfig) {
        let home = LinkConfig::lora(
            869_618_000,
            oximesh_radio::LoRaParams {
                spreading_factor: 5,
                bandwidth_hz: 62_500,
                coding_rate: 5,
            },
            0x24B4,
            16,
        );
        (MADRID.config, home)
    }

    #[test]
    fn madrid_sends_meshtastic_at_sf7_with_its_sync_word() {
        let (madrid, home) = madrid_home();
        let (link, power) = tier_tx(&madrid, &TierChannels::default(), 0, &home).unwrap();
        assert_eq!(link.spreading_factor(), Some(7));
        assert_eq!(link.lora_sync_word(), Some(0x24B4)); // 0x2B
        assert_eq!(link.frequency_hz, home.frequency_hz);
        assert_eq!(power, None);
        // TXCHANNEL: channel 2 on the SF6 side.
        let mut channels = TierChannels::default();
        channels.set(2, 6);
        let (link, _) = tier_tx(&madrid, &channels, 2, &home).unwrap();
        assert_eq!(link.spreading_factor(), Some(6));
    }

    #[test]
    fn catalonia_sends_meshtastic_at_sf7_on_its_own_word() {
        // The SF7 tier listens on the 0x1B hybrid, which nobody else hears.
        let (_, home) = madrid_home();
        let catalonia = oximesh_hybrid::multi_sf::CATALONIA.config;
        let (link, _) = tier_tx(&catalonia, &TierChannels::default(), 0, &home).unwrap();
        assert_eq!(link.spreading_factor(), Some(7));
        assert_eq!(link.lora_sync_word(), Some(0x24B4)); // 0x2B, not 0x1B
    }

    #[test]
    fn tx_main_keeps_meshtastic_on_the_main_link() {
        // MADRID with a hybrid TRIPLESHARED main and TIER TX MAIN: no switch
        // (tx_home then sends 0x2B on SF5); a TXCHANNEL side still wins.
        let (mut config, home) = madrid_home();
        config.main_protocol = oximesh_hybrid::multi_sf::protocol::TRIPLESHARED;
        config.main_syncword = oximesh_hybrid::multi_sf::HYBRID_SYNCWORD;
        config.meshtastic_tx_slot = oximesh_hybrid::multi_sf::MAIN_TX_SLOT;
        assert!(tier_tx(&config, &TierChannels::default(), 0, &home).is_none());
        let mut channels = TierChannels::default();
        channels.set(2, 7);
        let (link, _) = tier_tx(&config, &channels, 2, &home).unwrap();
        assert_eq!(link.spreading_factor(), Some(7));
    }

    #[test]
    fn a_tier_equal_to_the_main_detector_needs_no_switch() {
        let (mut config, home) = madrid_home();
        // Meshtastic main tier at SF5/0x2B and only a MeshCore side: no
        // Meshtastic side, nothing to switch to.
        config.main_protocol = oximesh_hybrid::multi_sf::protocol::MESHTASTIC;
        config.main_syncword = 0x2B;
        config.side_count = 1;
        config.side[0] = config.side[2];
        assert!(tier_tx(&config, &TierChannels::default(), 0, &home).is_none());
    }

    #[test]
    fn a_tiers_cr_goes_with_every_frame_on_it() {
        let (mut config, home) = madrid_home();
        let coding = |link: &LinkConfig| link.packet.tx_coding.map(|cr| cr.number());
        // MADRID: MeshCore on SF8 at 4/8, the others as the node's CR.
        let link = raw_tier_link(&config, home, protocol::MESHCORE, 0).unwrap();
        assert_eq!((link.spreading_factor(), coding(&link)), (Some(8), Some(8)));
        assert_eq!(link.coding_rate(), Some(8));
        let link = raw_tier_link(&config, home, protocol::RNODE, 0).unwrap();
        assert_eq!((link.spreading_factor(), coding(&link)), (Some(5), None));
        let (link, _) = tier_tx(&config, &TierChannels::default(), 0, &home).unwrap();
        assert_eq!(coding(&link), None);
        // Meshtastic's SF7 tier convolutional, the main tier long 4/8.
        config.side[1].flags = 13;
        config.set_main_cr(12);
        let (link, _) = tier_tx(&config, &TierChannels::default(), 0, &home).unwrap();
        assert_eq!((coding(&link), link.coding_rate()), (Some(13), Some(6)));
        let link = raw_tier_link(&config, home, protocol::RNODE, 0).unwrap();
        assert_eq!((coding(&link), link.coding_rate()), (Some(12), Some(8)));
    }

    #[test]
    fn replies_go_back_on_the_requests_tier() {
        let (madrid, _) = madrid_home();
        // Heard on the SF7 side (detector 2).
        let pin = pin_for(&madrid, 0x27).unwrap();
        assert_eq!(
            (pin.sf, pin.sync_byte, pin.power_dbm),
            (7, Some(0x2B), None)
        );
        // On the main detector: the main sync word (RNode 0x12).
        let pin = pin_for(&madrid, 0x05).unwrap();
        assert_eq!((pin.sf, pin.sync_byte), (5, Some(0x12)));
        // A tier that no longer exists.
        assert!(pin_for(&madrid, 0x49).is_none());
    }

    #[test]
    fn the_tier_nibble_is_the_detector_only_with_tier_on() {
        assert_eq!(pack_sf_tier(7, 2, true), 0x27);
        assert_eq!(pack_sf_tier(7, 2, false), 0x07);
        assert_eq!(pack_sf_tier(11, 0, true), 0x0B);
    }

    #[test]
    fn tier_off_means_no_side_detectors() {
        let mut config = MADRID.config;
        config.enabled = 0;
        assert_eq!(side_detectors(&config, 0x2B).unwrap().len(), 0);
    }

    #[test]
    fn a_table_with_a_side_not_above_the_main_sf_does_not_fit() {
        let config = MADRID.config;
        assert!(fits(&config, 5));
        for main_sf in 6..=12 {
            assert!(!fits(&config, main_sf), "SF{main_sf}");
        }
        assert!(fits(&MultiSfConfig::default(), 12));
    }

    #[test]
    fn madrid_gives_its_sides_with_their_sync_words() {
        let mut config = MADRID.config;
        config.enabled = 1;
        let sides = side_detectors(&config, 0x2B).unwrap();
        assert_eq!(sides.len(), usize::from(config.side_count));
        for (side, tier) in sides.iter().zip(config.sides()) {
            assert_eq!(side.spreading_factor, tier.sf);
            let expected = if tier.syncword == 0 {
                0x2B
            } else {
                tier.syncword
            };
            assert_eq!(side.sync_byte, expected);
        }
    }

    #[test]
    fn a_side_without_its_own_sync_word_uses_the_main_one() {
        let mut config = MADRID.config;
        config.enabled = 1;
        config.side_count = 1;
        config.side[0].enabled = 1;
        config.side[0].sf = 9;
        config.side[0].syncword = 0;
        let sides = side_detectors(&config, 0x34).unwrap();
        assert_eq!(sides[0].sync_byte, 0x34);
    }

    #[test]
    fn a_switched_off_side_or_too_many_refuse_the_table() {
        let mut config = MADRID.config;
        config.enabled = 1;
        config.side_count = 1;
        config.side[0].enabled = 0;
        assert_eq!(side_detectors(&config, 0x2B), Err(Refused::SideOff));
        config.side_count = MAX_SIDE as u8 + 1;
        assert_eq!(side_detectors(&config, 0x2B), Err(Refused::TooManySides));
    }
}
