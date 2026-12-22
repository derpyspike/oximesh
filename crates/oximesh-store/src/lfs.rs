// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Verified writes on LittleFS.
//!
//! LittleFS is copy-on-write: replacing a file writes the new data first and
//! then switches to it in one metadata commit, so a power cut leaves the old
//! file or the new one, never a mix. What it cannot catch is flash that
//! programs wrongly. C++ `SafeFile` reads every write back for that reason;
//! [`write_verified`] does the same.

use alloc::vec::Vec;
use oximesh_proto::Codec;

use heapless::String;
use littlefs_rust::{BlockDevice, Config, Error, FileType, Filesystem, FilesystemMut};

use crate::MAX_PATH_LEN;

/// Why a verified write failed.
#[derive(Debug, PartialEq, Eq)]
pub enum WriteError {
    /// LittleFS rejected the write, the sync or the read-back.
    Filesystem(Error),
    /// The file reads back different from what was written.
    Mismatch,
    /// The message does not fit the 4 KiB encode buffer.
    Encode,
}

impl From<Error> for WriteError {
    fn from(error: Error) -> Self {
        Self::Filesystem(error)
    }
}

/// Writes `data` to `path`, syncs, and checks that it reads back unchanged.
#[inline(never)]
pub fn write_verified<D: BlockDevice + 'static>(
    fs: &mut FilesystemMut<D>,
    path: &str,
    data: &[u8],
) -> Result<(), WriteError> {
    // Nothing to write when the file already holds exactly this (an app
    // resending unchanged settings): every write costs flash erases.
    if fs
        .as_filesystem()
        .stat(path)
        .is_ok_and(|entry| entry.size as usize == data.len())
        && reads_back_as(fs, path, data)?
    {
        return Ok(());
    }
    fs.write_file(path, data)?;
    fs.sync()?;
    if reads_back_as(fs, path, data)? {
        Ok(())
    } else {
        Err(WriteError::Mismatch)
    }
}

/// Compares the file at `path` with `expected`, a small chunk at a time so a
/// large file (the node database) needs no second copy in RAM.
fn reads_back_as<D: BlockDevice + 'static>(
    fs: &FilesystemMut<D>,
    path: &str,
    expected: &[u8],
) -> Result<bool, Error> {
    let view = fs.as_filesystem();
    if view.stat(path)?.size as usize != expected.len() {
        return Ok(false);
    }
    let mut chunk = [0u8; 128];
    for (index, part) in expected.chunks(chunk.len()).enumerate() {
        let read = view.read_file_at(path, index * chunk.len(), &mut chunk[..part.len()])?;
        if &chunk[..read] != part {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A whole file carried from one filesystem into another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    /// Absolute path, such as `/prefs/config.proto`.
    pub path: String<MAX_PATH_LEN>,
    /// The file contents.
    pub data: Vec<u8>,
}

/// A read-only block device over bytes in memory, such as memory-mapped
/// flash. Programming and erasing are refused.
pub struct SliceDevice<'a> {
    /// The image.
    pub bytes: &'a [u8],
    /// Its geometry.
    pub config: Config,
}

impl BlockDevice for SliceDevice<'_> {
    fn config(&self) -> Config {
        self.config
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        let start = (block as usize)
            .checked_mul(self.config.block_size)
            .and_then(|start| start.checked_add(off))
            .ok_or(Error::OutOfBounds)?;
        let bytes = self
            .bytes
            .get(start..start.checked_add(out.len()).ok_or(Error::OutOfBounds)?)
            .ok_or(Error::OutOfBounds)?;
        out.copy_from_slice(bytes);
        Ok(())
    }

    fn prog(&mut self, _: u32, _: usize, _: &[u8]) -> littlefs_rust::Result<()> {
        Err(Error::Unsupported)
    }

    fn erase(&mut self, _: u32) -> littlefs_rust::Result<()> {
        Err(Error::Unsupported)
    }
}

/// Any block device behind one type. littlefs is generic over its device,
/// so every device type compiles a full copy of it; boards that mount more
/// than one kind (internal flash and QSPI) share this one instead.
pub struct DynDevice<'a>(alloc::boxed::Box<dyn BlockDevice + 'a>);

impl<'a> DynDevice<'a> {
    /// Boxes `device`.
    pub fn new(device: impl BlockDevice + 'a) -> Self {
        Self(alloc::boxed::Box::new(device))
    }
}

