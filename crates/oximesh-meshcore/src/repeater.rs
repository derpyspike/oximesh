// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The JenCore relay (C++ `JenCoreRepeater`): sniffs MeshCore frames,
//! relays floods and the direct frames whose next hop is us, answers
//! neighbour discovery and sends our own frames (ADVERTs, discovery replies).
//!
//! Floods are relayed without decryption, deduplicated on their payload and
//! held back by an adaptive delay that grows with the contention seen on the
//! air. The delay is ZephCore's (`ContentionTracker`, `Mesh.cpp`): the dupes
//! of each relay are counted for 10 s from queuing, also after our copy went
//! out, and fold into the estimate. The relay keeps its own queue; the radio
//! asks it for a due frame when the channel is free.
//!
//! Time comes in as `now` (ms) and randomness through [`Rng`], so every
//! decision is reproducible in tests.

use ed25519_dalek::{Signature, SigningKey, Verifier, VerifyingKey};
use heapless::String;
use sha2::{Digest, Sha256};

use crate::policy::{Policy, FEATURE_BLOCK_DISC};
use crate::{FrameInfo, PayloadType, RouteType, MAX_PATH_BYTES};

/// JenCore MAX_TRANS_UNIT.
pub const MAX_FRAME_LEN: usize = 255;
/// Frames the relay holds at once.
pub const QUEUE_SIZE: usize = 8;
/// Neighbours remembered from a discovery.
pub const MAX_NEIGHBORS: usize = 8;
/// Region slots.
pub const MAX_REGIONS: usize = 4;
/// Region name length, without the `#`.
pub const REGION_NAME_LEN: usize = 23;
/// ADVERT node type: a companion people can message.
pub const ADV_TYPE_CHAT: u8 = 0x01;
/// ADVERT node type: infrastructure.
pub const ADV_TYPE_REPEATER: u8 = 0x02;
/// ADVERT type: room server.
pub const ADV_TYPE_ROOM: u8 = 0x03;
/// ADVERT type: sensor.
pub const ADV_TYPE_SENSOR: u8 = 0x04;

const PUB_KEY_SIZE: usize = 32;
const SIGNATURE_SIZE: usize = 64;
const MAX_ADVERT_DATA_SIZE: usize = 32;
const ADV_NAME_MASK: u8 = 0x80;
const ADV_LATLON_MASK: u8 = 0x10;
/// Upstream `ADV_FEAT2_MASK`: a u16 after the position (and FEAT1).
const ADV_FEAT2_MASK: u8 = 0x40;

/// The firmware tag our ADVERTs carry in FEAT2, laid out as ZephCore's
/// (1.19.1, marker 'Z'): low byte 'O' for OxiCore, high byte
/// `(minor << 3) | min(patch, 7)` of version `minor.patch`.
pub const fn firmware_tag(minor: u8, patch: u8) -> u16 {
    let patch = if patch > 7 { 7 } else { patch };
    u16::from_le_bytes([b'O', (minor << 3) | patch])
}

/// One decimal part of the crate version.
const fn version_part(text: &str) -> u8 {
    let bytes = text.as_bytes();
    let mut value = 0u8;
    let mut at = 0;
    while at < bytes.len() {
        value = value * 10 + (bytes[at] - b'0');
        at += 1;
    }
    value
}

/// This build's [`firmware_tag`].
pub const OWN_FIRMWARE_TAG: u16 = firmware_tag(
    version_part(env!("CARGO_PKG_VERSION_MINOR")),
    version_part(env!("CARGO_PKG_VERSION_PATCH")),
);
const CTL_DISCOVER_REQ: u8 = 0x80;
const CTL_DISCOVER_RESP: u8 = 0x90;
const PATH_COUNT_MASK: u8 = 0x3F;
const LORA_HEADER_LEN: usize = 16;

const DEDUP_ENTRIES: usize = 160;
const TRACKED_RELAYS: usize = 24;
const DIRECT_FACTOR_MILLI: (u32, u32) = (250, 400);
const DELAY_FLOOR_MS: u32 = 20;
const JITTER_AIRTIME_MULT: f32 = 5.0;
const JITTER_AIRTIME_CAP: f32 = 6.0;
const JITTER_CAP_MS: u32 = 2000;
const DUPE_WINDOW_MS: u32 = 10_000;
const EMA_SHIFT: u32 = 3;
const WARMUP_SAMPLES: u16 = 4;
const MIN_FLOOD_FACTOR: f32 = 0.40;
const MAX_FLOOD_FACTOR: f32 = 1.00;
const FLOOD_EST_HALFPOINT: f32 = 4.0;
const STALE_MS: u32 = 300_000;
const DECAY_PERIOD_MS: u32 = 5000;
const MAX_DECAY_CATCHUP: u32 = 8;
const PRIORITY_DIRECT: u8 = 0;
const PRIORITY_OWN: u8 = 1;
const PRIORITY_FLOOD_BASE: u8 = 2;
const MIN_SLOT_MS: u32 = 20;
const BUSY_BACKOFF_MAX_EXP: u8 = 4;
const HOLDOFF_MAX_SLOTS: u32 = 3;
const DISCOVER_MAX_REPLIES: u8 = 4;
const DISCOVER_WINDOW_MS: u32 = 120_000;
const DISCOVERY_MS: u32 = 60_000;

/// Arduino `random(lo, hi)`: a value in `lo..hi` (`lo` when empty).
pub trait Rng {
    /// A value in `lo..hi`.
    fn random(&mut self, lo: u32, hi: u32) -> u32;
}

/// C++ `Throttle::deadlinePassedAt`.
const fn deadline_passed(now: u32, deadline: u32) -> bool {
    now.wrapping_sub(deadline) < 0x8000_0000
}

/// C++ `Throttle::isWithinTimespanMs`.
const fn within(now: u32, last: u32, span: u32) -> bool {
    now.wrapping_sub(last) < span
}

/// Settings the vault holds (C++ `jen_config`, `jen_flood`, advert minutes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// The persona's master switch.
    pub enabled: bool,
    /// Relay floods and routed traffic.
    pub relay: bool,
    /// Path-hash width (1..=3) of frames we originate.
    pub path_hash_size: u8,
    /// MeshCore `flood_max`.
    pub flood_max: u8,
    /// MeshCore `flood_max_unscoped`.
    pub flood_max_unscoped: u8,
    /// MeshCore `flood_max_advert`.
    pub flood_max_advert: u8,
    /// Automatic zero-hop ADVERT interval, minutes (0 = off).
    pub advert_local_min: u16,
    /// Automatic flood ADVERT interval, minutes (0 = off).
    pub advert_flood_min: u16,
    /// `JC ADVTYPE`: the type our ADVERTs carry whatever the Meshtastic
    /// role, `ADV_TYPE_CHAT` or `ADV_TYPE_REPEATER`; 0 = by the role.
    pub advert_type: u8,
    /// `JC ADVTAG`: our ADVERTs carry the firmware tag.
    pub advert_tag: bool,
    /// `JC BRIDGE`: MeshCore texts, DMs and nodes become Meshtastic
    /// packets for the phone, and the phone's `JC:` texts leave as
    /// MeshCore. Off by default (Jenny, 2026-12-20): the MeshCore app and
    /// JRAW carry OxiCore to the phone instead.
    pub bridge: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            relay: true,
            path_hash_size: 3,
            flood_max: 64,
            flood_max_unscoped: 64,
            flood_max_advert: 8,
            advert_local_min: 0,
            advert_flood_min: 0,
            advert_type: 0,
            advert_tag: true,
            bridge: false,
        }
    }
}

impl Config {
    /// C++ `setPathHashSize`.
    pub fn set_path_hash_size(&mut self, size: u8) {
        self.path_hash_size = size.clamp(1, 3);
    }

    /// C++ `setFloodLimits`: each at least 1.
    pub fn set_flood_limits(&mut self, max: u8, unscoped: u8, advert: u8) {
        self.flood_max = max.max(1);
        self.flood_max_unscoped = unscoped.max(1);
        self.flood_max_advert = advert.max(1);
    }

    /// C++ `setAdvertIntervals`: capped at 7 days.
    pub fn set_advert_intervals(&mut self, local: u16, flood: u16) {
        self.advert_local_min = local.min(10_080);
        self.advert_flood_min = flood.min(10_080);
    }

    /// The FEAT2 value for our ADVERTs: this build's tag unless
    /// `JC ADVTAG OFF`.
    pub const fn firmware_tag(&self) -> Option<u16> {
        if self.advert_tag {
            Some(OWN_FIRMWARE_TAG)
        } else {
            None
        }
    }

    /// `JC ADVTYPE`: chat or repeater; anything else is by the role (0).
    pub fn set_advert_type(&mut self, kind: u8) {
        self.advert_type = match kind {
            ADV_TYPE_CHAT | ADV_TYPE_REPEATER => kind,
            _ => 0,
        };
    }

    /// The type our ADVERTs carry with Meshtastic role `role`: the forced
    /// one, else [`node_type_for_role`].
    pub const fn advert_type_for_role(&self, role: u32) -> u8 {
        match self.advert_type {
            0 => node_type_for_role(role),
            forced => forced,
        }
    }

    /// C++ `ownPathLenByte`: no hops yet, our path-hash width.
    pub const fn own_path_len_byte(&self) -> u8 {
        (self.path_hash_size - 1) << 6
    }
}

/// MeshCore region scoping: transport codes keyed by `#name`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Regions {
    names: heapless::Vec<String<REGION_NAME_LEN>, MAX_REGIONS>,
    home: u8,
    /// Accept floods without a region code.
    pub allow_unscoped: bool,
}

fn normalize_region(input: &str) -> Option<String<REGION_NAME_LEN>> {
    let input = input.trim_start_matches([' ', '#']);
    let name = input.split(' ').next().unwrap_or("");
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    {
        return None;
    }
    String::try_from(name).ok()
}

fn region_key(name: &str) -> [u8; 16] {
    let mut sha = Sha256::new();
    sha.update(b"#");
    sha.update(name.as_bytes());
    let digest = sha.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    key
}

fn hmac_sha256(key: &[u8; 16], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; 64];
    block[..16].copy_from_slice(key);
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// C++ `transportCode`: HMAC-SHA256(type | payload), 0 and 0xFFFF reserved.
fn transport_code(key: &[u8; 16], payload_type: u8, payload: &[u8]) -> u16 {
    let mac = hmac_sha256(key, &[&[payload_type], payload]);
    match u16::from_le_bytes([mac[0], mac[1]]) {
        0 => 1,
        0xFFFF => 0xFFFE,
        code => code,
    }
}

impl Regions {
    /// Empty, unscoped floods allowed (C++ defaults).
    pub fn new() -> Self {
        Self {
            names: heapless::Vec::new(),
            home: 0,
            allow_unscoped: true,
        }
    }

    /// Region names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }

    /// Configured regions.
    pub fn count(&self) -> u8 {
        self.names.len() as u8
    }

    /// Index of the home region (0 when none).
    pub fn home(&self) -> u8 {
        if self.names.is_empty() {
            0
        } else {
            self.home
        }
    }

    /// The transport key of region `name` (`#` optional), as upstream
    /// MeshCore derives a hashtag region's; `None` for an invalid name.
    pub fn key_for(name: &str) -> Option<[u8; 16]> {
        normalize_region(name).map(|name| region_key(&name))
    }

    /// True when `name` (`#` optional) is one of the regions.
    pub fn contains(&self, name: &str) -> bool {
        normalize_region(name).is_some_and(|name| self.names.contains(&name))
    }

    /// The scope our own floods carry: the home region's name (no `#`) and
    /// its transport key, `sha256("#name")[..16]` as upstream MeshCore's
    /// flood scopes. `None` without regions (floods go out unscoped).
    pub fn home_scope(&self) -> Option<(&str, [u8; 16])> {
        let name = self.names.get(usize::from(self.home()))?;
        Some((name.as_str(), region_key(name)))
    }

