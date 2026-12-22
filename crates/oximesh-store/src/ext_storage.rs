// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! External QSPI flash storage, as C++ `nexus::extstorage` (Wio Tracker
//! L1, Mesh-Tracker X1): a raw 1 MiB OxiOTA partition first, then the
//! `ext` and `sec` littlefs partitions (sizes in [`layout_for`], C++
//! `NexusExtLayout.h`), checked, erased and formatted in the background,
//! with the C++ `EXT STATUS`, `EXT FORMAT` and `EXT TEST` texts.
//!
//! The partitions are addressed by offset: a flash with the old layout
//! (`ext` at 0) shows `ota` corrupt and needs `EXT FORMAT all`, as C++.
//!
//! OxiMesh formats them with littlefs v2 (C++: v1). C++ keeps nothing on
//! them, so a C++ v1 volume found here is reformatted as v2, one way, as
//! the internal filesystem migrates (decided 2026-11-27).

use alloc::vec;
use core::cell::RefCell;
use core::fmt::Write as _;

use heapless::String;
use littlefs_rust::{BlockDevice, Config, Error, FileType, Filesystem};

use crate::lfs::DynDevice;

/// The flash chip, as C++ `nexus::extflash`.
pub trait ExtFlash {
    /// Probes the chip: true when it answers with a JEDEC id.
    fn begin(&mut self) -> bool;
    /// `manufacturer << 16 | type << 8 | density`.
    fn jedec(&self) -> u32;
    /// Bytes (from the JEDEC density byte).
    fn capacity(&self) -> u32;
    /// Reads `out.len()` bytes at `address`.
    fn read(&mut self, address: u32, out: &mut [u8]) -> bool;
    /// Programs `data` at `address`.
    fn program(&mut self, address: u32, data: &[u8]) -> bool;
    /// Erases the 4 KiB sector at `address`.
    fn erase4k(&mut self, address: u32) -> bool;
}

const BLOCK_SIZE: u32 = 4096;
const KB: u32 = 1024;
const MB: u32 = 1024 * KB;
const OTA_BYTES: u32 = MB;
const ERASE_BLOCKS_PER_STEP: u32 = 2;
/// C++ waits 30 s before probing a missing chip again.
const PROBE_RETRY_MS: u32 = 30_000;
/// P25Q16H on the Wio Tracker L1 (C++ `idOk`).
const EXPECTED_JEDEC: u32 = 0x85_6015;

/// Partition sizes in bytes, in flash order (C++ `extlayout::Layout`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// OxiOTA, at 0.
    pub ota: u32,
    /// `ext`, right after.
    pub ext: u32,
    /// `sec`, the rest.
    pub sec: u32,
}

/// C++ `layoutFor`, Jenny's sizes (2026-12-02): 2 MiB = 1M OxiOTA + 256K
/// ext + 768K sec; 8 MiB = 1M + 512K + 6.5M; any other chip over 1 MiB =
/// 1M OxiOTA, then a quarter and three quarters of the rest; 1 MiB or less
/// has no OxiOTA.
pub const fn layout_for(capacity: u32) -> Layout {
    if capacity == 2 * MB {
        return Layout {
            ota: OTA_BYTES,
            ext: 256 * KB,
            sec: 768 * KB,
        };
    }
    if capacity == 8 * MB {
        return Layout {
            ota: OTA_BYTES,
            ext: 512 * KB,
            sec: 6 * MB + 512 * KB,
        };
    }
    let ota = if capacity > OTA_BYTES { OTA_BYTES } else { 0 };
    let rest = (capacity - ota) / BLOCK_SIZE * BLOCK_SIZE;
    let ext = rest / 4 / BLOCK_SIZE * BLOCK_SIZE;
    Layout {
        ota,
        ext,
        sec: rest - ext,
    }
}

/// The OxiOTA header at the start of its partition, little-endian:
/// "OxiOTA", two zero bytes, version u32, image length u32. Whatever
/// writes the OTA image reads it, so these bytes are a wire format.
pub const OTA_HEADER_LEN: usize = 16;
const OTA_MAGIC: &[u8; 6] = b"OxiOTA";