impl BlockDevice for DynDevice<'_> {
    fn config(&self) -> Config {
        self.0.config()
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        self.0.read(block, off, out)
    }

    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
        self.0.prog(block, off, data)
    }

    fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
        self.0.erase(block)
    }

    fn sync(&mut self) -> littlefs_rust::Result<()> {
        self.0.sync()
    }
}

/// A borrowed device, to put in a [`DynDevice`] for a while.
pub struct Borrowed<'a, D: BlockDevice>(pub &'a mut D);

impl<D: BlockDevice> BlockDevice for Borrowed<'_, D> {
    fn config(&self) -> Config {
        self.0.config()
    }

    fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
        self.0.read(block, off, out)
    }

    fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
        self.0.prog(block, off, data)
    }

    fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
        self.0.erase(block)
    }

    fn sync(&mut self) -> littlefs_rust::Result<()> {
        self.0.sync()
    }
}

/// Reads every regular file of a mounted filesystem.
pub fn read_all_files(fs: &Filesystem<'_>) -> Result<Vec<StoredFile>, Error> {
    let mut files = Vec::new();
    for entry in fs.walk("/")? {
        if entry.entry.ty != FileType::File {
            continue;
        }
        let path = String::try_from(entry.path.as_str()).map_err(|_| Error::NameTooLong)?;
        files.push(StoredFile {
            data: fs.read_file(&path)?,
            path,
        });
    }
    Ok(files)
}

/// Reads every regular file it can: what reads goes into the first list,
/// the paths that do not into the second (rescuing a filesystem whose one
/// broken file stops it from mounting for writing).
///
/// The walk goes directory by directory, so a broken directory loses only
/// its own entries (listed in `lost` with a trailing `/`), and a path too
/// long to keep is listed in `lost` (cut) rather than silently dropped.
/// Only a root that cannot be listed is an error: then nothing is known to
/// be safe to wipe (review ST-02).
pub fn read_readable_files(
    fs: &Filesystem<'_>,
) -> Result<(Vec<StoredFile>, Vec<String<MAX_PATH_LEN>>), littlefs_rust::Error> {
    let mut files = Vec::new();
    let mut lost = Vec::new();
    let root = fs.read_dir("/")?;
    collect_dir(fs, "/", root, &mut files, &mut lost, 0);
    Ok((files, lost))
}

/// Deepest directory nesting the rescue follows (the preference tree is two
/// levels deep).
const MAX_RESCUE_DEPTH: usize = 8;

fn lost_path(path: &str) -> String<MAX_PATH_LEN> {
    let mut cut = String::new();
    for ch in path.chars() {
        if cut.push(ch).is_err() {
            break;
        }
    }
    cut
}

fn collect_dir(
    fs: &Filesystem<'_>,
    dir: &str,
    mut entries: Vec<littlefs_rust::DirEntry>,
    files: &mut Vec<StoredFile>,
    lost: &mut Vec<String<MAX_PATH_LEN>>,
    depth: usize,
) {
    entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    for entry in entries {
        let mut child = alloc::string::String::from(dir.trim_end_matches('/'));
        child.push('/');
        child.push_str(&entry.name);
        match entry.ty {
            FileType::File => {
                let Ok(path) = String::try_from(child.as_str()) else {
                    lost.push(lost_path(&child));
                    continue;
                };
                match fs.read_file(&path) {
                    Ok(data) => files.push(StoredFile { data, path }),
                    Err(_) => lost.push(path),
                }
            }
            FileType::Dir => match fs.read_dir(&child) {
                Ok(inner) if depth < MAX_RESCUE_DEPTH => {
                    collect_dir(fs, &child, inner, files, lost, depth + 1);
                }
                _ => {
                    child.push('/');
                    lost.push(lost_path(&child));
                }
            },
        }
    }
}

/// Largest encoded preference file (`NodeDatabase` is written from the heap).
pub const MESSAGE_BUFFER: usize = 4096;

/// Encodes a protobuf `message` and writes it to `path`, verified.
///
/// The storage code's one 4 KiB encode buffer lives in this frame. Kept out
/// of line: inlined, every caller reserved its own copy on the stack.
#[inline(never)]
pub fn write_message<D: BlockDevice + 'static, M: Codec>(
    fs: &mut FilesystemMut<D>,
    path: &str,
    message: &M,
) -> Result<(), WriteError> {
    let mut buffer = heapless::Vec::<u8, MESSAGE_BUFFER>::new();
    message
        .encode_buf(&mut micropb::PbEncoder::new(oximesh_proto::BufWriter::new(
            &mut buffer,
        )))
        .map_err(|_| WriteError::Encode)?;
    write_verified(fs, path, &buffer)
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    crc
}

