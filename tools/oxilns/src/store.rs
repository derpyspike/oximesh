// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The files: `nodes.json` with the keys and counters, one file with every
//! reading per node, and `frames.jsonl` with every message on the air.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::gps::Position;
use crate::server::{Book, FrameLine, Reading};
use crate::traffic::Traffic;

pub struct Store {
    directory: PathBuf,
}

impl Store {
    pub fn open(directory: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(directory.join("history"))?;
        Ok(Self { directory })
    }

    /// `None` at the very first start. A file that cannot be read is an error:
    /// starting without it would lose every key.
    pub fn load(&self) -> io::Result<Option<Book>> {
        match fs::read(self.directory.join("nodes.json")) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Replaces the file as a whole, so that a power cut leaves the old one.
    pub fn save(&self, book: &Book) -> io::Result<()> {
        let new = self.directory.join("nodes.json.new");
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        let mut file = options.open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(book)?)?;
        file.sync_all()?;
        fs::rename(new, self.directory.join("nodes.json"))
    }

    /// Where the gateway was; it may take long to find that out again.
    pub fn load_position(&self) -> Option<Position> {
        let bytes = fs::read(self.directory.join("position.json")).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save_position(&self, position: &Position) -> io::Result<()> {
        fs::write(
            self.directory.join("position.json"),
            serde_json::to_vec(position)?,
        )
    }

    fn history_file(&self, eui: &str) -> PathBuf {
        self.directory.join("history").join(format!("{eui}.jsonl"))
    }

    pub fn append(&self, eui: &str, reading: &Reading) -> io::Result<()> {
        append(&self.history_file(eui), std::slice::from_ref(reading))
    }

    /// The readings since `from`; `eui` has to be one we know.
    pub fn history(&self, eui: &str, from: u64) -> io::Result<Vec<Reading>> {
        let mut readings = Vec::new();
        read(&self.history_file(eui), |reading: Reading| {
            if reading.time >= from {
                readings.push(reading);
            }
        })?;
        Ok(readings)
    }

    fn frames_file(&self) -> PathBuf {
        self.directory.join("frames.jsonl")
    }

    pub fn append_frames(&self, frames: &[FrameLine]) -> io::Result<()> {
        append(&self.frames_file(), frames)
    }

    /// Every message so far, the oldest first.
    pub fn frames(&self, each: impl FnMut(FrameLine)) -> io::Result<()> {
        read(&self.frames_file(), each)
    }

    /// What was on the air since `from`.
    pub fn traffic(&self, from: u64) -> io::Result<Traffic> {
        let mut traffic = Traffic::default();
        self.frames(|frame| {
            if frame.time >= from {
                traffic.add(&frame);
            }
        })?;
        Ok(traffic)
    }
}

/// Adds one line for each of `items`.
fn append<T: Serialize>(path: &Path, items: &[T]) -> io::Result<()> {
    let mut lines = Vec::new();
    for item in items {
        serde_json::to_writer(&mut lines, item)?;
        lines.push(b'\n');
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&lines)
}

/// Every line of a file, which may not be there yet.
fn read<T: DeserializeOwned>(path: &Path, mut each: impl FnMut(T)) -> io::Result<()> {
    let file = match File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        file => file?,
    };
    for line in BufReader::new(file).lines() {
        // A power cut can leave half a line.
        if let Ok(item) = serde_json::from_str(&line?) {
            each(item);
        }
    }
    Ok(())
}