/// What an OxiOTA header holds (C++ `extlayout::OtaHeader`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtaHeader {
    /// A header: version and image length.
    Valid {
        /// Image version.
        version: u32,
        /// Image length in bytes.
        length: u32,
    },
    /// Erased (all 0xFF).
    Blank,
    /// Anything else.
    Other,
}

/// C++ `encodeOtaHeader`.
pub fn encode_ota_header(version: u32, length: u32) -> [u8; OTA_HEADER_LEN] {
    let mut out = [0u8; OTA_HEADER_LEN];
    out[..6].copy_from_slice(OTA_MAGIC);
    out[8..12].copy_from_slice(&version.to_le_bytes());
    out[12..16].copy_from_slice(&length.to_le_bytes());
    out
}

/// C++ `parseOtaHeader`.
pub fn parse_ota_header(head: &[u8; OTA_HEADER_LEN]) -> OtaHeader {
    if head.iter().all(|&b| b == 0xFF) {
        return OtaHeader::Blank;
    }
    if head[..6] != OTA_MAGIC[..] || head[6] != 0 || head[7] != 0 {
        return OtaHeader::Other;
    }
    OtaHeader::Valid {
        version: u32::from_le_bytes([head[8], head[9], head[10], head[11]]),
        length: u32::from_le_bytes([head[12], head[13], head[14], head[15]]),
    }
}

/// Folders the node keeps on `sec`, made when missing (after a format too).
pub const SEC_DIRS: [&str; 1] = ["/extcontacts"];

const OTA: usize = 0;
const EXT: usize = 1;
const SEC: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Unchecked,
    Erasing { next: u32 },
    Formatting,
    Ready,
    Corrupt,
    Disabled,
}

#[derive(Clone, Copy, Debug)]
struct Partition {
    name: &'static str,
    base: u32,
    bytes: u32,
    state: State,
    /// OxiOTA: no littlefs, only the header.
    raw: bool,
    /// The header's version and length, while raw and ready.
    ota: (u32, u32),
}

impl Partition {
    fn blocks(&self) -> u32 {
        self.bytes / BLOCK_SIZE
    }
}

/// One partition as a littlefs block device on the shared flash.
struct PartitionDevice<'a, F: ExtFlash> {
    flash: &'a RefCell<F>,
    base: u32,
    blocks: u32,
    /// Format right after the background erase: skip littlefs's erases.
    erase_done: bool,
}

impl<F: ExtFlash> BlockDevice for PartitionDevice<'_, F> {
    fn config(&self) -> Config {
        Config {
            block_size: BLOCK_SIZE as usize,
            block_count: self.blocks as usize,
        }
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        let address = self.base + block * BLOCK_SIZE + off as u32;
        if self.flash.borrow_mut().read(address, out) {
            Ok(())
        } else {
            Err(Error::Io)
        }
    }

    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
        let address = self.base + block * BLOCK_SIZE + off as u32;
        if self.flash.borrow_mut().program(address, data) {
            Ok(())
        } else {
            Err(Error::Io)
        }
    }

    fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
        if self.erase_done {
            return Ok(());
        }
        if self
            .flash
            .borrow_mut()
            .erase4k(self.base + block * BLOCK_SIZE)
        {
            Ok(())
        } else {
            Err(Error::Io)
        }
    }
}

/// The partitions on one external flash.
pub struct ExtStorage<F: ExtFlash + 'static> {
    flash: &'static RefCell<F>,
    parts: [Partition; 3],
    started: bool,
    ready: bool,
    next_probe_ms: u32,
    /// `sec`, kept mounted between [`Self::with_sec_files`] calls (a mount
    /// reads the superblock and root: most of a small file's cost).
    /// Dropped whenever anything else may change the partition.
    sec_fs: Option<littlefs_rust::FilesystemMut<DynDevice<'static>>>,
}

/// An `EXT` reply (C++ `replyMsg` holds 199 bytes).
pub type Reply = String<200>;

