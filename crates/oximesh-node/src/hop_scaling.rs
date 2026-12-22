// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! C++ `HopScalingModule`: a sampled hop-distance histogram that recommends a
//! hop limit for this node's own routine broadcasts.
//!
//! 128 packed records (16-bit node hash, 3-bit hops, 13-bit hourly seen
//! bitmap) hold a hash-space subsample of the mesh. Once per hour the
//! histogram is walked to find the smallest hop limit that reaches
//! [`TARGET_AFFECTED_NODES`]; that recommendation is only applied while the
//! smoothed channel utilisation says the channel is congested.
//!
//! The struct has no globals: the caller passes the smoothed channel
//! utilisation (C++ `airTime->smoothedChannelUtilizationPercent()`) and the
//! device role to [`HopScaling::run_once`], and persists [`HopScaling::to_bytes`]
//! to [`STATE_FILE`] whenever `run_once` reports an hourly roll (C++ saves at
//! the end of every `rollHour()`).
//!
//! Callers, as in C++:
//! - `NodeDB::updateFrom` feeds [`HopScaling::sample`] with `mp.from` and
//!   `max(0, hopsAway)` for LoRa packets that are not `via_mqtt`.
//! - `Router::send` caps our own POSITION/TELEMETRY/NODEINFO/NEIGHBORINFO
//!   broadcasts: `hop_limit = min(hop_limit, last_required_hop())`.

use heapless::Vec;
use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;

/// Histogram slots.
pub const CAPACITY: usize = 128;
/// Smallest sampling/filtering denominator.
pub const DENOM_MIN: u8 = 1;
/// Largest sampling/filtering denominator.
pub const DENOM_MAX: u8 = 128;
/// Largest hop count a record can hold.
pub const MAX_HOP: u8 = 7;
/// C++ `HOP_MAX`: the most hops a packet may be sent with.
pub const HOP_MAX: u8 = 7;
/// Fill level (percent of [`CAPACITY`]) that triggers a trim on a new node.
pub const FILL_HIGH_PCT: u8 = 80;
/// Fill level below which the hourly roll halves the sampling denominator.
pub const FILL_LOW_PCT: u8 = 20;
/// Hourly rolls the filtering denominator is held before it may step down.
pub const FILTER_DENOM_HOLD_ROLLS: u8 = 13;
/// Hop-walk threshold (`default_hop_scaling_min_target_nodes`).
pub const TARGET_AFFECTED_NODES: u16 = 40;
/// Generous extension ceiling (`default_hop_scaling_max_target_nodes`).
pub const MAX_TARGET_NODES: u16 = 80;
/// Politeness numerators are over this denominator.
pub const POLITENESS_DENOM: u8 = 4;
/// Politeness 4/4: extend by a hop up to [`MAX_TARGET_NODES`].
pub const POLITENESS_GENEROUS: u8 = 4;
/// Politeness 2/4: extend up to the midpoint of the target range.
pub const POLITENESS_DEFAULT: u8 = 2;
/// Politeness 1/4: extend up to a quarter of the target range.
pub const POLITENESS_STRICT: u8 = 1;
/// `run_once` calls per hourly roll.
pub const RUNS_PER_HOUR: u8 = 12;
/// Smoothed utilisation (percent) that engages the congestion gate.
pub const CONGESTION_ENGAGE_PCT: u8 = 20;
/// Smoothed utilisation (percent) that releases the congestion gate.
pub const CONGESTION_RELEASE_PCT: u8 = 12;
/// Consecutive `run_once` calls a threshold must hold before the gate flips.
pub const CONGESTION_CONFIRM_RUNS: u8 = 3;
/// Smoothed utilisation (percent) at which politeness becomes strict.
pub const CONGESTION_STRICT_PCT: u8 = 25;
/// Hop floor for ROUTER, ROUTER_LATE and CLIENT_BASE while congested.
pub const INFRASTRUCTURE_HOP_FLOOR: u8 = 3;
/// Delay from boot to the first `run_once` call.
pub const INITIAL_DELAY_MS: u32 = 30 * 1000;
/// Interval between `run_once` calls.
pub const RUN_INTERVAL_MS: u32 = 5 * 60 * 1000;

/// C++ `HISTOGRAM_STATE_FILE`.
pub const STATE_FILE: &str = "/prefs/hopScalingState.bin";
/// C++ `HISTOGRAM_STATE_MAGIC` (`'HST2'`).
const STATE_MAGIC: u32 = 0x4853_5432;
/// C++ `HISTOGRAM_STATE_VERSION`.
const STATE_VERSION: u8 = 1;
/// Header bytes before the record array.
const STATE_HEADER_BYTES: usize = 10;
/// Size of the packed C++ `PersistedHistogram`.
pub const STATE_BYTES: usize = STATE_HEADER_BYTES + CAPACITY * 4;

/// Hours in the seen bitmap.
const SEEN_HOURS: usize = 13;
const SEEN_MASK: u32 = 0x1FFF;

/// C++ `Record` bitfield as GCC lays it out on little-endian targets:
/// bits 0-15 node hash, 16-18 hops away, 19-31 seen-hours bitmap.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Record(u32);

impl Record {
    fn new(hash: u16, hops: u8, seen: u32) -> Self {
        Self(u32::from(hash) | (u32::from(hops & 7) << 16) | ((seen & SEEN_MASK) << 19))
    }

    fn hash(self) -> u16 {
        self.0 as u16
    }

    fn hops(self) -> u8 {
        ((self.0 >> 16) & 7) as u8
    }

    /// Bit 0 = current hour, bit 12 = 12 hours ago.
    fn seen(self) -> u32 {
        self.0 >> 19
    }

    fn seen_in_last_13h(self) -> bool {
        self.seen() != 0
    }
}

/// Per-hop node counts from the last hourly roll (raw, not scaled).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct PerHopCounts {
    /// Entries counted at each hop distance.
    pub per_hop: [u16; MAX_HOP as usize + 1],
    /// Sum of `per_hop`.
    pub total: u16,
    /// The filtering denominator of this tally: one entry stands for this
    /// many nodes.
    pub denominator: u8,
}

