// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Who may run Nexus commands over the air, as C++: trusted signatures
//! (admin keys, `SKEY` slots, build-time master keys), DM commands from
//! trusted keys, the replay ring and the auto-favourites.

use core::cell::RefCell;

use critical_section::Mutex;
use heapless::{String, Vec};
use oximesh_mesh::PacketHeader;
use oximesh_nexus::security::{bit, parse_master_key, ReplayRing};
use oximesh_proto::meshtastic::Data;
use oximesh_store::nexus_vault::fields;

use crate::state;

static REPLAY: Mutex<RefCell<ReplayRing>> = Mutex::new(RefCell::new(ReplayRing::new()));

/// The vault's security bitmask.
pub fn mask() -> u32 {
    state::with_nexus_vault(|vault| vault.u32(fields::NEXUS_SECURITY_BITMASK))
}

/// Build-time master keys (C++ `-DNEXUS_MASTER_KEY_1..4`), in slot order,
/// empty slots left out. Never logged.
pub fn master_keys() -> Vec<[u8; 32], 4> {
    let mut keys = Vec::new();
    for text in [
        option_env!("OXIMESH_NEXUS_MASTER_KEY_1"),
        option_env!("OXIMESH_NEXUS_MASTER_KEY_2"),
        option_env!("OXIMESH_NEXUS_MASTER_KEY_3"),
        option_env!("OXIMESH_NEXUS_MASTER_KEY_4"),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(key) = parse_master_key(text) {
            let _ = keys.push(key);
        }
    }
    keys
}

/// The `SKEY` slots that hold a key, with their slot number.
fn secondary_keys() -> Vec<(usize, [u8; 32]), 4> {
    state::with_nexus_vault(|vault| {
        let bytes = vault.bytes(fields::SECONDARY_KEYS);
        let mut keys = Vec::new();
        for slot in 0..4 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes[slot * 32..slot * 32 + 32]);
            if key != [0; 32] {
                let _ = keys.push((slot, key));
            }
        }
        keys
    })
}

fn admin_keys() -> Vec<[u8; 32], 3> {
    let mut keys = Vec::new();
    if let Some(security) = state::config().security() {
        for key in security.admin_key.iter() {
            if let Ok(key) = <[u8; 32]>::try_from(key.as_slice()) {
                let _ = keys.push(key);
            }
        }
    }
    keys
}

/// C++ `verifyTrustedSignature`: the trusted key the packet's signature
/// verifies against (`A0`-`A2`, `S0`-`S3`, `M1`-`M4`), if any.
pub fn trusted_signer(header: &PacketHeader, data: &Data) -> Option<String<4>> {
    if data.xeddsa_signature.len() != oximesh_crypto::XEDDSA_SIGNATURE_LEN {
        return None;
    }
    let verifies = |key: &[u8; 32]| {
        oximesh_mesh::payload::verify_data_signature(
            data,
            key,
            header.from.as_u32(),
            header.id.as_u32(),
            header.to.as_u32(),
        )
    };
    let label = |kind: char, number: usize| {
        let mut text = String::new();
        let _ = core::fmt::Write::write_fmt(&mut text, format_args!("{kind}{number}"));
        text
    };
    for (index, key) in admin_keys().iter().enumerate() {
        if verifies(key) {
            return Some(label('A', index));
        }
    }
    for (slot, key) in secondary_keys() {
        if verifies(&key) {
            return Some(label('S', slot));
        }
    }
    for (index, key) in master_keys().iter().enumerate() {
        if verifies(key) {
            return Some(label('M', index + 1));
        }
    }
    None
}

/// True when an admin, `SKEY` or master key signed the update manifest.
#[cfg(feature = "radio-ota")]
pub fn signed_by_trusted_key(manifest: &oximesh_ota::Manifest) -> bool {
    admin_keys().iter().any(|key| manifest.signed_by(key))
        || secondary_keys()
            .iter()
            .any(|(_, key)| manifest.signed_by(key))
        || master_keys().iter().any(|key| manifest.signed_by(key))
}

/// C++ `isAuthorizedAdmin`: an admin, master or `SKEY` key.
pub fn is_authorized_admin(key: &[u8; 32]) -> bool {
    admin_keys().contains(key)
        || master_keys().contains(key)
        || secondary_keys()
            .iter()
            .any(|(_, secondary)| secondary == key)
}