/// Feeds the encoder into a LittleFS file 256 bytes at a time, keeping a
/// CRC of what went out for the read-back.
struct StreamSink<'w, 'fs, D: BlockDevice + 'static> {
    file: &'w mut littlefs_rust::FileWriter<'fs, D>,
    buffer: heapless::Vec<u8, 256>,
    crc: u32,
    len: usize,
}

impl<D: BlockDevice + 'static> StreamSink<'_, '_, D> {
    fn flush(&mut self) -> Result<(), Error> {
        if !self.buffer.is_empty() {
            self.file.write_all(&self.buffer)?;
            self.buffer.clear();
        }
        Ok(())
    }
}

impl<D: BlockDevice + 'static> micropb::PbWrite for StreamSink<'_, '_, D> {
    type Error = Error;

    fn pb_write(&mut self, data: &[u8]) -> Result<(), Error> {
        self.crc = crc32_update(self.crc, data);
        self.len += data.len();
        if self.buffer.len() + data.len() > self.buffer.capacity() {
            self.flush()?;
        }
        if data.len() >= self.buffer.capacity() {
            return self.file.write_all(data);
        }
        let _ = self.buffer.extend_from_slice(data);
        Ok(())
    }
}

/// Encodes `message` straight into `path` with no buffer the size of the
/// file (the node database is about 29 KB): written to `path.tmp`, read back
/// against the CRC of what was encoded, then renamed over `path`, so a
/// failed save leaves the old file (C++ `SafeFile`).
#[inline(never)]
pub fn write_message_streamed<D: BlockDevice + 'static, M: micropb::MessageEncode>(
    fs: &mut FilesystemMut<D>,
    path: &str,
    message: &M,
) -> Result<(), WriteError> {
    let mut temp: String<{ MAX_PATH_LEN + 4 }> = String::new();
    temp.push_str(path).map_err(|_| Error::NameTooLong)?;
    temp.push_str(".tmp").map_err(|_| Error::NameTooLong)?;
    match fs.remove_file(&temp) {
        Ok(()) | Err(Error::NotFound) => {}
        Err(error) => return Err(error.into()),
    }
    let (crc, len) = {
        let mut file = fs.create_file_writer(&temp)?;
        let mut sink = StreamSink {
            file: &mut file,
            buffer: heapless::Vec::new(),
            crc: 0xFFFF_FFFF,
            len: 0,
        };
        let mut encoder = micropb::PbEncoder::new(&mut sink);
        let encoded = message.encode(&mut encoder);
        let flushed = sink.flush();
        let (crc, len) = (sink.crc, sink.len);
        let closed = file.close();
        encoded.map_err(|error| match error {
            _ if len == 0 => WriteError::Encode,
            error => WriteError::Filesystem(error),
        })?;
        flushed?;
        closed?;
        (crc, len)
    };
    fs.sync()?;
    let view = fs.as_filesystem();
    if view.stat(&temp)?.size as usize != len {
        return Err(WriteError::Mismatch);
    }
    let mut chunk = [0u8; 128];
    let mut offset = 0;
    let mut read_crc = 0xFFFF_FFFF;
    while offset < len {
        let n = view.read_file_at(&temp, offset, &mut chunk[..(len - offset).min(128)])?;
        if n == 0 {
            return Err(WriteError::Mismatch);
        }
        read_crc = crc32_update(read_crc, &chunk[..n]);
        offset += n;
    }
    if read_crc != crc {
        return Err(WriteError::Mismatch);
    }
    fs.rename_file(&temp, path)?;
    fs.sync()?;
    Ok(())
}

/// Feeds a protobuf decoder from a file 256 bytes at a time, so a large
/// file (the node database) is never held in RAM whole.
pub struct FileReader<'a> {
    fs: &'a Filesystem<'a>,
    path: &'a str,
    offset: usize,
    buffer: [u8; 256],
    start: usize,
    end: usize,
}

