// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The littlefs v1 reader against an image made by the C library.
//!
//! `tests/vectors/prefs/lfs-v1-synthetic.bin` was written by littlefs v1.7
//! (the Adafruit nRF52 copy C++ Nexus uses) with the InternalFS geometry:
//! 128-byte blocks, 224 blocks. `lfs-v1-make-image.c` builds it and prints
//! the `.expected` listing (path, size, CRC-32 of the contents).

use oximesh_store::lfs_v1::{is_v1, read_files};

const IMAGE: &[u8] = include_bytes!("../../../tests/vectors/prefs/lfs-v1-synthetic.bin");
const EXPECTED: &str = include_str!("../../../tests/vectors/prefs/lfs-v1-synthetic.expected");
const BLOCK_SIZE: usize = 128;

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
fn reads_the_same_files_as_the_c_library() {
    assert!(is_v1(IMAGE, BLOCK_SIZE));
    let mut ours: Vec<String> = read_files(IMAGE, BLOCK_SIZE)
        .expect("image reads")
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
    let mut expected: Vec<String> = EXPECTED.lines().map(str::to_owned).collect();
    ours.sort();
    expected.sort();
    assert_eq!(ours, expected);
}

#[test]
fn a_v2_or_blank_image_is_not_v1() {
    assert!(!is_v1(&[0xff; 28 * 1024], BLOCK_SIZE));
    assert!(!is_v1(&[0; 28 * 1024], BLOCK_SIZE));
}
