// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Does the nRF preference store survive an interrupted flash operation?
//!
//! The nRF52's flash erases 4 KiB pages, but the store (C++'s geometry) uses
//! 128-byte littlefs blocks. `PartitionDevice::erase_with` therefore erases
//! a block by copying its page to RAM, erasing the page and writing the
//! other 31 blocks back. This device does exactly that, and can be cut after
//! any single flash step:
//!
//! - `Cut::Timeout`: that step fails with an I/O error and later steps work
//!   (`wait_softdevice_flash` giving up while BLE holds the radio);
//! - `Cut::Reset`: nothing more reaches the flash (watchdog, reset button,
//!   power loss).
//!
//! After every cut point of a realistic save sequence, the region must still
//! mount and keep the files saved before it.

use littlefs_rust::{BlockDevice, Config, Error, Filesystem};
use oximesh_store::nrf_migration::LAYOUT;

const BLOCK: usize = LAYOUT.block_size;
const PAGE: usize = 4096;
const REGION: usize = BLOCK * LAYOUT.block_count;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    Timeout,
    Reset,
}

struct PagedNor {
    mem: Vec<u8>,
    /// Flash steps (page erase, block write) left before the cut.
    steps_left: Option<usize>,
    cut: Cut,
    /// The cut happened (Reset: every later step is dropped).
    tripped: bool,
    steps: usize,
    /// Erase only the block, as littlefs assumes (the control).
    block_erase: bool,
}

impl PagedNor {
    fn new() -> Self {
        Self {
            mem: vec![0xFF; REGION],
            steps_left: None,
            cut: Cut::Reset,
            tripped: false,
            steps: 0,
            block_erase: false,
        }
    }

    /// One primitive flash step; false when it does not happen.
    fn step(&mut self) -> bool {
        self.steps += 1;
        if self.tripped && self.cut == Cut::Reset {
            return false;
        }
        match self.steps_left {
            Some(0) if !self.tripped => {
                self.tripped = true;
                false
            }
            Some(ref mut left) if *left > 0 => {
                *left -= 1;
                true
            }
            _ => true,
        }
    }

    /// One flash step, retried like the firmware's `sd_flash` (up to 40
    /// times): a timeout is transient, a reset is final.
    fn step_retried(&mut self) -> bool {
        for _ in 0..40 {
            if self.step() {
                return true;
            }
            if self.cut == Cut::Reset {
                return false;
            }
        }
        false
    }

    fn write_words(&mut self, at: usize, data: &[u8]) -> bool {
        if !self.step_retried() {
            return false;
        }
        for (cell, &byte) in self.mem[at..at + data.len()].iter_mut().zip(data) {
            *cell &= byte; // NOR: programming only clears bits
        }
        true
    }
}

impl BlockDevice for PagedNor {
    fn config(&self) -> Config {
        LAYOUT
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        let at = block as usize * BLOCK + off;
        out.copy_from_slice(&self.mem[at..at + out.len()]);
        Ok(())
    }

    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
        let at = block as usize * BLOCK + off;
        if self.write_words(at, data) {
            Ok(())
        } else {
            Err(Error::Io)
        }
    }

    /// `PartitionDevice::erase_with`, step for step.
    fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
        let start = block as usize * BLOCK;
        if self.block_erase {
            if !self.step() {
                return Err(Error::Io);
            }
            self.mem[start..start + BLOCK].fill(0xFF);
            return Ok(());
        }
        // As the firmware: an already blank block needs no erase.
        if self.mem[start..start + BLOCK]
            .iter()
            .all(|&byte| byte == 0xFF)
        {
            return Ok(());
        }
        let page_start = start - start % PAGE;
        let page_end = (page_start + PAGE).min(REGION);
        let mut page = self.mem[page_start..page_end].to_vec();
        page[start - page_start..start - page_start + BLOCK].fill(0xFF);
        if !self.step_retried() {
            return Err(Error::Io);
        }
        self.mem[page_start..page_end].fill(0xFF);
        // As the firmware now does: every kept block is written back even if
        // one fails.
        let mut result = Ok(());
        for (index, kept) in page.chunks(BLOCK).enumerate() {
            if kept.iter().any(|&byte| byte != 0xFF)
                && !self.write_words(page_start + index * BLOCK, kept)
            {
                result = Err(Error::Io);
            }
        }
        result
    }
}

