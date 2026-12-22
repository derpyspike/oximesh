// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! MeshBeacon (`MESH_BEACON_APP`), as C++ `MeshBeaconModule`: a zero-hop
//! broadcast, at most hourly, of a short text and/or an offer (channel,
//! region, preset, frequency slot) for client apps to act on.
//!
//! Each copy can go out on another preset, region and slot
//! (`broadcast_targets`). C++ switches the radio for it and back; here the
//! copy is queued with its own link, as persona frames are, so the home
//! configuration never changes.
//!
//! Listening needs nothing here: every `MESH_BEACON_APP` packet reaches the
//! phone, and C++ caches the offer only for itself.

use oximesh_mesh::region::{
    frequency_slot_count, modem_preset_name, region_info, region_swap_for_preset,
    resolve_frequency_slot, RegionInfo,
};
use oximesh_proto::meshtastic::{
    ChannelSettings, Config_::LoRaConfig, Config_::LoRaConfig_::ModemPreset,
    Config_::LoRaConfig_::RegionCode, Data, MeshBeacon, ModuleConfig_::MeshBeaconConfig, PortNum,
};

/// `FLAG_LISTEN_ENABLED` (the phone gets beacons either way).
pub const FLAG_LISTEN: u32 = 1;
/// `FLAG_BROADCAST_ENABLED`.
pub const FLAG_BROADCAST: u32 = 2;
/// `FLAG_LEGACY_SPLIT`: the text as its own `TEXT_MESSAGE_APP` packet.
pub const FLAG_LEGACY_SPLIT: u32 = 4;
/// C++ `default_mesh_beacon_min_broadcast_interval_secs`.
pub const MIN_INTERVAL_SECS: u32 = 3600;
/// C++ `MAX_NUM_CHANNELS`.
const MAX_CHANNELS: u32 = 8;

/// The broadcast interval: configured, never below an hour.
pub fn interval_ms(config: &MeshBeaconConfig) -> u64 {
    u64::from(config.broadcast_interval_secs.max(MIN_INTERVAL_SECS)) * 1000
}

/// C++ `beaconRegionFor`: the region a preset runs in, an EU sibling when
/// only that one offers it, `None` when none does.
fn region_for(
    region: RegionCode,
    preset: ModemPreset,
    use_preset: bool,
) -> Option<&'static RegionInfo> {
    let info = region_info(region);
    if !use_preset || info.supports_preset(preset) {
        Some(info)
    } else {
        region_swap_for_preset(region, preset)
    }
}

fn known_region(region: RegionCode) -> bool {
    region_info(region).code == region
}

/// C++ `beaconChannelName`: a blank name is the preset's default channel.
fn channel_name(stored: &str, preset: ModemPreset, use_preset: bool) -> &str {
    if stored.is_empty() {
        modem_preset_name(preset, use_preset)
    } else {
        stored
    }
}

fn slot_u16(slot: u32) -> u16 {
    u16::try_from(slot).unwrap_or(u16::MAX)
}

/// The radio a receiver of the offer runs: the offered region (or ours) and
/// preset (or that region's default), in the sibling that has the preset.
fn offer_probe(config: &MeshBeaconConfig, home: &LoRaConfig) -> LoRaConfig {
    let mut probe = home.clone();
    probe.use_preset = true;
    if config.broadcast_offer_region != RegionCode::Unset {
        probe.region = config.broadcast_offer_region;
    }
    probe.modem_preset = config
        .broadcast_offer_preset()
        .copied()
        .unwrap_or(region_info(probe.region).default_preset);
    if let Some(runs) = region_for(probe.region, probe.modem_preset, true) {
        probe.region = runs.code;
    }
    probe
}

/// C++ `offerFrequencySlot`: (advertised, derived) slot of the offer.
fn offer_slots(config: &MeshBeaconConfig, home: &LoRaConfig) -> (u32, u32) {
    let mut probe = offer_probe(config, home);
    let name = config.broadcast_offer_channel().map_or("", |channel| {
        channel_name(&channel.name, probe.modem_preset, true)
    });
    probe.channel_num = 0;
    let derived = resolve_frequency_slot(&probe, name);
    match config.broadcast_offer_frequency_slot() {
        Some(&slot) if slot != 0 => {
            probe.channel_num = slot_u16(slot);
            (resolve_frequency_slot(&probe, name), derived)
        }
        _ => (derived, derived),
    }
}

/// C++ `offerSlotUsable`: a pinned offer slot exists in the offered band.
fn offer_slot_usable(config: &MeshBeaconConfig, home: &LoRaConfig) -> bool {
    match config.broadcast_offer_frequency_slot() {
        Some(&slot) if slot != 0 => slot <= frequency_slot_count(&offer_probe(config, home)),
        _ => true,
    }
}