impl micropb::PbRead for FileReader<'_> {
    type Error = Error;

    fn pb_read_chunk(&mut self) -> Result<&[u8], Error> {
        if self.start == self.end {
            let read = self
                .fs
                .read_file_at(self.path, self.offset, &mut self.buffer)?;
            self.offset += read;
            self.start = 0;
            self.end = read;
        }
        Ok(&self.buffer[self.start..self.end])
    }

    fn pb_advance(&mut self, bytes: usize) {
        self.start = (self.start + bytes).min(self.end);
    }
}

/// Decodes the file at `path` bit by bit: `decode` gets a decoder over the
/// file and its length. `Err(NotFound)` when there is no such file.
pub fn decode_file_streamed<'a, R>(
    fs: &'a Filesystem<'a>,
    path: &'a str,
    decode: impl FnOnce(&mut micropb::PbDecoder<FileReader<'a>>, usize) -> R,
) -> Result<R, Error> {
    let len = fs.stat(path)?.size as usize;
    let reader = FileReader {
        fs,
        path,
        offset: 0,
        buffer: [0; 256],
        start: 0,
        end: 0,
    };
    Ok(decode(&mut micropb::PbDecoder::new(reader), len))
}

/// Every regular file in `/` and one directory level below it, as
/// (path, size), in littlefs order: what C++ `getFiles("/", 1)` lists.
pub fn list_files(fs: &Filesystem<'_>) -> Result<Vec<(alloc::string::String, u32)>, Error> {
    let mut files = Vec::new();
    for entry in fs.walk("/")? {
        let depth = entry.path.matches('/').count();
        if entry.entry.ty == FileType::File && depth <= 2 {
            files.push((entry.path, entry.entry.size));
        }
    }
    Ok(files)
}

/// Bytes in use and in total, counting whole blocks like ESP32 LittleFS
/// `usedBytes()` / `totalBytes()`.
pub fn usage(fs: &Filesystem<'_>) -> Result<(u32, u32), Error> {
    let used = fs.used_blocks()?;
    let block = fs.limits().block_size;
    let in_use = used.iter().filter(|&&used| used).count() as u32;
    Ok((in_use * block, used.len() as u32 * block))
}

/// File access for the Nexus file commands (`LS`, `FS`, `CAT`, `RM`,
/// `LOAD`, `VAULT`), run by the storage task.
pub trait Files {
    /// Every file in `/` and one directory below, as (path, size), in
    /// filesystem order (C++ `getFiles("/", 1)`).
    fn visit(&mut self, visit: &mut dyn FnMut(&str, u32));
    /// A file's size, or `None` when it does not exist.
    fn size(&mut self, path: &str) -> Option<u32>;
    /// Reads a file into `buf`, which must be big enough; the length read.
    fn read(&mut self, path: &str, buf: &mut [u8]) -> Option<usize>;
    /// Removes a file; false when that failed.
    fn remove(&mut self, path: &str) -> bool;
    /// Writes a whole file, read back to verify; false when that failed.
    fn write(&mut self, path: &str, data: &[u8]) -> bool;
    /// Bytes used and in total.
    fn usage(&mut self) -> (u32, u32);
    /// Reads up to `buf.len()` bytes from `offset` (XModem); the length
    /// read, 0 at the end, `None` without the file.
    fn read_at(&mut self, _path: &str, _offset: u32, _buf: &mut [u8]) -> Option<usize> {
        None
    }
    /// Appends `data`; `create` first starts the file empty (XModem).
    fn append(&mut self, _path: &str, _data: &[u8], _create: bool) -> bool {
        false
    }
    /// True on nRF52, where C++ words the FS report differently.
    fn is_nrf52(&self) -> bool;
}

/// [`Files`] over a mounted littlefs.
pub struct LfsFiles<'a, D: BlockDevice + 'static> {
    /// The filesystem.
    pub fs: &'a mut FilesystemMut<D>,
    /// Running on nRF52.
    pub nrf52: bool,
}

impl<D: BlockDevice + 'static> Files for LfsFiles<'_, D> {
    fn visit(&mut self, visit: &mut dyn FnMut(&str, u32)) {
        for (path, size) in list_files(self.fs.as_filesystem()).unwrap_or_default() {
            visit(&path, size);
        }
    }

    fn size(&mut self, path: &str) -> Option<u32> {
        let entry = self.fs.as_filesystem().stat(path).ok()?;
        (entry.ty == FileType::File).then_some(entry.size)
    }

    fn read(&mut self, path: &str, buf: &mut [u8]) -> Option<usize> {
        self.fs.as_filesystem().read_file_into(path, buf).ok()
    }

