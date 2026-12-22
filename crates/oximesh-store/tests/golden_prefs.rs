// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Round-trips `/prefs` files captured from a C++ Nexus board.
//!
//! Real dumps hold private keys, so they never live in the repository. Point
//! `OXIMESH_GOLDEN_PREFS` at an extracted `/prefs` directory to run this;
//! without it the test does nothing.
//!
//! Set `OXIMESH_GOLDEN_OUT` to a directory to also get the re-encoded copy of
//! every file that differs.
//!
//! Every file must decode, and re-encoding it must keep every byte of data:
//! either the same bytes, or the same length and the same decoded message.
//! nanopb and micropb order a few fields differently, which protobuf readers
//! ignore; a field OxiMesh does not know would be dropped and show up as a
//! shorter file.

use std::path::{Path, PathBuf};

use heapless::Vec;
use oximesh_proto::meshtastic::{
    ChannelFile, DeviceState, LocalConfig, LocalModuleConfig, NodeDatabase,
};
use oximesh_store::prefs;

const MAX_FILE: usize = 32 * 1024;

fn golden_dir() -> Option<PathBuf> {
    std::env::var_os("OXIMESH_GOLDEN_PREFS").map(PathBuf::from)
}

/// Decodes and re-encodes one file; returns a description of any difference.
fn round_trip<M: Default + PartialEq>(
    dir: &Path,
    name: &str,
    decode: fn(&[u8], &mut M) -> Result<(), prefs::PrefsDecodeError>,
    encode: fn(&M, Vec<u8, MAX_FILE>) -> Result<Vec<u8, MAX_FILE>, ()>,
) -> Option<String> {
    let path = dir.join(name);
    let Ok(original) = std::fs::read(&path) else {
        return Some(format!("{name}: missing"));
    };
    let mut message = Box::<M>::default();
    if let Err(error) = decode(&original, &mut message) {
        return Some(format!("{name}: decode failed: {error:?}"));
    }
    let encoded = encode(&message, Vec::new()).expect("re-encoded file fits");
    if encoded.as_slice() == original.as_slice() {
        println!("{name}: {} B round-trip identical", original.len());
        return None;
    }
    let mut again = Box::<M>::default();
    if encoded.len() == original.len() && decode(&encoded, &mut again).is_ok() && *again == *message
    {
        println!(
            "{name}: {} B round-trip complete (field order differs)",
            original.len()
        );
        return None;
    }
    if let Some(out) = std::env::var_os("OXIMESH_GOLDEN_OUT") {
        std::fs::write(PathBuf::from(out).join(name), encoded.as_slice())
            .expect("write diagnostic copy");
    }
    let first = original
        .iter()
        .zip(encoded.iter())
        .position(|(a, b)| a != b)
        .unwrap_or(original.len().min(encoded.len()));
    Some(format!(
        "{name}: re-encoded {} B vs original {} B, first difference at byte {first}",
        encoded.len(),
        original.len()
    ))
}

#[test]
fn cpp_prefs_files_round_trip_unchanged() {
    let Some(dir) = golden_dir() else {
        println!("OXIMESH_GOLDEN_PREFS not set, skipping");
        return;
    };
    let failures: std::vec::Vec<String> = [
        round_trip::<LocalConfig>(&dir, "config.proto", prefs::decode_config, |m, w| {
            prefs::encode_config(m, w).map_err(|_| ())
        }),
        round_trip::<ChannelFile>(&dir, "channels.proto", prefs::decode_channels, |m, w| {
            prefs::encode_channels(m, w).map_err(|_| ())
        }),
        round_trip::<LocalModuleConfig>(
            &dir,
            "module.proto",
            prefs::decode_module_config,
            |m, w| prefs::encode_module_config(m, w).map_err(|_| ()),
        ),
        round_trip::<DeviceState>(&dir, "device.proto", prefs::decode_device_state, |m, w| {
            prefs::encode_device_state(m, w).map_err(|_| ())
        }),
        round_trip::<NodeDatabase>(&dir, "nodes.proto", prefs::decode_nodes, |m, w| {
            prefs::encode_nodes(m, w).map_err(|_| ())
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}
