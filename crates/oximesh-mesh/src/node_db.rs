// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Node database types and the bounded peer table.
//!
//! The C++ firmware keeps up to `MAX_NUM_NODES` records and persists them in
//! `/prefs/nodes.proto`. This module contains the in-memory table the router,
//! phone API and UI share. Persistence is deliberately separate: it will reuse
//! the same records without coupling the hot path to a filesystem.
//!
//! The table is fixed-capacity and allocation-free. A full table evicts the
//! record that has not been heard for the longest time, which keeps recent
//! neighbours while still bounding RAM on small MCUs. Its slots are storage
//! the firmware hands it at boot ([`NodeTable::attach`]): a static array in
//! internal RAM, or a larger area of PSRAM on boards that have it (C++ holds
//! 250 nodes on a 16 MB ESP32-S3).

use core::fmt::Write as _;

use oximesh_proto::meshtastic::{
    DeviceMetrics, EnvironmentMetrics, NodeInfoLite, PositionLite, StatusMessage, User,
};
use oximesh_time::Millis;

use crate::packet::NodeNum;

/// Maximum number of peer records (C++ `MAX_NUM_NODES`).
///
/// Boards short on RAM build with the `nodes-50` or `nodes-60` feature. The table takes the
/// cap as a const parameter rather than hard-coding this value.
#[cfg(not(any(feature = "nodes-50", feature = "nodes-60")))]
pub const MAX_NODES: usize = 100;
/// Maximum number of peer records (C++ `MAX_NUM_NODES`), `nodes-60` build.
#[cfg(all(feature = "nodes-60", not(feature = "nodes-50")))]
pub const MAX_NODES: usize = 60;
/// Maximum number of peer records (C++ `MAX_NUM_NODES`), `nodes-50` build.
#[cfg(feature = "nodes-50")]
pub const MAX_NODES: usize = 50;

/// Most nodes that may be favourite, ignored or verified (C++
/// `MAX_NUM_NODES - 2`), so a full table always has two it can evict.
pub const MAX_PROTECTED: usize = MAX_NODES - 2;

/// A flag that protects a node from eviction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    /// Operator favourite.
    Favorite,
    /// Operator ignored.
    Ignored,
    /// Public key verified by hand.
    Verified,
}

impl Protection {
    /// The verb C++ uses when the limit refuses it.
    pub fn verb(self) -> &'static str {
        match self {
            Self::Favorite => "favorite",
            Self::Ignored => "ignore",
            Self::Verified => "verify",
        }
    }
}

/// One entry in the node database.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeRecord {
    /// The peer's node number.
    pub num: NodeNum,
    /// The last `User` payload advertised by the peer.
    pub user: User,
    /// When the peer was last heard in boot-relative time, if known.
    pub last_heard: Option<Millis>,
    /// Wall-clock epoch seconds of the last observation, when a clock is set.
    pub last_heard_epoch: Option<u32>,
    /// Last SNR in quarter-decibels, matching the Meshtastic `rx_snr` scale.
    pub snr_q4: i16,
    /// Hops away from us, when the receiving packet exposed it.
    pub hops_away: Option<u8>,
    /// Channel index the peer was last heard on.
    pub channel: u8,
    /// Low byte of the learned next hop, or 0 when the route should flood.
    pub next_hop: u8,
    /// True when the last observation arrived through MQTT.
    pub via_mqtt: bool,
    /// Operator favorite.
    pub is_favorite: bool,
    /// Operator ignored.
    pub is_ignored: bool,
    /// Operator muted.
    pub is_muted: bool,
    /// Public key was manually verified.
    pub is_key_manually_verified: bool,
    /// Last observation carried a valid XEdDSA signature.
    pub has_xeddsa_signed: bool,
    /// Fingerprint of the LoRa settings the node was last heard on over our
    /// own radio ([`crate::region::slot_fingerprint`]), or `None`.
    pub heard_slot: Option<u16>,
}

impl NodeRecord {
    /// Creates a record with no known last-heard time.
    pub fn new(num: NodeNum) -> Self {
        Self {
            num,
            user: User::default(),
            last_heard: None,
            last_heard_epoch: None,
            snr_q4: 0,
            hops_away: None,
            channel: 0,
            next_hop: 0,
            via_mqtt: false,
            is_favorite: false,
            is_ignored: false,
            is_muted: false,
            is_key_manually_verified: false,
            has_xeddsa_signed: false,
            heard_slot: None,
        }
    }

    /// True for nodes the operator marked: favourite, ignored or verified.
    pub fn is_protected(&self) -> bool {
        self.is_favorite || self.is_ignored || self.is_key_manually_verified
    }

    fn flag_mut(&mut self, protection: Protection) -> &mut bool {
        match protection {
            Protection::Favorite => &mut self.is_favorite,
            Protection::Ignored => &mut self.is_ignored,
            Protection::Verified => &mut self.is_key_manually_verified,
        }
    }

    /// Sort key for eviction; smaller is older (C++ `evictionRecency`). A
    /// node heard since boot is newer than any that was only loaded from flash.
    fn recency(&self, now: Millis) -> (bool, u32) {
        match self.last_heard {
            Some(heard) => (true, u32::MAX - now.elapsed_since(heard)),
            None => (false, self.last_heard_epoch.unwrap_or(0)),
        }
    }

