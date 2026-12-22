// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! OxiCore contacts beyond the 32 in RAM, on the external flash's `sec`
//! partition (Jenny, 2026-12-02; boards with QSPI flash and the
//! `ext-contacts` feature: X1, Wio L1, XIAO kit).
//!
//! A contact pushed out of RAM is kept here instead of forgotten, up to
//! [`MAX`]; a frame or command that needs it (a DM, its ADVERT, a send from
//! either app) brings it back into RAM first. Kept in 16 files by the first
//! hex digit of the key, `/extcontacts/0.bin` .. `f.bin`, so a change
//! rewrites one small file and an incoming DM (which names its sender by the
//! key's first byte) reads one. Each file: [`MAGIC`], then 256-byte records.
//!
//! An index in RAM (key prefix, node number, last change, favourite) says
//! what is here without reading the flash. Reads happen where they are
//! needed (radio or BLE task, never inside a critical section); writes are
//! queued and made by the external flash task ([`service`]).

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_meshcore::companion::{Contact, Name, FLAG_FAVOURITE, SAVED_ADVERT_MAX};
use oximesh_store::lfs::Files;

use crate::state;

/// Built in.
pub const ENABLED: bool = cfg!(feature = "ext-contacts");
/// Contacts kept on flash (Jenny, 2026-12-02), besides the 32 in RAM.
pub const MAX: usize = 256;
/// One record.
pub const RECORD: usize = 256;
const SHARDS: usize = 16;
const MAGIC: &[u8; 4] = b"OXC1";
const USED: u8 = 0xC5;
const PREFIX: usize = 8;

// Record layout.
const KEY: usize = 1;
const NAME: usize = 33;
const NAME_LEN: usize = 40;
const FLAGS: usize = 73;
const NODE: usize = 74;
const ADVERT_TIME: usize = 78;
const LAT: usize = 82;
const LON: usize = 86;
const HAS_POSITION: usize = 90;
const LASTMOD: usize = 91;
const ADVERT_LEN: usize = 95;
const ADVERT: usize = 96;
/// `ADV_TYPE_*` (2026-12-11), after the longest ADVERT; 0 in older records
/// (chat). Learned paths are not kept here: a contact brought back floods
/// its requests until it sends a path again.
const KIND: usize = ADVERT + SAVED_ADVERT_MAX;
const _: () = assert!(KIND < RECORD);

/// A record: the contact and its last ADVERT payload.
pub type Record = [u8; RECORD];

/// What the index knows of a contact on flash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    prefix: [u8; PREFIX],
    node_num: u32,
    lastmod: u32,
    favourite: bool,
}

/// A queued change to one file.
enum Op {
    Put(Box<Record>),
    Remove([u8; PREFIX]),
}

struct Live {
    loaded: bool,
    index: Vec<Entry>,
    pending: Vec<Op>,
}

static LIVE: Mutex<RefCell<Live>> = Mutex::new(RefCell::new(Live {
    loaded: false,
    index: Vec::new(),
    pending: Vec::new(),
}));

fn with<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    critical_section::with(|cs| f(&mut LIVE.borrow(cs).borrow_mut()))
}

fn shard_of(key0: u8) -> usize {
    usize::from(key0 >> 4)
}

fn path(shard: usize) -> heapless::String<20> {
    let mut path = heapless::String::new();
    let _ = core::fmt::Write::write_fmt(
        &mut path,
        format_args!("/extcontacts/{:x}.bin", shard & 0xF),
    );
    path
}

fn prefix_of(key: &[u8]) -> [u8; PREFIX] {
    let mut prefix = [0u8; PREFIX];
    prefix.copy_from_slice(&key[..PREFIX]);
    prefix
}

/// A contact and its ADVERT as a record.
pub fn encode(contact: &Contact, advert: &[u8]) -> Record {
    let mut record = [0u8; RECORD];
    record[0] = USED;
    record[KEY..KEY + 32].copy_from_slice(&contact.public_key);
    let name = contact.name.as_bytes();
    let n = name.len().min(NAME_LEN - 1);
    record[NAME..NAME + n].copy_from_slice(&name[..n]);
    record[FLAGS] = contact.app_flags;
    record[NODE..NODE + 4].copy_from_slice(&contact.node_num.to_le_bytes());
    record[ADVERT_TIME..ADVERT_TIME + 4].copy_from_slice(&contact.last_advert.to_le_bytes());
    if let Some((lat, lon)) = contact.position {
        record[LAT..LAT + 4].copy_from_slice(&lat.to_le_bytes());
        record[LON..LON + 4].copy_from_slice(&lon.to_le_bytes());
        record[HAS_POSITION] = 1;
    }
    record[LASTMOD..LASTMOD + 4].copy_from_slice(&contact.lastmod.to_le_bytes());
    let advert = &advert[..advert.len().min(SAVED_ADVERT_MAX)];
    record[ADVERT_LEN] = advert.len() as u8;
    record[ADVERT..ADVERT + advert.len()].copy_from_slice(advert);
    record[KIND] = contact.kind;
    record
}

