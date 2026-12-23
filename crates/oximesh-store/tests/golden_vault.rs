// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Reads a `/nexus.bin` captured from a C++ Nexus board.
//!
//! Real vaults hold keys, so they never live in the repository. Point
//! `OXIMESH_GOLDEN_FILES` at an extracted filesystem root (the directory that
//! holds `nexus.bin`) to run this; without it the test does nothing.

use oximesh_store::nexus_vault::{fields, NexusVault, FILE_LEN};

#[test]
fn cpp_vault_loads_and_saves_byte_identical() {
    let Some(root) = std::env::var_os("OXIMESH_GOLDEN_FILES") else {
        println!("OXIMESH_GOLDEN_FILES not set, skipping");
        return;
    };
    let file = std::fs::read(std::path::Path::new(&root).join("nexus.bin")).expect("nexus.bin");
    let vault = NexusVault::decode(&file).expect("C++ vault decodes");
    println!(
        "nexus.bin: v{}, {} B, broadcast_delay_max_s={}",
        vault.version(),
        file.len(),
        vault.u16(fields::BROADCAST_DELAY_MAX_S)
    );
    if vault.version() == 77 {
        assert_eq!(file.len(), FILE_LEN - 16);
        assert_eq!(
            vault.encode().as_slice(),
            file.as_slice(),
            "save must not change a v77 vault"
        );
    } else {
        // An older vault: saving upgrades it to v77 and keeps every byte it
        // had (the version aside); the per-SF overrides start unset.
        let saved = vault.encode();
        let payload = file.len() - 4;
        assert_eq!(&saved[..4], &file[..4]);
        assert_eq!(&saved[8..payload], &file[8..payload]);
        assert_eq!(saved[4], 77);
        assert_eq!(
            NexusVault::decode(&saved).unwrap().bytes(fields::SF_RELAY),
            &[0xFF; 16]
        );
    }
}

/// A vault a freshly flashed C++ board saved, before any Nexus command
/// changed it, must equal OxiMesh's new-vault defaults byte for byte. Set
/// `OXIMESH_GOLDEN_DEFAULT_VAULT` to such a `nexus.bin`.
#[test]
fn new_vaults_match_the_cpp_defaults() {
    let Some(path) = std::env::var_os("OXIMESH_GOLDEN_DEFAULT_VAULT") else {
        println!("OXIMESH_GOLDEN_DEFAULT_VAULT not set, skipping");
        return;
    };
    let file = std::fs::read(path).expect("nexus.bin");
    // A v75 default (Nexus 2.8.202) is compared as C++ 2.8.301 would save
    // it: loaded and saved again as v77.
    let file = NexusVault::decode(&file)
        .expect("C++ vault decodes")
        .encode();
    let defaults = NexusVault::default().encode();
    let differing: Vec<usize> = (0..file.len())
        .filter(|&i| file[i] != defaults[i])
        .collect();
    assert!(differing.is_empty(), "bytes differ at {differing:?}");
}
