// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Read-only reader for littlefs v1, the format C++ Nexus uses on nRF52.
//!
//! The Adafruit nRF52 core ships littlefs v1.7 (disk version 1.1) with
//! 4 KiB blocks. OxiMesh uses littlefs v2, which cannot mount a v1 image, so
//! migration reads every file with this module and writes it into a fresh v2
//! filesystem. Reading only, so a bug here can never damage the C++ data.
//!
//! The algorithms follow `lfs.c` v1.7: `lfs_dir_fetch` (newest valid block
//! of a pair), `lfs_dir_next` (entries, continued across `tail`),
//! `lfs_dir_read` (moved entries) and `lfs_ctz_find` (file skip-lists).

use alloc::vec::Vec;

use heapless::String;

use crate::lfs::StoredFile;
use crate::MAX_PATH_LEN;

const TYPE_REG: u8 = 0x11;
const TYPE_DIR: u8 = 0x22;
const TYPE_SUPERBLOCK: u8 = 0x2e;
/// Set on an entry while a rename is in progress.
const MOVED: u8 = 0x80;
/// Set in a directory's size when its entries continue in `tail`.
const CONTINUED: u32 = 0x8000_0000;
/// rev, size and tail[2].
const DIR_HEADER: usize = 16;
/// type, elen, alen, nlen.
const ENTRY_HEADER: usize = 4;
const DISK_VERSION_MAJOR: u32 = 1;
const DISK_VERSION_MINOR: u32 = 1;

/// Why an image could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V1Error {
    /// No valid littlefs v1 superblock in blocks 0 and 1.
    NotV1,
    /// A disk version this reader does not know.
    UnsupportedVersion(u32),
    /// A directory pair with no valid block, or a block outside the image.
    Corrupt,
    /// A path longer than [`MAX_PATH_LEN`].
    PathTooLong,
}

/// True when `image` starts with a littlefs v1 superblock.
pub fn is_v1(image: &[u8], block_size: usize) -> bool {
    Image {
        bytes: image,
        block_size,
    }
    .root()
    .is_ok()
}

/// Reads every regular file in the image, depth first.
pub fn read_files(image: &[u8], block_size: usize) -> Result<Vec<StoredFile>, V1Error> {
    let image = Image {
        bytes: image,
        block_size,
    };
    let root = image.root()?;
    let mut entries = Vec::new();
    // A damaged image can chain directory blocks into a loop: the walk may
    // visit each block once.
    let mut steps = image.bytes.len() / image.block_size.max(1);
    image.collect(root, &mut String::new(), &mut entries, &mut steps)?;

    // An entry flagged MOVED whose target also has an unflagged entry is the
    // stale half of an interrupted rename; C++ skips it (`lfs_moved`).
    let mut files = Vec::new();
    for entry in &entries {
        let stale = entry.moved
            && entries
                .iter()
                .any(|other| !other.moved && other.target == entry.target);
        if stale || entry.kind != TYPE_REG {
            continue;
        }
        let (head, size) = entry.target;
        files.push(StoredFile {
            path: entry.path.clone(),
            data: image.read_ctz(head, size as usize)?,
        });
    }
    Ok(files)
}

struct Image<'a> {
    bytes: &'a [u8],
    block_size: usize,
}

/// A directory entry with its full path.
struct Entry {
    path: String<MAX_PATH_LEN>,
    kind: u8,
    moved: bool,
    /// File (head, size) or directory pair.
    target: (u32, u32),
}

/// The block of a directory pair `lfs_dir_fetch` chose.
#[derive(Clone, Copy)]
struct Dir {
    block: u32,
    size: u32,
    tail: [u32; 2],
}

