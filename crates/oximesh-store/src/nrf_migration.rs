// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The nRF52 filesystem layout, and moving older layouts into it.
//!
//! OxiMesh uses the region C++ Nexus uses (the Adafruit InternalFS, 28 KiB
//! at `0xED000`) with the same 128-byte blocks, but littlefs v2 instead of
//! v1. Two older layouts can be found there on first boot:
//!
//! - **C++ Nexus:** littlefs v1, 128-byte blocks. One-way migration (decided
//!   2026-11-27): C++ flashed back afterwards formats the region.
//! - **OxiMesh before 2026-11-27:** littlefs v2, 4 KiB blocks. Too small once
//!   the C++ files are added, so it moves to the 128-byte layout too.
//!
//! [`previous_files`] reads the files of whichever is there while it is still
//! intact; the caller then formats the region and calls [`write_files`].
//! The files exist only in RAM between the two steps.

use alloc::vec::Vec;

use littlefs_rust::{BlockDevice, Config, Error, Filesystem, FilesystemMut};

use crate::lfs::{read_all_files, write_verified, SliceDevice, StoredFile, WriteError};
use crate::lfs_v1::{self, V1Error};

/// The OxiMesh nRF52 filesystem: 224 blocks of 128 bytes, as C++.
pub const LAYOUT: Config = Config {
    block_size: 128,
    block_count: 224,
};

/// OxiMesh's layout before 2026-11-27: 7 blocks of 4 KiB.
const OLD_OXIMESH_LAYOUT: Config = Config {
    block_size: 4096,
    block_count: 7,
};

/// Not migrated from C++: `/adafruit/` is the Adafruit Bluefruit BLE bond
/// store, in a format OxiMesh's S140 stack does not use. Phones pair again.
const SKIPPED_FROM_CPP: &[&str] = &["/adafruit/"];

/// Which older layout the files came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// C++ Nexus, littlefs v1.
    Cpp,
    /// OxiMesh with 4 KiB blocks.
    OldOxiMesh,
}

/// Why the previous files could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrationError {
    /// The C++ v1 image is damaged.
    V1(V1Error),
    /// The old OxiMesh v2 image mounted but a file could not be read.
    V2(Error),
}

/// The files of an older layout in `region`, or `None` when it holds
/// neither (blank or unknown: nothing to keep).
pub fn previous_files(region: &[u8]) -> Result<Option<(Source, Vec<StoredFile>)>, MigrationError> {
    let old = SliceDevice {
        bytes: region,
        config: OLD_OXIMESH_LAYOUT,
    };
    if let Ok(fs) = Filesystem::mount_device(&old) {
        let files = read_all_files(&fs).map_err(MigrationError::V2)?;
        return Ok(Some((Source::OldOxiMesh, files)));
    }
    if lfs_v1::is_v1(region, LAYOUT.block_size) {
        let mut files =
            lfs_v1::read_files(region, LAYOUT.block_size).map_err(MigrationError::V1)?;
        files.retain(|file| {
            !SKIPPED_FROM_CPP
                .iter()
                .any(|dir| file.path.starts_with(dir))
        });
        return Ok(Some((Source::Cpp, files)));
    }
    Ok(None)
}

/// What to do with a region the current layout cannot mount.
#[derive(Debug)]
pub enum Recovery {
    /// All erased (a new chip, or one wiped on purpose): format it.
    Format,
    /// An older layout: copy its files out, format, write them back.
    Migrate(Source, Vec<StoredFile>),
    /// Something we cannot read: leave every byte as it is. The node runs on
    /// RAM defaults and reports it, so the data can still be backed up.
    Keep(KeepReason),
}

/// Why a region is left alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepReason {
    /// Not erased and no layout we know (e.g. a damaged OxiMesh image).
    Unknown,
    /// An older layout whose files could not be read.
    Damaged(MigrationError),
}

/// Decides how to recover a region that failed to mount. Formatting is only
/// ever chosen for an erased region: a failed mount never wipes data.
pub fn mount_recovery(region: &[u8]) -> Recovery {
    if region.iter().all(|&byte| byte == 0xFF) {
        return Recovery::Format;
    }
    match previous_files(region) {
        Ok(Some((source, files))) => Recovery::Migrate(source, files),
        Ok(None) => Recovery::Keep(KeepReason::Unknown),
        Err(error) => Recovery::Keep(KeepReason::Damaged(error)),
    }
}

/// The files holding the node's keys and identity, written back first so a
/// power cut during the copy loses them last (review LOW-3h).
const KEYS_FIRST: [&str; 3] = [
    "/prefs/config.proto",
    "/prefs/channels.proto",
    "/prefs/meshcore_identity.bin",
];