    /// Converts a C++ `/prefs/nodes.proto` record into the runtime form.
    ///
    /// `last_heard` in the file is a wall-clock epoch, not a boot timestamp,
    /// so it populates only `last_heard_epoch`.
    pub fn from_lite(lite: &NodeInfoLite) -> Self {
        let mut user = User::default();
        let mut id = heapless::String::<16>::new();
        let _ = write!(&mut id, "!{:08x}", lite.num);
        user.set_id(id)
            .set_long_name(truncate::<40>(lite.long_name.as_str()))
            .set_short_name(truncate::<5>(lite.short_name.as_str()))
            .set_hw_model(lite.hw_model)
            .set_role(lite.role)
            .set_public_key(lite.public_key.clone());
        // Bits 6-8 (C++ NodeInfoLite bitfield), written by `bitfield` and
        // lost on every reboot before (review CR-06).
        user.is_licensed = lite.bitfield & (1 << 6) != 0;
        if lite.bitfield & (1 << 8) != 0 {
            user.set_is_unmessagable(lite.bitfield & (1 << 7) != 0);
        }

        Self {
            num: NodeNum::from_u32(lite.num),
            user,
            last_heard: None,
            last_heard_epoch: (lite.last_heard != 0).then_some(lite.last_heard),
            snr_q4: lite.snr_q4 as i16,
            hops_away: lite.hops_away().copied(),
            channel: lite.channel,
            next_hop: lite.next_hop,
            via_mqtt: lite.bitfield & (1 << 2) != 0,
            is_favorite: lite.bitfield & (1 << 3) != 0,
            is_ignored: lite.bitfield & (1 << 4) != 0,
            is_muted: lite.bitfield & (1 << 1) != 0,
            is_key_manually_verified: lite.bitfield & 1 != 0,
            has_xeddsa_signed: lite.bitfield & (1 << 9) != 0,
            heard_slot: (lite.bitfield & (1 << 11) != 0)
                .then_some((lite.bitfield >> 12 & 0xFFF) as u16),
        }
    }

    /// Converts the runtime record into the C++ `/prefs/nodes.proto` form.
    pub fn to_lite(&self) -> NodeInfoLite {
        let mut lite = NodeInfoLite::default();
        lite.set_num(self.num.as_u32())
            .set_last_heard(self.last_heard_epoch.unwrap_or(0))
            .set_channel(self.channel)
            .set_next_hop(self.next_hop)
            .set_long_name(truncate::<25>(self.user.long_name.as_str()))
            .set_short_name(truncate::<5>(self.user.short_name.as_str()))
            .set_hw_model(self.user.hw_model)
            .set_role(self.user.role)
            .set_public_key(self.user.public_key.clone())
            .set_snr_q4(i32::from(self.snr_q4))
            .set_bitfield(self.bitfield());
        if let Some(hops) = self.hops_away {
            lite.set_hops_away(hops);
        }
        lite
    }

    fn bitfield(&self) -> u32 {
        let mut bits = 0u32;
        bits |= u32::from(self.is_key_manually_verified);
        bits |= u32::from(self.is_muted) << 1;
        bits |= u32::from(self.via_mqtt) << 2;
        bits |= u32::from(self.is_favorite) << 3;
        bits |= u32::from(self.is_ignored) << 4;
        bits |= u32::from(!self.user.long_name.is_empty() || !self.user.short_name.is_empty()) << 5;
        bits |= u32::from(self.user.is_licensed) << 6;
        bits |= u32::from(self.user.is_unmessagable().copied().unwrap_or(false)) << 7;
        bits |= u32::from(self.user.is_unmessagable().is_some()) << 8;
        bits |= u32::from(self.has_xeddsa_signed) << 9;
        bits |= 1 << 10;
        // C++ HAS_RF_HEAR and the slot (bits 12-23).
        if let Some(slot) = self.heard_slot {
            bits |= 1 << 11 | u32::from(slot & 0xFFF) << 12;
        }
        bits
    }

    /// Seconds since the node was last heard, `None` when nothing tells
    /// (loaded from flash and no clock).
    pub fn seconds_since_heard(&self, now: Millis, epoch: Option<u32>) -> Option<u32> {
        match (self.last_heard, self.last_heard_epoch, epoch) {
            (Some(heard), ..) => Some(now.elapsed_since(heard) / 1000),
            (None, Some(heard), Some(epoch)) => Some(epoch.saturating_sub(heard)),
            _ => None,
        }
    }

    /// A direct neighbour heard lately (C++ `NEXTHOP_NEIGHBOR_FRESH_SECS`).
    pub fn is_fresh_neighbour(&self, now: Millis, epoch: Option<u32>) -> bool {
        const FRESH_SECS: u32 = 2 * 60 * 60;
        self.hops_away == Some(0)
            && self
                .seconds_since_heard(now, epoch)
                .is_some_and(|age| age < FRESH_SECS)
    }

    /// Records the wall-clock epoch for the last observation when one is known.
    pub fn set_last_heard_epoch(&mut self, epoch: Option<u32>) {
        if epoch.is_some() {
            self.last_heard_epoch = epoch;
        }
    }
}

fn truncate<const N: usize>(value: &str) -> heapless::String<N> {
    let mut out = heapless::String::new();
    for character in value.chars() {
        if out.push(character).is_err() {
            break;
        }
    }
    out
}

/// One table slot, for the storage handed to [`NodeTable::attach`].
///
/// `Empty` is discriminant zero so an empty array of slots is all-zero and
/// lands in `.bss` instead of consuming flash as initialized `.data`.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
#[repr(u8)]
pub enum NodeSlot {
    /// No node.
    Empty,
    /// A node.
    Occupied(NodeRecord),
}

/// An empty slot, for building slot arrays.
pub const EMPTY_SLOT: NodeSlot = NodeSlot::Empty;

/// Turns `bytes` of plain memory at `start` (PSRAM) into as many empty
/// slots as fit, aligned.
///
/// # Safety
///
/// The memory must be valid for reads and writes, unused by anything else,
/// and live for the rest of the program.
pub unsafe fn slots_in(start: *mut u8, bytes: usize) -> &'static mut [NodeSlot] {
    let align = core::mem::align_of::<NodeSlot>();
    let skip = start.align_offset(align).min(bytes);
    let count = (bytes - skip) / core::mem::size_of::<NodeSlot>();
    // A region too small for one slot gives no slots: an empty slice from
    // a pointer that may not be aligned would be UB (review H-13).
    if count == 0 {
        return &mut [];
    }
    // SAFETY: the caller hands over the region; it is aligned above, and
    // every slot is written before the slice exists.
    unsafe {
        let first = start.add(skip).cast::<NodeSlot>();
        for index in 0..count {
            first.add(index).write(NodeSlot::Empty);
        }
        core::slice::from_raw_parts_mut(first, count)
    }
}

/// One entry of a satellite list ([`Satellite`]).
///
/// `Empty` is discriminant zero, as [`NodeSlot`], so a static array of them
/// is all-zero and lands in `.bss`.
#[derive(Clone, Debug)]
#[repr(u8)]
pub enum SatelliteSlot<T> {
    /// No entry.
    Empty,
    /// A node's entry.
    Used(NodeNum, T),
}