impl Image<'_> {
    fn block(&self, block: u32) -> Result<&[u8], V1Error> {
        // A block number from corrupt flash must not wrap around on 32 bits
        // into a block that exists (review H-20).
        let start = (block as usize)
            .checked_mul(self.block_size)
            .ok_or(V1Error::Corrupt)?;
        self.bytes
            .get(start..start.checked_add(self.block_size).ok_or(V1Error::Corrupt)?)
            .ok_or(V1Error::Corrupt)
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
    }

    /// `lfs_dir_fetch`: the newest block of the pair whose CRC is valid.
    fn fetch(&self, pair: [u32; 2]) -> Result<Dir, V1Error> {
        let mut best: Option<(u32, Dir)> = None;
        for block in pair {
            let Ok(bytes) = self.block(block) else {
                continue;
            };
            let rev = Self::u32_at(bytes, 0);
            let size = Self::u32_at(bytes, 4);
            let used = (size & !CONTINUED) as usize;
            if used < DIR_HEADER + 4 || used > self.block_size {
                continue;
            }
            if let Some((best_rev, _)) = best {
                // lfs_scmp: sequence comparison that survives wrap-around.
                if (rev.wrapping_sub(best_rev) as i32) < 0 {
                    continue;
                }
            }
            if crc(&bytes[..used]) != 0 {
                continue;
            }
            let tail = [Self::u32_at(bytes, 8), Self::u32_at(bytes, 12)];
            best = Some((rev, Dir { block, size, tail }));
        }
        best.map(|(_, dir)| dir).ok_or(V1Error::Corrupt)
    }

    /// Reads the superblock in pair {0, 1} and returns the root pair.
    fn root(&self) -> Result<[u32; 2], V1Error> {
        let dir = self.fetch([0, 1]).map_err(|_| V1Error::NotV1)?;
        let bytes = self.block(dir.block)?;
        let entry = &bytes[DIR_HEADER..];
        if entry[0] != TYPE_SUPERBLOCK {
            return Err(V1Error::NotV1);
        }
        // root[2], block_size, block_count, version, then the name "littlefs".
        let elen = usize::from(entry[1]);
        let alen = usize::from(entry[2]);
        let name = ENTRY_HEADER + elen + alen;
        if entry.get(name..name + 8) != Some(b"littlefs".as_slice()) {
            return Err(V1Error::NotV1);
        }
        let version = Self::u32_at(entry, ENTRY_HEADER + 16);
        if version >> 16 != DISK_VERSION_MAJOR || version & 0xffff > DISK_VERSION_MINOR {
            return Err(V1Error::UnsupportedVersion(version));
        }
        Ok([
            Self::u32_at(entry, ENTRY_HEADER),
            Self::u32_at(entry, ENTRY_HEADER + 4),
        ])
    }

    /// Walks a directory (and its continuation blocks) into `out`.
    fn collect(
        &self,
        pair: [u32; 2],
        prefix: &mut String<MAX_PATH_LEN>,
        out: &mut Vec<Entry>,
        steps: &mut usize,
    ) -> Result<(), V1Error> {
        let mut dir = self.fetch(pair)?;
        loop {
            *steps = steps.checked_sub(1).ok_or(V1Error::Corrupt)?;
            let bytes = self.block(dir.block)?;
            let end = (dir.size & !CONTINUED) as usize - 4;
            let mut offset = DIR_HEADER;
            while offset + ENTRY_HEADER <= end {
                let header = &bytes[offset..offset + ENTRY_HEADER];
                let (elen, alen, nlen) = (
                    usize::from(header[1]),
                    usize::from(header[2]),
                    usize::from(header[3]),
                );
                let kind = header[0] & !MOVED;
                if (kind == TYPE_REG || kind == TYPE_DIR) && elen >= 8 {
                    let payload = &bytes[offset + ENTRY_HEADER..];
                    let name_start = offset + ENTRY_HEADER + elen + alen;
                    let name = bytes
                        .get(name_start..name_start + nlen)
                        .and_then(|name| core::str::from_utf8(name).ok())
                        .ok_or(V1Error::Corrupt)?;
                    let mut path = prefix.clone();
                    path.push('/').map_err(|_| V1Error::PathTooLong)?;
                    path.push_str(name).map_err(|_| V1Error::PathTooLong)?;
                    let target = (Self::u32_at(payload, 0), Self::u32_at(payload, 4));
                    out.push(Entry {
                        path: path.clone(),
                        kind,
                        moved: header[0] & MOVED != 0,
                        target,
                    });
                    if kind == TYPE_DIR && header[0] & MOVED == 0 {
                        let mut child = path;
                        self.collect([target.0, target.1], &mut child, out, steps)?;
                    }
                }
                offset += ENTRY_HEADER + elen + alen + nlen;
            }
            if dir.size & CONTINUED == 0 {
                return Ok(());
            }
            dir = self.fetch(dir.tail)?;
        }
    }

    /// Reads a file stored as a CTZ skip-list (`lfs_ctz_find` per block).
    fn read_ctz(&self, head: u32, size: usize) -> Result<Vec<u8>, V1Error> {
        // The size comes from the disk: no file is larger than the image.
        if size > self.bytes.len() {
            return Err(V1Error::Corrupt);
        }
        let mut data = Vec::with_capacity(size);
        while data.len() < size {
            let (block, offset) = self.ctz_find(head, size, data.len())?;
            let bytes = self.block(block)?;
            let take = (self.block_size - offset).min(size - data.len());
            data.extend_from_slice(&bytes[offset..offset + take]);
        }
        Ok(data)
    }

    /// `lfs_ctz_index`: the block index holding `pos`, and the offset in it.
    fn ctz_index(&self, pos: usize) -> (usize, usize) {
        let b = self.block_size - 2 * 4;
        let i = pos / b;
        if i == 0 {
            return (0, pos);
        }
        let i = (pos - 4 * ((i - 1).count_ones() as usize + 2)) / b;
        (i, pos - b * i - 4 * i.count_ones() as usize)
    }

    /// `lfs_ctz_find`: follows skip pointers back from the last block.
    fn ctz_find(&self, mut head: u32, size: usize, pos: usize) -> Result<(u32, usize), V1Error> {
        let (mut current, _) = self.ctz_index(size - 1);
        let (target, offset) = self.ctz_index(pos);
        while current > target {
            // lfs_npw2(current - target + 1) - 1, capped at lfs_ctz(current).
            let distance = current - target + 1;
            let npw2 = usize::BITS - (distance - 1).leading_zeros();
            let skip = (npw2 as usize - 1).min(current.trailing_zeros() as usize);
            head = Self::u32_at(self.block(head)?, 4 * skip);
            current -= 1 << skip;
        }
        Ok((head, offset))
    }
}