fn u32_at(record: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]])
}

/// The contact in a record and its ADVERT payload; `None` for a free or
/// broken one.
pub fn decode(record: &[u8]) -> Option<(Contact, &[u8])> {
    if record.len() != RECORD || record[0] != USED {
        return None;
    }
    let key: [u8; 32] = record[KEY..KEY + 32].try_into().ok()?;
    let name_bytes = &record[NAME..NAME + NAME_LEN];
    let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
    let name = Name::try_from(core::str::from_utf8(&name_bytes[..end]).ok()?).ok()?;
    let position = (record[HAS_POSITION] != 0)
        .then(|| (u32_at(record, LAT) as i32, u32_at(record, LON) as i32));
    let advert_len = usize::from(record[ADVERT_LEN]).min(SAVED_ADVERT_MAX);
    let mut contact = Contact::kept(
        key,
        name,
        u32_at(record, NODE),
        u32_at(record, ADVERT_TIME),
        position,
        u32_at(record, LASTMOD),
        record[FLAGS],
    );
    if record[KIND] != 0 {
        contact.kind = record[KIND];
    }
    Some((contact, &record[ADVERT..ADVERT + advert_len]))
}

fn entry_of(record: &Record) -> Entry {
    Entry {
        prefix: prefix_of(&record[KEY..KEY + 32]),
        node_num: u32_at(record, NODE),
        lastmod: u32_at(record, LASTMOD),
        favourite: record[FLAGS] & FLAG_FAVOURITE != 0,
    }
}

/// The index is loaded: contacts pushed out of RAM are kept here.
pub fn active() -> bool {
    ENABLED && with(|live| live.loaded)
}

/// Contacts on flash.
pub fn count() -> usize {
    if !ENABLED {
        return 0;
    }
    with(|live| live.index.len())
}

/// A pushed-out contact can be kept: room left, or `overwrite` lets the
/// oldest one here go.
pub fn has_room(overwrite: bool) -> bool {
    ENABLED && with(|live| live.loaded && (live.index.len() < MAX || overwrite))
}

/// Keeps a contact pushed out of RAM (with its ADVERT, from the MeshCore
/// app's store). A full store gives up its oldest non-favourite.
pub fn spill(contact: &Contact) {
    if !active() {
        return;
    }
    let mut advert = [0u8; SAVED_ADVERT_MAX];
    let len = crate::mc_companion::copy_advert(&contact.public_key, &mut advert);
    let record = encode(contact, &advert[..len]);
    let entry = entry_of(&record);
    let dropped = with(|live| {
        live.index.retain(|e| e.prefix != entry.prefix);
        let mut dropped = None;
        if live.index.len() >= MAX {
            let oldest = (0..live.index.len())
                .min_by_key(|&i| (live.index[i].favourite, live.index[i].lastmod));
            if let Some(i) = oldest {
                let gone = live.index.remove(i);
                live.pending.push(Op::Remove(gone.prefix));
                dropped = Some(gone.prefix);
            }
        }
        live.index.push(entry);
        live.pending.push(Op::Put(Box::new(record)));
        dropped
    });
    wake();
    if let Some(prefix) = dropped {
        state::log(format_args!(
            "ext contacts: full, {:02x}{:02x}{:02x}{:02x} forgotten",
            prefix[0], prefix[1], prefix[2], prefix[3]
        ));
    }
}

/// The newest record for `prefix`: a queued one first, then the file.
fn read(prefix: &[u8; PREFIX]) -> Option<Box<Record>> {
    let queued = with(|live| {
        live.pending.iter().rev().find_map(|op| match op {
            Op::Put(record) if record[KEY..KEY + PREFIX] == prefix[..] => {
                Some(Some(record.clone()))
            }
            Op::Remove(p) if p == prefix => Some(None),
            _ => None,
        })
    });
    if let Some(found) = queued {
        return found;
    }
    let mut found = None;
    state::with_ext_files(&mut |files| {
        found = load_shard(files, shard_of(prefix[0]))
            .into_iter()
            .find(|record| record[KEY..KEY + PREFIX] == prefix[..])
            .map(Box::new);
    });
    found
}