/// Turns `bytes` of plain memory at `start` (PSRAM) into as many empty
/// satellite slots as fit, aligned.
///
/// # Safety
///
/// As [`slots_in`]: the region is the caller's to hand over, for good.
pub unsafe fn satellite_slots_in<T>(
    start: *mut u8,
    bytes: usize,
) -> &'static mut [SatelliteSlot<T>] {
    let align = core::mem::align_of::<SatelliteSlot<T>>();
    let skip = start.align_offset(align).min(bytes);
    let count = (bytes - skip) / core::mem::size_of::<SatelliteSlot<T>>().max(1);
    // A region too small for one slot gives no slots: an empty slice from
    // a pointer that may not be aligned would be UB (review H-13).
    if count == 0 {
        return &mut [];
    }
    // SAFETY: the caller hands over the region; it is aligned above, and
    // every slot is written before the slice exists.
    unsafe {
        let first = start.add(skip).cast::<SatelliteSlot<T>>();
        for index in 0..count {
            first.add(index).write(SatelliteSlot::Empty);
        }
        core::slice::from_raw_parts_mut(first, count)
    }
}

/// A satellite list (C++ `nodePositions`, `nodeTelemetry`,
/// `nodeEnvironment`): one payload for each of up to `capacity` nodes, beside
/// the node records. Its storage is handed over at boot; a list without
/// storage is switched off (C++ `MESHTASTIC_EXCLUDE_*DB`) and keeps nothing.
#[derive(Debug)]
pub struct Satellite<T> {
    slots: *mut SatelliteSlot<T>,
    len: usize,
}

impl<T> Satellite<T> {
    /// A list with no storage: switched off until [`Self::attach`].
    pub const fn new() -> Self {
        Self {
            slots: core::ptr::null_mut(),
            len: 0,
        }
    }

    /// Takes `storage` (emptied first) as the list's slots.
    pub fn attach(&mut self, storage: &'static mut [SatelliteSlot<T>]) {
        for slot in storage.iter_mut() {
            *slot = SatelliteSlot::Empty;
        }
        self.slots = storage.as_mut_ptr();
        self.len = storage.len();
    }

    /// Nodes the list can hold (C++ `MAX_SATELLITE_NODES`); 0 when off.
    pub fn capacity(&self) -> usize {
        self.len
    }

    fn slots(&self) -> &[SatelliteSlot<T>] {
        if self.slots.is_null() {
            return &[];
        }
        // SAFETY: `attach` handed over `len` valid slots.
        unsafe { core::slice::from_raw_parts(self.slots, self.len) }
    }

    fn slots_mut(&mut self) -> &mut [SatelliteSlot<T>] {
        if self.slots.is_null() {
            return &mut [];
        }
        // SAFETY: as `slots`, and `&mut self` makes this the only access.
        unsafe { core::slice::from_raw_parts_mut(self.slots, self.len) }
    }

    /// The entry for `num`.
    pub fn get(&self, num: NodeNum) -> Option<&T> {
        self.slots().iter().find_map(|slot| match slot {
            SatelliteSlot::Used(owner, value) if *owner == num => Some(value),
            _ => None,
        })
    }

    /// Every entry.
    pub fn iter(&self) -> impl Iterator<Item = (NodeNum, &T)> {
        self.slots().iter().filter_map(|slot| match slot {
            SatelliteSlot::Used(owner, value) => Some((*owner, value)),
            SatelliteSlot::Empty => None,
        })
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// True when the list holds nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops `num`'s entry.
    pub fn remove(&mut self, num: NodeNum) {
        for slot in self.slots_mut() {
            if matches!(slot, SatelliteSlot::Used(owner, _) if *owner == num) {
                *slot = SatelliteSlot::Empty;
            }
        }
    }

    /// Drops every entry.
    pub fn clear(&mut self) {
        for slot in self.slots_mut() {
            *slot = SatelliteSlot::Empty;
        }
    }

    /// Stores `num`'s entry. A full list first gives up the entry `stalest`
    /// ranks lowest (C++ `evictStalestSatellite`). A list that is off keeps
    /// nothing.
    fn insert<K: Ord>(&mut self, num: NodeNum, value: T, staleness: impl Fn(NodeNum) -> K) {
        let index = self
            .slots()
            .iter()
            .position(|slot| matches!(slot, SatelliteSlot::Used(owner, _) if *owner == num))
            .or_else(|| {
                self.slots()
                    .iter()
                    .position(|slot| matches!(slot, SatelliteSlot::Empty))
            })
            .or_else(|| {
                self.slots()
                    .iter()
                    .enumerate()
                    .filter_map(|(index, slot)| match slot {
                        SatelliteSlot::Used(owner, _) => Some((index, staleness(*owner))),
                        SatelliteSlot::Empty => None,
                    })
                    .min_by(|a, b| a.1.cmp(&b.1))
                    .map(|(index, _)| index)
            });
        if let Some(index) = index {
            self.slots_mut()[index] = SatelliteSlot::Used(num, value);
        }
    }
}

impl<T> Default for Satellite<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// A bounded table of peer records.
///
/// Slots are explicit because [`User`] is not `Copy`; the table never
/// allocates. Its capacity is its storage: a static array from the start
/// ([`Self::from_raw`]), or PSRAM handed over at boot ([`Self::attach`]).
/// The storage is kept as a pointer and length so a static table can start
/// on a static array (a `&mut` to another static is not allowed there).
#[derive(Debug)]
pub struct NodeTable {
    slots: *mut NodeSlot,
    len: usize,
    /// Positions by node (C++ `nodePositions`).
    positions: Satellite<PositionLite>,
    /// Device metrics by node (C++ `nodeTelemetry`).
    telemetry: Satellite<DeviceMetrics>,
    /// Environment metrics by node (C++ `nodeEnvironment`).
    environment: Satellite<EnvironmentMetrics>,
    /// Status messages by node (C++ `nodeStatus`).
    statuses: Satellite<StatusMessage>,
}

impl NodeTable {
    /// A table on `len` slots at `slots`.
    ///
    /// # Safety
    ///
    /// The slots must be valid, initialised (an all-zero array of
    /// [`NodeSlot`] is all [`NodeSlot::Empty`]), used by nothing else, and
    /// live for the rest of the program.
    pub const unsafe fn from_raw(slots: *mut NodeSlot, len: usize) -> Self {
        Self {
            slots,
            len,
            positions: Satellite::new(),
            telemetry: Satellite::new(),
            environment: Satellite::new(),
            statuses: Satellite::new(),
        }
    }

