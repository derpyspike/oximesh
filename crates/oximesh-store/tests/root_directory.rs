// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Creating and removing files in the root, with remounts in between, must
//! never lose or duplicate an entry: the XIAO nRF came up with two `prefs`
//! directories, the second one empty, after `/ota_remote.flag` was removed
//! (2026-12-22).

use littlefs_rust::{BlockDevice, Config, Error, Filesystem};
use oximesh_store::lfs::write_verified;
use oximesh_store::nrf_migration::LAYOUT;
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

#[derive(Clone)]
struct Nor(Rc<RefCell<Vec<u8>>>);

impl BlockDevice for Nor {
    fn config(&self) -> Config {
        LAYOUT
    }
    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        let at = block as usize * LAYOUT.block_size + off;
        let mem = self.0.borrow();
        out.copy_from_slice(mem.get(at..at + out.len()).ok_or(Error::Io)?);
        Ok(())
    }
    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
        let at = block as usize * LAYOUT.block_size + off;
        for (cell, byte) in self.0.borrow_mut()[at..].iter_mut().zip(data) {
            *cell &= byte;
        }
        Ok(())
    }
    fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
        let at = block as usize * LAYOUT.block_size;
        self.0.borrow_mut()[at..at + LAYOUT.block_size].fill(0xFF);
        Ok(())
    }
}

const FILES: [&str; 12] = [
    "/ota_remote.flag",
    "/nexus.bin",
    "/nexus_alt.bin",
    "/oximesh.bin",
    "/transmit_history.dat",
    "/a.bin",
    "/prefs/config.proto",
    "/prefs/channels.proto",
    "/prefs/device.proto",
    "/prefs/module.proto",
    "/prefs/nodes.proto",
    "/prefs/uiconfig.proto",
];

fn check(nor: &Nor, model: &BTreeMap<&str, Vec<u8>>) -> Result<(), String> {
    let fs = Filesystem::mount_device(nor).map_err(|e| format!("mount: {e:?}"))?;
    for dir in ["/", "/prefs"] {
        let mut names: Vec<String> = fs
            .read_dir(dir)
            .map_err(|e| format!("read_dir {dir}: {e:?}"))?
            .into_iter()
            .map(|e| e.name)
            .collect();
        names.sort();
        let len = names.len();
        names.dedup();
        if names.len() != len {
            return Err(format!("{dir} has duplicates"));
        }
    }
    for path in FILES {
        let read = fs.read_file(path).ok();
        if read.as_ref() != model.get(path) {
            return Err(format!(
                "{path}: {:?} instead of {:?} bytes",
                read.map(|d| d.len()),
                model.get(path).map(Vec::len)
            ));
        }
    }
    Ok(())
}

fn run(seed: u64) -> Result<(), String> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut rand = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) % n
    };
    let nor = Nor(Rc::new(RefCell::new(vec![
        0xFF;
        LAYOUT.block_size
            * LAYOUT.block_count
    ])));
    Filesystem::format_device(&mut nor.clone()).unwrap();
    let mut model: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    let mut log = Vec::new();
    // The flag before or after /prefs exists, as the migration may do.
    let mut fs = Filesystem::mount_device_mut(nor.clone()).unwrap();
    if rand(2) == 0 {
        fs.write_file(FILES[0], b"1").unwrap();
        model.insert(FILES[0], b"1".to_vec());
        log.push("write flag first".to_string());
    }
    fs.create_dir("/prefs").unwrap();
    for _ in 0..30 {
        let path = FILES[rand(FILES.len() as u64) as usize];
        match rand(8) {
            0 | 1 if model.contains_key(path) => {
                log.push(format!("remove {path}"));
                fs.remove_file(path)
                    .map_err(|e| format!("{log:?}: {e:?}"))?;
                model.remove(path);
            }
            2 => {
                log.push("remount".into());
                drop(fs);
                fs = Filesystem::mount_device_mut(nor.clone())
                    .map_err(|e| format!("{log:?}: {e:?}"))?;
                if fs.create_dir("/prefs").is_ok() {
                    return Err(format!(
                        "/prefs was not found and was created again: {log:?}"
                    ));
                }
            }
            _ => {
                let len = [1, 5, 20, 60, 180, 600][rand(6) as usize];
                log.push(format!("write {path} {len}"));
                let data = vec![rand(256) as u8; len];
                write_verified(&mut fs, path, &data).map_err(|e| format!("{log:?}: {e:?}"))?;
                model.insert(path, data);
            }
        }
        check(&nor, &model).map_err(|why| format!("{why} after {log:?}"))?;
    }
    Ok(())
}

#[test]
fn the_root_never_loses_or_repeats_an_entry() {
    let failed: Vec<String> = (1..=1500).filter_map(|seed| run(seed).err()).collect();
    let mut shortest = failed.clone();
    shortest.sort_by_key(String::len);
    assert!(
        failed.is_empty(),
        "{} of 1500 fail; shortest:\n{}",
        failed.len(),
        shortest[..shortest.len().min(5)].join("\n")
    );
}