impl PerHopCounts {
    /// Estimated active direct neighbours.
    pub fn direct_nodes(&self) -> u32 {
        u32::from(self.per_hop[0]) * u32::from(self.denominator)
    }
}

/// Mesh activity trend from the last hourly roll, scaled to an estimated
/// full-mesh population.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct MeshTrendStats {
    /// Estimated nodes per hour slot (0 = just-completed hour, 12 = 12 h ago).
    pub scaled_per_hour: [u16; SEEN_HOURS],
    /// Heard this hour with no older history.
    pub new_this_hour: u16,
    /// Heard this hour and in at least one older hour.
    pub returning_this_hour: u16,
    /// Heard last hour but not this hour.
    pub lapsed_since_last_hour: u16,
    /// Silent for the last 4 hours but heard 5-13 hours ago.
    pub older_than_4h: u16,
    /// Only history left is 12 hours ago.
    pub aging_out: u16,
}

/// Sampled hop histogram and the hop limit it recommends.
#[derive(Clone, Debug)]
pub struct HopScaling {
    entries: [Record; CAPACITY],
    count: u8,
    /// Admission gate: a node is stored only when its hash passes this.
    sampling_denominator: u8,
    /// Counting gate for the hourly tally; held after a scale-up.
    filtering_denominator: u8,
    hold_rolls_remaining: u8,
    /// Filtering denominator active when each seen bit was set.
    denominator_history: [u8; SEEN_HOURS],
    hash_seed: u16,
    last_per_hop: PerHopCounts,
    last_suggested_hop: u8,
    last_polite_numer: u8,
    last_trend: MeshTrendStats,
    last_required_hop: u8,
    roll_count: u8,
    utilization_avg: f32,
    congested: bool,
    congestion_confirm_runs: u8,
    initial_run_done: bool,
    runs_since_roll: u8,
}

fn passes_filter(hash: u16, denom: u8) -> bool {
    hash & u16::from(denom).wrapping_sub(1) == 0
}

/// C++ role switch in `runOnce`: the least hops a reporting role keeps.
fn role_hop_floor(role: Role) -> u8 {
    match role {
        Role::Router | Role::RouterLate | Role::ClientBase => INFRASTRUCTURE_HOP_FLOOR,
        Role::Tracker | Role::TakTracker => 2,
        Role::Sensor => 1,
        _ => 0,
    }
}

impl HopScaling {
    /// Empty histogram. C++ seeds `hash_seed` with `random()` on boot.
    pub fn new(hash_seed: u16) -> Self {
        let mut hs = Self {
            entries: [Record::default(); CAPACITY],
            count: 0,
            sampling_denominator: DENOM_MIN,
            filtering_denominator: DENOM_MIN,
            hold_rolls_remaining: 0,
            denominator_history: [DENOM_MIN; SEEN_HOURS],
            hash_seed,
            last_per_hop: PerHopCounts::default(),
            last_suggested_hop: MAX_HOP,
            last_polite_numer: POLITENESS_DEFAULT,
            last_trend: MeshTrendStats::default(),
            last_required_hop: HOP_MAX,
            roll_count: 0,
            utilization_avg: 0.0,
            congested: false,
            congestion_confirm_runs: 0,
            initial_run_done: false,
            runs_since_roll: 0,
        };
        hs.clear(hash_seed);
        hs
    }

    /// C++ `clear()`: reset the histogram and its cached results. Like C++,
    /// it keeps the applied hop, the congestion gate and the run schedule.
    pub fn clear(&mut self, hash_seed: u16) {
        self.entries = [Record::default(); CAPACITY];
        self.count = 0;
        self.sampling_denominator = DENOM_MIN;
        self.filtering_denominator = DENOM_MIN;
        self.hold_rolls_remaining = 0;
        self.last_per_hop = PerHopCounts::default();
        self.last_suggested_hop = MAX_HOP;
        self.last_polite_numer = POLITENESS_DEFAULT;
        self.last_trend = MeshTrendStats::default();
        self.denominator_history = [DENOM_MIN; SEEN_HOURS];
        self.hash_seed = hash_seed;
    }

    fn hash_node_id(&self, node_id: u32) -> u16 {
        (node_id.wrapping_mul(2_654_435_761) >> 16) as u16 ^ self.hash_seed
    }

    fn active(&self) -> &[Record] {
        &self.entries[..usize::from(self.count)]
    }

    /// C++ `samplePacketForHistogram`: record a packet heard from `node_id`
    /// `hops` hops away. Ignored unless the node's hash is in the sampled
    /// subset; a new node is dropped when the table is full at [`DENOM_MAX`].
    pub fn sample(&mut self, node_id: u32, hops: u8) {
        let hash = self.hash_node_id(node_id);
        if !passes_filter(hash, self.sampling_denominator) {
            return;
        }
        let hops = hops.min(MAX_HOP);
        let count = usize::from(self.count);
        if let Some(entry) = self.entries[..count].iter_mut().find(|r| r.hash() == hash) {
            *entry = Record::new(hash, hops, entry.seen() | 1);
            return;
        }
        if self.fill_percentage() >= FILL_HIGH_PCT {
            self.trim_if_needed();
        }
        // C++ inserts even if the trim just raised the sampling denominator
        // past this hash (upstream behaviour, kept).
        let count = usize::from(self.count);
        if count < CAPACITY {
            self.entries[count] = Record::new(hash, hops, 1);
            self.count += 1;
        }
    }

    /// Compact the active entries to those `keep` accepts. Like C++, slots
    /// past the new count keep their old contents.
    fn retain(&mut self, keep: impl Fn(Record) -> bool) {
        let mut kept = 0;
        for i in 0..usize::from(self.count) {
            let record = self.entries[i];
            if keep(record) {
                self.entries[kept] = record;
                kept += 1;
            }
        }
        self.count = kept as u8;
    }