    /// A table with no storage, holding no node until [`Self::attach`].
    /// All zeros (a null pointer), so a `static` of it lives in `.bss` and
    /// costs no flash.
    pub const fn new() -> Self {
        // SAFETY: a null table has no slots; `slots` never reads it.
        unsafe { Self::from_raw(core::ptr::null_mut(), 0) }
    }

    fn slots(&self) -> &[NodeSlot] {
        if self.slots.is_null() {
            return &[];
        }
        // SAFETY: `from_raw` / `attach` handed over `len` valid slots.
        unsafe { core::slice::from_raw_parts(self.slots, self.len) }
    }

    fn slots_mut(&mut self) -> &mut [NodeSlot] {
        if self.slots.is_null() {
            return &mut [];
        }
        // SAFETY: as `slots`, and `&mut self` makes this the only access.
        unsafe { core::slice::from_raw_parts_mut(self.slots, self.len) }
    }

    /// Takes `storage` as the table's slots (emptied first), replacing the
    /// ones it had, whose nodes are dropped. The table holds `storage.len()`
    /// peers.
    pub fn attach(&mut self, storage: &'static mut [NodeSlot]) {
        for slot in storage.iter_mut() {
            *slot = NodeSlot::Empty;
        }
        self.slots = storage.as_mut_ptr();
        self.len = storage.len();
        self.clear_satellites();
    }

    /// Takes the satellite lists' storage; an empty slice leaves that list
    /// switched off.
    pub fn attach_satellites(
        &mut self,
        positions: &'static mut [SatelliteSlot<PositionLite>],
        telemetry: &'static mut [SatelliteSlot<DeviceMetrics>],
        environment: &'static mut [SatelliteSlot<EnvironmentMetrics>],
    ) {
        self.positions.attach(positions);
        self.telemetry.attach(telemetry);
        self.environment.attach(environment);
    }

    /// Takes the storage of the status list; none leaves it switched off.
    pub fn attach_statuses(&mut self, statuses: &'static mut [SatelliteSlot<StatusMessage>]) {
        self.statuses.attach(statuses);
    }

    fn clear_satellites(&mut self) {
        self.positions.clear();
        self.telemetry.clear();
        self.environment.clear();
        self.statuses.clear();
    }

    /// The position list.
    pub fn positions(&self) -> &Satellite<PositionLite> {
        &self.positions
    }

    /// The device-metrics list.
    pub fn telemetry(&self) -> &Satellite<DeviceMetrics> {
        &self.telemetry
    }

    /// The environment list.
    pub fn environments(&self) -> &Satellite<EnvironmentMetrics> {
        &self.environment
    }

    /// A node's last position, where the board keeps positions.
    pub fn position(&self, num: NodeNum) -> Option<&PositionLite> {
        self.positions.get(num)
    }

    /// A node's last device metrics, where the board keeps them.
    pub fn device_metrics(&self, num: NodeNum) -> Option<&DeviceMetrics> {
        self.telemetry.get(num)
    }

    /// Staleness of a satellite owner for eviction: a node no longer in the
    /// table first, then the one heard longest ago.
    fn owner_staleness(&self, now: Millis) -> impl Fn(NodeNum) -> (bool, (bool, u32)) + '_ {
        move |owner| match self.get(owner) {
            Some(record) => (true, record.recency(now)),
            None => (false, (false, 0)),
        }
    }

    /// Stores a node's position. A full list gives up the stalest node's.
    pub fn set_position(&mut self, num: NodeNum, position: PositionLite, now: Millis) {
        let mut positions = core::mem::take(&mut self.positions);
        positions.insert(num, position, self.owner_staleness(now));
        self.positions = positions;
    }

    /// Stores a node's device metrics. A full list gives up the stalest
    /// node's.
    pub fn set_device_metrics(&mut self, num: NodeNum, metrics: DeviceMetrics, now: Millis) {
        let mut telemetry = core::mem::take(&mut self.telemetry);
        telemetry.insert(num, metrics, self.owner_staleness(now));
        self.telemetry = telemetry;
    }

    /// Peers the table can hold.
    pub fn capacity(&self) -> usize {
        self.len
    }

    /// C++ `MAX_NUM_NODES` for this table: the peers plus ourselves.
    pub fn max_nodes(&self) -> usize {
        self.len + 1
    }

    /// Most nodes that may be favourite, ignored or verified (C++
    /// `MAX_NUM_NODES - 2`), so a full table always has two it can evict.
    pub fn max_protected(&self) -> usize {
        self.max_nodes().saturating_sub(2)
    }

    /// Stores a node's latest environment metrics. A full list gives up the
    /// stalest node's.
    pub fn set_environment(&mut self, num: NodeNum, metrics: EnvironmentMetrics, now: Millis) {
        let mut environment = core::mem::take(&mut self.environment);
        environment.insert(num, metrics, self.owner_staleness(now));
        self.environment = environment;
    }

    /// The status list.
    pub fn statuses(&self) -> &Satellite<StatusMessage> {
        &self.statuses
    }

    /// Stores a node's status. A full list gives up the stalest node's.
    pub fn set_status(&mut self, num: NodeNum, status: StatusMessage, now: Millis) {
        let mut statuses = core::mem::take(&mut self.statuses);
        statuses.insert(num, status, self.owner_staleness(now));
        self.statuses = statuses;
    }

    /// The stored environment metrics.
    pub fn environment(&self) -> impl Iterator<Item = (NodeNum, &EnvironmentMetrics)> {
        self.environment.iter()
    }

    /// Empties the table in place.
    ///
    /// Use this instead of `*table = NodeTable::new()`: that builds a whole
    /// new table (~45 KB for 100 nodes) as a stack temporary before moving it
    /// in, which is enough to overflow a firmware stack.
    pub fn clear(&mut self) {
        for slot in self.slots_mut().iter_mut() {
            *slot = NodeSlot::Empty;
        }
        self.clear_satellites();
    }