impl<F: ExtFlash + 'static> ExtStorage<F> {
    /// Wraps the chip (kept in a static: the filesystem borrows it for
    /// good); nothing is touched until [`Self::step`].
    pub fn new(flash: &'static RefCell<F>) -> Self {
        let part = |name, raw| Partition {
            name,
            base: 0,
            bytes: 0,
            state: State::Unchecked,
            raw,
            ota: (0, 0),
        };
        Self {
            flash,
            parts: [part("ota", true), part("ext", false), part("sec", false)],
            started: false,
            ready: false,
            next_probe_ms: 0,
            sec_fs: None,
        }
    }

    fn init_partitions(&mut self) {
        self.sec_fs = None;
        let layout = layout_for(self.flash.borrow().capacity());
        self.parts[OTA].base = 0;
        self.parts[OTA].bytes = layout.ota;
        self.parts[EXT].base = layout.ota;
        self.parts[EXT].bytes = layout.ext;
        self.parts[SEC].base = layout.ota + layout.ext;
        self.parts[SEC].bytes = layout.sec;
        for part in &mut self.parts {
            part.ota = (0, 0);
            part.state = if part.blocks() >= if part.raw { 1 } else { 8 } {
                State::Unchecked
            } else {
                State::Disabled
            };
        }
    }

    /// C++ `ensureProbe`.
    fn ensure_probe(&mut self) -> bool {
        if !self.started || !self.ready {
            self.started = true;
            self.ready = self.flash.borrow_mut().begin();
            if self.ready {
                self.init_partitions();
            }
        }
        self.ready
    }

    /// A partition as the shared device type (see [`crate::lfs::DynDevice`]).
    fn device(&self, index: usize, erase_done: bool) -> DynDevice<'static> {
        DynDevice::new(PartitionDevice {
            flash: self.flash,
            base: self.parts[index].base,
            blocks: self.parts[index].blocks(),
            erase_done,
        })
    }

    /// C++ `writeOtaHeader`: "OxiOTA" v0, length 0, read back.
    fn write_ota_header(&mut self, index: usize) {
        let base = self.parts[index].base;
        let mut back = [0u8; OTA_HEADER_LEN];
        let written = {
            let mut flash = self.flash.borrow_mut();
            flash.program(base, &encode_ota_header(0, 0)) && flash.read(base, &mut back)
        };
        let part = &mut self.parts[index];
        match parse_ota_header(&back) {
            OtaHeader::Valid { version, length } if written => {
                part.ota = (version, length);
                part.state = State::Ready;
            }
            _ => part.state = State::Corrupt,
        }
    }

    /// C++ `checkOta`: a header is ready, a blank one gets v0, anything
    /// else is left alone (corrupt).
    fn check_ota(&mut self, index: usize) {
        let mut head = [0u8; OTA_HEADER_LEN];
        if !self
            .flash
            .borrow_mut()
            .read(self.parts[index].base, &mut head)
        {
            return; // stays unchecked: tried again on the next step
        }
        match parse_ota_header(&head) {
            OtaHeader::Valid { version, length } => {
                self.parts[index].ota = (version, length);
                self.parts[index].state = State::Ready;
            }
            OtaHeader::Blank => self.write_ota_header(index),
            OtaHeader::Other => self.parts[index].state = State::Corrupt,
        }
    }

    /// C++ `checkPartition`: mounts, else erases a blank (or C++ v1)
    /// partition and formats it; anything else is corrupt.
    fn check(&mut self, index: usize) {
        if self.parts[index].raw {
            self.check_ota(index);
            return;
        }
        if Filesystem::mount_device(&self.device(index, false)).is_ok() {
            self.parts[index].state = State::Ready;
            return;
        }
        let base = self.parts[index].base;
        let mut head = vec![0u8; (2 * BLOCK_SIZE) as usize];
        if !self.flash.borrow_mut().read(base, &mut head) {
            return; // stays unchecked: tried again on the next step
        }
        let blank = head[..16].iter().all(|&b| b == 0xFF);
        let cpp_volume = crate::lfs_v1::is_v1(&head, BLOCK_SIZE as usize);
        self.parts[index].state = if blank || cpp_volume {
            State::Erasing { next: 0 }
        } else {
            State::Corrupt
        };
    }

    fn erase_step(&mut self, index: usize, next: u32) {
        let part = self.parts[index];
        let mut next = next;
        for _ in 0..ERASE_BLOCKS_PER_STEP {
            if next >= part.blocks() {
                break;
            }
            if !self
                .flash
                .borrow_mut()
                .erase4k(part.base + next * BLOCK_SIZE)
            {
                self.parts[index].state = State::Corrupt;
                return;
            }
            next += 1;
        }
        self.parts[index].state = if next >= part.blocks() {
            State::Formatting
        } else {
            State::Erasing { next }
        };
    }

    fn format_now(&mut self, index: usize) {
        if self.parts[index].raw {
            self.write_ota_header(index);
            return;
        }
        let mut device = self.device(index, true);
        let formatted = Filesystem::format_device(&mut device).is_ok()
            && Filesystem::mount_device(&self.device(index, false)).is_ok();
        self.parts[index].state = if formatted {
            State::Ready
        } else {
            State::Corrupt
        };
    }

    /// The flash answered its probe (until then [`Self::step`] retries
    /// every 30 s).
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// One background step (C++ `loop`). True while there is more to do.
    pub fn step(&mut self, now_ms: u32) -> bool {
        if !self.ready {
            if self.started && (now_ms.wrapping_sub(self.next_probe_ms) as i32) < 0 {
                return false;
            }
            if !self.ensure_probe() {
                self.next_probe_ms = now_ms.wrapping_add(PROBE_RETRY_MS);
                return false;
            }
        }
        let mut busy = false;
        for index in 0..self.parts.len() {
            match self.parts[index].state {
                State::Unchecked => {
                    self.check(index);
                    busy = true;
                }
                State::Erasing { next } => {
                    self.erase_step(index, next);
                    busy = true;
                }
                State::Formatting => {
                    self.format_now(index);
                    busy = true;
                }
                _ => {}
            }
        }
        busy
    }

    /// Bytes in files on a ready partition (C++ `usedBytes`).
    fn used_bytes(&self, index: usize) -> u32 {
        let device = self.device(index, false);
        let Ok(fs) = Filesystem::mount_device(&device) else {
            return 0;
        };
        let mut total = 0u32;
        let _ = fs.walk_with("/", |entry| {
            if entry.entry.ty == FileType::File {
                total = total.saturating_add(entry.entry.size);
            }
            Ok(())
        });
        total
    }

    /// Runs `f` with the `sec` partition as [`crate::lfs::Files`] (whole
    /// files, read back on write), `None` while it is not ready (probing,
    /// formatting, corrupt or no chip). Mounted for the call.
    pub fn with_sec_files<R>(
        &mut self,
        f: impl FnOnce(&mut dyn crate::lfs::Files) -> R,
    ) -> Option<R> {
        if !self.ready || self.parts[SEC].state != State::Ready {
            self.sec_fs = None;
            return None;
        }
        if self.sec_fs.is_none() {
            let mut fs = Filesystem::mount_device_mut(self.device(SEC, false)).ok()?;
            for dir in SEC_DIRS {
                if fs.as_filesystem().stat(dir).is_err() {
                    fs.create_dir(dir).ok()?;
                    fs.sync().ok()?;
                }
            }
            self.sec_fs = Some(fs);
        }
        let mut files = crate::lfs::LfsFiles {
            fs: self.sec_fs.as_mut()?,
            nrf52: true,
        };
        Some(f(&mut files))
    }

    /// `EXT` / `EXT STATUS`.
    pub fn status(&mut self) -> Reply {
        let mut out = Reply::new();
        if !self.ensure_probe() {
            let _ = out.push_str("OM EXT: no QSPI chip (probe failed)");
            return out;
        }
        let mut probe = [0u8; 8];
        let read_ok = self.flash.borrow_mut().read(0, &mut probe);
        let (jedec, capacity) = {
            let flash = self.flash.borrow();
            (flash.jedec(), flash.capacity())
        };
        let _ = writeln!(
            out,
            "OM EXT: JEDEC:{jedec:06X} {}KB id:{} rd:{}",
            capacity / 1024,
            if jedec == EXPECTED_JEDEC {
                "ok"
            } else {
                "MISMATCH"
            },
            if read_ok { "ok" } else { "FAIL" }
        );
        for index in 0..self.parts.len() {
            let part = self.parts[index];
            let _ = match part.state {
                State::Ready if part.raw => writeln!(
                    out,
                    "{}: OxiOTA v{} len {} T:{}KB",
                    part.name,
                    part.ota.0,
                    part.ota.1,
                    part.bytes / 1024
                ),
                State::Ready => {
                    let total = part.bytes / 1024;
                    let used = self.used_bytes(index) / 1024;
                    writeln!(
                        out,
                        "{}: U:{used} F:{} T:{total}KB",
                        part.name,
                        total.saturating_sub(used)
                    )
                }
                State::Erasing { next } => writeln!(
                    out,
                    "{}: formatting {}%",
                    part.name,
                    next * 100 / part.blocks().max(1)
                ),
                State::Formatting => writeln!(out, "{}: formatting 100%", part.name),
                State::Unchecked => writeln!(out, "{}: probing", part.name),
                State::Corrupt => writeln!(out, "{}: corrupt (EXT FORMAT)", part.name),
                State::Disabled => writeln!(out, "{}: disabled", part.name),
            };
        }
        if out.ends_with('\n') {
            out.pop();
        }
        out
    }

    fn index_of(which: &str) -> Option<usize> {
        if which.is_empty() || which.eq_ignore_ascii_case("ext") {
            Some(EXT)
        } else if which.eq_ignore_ascii_case("secondary") || which.eq_ignore_ascii_case("sec") {
            Some(SEC)
        } else if which.eq_ignore_ascii_case("ota") {
            Some(OTA)
        } else {
            None
        }
    }

    /// `EXT FORMAT [ext|secondary|all]`: starts the background erase.
    pub fn format(&mut self, which: &str) -> Reply {
        self.sec_fs = None;
        let mut out = Reply::new();
        if !self.ensure_probe() {
            let _ = out.push_str("OM EXT: no QSPI chip (probe failed)");
            return out;
        }
        let all = which.is_empty()
            || which.eq_ignore_ascii_case("all")
            || which.eq_ignore_ascii_case("both");
        let index = if all { None } else { Self::index_of(which) };
        if !all && index.is_none() {
            let _ = out.push_str("OM EXT: FORMAT ota|ext|secondary|all");
            return out;
        }
        for (i, part) in self.parts.iter_mut().enumerate() {
            if (all || index == Some(i)) && part.state != State::Disabled {
                part.state = State::Erasing { next: 0 };
            }
        }
        let name = match index {
            Some(i) => self.parts[i].name,
            None => "ota+ext+secondary",
        };
        let _ = write!(out, "OM EXT: formatting {name} (EXT shows progress)");
        out
    }

    /// `EXT TEST [ext|secondary]`: write, read back and remove a file.
    pub fn self_test(&mut self, which: &str) -> Reply {
        // It writes through a mount of its own.
        self.sec_fs = None;
        let mut out = Reply::new();
        if !self.ensure_probe() {
            let _ = out.push_str("OM EXT: no QSPI chip (probe failed)");
            return out;
        }
        let Some(index) = Self::index_of(which).filter(|&i| !self.parts[i].raw) else {
            let _ = out.push_str("OM EXT: TEST [ext|secondary]");
            return out;
        };
        let part = self.parts[index];
        if part.state != State::Ready {
            let why = match part.state {
                State::Erasing { .. } | State::Formatting => "formatting",
                State::Corrupt => "corrupt",
                _ => "probing",
            };
            let _ = write!(out, "OM EXT: {} not ready ({why})", part.name);
            return out;
        }
        const PAYLOAD: &[u8] = b"nexus-ext-ok-0123456789";
        const PATH: &str = "/selftest";
        let device = self.device(index, false);
        let result = (|| {
            let mut fs = Filesystem::mount_device_mut(device).map_err(|_| "open")?;
            fs.write_file(PATH, PAYLOAD).map_err(|_| "write")?;
            let back = fs.read_file(PATH).map_err(|_| "reopen");
            let _ = fs.remove_file(PATH);
            let _ = fs.sync();
            match back {
                Ok(back) if back == PAYLOAD => Ok(()),
                Ok(_) => Err("readback"),
                Err(stage) => Err(stage),
            }
        })();
        let _ = match result {
            Ok(()) => write!(out, "OM EXT: {} test ok ({}B)", part.name, PAYLOAD.len()),
            Err("readback") => write!(out, "OM EXT: {} test readback failed", part.name),
            Err(stage) => write!(out, "OM EXT: {} test {stage} failed", part.name),
        };
        out
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    /// A 2 MiB NOR flash in RAM, JEDEC of the Wio's P25Q16H.
    struct Fake {
        bytes: Vec<u8>,
    }

    impl ExtFlash for Fake {
        fn begin(&mut self) -> bool {
            true
        }
        fn jedec(&self) -> u32 {
            0x85_6015
        }
        fn capacity(&self) -> u32 {
            self.bytes.len() as u32
        }
        fn read(&mut self, address: u32, out: &mut [u8]) -> bool {
            let start = address as usize;
            out.copy_from_slice(&self.bytes[start..start + out.len()]);
            true
        }
        fn program(&mut self, address: u32, data: &[u8]) -> bool {
            for (byte, &new) in self.bytes[address as usize..].iter_mut().zip(data) {
                *byte &= new;
            }
            true
        }
        fn erase4k(&mut self, address: u32) -> bool {
            let start = address as usize;
            self.bytes[start..start + 4096].fill(0xFF);
            true
        }
    }

    fn run_until_idle(storage: &mut ExtStorage<Fake>) {
        let mut steps = 0;
        while storage.step(0) {
            steps += 1;
            assert!(steps < 2_000, "background work never finished");
        }
    }

    #[test]
    fn blank_flash_formats_and_tests() {
        let flash = alloc::boxed::Box::leak(alloc::boxed::Box::new(RefCell::new(Fake {
            bytes: vec![0xFF; 2 * 1024 * 1024],
        })));
        let mut storage = ExtStorage::new(flash);
        assert!(storage.step(0));
        assert!(storage.status().contains("ext: formatting 0%"));
        run_until_idle(&mut storage);
        assert_eq!(
            storage.status().as_str(),
            "OM EXT: JEDEC:856015 2048KB id:ok rd:ok\nota: OxiOTA v0 len 0 T:1024KB\next: U:0 F:256 T:256KB\nsec: U:0 F:768 T:768KB"
        );
        assert_eq!(
            &storage.flash.borrow().bytes[..16],
            b"OxiOTA\0\0\0\0\0\0\0\0\0\0"
        );
        assert_eq!(
            storage.self_test("ota").as_str(),
            "OM EXT: TEST [ext|secondary]"
        );
        assert_eq!(
            storage.self_test("sec").as_str(),
            "OM EXT: sec test ok (23B)"
        );
        assert_eq!(
            storage.self_test("nope").as_str(),
            "OM EXT: TEST [ext|secondary]"
        );
        assert_eq!(
            storage.format("ext").as_str(),
            "OM EXT: formatting ext (EXT shows progress)"
        );
        assert_eq!(
            storage.self_test("ext").as_str(),
            "OM EXT: ext not ready (formatting)"
        );
        assert_eq!(
            storage.format("bogus").as_str(),
            "OM EXT: FORMAT ota|ext|secondary|all"
        );
        run_until_idle(&mut storage);
        assert!(storage.status().contains("ext: U:0 F:256 T:256KB"));
    }

    #[test]
    fn garbage_is_corrupt_until_formatted() {
        let mut bytes = vec![0xFF; 2 * 1024 * 1024];
        bytes[..64].fill(0x5A);
        let flash = alloc::boxed::Box::leak(alloc::boxed::Box::new(RefCell::new(Fake { bytes })));
        let mut storage = ExtStorage::new(flash);
        run_until_idle(&mut storage);
        // Garbage at 0 is OxiOTA's now; ext (at 1 MiB) is blank and formats.
        assert!(storage.status().contains("ota: corrupt (EXT FORMAT)"));
        assert!(storage.status().contains("ext: U:0 F:256 T:256KB"));
        assert_eq!(
            storage.format("all").as_str(),
            "OM EXT: formatting ota+ext+secondary (EXT shows progress)"
        );
        run_until_idle(&mut storage);
        assert!(storage.status().contains("ota: OxiOTA v0 len 0 T:1024KB"));
        assert!(storage.status().contains("ext: U:0 F:256 T:256KB"));
    }

    #[test]
    fn a_kept_ota_header_and_a_corrupt_ext() {
        let mut bytes = vec![0xFF; 2 * 1024 * 1024];
        bytes[..16].copy_from_slice(&encode_ota_header(3, 123_456));
        bytes[MB as usize..MB as usize + 64].fill(0x5A);
        let flash = alloc::boxed::Box::leak(alloc::boxed::Box::new(RefCell::new(Fake { bytes })));
        let mut storage = ExtStorage::new(flash);
        run_until_idle(&mut storage);
        let status = storage.status();
        assert!(
            status.contains("ota: OxiOTA v3 len 123456 T:1024KB"),
            "{status}"
        );
        assert!(status.contains("ext: corrupt (EXT FORMAT)"), "{status}");
        // Formatting ext alone keeps the OTA image.
        storage.format("ext");
        run_until_idle(&mut storage);
        assert!(storage.status().contains("ota: OxiOTA v3 len 123456"));
        assert!(storage.status().contains("ext: U:0 F:256 T:256KB"));
    }

    #[test]
    fn sec_files_once_ready() {
        let flash = alloc::boxed::Box::leak(alloc::boxed::Box::new(RefCell::new(Fake {
            bytes: vec![0xFF; 2 * 1024 * 1024],
        })));
        let mut storage = ExtStorage::new(flash);
        assert!(storage.with_sec_files(|_| ()).is_none(), "not probed yet");
        run_until_idle(&mut storage);
        assert_eq!(
            storage.with_sec_files(|files| files.write("/a.bin", &[7; 300])),
            Some(true)
        );
        assert_eq!(
            storage.with_sec_files(|files| files.write("/extcontacts/0.bin", &[1; 8])),
            Some(true),
            "the folder is there"
        );
        let mut back = [0u8; 300];
        assert_eq!(
            storage.with_sec_files(|files| files.read("/a.bin", &mut back)),
            Some(Some(300))
        );
        assert_eq!(back, [7; 300]);
        assert!(
            storage.status().contains("sec: U:0 F:"),
            "{}",
            storage.status()
        );
        // The kept mount sees its own writes; a format starts over.
        assert_eq!(
            storage.with_sec_files(|files| files.size("/a.bin")),
            Some(Some(300))
        );
        storage.format("secondary");
        assert!(storage.with_sec_files(|_| ()).is_none(), "formatting");
        run_until_idle(&mut storage);
        assert_eq!(
            storage.with_sec_files(|files| files.size("/a.bin")),
            Some(None)
        );
        assert_eq!(
            storage.with_sec_files(|files| files.write("/extcontacts/1.bin", &[2; 8])),
            Some(true),
            "the folder is made again"
        );
    }

    #[test]
    fn layouts_are_cpps() {
        let layout = |ota, ext, sec| Layout { ota, ext, sec };
        assert_eq!(layout_for(2 * MB), layout(MB, 256 * KB, 768 * KB));
        assert_eq!(layout_for(8 * MB), layout(MB, 512 * KB, 6 * MB + 512 * KB));
        assert_eq!(layout_for(4 * MB), layout(MB, 768 * KB, 2304 * KB));
        assert_eq!(layout_for(16 * MB), layout(MB, 3840 * KB, 11520 * KB));
        assert_eq!(layout_for(MB), layout(0, 256 * KB, 768 * KB));
        assert_eq!(layout_for(512 * KB), layout(0, 128 * KB, 384 * KB));
        for capacity in [MB, 2 * MB, 3 * MB, 4 * MB, 8 * MB, 16 * MB] {
            let l = layout_for(capacity);
            assert!(l.ota + l.ext + l.sec <= capacity);
        }
    }

    #[test]
    fn ota_header_bytes() {
        let head = encode_ota_header(0x0102_0304, 0x0A0B_0C0D);
        assert_eq!(&head, b"OxiOTA\0\0\x04\x03\x02\x01\x0D\x0C\x0B\x0A");
        assert_eq!(
            parse_ota_header(&head),
            OtaHeader::Valid {
                version: 0x0102_0304,
                length: 0x0A0B_0C0D
            }
        );
        assert_eq!(parse_ota_header(&[0xFF; 16]), OtaHeader::Blank);
        let mut bad = head;
        bad[6] = 1;
        assert_eq!(parse_ota_header(&bad), OtaHeader::Other);
        bad = head;
        bad[0] = b'o';
        assert_eq!(parse_ota_header(&bad), OtaHeader::Other);
    }
}