    fn remove(&mut self, path: &str) -> bool {
        self.fs.remove_file(path).is_ok() && self.fs.sync().is_ok()
    }

    fn write(&mut self, path: &str, data: &[u8]) -> bool {
        write_verified(self.fs, path, data).is_ok()
    }

    fn usage(&mut self) -> (u32, u32) {
        usage(self.fs.as_filesystem()).unwrap_or((0, 0))
    }

    // Only with XModem: through `dyn Files` the vtable links these (and
    // littlefs's append path, ~5 KB) into every image otherwise.
    #[cfg(feature = "xmodem")]
    fn read_at(&mut self, path: &str, offset: u32, buf: &mut [u8]) -> Option<usize> {
        self.fs
            .as_filesystem()
            .read_file_at(path, offset as usize, buf)
            .ok()
    }

    #[cfg(feature = "xmodem")]
    fn append(&mut self, path: &str, data: &[u8], create: bool) -> bool {
        if create && self.fs.write_file(path, &[]).is_err() {
            return false;
        }
        self.fs.append_file(path, data).is_ok()
    }

    fn is_nrf52(&self) -> bool {
        self.nrf52
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use littlefs_rust::{Config, Filesystem, MemoryBlockDevice};

    use super::*;

    const CONFIG: Config = Config {
        block_size: 4096,
        block_count: 32,
    };

    #[cfg(feature = "xmodem")]
    #[test]
    fn files_append_and_read_at_offsets() {
        let mut fs = mounted();
        let mut files = LfsFiles {
            fs: &mut fs,
            nrf52: false,
        };
        let data: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        assert!(files.append("/up.bin", &data[..128], true));
        assert!(files.append("/up.bin", &data[128..], false));
        assert_eq!(files.size("/up.bin"), Some(300));
        let mut chunk = [0u8; 128];
        assert_eq!(files.read_at("/up.bin", 256, &mut chunk), Some(44));
        assert_eq!(&chunk[..44], &data[256..]);
        assert_eq!(files.read_at("/up.bin", 300, &mut chunk), Some(0));
        // `create` starts over.
        assert!(files.append("/up.bin", b"new", true));
        assert_eq!(files.size("/up.bin"), Some(3));
    }

    fn mounted() -> FilesystemMut<MemoryBlockDevice> {
        let mut device = MemoryBlockDevice::new_erased(CONFIG).expect("device");
        Filesystem::format_device(&mut device).expect("format");
        Filesystem::mount_device_mut(device).expect("mount")
    }

    /// A RAM flash that counts what reaches it.
    struct Counting {
        inner: MemoryBlockDevice,
        writes: std::rc::Rc<core::cell::Cell<u32>>,
    }

    impl BlockDevice for Counting {
        fn config(&self) -> Config {
            self.inner.config()
        }
        fn read(&self, block: u32, off: usize, out: &mut [u8]) -> littlefs_rust::Result<()> {
            self.inner.read(block, off, out)
        }
        fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> littlefs_rust::Result<()> {
            self.writes.set(self.writes.get() + 1);
            self.inner.prog(block, off, data)
        }
        fn erase(&mut self, block: u32) -> littlefs_rust::Result<()> {
            self.writes.set(self.writes.get() + 1);
            self.inner.erase(block)
        }
    }

    #[test]
    fn an_unchanged_file_is_not_written_again() {
        let mut device = MemoryBlockDevice::new_erased(CONFIG).expect("device");
        Filesystem::format_device(&mut device).expect("format");
        let writes = std::rc::Rc::new(core::cell::Cell::new(0));
        let mut fs = Filesystem::mount_device_mut(Counting {
            inner: device,
            writes: writes.clone(),
        })
        .expect("mount");
        write_verified(&mut fs, "/config.proto", &[7; 191]).unwrap();
        let first = writes.get();
        assert!(first > 0);
        write_verified(&mut fs, "/config.proto", &[7; 191]).unwrap();
        assert_eq!(writes.get(), first, "the same contents reach no flash");
        write_verified(&mut fs, "/config.proto", &[8; 191]).unwrap();
        assert!(writes.get() > first, "a change is written");
        assert_eq!(
            fs.as_filesystem().read_file("/config.proto").unwrap(),
            [8; 191]
        );
    }

    #[test]
    fn lists_two_levels_and_counts_blocks() {
        let mut fs = mounted();
        fs.create_dir("/prefs").unwrap();
        fs.create_dir("/prefs/deep").unwrap();
        fs.write_file("/nexus.bin", &[1; 10]).unwrap();
        fs.write_file("/prefs/config.proto", &[2; 300]).unwrap();
        fs.write_file("/prefs/deep/hidden", &[3; 5]).unwrap();
        fs.sync().unwrap();
        let files = list_files(fs.as_filesystem()).unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|(path, size)| (path.as_str(), *size))
            .collect();
        assert_eq!(names, [("/nexus.bin", 10), ("/prefs/config.proto", 300)]);
        let (used, total) = usage(fs.as_filesystem()).unwrap();
        assert_eq!(total, 32 * 4096);
        assert!(used >= 4 * 4096 && used < total, "{used}");
    }

