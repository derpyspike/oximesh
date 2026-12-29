// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The waypoints of the mesh (C++ `WaypointStore` and `WaypointModule`).
//!
//! The ten newest are kept, by id. One that expires goes away; an expiry in
//! the past deletes it, unless it is locked to another node than the sender.
//! A new one rings like a message. The file is the one of C++, written at
//! most once an hour.

use core::fmt::Write as _;

use heapless::{String, Vec};
use micropb::{MessageDecode, MessageEncode, PbEncoder};
use oximesh_proto::meshtastic::{Data, PortNum, Waypoint};

use oximesh_store::lfs::Files;

use crate::{position, state};

/// C++ `WAYPOINT_STORE_FILENAME`.
pub const FILE: &str = "/Waypoints_default.wpts";
/// C++ `WAYPOINT_STORE_VERSION`.
const VERSION: u8 = 3;
/// C++ `WAYPOINT_HISTORY_LIMIT`.
const LIMIT: usize = 10;
/// C++ `meshtastic_Waypoint_size`, the room of one waypoint in the file.
const PAYLOAD: usize = 199;
/// Sender, time received, notification choices, payload length, payload.
const RECORD: usize = 4 + 4 + 1 + 2 + PAYLOAD;
const FILE_MAX: usize = 2 + LIMIT * RECORD;

#[derive(Clone, Default)]
struct Stored {
    waypoint: Waypoint,
    received: u32,
    creator: u32,
    /// C++ `WaypointNotificationPreference` bits. Kept for the file; the
    /// geofence alerts they are for are not ported.
    notify: u8,
}

/// Newest first.
struct Store {
    list: Vec<Stored, LIMIT>,
    dirty: bool,
}

/// What a waypoint packet did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Stored,
    Deleted,
    /// Nothing: unknown, or locked to another node.
    None,
}

crate::psram_cell::psram_static! {
    static STORE: Store = Store {
        list: Vec::new(),
        dirty: false,
    };
}

/// Makes the room for the waypoints at boot.
pub fn place() {
    STORE.place();
}

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    critical_section::with(|cs| f(&mut STORE.borrow(cs).borrow_mut()))
}

/// A waypoint from the mesh, or from our own phone (`from` is us then).
pub fn on_packet(from: u32, data: &Data) {
    if data.portnum != PortNum::WaypointApp {
        return;
    }
    let mut waypoint = Waypoint::default();
    if waypoint.decode_from_bytes(&data.payload).is_err() {
        return;
    }
    let now = state::epoch_now().unwrap_or(0);
    let ours = from == state::our_num();
    let name = waypoint.name.clone();
    let change = with(|store| store.add(waypoint, from, ours, now));
    if change == Change::Stored && !ours {
        state::log(format_args!("waypoint: \"{name}\" from 0x{from:08X}"));
        oximesh_module::ring_message();
        state::request_waypoint_screen();
    }
}

/// True when there is one to show.
pub fn any() -> bool {
    let now = state::epoch_now().unwrap_or(0);
    with(|store| store.live(now).next().is_some())
}

/// A line for each waypoint: its name, how far it is and how long it lasts.
pub fn lines() -> Vec<String<40>, 5> {
    let now = state::epoch_now().unwrap_or(0);
    let here = state::last_position()
        .and_then(|position| Some((*position.latitude_i()?, *position.longitude_i()?)));
    with(|store| {
        store
            .live(now)
            .take(5)
            .map(|stored| line(&stored.waypoint, here, now))
            .collect()
    })
}

fn line(waypoint: &Waypoint, here: Option<(i32, i32)>, now: u32) -> String<40> {
    let mut text = String::new();
    let name = waypoint.name.trim();
    let _ = text.push_str(if name.is_empty() { "Waypoint" } else { name });
    let there = waypoint.latitude_i().zip(waypoint.longitude_i());
    if let (Some(here), Some((&latitude, &longitude))) = (here, there) {
        let meters = position::distance_m(here, (latitude, longitude));
        let _ = if meters < 2000 {
            write!(text, " {meters}m")
        } else {
            write!(text, " {}.{}km", meters / 1000, meters % 1000 / 100)
        };
    }
    if waypoint.expire > now && now != 0 {
        let left = waypoint.expire - now;
        let _ = match left {
            0..3600 => write!(text, " {}min", left.div_ceil(60)),
            3600..86_400 => write!(text, " {}h", left.div_ceil(3600)),
            _ => write!(text, " {}d", left.div_ceil(86_400)),
        };
    }
    text
}

/// Asks for a save if anything changed since the last one.
pub fn flush_if_dirty() -> bool {
    let dirty = with(|store| core::mem::take(&mut store.dirty));
    if dirty {
        state::request_save(state::SaveRequest::Waypoints);
    }
    dirty
}