/// A file's records (none for a missing or foreign file, or one that could
/// not be read).
fn load_shard(files: &mut dyn Files, shard: usize) -> Vec<Record> {
    read_shard(files, shard).unwrap_or_default()
}

/// A file's records: none for a missing or foreign file, `None` when the
/// file is there but reading it failed. A shard about to be rewritten must
/// not take a failed read for an empty file: the rewrite would delete it.
fn read_shard(files: &mut dyn Files, shard: usize) -> Option<Vec<Record>> {
    let path = path(shard);
    let Some(size) = files.size(&path) else {
        return Some(Vec::new());
    };
    let size = size as usize;
    if size < MAGIC.len() || !(size - MAGIC.len()).is_multiple_of(RECORD) {
        return Some(Vec::new());
    }
    let mut image = alloc::vec![0u8; size];
    if files.read(&path, &mut image) != Some(size) {
        return None;
    }
    if image[..4] != MAGIC[..] {
        return Some(Vec::new());
    }
    Some(
        image[4..]
            .chunks_exact(RECORD)
            .filter(|chunk| chunk[0] == USED)
            .map(|chunk| {
                let mut record = [0u8; RECORD];
                record.copy_from_slice(chunk);
                record
            })
            .collect(),
    )
}

/// Which contacts to bring back.
enum Wanted<'a> {
    Prefix(&'a [u8]),
    Node(u32),
}

impl Wanted<'_> {
    fn matches(&self, entry: &Entry) -> bool {
        match self {
            Self::Prefix(prefix) => {
                let n = prefix.len().min(PREFIX);
                entry.prefix[..n] == prefix[..n]
            }
            Self::Node(num) => entry.node_num == *num,
        }
    }
}

/// Brings the wanted contacts back into RAM (removing them here). True
/// when one was. One copy, out of line: it is called from big functions.
#[inline(never)]
fn promote(wanted: Wanted<'_>) -> bool {
    promote_if(wanted, |_| true)
}

/// [`promote`], only the records `accept` takes.
fn promote_if(wanted: Wanted<'_>, accept: impl Fn(&Contact) -> bool) -> bool {
    if !active() {
        return false;
    }
    let prefixes: Vec<[u8; PREFIX]> = with(|live| {
        live.index
            .iter()
            .filter(|e| wanted.matches(e))
            .map(|e| e.prefix)
            .collect()
    });
    let mut promoted = false;
    for prefix in prefixes {
        let Some(record) = read(&prefix) else {
            continue;
        };
        let Some((contact, advert)) = decode(&record[..]) else {
            continue;
        };
        if !accept(&contact) {
            continue;
        }
        with(|live| {
            live.index.retain(|e| e.prefix != prefix);
            live.pending.push(Op::Remove(prefix));
        });
        wake();
        crate::mc_companion::restore_advert(advert);
        crate::jc_companion::restore_contact(contact);
        promoted = true;
    }
    promoted
}

/// Brings back the contact with this key.
pub fn promote_key(key: &[u8; 32]) -> bool {
    promote(Wanted::Prefix(&key[..PREFIX]))
}

/// Brings back the contacts whose key starts with `prefix` (the MeshCore
/// app sends 6 bytes; an incoming DM names 1).
pub fn promote_prefix(prefix: &[u8]) -> bool {
    promote(Wanted::Prefix(prefix))
}

/// Brings back the contact shown as this Meshtastic node.
pub fn promote_node(num: u32) -> bool {
    promote(Wanted::Node(num))
}

/// Is a contact with this key on flash.
pub fn holds(key: &[u8; 32]) -> bool {
    let prefix = prefix_of(key);
    ENABLED && with(|live| live.index.iter().any(|e| e.prefix == prefix))
}

/// The contact with this key and its ADVERT, read without bringing it back.
pub fn get(key: &[u8; 32]) -> Option<(Contact, heapless::Vec<u8, SAVED_ADVERT_MAX>)> {
    if !holds(key) {
        return None;
    }
    let record = read(&prefix_of(key))?;
    let (contact, advert) = decode(&record[..])?;
    (contact.public_key == *key).then(|| {
        (
            contact,
            heapless::Vec::from_slice(advert).unwrap_or_default(),
        )
    })
}

/// Forgets the contact with this key; false when it was not here.
pub fn remove(key: &[u8; 32]) -> bool {
    if !holds(key) {
        return false;
    }
    let prefix = prefix_of(key);
    with(|live| {
        live.index.retain(|e| e.prefix != prefix);
        live.pending.push(Op::Remove(prefix));
    });
    wake();
    true
}

