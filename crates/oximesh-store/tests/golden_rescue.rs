// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The firmware's rescue (`rescue::open_or_rescue`) on a simulated nRF
//! flash: 128-byte littlefs blocks on 4 KiB pages, each block erase done as
//! `PartitionDevice::erase_with` does it (copy the page, erase it, write the
//! other blocks back).
//!
//! The X1's real broken filesystem (2026-11-30, `config.proto` lost to a
//! reset during a page rewrite) holds keys and BLE bonds, so it never lives
//! in the repository: set `OXIMESH_GOLDEN_X1_CORRUPT` to its `fs-dump`
//! (0xEA000..0xF4000, 40 KiB); without it that test does nothing. The
//! others run always.

use std::cell::RefCell;
use std::rc::Rc;

use littlefs_rust::{BlockDevice, Config, Error, Filesystem};
use oximesh_store::nrf_migration::LAYOUT;
use oximesh_store::rescue::{open_or_rescue, Opened, RescueError};

const BLOCK: usize = LAYOUT.block_size;
const PAGE: usize = 4096;
const REGION: usize = BLOCK * LAYOUT.block_count;
/// Where the filesystem starts in an `fs-dump` (0xED000 - 0xEA000).
const FS_OFFSET: usize = 0x3000;

/// One handle on the shared simulated flash.
#[derive(Clone)]
struct PagedNor {
    mem: Rc<RefCell<Vec<u8>>>,
    page_erases: Rc<RefCell<u32>>,
}

impl PagedNor {
    fn new(image: &[u8]) -> Self {
        Self {
            mem: Rc::new(RefCell::new(image.to_vec())),
            page_erases: Rc::new(RefCell::new(0)),
        }
    }

    /// Blanks every page, as `PartitionDevice::erase_region`.
    fn wipe(&mut self) -> Result<(), Error> {
        self.mem.borrow_mut().fill(0xFF);
        *self.page_erases.borrow_mut() += (REGION / PAGE) as u32;
        Ok(())
    }
}

impl BlockDevice for PagedNor {
    fn config(&self) -> Config {
        LAYOUT
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        let at = block as usize * BLOCK + off;
        out.copy_from_slice(&self.mem.borrow()[at..at + out.len()]);
        Ok(())
    }

    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
        let at = block as usize * BLOCK + off;
        for (cell, &byte) in self.mem.borrow_mut()[at..at + data.len()]
            .iter_mut()
            .zip(data)
        {
            *cell &= byte; // NOR: programming only clears bits
        }
        Ok(())
    }

    /// `PartitionDevice::erase_with`: the whole page goes, the other 31
    /// blocks are written back.
    fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
        let start = block as usize * BLOCK;
        let page_start = start / PAGE * PAGE;
        let mut mem = self.mem.borrow_mut();
        if mem[start..start + BLOCK].iter().all(|&byte| byte == 0xFF) {
            return Ok(());
        }
        let mut page = mem[page_start..page_start + PAGE].to_vec();
        page[start - page_start..start - page_start + BLOCK].fill(0xFF);
        mem[page_start..page_start + PAGE].fill(0xFF);
        *self.page_erases.borrow_mut() += 1;
        for (index, kept) in page.chunks(BLOCK).enumerate() {
            let at = page_start + index * BLOCK;
            for (cell, &byte) in mem[at..at + BLOCK].iter_mut().zip(kept) {
                *cell &= byte;
            }
        }
        Ok(())
    }
}

fn open(flash: &PagedNor) -> Result<Opened<PagedNor>, RescueError> {
    let handle = flash.clone();
    open_or_rescue(move || handle.clone(), |device| device.wipe())
}

#[test]
fn the_x1s_broken_filesystem_is_rescued_minus_its_lost_file() {
    let Some(path) = std::env::var_os("OXIMESH_GOLDEN_X1_CORRUPT") else {
        println!("OXIMESH_GOLDEN_X1_CORRUPT not set, skipping");
        return;
    };
    let dump = std::fs::read(path).expect("dump");
    let image = &dump[FS_OFFSET..FS_OFFSET + REGION];
    // What the X1 held, read-only, before the rescue.
    let before: Vec<(String, Vec<u8>)> = {
        let fs = Filesystem::mount(image, LAYOUT).expect("read-only mount");
        oximesh_store::lfs::read_readable_files(&fs)
            .expect("root lists")
            .0
            .into_iter()
            .map(|file| (file.path.as_str().to_string(), file.data))
            .collect()
    };
    assert_eq!(before.len(), 12);

    let flash = PagedNor::new(image);
    let Ok(Opened::Rescued { mut fs, kept, lost }) = open(&flash) else {
        panic!("the X1's filesystem is rescued");
    };
    assert_eq!(kept, 12);
    let lost: Vec<&str> = lost.iter().map(|path| path.as_str()).collect();
    assert_eq!(lost, ["/prefs/config.proto"]);
    for (path, data) in &before {
        assert_eq!(
            &fs.as_filesystem().read_file(path).expect(path),
            data,
            "{path}"
        );
    }
    // Writable again: the firmware writes the backup's (or default) config.
    fs.write_file("/prefs/config.proto", &[0x0A, 0x00])
        .expect("write");
    fs.sync().expect("sync");
    drop(fs);

    // The next boot mounts it as it is, nothing more to rescue.
    match open(&flash) {
        Ok(Opened::Mounted(fs)) => {
            assert_eq!(
                fs.as_filesystem().read_file("/prefs/config.proto").unwrap(),
                [0x0A, 0x00]
            );
            for (path, data) in &before {
                assert_eq!(&fs.as_filesystem().read_file(path).unwrap(), data, "{path}");
            }
        }
        _ => panic!("the rescued filesystem mounts on the next boot"),
    }
}

#[test]
fn a_healthy_filesystem_opens_as_it_is() {
    let flash = PagedNor::new(&[0xFF; REGION]);
    {
        let mut device = flash.clone();
        Filesystem::format_device(&mut device).unwrap();
        let mut fs = Filesystem::mount_device_mut(device).unwrap();
        fs.create_dir("/prefs").unwrap();
        fs.write_file("/prefs/nodes.proto", &[7; 3000]).unwrap();
        fs.sync().unwrap();
    }
    let erases = *flash.page_erases.borrow();
    match open(&flash) {
        Ok(Opened::Mounted(fs)) => {
            assert_eq!(
                fs.as_filesystem().read_file("/prefs/nodes.proto").unwrap(),
                [7; 3000]
            );
        }
        _ => panic!("a healthy filesystem is mounted, not rescued"),
    }
    assert_eq!(
        *flash.page_erases.borrow(),
        erases,
        "opening erases nothing"
    );
}

#[test]
fn an_unreadable_region_is_left_for_autoformat() {
    let flash = PagedNor::new(&[0x5A; REGION]);
    assert!(matches!(open(&flash), Err(RescueError::Unreadable(_))));
    assert!(
        flash.mem.borrow().iter().all(|&byte| byte == 0x5A),
        "nothing written"
    );
}