    /// Number of occupied slots.
    pub fn len(&self) -> usize {
        self.slots()
            .iter()
            .filter(|slot| matches!(slot, NodeSlot::Occupied(_)))
            .count()
    }

    /// True when the table contains no peers.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of favourite, ignored or verified peers.
    pub fn protected_count(&self) -> usize {
        self.iter().filter(|record| record.is_protected()).count()
    }

    /// Sets or clears a protection flag (C++ `setProtectedFlag`). A node that
    /// is not protected yet is refused once [`Self::max_protected`] are. Returns
    /// `None` for an unknown node, else whether the flag was applied.
    pub fn set_protection(
        &mut self,
        num: NodeNum,
        protection: Protection,
        on: bool,
    ) -> Option<bool> {
        let full = self.protected_count() >= self.max_protected();
        let record = self.get_mut(num)?;
        let allowed = !on || record.is_protected() || !full;
        if allowed {
            *record.flag_mut(protection) = on;
        }
        Some(allowed)
    }

    /// Drops the nodes that never sent their user info (no long or short
    /// name), as C++ `NodeDB::cleanupMeshDB` does after loading the NodeDB
    /// at boot (meshtastic/firmware #2798: such entries broke the node-number
    /// choice and the apps cannot show them). C++ keeps ignored nodes, so a
    /// block set by bare node ID survives; OxiMesh also keeps favourites
    /// (Jenny, 2026-12-07). Returns how many were dropped.
    pub fn purge_nameless(&mut self) -> usize {
        let mut dropped = 0;
        for index in 0..self.len {
            let gone = match &self.slots()[index] {
                NodeSlot::Occupied(record) => {
                    let nameless =
                        record.user.long_name.is_empty() && record.user.short_name.is_empty();
                    (nameless && !record.is_favorite && !record.is_ignored).then_some(record.num)
                }
                NodeSlot::Empty => None,
            };
            if let Some(num) = gone {
                self.slots_mut()[index] = NodeSlot::Empty;
                // Its satellite entries go with it, as in C++.
                self.erase_satellites(num);
                dropped += 1;
            }
        }
        dropped
    }

    /// Drops what a node told us about itself beyond its identity (C++
    /// `eraseNodeSatellites`): position, telemetry, environment metrics and
    /// status.
    pub fn erase_satellites(&mut self, num: NodeNum) {
        self.positions.remove(num);
        self.telemetry.remove(num);
        self.environment.remove(num);
        self.statuses.remove(num);
    }

    /// Looks up a peer by node number.
    pub fn get(&self, num: NodeNum) -> Option<&NodeRecord> {
        self.slots().iter().find_map(|slot| match slot {
            NodeSlot::Occupied(record) if record.num == num => Some(record),
            _ => None,
        })
    }

    /// Looks up a peer by node number for mutation.
    pub fn get_mut(&mut self, num: NodeNum) -> Option<&mut NodeRecord> {
        self.slots_mut().iter_mut().find_map(|slot| match slot {
            NodeSlot::Occupied(record) if record.num == num => Some(record),
            _ => None,
        })
    }

    /// Iterates over occupied records in slot order.
    pub fn iter(&self) -> impl Iterator<Item = &NodeRecord> {
        self.slots().iter().filter_map(|slot| match slot {
            NodeSlot::Occupied(record) => Some(record),
            NodeSlot::Empty => None,
        })
    }

    /// Iterates over occupied records mutably.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut NodeRecord> {
        self.slots_mut().iter_mut().filter_map(|slot| match slot {
            NodeSlot::Occupied(record) => Some(record),
            NodeSlot::Empty => None,
        })
    }

    /// Records that a peer was heard, creating it when necessary.
    ///
    /// A full table evicts a record first; see `eviction_candidate`.
    pub fn touch(
        &mut self,
        num: NodeNum,
        now: Millis,
        snr_q4: i16,
        hops_away: Option<u8>,
        channel: u8,
        via_mqtt: bool,
    ) -> &mut NodeRecord {
        let record = self.ensure(num, now);
        record.num = num;
        record.last_heard = Some(now);
        record.snr_q4 = snr_q4;
        record.hops_away = hops_away;
        record.channel = channel;
        record.via_mqtt = via_mqtt;
        record
    }

    /// Stores a peer's advertised `User` payload.
    ///
    /// The record is created if this is the first time we have seen the node.
    pub fn update_user(&mut self, num: NodeNum, user: User, now: Millis) -> &mut NodeRecord {
        let record = self.ensure(num, now);
        record.num = num;
        record.user = user;
        if record.last_heard.is_none() {
            record.last_heard = Some(now);
        }
        record
    }

    /// The record for `num`, created empty if needed (C++
    /// `getOrCreateMeshNode`).
    pub fn ensure(&mut self, num: NodeNum, now: Millis) -> &mut NodeRecord {
        let slot = self.slot_for(num, now);
        if matches!(self.slots()[slot], NodeSlot::Empty) {
            self.slots_mut()[slot] = NodeSlot::Occupied(NodeRecord::new(num));
        }
        match &mut self.slots_mut()[slot] {
            NodeSlot::Occupied(record) => record,
            NodeSlot::Empty => unreachable!("slot was just filled"),
        }
    }

    /// Inserts or replaces a complete record.
    pub fn upsert(&mut self, record: NodeRecord, now: Millis) {
        let slot = self.slot_for(record.num, now);
        self.slots_mut()[slot] = NodeSlot::Occupied(record);
    }

    /// Removes a peer, returning its record.
    pub fn remove(&mut self, num: NodeNum) -> Option<NodeRecord> {
        let slot = self
            .slots()
            .iter()
            .position(|slot| matches!(slot, NodeSlot::Occupied(record) if record.num == num))?;
        self.erase_satellites(num);
        match core::mem::replace(&mut self.slots_mut()[slot], NodeSlot::Empty) {
            NodeSlot::Occupied(record) => Some(record),
            NodeSlot::Empty => None,
        }
    }

    /// The slot that holds `num`, or an empty one for it. A full table evicts
    /// a record first.
    fn slot_for(&mut self, num: NodeNum, now: Millis) -> usize {
        let holds = |wanted: fn(&NodeSlot, NodeNum) -> bool| {
            self.slots().iter().position(|slot| wanted(slot, num))
        };
        if let Some(slot) = holds(|slot, num| matches!(slot, NodeSlot::Occupied(r) if r.num == num))
            .or_else(|| holds(|slot, _| matches!(slot, NodeSlot::Empty)))
        {
            return slot;
        }

        let slot = self.eviction_candidate(now);
        if let NodeSlot::Occupied(evicted) = &self.slots()[slot] {
            let evicted = evicted.num;
            self.erase_satellites(evicted);
        }
        self.slots_mut()[slot] = NodeSlot::Empty;
        slot
    }

    /// Which record a full table gives up (C++ `getOrCreateMeshNode`): the
    /// oldest one without a public key, else the oldest one. Favourite,
    /// ignored and verified nodes go only when nothing else is left.
    fn eviction_candidate(&self, now: Millis) -> usize {
        let oldest = |wanted: fn(&NodeRecord) -> bool| {
            self.slots()
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| match slot {
                    NodeSlot::Occupied(record) if wanted(record) => {
                        Some((index, record.recency(now)))
                    }
                    _ => None,
                })
                .min_by_key(|(_, recency)| *recency)
                .map(|(index, _)| index)
        };
        oldest(|record| !record.is_protected() && record.user.public_key.is_empty())
            .or_else(|| oldest(|record| !record.is_protected()))
            .or_else(|| oldest(|_| true))
            .unwrap_or(0)
    }
}