    /// C++ `trimIfNeeded`: evict stale entries, then if still crowded double
    /// the sampling denominator and evict entries that no longer pass it.
    fn trim_if_needed(&mut self) {
        self.retain(Record::seen_in_last_13h);
        if self.fill_percentage() >= FILL_HIGH_PCT && self.sampling_denominator < DENOM_MAX {
            self.sampling_denominator = (self.sampling_denominator * 2).min(DENOM_MAX);
            self.filtering_denominator = self.filtering_denominator.max(self.sampling_denominator);
            self.hold_rolls_remaining = FILTER_DENOM_HOLD_ROLLS;
            let filtering = self.filtering_denominator;
            for slot in &mut self.denominator_history {
                *slot = (*slot).max(filtering);
            }
            let sampling = self.sampling_denominator;
            self.retain(|r| passes_filter(r.hash(), sampling));
        }
    }

    fn smoothed_util_pct(&self) -> u8 {
        // `as` saturates; C++ casts the same clamp.
        (self.utilization_avg + 0.5).min(255.0) as u8
    }

    /// C++ `rollHour`: tally, recommend, rescale the denominators, then age
    /// every seen bitmap by one hour.
    fn roll_hour(&mut self) {
        self.denominator_history.copy_within(0..SEEN_HOURS - 1, 1);
        self.denominator_history[0] = self.filtering_denominator;

        // 1. Tally per-hop counts, per-hour activity and trend.
        let filtering = self.filtering_denominator;
        let mut counts = PerHopCounts::default();
        let mut hourly_raw = [0u16; SEEN_HOURS];
        let mut trend = MeshTrendStats::default();
        for record in self.active() {
            let hash = record.hash();
            let seen = record.seen();
            for (h, raw) in hourly_raw.iter_mut().enumerate() {
                if seen & (1 << h) != 0 && passes_filter(hash, self.denominator_history[h]) {
                    *raw += 1;
                }
            }
            if !passes_filter(hash, filtering) {
                continue;
            }
            if record.seen_in_last_13h() {
                counts.per_hop[usize::from(record.hops())] += 1;
                counts.total += 1;
            }
            let heard_this_hour = seen & 1 != 0;
            let heard_last_hour = seen & 2 != 0;
            let has_older_history = seen >> 1 != 0;
            if heard_this_hour && !has_older_history {
                trend.new_this_hour += 1;
            } else if heard_this_hour {
                trend.returning_this_hour += 1;
            }
            if !heard_this_hour && heard_last_hour {
                trend.lapsed_since_last_hour += 1;
            }
            if seen & 0xF == 0 && seen & 0x1FF0 != 0 {
                trend.older_than_4h += 1;
            }
            if seen == 1 << 12 {
                trend.aging_out += 1;
            }
        }
        counts.denominator = filtering;
        self.last_per_hop = counts;

        // 1b. Politeness from the same smoothed utilisation as the gate.
        let util = self.smoothed_util_pct();
        self.last_polite_numer = if util >= CONGESTION_STRICT_PCT {
            POLITENESS_STRICT
        } else if util >= CONGESTION_ENGAGE_PCT {
            POLITENESS_DEFAULT
        } else {
            POLITENESS_GENEROUS
        };

        // 1c. Scale the trend to a population estimate.
        let scale = |raw: u16, denom: u8| {
            (u32::from(raw) * u32::from(denom)).min(u32::from(u16::MAX)) as u16
        };
        for (h, slot) in trend.scaled_per_hour.iter_mut().enumerate() {
            *slot = scale(hourly_raw[h], self.denominator_history[h]);
        }
        trend.new_this_hour = scale(trend.new_this_hour, filtering);
        trend.returning_this_hour = scale(trend.returning_this_hour, filtering);
        trend.lapsed_since_last_hour = scale(trend.lapsed_since_last_hour, filtering);
        trend.older_than_4h = scale(trend.older_than_4h, filtering);
        trend.aging_out = scale(trend.aging_out, filtering);
        self.last_trend = trend;

        // 2. Hop walk: first hop whose scaled cumulative count reaches the
        //    target, plus one hop if the next bucket fits the politeness limit.
        let mut suggested = MAX_HOP;
        if counts.total > 0 {
            let scaled =
                |hop: u8| u32::from(counts.per_hop[usize::from(hop)]) * u32::from(filtering);
            let min = u32::from(TARGET_AFFECTED_NODES);
            let gap = u32::from(MAX_TARGET_NODES) - min;
            let mut cumulative = 0;
            for hop in 0..=MAX_HOP {
                cumulative += scaled(hop);
                if cumulative >= min {
                    suggested = hop;
                    break;
                }
            }
            if suggested < MAX_HOP {
                let denom = u32::from(POLITENESS_DENOM);
                let polite_limit = min * denom + gap * u32::from(self.last_polite_numer);
                if (cumulative + scaled(suggested + 1)) * denom <= polite_limit {
                    suggested += 1;
                }
            }
        }
        self.last_suggested_hop = suggested;

        // 3. Scale down when too few entries pass the filtering gate.
        if u32::from(counts.total) * 100 < CAPACITY as u32 * u32::from(FILL_LOW_PCT)
            && self.sampling_denominator > DENOM_MIN
        {
            self.sampling_denominator /= 2;
        }

        // 4. Hold, then halve the filtering denominator once per roll.
        if self.filtering_denominator > self.sampling_denominator {
            self.hold_rolls_remaining = self.hold_rolls_remaining.saturating_sub(1);
            if self.hold_rolls_remaining == 0 {
                self.filtering_denominator =
                    (self.filtering_denominator / 2).max(self.sampling_denominator);
            }
        }

        // 5. Open a fresh hour slot.
        for record in &mut self.entries[..usize::from(self.count)] {
            *record = Record::new(record.hash(), record.hops(), record.seen() << 1);
        }
        self.roll_count = self.roll_count.saturating_add(1);
    }

    /// C++ `updateCongestion`: flip the gate once the engage or release
    /// threshold has held for [`CONGESTION_CONFIRM_RUNS`] calls in a row.
    fn update_congestion(&mut self, channel_util_pct: f32) {
        self.utilization_avg = channel_util_pct;
        let util = self.smoothed_util_pct();
        let wants_flip = if self.congested {
            util <= CONGESTION_RELEASE_PCT
        } else {
            util >= CONGESTION_ENGAGE_PCT
        };
        self.congestion_confirm_runs = if wants_flip {
            self.congestion_confirm_runs + 1
        } else {
            0
        };
        if self.congestion_confirm_runs >= CONGESTION_CONFIRM_RUNS {
            self.congested = !self.congested;
            self.congestion_confirm_runs = 0;
        }
    }