/// Raised when the external-flash task has work: a contact write here or
/// an `EXT` job. It sleeps on this instead of polling.
static WORK: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();

/// Wakes the external-flash task.
pub fn wake() {
    WORK.signal(());
}

/// Waits for [`wake`].
pub async fn work_queued() {
    WORK.wait().await;
}

/// The contacts in file `shard` changed after `since` (0: all), for a
/// contact listing.
pub fn shard_contacts(shard: usize, since: u32) -> Vec<Record> {
    // The index says which files hold contacts: an empty one is not read.
    let used =
        with(|live| live.loaded && live.index.iter().any(|e| shard_of(e.prefix[0]) == shard));
    if !ENABLED || !used {
        return Vec::new();
    }
    let mut records = Vec::new();
    state::with_ext_files(&mut |files| records = load_shard(files, shard));
    apply_pending(shard, &mut records, false);
    records.retain(|record| since == 0 || u32_at(&record[..], LASTMOD) > since);
    records
}

/// Applies the queued changes for `shard` to its records; `take` removes
/// them from the queue and returns them (see [`requeue`]).
fn apply_pending(shard: usize, records: &mut Vec<Record>, take: bool) -> Vec<Op> {
    with(|live| {
        let mut kept = Vec::new();
        let mut taken = Vec::new();
        for op in core::mem::take(&mut live.pending) {
            let in_shard = match &op {
                Op::Put(record) => shard_of(record[KEY]) == shard,
                Op::Remove(prefix) => shard_of(prefix[0]) == shard,
            };
            if !in_shard {
                kept.push(op);
                continue;
            }
            match &op {
                Op::Put(record) => {
                    records.retain(|r| r[KEY..KEY + PREFIX] != record[KEY..KEY + PREFIX]);
                    records.push(**record);
                }
                Op::Remove(prefix) => records.retain(|r| r[KEY..KEY + PREFIX] != prefix[..]),
            }
            if take {
                taken.push(op);
            } else {
                kept.push(op);
            }
        }
        live.pending = kept;
        taken
    })
}

/// Puts changes whose write failed back at the front of the queue, for the
/// next [`service`].
fn requeue(ops: Vec<Op>) {
    if ops.is_empty() {
        return;
    }
    with(|live| {
        let newer = core::mem::replace(&mut live.pending, ops);
        live.pending.extend(newer);
    });
}

/// The external flash task: loads the index once `sec` is ready, then
/// writes the queued changes, one file per changed shard.
pub fn service() {
    if !ENABLED {
        return;
    }
    if !with(|live| live.loaded) {
        let mut index = Vec::new();
        let ready = state::with_ext_files(&mut |files| {
            for shard in 0..SHARDS {
                index.extend(load_shard(files, shard).iter().map(entry_of));
            }
        });
        if !ready {
            return;
        }
        let count = index.len();
        with(|live| {
            // Spills made before the index was there stay queued.
            for entry in index {
                if !live.index.iter().any(|e| e.prefix == entry.prefix) {
                    live.index.push(entry);
                }
            }
            live.loaded = true;
        });
        state::log(format_args!("ext contacts: {count} on flash"));
    }
    let shards: heapless::Vec<usize, SHARDS> = with(|live| {
        let mut shards = heapless::Vec::new();
        for op in &live.pending {
            let shard = match op {
                Op::Put(record) => shard_of(record[KEY]),
                Op::Remove(prefix) => shard_of(prefix[0]),
            };
            if !shards.contains(&shard) {
                let _ = shards.push(shard);
            }
        }
        shards
    });
    for shard in shards {
        let mut done = false;
        let mut taken = Vec::new();
        state::with_ext_files(&mut |files| {
            // Unreadable now: keep the changes for the next try.
            let Some(mut records) = read_shard(files, shard) else {
                return;
            };
            taken = apply_pending(shard, &mut records, true);
            let path = path(shard);
            done = if records.is_empty() {
                files.size(&path).is_none() || files.remove(&path)
            } else {
                let mut image = Vec::with_capacity(MAGIC.len() + records.len() * RECORD);
                image.extend_from_slice(MAGIC);
                for record in &records {
                    image.extend_from_slice(&record[..]);
                }
                files.write(&path, &image)
            };
        });
        if !done {
            requeue(taken);
            state::log(format_args!("ext contacts: writing {} failed", path(shard)));
        }
    }
}