/// Reads the file at boot.
pub fn load(files: &mut dyn Files) {
    let mut bytes = alloc::vec![0; FILE_MAX];
    let Some(len) = files.read(FILE, &mut bytes) else {
        return;
    };
    let now = state::epoch_now().unwrap_or(0);
    let list = decode_file(&bytes[..len.min(FILE_MAX)], now);
    state::log(format_args!("waypoints: {} restored", list.len()));
    with(|store| store.list = list);
}

/// Writes the file.
pub fn save(files: &mut dyn Files) -> bool {
    let mut bytes = alloc::vec::Vec::with_capacity(FILE_MAX);
    with(|store| encode_file(&store.list, &mut bytes));
    files.write(FILE, &bytes)
}

/// C++ `waypointIsActive`: 0 never expires, 1 is the way to delete, and
/// without a clock nothing has expired yet.
fn is_active(expire: u32, now: u32) -> bool {
    match expire {
        0 => true,
        1 => false,
        _ => now == 0 || expire > now,
    }
}

impl Store {
    fn live(&self, now: u32) -> impl Iterator<Item = &Stored> {
        self.list
            .iter()
            .filter(move |stored| is_active(stored.waypoint.expire, now))
    }

    fn add(&mut self, mut waypoint: Waypoint, from: u32, ours: bool, now: u32) -> Change {
        let known = self
            .list
            .iter()
            .position(|stored| stored.waypoint.id == waypoint.id);
        if !is_active(waypoint.expire, now) {
            let Some(index) = known else {
                return Change::None;
            };
            let owner = self.list[index].waypoint.locked_to;
            if owner != 0 && owner != from {
                return Change::None;
            }
            self.list.remove(index);
            self.dirty = true;
            return Change::Deleted;
        }
        // Whether to be told about a waypoint is each node's own choice.
        let notify = if ours {
            u8::from(waypoint.notify_on_enter)
                | u8::from(waypoint.notify_on_exit) << 1
                | u8::from(waypoint.notify_favorites_only) << 2
        } else {
            known.map_or(0, |index| self.list[index].notify)
        };
        waypoint.notify_on_enter = false;
        waypoint.notify_on_exit = false;
        waypoint.notify_favorites_only = false;
        if let Some(index) = known {
            self.list.remove(index);
        }
        if self.list.is_full() {
            self.list.pop();
        }
        let _ = self.list.insert(
            0,
            Stored {
                waypoint,
                received: now,
                creator: from,
                notify,
            },
        );
        self.dirty = true;
        Change::Stored
    }
}

fn encode_file(list: &[Stored], out: &mut alloc::vec::Vec<u8>) {
    out.extend_from_slice(&[VERSION, list.len() as u8]);
    for stored in list {
        let mut payload = Vec::<u8, PAYLOAD>::new();
        if stored
            .waypoint
            .encode(&mut PbEncoder::new(&mut payload))
            .is_err()
        {
            // The reader skips a record without a payload.
            payload.clear();
        }
        out.extend_from_slice(&stored.creator.to_le_bytes());
        out.extend_from_slice(&stored.received.to_le_bytes());
        out.push(stored.notify);
        out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&payload);
        out.resize(out.len() + PAYLOAD - payload.len(), 0);
    }
}

fn decode_file(bytes: &[u8], now: u32) -> Vec<Stored, LIMIT> {
    let Some((&[VERSION, count], records)) = bytes.split_first_chunk::<2>() else {
        return Vec::new();
    };
    records
        .chunks_exact(RECORD)
        .take(usize::from(count).min(LIMIT))
        .filter_map(decode_record)
        .filter(|stored| is_active(stored.waypoint.expire, now))
        .collect()
}