    /// C++ `runOnce`. Call [`INITIAL_DELAY_MS`] after boot, then every
    /// [`RUN_INTERVAL_MS`]. `channel_util_pct` is AirTime's smoothed channel
    /// utilisation (0 before AirTime is up); `role` is our device role.
    ///
    /// The first call applies without rolling; every [`RUNS_PER_HOUR`]th call
    /// after it rolls the hour. Returns `true` after a roll: persist
    /// [`Self::to_bytes`] to [`STATE_FILE`] then (C++ `saveToDisk`).
    pub fn run_once(&mut self, channel_util_pct: f32, role: Role) -> bool {
        self.update_congestion(channel_util_pct);
        let first_run = !self.initial_run_done;
        let hourly = if first_run {
            self.initial_run_done = true;
            self.runs_since_roll = 0;
            true
        } else {
            self.runs_since_roll += 1;
            let due = self.runs_since_roll >= RUNS_PER_HOUR;
            if due {
                self.runs_since_roll = 0;
            }
            due
        };
        let rolled = hourly && !first_run;
        if rolled {
            self.roll_hour();
        }
        if hourly {
            if !self.congested {
                // Hand one hop back per roll.
                if self.last_required_hop < HOP_MAX {
                    self.last_required_hop += 1;
                }
            } else {
                let suggested = if self.roll_count > 0 && self.count > 0 {
                    self.last_suggested_hop
                } else {
                    HOP_MAX
                };
                self.last_required_hop = suggested.max(role_hop_floor(role));
            }
        }
        rolled
    }

    /// Hop limit to cap our own routine broadcasts at.
    pub fn last_required_hop(&self) -> u8 {
        self.last_required_hop
    }

    /// Hop limit the last hourly walk recommended (applied only when congested).
    pub fn last_suggested_hop(&self) -> u8 {
        self.last_suggested_hop
    }

    /// Occupied histogram slots.
    pub fn entry_count(&self) -> u8 {
        self.count
    }

    /// Occupied slots as a whole percent of [`CAPACITY`].
    pub fn fill_percentage(&self) -> u8 {
        (u16::from(self.count) * 100 / CAPACITY as u16) as u8
    }

    /// Admission denominator (1/N of the hash space is stored).
    pub fn sampling_denominator(&self) -> u8 {
        self.sampling_denominator
    }

    /// Counting denominator used by the hourly tally.
    pub fn filtering_denominator(&self) -> u8 {
        self.filtering_denominator
    }

    /// Politeness of the last walk: 0.25 strict, 0.5 default, 1.0 generous.
    pub fn politeness(&self) -> f32 {
        f32::from(self.last_polite_numer) / f32::from(POLITENESS_DENOM)
    }

    /// Per-hop counts from the last hourly roll.
    pub fn last_per_hop_counts(&self) -> &PerHopCounts {
        &self.last_per_hop
    }

    /// Trend stats from the last hourly roll.
    pub fn last_trend_stats(&self) -> &MeshTrendStats {
        &self.last_trend
    }

    /// Whether the congestion gate is engaged.
    pub fn is_congested(&self) -> bool {
        self.congested
    }

    /// Channel utilisation passed to the last `run_once` (C++ log line).
    pub fn utilization_avg(&self) -> f32 {
        self.utilization_avg
    }

    /// Session hash seed.
    pub fn hash_seed(&self) -> u16 {
        self.hash_seed
    }

    /// C++ `saveToDisk` payload: the packed `PersistedHistogram`, little
    /// endian. All [`CAPACITY`] slots are written, including stale ones past
    /// the entry count (upstream behaviour, kept: they come back on load).
    pub fn to_bytes(&self) -> Vec<u8, STATE_BYTES> {
        let mut out = Vec::new();
        let _ = out.extend_from_slice(&STATE_MAGIC.to_le_bytes());
        let _ = out.extend_from_slice(&[
            STATE_VERSION,
            self.sampling_denominator,
            self.filtering_denominator,
            self.hold_rolls_remaining,
        ]);
        let _ = out.extend_from_slice(&self.hash_seed.to_le_bytes());
        for record in &self.entries {
            let _ = out.extend_from_slice(&record.0.to_le_bytes());
        }
        out
    }

    /// C++ constructor + `loadFromDisk`: restore from a state file, or `None`
    /// if it is short or fails validation (C++ then keeps a fresh histogram).
    /// Like C++, only the first [`STATE_BYTES`] are read and every slot with
    /// seen bits is restored, packed to the front.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let state = bytes.get(..STATE_BYTES)?;
        let magic = u32::from_le_bytes(state[0..4].try_into().ok()?);
        let [version, sampling, filtering, hold] = state[4..8].try_into().ok()?;
        let valid = magic == STATE_MAGIC
            && version == STATE_VERSION
            && (DENOM_MIN..=DENOM_MAX).contains(&sampling)
            && filtering >= sampling
            && filtering <= DENOM_MAX
            && sampling.is_power_of_two()
            && filtering.is_power_of_two()
            && hold <= FILTER_DENOM_HOLD_ROLLS;
        if !valid {
            return None;
        }
        let mut hs = Self::new(u16::from_le_bytes([state[8], state[9]]));
        for chunk in state[STATE_HEADER_BYTES..].chunks_exact(4) {
            let record = Record(u32::from_le_bytes(chunk.try_into().ok()?));
            if record.seen_in_last_13h() {
                hs.entries[usize::from(hs.count)] = record;
                hs.count += 1;
            }
        }
        hs.sampling_denominator = sampling;
        hs.filtering_denominator = filtering;
        hs.hold_rolls_remaining = hold;
        // Not persisted; C++ assumes the filtering denominator for every hour.
        hs.denominator_history = [filtering; SEEN_HOURS];
        Some(hs)
    }
}