// SAFETY: the table is the only user of its slots (`from_raw`/`attach`),
// and the node state keeps it behind a lock.
unsafe impl Send for NodeTable {}

impl Default for NodeTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use heapless::String;
    use oximesh_time::Millis;

    use super::{NodeRecord, NodeTable, Protection, EMPTY_SLOT, MAX_NODES, MAX_PROTECTED};
    use crate::packet::NodeNum;

    extern crate std;

    /// A table with `peers` slots of leaked test storage.
    fn table(peers: usize) -> NodeTable {
        let mut table = NodeTable::new();
        table.attach(std::boxed::Box::leak(
            std::vec![EMPTY_SLOT; peers].into_boxed_slice(),
        ));
        table
    }

    fn satellites<T>(len: usize) -> &'static mut [super::SatelliteSlot<T>] {
        std::boxed::Box::leak(
            (0..len)
                .map(|_| super::SatelliteSlot::Empty)
                .collect::<std::vec::Vec<_>>()
                .into_boxed_slice(),
        )
    }

    #[test]
    fn nameless_nodes_are_purged_but_favourites_and_ignored_stay() {
        let mut table = table(8);
        table.attach_satellites(satellites(4), satellites(0), satellites(0));
        let now = Millis::from_millis(0);
        let node = |n: u32| NodeNum::from_u32(n);
        for n in 1..=4 {
            table.touch(node(n), now, 0, None, 0, false);
            table.set_position(
                node(n),
                oximesh_proto::meshtastic::PositionLite::default(),
                now,
            );
        }
        // 1 named, 2 nameless, 3 nameless favourite, 4 nameless ignored
        table.get_mut(node(1)).unwrap().user.short_name = String::try_from("ab").unwrap();
        table.get_mut(node(3)).unwrap().is_favorite = true;
        table.get_mut(node(4)).unwrap().is_ignored = true;
        assert_eq!(table.purge_nameless(), 1);
        assert!(table.get(node(2)).is_none());
        assert_eq!(table.position(node(2)), None);
        assert_eq!(table.len(), 3);
        assert_eq!(table.positions().len(), 3);
    }

    #[test]
    fn satellites_that_are_off_keep_nothing() {
        let mut table = table(4);
        let now = Millis::from_millis(0);
        table.touch(NodeNum::from_u32(1), now, 0, None, 0, false);
        table.set_position(
            NodeNum::from_u32(1),
            oximesh_proto::meshtastic::PositionLite::default(),
            now,
        );
        table.set_environment(
            NodeNum::from_u32(1),
            oximesh_proto::meshtastic::EnvironmentMetrics::default(),
            now,
        );
        assert_eq!(table.position(NodeNum::from_u32(1)), None);
        assert_eq!(table.environment().count(), 0);
        assert_eq!(table.positions().capacity(), 0);
    }

    #[test]
    fn a_full_satellite_list_gives_up_the_stalest_node() {
        let mut table = table(8);
        table.attach_satellites(satellites(0), satellites(0), satellites(3));
        let node = |n: u32| NodeNum::from_u32(n);
        let reading = |temperature: f32| {
            let mut metrics = oximesh_proto::meshtastic::EnvironmentMetrics::default();
            metrics.set_temperature(temperature);
            metrics
        };
        // Nodes 1..=3 heard at 10, 30 and 20 ms.
        for (n, heard) in [(1, 10), (2, 30), (3, 20)] {
            table.touch(node(n), Millis::from_millis(heard), 0, None, 0, false);
        }
        let now = Millis::from_millis(40);
        table.set_environment(node(1), reading(20.0), now);
        table.set_environment(node(1), reading(21.0), now);
        assert_eq!(table.environment().count(), 1);
        assert_eq!(table.environment().next().unwrap().1.temperature, 21.0);
        table.set_environment(node(2), reading(2.0), now);
        table.set_environment(node(3), reading(3.0), now);
        // Full: node 4 takes the place of node 1, heard longest ago.
        table.touch(node(4), Millis::from_millis(35), 0, None, 0, false);
        table.set_environment(node(4), reading(4.0), now);
        assert_eq!(table.environment().count(), 3);
        assert!(table.environment().all(|(num, _)| num != node(1)));
        // A removed node takes its entry along, freeing a place.
        table.remove(node(2));
        table.set_environment(node(9), reading(9.0), now);
        assert_eq!(table.environment().count(), 3);
        table.clear();
        assert_eq!(table.environment().count(), 0);
    }

    #[test]
    fn a_psram_sized_table_holds_250_nodes_like_cpp() {
        let mut table = table(249);
        assert_eq!(
            (table.capacity(), table.max_nodes(), table.max_protected()),
            (249, 250, 248)
        );
        for n in 1..=249u32 {
            table.touch(
                NodeNum::from_u32(n),
                Millis::from_millis(n),
                0,
                None,
                0,
                false,
            );
        }
        assert_eq!(table.len(), 249);
        // The 250th peer evicts the oldest, as before.
        table.touch(
            NodeNum::from_u32(1000),
            Millis::from_millis(5000),
            0,
            None,
            0,
            false,
        );
        assert_eq!(table.len(), 249);
        assert!(table.get(NodeNum::from_u32(1)).is_none());
        assert!(table.get(NodeNum::from_u32(1000)).is_some());
    }

    #[test]
    fn slots_are_carved_aligned_out_of_raw_memory() {
        let size = core::mem::size_of::<super::NodeSlot>();
        let bytes = std::boxed::Box::leak(std::vec![0xAAu8; 10 * size + 3].into_boxed_slice());
        // Start off-alignment, as PSRAM handed out by the byte might.
        // SAFETY: a leaked buffer of `10 * size + 3` bytes, used by nothing
        // else; the range starts one byte in and stays inside it.
        let slots = unsafe { super::slots_in(bytes.as_mut_ptr().add(1), 10 * size + 2) };
        assert_eq!(
            slots
                .as_ptr()
                .align_offset(core::mem::align_of::<super::NodeSlot>()),
            0
        );
        assert!(slots.len() >= 9);
        assert!(slots
            .iter()
            .all(|slot| matches!(slot, super::NodeSlot::Empty)));
        let mut table = NodeTable::new();
        assert_eq!(table.capacity(), 0);
        table.attach(slots);
        table.touch(
            NodeNum::from_u32(7),
            Millis::from_millis(1),
            0,
            None,
            0,
            false,
        );
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn the_heard_slot_and_freshness_survive_the_file() {
        let mut record = NodeRecord::new(NodeNum::from_u32(0x1234_5678));
        assert_eq!(NodeRecord::from_lite(&record.to_lite()).heard_slot, None);
        record.heard_slot = Some(0xABC);
        record.hops_away = Some(0);
        record.last_heard_epoch = Some(1_700_000_000);
        let record = NodeRecord::from_lite(&record.to_lite());
        assert_eq!(record.heard_slot, Some(0xABC));
        let now = Millis::from_millis(5_000);
        assert!(record.is_fresh_neighbour(now, Some(1_700_007_199)));
        assert!(!record.is_fresh_neighbour(now, Some(1_700_007_200)));
        // Loaded from flash without a clock: nobody knows.
        assert!(!record.is_fresh_neighbour(now, None));
        let mut heard = record.clone();
        heard.last_heard = Some(now);
        assert!(heard.is_fresh_neighbour(now, None));
        heard.hops_away = Some(1);
        assert!(!heard.is_fresh_neighbour(now, None));
    }

    #[test]
    fn node_database_records_round_trip_through_node_info_lite() {
        use heapless::String;
        use oximesh_proto::meshtastic::{HardwareModel, NodeInfoLite};

        let mut lite = NodeInfoLite::default();
        lite.set_num(0x1234_5678)
            .set_last_heard(1_700_000_000)
            .set_channel(2)
            .set_hops_away(3)
            .set_long_name(String::try_from("Test Node").unwrap())
            .set_short_name(String::try_from("TST").unwrap())
            .set_hw_model(HardwareModel::HeltecV3)
            .set_public_key(heapless::Vec::from_slice(&[7u8; 32]).unwrap())
            .set_snr_q4(-17);

        let record = NodeRecord::from_lite(&lite);
        assert_eq!(record.num.as_u32(), 0x1234_5678);
        assert_eq!(record.last_heard_epoch, Some(1_700_000_000));
        assert_eq!(record.hops_away, Some(3));
        assert_eq!(record.snr_q4, -17);
        assert_eq!(record.user.id.as_str(), "!12345678");
        assert_eq!(record.user.public_key.as_slice(), &[7u8; 32]);

        let back = record.to_lite();
        assert_eq!(back.num, lite.num);
        assert_eq!(back.last_heard, 1_700_000_000);
        assert_eq!(back.channel, 2);
        assert_eq!(back.hops_away(), Some(&3));
        assert_eq!(back.snr_q4, -17);
        assert_eq!(back.long_name.as_str(), "Test Node");
        assert_eq!(back.short_name.as_str(), "TST");
    }

    #[test]
    fn clear_empties_the_table_in_place() {
        let mut table = table(4);
        let now = Millis::from_millis(1_000);
        table.upsert(NodeRecord::new(NodeNum::from_u32(1)), now);
        table.upsert(NodeRecord::new(NodeNum::from_u32(2)), now);
        assert_eq!(table.len(), 2);

        table.clear();

        assert!(table.is_empty());
        assert!(table.get(NodeNum::from_u32(1)).is_none());
        // The table stays usable after clearing.
        table.upsert(NodeRecord::new(NodeNum::from_u32(3)), now);
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn a_new_record_has_no_last_heard_time() {
        let record = NodeRecord::new(NodeNum::from_u32(0x1234));

        assert_eq!(record.num.as_u32(), 0x1234);
        assert!(record.last_heard.is_none());
        assert!(record.user.long_name.is_empty());
    }

    #[test]
    fn the_node_cap_matches_the_cpp_build() {
        let expected = if cfg!(feature = "nodes-50") {
            50
        } else if cfg!(feature = "nodes-60") {
            60
        } else {
            100
        };
        assert_eq!(MAX_NODES, expected);
    }

    #[test]
    fn touch_creates_and_updates_a_record() {
        let mut table = table(4);
        let num = NodeNum::from_u32(0x1122_3344);

        let record = table.touch(num, Millis::from_millis(10), 24, Some(2), 0, false);
        assert_eq!(record.snr_q4, 24);
        assert_eq!(table.len(), 1);

        table.touch(num, Millis::from_millis(20), -8, Some(1), 0, false);
        assert_eq!(table.len(), 1);
        assert_eq!(
            table.get(num).unwrap().last_heard,
            Some(Millis::from_millis(20))
        );
        assert_eq!(table.get(num).unwrap().snr_q4, -8);
    }

    #[test]
    fn a_full_table_evicts_the_oldest_peer() {
        let mut table = table(2);
        let first = NodeNum::from_u32(1);
        let second = NodeNum::from_u32(2);
        let third = NodeNum::from_u32(3);

        table.touch(first, Millis::from_millis(10), 0, None, 0, false);
        table.touch(second, Millis::from_millis(20), 0, None, 0, false);
        table.touch(third, Millis::from_millis(30), 0, None, 0, false);

        assert!(table.get(first).is_none());
        assert!(table.get(second).is_some());
        assert!(table.get(third).is_some());
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn a_full_table_of_loaded_records_evicts_by_stored_time() {
        let now = Millis::from_millis(0);
        let loaded = |num: u32, epoch: u32| {
            let mut record = NodeRecord::new(NodeNum::from_u32(num));
            record.last_heard_epoch = Some(epoch);
            record
        };
        let mut table = table(2);
        table.upsert(loaded(1, 300), now);
        table.upsert(loaded(2, 100), now);
        table.upsert(loaded(3, 200), now);

        assert!(table.get(NodeNum::from_u32(2)).is_none());
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn eviction_spares_protected_nodes_and_prefers_nodes_without_a_key() {
        let now = Millis::from_millis(50);
        let mut table = table(3);
        table
            .touch(
                NodeNum::from_u32(1),
                Millis::from_millis(10),
                0,
                None,
                0,
                false,
            )
            .is_favorite = true;
        let keyed = table.touch(
            NodeNum::from_u32(2),
            Millis::from_millis(20),
            0,
            None,
            0,
            false,
        );
        keyed.user.public_key.extend_from_slice(&[7; 32]).unwrap();
        table.touch(
            NodeNum::from_u32(3),
            Millis::from_millis(30),
            0,
            None,
            0,
            false,
        );

        // Node 3 is the newest, but the only one without a key.
        let newest = table.touch(NodeNum::from_u32(4), now, 0, None, 0, false);
        newest.user.public_key.extend_from_slice(&[8; 32]).unwrap();
        assert!(table.get(NodeNum::from_u32(3)).is_none());
        // Next the older keyed node goes; the favourite stays.
        table.touch(NodeNum::from_u32(5), now, 0, None, 0, false);
        assert!(table.get(NodeNum::from_u32(2)).is_none());
        assert!(table.get(NodeNum::from_u32(1)).is_some());
    }

    #[test]
    fn an_evicted_slot_does_not_leak_the_old_node_into_the_new_one() {
        let mut table = table(1);
        let old = table.touch(
            NodeNum::from_u32(1),
            Millis::from_millis(10),
            0,
            None,
            0,
            false,
        );
        old.is_muted = true;
        old.next_hop = 9;

        let new = table.touch(
            NodeNum::from_u32(2),
            Millis::from_millis(20),
            0,
            None,
            0,
            false,
        );
        assert!(!new.is_muted);
        assert_eq!(new.next_hop, 0);
    }

    #[test]
    fn the_protected_limit_leaves_two_nodes_evictable() {
        let now = Millis::from_millis(0);
        let mut table = table(MAX_NODES - 1);
        for n in 1..=MAX_PROTECTED as u32 + 1 {
            table.touch(NodeNum::from_u32(n), now, 0, None, 0, false);
        }
        for n in 1..=MAX_PROTECTED as u32 {
            let num = NodeNum::from_u32(n);
            assert_eq!(
                table.set_protection(num, Protection::Favorite, true),
                Some(true)
            );
        }
        let last = NodeNum::from_u32(MAX_PROTECTED as u32 + 1);

        assert_eq!(
            table.set_protection(last, Protection::Ignored, true),
            Some(false)
        );
        assert!(!table.get(last).unwrap().is_ignored);
        // A node that is already protected may gain another flag.
        let first = NodeNum::from_u32(1);
        assert_eq!(
            table.set_protection(first, Protection::Verified, true),
            Some(true)
        );
        // Clearing always works, and frees a place.
        assert_eq!(
            table.set_protection(first, Protection::Favorite, false),
            Some(true)
        );
        assert_eq!(
            table.set_protection(first, Protection::Verified, false),
            Some(true)
        );
        assert_eq!(
            table.set_protection(last, Protection::Ignored, true),
            Some(true)
        );
        assert_eq!(
            table.set_protection(NodeNum::from_u32(999), Protection::Favorite, true),
            None
        );
    }

    #[test]
    fn node_flags_round_trip_through_nodes_proto() {
        let mut record = NodeRecord::new(NodeNum::from_u32(0x1234));
        record.is_favorite = true;
        record.is_ignored = true;
        record.is_muted = true;
        record.is_key_manually_verified = true;
        record.has_xeddsa_signed = true;
        record.via_mqtt = true;
        record.user.is_licensed = true;
        record.user.set_is_unmessagable(true);

        let lite = record.to_lite();
        assert_eq!(lite.bitfield & (1 << 0), 1 << 0);
        assert_eq!(lite.bitfield & (1 << 1), 1 << 1);
        assert_eq!(lite.bitfield & (1 << 2), 1 << 2);
        assert_eq!(lite.bitfield & (1 << 3), 1 << 3);
        assert_eq!(lite.bitfield & (1 << 4), 1 << 4);
        assert_eq!(lite.bitfield & (1 << 9), 1 << 9);

        let back = NodeRecord::from_lite(&lite);
        assert!(back.is_favorite);
        assert!(back.is_ignored);
        assert!(back.is_muted);
        assert!(back.is_key_manually_verified);
        assert!(back.has_xeddsa_signed);
        assert!(back.via_mqtt);
        assert!(back.user.is_licensed);
        assert_eq!(back.user.is_unmessagable(), Some(&true));
        // Unset stays unset (bit 8 clear).
        let plain = NodeRecord::from_lite(&NodeRecord::from_lite(&lite).to_lite());
        assert!(plain.user.is_licensed);
    }

    #[test]
    fn update_user_keeps_the_first_last_heard_time() {
        let mut table = table(2);
        let num = NodeNum::from_u32(7);
        table.touch(num, Millis::from_millis(10), 0, None, 0, false);

        let mut user = oximesh_proto::meshtastic::User::default();
        user.set_long_name(String::try_from("peer").unwrap());
        table.update_user(num, user, Millis::from_millis(50));

        let record = table.get(num).unwrap();
        assert_eq!(record.user.long_name.as_str(), "peer");
        assert_eq!(record.last_heard, Some(Millis::from_millis(10)));
    }
}
