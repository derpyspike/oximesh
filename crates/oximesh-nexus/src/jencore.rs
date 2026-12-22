// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! JenCore (OxiCore) settings in the Nexus vault, laid out as C++ saves
//! them: `jen_config` (v71), `jen_regions` (v72), `jen_advert` (v74) and
//! `jen_flood` (v75). The vault in RAM is the live copy; `SAVE` writes it.

use oximesh_meshcore::repeater::{Config, Regions, REGION_NAME_LEN};
use oximesh_store::nexus_vault::{fields, NexusVault};

const ENABLED: usize = 4;
const RELAY: usize = 5;
const PATH_HASH: usize = 6;
/// C++ `reserved`: `JC ADVTYPE` in the low bits (0 = by the role), and
/// [`ADVERT_TAG_OFF`].
const ADVERT_TYPE: usize = 7;
/// `JC ADVTAG OFF`. The set bit is "off", so a vault from before the tag
/// has it on.
const ADVERT_TAG_OFF: u8 = 0x80;
/// `JC BRIDGE ON`: clear means off, so a vault from before it has the
/// bridge off (Jenny, 2026-12-20).
const BRIDGE_ON: u8 = 0x40;

/// The relay settings.
pub fn config(vault: &NexusVault) -> Config {
    let jen = vault.bytes(fields::JEN_CONFIG);
    let flood = vault.bytes(fields::JEN_FLOOD);
    let advert = vault.bytes(fields::JEN_ADVERT);
    let mut config = Config {
        enabled: jen[ENABLED] != 0,
        relay: jen[RELAY] != 0,
        ..Config::default()
    };
    config.set_path_hash_size(jen[PATH_HASH]);
    config.set_advert_type(jen[ADVERT_TYPE] & !(ADVERT_TAG_OFF | BRIDGE_ON));
    config.advert_tag = jen[ADVERT_TYPE] & ADVERT_TAG_OFF == 0;
    config.bridge = jen[ADVERT_TYPE] & BRIDGE_ON != 0;
    config.set_flood_limits(flood[0], flood[1], flood[2]);
    config.set_advert_intervals(
        u16::from_le_bytes([advert[0], advert[1]]),
        u16::from_le_bytes([advert[2], advert[3]]),
    );
    config
}

/// Stores `config` (the fields `SAVE` writes).
pub fn set_config(vault: &mut NexusVault, config: &Config) {
    let mut jen = [0u8; 8];
    jen.copy_from_slice(vault.bytes(fields::JEN_CONFIG));
    jen[ENABLED] = u8::from(config.enabled);
    jen[RELAY] = u8::from(config.relay);
    jen[PATH_HASH] = config.path_hash_size;
    jen[ADVERT_TYPE] = config.advert_type
        | if config.advert_tag { 0 } else { ADVERT_TAG_OFF }
        | if config.bridge { BRIDGE_ON } else { 0 };
    vault.set_bytes(fields::JEN_CONFIG, &jen);
    let mut flood = [0u8; 4];
    flood.copy_from_slice(vault.bytes(fields::JEN_FLOOD));
    flood[..3].copy_from_slice(&[
        config.flood_max,
        config.flood_max_unscoped,
        config.flood_max_advert,
    ]);
    vault.set_bytes(fields::JEN_FLOOD, &flood);
    let mut advert = [0u8; 4];
    advert[..2].copy_from_slice(&config.advert_local_min.to_le_bytes());
    advert[2..].copy_from_slice(&config.advert_flood_min.to_le_bytes());
    vault.set_bytes(fields::JEN_ADVERT, &advert);
}

/// Changes the relay settings in place.
pub fn update(vault: &mut NexusVault, change: impl FnOnce(&mut Config)) {
    let mut current = config(vault);
    change(&mut current);
    set_config(vault, &current);
}

/// The region list (C++ load: names, then home, then allow-unscoped).
pub fn regions(vault: &NexusVault) -> Regions {
    let bytes = vault.bytes(fields::JEN_REGIONS);
    let mut regions = Regions::new();
    let count = usize::from(bytes[0].min(4));
    let mut home = None;
    for i in 0..count {
        let name = &bytes[4 + i * 24..4 + (i + 1) * 24];
        let len = name.iter().position(|&b| b == 0).unwrap_or(24);
        let Ok(name) = core::str::from_utf8(&name[..len]) else {
            continue;
        };
        if regions.add(name) && usize::from(bytes[1]) == i {
            home = Some(i);
        }
    }
    if let Some(home) = home {
        let name: heapless::String<REGION_NAME_LEN> = regions
            .names()
            .nth(home)
            .and_then(|name| heapless::String::try_from(name).ok())
            .unwrap_or_default();
        regions.set_home(&name);
    }
    regions.allow_unscoped = bytes[2] != 0;
    regions
}

/// Stores the region list.
pub fn set_regions(vault: &mut NexusVault, regions: &Regions) {
    let mut bytes = [0u8; 100];
    bytes[0] = regions.count();
    bytes[1] = regions.home();
    bytes[2] = u8::from(regions.allow_unscoped);
    for (i, name) in regions.names().enumerate() {
        let len = name.len().min(23);
        bytes[4 + i * 24..4 + i * 24 + len].copy_from_slice(&name.as_bytes()[..len]);
    }
    vault.set_bytes(fields::JEN_REGIONS, &bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_round_trip() {
        let mut vault = NexusVault::default();
        let defaults = config(&vault);
        assert_eq!(defaults, Config::default());
        update(&mut vault, |config| {
            config.enabled = true;
            config.set_path_hash_size(1);
            config.set_flood_limits(10, 20, 3);
            config.set_advert_intervals(60, 720);
        });
        let stored = config(&vault);
        assert!(stored.enabled && stored.relay);
        assert_eq!(
            (
                stored.path_hash_size,
                stored.flood_max,
                stored.flood_max_advert
            ),
            (1, 10, 3)
        );
        assert_eq!(
            (stored.advert_local_min, stored.advert_flood_min),
            (60, 720)
        );
        // The bridge has its own bit next to ADVTYPE and ADVTAG.
        assert!(!stored.bridge);
        update(&mut vault, |config| {
            config.bridge = true;
            config.set_advert_type(oximesh_meshcore::repeater::ADV_TYPE_REPEATER);
            config.advert_tag = false;
        });
        let stored = config(&vault);
        assert!(stored.bridge && !stored.advert_tag);
        assert_eq!(
            stored.advert_type,
            oximesh_meshcore::repeater::ADV_TYPE_REPEATER
        );
        update(&mut vault, |config| config.bridge = false);
        let stored = config(&vault);
        assert!(!stored.bridge && !stored.advert_tag);
        assert_eq!(
            stored.advert_type,
            oximesh_meshcore::repeater::ADV_TYPE_REPEATER
        );
        // jen_config bytes 0-3 (RNode) are left alone.
        assert_eq!(&vault.bytes(fields::JEN_CONFIG)[..4], &[0, 1, 1, 5]);

        let mut regions = Regions::new();
        regions.add("madrid");
        regions.add("es-west");
        regions.set_home("es-west");
        regions.allow_unscoped = false;
        set_regions(&mut vault, &regions);
        assert_eq!(super::regions(&vault), regions);
    }
}