// ---------------------------------------------------------------------------
// The node's HopScaling (C++ `hopScalingModule`), fed by the receive path.

mod live {
    use core::cell::RefCell;

    use crate::slot::Slot;

    use critical_section::Mutex;
    use oximesh_proto::meshtastic::PortNum;
    use oximesh_store::lfs::Files;

    use super::{HopScaling, INITIAL_DELAY_MS, RUN_INTERVAL_MS, STATE_BYTES, STATE_FILE};
    use crate::state;

    struct Live {
        hs: Slot<HopScaling>,
        next_run_ms: Option<u32>,
        /// A roll changed the state since it was last written.
        dirty: bool,
        /// When it was last written (boot counts: the first write comes a
        /// day after it at the earliest).
        last_save_ms: Option<u32>,
    }

    static LIVE: Mutex<RefCell<Live>> = Mutex::new(RefCell::new(Live {
        hs: Slot::new(),
        next_run_ms: None,
        dirty: false,
        last_save_ms: None,
    }));

    /// The state file is written at most once a day (Jenny, 2026-11-30;
    /// C++ writes after every hourly roll), and before a graceful reboot.
    const SAVE_INTERVAL_MS: u32 = 24 * 60 * 60 * 1000;

    /// Asks for a write of a changed state; true when one was asked for
    /// (before a graceful reboot).
    #[inline(never)]
    pub fn flush_if_dirty() -> bool {
        let dirty = critical_section::with(|cs| {
            let mut live = LIVE.borrow(cs).borrow_mut();
            core::mem::replace(&mut live.dirty, false)
        });
        if dirty {
            state::request_save(state::SaveRequest::HopScaling);
        }
        dirty
    }

    fn with<R>(f: impl FnOnce(&mut HopScaling) -> R) -> R {
        critical_section::with(|cs| {
            let mut live = LIVE.borrow(cs).borrow_mut();
            let hs = live
                .hs
                .get_or_insert_with(|| HopScaling::new(state::random_u32() as u16));
            f(hs)
        })
    }

    /// Reads, under the lock, the live state (for `HOPSCALE`).
    pub fn inspect<R>(f: impl FnOnce(&HopScaling) -> R) -> R {
        with(|hs| f(hs))
    }

    /// A packet heard over LoRa, not via MQTT (C++ `NodeDB::updateFrom`).
    pub fn sample(from: u32, hops: u8) {
        with(|hs| hs.sample(from, hops));
    }

    /// C++ `runOnce`: 30 s after boot, then every 5 minutes. A roll marks
    /// the state for the daily save.
    pub fn tick(now_ms: u32) {
        let due = critical_section::with(|cs| {
            let mut live = LIVE.borrow(cs).borrow_mut();
            let next = *live
                .next_run_ms
                .get_or_insert(now_ms.wrapping_add(INITIAL_DELAY_MS));
            if (now_ms.wrapping_sub(next) as i32) < 0 {
                return false;
            }
            live.next_run_ms = Some(now_ms.wrapping_add(RUN_INTERVAL_MS));
            true
        });
        if !due {
            return;
        }
        let utilization = crate::airtime::smoothed_channel_utilization_percent();
        let role = crate::routing::role();
        let rolled = with(|hs| hs.run_once(utilization, role));
        let save = critical_section::with(|cs| {
            let mut live = LIVE.borrow(cs).borrow_mut();
            live.dirty |= rolled;
            let last = *live.last_save_ms.get_or_insert(now_ms);
            let due = live.dirty && now_ms.wrapping_sub(last) >= SAVE_INTERVAL_MS;
            if due {
                live.dirty = false;
                live.last_save_ms = Some(now_ms);
            }
            due
        });
        if save {
            state::request_save(state::SaveRequest::HopScaling);
        }
        with(|hs| {
            state::log(format_args!(
                "hopscale: hop={} util={}% nodes={} samp=1/{} filt=1/{}",
                hs.last_required_hop(),
                (hs.utilization_avg() + 0.5) as u32,
                hs.entry_count(),
                hs.sampling_denominator(),
                hs.filtering_denominator()
            ))
        });
    }

    /// C++ Router: our own POSITION, TELEMETRY, NODEINFO and NEIGHBORINFO
    /// broadcasts go no further than the hops the mesh needs.
    pub fn cap(port: PortNum, hop_limit: u8) -> u8 {
        if !matches!(
            port,
            PortNum::PositionApp
                | PortNum::TelemetryApp
                | PortNum::NodeinfoApp
                | PortNum::NeighborinfoApp
        ) {
            return hop_limit;
        }
        hop_limit.min(with(|hs| hs.last_required_hop()))
    }

    /// Boot: restore `/prefs/hopScalingState.bin` (C++ `loadFromDisk`).
    pub fn load(files: &mut dyn Files) {
        let mut bytes = [0u8; STATE_BYTES];
        let Some(len) = files.read(STATE_FILE, &mut bytes) else {
            return;
        };
        match HopScaling::from_bytes(&bytes[..len]) {
            Some(hs) => {
                state::log(format_args!(
                    "hopscale: restored {} entries",
                    hs.entry_count()
                ));
                critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().hs.set(hs));
            }
            None => state::log(format_args!(
                "hopscale: {STATE_FILE} invalid, starting fresh"
            )),
        }
    }

    /// Writes the state file (C++ `saveToDisk`, end of each hourly roll).
    pub fn save(files: &mut dyn Files) -> bool {
        let bytes = with(|hs| hs.to_bytes());
        files.write(STATE_FILE, &bytes)
    }
}

pub use live::{cap, flush_if_dirty, inspect, load, sample, save, tick};

#[cfg(test)]
mod tests {
    use super::*;

    const BUSY: f32 = 45.0;

    // Test shim helpers (C++ `HopScalingTestShim`).
    impl HopScaling {
        fn set_sampling_denominator(&mut self, d: u8) {
            self.sampling_denominator = d.clamp(DENOM_MIN, DENOM_MAX);
            self.filtering_denominator = self.sampling_denominator;
            self.hold_rolls_remaining = 0;
        }