/// Before OxiCore handles a frame: brings back from flash the contact the
/// frame needs (an ADVERT's node, a DM's sender), so it is handled as if
/// the contact had been in RAM. `our_byte` is our key's first byte. Only
/// an authentic frame does this (a signed ADVERT, a DM whose MAC checks
/// with that contact): forged ones must not shuffle RAM and flash.
pub fn before_frame(frame: &[u8], our_byte: u8) {
    if !active() {
        return;
    }
    let Some(info) = oximesh_meshcore::FrameInfo::parse(frame) else {
        return;
    };
    let payload = &frame[info.header_len..];
    use oximesh_meshcore::PayloadType;
    match info.payload_type {
        PayloadType::Advert if payload.len() >= 32 => {
            let key: [u8; 32] = payload[..32].try_into().unwrap_or([0; 32]);
            if holds(&key) && oximesh_meshcore::repeater::verify_advert(payload) {
                promote_key(&key);
            }
        }
        // A server's RESPONSE too (mcapp-full logins and requests, review
        // H-14a); OxiCore itself takes no REQ.
        PayloadType::TextMessage | PayloadType::Path | PayloadType::Response
            if payload.len() >= 2 && payload[0] == our_byte =>
        {
            // Of the contacts with the sender's byte, only the one the
            // frame's MAC checks with comes back.
            // The X25519 runs here, outside every lock (review H-14b).
            promote_if(Wanted::Prefix(&[payload[1]]), |contact| {
                crate::jc_companion::opens_from(&contact.public_key, frame)
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_keeps_the_contact_and_its_advert() {
        let contact = Contact::kept(
            [0xA7; 32],
            Name::try_from("Dawn ✨").unwrap(),
            0x4D12_3456,
            1_764_633_600,
            Some((40_416_775, -3_703_790)),
            1_764_700_000,
            FLAG_FAVOURITE,
        );
        let record = encode(&contact, b"advert-bytes");
        let (back, advert) = decode(&record).unwrap();
        assert_eq!(back, contact);
        assert_eq!(advert, b"advert-bytes");
        let entry = entry_of(&record);
        assert_eq!(entry.prefix, [0xA7; 8]);
        assert!(entry.favourite);
        assert_eq!(shard_of(0xA7), 0xA);
        assert_eq!(path(0xA).as_str(), "/extcontacts/a.bin");
        assert!(decode(&[0u8; RECORD]).is_none());
    }

    #[test]
    fn queued_changes_fold_into_a_file() {
        let record = |byte: u8, lastmod: u32| {
            let contact = Contact::kept(
                [byte; 32],
                Name::try_from("x").unwrap(),
                1,
                0,
                None,
                lastmod,
                0,
            );
            encode(&contact, &[])
        };
        with(|live| {
            live.pending.push(Op::Put(Box::new(record(0x31, 5))));
            live.pending.push(Op::Put(Box::new(record(0x52, 6))));
            live.pending.push(Op::Put(Box::new(record(0x31, 9))));
            live.pending.push(Op::Remove([0x33; 8]));
        });
        let mut records = alloc::vec![record(0x33, 1)];
        apply_pending(3, &mut records, true);
        assert_eq!(records.len(), 1, "0x33 removed, 0x31 put once");
        assert_eq!(u32_at(&records[0][..], LASTMOD), 9, "the newest wins");
        // The other shard's change stays queued.
        assert_eq!(with(|live| live.pending.len()), 1);
        with(|live| live.pending.clear());
    }

    /// A shard file that is there but cannot be read.
    struct Unreadable;

    impl Files for Unreadable {
        fn visit(&mut self, _visit: &mut dyn FnMut(&str, u32)) {}
        fn size(&mut self, _path: &str) -> Option<u32> {
            Some((MAGIC.len() + RECORD) as u32)
        }
        fn read(&mut self, _path: &str, _buf: &mut [u8]) -> Option<usize> {
            None
        }
        fn remove(&mut self, _path: &str) -> bool {
            panic!("an unreadable shard must not be removed")
        }
        fn write(&mut self, _path: &str, _data: &[u8]) -> bool {
            panic!("an unreadable shard must not be rewritten")
        }
        fn usage(&mut self) -> (u32, u32) {
            (0, 0)
        }
        fn is_nrf52(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_failed_read_is_not_an_empty_shard() {
        assert!(read_shard(&mut Unreadable, 3).is_none());
        // Lookups still see nothing rather than failing.
        assert!(load_shard(&mut Unreadable, 3).is_empty());
    }
}