    /// C++ `addRegion`: true when added or already there.
    pub fn add(&mut self, name: &str) -> bool {
        let Some(name) = normalize_region(name) else {
            return false;
        };
        if self.names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            return true;
        }
        self.names.push(name).is_ok()
    }

    /// C++ `removeRegion`.
    pub fn remove(&mut self, name: &str) -> bool {
        let Some(name) = normalize_region(name) else {
            return false;
        };
        let Some(i) = self
            .names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(&name))
        else {
            return false;
        };
        self.names.remove(i);
        let i = i as u8;
        if self.names.is_empty() || self.home == i {
            self.home = 0;
        } else if self.home > i {
            self.home -= 1;
        }
        true
    }

    /// C++ `setHomeRegion`.
    pub fn set_home(&mut self, name: &str) -> bool {
        let Some(name) = normalize_region(name) else {
            return false;
        };
        match self
            .names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(&name))
        {
            Some(i) => {
                self.home = i as u8;
                true
            }
            None => false,
        }
    }

    /// C++ `clearRegions`.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    fn code_at(frame: &[u8]) -> u16 {
        u16::from_le_bytes([frame[1], frame[2]])
    }

    /// C++ `isRegionAllowed`: only floods are scoped.
    pub fn allows(&self, frame: &[u8], info: &FrameInfo) -> bool {
        // Upstream `findMatch`: a region code must belong to a configured
        // region; with none configured, only unscoped floods pass.
        match info.route_type {
            RouteType::TransportFlood => {
                if frame.len() < 5 {
                    return false;
                }
                let code = Self::code_at(frame);
                (code == 0 && self.allow_unscoped)
                    || (code != 0 && self.matching(frame, info, code).is_some())
            }
            RouteType::Flood => self.allow_unscoped,
            _ => true,
        }
    }

    fn matching(&self, frame: &[u8], info: &FrameInfo, code: u16) -> Option<u8> {
        let payload = &frame[info.header_len..];
        let payload_type = (frame[0] >> 2) & 0x0F;
        self.names
            .iter()
            .position(|name| transport_code(&region_key(name), payload_type, payload) == code)
            .map(|i| i as u8)
    }

    /// C++ `resolveRegionIndex`: the region a transport flood is scoped to.
    pub fn resolve(&self, frame: &[u8], info: &FrameInfo) -> Option<u8> {
        if self.names.is_empty() || info.route_type != RouteType::TransportFlood || frame.len() < 5
        {
            return None;
        }
        match Self::code_at(frame) {
            0 => None,
            code => self.matching(frame, info, code),
        }
    }

    /// Upstream `chooseReplyScope`: the scope a flooded answer to `frame`
    /// gets: the request's region when it is one of ours, none for an
    /// unscoped flood, else the home region.
    pub fn reply_scope(&self, frame: &[u8], info: &FrameInfo) -> OwnScope {
        match info.route_type {
            RouteType::Flood => OwnScope::Unscoped,
            _ => match self.resolve(frame, info) {
                Some(index) => OwnScope::Key(region_key(&self.names[usize::from(index)])),
                None => OwnScope::Home,
            },
        }
    }

    /// C++ `scopeOwnFrame`: a flood of ours becomes a transport flood with
    /// the home region's code (or the key `scope` names). `None` when it
    /// does not fit.
    fn scope<'a>(
        &self,
        frame: &'a [u8],
        scope: OwnScope,
        out: &'a mut [u8; MAX_FRAME_LEN + 4],
    ) -> Option<&'a [u8]> {
        let key = match scope {
            OwnScope::Home if !self.names.is_empty() => {
                region_key(&self.names[usize::from(self.home)])
            }
            OwnScope::Key(key) => key,
            OwnScope::Home | OwnScope::Unscoped => return Some(frame),
        };
        let Some(info) = FrameInfo::parse(frame).filter(|info| info.route_type == RouteType::Flood)
        else {
            return Some(frame);
        };
        let len = frame.len();
        let payload_type = (frame[0] >> 2) & 0x0F;
        let code = transport_code(&key, payload_type, &frame[info.header_len..]);
        out[0] = frame[0] & !0x03;
        out[1..3].copy_from_slice(&code.to_le_bytes());
        out[3] = 0;
        out[4] = 0;
        out[5..len + 4].copy_from_slice(&frame[1..]);
        Some(&out[..len + 4])
    }
}

/// The transport code one of our floods carries (upstream
/// `sendFloodScoped`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OwnScope {
    /// The home region's, when there are regions (OxiCore's own floods).
    #[default]
    Home,
    /// One for this transport key (the MeshCore app's `SET_FLOOD_SCOPE_KEY`).
    Key([u8; 16]),
    /// None (the app's unscoped mode).
    Unscoped,
}

/// A neighbour heard answering our discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Neighbor {
    /// Public key.
    pub public_key: [u8; 32],
    /// Node type.
    pub node_type: u8,
    /// SNR x4 it heard our request with.
    pub snr_q4: i8,
    /// When it answered.
    pub seen_ms: u32,
}

/// Counters behind `JC STATUS` / `STATS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Parsed frames.
    pub rx_seen: u32,
    /// Forwardable floods.
    pub rx_flood: u32,
    /// Duplicates.
    pub rx_dup: u32,
    /// Dropped on receive.
    pub rx_dropped: u32,
    /// Relays sent.
    pub tx_relayed: u32,
    /// Queued frames given up.
    pub tx_dropped: u32,
    /// Direct frames routed through us.
    pub rx_direct_for_us: u32,
    /// Discovery replies sent.
    pub discover_replies: u32,
    /// Sends deferred: radio busy.
    pub defer_radio: u32,
    /// Sends deferred: channel busy.
    pub defer_channel: u32,
    /// Airtime of the frames we sent.
    pub tx_airtime_ms: u32,
    /// Airtime of the frames we heard.
    pub rx_airtime_ms: u32,
    /// Flood frames heard (dupes included), as upstream `n_recv_flood`.
    pub rx_flood_all: u32,
    /// Direct frames heard, as upstream `n_recv_direct`.
    pub rx_direct_all: u32,
    /// Flood frames sent, ours and relays.
    pub tx_flood: u32,
    /// Direct frames sent, ours and relays.
    pub tx_direct: u32,
}

#[derive(Clone, Copy)]
struct Queued {
    data: [u8; MAX_FRAME_LEN],
    len: u8,
    own: bool,
    needs_verify: bool,
    priority: u8,
    /// See [`Repeater::relay_sfs`].
    tx_sfs: u8,
    hash: u32,
    first_seen_ms: u32,
    deadline_ms: u32,
    airtime_ms: u32,
}

const EMPTY: Queued = Queued {
    data: [0; MAX_FRAME_LEN],
    len: 0,
    own: false,
    needs_verify: false,
    priority: 0,
    tx_sfs: 0,
    hash: 0,
    first_seen_ms: 0,
    deadline_ms: 0,
    airtime_ms: 0,
};

/// C++ `JenCoreDedup`: the last 160 frame hashes, no expiry.
struct Dedup {
    entries: [u32; DEDUP_ENTRIES],
    next: usize,
}

impl Dedup {
    fn contains(&self, hash: u32) -> bool {
        self.entries.contains(&hash)
    }

    fn remember(&mut self, hash: u32) {
        self.entries[self.next] = hash;
        self.next = (self.next + 1) % DEDUP_ENTRIES;
    }

    fn forget(&mut self, hash: u32) {
        for entry in self.entries.iter_mut().filter(|entry| **entry == hash) {
            *entry = 0;
        }
    }
}

/// ZephCore's `now - first_seen > WINDOW_MS`: a tracked relay's dupe window
/// has ended.
const fn window_over(now: u32, first_seen: u32) -> bool {
    now.wrapping_sub(first_seen) > DUPE_WINDOW_MS
}

/// One relay whose dupes are being counted.
#[derive(Clone, Copy, Default)]
struct Tracked {
    hash: u32,
    first_seen_ms: u32,
    dupes: u8,
    active: bool,
}

/// ZephCore `ContentionTracker`: the dupes heard of our last relays, each
/// counted for [`DUPE_WINDOW_MS`] from queuing (also after our copy went
/// out), then folded into the contention estimate (an EMA, x256).
struct Contention {
    ring: [Tracked; TRACKED_RELAYS],
    next: usize,
    ema_x256: u32,
    finalized_samples: u16,
    last_relay_ms: u32,
    last_decay_ms: u32,
}

impl Contention {
    const fn new() -> Self {
        Self {
            ring: [Tracked {
                hash: 0,
                first_seen_ms: 0,
                dupes: 0,
                active: false,
            }; TRACKED_RELAYS],
            next: 0,
            ema_x256: 0,
            finalized_samples: 0,
            last_relay_ms: 0,
            last_decay_ms: 0,
        }
    }

    /// `finalizeEntry`: the entry's dupe count is one sample (alpha 1/8,
    /// faster while warming up).
    fn finalize(&mut self, index: usize) {
        if !self.ring[index].active {
            return;
        }
        self.ring[index].active = false;
        self.fold(self.ring[index].dupes);
    }

    fn fold(&mut self, dupes: u8) {
        let sample = u32::from(dupes) << 8;
        let diff = sample as i32 - self.ema_x256 as i32;
        self.ema_x256 = if self.finalized_samples == 0 {
            sample
        } else if self.finalized_samples < WARMUP_SAMPLES {
            (self.ema_x256 as i32 + (diff >> 1)) as u32
        } else {
            (self.ema_x256 as i32 + (diff >> EMA_SHIFT)) as u32
        };
        self.finalized_samples = self.finalized_samples.saturating_add(1);
    }

    /// `trackRetransmit`: a flood relay was queued; overwrites (and folds)
    /// the oldest entry when all are in use.
    fn track(&mut self, hash: u32, now: u32) {
        self.last_relay_ms = now;
        self.finalize(self.next);
        self.ring[self.next] = Tracked {
            hash,
            first_seen_ms: now,
            dupes: 0,
            active: true,
        };
        self.next = (self.next + 1) % TRACKED_RELAYS;
    }

    /// `recordDupeIfTracked`: true when the dupe belongs to a relay still in
    /// its window.
    fn record_dupe(&mut self, hash: u32, now: u32) -> bool {
        let Some(index) = self.ring.iter().position(|e| e.active && e.hash == hash) else {
            return false;
        };
        if window_over(now, self.ring[index].first_seen_ms) {
            self.finalize(index);
            return false;
        }
        let entry = &mut self.ring[index];
        entry.dupes = entry.dupes.saturating_add(1);
        true
    }

    /// `tick`: folds the entries whose window ended and decays the estimate
    /// once the mesh has been quiet for [`STALE_MS`] (one 1/8 step per
    /// [`DECAY_PERIOD_MS`]), computed lazily from the timestamps.
    fn tick(&mut self, now: u32) {
        for index in 0..TRACKED_RELAYS {
            let entry = self.ring[index];
            if entry.active && window_over(now, entry.first_seen_ms) {
                self.finalize(index);
            }
        }
        if self.last_relay_ms == 0 || self.ema_x256 == 0 {
            return;
        }
        if within(now, self.last_relay_ms, STALE_MS) {
            self.last_decay_ms = 0;
            return;
        }
        if self.last_decay_ms == 0 {
            self.last_decay_ms = now.wrapping_sub(DECAY_PERIOD_MS);
        }
        for _ in 0..MAX_DECAY_CATCHUP {
            if self.ema_x256 == 0 || within(now, self.last_decay_ms, DECAY_PERIOD_MS) {
                break;
            }
            self.ema_x256 -= self.ema_x256 >> EMA_SHIFT;
            self.last_decay_ms = self.last_decay_ms.wrapping_add(DECAY_PERIOD_MS);
        }
    }

    /// `getFloodDelayFactor`: 0.40..1.00 from the estimate, 0.5 while
    /// warming up.
    fn flood_delay_factor(&self) -> f32 {
        if self.finalized_samples < WARMUP_SAMPLES {
            return 0.5;
        }
        let est = self.ema_x256 as f32 / 256.0;
        if est <= 0.0 {
            return MIN_FLOOD_FACTOR;
        }
        (MIN_FLOOD_FACTOR
            + (MAX_FLOOD_FACTOR - MIN_FLOOD_FACTOR) * (est / (est + FLOOD_EST_HALFPOINT)))
            .min(MAX_FLOOD_FACTOR)
    }
}