        fn force_filter_denom_state(&mut self, sampling: u8, filtering: u8, hold: u8) {
            self.sampling_denominator = sampling;
            self.filtering_denominator = filtering;
            self.hold_rolls_remaining = hold;
        }

        fn force_congestion(&mut self, value: bool) {
            self.congested = value;
            self.congestion_confirm_runs = 0;
            self.utilization_avg = if value {
                f32::from(CONGESTION_ENGAGE_PCT)
            } else {
                0.0
            };
        }

        fn force_insert_entry(&mut self, hash: u16, hops: u8) {
            if usize::from(self.count) < CAPACITY {
                self.entries[usize::from(self.count)] = Record::new(hash, hops, 1);
                self.count += 1;
            }
        }

        fn pump(&mut self, util: f32, runs: usize) {
            for _ in 0..runs {
                self.run_once(util, Role::Client);
            }
        }
    }

    fn distributed_id(base: u32, ordinal: u32, salt: u32) -> u32 {
        base + salt + ordinal * 33
    }

    /// C++ `injectSampleTraffic`: engage the gate at a busy reading and feed
    /// `rolls` hours of the same distribution.
    fn inject(hs: &mut HopScaling, base: u32, dist: &[u16; 8], rolls: u8) {
        hs.set_sampling_denominator(DENOM_MIN);
        hs.force_congestion(true);
        for _ in 0..rolls {
            let mut ordinal = 0;
            for (hop, &n) in dist.iter().enumerate() {
                for _ in 0..n {
                    hs.sample(distributed_id(base, ordinal, 0), hop as u8);
                    ordinal += 1;
                }
            }
            hs.roll_hour();
        }
    }

    fn assert_active(hs: &HopScaling) {
        assert!(hs.entry_count() > 0);
    }

    const DIST_DENSE: [u16; 8] = [25, 30, 15, 5, 10, 15, 10, 0];
    const DIST_ROUTER: [u16; 8] = [3, 5, 45, 8, 3, 2, 2, 3];
    const DIST_CHAIN: [u16; 8] = [2, 3, 3, 4, 3, 2, 2, 3];

    fn engaged(base: u32, dist: &[u16; 8]) -> HopScaling {
        let mut hs = HopScaling::new(0);
        inject(&mut hs, base, dist, 16);
        hs
    }

    #[test]
    fn dense_local_telemetry() {
        let mut hs = engaged(0x9100_0000, &DIST_DENSE);
        hs.run_once(BUSY, Role::Client);
        assert!((1..=3).contains(&hs.last_required_hop()));
        assert_active(&hs);
    }

    #[test]
    fn spread_sparse_position() {
        let mut hs = engaged(0x9200_0000, &[5, 8, 12, 15, 10, 6, 10, 10]);
        hs.run_once(BUSY, Role::Client);
        assert!((3..=5).contains(&hs.last_required_hop()));
        assert_active(&hs);
    }

    #[test]
    fn deep_chain_position() {
        let mut hs = engaged(0x9300_0000, &DIST_CHAIN);
        hs.run_once(BUSY, Role::Client);
        assert_eq!(hs.last_required_hop(), HOP_MAX);
        assert_active(&hs);
    }

    #[test]
    fn router_cluster_telemetry() {
        let mut hs = engaged(0x9400_0000, &DIST_ROUTER);
        hs.run_once(BUSY, Role::Client);
        assert!((2..=4).contains(&hs.last_required_hop()));
        assert_active(&hs);
    }

    #[test]
    fn megamesh_eviction_scaling() {
        let dist = [301, 402, 352, 301, 201, 151, 141, 151];
        let mut hs = engaged(0x9B00_0000, &dist);
        hs.run_once(BUSY, Role::Client);
        for hour in 0..3u32 {
            let mut ordinal = 0;
            for (hop, &n) in dist.iter().enumerate() {
                for _ in 0..n {
                    hs.sample(
                        distributed_id(0x9C00_0000, ordinal, hour * 0x10000),
                        hop as u8,
                    );
                    ordinal += 1;
                }
            }
            hs.pump(BUSY, 7);
        }
        assert!(hs.last_required_hop() <= 3);
        assert_active(&hs);
    }

    #[test]
    fn sparse_to_dense_transition() {
        let mut hs = engaged(0x9500_0000, &DIST_CHAIN);
        hs.run_once(BUSY, Role::Client);
        let sparse = hs.last_required_hop();
        assert_eq!(sparse, HOP_MAX);
        for i in 0..25 {
            hs.sample(distributed_id(0xA000, i, 0), 0);
        }
        for i in 0..25 {
            hs.sample(distributed_id(0xB000, i, 1 << 8), 1);
        }
        hs.pump(BUSY, usize::from(RUNS_PER_HOUR));
        let dense = hs.last_required_hop();
        assert!(dense < sparse);
        assert!(dense <= 3);
        assert_active(&hs);
    }

    #[test]
    fn state_persistence() {
        let mut hs = HopScaling::new(0);
        inject(&mut hs, 0x9D00_0000, &[5, 8, 12, 10, 5, 3, 2, 1], 2);
        assert!(hs.entry_count() > 0);
        let saved = hs.to_bytes();

        let mut restored = HopScaling::from_bytes(&saved).unwrap();
        restored.run_once(BUSY, Role::Client);
        assert!(restored.entry_count() > 0);
        assert_eq!(restored.entry_count(), hs.entry_count());
        assert_eq!(restored.to_bytes(), saved);
    }

    #[test]
    fn state_file_layout_matches_cpp() {
        let mut hs = HopScaling::new(0xBEEF);
        hs.force_filter_denom_state(2, 8, 5);
        hs.force_insert_entry(0x1234, 5);
        let bytes = hs.to_bytes();
        assert_eq!(bytes.len(), 522);
        assert_eq!(
            &bytes[..10],
            &[0x32, 0x54, 0x53, 0x48, 1, 2, 8, 5, 0xEF, 0xBE]
        );
        // hash 0x1234, hops 5 << 16, seen 1 << 19.
        assert_eq!(
            &bytes[10..14],
            &(0x1234 | (5 << 16) | (1 << 19) as u32).to_le_bytes()
        );
        assert!(bytes[14..].iter().all(|&b| b == 0));

        let back = HopScaling::from_bytes(&bytes).unwrap();
        assert_eq!(back.hash_seed(), 0xBEEF);
        assert_eq!(back.denominator_history, [8; SEEN_HOURS]);
        // Trailing bytes are ignored, like a C++ read of sizeof(state).
        let mut longer = std::vec::Vec::from(&bytes[..]);
        longer.push(0xAA);
        assert!(HopScaling::from_bytes(&longer).is_some());
    }