fn decode_record(record: &[u8]) -> Option<Stored> {
    let (creator, rest) = record.split_first_chunk::<4>()?;
    let (received, rest) = rest.split_first_chunk::<4>()?;
    let (&[notify], rest) = rest.split_first_chunk::<1>()?;
    let (len, payload) = rest.split_first_chunk::<2>()?;
    let payload = payload.get(..usize::from(u16::from_le_bytes(*len)))?;
    if payload.is_empty() {
        return None;
    }
    let mut waypoint = Waypoint::default();
    waypoint.decode_from_bytes(payload).ok()?;
    Some(Stored {
        waypoint,
        received: u32::from_le_bytes(*received),
        creator: u32::from_le_bytes(*creator),
        notify,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u32 = 1_766_600_000;
    const ANA: u32 = 0x1111_1111;
    const LUIS: u32 = 0x2222_2222;

    fn store() -> Store {
        Store {
            list: Vec::new(),
            dirty: false,
        }
    }

    fn waypoint(id: u32, name: &str, expire: u32) -> Waypoint {
        let mut waypoint = Waypoint::default();
        waypoint
            .set_id(id)
            .set_name(String::try_from(name).unwrap())
            .set_expire(expire);
        waypoint
    }

    fn ids(store: &Store) -> std::vec::Vec<u32> {
        store.list.iter().map(|stored| stored.waypoint.id).collect()
    }

    #[test]
    fn the_newest_ten_are_kept_once_each() {
        let mut store = store();
        for id in 1..=11 {
            assert_eq!(
                store.add(waypoint(id, "x", 0), ANA, false, NOW),
                Change::Stored
            );
        }
        store.add(waypoint(5, "again", 0), ANA, false, NOW);
        assert_eq!(ids(&store), [5, 11, 10, 9, 8, 7, 6, 4, 3, 2]);
    }

    #[test]
    fn only_the_owner_deletes_a_locked_waypoint() {
        let mut store = store();
        let mut locked = waypoint(1, "casa", 0);
        locked.set_locked_to(ANA);
        store.add(locked, ANA, false, NOW);
        store.add(waypoint(2, "open", 0), ANA, false, NOW);
        assert_eq!(
            store.add(waypoint(1, "", 1), LUIS, false, NOW),
            Change::None
        );
        assert_eq!(
            store.add(waypoint(2, "", 1), LUIS, false, NOW),
            Change::Deleted
        );
        assert_eq!(ids(&store), [1]);
        // An expiry in the past deletes too; without a clock it does not.
        assert_eq!(
            store.add(waypoint(1, "", NOW), ANA, false, NOW),
            Change::Deleted
        );
        assert_eq!(
            store.add(waypoint(3, "x", NOW), ANA, false, 0),
            Change::Stored
        );
        assert_eq!(store.live(NOW).count(), 0);
        assert_eq!(store.add(waypoint(9, "", 1), ANA, false, NOW), Change::None);
    }

    #[test]
    fn another_node_cannot_switch_our_alerts_on() {
        let mut store = store();
        let mut loud = waypoint(1, "x", 0);
        loud.set_notify_on_enter(true)
            .set_notify_favorites_only(true);
        store.add(loud.clone(), ANA, false, NOW);
        assert_eq!(store.list[0].notify, 0);
        store.add(loud, ANA, true, NOW);
        assert_eq!(store.list[0].notify, 0b101);
        assert!(!store.list[0].waypoint.notify_on_enter);
        // An update from the mesh keeps our choice.
        store.add(waypoint(1, "y", 0), ANA, false, NOW);
        assert_eq!(store.list[0].notify, 0b101);
    }

    #[test]
    fn the_file_is_that_of_cpp() {
        let mut store = store();
        store.add(waypoint(1, "old", NOW + 10), ANA, false, NOW);
        store.add(waypoint(0x0102_0304, "Peña", 0), LUIS, false, NOW);
        let mut bytes = std::vec::Vec::new();
        encode_file(&store.list, &mut bytes);
        assert_eq!(bytes.len(), 2 + 2 * 210);
        assert_eq!(bytes[..6], [3, 2, 0x22, 0x22, 0x22, 0x22]);
        let back = decode_file(&bytes, NOW + 10);
        assert_eq!(back.len(), 1, "the other expired");
        assert_eq!(back[0].waypoint, store.list[0].waypoint);
        assert_eq!((back[0].creator, back[0].received), (LUIS, NOW));
        // Cut short, another version, a length past the record.
        assert_eq!(decode_file(&bytes[..300], NOW).len(), 1);
        bytes[0] = 2;
        assert!(decode_file(&bytes, NOW).is_empty());
        bytes[0] = 3;
        bytes[11..13].copy_from_slice(&500u16.to_le_bytes());
        assert_eq!(decode_file(&bytes, NOW).len(), 1);
        assert!(decode_file(&[], NOW).is_empty());
    }

    #[test]
    fn a_line_shows_distance_and_time_left() {
        let mut there = waypoint(1, "Refugio", NOW + 7200);
        there
            .set_latitude_i(404_178_000)
            .set_longitude_i(-37_038_000);
        let here = Some((404_168_000, -37_038_000));
        assert_eq!(line(&there, here, NOW), "Refugio 111m 2h");
        assert_eq!(line(&there, None, 0), "Refugio");
        there.set_latitude_i(414_168_000);
        there.set_expire(0);
        assert_eq!(line(&there, here, NOW), "Refugio 111.1km");
    }
}