/// Our MeshCore key pair. The private key is kept in MeshCore's own
/// 64-byte form (orlp ed25519: the scalar, then the hash prefix), so a seed
/// and an imported key work the same.
#[derive(Clone)]
pub struct Identity {
    private: [u8; 64],
    /// Public key.
    pub public_key: [u8; 32],
}

/// The public key a MeshCore identity may not have: 0x00 or 0xFF first
/// (the reserved 1-byte path hashes).
fn reserved_public(public: &[u8; 32]) -> bool {
    public[0] == 0x00 || public[0] == 0xFF
}

impl Identity {
    /// C++ `setIdentitySeed`: `None` for a key JenCore rejects (public key
    /// starting 0x00 or 0xFF, the reserved 1-byte path hashes).
    pub fn from_seed(seed: &[u8; 32]) -> Option<Self> {
        use sha2::Sha512;
        let public_key = SigningKey::from_bytes(seed).verifying_key().to_bytes();
        if reserved_public(&public_key) {
            return None;
        }
        // SHA-512 of the seed, the scalar half clamped (orlp keypair).
        let mut private = [0u8; 64];
        private.copy_from_slice(&Sha512::digest(seed));
        private[0] &= 248;
        private[31] &= 63;
        private[31] |= 64;
        Some(Self {
            private,
            public_key,
        })
    }

    /// Upstream `LocalIdentity::readFrom` + `validatePrivateKey`: a 64-byte
    /// private key as the MeshCore app imports it. `None` when its public
    /// key is reserved, or a key exchange with upstream's test pair does
    /// not agree both ways or comes out all zero.
    pub fn from_private_key(private: &[u8; 64]) -> Option<Self> {
        let identity = Self {
            private: *private,
            public_key: derive_public(private),
        };
        if reserved_public(&identity.public_key) {
            return None;
        }
        let ours = crate::companion::shared_secret(private, &TEST_CLIENT_PUBLIC)?;
        let theirs = crate::companion::shared_secret(&TEST_CLIENT_PRIVATE, &identity.public_key)?;
        (ours == theirs).then_some(identity)
    }

    /// An Ed25519 signature of `data` with our key (orlp `ed25519_sign`:
    /// the scalar as stored, not clamped again).
    pub fn sign(&self, data: &[u8]) -> [u8; SIGNATURE_SIZE] {
        use ed25519_dalek::hazmat::{raw_sign, ExpandedSecretKey};
        let mut scalar = [0u8; 32];
        scalar.copy_from_slice(&self.private[..32]);
        let mut hash_prefix = [0u8; 32];
        hash_prefix.copy_from_slice(&self.private[32..]);
        let key = ExpandedSecretKey {
            scalar: curve25519_dalek::Scalar::from_bytes_mod_order(scalar),
            hash_prefix,
        };
        let Ok(verifying) = VerifyingKey::from_bytes(&self.public_key) else {
            return [0; SIGNATURE_SIZE];
        };
        raw_sign::<sha2::Sha512>(&key, data, &verifying).to_bytes()
    }

    /// The 64-byte private key as MeshCore (orlp ed25519) stores and
    /// exports it.
    pub fn private_key(&self) -> [u8; 64] {
        self.private
    }
}

/// orlp `ed25519_derive_pub`: the scalar times the base point.
fn derive_public(private: &[u8; 64]) -> [u8; 32] {
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&private[..32]);
    curve25519_dalek::EdwardsPoint::mul_base(&curve25519_dalek::Scalar::from_bytes_mod_order(
        scalar,
    ))
    .compress()
    .to_bytes()
}

/// Upstream `validatePrivateKey`'s known test client pair.
const TEST_CLIENT_PRIVATE: [u8; 64] = [
    0x70, 0x65, 0xe1, 0x8f, 0xd9, 0xfa, 0xbb, 0x70, 0xc1, 0xed, 0x90, 0xdc, 0xa1, 0x99, 0x07, 0xde,
    0x69, 0x8c, 0x88, 0xb7, 0x09, 0xea, 0x14, 0x6e, 0xaf, 0xd9, 0x3d, 0x9b, 0x83, 0x0c, 0x7b, 0x60,
    0xc4, 0x68, 0x11, 0x93, 0xc7, 0x9b, 0xbc, 0x39, 0x94, 0x5b, 0xa8, 0x06, 0x41, 0x04, 0xbb, 0x61,
    0x8f, 0x8f, 0xd7, 0xa8, 0x4a, 0x0a, 0xf6, 0xf5, 0x70, 0x33, 0xd6, 0xe8, 0xdd, 0xcd, 0x64, 0x71,
];
const TEST_CLIENT_PUBLIC: [u8; 32] = [
    0x1e, 0xc7, 0x71, 0x75, 0xb0, 0x91, 0x8e, 0xd2, 0x06, 0xf9, 0xae, 0x04, 0xec, 0x13, 0x6d, 0x6d,
    0x5d, 0x43, 0x15, 0xbb, 0x26, 0x30, 0x54, 0x27, 0xf6, 0x45, 0xb4, 0x92, 0xe9, 0x35, 0x0c, 0x10,
];

/// A signed ADVERT of `identity` as `node_type` (upstream
/// `AdvertDataBuilder`: latitude and longitude, then FEAT2 (`tag`), before
/// the name, which gets the rest of the 32 bytes): a flood with
/// `flood_path_len` as its path length byte, or zero-hop. Its length.
#[allow(clippy::too_many_arguments)] // the advert's fields, as upstream's builder
pub fn advert_frame(
    identity: &Identity,
    node_type: u8,
    position: Option<(i32, i32)>,
    tag: Option<u16>,
    name: &str,
    timestamp: u32,
    flood_path_len: Option<u8>,
    out: &mut [u8; MAX_FRAME_LEN],
) -> usize {
    let mut app = [0u8; MAX_ADVERT_DATA_SIZE];
    let mut app_len = 1;
    app[0] = node_type;
    if let Some((lat, lon)) = position {
        app[0] |= ADV_LATLON_MASK;
        app[1..5].copy_from_slice(&lat.to_le_bytes());
        app[5..9].copy_from_slice(&lon.to_le_bytes());
        app_len += 8;
    }
    if let Some(tag) = tag {
        app[0] |= ADV_FEAT2_MASK;
        app[app_len..app_len + 2].copy_from_slice(&tag.to_le_bytes());
        app_len += 2;
    }
    if !name.is_empty() {
        let mut len = name.len().min(MAX_ADVERT_DATA_SIZE - app_len);
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        app[0] |= ADV_NAME_MASK;
        app[app_len..app_len + len].copy_from_slice(&name.as_bytes()[..len]);
        app_len += len;
    }
    let total = 2 + PUB_KEY_SIZE + 4 + SIGNATURE_SIZE + app_len;
    out[0] = (0x04 << 2) | if flood_path_len.is_some() { 0x01 } else { 0x02 };
    out[1] = flood_path_len.unwrap_or(0);
    out[2..34].copy_from_slice(&identity.public_key);
    out[34..38].copy_from_slice(&timestamp.to_le_bytes());
    out[102..102 + app_len].copy_from_slice(&app[..app_len]);
    let mut message = [0u8; PUB_KEY_SIZE + 4 + MAX_ADVERT_DATA_SIZE];
    message[..36].copy_from_slice(&out[2..38]);
    message[36..36 + app_len].copy_from_slice(&app[..app_len]);
    let signature = identity.sign(&message[..36 + app_len]);
    out[38..102].copy_from_slice(&signature);
    total
}

/// [`Repeater::advertiser`]: signing takes tens of milliseconds.
pub struct Advertiser {
    identity: Identity,
    node_type: u8,
    position: Option<(i32, i32)>,
    tag: Option<u16>,
    path_len: Option<u8>,
}

impl Advertiser {
    /// The signed frame; its length.
    pub fn frame(&self, name: &str, timestamp: u32, out: &mut [u8; MAX_FRAME_LEN]) -> usize {
        advert_frame(
            &self.identity,
            self.node_type,
            self.position,
            self.tag,
            name,
            timestamp,
            self.path_len,
            out,
        )
    }
}

/// C++ `advertSignatureValid`: Ed25519 over pub | timestamp | app data.
pub fn verify_advert(payload: &[u8]) -> bool {
    const HEAD: usize = PUB_KEY_SIZE + 4;
    const APP_AT: usize = HEAD + SIGNATURE_SIZE;
    if payload.len() < APP_AT {
        return false;
    }
    let app_len = (payload.len() - APP_AT).min(MAX_ADVERT_DATA_SIZE);
    let mut message = [0u8; HEAD + MAX_ADVERT_DATA_SIZE];
    message[..HEAD].copy_from_slice(&payload[..HEAD]);
    message[HEAD..HEAD + app_len].copy_from_slice(&payload[APP_AT..APP_AT + app_len]);
    let Ok(key) = VerifyingKey::from_bytes(payload[..PUB_KEY_SIZE].try_into().unwrap_or(&[0; 32]))
    else {
        return false;
    };
    let Ok(signature) = Signature::from_slice(&payload[HEAD..APP_AT]) else {
        return false;
    };
    key.verify(&message[..HEAD + app_len], &signature).is_ok()
}

/// C++ `payloadShapeValid`: encrypted payloads are a MAC plus whole AES
/// blocks, which a Meshtastic frame misread as JenCore rarely is.
fn payload_shape_valid(payload_type: PayloadType, len: usize) -> bool {
    let fixed = match payload_type {
        PayloadType::Request
        | PayloadType::Response
        | PayloadType::TextMessage
        | PayloadType::Path => 4,
        PayloadType::AnonymousRequest => 1 + PUB_KEY_SIZE + 2,
        PayloadType::GroupText | PayloadType::GroupData => 3,
        _ => return true,
    };
    len > fixed && (len - fixed).is_multiple_of(16)
}

/// C++ `looksLikeJenCoreFrame`: parses, has JenCore's payload shape, and is
/// not a Meshtastic frame to or from us.
pub fn looks_like_jencore(frame: &[u8], our_num: u32) -> Option<FrameInfo> {
    if frame.len() < 2 || frame.len() > MAX_FRAME_LEN {
        return None;
    }
    let info = FrameInfo::parse(frame)?;
    if !payload_shape_valid(info.payload_type, info.payload_len) {
        return None;
    }
    if our_num != 0 && frame.len() >= LORA_HEADER_LEN {
        let to = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
        let from = u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
        if to == our_num || from == our_num {
            return None;
        }
    }
    Some(info)
}

fn payload_type_byte(frame: &[u8]) -> u8 {
    (frame[0] >> 2) & 0x0F
}

fn path_len_at(info: &FrameInfo) -> usize {
    info.header_len - usize::from(info.path_hash_count) * usize::from(info.path_hash_size) - 1
}