    #[test]
    fn state_file_validation() {
        let good = HopScaling::new(0).to_bytes();
        assert!(HopScaling::from_bytes(&good).is_some());
        assert!(HopScaling::from_bytes(&good[..STATE_BYTES - 1]).is_none());
        for (offset, value) in [(0, 0), (4, 2), (5, 0), (5, 3), (6, 0), (6, 3), (7, 14)] {
            let mut bad = good.clone();
            bad[offset] = value;
            assert!(
                HopScaling::from_bytes(&bad).is_none(),
                "byte {offset} = {value}"
            );
        }
        let mut bad = good.clone();
        bad[5] = 4; // sampling 4 > filtering 1
        assert!(HopScaling::from_bytes(&bad).is_none());
    }

    /// Pins a C++ quirk: compaction leaves evicted records in the tail,
    /// `saveToDisk` writes all slots and `loadFromDisk` restores every slot
    /// with seen bits, so a moved record comes back twice after a reboot.
    #[test]
    fn cpp_quirk_trimmed_tail_is_resurrected_on_load() {
        let mut hs = HopScaling::new(0);
        hs.entries[0] = Record::new(1, 0, 0); // stale
        hs.entries[1] = Record::new(2, 4, 1);
        hs.count = 2;
        hs.retain(Record::seen_in_last_13h);
        assert_eq!(hs.entry_count(), 1);
        let back = HopScaling::from_bytes(&hs.to_bytes()).unwrap();
        assert_eq!(back.entry_count(), 2);
        assert_eq!(back.active(), &[Record::new(2, 4, 1); 2]);
    }

    #[test]
    fn hourly_roll() {
        let mut hs = HopScaling::new(0);
        hs.set_sampling_denominator(DENOM_MIN);
        for i in 1..=30u32 {
            hs.sample(distributed_id(0x9700_0000, i, 0xAA), (i % 8) as u8);
        }
        hs.pump(BUSY, 13);
        assert_active(&hs);
    }

    #[test]
    fn intermediate_status() {
        let mut hs = engaged(0x9800_0000, &DIST_ROUTER);
        hs.run_once(BUSY, Role::Client);
        let initial = hs.last_required_hop();
        for _ in 0..3 {
            hs.run_once(BUSY, Role::Client);
            assert_eq!(hs.last_required_hop(), initial);
        }
    }

    #[test]
    fn startup_blank_state() {
        let mut hs = HopScaling::new(0);
        assert!(!hs.run_once(BUSY, Role::Client));
        assert!(hs.last_required_hop() <= HOP_MAX);
    }

    #[test]
    fn congestion_gate_idle_channel_does_not_scale() {
        let mut hs = engaged(0x9E00_0000, &DIST_DENSE);
        hs.run_once(BUSY, Role::Client);
        assert!(hs.is_congested());
        assert!(hs.last_required_hop() <= 3);
        hs.pump(10.0, usize::from(RUNS_PER_HOUR) * 8);
        assert!(!hs.is_congested());
        assert_eq!(hs.last_required_hop(), HOP_MAX);
        assert!(hs.last_suggested_hop() <= 3);
    }

    #[test]
    fn congestion_gate_scales_on_busy_channel() {
        let mut hs = engaged(0x9F00_0000, &DIST_DENSE);
        hs.force_congestion(false);
        assert!(!hs.is_congested());
        assert_eq!(hs.last_required_hop(), HOP_MAX);
        hs.pump(BUSY, usize::from(RUNS_PER_HOUR) * 2);
        assert!(hs.is_congested());
        assert!(hs.last_required_hop() <= 3);
    }

    #[test]
    fn congestion_gate_does_not_flap_at_threshold() {
        let straddle = 4.0;
        let engage = f32::from(CONGESTION_ENGAGE_PCT);
        let release = f32::from(CONGESTION_RELEASE_PCT);
        let mut hs = engaged(0xA000_0000, &DIST_DENSE);
        hs.force_congestion(false);
        for i in 0..60 {
            let util = if i % 2 == 1 {
                engage - straddle
            } else {
                engage + straddle
            };
            hs.run_once(util, Role::Client);
            assert!(!hs.is_congested());
        }
        hs.force_congestion(true);
        for i in 0..60 {
            let util = if i % 2 == 1 {
                release - straddle
            } else {
                release + straddle
            };
            hs.run_once(util, Role::Client);
            assert!(hs.is_congested());
        }
    }

    #[test]
    fn congestion_gate_thresholds_are_inclusive() {
        let confirm = usize::from(CONGESTION_CONFIRM_RUNS);
        let mut hs = engaged(0xA500_0000, &DIST_DENSE);
        hs.force_congestion(false);
        hs.pump(f32::from(CONGESTION_ENGAGE_PCT), confirm);
        assert!(hs.is_congested());
        hs.pump(f32::from(CONGESTION_RELEASE_PCT), confirm);
        assert!(!hs.is_congested());
        // nextafterf(12, 100): one ULP above the release threshold.
        hs.force_congestion(true);
        let just_above = f32::from_bits(f32::from(CONGESTION_RELEASE_PCT).to_bits() + 1);
        hs.pump(just_above, confirm);
        assert!(!hs.is_congested());
    }

    #[test]
    fn congestion_release_ramps_one_hop_per_roll() {
        let mut hs = engaged(0xA100_0000, &DIST_DENSE);
        hs.run_once(BUSY, Role::Client);
        let mut previous = hs.last_required_hop();
        assert!(previous < HOP_MAX);
        hs.force_congestion(false);
        for _ in 0..3 {
            hs.pump(0.0, usize::from(RUNS_PER_HOUR));
            assert_eq!(hs.last_required_hop(), previous + 1);
            previous = hs.last_required_hop();
        }
    }