/// C++ `fillOffer`: the offer part of a beacon, empty when its pinned slot
/// does not exist.
fn offer(config: &MeshBeaconConfig, home: &LoRaConfig) -> MeshBeacon {
    let mut beacon = MeshBeacon::default();
    if !offer_slot_usable(config, home) {
        return beacon;
    }
    // The PSK goes too: a beacon is a public invitation (as C++).
    if let Some(channel) = config.broadcast_offer_channel() {
        beacon.set_offer_channel(channel.clone());
    }
    if let Some(&preset) = config.broadcast_offer_preset() {
        beacon.set_offer_preset(preset);
    }
    beacon.offer_region = config.broadcast_offer_region;
    let (advertised, derived) = offer_slots(config, home);
    if advertised != derived {
        beacon.set_offer_frequency_slot(advertised);
    }
    beacon
}

/// C++ `beaconSlotValid`: not 0, and within an explicit region and preset.
fn slot_valid(
    slot: u32,
    region: RegionCode,
    preset: Option<ModemPreset>,
    home: &LoRaConfig,
) -> bool {
    if slot == 0 {
        return false;
    }
    let Some(preset) = preset.filter(|_| region != RegionCode::Unset) else {
        return true;
    };
    let mut probe = home.clone();
    probe.use_preset = true;
    probe.modem_preset = preset;
    probe.region = region_for(region, preset, true).map_or(region, |runs| runs.code);
    slot <= frequency_slot_count(&probe)
}

/// C++ `sanitizeConfig`, when the app sets the config: unknown regions,
/// presets no region runs and impossible slots are dropped, the interval
/// raised to the minimum. A bad channel index stays (it skips the target).
pub fn sanitize(config: &mut MeshBeaconConfig, home: &LoRaConfig) {
    if config.broadcast_interval_secs != 0 && config.broadcast_interval_secs < MIN_INTERVAL_SECS {
        config.broadcast_interval_secs = MIN_INTERVAL_SECS;
    }
    if config.broadcast_offer_region != RegionCode::Unset
        && !known_region(config.broadcast_offer_region)
    {
        config.broadcast_offer_region = RegionCode::Unset;
    }
    if let Some(&preset) = config.broadcast_offer_preset() {
        let region = config.broadcast_offer_region;
        if region != RegionCode::Unset && region_for(region, preset, true).is_none() {
            config.clear_broadcast_offer_preset();
        }
    }
    for target in config.broadcast_targets.iter_mut() {
        if target.region != RegionCode::Unset && !known_region(target.region) {
            target.region = RegionCode::Unset;
        }
        if let Some(&preset) = target.preset() {
            if target.region != RegionCode::Unset
                && region_for(target.region, preset, true).is_none()
            {
                target.clear_preset();
            }
        }
        if let Some(&slot) = target.frequency_slot() {
            if !slot_valid(slot, target.region, target.preset().copied(), home) {
                target.clear_frequency_slot();
            }
        }
    }
    if let Some(&slot) = config.broadcast_offer_frequency_slot() {
        let preset = config.broadcast_offer_preset().copied();
        if !slot_valid(slot, config.broadcast_offer_region, preset, home) {
            config.clear_broadcast_offer_frequency_slot();
        }
    }
}

/// The packets of one beacon, sent on every target (C++ `sendBeacon`): the
/// offer and the text together, or, with `FLAG_LEGACY_SPLIT` (or only one
/// of them set), an offer-only `MESH_BEACON_APP` and a `TEXT_MESSAGE_APP`.
pub fn payloads(config: &MeshBeaconConfig, home: &LoRaConfig) -> heapless::Vec<Data, 2> {
    let mut out = heapless::Vec::new();
    let text = config.broadcast_message.as_bytes();
    let has_text = !text.is_empty();
    let (advertised, derived) = offer_slots(config, home);
    let slot_on_air = config.broadcast_offer_frequency_slot().is_some() && advertised != derived;
    let has_offer = (config.broadcast_offer_preset().is_some()
        || config.broadcast_offer_channel().is_some()
        || slot_on_air
        || config.broadcast_offer_region != RegionCode::Unset)
        && offer_slot_usable(config, home);
    let split = config.flags & FLAG_LEGACY_SPLIT != 0;
    let both = has_offer && has_text;

    let beacon = |message: &str| {
        let mut beacon = offer(config, home);
        beacon.message = heapless::String::try_from(message).unwrap_or_default();
        let mut data = Data::default();
        oximesh_mesh::payload::encode_mesh_beacon(&beacon, &mut data)
            .ok()
            .filter(|_| !data.payload.is_empty())
            .map(|()| data)
    };
    if (split && both) || (has_offer && !has_text) {
        if let Some(data) = beacon("") {
            let _ = out.push(data);
        }
    }
    if (split && both) || (!has_offer && has_text) {
        let mut data = Data {
            portnum: PortNum::TextMessageApp,
            ..Data::default()
        };
        let _ = data.payload.extend_from_slice(text);
        let _ = out.push(data);
    }
    if !split && both {
        if let Some(data) = beacon(&config.broadcast_message) {
            let _ = out.push(data);
        }
    }
    out
}