/// C++ `hashFrame`: FNV-1a over the payload type and payload (a TRACE adds
/// its path length). Never 0.
pub fn hash_frame(frame: &[u8], info: &FrameInfo) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    let mut feed = |byte: u8| hash = (hash ^ u32::from(byte)).wrapping_mul(16_777_619);
    feed(payload_type_byte(frame));
    if info.payload_type == PayloadType::Trace {
        feed(frame[path_len_at(info)]);
    }
    for &byte in &frame[info.header_len..] {
        feed(byte);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// C++ `isFloodForwardable`: the payload types JenCore floods, each with a
/// minimum length.
fn flood_forwardable(info: &FrameInfo) -> bool {
    let len = info.payload_len;
    match info.payload_type {
        PayloadType::Ack => len >= 4,
        PayloadType::Request
        | PayloadType::Response
        | PayloadType::TextMessage
        | PayloadType::Path => len > 4,
        PayloadType::AnonymousRequest => len > 1 + PUB_KEY_SIZE + 2,
        PayloadType::GroupText | PayloadType::GroupData => len > 3,
        PayloadType::Advert => len >= PUB_KEY_SIZE + 4 + SIGNATURE_SIZE,
        _ => false,
    }
}

const fn is_direct(info: &FrameInfo) -> bool {
    matches!(
        info.route_type,
        RouteType::Direct | RouteType::TransportDirect
    )
}

/// The relay.
pub struct Repeater {
    /// Vault settings.
    pub config: Config,
    /// Region scoping.
    pub regions: Regions,
    /// `/jencore.bin` policy.
    pub policy: Policy,
    /// Our identity, once loaded.
    pub identity: Option<Identity>,
    /// Node type our ADVERTs announce.
    pub node_type: u8,
    /// The position our ADVERTs carry (1e-6 degrees); `None`, as C++
    /// JenCore, unless the MeshCore app's advert location policy shares it.
    pub advert_position: Option<(i32, i32)>,
    /// The SFs a relay of the frame being handled goes out on (`TIER SPLIT`):
    /// the first in the low 4 bits, a second one in the high 4; 0 for the
    /// usual one.
    pub relay_sfs: u8,
    /// The SF our own frames queued now go out on: that of the request being
    /// answered, 0 for the usual one.
    pub reply_sf: u8,
    /// Counters.
    pub counters: Counters,
    dedup: Dedup,
    queue: [Queued; QUEUE_SIZE],
    selected: Option<usize>,
    selected_hash: u32,
    holdoff_until: Option<u32>,
    busy_attempts: u8,
    contention: Contention,
    discover_window_start: u32,
    discover_replies_in_window: u8,
    discovery_tag: u32,
    discovery_until: u32,
    neighbors: heapless::Vec<Neighbor, MAX_NEIGHBORS>,
}

impl Repeater {
    /// A relay with the C++ defaults: off, relay on, 3-byte paths.
    pub fn new() -> Self {
        Self {
            config: Config::default(),
            regions: Regions::new(),
            policy: Policy::default(),
            identity: None,
            node_type: ADV_TYPE_REPEATER,
            advert_position: None,
            relay_sfs: 0,
            reply_sf: 0,
            counters: Counters::default(),
            dedup: Dedup {
                entries: [0; DEDUP_ENTRIES],
                next: 0,
            },
            queue: [EMPTY; QUEUE_SIZE],
            selected: None,
            selected_hash: 0,
            holdoff_until: None,
            busy_attempts: 0,
            contention: Contention::new(),
            discover_window_start: 0,
            discover_replies_in_window: 0,
            discovery_tag: 0,
            discovery_until: 0,
            neighbors: heapless::Vec::new(),
        }
    }

    fn identity_pub(&self) -> Option<&[u8; 32]> {
        self.identity.as_ref().map(|identity| &identity.public_key)
    }

    /// One received frame (C++ `handleReceivedFrame`). `can_relay` is the
    /// Meshtastic rebroadcast policy (not CLIENT_MUTE, rebroadcast not NONE);
    /// `answer_discovery` is false for CLIENT_MUTE.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_received(
        &mut self,
        frame: &[u8],
        snr: f32,
        airtime_ms: u32,
        can_relay: bool,
        answer_discovery: bool,
        now: u32,
        rng: &mut dyn Rng,
    ) {
        let Some(info) = FrameInfo::parse(frame) else {
            self.counters.rx_dropped += 1;
            return;
        };
        self.counters.rx_seen += 1;
        if is_direct(&info) {
            self.counters.rx_direct_all += 1;
        } else {
            self.counters.rx_flood_all += 1;
        }
        if !self.regions.allows(frame, &info) {
            self.counters.rx_dropped += 1;
            return;
        }
        let direct = is_direct(&info);
        if direct && info.payload_type == PayloadType::Control && info.path_hash_count == 0 {
            let reply = self.config.relay && answer_discovery;
            self.handle_control(frame, &info, snr, airtime_ms, reply, now, rng);
        }
        if !self.config.relay {
            return;
        }
        if direct {
            if info.payload_type != PayloadType::Control {
                self.handle_direct(frame, &info, snr, airtime_ms, can_relay, now, rng);
            }
            return;
        }
        if !flood_forwardable(&info) {
            self.counters.rx_dropped += 1;
            return;
        }
        self.counters.rx_flood += 1;
        self.expire_stale(now);
        if info.payload_type == PayloadType::Advert
            && self
                .identity_pub()
                .is_some_and(|key| frame[info.header_len..].starts_with(key))
        {
            return;
        }
        // Upstream marks a frame seen before deciding whether to forward it,
        // so a copy heard later (by fewer hops) is a dupe, not a new frame.
        let hash = hash_frame(frame, &info);
        if self.dedup.contains(hash) {
            self.counters.rx_dup += 1;
            self.contention.record_dupe(hash, now);
            return;
        }
        if self.flood_hop_limit_exceeded(frame, &info) {
            self.dedup.remember(hash);
            self.counters.rx_dropped += 1;
            return;
        }
        // Not relayed (CLIENT_MUTE, or the frame was for us: upstream's
        // do-not-retransmit), but remembered.
        if !can_relay {
            self.dedup.remember(hash);
            return;
        }
        // Without an identity we have no path hash to add; a relay without it
        // would teach return paths that skip us.
        if self.identity.is_none() {
            return;
        }
        let mut forwarded = [0u8; MAX_FRAME_LEN];
        let Some(len) = self.rewrite_path(frame, &info, true, &mut forwarded, rng) else {
            self.counters.rx_dropped += 1;
            return;
        };
        let delay = self.adaptive_delay_ms(airtime_ms, now, rng);
        let priority = PRIORITY_FLOOD_BASE + info.path_hash_count.min(200);
        let advert = info.payload_type == PayloadType::Advert;
        if self.queue_relay(
            &forwarded[..len],
            hash,
            airtime_ms,
            delay,
            priority,
            advert,
            now,
        ) {
            self.dedup.remember(hash);
            self.contention.track(hash, now);
        }
    }

    /// Upstream `isFloodHopLimitExceeded`, plus room for our hash: the hop
    /// count is 6 bits (0-63) and the path at most [`MAX_PATH_BYTES`].
    fn flood_hop_limit_exceeded(&self, frame: &[u8], info: &FrameInfo) -> bool {
        let hops = info.path_hash_count;
        let unscoped = match info.route_type {
            RouteType::Flood => true,
            // A transport flood with code 0 is unscoped too.
            RouteType::TransportFlood => frame.len() >= 3 && frame[1] == 0 && frame[2] == 0,
            _ => false,
        };
        hops >= self.config.flood_max
            || (unscoped && hops >= self.config.flood_max_unscoped)
            || (info.payload_type == PayloadType::Advert && hops >= self.config.flood_max_advert)
            || hops >= PATH_COUNT_MASK
            || (usize::from(hops) + 1) * usize::from(info.path_hash_size) > MAX_PATH_BYTES
    }

    fn matches_our_relay_id(&self, entry: &[u8]) -> bool {
        self.identity_pub()
            .is_some_and(|key| self.policy.matches_next_hop(entry, key))
    }

    fn is_next_hop_for_us(&self, frame: &[u8], info: &FrameInfo) -> bool {
        if info.path_hash_count == 0 {
            return false;
        }
        let start = path_len_at(info) + 1;
        self.matches_our_relay_id(&frame[start..start + usize::from(info.path_hash_size)])
    }

    /// C++ `rewritePath`: append our hash (flood) or drop the first hop
    /// (direct). `None` when it does not fit.
    fn rewrite_path(
        &self,
        frame: &[u8],
        info: &FrameInfo,
        append_self: bool,
        out: &mut [u8; MAX_FRAME_LEN],
        rng: &mut dyn Rng,
    ) -> Option<usize> {
        let size = usize::from(info.path_hash_size);
        let path_bytes = usize::from(info.path_hash_count) * size;
        let at = path_len_at(info);
        let payload = &frame[info.header_len..];
        let (count, new_len) = if append_self {
            if info.path_hash_count >= PATH_COUNT_MASK {
                return None;
            }
            (info.path_hash_count + 1, frame.len() + size)
        } else {
            if info.path_hash_count == 0 {
                return None;
            }
            (info.path_hash_count - 1, frame.len() - size)
        };
        if new_len > MAX_FRAME_LEN {
            return None;
        }
        out[..at].copy_from_slice(&frame[..at]);
        out[at] = ((info.path_hash_size - 1) << 6) | count;
        let mut i = at + 1;
        if append_self {
            out[i..i + path_bytes].copy_from_slice(&frame[at + 1..at + 1 + path_bytes]);
            i += path_bytes;
            let burner = if self.policy.burner_count > 0 {
                rng.random(0, u32::from(self.policy.burner_count)) as u8
            } else {
                0
            };
            let key = self.identity_pub()?;
            self.policy.stamp_entry(key, burner, &mut out[i..i + size]);
            i += size;
        } else {
            out[i..i + path_bytes - size]
                .copy_from_slice(&frame[at + 1 + size..at + 1 + path_bytes]);
            i += path_bytes - size;
        }
        out[i..i + payload.len()].copy_from_slice(payload);
        Some(new_len)
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_direct(
        &mut self,
        frame: &[u8],
        info: &FrameInfo,
        snr: f32,
        airtime_ms: u32,
        can_relay: bool,
        now: u32,
        rng: &mut dyn Rng,
    ) {
        if info.payload_type == PayloadType::Trace {
            self.handle_trace(frame, info, snr, airtime_ms, can_relay, now, rng);
            return;
        }
        if !self.is_next_hop_for_us(frame, info) {
            return;
        }
        if info.payload_type == PayloadType::Multipart {
            self.handle_multipart_ack(frame, info, airtime_ms, can_relay, now, rng);
            return;
        }
        self.counters.rx_direct_for_us += 1;
        let hash = hash_frame(frame, info);
        if self.dedup.contains(hash) {
            self.counters.rx_dup += 1;
            return;
        }
        if !can_relay {
            return;
        }
        let mut forwarded = [0u8; MAX_FRAME_LEN];
        let Some(len) = self.rewrite_path(frame, info, false, &mut forwarded, rng) else {
            return;
        };
        let delay = direct_delay_ms(airtime_ms, rng);
        if self.queue_relay(
            &forwarded[..len],
            hash,
            airtime_ms,
            delay,
            PRIORITY_DIRECT,
            false,
            now,
        ) {
            self.dedup.remember(hash);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_trace(
        &mut self,
        frame: &[u8],
        info: &FrameInfo,
        snr: f32,
        airtime_ms: u32,
        can_relay: bool,
        now: u32,
        rng: &mut dyn Rng,
    ) {
        const HEAD: usize = 9;
        if self.identity.is_none()
            || info.path_hash_size != 1
            || info.path_hash_count >= PATH_COUNT_MASK
            || info.payload_len < HEAD
        {
            return;
        }
        let payload = &frame[info.header_len..];
        let hash_size = 1usize << (payload[8] & 0x03);
        let list_bytes = info.payload_len - HEAD;
        let entries = list_bytes / hash_size;
        if !list_bytes.is_multiple_of(hash_size) || self.policy.blocks_trace(entries.min(255) as u8)
        {
            return;
        }
        let offset = usize::from(info.path_hash_count) * hash_size;
        if HEAD + offset + hash_size > info.payload_len {
            return; // we are the endpoint; the trace observer reports it
        }
        if !self.matches_our_relay_id(&payload[HEAD + offset..HEAD + offset + hash_size])
            || frame.len() + 1 > MAX_FRAME_LEN
        {
            return;
        }
        let hash = hash_frame(frame, info);
        if self.dedup.contains(hash) {
            self.counters.rx_dup += 1;
            return;
        }
        if !can_relay {
            return;
        }
        self.counters.rx_direct_for_us += 1;
        let at = info.header_len - usize::from(info.path_hash_count) - 1;
        let snr_at = info.header_len;
        let mut forwarded = [0u8; MAX_FRAME_LEN];
        forwarded[..snr_at].copy_from_slice(&frame[..snr_at]);
        forwarded[at] =
            (frame[at] & !PATH_COUNT_MASK) | ((info.path_hash_count + 1) & PATH_COUNT_MASK);
        forwarded[snr_at] = (snr * 4.0).clamp(-128.0, 127.0) as i8 as u8;
        forwarded[snr_at + 1..frame.len() + 1].copy_from_slice(&frame[snr_at..]);
        let delay = direct_delay_ms(airtime_ms, rng);
        if self.queue_relay(
            &forwarded[..frame.len() + 1],
            hash,
            airtime_ms,
            delay,
            PRIORITY_DIRECT,
            false,
            now,
        ) {
            self.dedup.remember(hash);
        }
    }

    fn handle_multipart_ack(
        &mut self,
        frame: &[u8],
        info: &FrameInfo,
        airtime_ms: u32,
        can_relay: bool,
        now: u32,
        rng: &mut dyn Rng,
    ) {
        let payload = &frame[info.header_len..];
        if info.payload_len < 5 || payload[0] & 0x0F != 0x03 {
            return;
        }
        let remaining = u32::from(payload[0] >> 4);
        let mut ack_info = *info;
        ack_info.header_len += 1;
        let hash = hash_frame(frame, &ack_info);
        if self.dedup.contains(hash) {
            self.counters.rx_dup += 1;
            return;
        }
        if !can_relay {
            return;
        }
        self.counters.rx_direct_for_us += 1;
        let size = usize::from(info.path_hash_size);
        let path_bytes = usize::from(info.path_hash_count) * size;
        let body = &payload[1..];
        let mut forwarded = [0u8; MAX_FRAME_LEN];
        forwarded[0] = (0x03 << 2) | 0x02;
        forwarded[1] = ((info.path_hash_size - 1) << 6) | (info.path_hash_count - 1);
        let mut i = 2;
        let first = info.header_len - path_bytes + size;
        forwarded[i..i + path_bytes - size].copy_from_slice(&frame[first..info.header_len]);
        i += path_bytes - size;
        forwarded[i..i + body.len()].copy_from_slice(body);
        i += body.len();
        let delay = direct_delay_ms(airtime_ms, rng) + (remaining + 1) * 300;
        if self.queue_relay(
            &forwarded[..i],
            hash,
            airtime_ms,
            delay,
            PRIORITY_DIRECT,
            false,
            now,
        ) {
            self.dedup.remember(hash);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_control(
        &mut self,
        frame: &[u8],
        info: &FrameInfo,
        snr: f32,
        airtime_ms: u32,
        allow_reply: bool,
        now: u32,
        rng: &mut dyn Rng,
    ) {
        let Some(our_key) = self.identity_pub().copied() else {
            return;
        };
        let req = &frame[info.header_len..];
        if info.payload_len < 6 {
            return;
        }
        if req[0] & 0xF0 == CTL_DISCOVER_RESP {
            let tag = u32::from_le_bytes([req[2], req[3], req[4], req[5]]);
            if !self.discovery_active(now)
                || tag != self.discovery_tag
                || info.payload_len < 6 + PUB_KEY_SIZE
            {
                return;
            }
            let key: [u8; 32] = req[6..38].try_into().unwrap_or([0; 32]);
            if key == our_key {
                return;
            }
            let slot = match self.neighbors.iter().position(|n| n.public_key == key) {
                Some(slot) => slot,
                None if !self.neighbors.is_full() => {
                    let _ = self.neighbors.push(Neighbor {
                        public_key: key,
                        node_type: 0,
                        snr_q4: 0,
                        seen_ms: 0,
                    });
                    self.neighbors.len() - 1
                }
                None => {
                    // Full: the one heard longest ago gives way.
                    let oldest = self
                        .neighbors
                        .iter()
                        .enumerate()
                        .max_by_key(|(_, n)| now.wrapping_sub(n.seen_ms))
                        .map_or(0, |(i, _)| i);
                    self.neighbors[oldest].public_key = key;
                    oldest
                }
            };
            let neighbor = &mut self.neighbors[slot];
            neighbor.node_type = req[0] & 0x0F;
            neighbor.snr_q4 = req[1] as i8;
            neighbor.seen_ms = now;
            return;
        }
        if req[0] & 0xF0 != CTL_DISCOVER_REQ
            || !allow_reply
            || self.policy.has(FEATURE_BLOCK_DISC)
            // We answer as a repeater only (and only while relaying,
            // `allow_reply`), whatever our ADVERTs say (Jenny, 2026-12-14).
            || req[1] & (1 << ADV_TYPE_REPEATER) == 0
        {
            return;
        }
        if info.payload_len >= 10 && req[6..10] != [0; 4] {
            return; // a 'modified since' query: we keep no such timestamp
        }
        if !within(now, self.discover_window_start, DISCOVER_WINDOW_MS) {
            self.discover_window_start = now;
            self.discover_replies_in_window = 0;
        }
        if self.discover_replies_in_window >= DISCOVER_MAX_REPLIES {
            return;
        }
        let key_len = if req[0] & 0x01 != 0 { 8 } else { PUB_KEY_SIZE };
        let mut reply = [0u8; 8 + PUB_KEY_SIZE];
        reply[0] = (0x0B << 2) | 0x02;
        reply[1] = 0;
        reply[2] = CTL_DISCOVER_RESP | ADV_TYPE_REPEATER;
        reply[3] = (snr * 4.0) as i8 as u8;
        reply[4..8].copy_from_slice(&req[2..6]);
        reply[8..8 + key_len].copy_from_slice(&our_key[..key_len]);
        let spread =
            ((4.0 * (JITTER_AIRTIME_MULT * 0.5 * airtime_ms as f32)) as u32).min(4 * JITTER_CAP_MS);
        let delay = DELAY_FLOOR_MS + rng.random(0, spread + 1);
        if self.queue_own_frame(&reply[..8 + key_len], delay, now) {
            self.discover_replies_in_window += 1;
            self.counters.discover_replies += 1;
        }
    }

    /// C++ `claimSlot`: a free slot, or the worst queued flood ranking below
    /// `priority` gives way. Routed traffic and our frames never do.
    fn claim_slot(&mut self, priority: u8) -> Option<usize> {
        if let Some(free) = self.queue.iter().position(|f| f.len == 0) {
            return Some(free);
        }
        let mut victim: Option<usize> = None;
        for (i, f) in self.queue.iter().enumerate() {
            // The frame taken for the air cannot be recalled: evicting it
            // would forget its hash and relay a later copy again.
            if f.own || f.priority <= priority || self.selected == Some(i) {
                continue;
            }
            let worse = victim.is_none_or(|v| {
                let v = &self.queue[v];
                f.priority > v.priority
                    || (f.priority == v.priority
                        && (f.deadline_ms.wrapping_sub(v.deadline_ms) as i32) > 0)
            });
            if worse {
                victim = Some(i);
            }
        }
        let victim = victim?;
        self.dedup.forget(self.queue[victim].hash);
        self.release(victim);
        self.counters.tx_dropped += 1;
        Some(victim)
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_relay(
        &mut self,
        frame: &[u8],
        hash: u32,
        airtime_ms: u32,
        delay_ms: u32,
        priority: u8,
        needs_verify: bool,
        now: u32,
    ) -> bool {
        if frame.is_empty() || frame.len() > MAX_FRAME_LEN {
            return false;
        }
        let Some(slot) = self.claim_slot(priority) else {
            self.counters.tx_dropped += 1;
            return false;
        };
        let f = &mut self.queue[slot];
        *f = EMPTY;
        f.data[..frame.len()].copy_from_slice(frame);
        f.len = frame.len() as u8;
        f.needs_verify = needs_verify;
        f.priority = priority;
        f.tx_sfs = self.relay_sfs;
        f.hash = hash;
        f.airtime_ms = airtime_ms;
        f.first_seen_ms = now;
        f.deadline_ms = now.wrapping_add(delay_ms);
        true
    }

    fn release(&mut self, index: usize) {
        self.queue[index].len = 0;
        if self.selected == Some(index) {
            self.selected = None;
        }
        if !self.has_pending() {
            self.busy_attempts = 0;
        }
    }

    fn expire_stale(&mut self, now: u32) {
        for i in 0..QUEUE_SIZE {
            let f = &self.queue[i];
            if f.len != 0 && !f.own && !within(now, f.first_seen_ms, DUPE_WINDOW_MS) {
                self.release(i);
                self.counters.tx_dropped += 1;
            }
        }
    }

    /// Frames queued now (upstream `getOutboundTotal`).
    pub fn queued(&self) -> usize {
        self.queue.iter().filter(|f| f.len != 0).count()
    }

    /// A frame is queued.
    pub fn has_pending(&self) -> bool {
        self.queue.iter().any(|f| f.len != 0)
    }

    /// One of our own frames is queued.
    pub fn has_pending_own(&self) -> bool {
        self.queue.iter().any(|f| f.len != 0 && f.own)
    }

    /// The frame taken went on air: counts it.
    pub fn mark_relayed(&mut self) {
        self.counters.tx_relayed += 1;
    }

    /// Something was transmitted: hold the next frame back 1-3 slots.
    pub fn after_transmit(&mut self, slot_ms: u32, now: u32, rng: &mut dyn Rng) {
        let slot = slot_ms.max(MIN_SLOT_MS);
        self.holdoff_until = Some(now.wrapping_add(rng.random(1, HOLDOFF_MAX_SLOTS + 1) * slot));
        self.busy_attempts = 0;
    }

    /// The channel was busy for a due frame: wait 1..2^n slots, n doubling
    /// up to 16 slots.
    pub fn busy_backoff_ms(&mut self, slot_ms: u32, rng: &mut dyn Rng) -> u32 {
        let slot = slot_ms.max(MIN_SLOT_MS);
        if self.busy_attempts < BUSY_BACKOFF_MAX_EXP {
            self.busy_attempts += 1;
        }
        rng.random(1, (1 << self.busy_attempts) + 1) * slot
    }

    fn pick_next(&self, now: u32) -> Option<usize> {
        let mut best: Option<(usize, bool)> = None;
        for (i, f) in self.queue.iter().enumerate() {
            if f.len == 0 {
                continue;
            }
            let due = deadline_passed(now, f.deadline_ms);
            let better = match best {
                None => true,
                Some((b, best_due)) => {
                    let b = &self.queue[b];
                    if due != best_due {
                        due
                    } else if due && f.priority != b.priority {
                        f.priority < b.priority
                    } else {
                        (f.deadline_ms.wrapping_sub(b.deadline_ms) as i32) < 0
                    }
                }
            };
            if better {
                best = Some((i, due));
            }
        }
        best.map(|(i, _)| i)
    }

    fn held_off(&self, now: u32) -> bool {
        self.holdoff_until
            .is_some_and(|until| !deadline_passed(now, until))
    }

    /// A queued frame may go out now.
    pub fn is_relay_due(&self, now: u32) -> bool {
        !self.held_off(now)
            && self
                .queue
                .iter()
                .any(|f| f.len != 0 && deadline_passed(now, f.deadline_ms))
    }

    /// Milliseconds until a queued frame can go out (0 when due or empty).
    pub fn relay_due_in_ms(&self, now: u32) -> u32 {
        let soonest = self
            .queue
            .iter()
            .filter(|f| f.len != 0)
            .map(|f| {
                if deadline_passed(now, f.deadline_ms) {
                    0
                } else {
                    f.deadline_ms.wrapping_sub(now)
                }
            })
            .min();
        let Some(soonest) = soonest else {
            return 0;
        };
        match self.holdoff_until {
            Some(until) if !deadline_passed(now, until) => soonest.max(until.wrapping_sub(now)),
            _ => soonest,
        }
    }

    /// The ADVERT to relay next, copied to `out`, when its signature is not
    /// checked yet: its length and the hash for [`Self::advert_checked`]. The
    /// caller checks it outside its lock ([`verify_advert`] takes tens of
    /// milliseconds).
    pub fn advert_to_check(&self, out: &mut [u8; MAX_FRAME_LEN], now: u32) -> Option<(usize, u32)> {
        let f = &self.queue[self.pick_next(now)?];
        if !f.needs_verify || !deadline_passed(now, f.deadline_ms) {
            return None;
        }
        let len = usize::from(f.len);
        out[..len].copy_from_slice(&f.data[..len]);
        Some((len, f.hash))
    }

    /// The result for [`Self::advert_to_check`]: a forged one is dropped.
    pub fn advert_checked(&mut self, hash: u32, valid: bool) {
        let found = self
            .queue
            .iter()
            .position(|f| f.len != 0 && f.needs_verify && f.hash == hash);
        let Some(slot) = found else { return };
        self.queue[slot].needs_verify = false;
        if !valid {
            self.release(slot);
            self.counters.rx_dropped += 1;
        }
    }

    /// C++ `takePendingFrame`: copies the next frame out (an ADVERT's
    /// signature is checked here, as late as possible). It stays queued until
    /// [`Self::clear_pending`].
    pub fn take_pending(&mut self, out: &mut [u8; MAX_FRAME_LEN], now: u32) -> Option<usize> {
        while let Some(pick) = self.pick_next(now) {
            // `pick_next` falls back to a frame not yet due; never send early.
            if !deadline_passed(now, self.queue[pick].deadline_ms) {
                return None;
            }
            let f = &mut self.queue[pick];
            if f.needs_verify {
                let len = usize::from(f.len);
                let valid = FrameInfo::parse(&f.data[..len])
                    .is_some_and(|info| verify_advert(&f.data[info.header_len..len]));
                if !valid {
                    self.release(pick);
                    self.counters.rx_dropped += 1;
                    continue;
                }
                f.needs_verify = false;
            }
            let len = usize::from(f.len);
            out[..len].copy_from_slice(&f.data[..len]);
            self.selected = Some(pick);
            self.selected_hash = f.hash;
            return Some(len);
        }
        None
    }

    fn selected_index(&self, now: u32) -> Option<usize> {
        if self.selected_hash == 0 {
            return self.pick_next(now);
        }
        if let Some(i) = self.selected {
            if self.queue[i].len != 0 && self.queue[i].hash == self.selected_hash {
                return Some(i);
            }
        }
        self.queue
            .iter()
            .position(|f| f.len != 0 && f.hash == self.selected_hash)
    }

    /// The taken frame is one of ours.
    pub fn pending_is_own(&self, now: u32) -> bool {
        self.selected_index(now).is_some_and(|i| self.queue[i].own)
    }

    /// The SF the taken frame goes out on now, 0 for the usual one.
    pub fn pending_sf(&self, now: u32) -> u8 {
        self.selected_index(now)
            .map_or(0, |i| self.queue[i].tx_sfs & 0x0F)
    }

    /// The taken frame went on air: removed, or kept for its second SF (then
    /// ahead of the other relays, and never evicted).
    pub fn pending_sent(&mut self, now: u32) {
        if let Some(i) = self.selected_index(now) {
            let f = &mut self.queue[i];
            if f.tx_sfs >> 4 != 0 {
                f.tx_sfs >>= 4;
                f.priority = PRIORITY_DIRECT;
                self.selected = None;
                self.selected_hash = 0;
                return;
            }
        }
        self.clear_pending(now);
    }

    /// Removes the taken frame (sent or refused). Its dupes keep counting
    /// until its contention window ends.
    pub fn clear_pending(&mut self, now: u32) {
        let pick = self.selected_index(now);
        self.selected = None;
        self.selected_hash = 0;
        if let Some(pick) = pick {
            self.release(pick);
        }
    }

    /// C++ `getFloodDelayFactor`: 0.40..1.00 from the dupes seen (0.5 while
    /// warming up).
    pub fn flood_delay_factor(&mut self, now: u32) -> f32 {
        self.contention.tick(now);
        self.contention.flood_delay_factor()
    }

    fn adaptive_delay_ms(&mut self, airtime_ms: u32, now: u32, rng: &mut dyn Rng) -> u32 {
        let factor = self.flood_delay_factor(now);
        let jitter = ((JITTER_AIRTIME_MULT * airtime_ms as f32 * factor) as u32)
            .min((JITTER_AIRTIME_CAP * airtime_ms as f32) as u32)
            .min(JITTER_CAP_MS);
        DELAY_FLOOR_MS + rng.random(0, jitter + 1)
    }

    /// What our ADVERT is made of, for [`Advertiser::frame`] outside the
    /// caller's lock; `None` without an identity.
    pub fn advertiser(&self, flood: bool) -> Option<Advertiser> {
        Some(Advertiser {
            identity: self.identity.clone()?,
            node_type: self.node_type,
            position: self.advert_position,
            tag: self.config.firmware_tag(),
            path_len: flood.then(|| self.config.own_path_len_byte()),
        })
    }

    /// C++ `buildAdvert`: our signed ADVERT, flood or zero-hop, with
    /// [`Self::advert_position`] when set (upstream `AdvertDataBuilder`:
    /// latitude and longitude before the name, which gets the rest of the
    /// 32 bytes).
    pub fn build_advert(
        &self,
        out: &mut [u8; MAX_FRAME_LEN],
        name: &str,
        timestamp: u32,
        flood: bool,
    ) -> Option<usize> {
        Some(self.advertiser(flood)?.frame(name, timestamp, out))
    }

    /// C++ `queueOwnFrame`: one of our frames, due after `delay_ms`, scoped
    /// to the home region. Remembered, so a neighbour's re-flood is not
    /// relayed back.
    pub fn queue_own_frame(&mut self, frame: &[u8], delay_ms: u32, now: u32) -> bool {
        self.queue_own_scoped(frame, OwnScope::Home, delay_ms, now)
    }

    /// [`Self::queue_own_frame`] with the scope a flood gets.
    pub fn queue_own_scoped(
        &mut self,
        frame: &[u8],
        scope: OwnScope,
        delay_ms: u32,
        now: u32,
    ) -> bool {
        if frame.is_empty() || frame.len() > MAX_FRAME_LEN || FrameInfo::parse(frame).is_none() {
            return false;
        }
        let mut scoped = [0u8; MAX_FRAME_LEN + 4];
        let Some(framed) = self.regions.scope(frame, scope, &mut scoped) else {
            return false;
        };
        let Some(info) = FrameInfo::parse(framed).filter(|_| framed.len() <= MAX_FRAME_LEN) else {
            return false;
        };
        let hash = hash_frame(framed, &info);
        let framed: heapless::Vec<u8, MAX_FRAME_LEN> =
            heapless::Vec::from_slice(framed).unwrap_or_default();
        let Some(slot) = self.claim_slot(PRIORITY_OWN) else {
            return false;
        };
        let f = &mut self.queue[slot];
        *f = EMPTY;
        f.data[..framed.len()].copy_from_slice(&framed);
        f.len = framed.len() as u8;
        f.own = true;
        f.priority = PRIORITY_OWN;
        f.tx_sfs = self.reply_sf;
        f.hash = hash;
        f.first_seen_ms = now;
        f.deadline_ms = now.wrapping_add(delay_ms);
        self.dedup.remember(hash);
        true
    }

    /// C++ `buildDiscoveryRequest`: zero-hop, chats and repeaters, since 0.
    pub fn discovery_request(tag: u32) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0] = (0x0B << 2) | 0x02;
        out[2] = CTL_DISCOVER_REQ;
        out[3] = (1 << ADV_TYPE_CHAT) | (1 << ADV_TYPE_REPEATER);
        out[4..8].copy_from_slice(&tag.to_le_bytes());
        out
    }

    /// C++ `startDiscovery`: 60 s of collecting replies to `tag`.
    pub fn start_discovery(&mut self, tag: u32, now: u32) {
        self.discovery_tag = tag;
        self.discovery_until = now.wrapping_add(DISCOVERY_MS);
        self.neighbors.clear();
    }

    /// A discovery is collecting replies.
    pub fn discovery_active(&mut self, now: u32) -> bool {
        if self.discovery_tag == 0 {
            return false;
        }
        if deadline_passed(now, self.discovery_until) {
            self.discovery_tag = 0;
            return false;
        }
        true
    }

    /// Neighbours from the last discovery.
    pub fn neighbors(&self) -> &[Neighbor] {
        &self.neighbors
    }
}

impl Default for Repeater {
    fn default() -> Self {
        Self::new()
    }
}

/// C++ `directDelayMs`: routed traffic goes out sooner than floods.
/// ZephCore `computeAdaptiveDirectDelay`: 20 ms plus up to 0.25..0.40 x
/// airtime (the factor drawn per frame), around upstream's 0.3.
fn direct_delay_ms(airtime_ms: u32, rng: &mut dyn Rng) -> u32 {
    let factor_milli = rng.random(DIRECT_FACTOR_MILLI.0, DIRECT_FACTOR_MILLI.1 + 1);
    DELAY_FLOOR_MS + rng.random(0, airtime_ms * factor_milli / 1000 + 1)
}

/// C++ `nodeTypeForRole`: ROUTER, ROUTER_LATE and REPEATER are repeaters.
pub const fn node_type_for_role(role: u32) -> u8 {
    match role {
        2 | 4 | 11 => ADV_TYPE_REPEATER,
        _ => ADV_TYPE_CHAT,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn an_imported_key_works_as_upstream_validates_it() {
        // Upstream's own test pair: our orlp port derives its public key.
        assert_eq!(derive_public(&TEST_CLIENT_PRIVATE), TEST_CLIENT_PUBLIC);
        assert!(Identity::from_private_key(&TEST_CLIENT_PRIVATE).is_some());
        // A seed's 64-byte form imports to the same identity, and signs the
        // same (deterministic Ed25519) as the seed.
        let seeded = (1u8..)
            .find_map(|byte| Identity::from_seed(&[byte; 32]))
            .unwrap();
        let imported = Identity::from_private_key(&seeded.private_key()).unwrap();
        assert_eq!(imported.public_key, seeded.public_key);
        assert_eq!(imported.sign(b"hola"), seeded.sign(b"hola"));
        let signature = Signature::from_bytes(&imported.sign(b"hola"));
        assert!(VerifyingKey::from_bytes(&imported.public_key)
            .unwrap()
            .verify(b"hola", &signature)
            .is_ok());
        // Garbage that derives a reserved (0x00/0xFF) public key is refused.
        let reserved = (0u8..=255)
            .map(|byte| {
                let mut key = [byte; 64];
                key[0] &= 248;
                key[31] &= 63;
                key[31] |= 64;
                key
            })
            .find(|key| reserved_public(&derive_public(key)));
        if let Some(key) = reserved {
            assert!(Identity::from_private_key(&key).is_none());
        }
    }
    use super::*;

    /// Deterministic `random`: always the lowest value.
    struct Low;
    impl Rng for Low {
        fn random(&mut self, lo: u32, _hi: u32) -> u32 {
            lo
        }
    }

    /// A GRP_TXT flood: header, path, channel hash, MAC, one AES block.
    fn group_flood(hops: &[u8], fill: u8) -> heapless::Vec<u8, 128> {
        let mut frame = heapless::Vec::new();
        frame.push((0x05 << 2) | 0x01).unwrap();
        frame.push(hops.len() as u8).unwrap();
        frame.extend_from_slice(hops).unwrap();
        frame.extend_from_slice(&[0xAA, 0x01, 0x02]).unwrap();
        frame.extend_from_slice(&[fill; 16]).unwrap();
        frame
    }

    fn relay_with_identity() -> Repeater {
        let mut repeater = Repeater::new();
        repeater.config.enabled = true;
        // A seed whose public key does not start 0x00/0xFF.
        let seed = (1..=255u8)
            .map(|b| [b; 32])
            .find(|seed| Identity::from_seed(seed).is_some())
            .unwrap();
        repeater.identity = Identity::from_seed(&seed);
        repeater.config.set_path_hash_size(1);
        repeater
    }

    #[test]
    fn floods_are_relayed_once_with_our_hash_appended() {
        let mut repeater = relay_with_identity();
        let key0 = repeater.identity.as_ref().unwrap().public_key[0];
        let frame = group_flood(&[0x42], 7);
        repeater.handle_received(&frame, 8.0, 100, true, true, 1000, &mut Low);
        assert_eq!(repeater.counters.rx_flood, 1);
        // Warm-up factor 0.5, Low rng: due after the 20 ms floor.
        assert!(!repeater.is_relay_due(1019));
        assert!(repeater.is_relay_due(1020));
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = repeater.take_pending(&mut out, 1020).unwrap();
        assert_eq!(out[1], 2, "one more hop");
        assert_eq!(&out[2..4], &[0x42, key0]);
        assert_eq!(&out[4..len], &frame[3..]);
        assert!(!repeater.pending_is_own(1020));
        repeater.mark_relayed();
        repeater.clear_pending(1020);
        assert!(!repeater.has_pending());
        // The same payload over another path is a duplicate.
        repeater.handle_received(
            &group_flood(&[0x43], 7),
            8.0,
            100,
            true,
            true,
            1100,
            &mut Low,
        );
        assert_eq!(repeater.counters.rx_dup, 1);
        assert!(!repeater.has_pending());
    }

    /// `TIER BRIDGE`: one queued relay goes out on both SFs, then is gone;
    /// a refused one goes at once. Our own frames have no SF, but an answer
    /// takes its request's.
    #[test]
    fn a_bridged_relay_goes_out_on_both_sfs() {
        let mut repeater = relay_with_identity();
        let mut out = [0u8; MAX_FRAME_LEN];
        repeater.relay_sfs = 0x85;
        repeater.handle_received(
            &group_flood(&[0x42], 7),
            8.0,
            100,
            true,
            true,
            1000,
            &mut Low,
        );
        for sf in [5, 8] {
            assert!(repeater.take_pending(&mut out, 1020).is_some());
            assert_eq!(repeater.pending_sf(1020), sf);
            repeater.pending_sent(1020);
        }
        assert!(!repeater.has_pending());
        repeater.handle_received(
            &group_flood(&[0x42], 8),
            8.0,
            100,
            true,
            true,
            1100,
            &mut Low,
        );
        repeater.take_pending(&mut out, 1200).unwrap();
        repeater.clear_pending(1200);
        assert!(!repeater.has_pending());
        assert!(repeater.queue_own_frame(&group_flood(&[], 9), 0, 1300));
        repeater.take_pending(&mut out, 1300).unwrap();
        assert_eq!(repeater.pending_sf(1300), 0);
        repeater.pending_sent(1300);
        repeater.reply_sf = 5;
        assert!(repeater.queue_own_frame(&group_flood(&[], 10), 0, 1400));
        repeater.reply_sf = 0;
        repeater.take_pending(&mut out, 1400).unwrap();
        assert_eq!(repeater.pending_sf(1400), 5);
        repeater.pending_sent(1400);
        assert!(!repeater.has_pending());
    }

    #[test]
    fn floods_and_direct_frames_are_counted_as_heard() {
        let mut repeater = relay_with_identity();
        repeater.handle_received(&group_flood(&[1], 3), 8.0, 100, true, true, 0, &mut Low);
        repeater.handle_received(&group_flood(&[2], 3), 8.0, 100, true, true, 5, &mut Low);
        let mut direct = group_flood(&[], 4);
        direct[0] = (direct[0] & !0x03) | 0x02;
        repeater.handle_received(&direct, 8.0, 100, true, true, 9, &mut Low);
        assert_eq!(repeater.counters.rx_flood_all, 2, "dupes too");
        assert_eq!(repeater.counters.rx_direct_all, 1);
        assert_eq!(repeater.queued(), 1);
    }

    /// Review RT-03: a dupe never moves a queued relay (ZephCore retired
    /// `extendPendingRetransmit`: it lined neighbours up to collide).
    #[test]
    fn a_dupe_while_queued_leaves_the_relay_time_alone() {
        let mut repeater = relay_with_identity();
        repeater.handle_received(&group_flood(&[1], 3), 8.0, 100, true, true, 0, &mut Low);
        repeater.handle_received(&group_flood(&[2], 3), 8.0, 100, true, true, 5, &mut Low);
        assert_eq!(repeater.counters.rx_dup, 1);
        assert!(!repeater.is_relay_due(19));
        assert!(repeater.is_relay_due(20));
    }

    /// Review RT-01: at 63 hops the 6-bit count is full; relaying would
    /// write 64 = "2-byte hashes, 0 hops" and turn the path into payload.
    #[test]
    fn a_flood_at_63_hops_is_not_relayed() {
        let mut repeater = relay_with_identity();
        repeater.config.set_flood_limits(255, 255, 8);
        let path = [7u8; 63];
        repeater.handle_received(&group_flood(&path, 3), 8.0, 100, true, true, 0, &mut Low);
        assert!(!repeater.has_pending());
        assert_eq!(repeater.counters.rx_dropped, 1);
        let path = [7u8; 62];
        repeater.handle_received(&group_flood(&path, 4), 8.0, 100, true, true, 0, &mut Low);
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = repeater.take_pending(&mut out, 20).unwrap();
        assert_eq!(out[1], 63);
        assert_eq!(len, group_flood(&path, 4).len() + 1);
    }

    /// Review RT-11: a frame dropped at the hop limit is still remembered,
    /// so the same frame heard later over fewer hops is a dupe (upstream
    /// marks it seen first).
    #[test]
    fn a_frame_over_the_hop_limit_is_remembered() {
        let mut repeater = relay_with_identity();
        repeater.config.set_flood_limits(2, 64, 8);
        repeater.handle_received(&group_flood(&[1, 2], 5), 0.0, 50, true, true, 0, &mut Low);
        assert_eq!(repeater.counters.rx_dropped, 1);
        repeater.handle_received(&group_flood(&[1], 5), 0.0, 50, true, true, 10, &mut Low);
        assert_eq!(repeater.counters.rx_dup, 1);
        assert!(!repeater.has_pending());
    }

    /// Review RT-07: a transport flood with code 0 is unscoped and gets
    /// `flood_max_unscoped`, as upstream `isFloodHopLimitExceeded`.
    #[test]
    fn a_transport_flood_with_code_0_counts_as_unscoped() {
        let mut repeater = relay_with_identity();
        repeater.config.set_flood_limits(64, 1, 8);
        let plain = group_flood(&[1], 6);
        let mut frame: heapless::Vec<u8, 64> = heapless::Vec::new();
        frame.push(plain[0] & !0x03).unwrap();
        frame.extend_from_slice(&[0, 0, 0, 0]).unwrap();
        frame.extend_from_slice(&plain[1..]).unwrap();
        repeater.handle_received(&frame, 0.0, 50, true, true, 0, &mut Low);
        assert_eq!(repeater.counters.rx_dropped, 1);
        assert!(!repeater.has_pending());
    }

    /// Review RT-04: without an identity there is no hash to add; no relay.
    #[test]
    fn no_flood_is_relayed_without_an_identity() {
        let mut repeater = relay_with_identity();
        repeater.identity = None;
        repeater.handle_received(&group_flood(&[1], 3), 8.0, 100, true, true, 0, &mut Low);
        assert!(!repeater.has_pending());
    }

    /// Review RT-05: a frame not to relay (for us, or CLIENT_MUTE) is still
    /// remembered, so a later copy is not relayed either.
    #[test]
    fn a_frame_not_relayed_is_remembered() {
        let mut repeater = relay_with_identity();
        repeater.handle_received(&group_flood(&[1], 3), 8.0, 100, false, true, 0, &mut Low);
        repeater.handle_received(&group_flood(&[2], 3), 8.0, 100, true, true, 5, &mut Low);
        assert_eq!(repeater.counters.rx_dup, 1);
        assert!(!repeater.has_pending());
    }

    /// The node checks a due ADVERT outside its lock, then tells the result.
    #[test]
    fn a_due_advert_is_checked_by_the_caller() {
        let mut advert = [0u8; MAX_FRAME_LEN];
        let len = relay_with_identity()
            .build_advert(&mut advert, "Fay", 1, true)
            .unwrap();
        let mut repeater = relay_with_identity();
        let mut out = [0u8; MAX_FRAME_LEN];
        for (hash, valid) in [(7, true), (8, false)] {
            assert!(repeater.queue_relay(&advert[..len], hash, 1, 10, 1, true, 0));
            assert_eq!(repeater.advert_to_check(&mut out, 5), None, "not due");
            assert_eq!(repeater.advert_to_check(&mut out, 20), Some((len, hash)));
            assert_eq!(out[..len], advert[..len]);
            repeater.advert_checked(hash, valid);
            assert_eq!(repeater.advert_to_check(&mut out, 20), None);
            assert_eq!(repeater.take_pending(&mut out, 20).is_some(), valid);
            repeater.clear_pending(20);
        }
        assert_eq!(repeater.counters.rx_dropped, 1);
    }

    /// Review RT-12: after dropping a forged ADVERT, `take_pending` must not
    /// fall back to a frame that is not due yet.
    #[test]
    fn take_pending_never_sends_a_frame_early() {
        let mut repeater = relay_with_identity();
        repeater.handle_received(&group_flood(&[1], 3), 8.0, 100, true, true, 0, &mut Low);
        let mut out = [0u8; MAX_FRAME_LEN];
        assert_eq!(repeater.take_pending(&mut out, 5), None);
        assert!(repeater.take_pending(&mut out, 20).is_some());
    }

    /// Review RT-14: the frame taken for the air is never evicted (that
    /// would forget its hash, and a later copy would go out again).
    #[test]
    fn the_frame_on_air_is_not_evicted() {
        let mut repeater = relay_with_identity();
        for i in 0..QUEUE_SIZE as u8 {
            repeater.handle_received(&group_flood(&[i], i), 0.0, 100, true, true, 0, &mut Low);
        }
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = repeater.take_pending(&mut out, 20).unwrap();
        let on_air = repeater.selected.unwrap();
        for _ in 0..QUEUE_SIZE {
            repeater.queue_own_frame(&Repeater::discovery_request(1), 0, 20);
        }
        assert_eq!(repeater.selected, Some(on_air));
        assert_eq!(&repeater.queue[on_air].data[..len], &out[..len]);
    }

    /// Review RT-02: as upstream, a region code must match a configured
    /// region; with none configured only unscoped floods pass, and
    /// UNSCOPED OFF works without regions.
    #[test]
    fn only_configured_regions_are_forwarded() {
        let frame = group_flood(&[], 4);
        let mut madrid = Regions::new();
        assert!(madrid.add("madrid"));
        let mut scoped = [0u8; MAX_FRAME_LEN + 4];
        let out = madrid.scope(&frame, OwnScope::Home, &mut scoped).unwrap();
        let info = FrameInfo::parse(out).unwrap();

        let mut none = Regions::new();
        assert!(!none.allows(out, &info));
        let plain = FrameInfo::parse(&frame).unwrap();
        assert!(none.allows(&frame, &plain));
        none.allow_unscoped = false;
        assert!(!none.allows(&frame, &plain));
        assert!(madrid.allows(out, &info));
    }

    #[test]
    fn flood_limits_and_relay_off_stop_floods() {
        let mut repeater = relay_with_identity();
        repeater.config.set_flood_limits(2, 64, 8);
        repeater.handle_received(&group_flood(&[1, 2], 1), 0.0, 50, true, true, 0, &mut Low);
        assert_eq!(repeater.counters.rx_dropped, 1);
        repeater.config.relay = false;
        repeater.handle_received(&group_flood(&[1], 2), 0.0, 50, true, true, 0, &mut Low);
        assert!(!repeater.has_pending());
        // A mute node relays nothing but still dedups.
        repeater.config.relay = true;
        repeater.handle_received(&group_flood(&[1], 3), 0.0, 50, false, true, 0, &mut Low);
        assert!(!repeater.has_pending());
    }

    #[test]
    fn direct_frames_go_on_only_when_we_are_the_next_hop() {
        let mut repeater = relay_with_identity();
        let ours = repeater.identity.as_ref().unwrap().public_key[0];
        let direct = |first: u8| {
            let mut frame: heapless::Vec<u8, 64> = heapless::Vec::new();
            frame
                .extend_from_slice(&[(0x02 << 2) | 0x02, 2, first, 0x77, 0xD1, 0x5C])
                .unwrap();
            frame.extend_from_slice(&[0x01, 0x02]).unwrap();
            frame.extend_from_slice(&[9; 16]).unwrap();
            frame
        };
        repeater.handle_received(&direct(ours ^ 1), 5.0, 80, true, true, 0, &mut Low);
        assert!(!repeater.has_pending());
        repeater.handle_received(&direct(ours), 5.0, 80, true, true, 0, &mut Low);
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = repeater.take_pending(&mut out, 20).unwrap();
        assert_eq!(&out[1..3], &[1, 0x77], "us dropped from the path");
        assert_eq!(len, direct(ours).len() - 1);
        assert_eq!(repeater.counters.rx_direct_for_us, 1);
    }

    #[test]
    fn discovery_requests_get_our_key_back() {
        let mut repeater = relay_with_identity();
        let key = repeater.identity.as_ref().unwrap().public_key;
        let request = Repeater::discovery_request(0x1234_5678);
        repeater.handle_received(&request, 6.25, 40, true, true, 0, &mut Low);
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = repeater.take_pending(&mut out, 20).unwrap();
        assert!(repeater.pending_is_own(20));
        assert_eq!(out[2], 0x90 | ADV_TYPE_REPEATER);
        assert_eq!(out[3], 25, "request SNR x4");
        assert_eq!(&out[4..8], &0x1234_5678u32.to_le_bytes());
        assert_eq!(&out[8..len], &key);
        repeater.clear_pending(20);

        // A node that advertises as a companion still answers as a repeater.
        let mut chat = relay_with_identity();
        chat.node_type = ADV_TYPE_CHAT;
        chat.handle_received(&request, 6.25, 40, true, true, 0, &mut Low);
        let mut reply = [0u8; MAX_FRAME_LEN];
        chat.take_pending(&mut reply, 20).unwrap();
        assert_eq!(reply[2], 0x90 | ADV_TYPE_REPEATER);

        // Our own discovery collects the reply.
        let mut asker = relay_with_identity();
        asker.identity = Identity::from_seed(&[0x5A; 32]).or(Identity::from_seed(&[0x5B; 32]));
        asker.start_discovery(0x1234_5678, 0);
        asker.handle_received(&out[..len], 4.0, 40, true, true, 100, &mut Low);
        assert_eq!(asker.neighbors().len(), 1);
        assert_eq!(asker.neighbors()[0].public_key, key);
        assert!(!asker.discovery_active(60_000));
    }

    #[test]
    fn the_firmware_tag_sits_between_the_position_and_the_name() {
        // 0.2.0 as ZephCore would pack it, with 'O' for OxiCore.
        assert_eq!(firmware_tag(2, 0), 0x104F);
        assert_eq!(firmware_tag(2, 9), 0x174F);
        let identity = Identity::from_seed(&[7; 32]).unwrap();
        let mut frame = [0u8; MAX_FRAME_LEN];
        let len = advert_frame(
            &identity,
            ADV_TYPE_REPEATER,
            Some((1, 2)),
            Some(0x104F),
            "Oxi",
            1_764_633_600,
            None,
            &mut frame,
        );
        let app = &frame[102..len];
        assert_eq!(app[0], ADV_TYPE_REPEATER | 0x80 | 0x40 | 0x10);
        assert_eq!(&app[9..11], &[0x4F, 0x10]);
        assert_eq!(&app[11..], b"Oxi");
        assert!(verify_advert(&frame[2..len]));

        // Without the tag the name follows the flags, and gets two more
        // bytes of the 32.
        let long = "0123456789012345678901234567890123456789";
        let len = advert_frame(&identity, 1, None, None, long, 1, None, &mut frame);
        assert_eq!(frame[102], 1 | 0x80);
        assert_eq!(len - 103, 31);
        let len = advert_frame(&identity, 1, None, Some(0x104F), long, 1, None, &mut frame);
        assert_eq!(len - 103, 31);
        assert_eq!(&frame[105..len], &long.as_bytes()[..29]);

        let mut config = Config::default();
        assert_eq!(config.firmware_tag(), Some(OWN_FIRMWARE_TAG));
        assert_eq!(OWN_FIRMWARE_TAG.to_le_bytes()[0], b'O');
        config.advert_tag = false;
        assert_eq!(config.firmware_tag(), None);
    }

    #[test]
    fn a_forced_advert_type_wins_over_the_role() {
        let mut config = Config::default();
        // By the role: ROUTER (2) is a repeater, CLIENT (0) a companion.
        assert_eq!(config.advert_type_for_role(2), ADV_TYPE_REPEATER);
        assert_eq!(config.advert_type_for_role(0), ADV_TYPE_CHAT);
        config.set_advert_type(ADV_TYPE_CHAT);
        assert_eq!(config.advert_type_for_role(2), ADV_TYPE_CHAT);
        config.set_advert_type(ADV_TYPE_REPEATER);
        assert_eq!(config.advert_type_for_role(0), ADV_TYPE_REPEATER);
        // Room and sensor cannot be forced.
        config.set_advert_type(ADV_TYPE_ROOM);
        assert_eq!(config.advert_type, 0);
    }

    #[test]
    fn our_advert_is_signed_and_verifies() {
        let repeater = relay_with_identity();
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = repeater
            .build_advert(&mut out, "Oxi ✨", 1_764_000_000, true)
            .unwrap();
        let info = FrameInfo::parse(&out[..len]).unwrap();
        assert_eq!(info.payload_type, PayloadType::Advert);
        assert!(verify_advert(&out[info.header_len..len]));
        assert_eq!(out[102], ADV_TYPE_REPEATER | 0x80 | 0x40);
        assert_eq!(&out[103..105], &OWN_FIRMWARE_TAG.to_le_bytes());
        out[len - 1] ^= 1;
        assert!(!verify_advert(&out[info.header_len..len]));

        // With a position: flag 0x10, latitude and longitude, the firmware
        // tag, then a name cut to the 21 bytes left.
        let mut repeater = relay_with_identity();
        repeater.advert_position = Some((40_416_775, -3_703_790));
        let long = "A rather long node name here";
        let len = repeater.build_advert(&mut out, long, 1, true).unwrap();
        let info = FrameInfo::parse(&out[..len]).unwrap();
        assert!(verify_advert(&out[info.header_len..len]));
        assert_eq!(out[102], ADV_TYPE_REPEATER | 0x80 | 0x40 | 0x10);
        assert_eq!(&out[103..107], &40_416_775i32.to_le_bytes());
        assert_eq!(&out[107..111], &(-3_703_790i32).to_le_bytes());
        assert_eq!(&out[111..113], &OWN_FIRMWARE_TAG.to_le_bytes());
        assert_eq!(&out[113..len], &long.as_bytes()[..21]);
    }

    #[test]
    fn region_codes_match_hmac_sha256_of_the_hashtag() {
        // Python: hmac(sha256(b"#madrid")[:16], b"\x05" + payload, sha256)[:2] LE.
        let key = region_key("madrid");
        assert_eq!(
            transport_code(&key, 0x05, &[0x11, 0x22, 0x33, 0x44, 0x55]),
            0xC90B
        );

        let mut regions = Regions::new();
        assert!(regions.add("#madrid"));
        assert!(!regions.add("bad!"));
        let mut scoped = [0u8; MAX_FRAME_LEN + 4];
        let frame = group_flood(&[], 4);
        let out = regions.scope(&frame, OwnScope::Home, &mut scoped).unwrap();
        assert_eq!(out[0] & 0x03, 0, "transport flood");
        let info = FrameInfo::parse(out).unwrap();
        assert!(regions.allows(out, &info));
        assert_eq!(regions.resolve(out, &info), Some(0));
        // The key upstream MeshCore's TransportKeyStore derives for "#madrid".
        assert_eq!(regions.home_scope(), Some(("madrid", key)));
        assert_eq!(Regions::key_for("#madrid"), Some(key));
        assert!(regions.contains("#madrid") && !regions.contains("es-west"));
        assert_eq!(Regions::new().home_scope(), None);
        regions.allow_unscoped = false;
        let plain = FrameInfo::parse(&frame).unwrap();
        assert!(!regions.allows(&frame, &plain));
    }

    #[test]
    fn the_apps_scope_overrides_the_home_region() {
        let mut regions = Regions::new();
        assert!(regions.add("#madrid"));
        let frame = group_flood(&[], 4);
        let mut scoped = [0u8; MAX_FRAME_LEN + 4];
        // Unscoped: the flood goes out as it is.
        let out = regions
            .scope(&frame, OwnScope::Unscoped, &mut scoped)
            .unwrap();
        assert_eq!(out, &frame[..]);
        // A key the app set: its code, even without any region.
        let key = region_key("valencia");
        let empty = Regions::new();
        let out = empty
            .scope(&frame, OwnScope::Key(key), &mut scoped)
            .unwrap();
        let info = FrameInfo::parse(out).unwrap();
        assert_eq!(out[0] & 0x03, 0, "transport flood");
        let code = transport_code(&key, 0x05, &out[info.header_len..]);
        assert_eq!(&out[1..3], &code.to_le_bytes());
        // Without regions the home scope leaves it unscoped.
        let out = empty.scope(&frame, OwnScope::Home, &mut scoped).unwrap();
        assert_eq!(out, &frame[..]);
    }

    #[test]
    fn a_full_queue_evicts_the_worst_flood_for_a_better_frame() {
        let mut repeater = relay_with_identity();
        for i in 0..QUEUE_SIZE as u8 {
            repeater.handle_received(
                &group_flood(&[i, i, i][..1 + usize::from(i % 3)], i),
                0.0,
                100,
                true,
                true,
                0,
                &mut Low,
            );
        }
        assert_eq!(repeater.counters.tx_dropped, 0);
        // Our own frame takes a flood's place.
        assert!(repeater.queue_own_frame(&Repeater::discovery_request(1), 0, 0));
        assert_eq!(repeater.counters.tx_dropped, 1);
        assert!(repeater.has_pending_own());
    }

    #[test]
    fn contention_raises_the_flood_delay_factor() {
        let mut repeater = Repeater::new();
        assert_eq!(repeater.flood_delay_factor(0), 0.5);
        for _ in 0..8 {
            repeater.contention.fold(4);
        }
        let factor = repeater.flood_delay_factor(0);
        assert!((factor - 0.70).abs() < 0.001, "{factor}");
    }

    /// Deterministic `random`: always the highest value.
    struct High;
    impl Rng for High {
        fn random(&mut self, lo: u32, hi: u32) -> u32 {
            hi.saturating_sub(1).max(lo)
        }
    }

    #[test]
    fn dupes_after_our_relay_still_count_for_ten_seconds() {
        let mut repeater = relay_with_identity();
        repeater.handle_received(&group_flood(&[1], 3), 8.0, 100, true, true, 0, &mut Low);
        let mut out = [0u8; MAX_FRAME_LEN];
        repeater.take_pending(&mut out, 100).unwrap();
        repeater.clear_pending(100);
        // Three neighbours repeat after us; the fourth is too late.
        for (at, path) in [(200, 2), (5_000, 3), (10_000, 4), (10_001, 5)] {
            repeater.handle_received(&group_flood(&[path], 3), 8.0, 100, true, true, at, &mut Low);
        }
        repeater.flood_delay_factor(10_002);
        assert_eq!(repeater.contention.ema_x256, 3 << 8);
        assert_eq!(repeater.contention.finalized_samples, 1);
    }

    #[test]
    fn a_relay_dropped_unsent_is_still_a_sample() {
        let mut repeater = relay_with_identity();
        repeater.handle_received(&group_flood(&[1], 3), 8.0, 100, true, true, 0, &mut Low);
        repeater.handle_received(&group_flood(&[2], 3), 8.0, 100, true, true, 50, &mut Low);
        repeater.flood_delay_factor(20_000);
        assert_eq!(repeater.contention.ema_x256, 1 << 8);
    }

    #[test]
    fn the_25th_relay_folds_the_oldest_tracked_one() {
        let mut contention = Contention::new();
        for hash in 1..=TRACKED_RELAYS as u32 {
            contention.track(hash, 0);
        }
        assert!(contention.record_dupe(1, 10));
        assert_eq!(contention.finalized_samples, 0);
        contention.track(99, 20);
        assert_eq!(contention.finalized_samples, 1);
        assert_eq!(contention.ema_x256, 1 << 8);
        assert!(!contention.record_dupe(1, 30));
    }

    #[test]
    fn direct_frames_wait_at_most_a_quarter_to_0_4_airtimes() {
        assert_eq!(direct_delay_ms(1000, &mut Low), 20);
        assert_eq!(direct_delay_ms(1000, &mut High), 20 + 400);
    }

    #[test]
    fn burners_replace_our_hash_when_on() {
        let mut repeater = relay_with_identity();
        repeater.policy.burner_count = 1;
        repeater.policy.burners[0] = [0xB0, 0xB1, 0xB2, 0];
        repeater.policy.set(crate::policy::FEATURE_BURNER_ON, true);
        repeater.handle_received(&group_flood(&[], 1), 0.0, 10, true, true, 0, &mut Low);
        let mut out = [0u8; MAX_FRAME_LEN];
        repeater.take_pending(&mut out, 100).unwrap();
        assert_eq!(&out[1..3], &[1, 0xB0]);
    }
}