    #[test]
    fn infrastructure_role_floor_applies_when_congested() {
        let dist = [200, 60, 20, 5, 3, 2, 2, 1];
        let mut client = engaged(0xA200_0000, &dist);
        client.run_once(BUSY, Role::Client);
        assert!(client.last_required_hop() < INFRASTRUCTURE_HOP_FLOOR);

        for (i, role) in [Role::Router, Role::RouterLate, Role::ClientBase]
            .into_iter()
            .enumerate()
        {
            let mut hs = engaged(0xA300_0000 + ((i as u32) << 20), &dist);
            hs.run_once(BUSY, role);
            assert_eq!(hs.last_required_hop(), INFRASTRUCTURE_HOP_FLOOR);
        }
    }

    #[test]
    fn politeness_tracks_channel_utilization() {
        let engage = f32::from(CONGESTION_ENGAGE_PCT);
        let strict = f32::from(CONGESTION_STRICT_PCT);
        let bands = [
            (0.0, POLITENESS_GENEROUS),
            (engage - 1.0, POLITENESS_GENEROUS),
            (engage, POLITENESS_DEFAULT),
            (strict - 1.0, POLITENESS_DEFAULT),
            (strict, POLITENESS_STRICT),
            (100.0, POLITENESS_STRICT),
        ];
        let mut hs = engaged(0xA400_0000, &DIST_DENSE);
        for (util, numer) in bands {
            hs.utilization_avg = util;
            hs.roll_hour();
            assert_eq!(
                hs.politeness(),
                f32::from(numer) / f32::from(POLITENESS_DENOM)
            );
        }
    }

    #[test]
    fn denominator_rises_on_overflow() {
        let mut hs = HopScaling::new(0);
        // 103/128 = 80.4% fill.
        for hash in 1..=103 {
            hs.force_insert_entry(hash, 2);
        }
        assert_eq!(hs.sampling_denominator(), DENOM_MIN);
        assert_eq!(hs.filtering_denominator(), DENOM_MIN);
        assert_eq!(hs.hold_rolls_remaining, 0);
        assert_eq!(hs.entry_count(), 103);

        hs.sample(0xB000_0000, 1);
        assert_eq!(hs.sampling_denominator(), 2);
        assert_eq!(hs.filtering_denominator(), 2);
        assert_eq!(hs.hold_rolls_remaining, FILTER_DENOM_HOLD_ROLLS);
        assert!(hs.entry_count() < 103);
    }

    #[test]
    fn filtering_denom_hold_counts_down() {
        let mut hs = HopScaling::new(0);
        hs.force_filter_denom_state(DENOM_MIN, 4, 3);
        hs.roll_hour();
        assert_eq!(
            (hs.filtering_denominator(), hs.hold_rolls_remaining),
            (4, 2)
        );
        hs.roll_hour();
        assert_eq!(
            (hs.filtering_denominator(), hs.hold_rolls_remaining),
            (4, 1)
        );
        hs.roll_hour();
        assert_eq!(
            (hs.filtering_denominator(), hs.hold_rolls_remaining),
            (2, 0)
        );
    }

    #[test]
    fn filtering_denom_steps_down_gradually() {
        let mut hs = HopScaling::new(0);
        hs.force_filter_denom_state(DENOM_MIN, 8, 1);
        for expected in [4, 2, 1, 1] {
            hs.roll_hour();
            assert_eq!(hs.filtering_denominator(), expected);
        }
        assert_eq!(hs.sampling_denominator(), DENOM_MIN);
    }

    #[test]
    fn full_at_denom_max_drops_entry() {
        let mut hs = HopScaling::new(0);
        hs.force_filter_denom_state(DENOM_MAX, DENOM_MAX, 0);
        for i in 0..CAPACITY as u16 {
            hs.force_insert_entry(2 * i + 1, 1);
        }
        assert_eq!(usize::from(hs.entry_count()), CAPACITY);
        let admissible = (1..0x10000u32)
            .find(|&id| hs.hash_node_id(id) & u16::from(DENOM_MAX - 1) == 0)
            .unwrap();
        hs.sample(admissible, 3);
        assert_eq!(usize::from(hs.entry_count()), CAPACITY);
    }

    #[test]
    fn record_layout() {
        let r = Record::new(0xFFFF, 7, SEEN_MASK);
        assert_eq!(r.0, u32::MAX);
        let r = Record::new(0xABCD, 3, 0b101);
        assert_eq!((r.hash(), r.hops(), r.seen()), (0xABCD, 3, 0b101));
        assert_eq!(STATE_BYTES, 522);
    }

    /// Seeded 64-bit LCG from C++ `test/support/DeterministicRng.h`.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 32) as u32
        }

        fn range(&mut self, n: u32) -> u32 {
            if n == 0 {
                0
            } else {
                self.next() % n
            }
        }
    }

    #[test]
    fn fuzz_nodenum_blitz() {
        const LOCAL_NODE: u32 = 0x1111_1111;
        let mut rng = Rng(0x00_F0B5_CA1E);
        let mut hs = HopScaling::new(0);
        hs.set_sampling_denominator(DENOM_MIN);
        for _ in 0..40_000 {
            let id = match rng.range(4) {
                0 => [0, 1, u32::MAX, LOCAL_NODE][rng.range(4) as usize],
                1 => rng.next() & 0xFF,
                _ => {
                    let high = rng.next() << 1;
                    high ^ rng.next()
                }
            };
            let hop = rng.range(u32::from(MAX_HOP) + 1) as u8;
            hs.sample(id, hop);
            if rng.range(256) == 0 {
                hs.set_sampling_denominator(1 << rng.range(8));
            }
            if rng.range(512) == 0 {
                hs.roll_hour();
            }
            assert!(usize::from(hs.entry_count()) <= CAPACITY);
            assert!(hs.fill_percentage() <= 100);
            assert!(hs.last_required_hop() <= HOP_MAX);
        }
    }
}