/// Node-database sized payloads, different each round.
fn payload(round: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(31) ^ round.wrapping_mul(97)) as u8)
        .collect()
}

/// The settings files a node keeps, written once before the test.
fn seeded() -> PagedNor {
    seeded_with(false)
}

fn seeded_with(block_erase: bool) -> PagedNor {
    let mut device = PagedNor::new();
    device.block_erase = block_erase;
    Filesystem::format_device(&mut device).expect("format");
    let mut fs = Filesystem::mount_device_mut(device).expect("mount");
    fs.create_dir("/prefs").unwrap();
    fs.write_file("/prefs/config.proto", &payload(1, 300))
        .unwrap();
    fs.write_file("/prefs/channels.proto", &payload(2, 500))
        .unwrap();
    fs.write_file("/prefs/device.proto", &payload(3, 900))
        .unwrap();
    fs.write_file("/prefs/nodes.proto", &payload(4, 6000))
        .unwrap();
    fs.sync().unwrap();
    fs.into_device()
}

/// What the firmware does while running: save the nodes and the device
/// state again and again.
fn save_rounds(device: PagedNor, rounds: usize) -> PagedNor {
    let mut fs = match Filesystem::mount_device_mut(device) {
        Ok(fs) => fs,
        Err(_) => panic!("seeded image must mount"),
    };
    for round in 0..rounds {
        let nodes = payload(10 + round, 6000);
        if fs.write_file("/prefs/nodes.proto", &nodes).is_err() {
            break;
        }
        let device_state = payload(50 + round, 900);
        if fs.write_file("/prefs/device.proto", &device_state).is_err() {
            break;
        }
        if fs.sync().is_err() {
            break;
        }
    }
    fs.into_device()
}

/// Runs the save sequence cut after `step`, then remounts what is left.
fn after_cut(cut: Cut, step: usize) -> Result<(), String> {
    after_cut_on(false, cut, step)
}

fn after_cut_on(block_erase: bool, cut: Cut, step: usize) -> Result<(), String> {
    let mut device = seeded_with(block_erase);
    device.steps_left = Some(step);
    device.cut = cut;
    let mut device = save_rounds(device, 4);
    device.steps_left = None;
    device.tripped = false;
    let fs = Filesystem::mount_device(&device).map_err(|e| format!("mount: {e:?}"))?;
    // The settings written before the saves never change: they must survive.
    for (path, round, len) in [
        ("/prefs/config.proto", 1, 300),
        ("/prefs/channels.proto", 2, 500),
    ] {
        match fs.read_file(path) {
            Ok(bytes) if bytes == payload(round, len) => {}
            Ok(_) => return Err(format!("{path} changed")),
            Err(e) => return Err(format!("{path}: {e:?}")),
        }
    }
    Ok(())
}

fn total_steps() -> usize {
    let mut device = seeded();
    device.steps = 0;
    save_rounds(device, 4).steps
}

fn failures(cut: Cut) -> Vec<(usize, String)> {
    (0..total_steps())
        .filter_map(|step| after_cut(cut, step).err().map(|why| (step, why)))
        .collect()
}

#[test]
fn the_save_sequence_runs_uncut() {
    assert!(total_steps() > 50, "sequence too short to mean anything");
    after_cut(Cut::Reset, usize::MAX).unwrap();
}

#[test]
#[ignore = "KNOWN LIMIT: a reset in a page rewrite (128-byte blocks on 4 KiB pages) can still break littlefs; the Oxi Backup page keeps the identity. Run with --ignored."]
fn a_reset_at_any_step_keeps_the_store_mountable() {
    let failed = failures(Cut::Reset);
    assert!(
        failed.is_empty(),
        "{} of {} cut points broke the store, first: {:?}",
        failed.len(),
        total_steps(),
        &failed[..failed.len().min(5)]
    );
}