/// True when the command packet id was seen (and remembers it).
pub fn replayed(id: u32) -> bool {
    critical_section::with(|cs| REPLAY.borrow(cs).borrow_mut().check(id))
}

/// Ids in the replay ring.
pub fn replay_count() -> usize {
    critical_section::with(|cs| REPLAY.borrow(cs).borrow().len())
}

/// C++ AUTO_FAV_NEXUS / AUTO_FAV_TRUSTED / AUTO_FAV_EXTRA for a decoded
/// packet from another node.
pub fn auto_favourite(header: &PacketHeader, data: &Data, channel: Option<usize>) {
    let from = header.from.as_u32();
    if data.portnum.0 == 0 || from == 0 || from == state::our_num() {
        return;
    }
    let Some(channel) = channel else {
        return;
    };
    let mask = mask();
    if state::is_nexus_channel(channel) && !state::is_favorite(from) {
        if mask & bit::AUTO_FAV_NEXUS != 0 {
            let _ = state::set_node_favorite(from, true);
            state::log(format_args!("nexus: AUTO_FAV_NEXUS fav'd !{from:08x}"));
        }
        if mask & bit::AUTO_FAV_TRUSTED != 0 && !state::is_favorite(from) {
            if let Some(signer) = trusted_signer(header, data) {
                let _ = state::set_node_favorite(from, true);
                state::log(format_args!(
                    "nexus: AUTO_FAV_TRUSTED fav'd !{from:08x} ({signer})"
                ));
            }
        }
    }
    let extra = (mask & bit::AUTO_FAV_EXTRA_CH_MASK) >> bit::AUTO_FAV_EXTRA_CH_SHIFT;
    if mask & bit::AUTO_FAV_EXTRA != 0 && channel == extra as usize && !state::is_favorite(from) {
        let _ = state::set_node_favorite(from, true);
        state::log(format_args!(
            "nexus: AUTO_FAV_EXTRA fav'd !{from:08x} on channel {extra}"
        ));
    }
}

#[cfg(test)]
mod tests {
    use oximesh_mesh::{ChannelHash, HopLimit, HopStart, NodeNum, PacketHeader, PacketId};
    use oximesh_proto::meshtastic::Data;
    use oximesh_store::nexus_vault::fields;

    use super::{is_authorized_admin, trusted_signer};
    use crate::state;

    fn set_skey(slot: usize, key: [u8; 32]) {
        state::with_nexus_vault(|vault| {
            let mut keys = [0u8; 128];
            keys.copy_from_slice(vault.bytes(fields::SECONDARY_KEYS));
            keys[slot * 32..slot * 32 + 32].copy_from_slice(&key);
            vault.set_bytes(fields::SECONDARY_KEYS, &keys);
        });
    }

    #[test]
    fn signature_by_an_skey_is_trusted() {
        let identity = oximesh_crypto::PkiIdentity::from_private([0x42; 32]);
        let header = PacketHeader {
            to: NodeNum::BROADCAST,
            from: NodeNum::from_u32(0x1111_2222),
            id: PacketId::from_u32(0x3333),
            hop_limit: HopLimit::new(3).unwrap(),
            hop_start: HopStart::new(3).unwrap(),
            channel: ChannelHash::from_u8(8),
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        };
        let mut data = Data::default();
        oximesh_mesh::payload::encode_text(b"/nexus UPTIME", &mut data).unwrap();
        assert!(oximesh_mesh::payload::sign_data(
            &mut data,
            &identity,
            0x1111_2222,
            0x3333,
            u32::MAX,
            [7; 32],
        ));
        // Slot 3 (S3), so other tests' vault use is not in the way.
        assert_eq!(trusted_signer(&header, &data), None);
        assert!(!is_authorized_admin(identity.public_key()));
        set_skey(3, *identity.public_key());
        assert_eq!(trusted_signer(&header, &data).as_deref(), Some("S3"));
        assert!(is_authorized_admin(identity.public_key()));
        // Another packet id: the signature no longer fits it.
        let other = PacketHeader {
            id: PacketId::from_u32(0x4444),
            ..header
        };
        assert_eq!(trusted_signer(&other, &data), None);
        set_skey(3, [0; 32]);
        assert_eq!(trusted_signer(&header, &data), None);
    }
}