/// littlefs v1 CRC: reflected CRC-32 without the final inversion, so a
/// block's CRC over its data and stored CRC comes out 0.
fn crc(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_looping_directory_or_a_huge_file_is_corrupt_not_a_hang() {
        const BLOCK: usize = 128;
        let mut bytes = [0xffu8; 4 * BLOCK];
        // Block 2: an empty directory block that continues in itself.
        let dir = &mut bytes[2 * BLOCK..3 * BLOCK];
        dir[..4].copy_from_slice(&1u32.to_le_bytes());
        dir[4..8].copy_from_slice(&((DIR_HEADER as u32 + 4) | CONTINUED).to_le_bytes());
        dir[8..12].copy_from_slice(&2u32.to_le_bytes());
        dir[12..16].copy_from_slice(&2u32.to_le_bytes());
        let check = crc(&dir[..16]);
        dir[16..20].copy_from_slice(&check.to_le_bytes());
        assert_eq!(crc(&dir[..20]), 0);
        let image = Image {
            bytes: &bytes,
            block_size: BLOCK,
        };
        let mut steps = 4;
        let mut entries = Vec::new();
        assert_eq!(
            image.collect([2, 2], &mut String::new(), &mut entries, &mut steps),
            Err(V1Error::Corrupt)
        );
        assert_eq!(
            image.read_ctz(2, u32::MAX as usize).err(),
            Some(V1Error::Corrupt)
        );
    }
}