/// Writes migrated files into a freshly formatted filesystem, creating their
/// directories: the KEYS_FIRST files first, the rest in their order. Every
/// write is read back.
pub fn write_files<D: BlockDevice + 'static>(
    fs: &mut FilesystemMut<D>,
    files: &[StoredFile],
) -> Result<(), WriteError> {
    let keys = |file: &&StoredFile| KEYS_FIRST.contains(&file.path.as_str());
    let first = files.iter().filter(keys);
    let rest = files.iter().filter(|file| !keys(file));
    for file in first.chain(rest) {
        // Create each parent directory, e.g. "/prefs" for "/prefs/x.proto".
        for (index, _) in file.path.match_indices('/').skip(1) {
            match fs.create_dir(&file.path[..index]) {
                Ok(()) | Err(Error::AlreadyExists) => {}
                Err(error) => return Err(error.into()),
            }
        }
        write_verified(fs, &file.path, &file.data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use littlefs_rust::MemoryBlockDevice;

    use super::*;

    const CPP_IMAGE: &[u8] = include_bytes!("../../../tests/vectors/prefs/lfs-v1-synthetic.bin");

    fn formatted(config: Config) -> FilesystemMut<MemoryBlockDevice> {
        let mut device = MemoryBlockDevice::new_erased(config).expect("device");
        Filesystem::format_device(&mut device).expect("format");
        Filesystem::mount_device_mut(device).expect("mount")
    }

    #[test]
    fn a_cpp_image_moves_into_the_new_layout_unchanged() {
        let (source, files) = previous_files(CPP_IMAGE).unwrap().expect("v1 image");
        assert_eq!(source, Source::Cpp);
        let mut fs = formatted(LAYOUT);
        write_files(&mut fs, &files).unwrap();
        for file in &files {
            assert_eq!(
                fs.read_file(&file.path).unwrap(),
                file.data,
                "{}",
                file.path
            );
        }
    }

    #[test]
    fn an_old_oximesh_image_moves_into_the_new_layout() {
        let mut old = formatted(OLD_OXIMESH_LAYOUT);
        old.create_dir("/prefs").unwrap();
        old.write_file("/prefs/config.proto", b"config").unwrap();
        old.write_file("/prefs/ble_bonds.bin", &[7; 300]).unwrap();
        old.sync().unwrap();
        let device = old.into_device();

        let (source, files) = previous_files(device.as_bytes())
            .unwrap()
            .expect("old layout");
        assert_eq!(source, Source::OldOxiMesh);
        assert_eq!(files.len(), 2);
        let mut fs = formatted(LAYOUT);
        write_files(&mut fs, &files).unwrap();
        assert_eq!(fs.read_file("/prefs/ble_bonds.bin").unwrap(), [7; 300]);
    }

    /// Review LOW-3h: the keys are back before anything else is tried, so
    /// a copy cut short (here: a write that fails) still has them.
    #[test]
    fn the_key_files_are_written_back_first() {
        let file = |path: &str, data: &[u8]| StoredFile {
            path: path.try_into().unwrap(),
            data: data.to_vec(),
        };
        let files = [
            file("/a.bin/nodes.proto", b"nodes"),
            file("/prefs/channels.proto", b"psk"),
            file("/prefs/config.proto", b"key"),
        ];
        let mut fs = formatted(LAYOUT);
        // "/a.bin" is a file, so the first file in the list cannot be written.
        fs.write_file("/a.bin", b"x").unwrap();
        assert!(write_files(&mut fs, &files).is_err());
        assert_eq!(fs.read_file("/prefs/config.proto").unwrap(), b"key");
        assert_eq!(fs.read_file("/prefs/channels.proto").unwrap(), b"psk");
    }

    #[test]
    fn a_blank_region_has_nothing_to_keep() {
        assert_eq!(previous_files(&[0xff; 28 * 1024]), Ok(None));
    }

    #[test]
    fn only_an_erased_region_is_ever_formatted() {
        assert!(matches!(mount_recovery(&[0xFF; 4096]), Recovery::Format));
        // A C++ image migrates.
        assert!(matches!(
            mount_recovery(CPP_IMAGE),
            Recovery::Migrate(Source::Cpp, _)
        ));
        // Anything else is kept byte for byte: one stray byte or garbage.
        let mut one = [0xFF; 4096];
        one[100] = 0x00;
        assert!(matches!(
            mount_recovery(&one),
            Recovery::Keep(KeepReason::Unknown)
        ));
        let garbage: std::vec::Vec<u8> = (0..8192u32).map(|i| (i * 7 + 3) as u8).collect();
        assert!(matches!(mount_recovery(&garbage), Recovery::Keep(_)));
        // A C++ image with one superblock copy damaged still migrates
        // (littlefs v1 keeps two).
        let mut damaged = CPP_IMAGE.to_vec();
        for byte in damaged.iter_mut().take(64) {
            *byte ^= 0x5A;
        }
        assert!(matches!(
            mount_recovery(&damaged),
            Recovery::Migrate(Source::Cpp, _)
        ));
    }
}