/// A SoftDevice flash timeout no longer abandons a page: the firmware
/// retries, so the store survives a timeout at every step.
#[test]
fn a_flash_timeout_at_any_step_keeps_the_store_mountable() {
    let failed = failures(Cut::Timeout);
    assert!(
        failed.is_empty(),
        "{} of {} cut points broke the store, first: {:?}",
        failed.len(),
        total_steps(),
        &failed[..failed.len().min(5)]
    );
}

/// The control: with a true block erase, littlefs survives every cut. If
/// this fails, the test is wrong, not the device.
#[test]
fn control_littlefs_survives_every_cut_with_a_real_block_erase() {
    let mut device = seeded_with(true);
    device.steps = 0;
    let total = save_rounds(device, 4).steps;
    let failed: Vec<_> = (0..total)
        .filter_map(|step| {
            after_cut_on(true, Cut::Reset, step)
                .err()
                .map(|why| (step, why))
        })
        .collect();
    assert!(
        failed.is_empty(),
        "{} of {total} cut points broke the store, first: {:?}",
        failed.len(),
        &failed[..failed.len().min(5)]
    );
}

/// The guarantee the Oxi Backup page gives: across a save sequence that ends
/// with a backup rewrite (the storage task's order), a reset at any single
/// step never loses both copies. Either littlefs still mounts with the
/// settings intact, or the backup page still decodes.
#[test]
fn a_reset_at_any_step_never_loses_both_the_store_and_the_backup() {
    use oximesh_proto::meshtastic::{ChannelFile, LocalConfig, User};
    use oximesh_store::oxi_backup::{Backup, PAGE_LEN};

    fn backup_page(sequence: u32) -> Vec<u8> {
        let backup = Backup::from_settings(
            sequence,
            0x3D4E_5F9F,
            &User::default(),
            &LocalConfig::default(),
            &ChannelFile::default(),
            &[],
            &[],
            &[0u8; 2711],
        )
        .unwrap();
        let mut page = [0u8; PAGE_LEN];
        backup.encode(&mut page).unwrap();
        page.to_vec()
    }

    /// The backup rewrite on the same flash: page erase, then 32 writes.
    fn write_backup(device: &mut PagedNor, backup: &mut [u8], new: &[u8]) {
        if !device.step_retried() {
            return;
        }
        backup.fill(0xFF);
        for (index, chunk) in new.chunks(BLOCK).enumerate() {
            if chunk.iter().any(|&byte| byte != 0xFF) {
                if !device.step_retried() {
                    return;
                }
                backup[index * BLOCK..(index + 1) * BLOCK].copy_from_slice(chunk);
            }
        }
    }

    let total = {
        let mut device = seeded();
        device.steps = 0;
        let mut device = save_rounds(device, 4);
        let mut backup = backup_page(1);
        write_backup(&mut device, &mut backup, &backup_page(2));
        device.steps
    };
    let mut lost = Vec::new();
    for step in 0..total {
        let mut device = seeded();
        device.steps_left = Some(step);
        device.cut = Cut::Reset;
        let mut backup = backup_page(1);
        let mut device = save_rounds(device, 4);
        write_backup(&mut device, &mut backup, &backup_page(2));
        device.steps_left = None;
        device.tripped = false;
        let store_ok = Filesystem::mount_device(&device)
            .ok()
            .and_then(|fs| fs.read_file("/prefs/config.proto").ok())
            .is_some_and(|bytes| bytes == payload(1, 300));
        let backup_ok = Backup::decode(&backup).is_ok();
        if !store_ok && !backup_ok {
            lost.push(step);
        }
    }
    assert!(
        lost.is_empty(),
        "{} of {total} cut points lost both copies, first: {:?}",
        lost.len(),
        &lost[..lost.len().min(5)]
    );
}