    /// Review ST-02: every file reads in, nested ones too, and a path too
    /// long to carry is reported lost instead of silently left behind.
    #[test]
    fn readable_files_include_nested_ones_and_report_long_paths() {
        let mut fs = mounted();
        fs.create_dir("/prefs").unwrap();
        fs.write_file("/nexus.bin", &[1; 10]).unwrap();
        fs.write_file("/prefs/config.proto", &[2; 30]).unwrap();
        let long = "/prefs/a_file_name_far_too_long_for_the_path_buffer.bin";
        assert!(long.len() > crate::MAX_PATH_LEN);
        fs.write_file(long, &[3; 5]).unwrap();
        fs.sync().unwrap();
        let (files, lost) = read_readable_files(fs.as_filesystem()).unwrap();
        let paths: Vec<_> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["/nexus.bin", "/prefs/config.proto"]);
        assert_eq!(lost.len(), 1);
        assert!(long.starts_with(lost[0].as_str()));
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31) ^ seed)
            .collect()
    }

    #[test]
    fn small_and_large_files_verify() {
        let mut fs = mounted();
        for len in [0, 1, 127, 128, 129, 5000, 20_000] {
            let data = pattern(len, 7);
            write_verified(&mut fs, "/file.bin", &data).expect("verified write");
            assert_eq!(fs.read_file("/file.bin").unwrap(), data);
        }
    }

    #[test]
    fn overwriting_with_shorter_data_verifies_the_new_contents() {
        let mut fs = mounted();
        write_verified(&mut fs, "/file.bin", &pattern(9000, 1)).unwrap();
        let shorter = pattern(300, 2);
        write_verified(&mut fs, "/file.bin", &shorter).unwrap();
        assert_eq!(fs.read_file("/file.bin").unwrap(), shorter);
    }

    #[test]
    fn streamed_messages_replace_the_file_and_match_the_encoder() {
        use micropb::MessageEncode as _;
        use oximesh_proto::meshtastic::{NodeDatabase, NodeInfoLite};
        let mut fs = mounted();
        fs.create_dir("/prefs").unwrap();
        write_verified(&mut fs, "/prefs/nodes.proto", &pattern(500, 9)).unwrap();
        let mut nodes = NodeDatabase::default();
        nodes.set_version(24);
        for num in 0..120u32 {
            let mut node = NodeInfoLite::default();
            node.set_num(0x1000_0000 + num).set_snr(num as f32 / 4.0);
            if nodes.nodes.push(node).is_err() {
                break;
            }
        }
        write_message_streamed(&mut fs, "/prefs/nodes.proto", &nodes).expect("streamed");
        let mut expected = Vec::new();
        nodes
            .encode(&mut micropb::PbEncoder::new(VecWriter(&mut expected)))
            .unwrap();
        assert!(expected.len() > 1000);
        assert_eq!(fs.read_file("/prefs/nodes.proto").unwrap(), expected);
        assert!(fs.as_filesystem().stat("/prefs/nodes.proto.tmp").is_err());
    }

    struct VecWriter<'a>(&'a mut Vec<u8>);

    impl micropb::PbWrite for VecWriter<'_> {
        type Error = ();
        fn pb_write(&mut self, data: &[u8]) -> Result<(), ()> {
            self.0.extend_from_slice(data);
            Ok(())
        }
    }

    #[test]
    fn a_different_file_does_not_read_back_as_expected() {
        let mut fs = mounted();
        write_verified(&mut fs, "/file.bin", &pattern(4000, 3)).unwrap();
        assert!(!reads_back_as(&fs, "/file.bin", &pattern(4000, 4)).unwrap());
        assert!(!reads_back_as(&fs, "/file.bin", &pattern(3999, 3)).unwrap());
    }
}