/// One destination of a beacon.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// The channel the copy is encrypted on.
    pub channel_index: u8,
    /// The radio the copy goes out on (only used when `radio_differs`).
    pub lora: LoRaConfig,
    /// The channel's name on that preset (slot and on-air hash).
    pub channel_name: heapless::String<12>,
    /// It needs another radio than the home one.
    pub radio_differs: bool,
}

/// The node's own side of a beacon.
pub struct Home<'a> {
    /// The running LoRa config.
    pub lora: &'a LoRaConfig,
    /// The primary channel's index.
    pub primary: u8,
    /// `owner.is_licensed`.
    pub licensed: bool,
}

/// C++ `sendBeacon`'s target loop: every `broadcast_targets` entry (or the
/// home radio on the primary when there are none), resolved, checked and
/// without duplicates. `channel` gives an enabled channel's settings.
pub fn targets(
    config: &MeshBeaconConfig,
    home: &Home,
    channel: impl Fn(u8) -> Option<ChannelSettings>,
) -> heapless::Vec<Target, 4> {
    let lora = home.lora;
    let primary_name = channel(home.primary)
        .map(|settings| settings.name)
        .unwrap_or_default();
    let home_slot = resolve_frequency_slot(lora, &primary_name);
    let count = config.broadcast_targets.len().max(1);
    let mut out: heapless::Vec<Target, 4> = heapless::Vec::new();

    for index in 0..count {
        let entry = config.broadcast_targets.get(index);
        let mut preset = lora.modem_preset;
        let mut use_preset = lora.use_preset;
        let mut region = RegionCode::Unset;
        let mut channel_index = home.primary;
        let mut settings = None;
        if let Some(entry) = entry {
            if let Some(&target_preset) = entry.preset() {
                preset = target_preset;
                use_preset = true;
            }
            region = entry.region;
            // An unusable index skips the target: the primary would send
            // under another name and key.
            if let Some(&wanted) = entry.channel_index() {
                let Some(found) = (wanted < MAX_CHANNELS)
                    .then(|| channel(wanted as u8))
                    .flatten()
                    .filter(|found| !(found.name.is_empty() && found.psk.is_empty()))
                else {
                    continue;
                };
                channel_index = wanted as u8;
                settings = Some(found);
            }
        }
        let stored = settings
            .map(|settings| settings.name)
            .unwrap_or_else(|| primary_name.clone());
        let name = channel_name(&stored, preset, use_preset);
        let mut resolved = if region == RegionCode::Unset {
            lora.region
        } else {
            region
        };
        let runs = region_for(resolved, preset, use_preset);
        if let Some(runs) = runs {
            resolved = runs.code;
        }

        let mut probe = lora.clone();
        probe.use_preset = use_preset;
        probe.modem_preset = preset;
        probe.region = resolved;
        let pinned = entry
            .and_then(|entry| entry.frequency_slot().copied())
            .filter(|&slot| slot > 0);
        let home_radio =
            resolved == lora.region && preset == lora.modem_preset && use_preset == lora.use_preset;
        // A named frequency that does not exist is skipped, not replaced.
        if pinned.is_some_and(|slot| slot > frequency_slot_count(&probe)) {
            continue;
        }
        probe.channel_num = match pinned {
            Some(slot) => slot_u16(slot),
            None if home_radio => slot_u16(home_slot),
            None => 0,
        };
        let slot = resolve_frequency_slot(&probe, name);
        probe.channel_num = slot_u16(slot);
        probe.override_frequency = 0.0;

        let duplicate = out.iter().any(|sent| {
            sent.channel_index == channel_index
                && sent.lora.modem_preset == preset
                && sent.lora.use_preset == use_preset
                && sent.lora.region == resolved
                && u32::from(sent.lora.channel_num) == slot
        });
        if duplicate {
            continue;
        }
        let radio_differs = !home_radio || slot != home_slot;
        // C++ `beaconTxConfigInvalid`: never key up on a preset no region
        // runs, or unlicensed on a ham-only band.
        if radio_differs
            && (runs.is_none() || (region_info(resolved).profile.licensed_only && !home.licensed))
        {
            continue;
        }
        let _ = out.push(Target {
            channel_index,
            lora: probe,
            channel_name: heapless::String::try_from(name).unwrap_or_default(),
            radio_differs,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_proto::meshtastic::ModuleConfig_::MeshBeaconConfig_::BroadcastTarget;

    fn home_lora() -> LoRaConfig {
        LoRaConfig {
            region: RegionCode::Eu868,
            modem_preset: ModemPreset::LongFast,
            use_preset: true,
            ..LoRaConfig::default()
        }
    }

    fn primary(index: u8) -> Option<ChannelSettings> {
        (index == 0).then(|| ChannelSettings {
            psk: heapless::Vec::from_slice(&[1]).unwrap(),
            ..ChannelSettings::default()
        })
    }

    #[test]
    fn no_targets_is_the_home_radio_on_the_primary() {
        let lora = home_lora();
        let home = Home {
            lora: &lora,
            primary: 0,
            licensed: false,
        };
        let targets = targets(&MeshBeaconConfig::default(), &home, primary);
        assert_eq!(targets.len(), 1);
        assert!(!targets[0].radio_differs);
        assert_eq!(targets[0].channel_name.as_str(), "LongFast");
    }

    #[test]
    fn other_presets_get_their_own_radio_and_duplicates_go() {
        let lora = home_lora();
        let home = Home {
            lora: &lora,
            primary: 0,
            licensed: false,
        };
        let mut config = MeshBeaconConfig::default();
        let mut medium = BroadcastTarget::default();
        medium.set_preset(ModemPreset::MediumFast);
        let _ = config.broadcast_targets.push(medium);
        let _ = config.broadcast_targets.push(medium);
        // Explicitly the home region: the same as unset.
        let home_again = BroadcastTarget {
            region: RegionCode::Eu868,
            ..BroadcastTarget::default()
        };
        let _ = config.broadcast_targets.push(home_again);
        // A channel that does not exist: skipped.
        let mut missing = BroadcastTarget::default();
        missing.set_channel_index(3);
        let _ = config.broadcast_targets.push(missing);

        let targets = targets(&config, &home, primary);
        assert_eq!(targets.len(), 2);
        assert!(targets[0].radio_differs);
        assert_eq!(targets[0].lora.modem_preset, ModemPreset::MediumFast);
        assert_eq!(targets[0].channel_name.as_str(), "MediumFast");
        assert_eq!(
            u32::from(targets[0].lora.channel_num),
            resolve_frequency_slot(&targets[0].lora, "MediumFast")
        );
        assert!(!targets[1].radio_differs);
    }

    #[test]
    fn payloads_follow_the_split_flag() {
        let lora = home_lora();
        let mut config = MeshBeaconConfig::default();
        assert!(payloads(&config, &lora).is_empty());
        config.broadcast_message = heapless::String::try_from("hola").unwrap();
        let text_only = payloads(&config, &lora);
        assert_eq!(text_only.len(), 1);
        assert_eq!(text_only[0].portnum, PortNum::TextMessageApp);

        config.set_broadcast_offer_preset(ModemPreset::MediumFast);
        let combined = payloads(&config, &lora);
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].portnum, PortNum::MeshBeaconApp);
        let beacon = oximesh_mesh::payload::decode_mesh_beacon(&combined[0]).unwrap();
        assert_eq!(beacon.message.as_str(), "hola");
        assert_eq!(beacon.offer_preset(), Some(&ModemPreset::MediumFast));

        config.flags = FLAG_LEGACY_SPLIT;
        let split = payloads(&config, &lora);
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].portnum, PortNum::MeshBeaconApp);
        assert_eq!(split[1].portnum, PortNum::TextMessageApp);
    }

    #[test]
    fn sanitize_drops_what_cannot_exist() {
        let lora = home_lora();
        let mut config = MeshBeaconConfig {
            broadcast_interval_secs: 60,
            broadcast_offer_region: RegionCode(200),
            ..MeshBeaconConfig::default()
        };
        config.set_broadcast_offer_frequency_slot(0);
        let mut target = BroadcastTarget::default();
        target.set_frequency_slot(9999);
        target.region = RegionCode::Eu868;
        target.set_preset(ModemPreset::LongFast);
        let _ = config.broadcast_targets.push(target);
        sanitize(&mut config, &lora);
        assert_eq!(config.broadcast_interval_secs, MIN_INTERVAL_SECS);
        assert_eq!(config.broadcast_offer_region, RegionCode::Unset);
        assert!(config.broadcast_offer_frequency_slot().is_none());
        assert!(config.broadcast_targets[0].frequency_slot().is_none());
        assert!(config.broadcast_targets[0].preset().is_some());
    }
}
