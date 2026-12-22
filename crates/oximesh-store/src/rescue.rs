// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Opening the preference filesystem for writing, rescuing what still reads
//! when that fails.
//!
//! littlefs's writable mount checks the whole filesystem, so one broken file
//! fails it even when everything else still reads (the X1, 2026-11-30: a
//! reset during a page rewrite lost `config.proto`). Then every file that
//! reads goes onto a freshly formatted filesystem (Jenny, 2026-11-30: a
//! partly readable filesystem is always rescued). Generic over the block
//! device, so the host tests run the firmware's exact sequence.

use alloc::vec::Vec;

use heapless::String;
use littlefs_rust::{BlockDevice, Error, Filesystem, FilesystemMut};

use crate::lfs::{read_readable_files, WriteError};
use crate::nrf_migration::write_files;
use crate::MAX_PATH_LEN;

/// A filesystem open for writing.
pub enum Opened<D: BlockDevice + 'static> {
    /// It mounted as it was.
    Mounted(FilesystemMut<D>),
    /// It only mounted read-only: `kept` files were rescued onto a fresh
    /// filesystem, the paths in `lost` did not read.
    Rescued {
        /// The fresh filesystem, holding the rescued files.
        fs: FilesystemMut<D>,
        /// Files carried over.
        kept: usize,
        /// Files that did not read.
        lost: Vec<String<MAX_PATH_LEN>>,
    },
}

/// Why the filesystem could not be opened.
#[derive(Debug)]
pub enum RescueError {
    /// Neither mount works: nothing to rescue (AUTOFORMAT's case).
    Unreadable(Error),
    /// The rescue itself failed while formatting or writing back.
    Write(WriteError),
}

impl From<Error> for RescueError {
    fn from(error: Error) -> Self {
        Self::Write(error.into())
    }
}

impl From<WriteError> for RescueError {
    fn from(error: WriteError) -> Self {
        Self::Write(error)
    }
}

/// Mounts for writing; when that fails but the filesystem still mounts
/// read-only, rescues every readable file onto a fresh one. `device` hands
/// out a handle on the same flash each time (a failed mount consumes its
/// handle); `wipe` blanks the region before the format (on nRF, whole page
/// erases, far quicker than block by block).
pub fn open_or_rescue<D: BlockDevice + 'static>(
    mut device: impl FnMut() -> D,
    wipe: impl FnOnce(&mut D) -> Result<(), Error>,
) -> Result<Opened<D>, RescueError> {
    let error = match Filesystem::mount_device_mut(device()) {
        Ok(fs) => return Ok(Opened::Mounted(fs)),
        Err(error) => error,
    };
    let (files, lost) = {
        let reader = device();
        let readable =
            Filesystem::mount_device(&reader).map_err(|_| RescueError::Unreadable(error))?;
        // A root that cannot be listed leaves nothing known to be safe to
        // wipe: refuse, as when it does not mount at all (review ST-02).
        read_readable_files(&readable).map_err(RescueError::Unreadable)?
    };
    let mut fresh = device();
    wipe(&mut fresh)?;
    Filesystem::format_device(&mut fresh)?;
    let mut fs = Filesystem::mount_device_mut(fresh)?;
    write_files(&mut fs, &files)?;
    Ok(Opened::Rescued {
        fs,
        kept: files.len(),
        lost,
    })
}
