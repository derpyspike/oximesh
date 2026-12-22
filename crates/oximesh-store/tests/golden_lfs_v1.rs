// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The littlefs v1 reader on a filesystem image captured from a C++ Nexus
//! nRF52 board (with the `fs-dump` build).
//!
//! Real images hold keys and BLE bonds, so they never live in the
//! repository. Set `OXIMESH_GOLDEN_V1_IMAGE` to the 28 KiB InternalFS image and
//! `OXIMESH_GOLDEN_V1_LISTING` to the C library's listing of it (`path size
//! crc32` per line); without them the test does nothing.

use oximesh_store::lfs_v1::read_files;

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

#[test]
fn reads_a_cpp_nrf_filesystem_like_the_c_library() {
    let (Some(image), Some(listing)) = (
        std::env::var_os("OXIMESH_GOLDEN_V1_IMAGE"),
        std::env::var_os("OXIMESH_GOLDEN_V1_LISTING"),
    ) else {
        println!("OXIMESH_GOLDEN_V1_IMAGE / _LISTING not set, skipping");
        return;
    };
    let image = std::fs::read(image).expect("image");
    let mut ours: Vec<String> = read_files(&image, 128)
        .expect("C++ image reads")
        .iter()
        .map(|file| {
            format!(
                "{} {} {:08x}",
                file.path,
                file.data.len(),
                crc32(&file.data)
            )
        })
        .collect();
    let mut expected: Vec<String> = std::fs::read_to_string(listing)
        .expect("listing")
        .lines()
        .map(str::to_owned)
        .collect();
    ours.sort();
    expected.sort();
    for line in &ours {
        println!("{line}");
    }
    assert_eq!(ours, expected);
}

/// The C++ files plus the files OxiMesh adds itself must fit OxiMesh's nRF
/// layout.
#[test]
fn a_cpp_nrf_filesystem_fits_oximesh_after_migration() {
    use littlefs_rust::{Filesystem, MemoryBlockDevice};
    use oximesh_store::lfs::write_verified;
    use oximesh_store::nrf_migration::{previous_files, write_files, LAYOUT};

    let Some(image) = std::env::var_os("OXIMESH_GOLDEN_V1_IMAGE") else {
        println!("OXIMESH_GOLDEN_V1_IMAGE not set, skipping");
        return;
    };
    let image = std::fs::read(image).expect("image");
    let (_, files) = previous_files(&image).expect("reads").expect("v1 image");
    let mut device = MemoryBlockDevice::new_erased(LAYOUT).expect("device");
    Filesystem::format_device(&mut device).expect("format");
    let mut fs = Filesystem::mount_device_mut(device).expect("mount");
    write_files(&mut fs, &files).expect("C++ files fit");
    for file in &files {
        println!("migrated {} ({} B)", file.path, file.data.len());
    }
    // OxiMesh's own files, at their largest realistic sizes.
    for (path, len) in [
        ("/prefs/nexus_state.bin", 600),
        ("/prefs/ble_bonds.bin", 600),
        ("/prefs/cannedConf.proto", 203),
        ("/prefs/ringtone.proto", 233),
        ("/prefs/uiconfig.proto", 64),
    ] {
        write_verified(&mut fs, path, &vec![0x5a; len]).unwrap_or_else(|e| panic!("{path}: {e:?}"));
    }
    println!(
        "used blocks: {:?}",
        fs.used_blocks().map(|b| b.iter().filter(|u| **u).count())
    );
}
