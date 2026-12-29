// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The MeshCore app on the node: the MeshCore companion protocol
//! (`oximesh-meshcore-companion`) answered from OxiCore. Not in C++ Nexus;
//! designed with Jenny (2026-12-01):
//!
//! - Contacts are OxiCore's, shared with the Meshtastic bridge.
//! - Channels are the app's own list (Public preset), not the `JC:` ones.
//! - Received texts wait in the app's offline queue; the Meshtastic bridge
//!   keeps getting them as before.
//! - Name and BLE PIN are the Meshtastic ones; the key is OxiCore's.
//! - Radio settings: applied as the node's LoRa config without TIER; with
//!   TIER only the SF counts, as a choice between MeshCore tiers.
//!
//! Commands this node does not do yet answer `ERR_CODE_UNSUPPORTED_CMD`, so
//! the app always gets an answer.

use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_meshcore::companion::{self, Event};
use oximesh_meshcore::{repeater, FrameInfo, RouteType};
use oximesh_meshcore_companion::channels::{self, Channels};
use oximesh_meshcore_companion::command::{self, Command};
use oximesh_meshcore_companion::queue::{self, OfflineQueue};
use oximesh_meshcore_companion::reply::{self, Received};
use oximesh_meshcore_companion::{code, ContactRecord, Frame, OUT_PATH_UNKNOWN};
use oximesh_store::lfs::Files;

use crate::jc_companion::Signal;

use crate::state;
/// The protocol crate, for the transports.
pub use oximesh_meshcore_companion as protocol;

/// The app's channel list.
pub const CHANNELS_FILE: &str = "/prefs/meshcore_app_channels.bin";
/// The position the app set (`SET_ADVERT_LATLON`): "MCP", version, then
/// latitude and longitude in 1e-6 degrees.
pub const POSITION_FILE: &str = "/prefs/meshcore_app_position.bin";
const POSITION_MAGIC: &[u8; 4] = b"MCP\x01";
/// The app's other settings (`SET_OTHER_PARAMS`, `SET_AUTOADD_CONFIG`):
/// "MCS", version, then the six [`Settings`] bytes.
pub const SETTINGS_FILE: &str = "/prefs/meshcore_app_settings.bin";
const SETTINGS_MAGIC: &[u8; 4] = b"MCS\x01";

/// Upstream's `NodePrefs` fields the app sets with `SET_OTHER_PARAMS` and
/// `SET_AUTOADD_CONFIG`. OxiCore applies manual add, the auto-add rules
/// and the advert location; the telemetry modes and extra ACKs are kept
/// and reported (OxiCore answers no telemetry request and sends one ACK).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    manual_add: u8,
    telemetry: u8,
    advert_location: u8,
    multi_acks: u8,
    autoadd: u8,
    autoadd_max_hops: u8,
}

impl Settings {
    /// What OxiCore always did: chat nodes added, oldest out, any hops.
    const DEFAULT: Self = Self {
        manual_add: 0,
        telemetry: 0,
        advert_location: 0,
        multi_acks: 0,
        autoadd: code::AUTO_ADD_OVERWRITE_OLDEST | code::AUTO_ADD_CHAT,
        autoadd_max_hops: 0,
    };

    fn encode(&self) -> [u8; 10] {
        let mut image = [0u8; 10];
        image[..4].copy_from_slice(SETTINGS_MAGIC);
        image[4..].copy_from_slice(&[
            self.manual_add,
            self.telemetry,
            self.advert_location,
            self.multi_acks,
            self.autoadd,
            self.autoadd_max_hops,
        ]);
        image
    }

    fn decode(image: &[u8]) -> Option<Self> {
        if image.len() != 10 || image[..4] != SETTINGS_MAGIC[..] {
            return None;
        }
        Some(Self {
            manual_add: image[4],
            telemetry: image[5],
            advert_location: image[6],
            multi_acks: image[7],
            autoadd: image[8],
            autoadd_max_hops: image[9],
        })
    }

    fn auto_add(&self) -> companion::AutoAdd {
        companion::AutoAdd {
            manual: self.manual_add & 1 != 0,
            types: self.autoadd,
            max_hops: self.autoadd_max_hops,
        }
    }
}

/// Channel slots carry this bit in the key list handed to OxiCore's
/// decoder, so their texts are told from `JC:` channel slots.
pub const APP_CHANNEL: u8 = 0x80;

/// A MeshCore app can connect to this image (every ESP32-S3 image with
/// OxiCore; on nRF the `meshcore-app` images).
pub const APP_BUILT: bool = cfg!(feature = "meshcore-app");

const PUSHES: usize = 8;
/// BLE frames written and not answered yet, as upstream's 16. Apps send a
/// burst of commands on connect (`DEVICE_QUERY`, `APP_START`, battery,
/// custom vars, the version-gated getters, channels); a frame past the
/// queue is lost and the app waits for its answer.
const INCOMING: usize = 16;
const SENT: usize = 8;
/// Upstream `ADVERT_PATH_TABLE_SIZE`.
const ADVERT_PATHS: usize = 16;
/// Upstream `MAX_PATH_SIZE`.
const MAX_PATH_SIZE: usize = 64;
/// ADVERTs kept for `EXPORT_CONTACT` and `SHARE_CONTACT`: one per contact.
const STORED_ADVERTS: usize = oximesh_meshcore::companion::CONTACTS_MAX;
/// Key, timestamp, signature and up to 32 bytes of app data.
const ADVERT_PAYLOAD_MAX: usize = 32 + 4 + 64 + 32;
/// Upstream `DIRECT_SEND_PERHOP_FACTOR` and `DIRECT_SEND_PERHOP_EXTRA_MILLIS`.
const DIRECT_PERHOP_FACTOR: u32 = 6;
const DIRECT_PERHOP_EXTRA_MS: u32 = 250;

/// Upstream `SEND_TIMEOUT_BASE_MILLIS` and `FLOOD_SEND_TIMEOUT_FACTOR`.
const TIMEOUT_BASE_MS: u32 = 500;
const FLOOD_TIMEOUT_FACTOR: u32 = 16;

#[derive(Clone, Copy, Default)]
struct Sent {
    ack: u32,
    at_ms: u32,
    used: bool,
}

/// Upstream `AdvertPath`: how an ADVERT reached us (the name is left out;
/// `GET_ADVERT_PATH` does not send it).
#[derive(Clone, Copy)]
struct AdvertPath {
    key_prefix: [u8; 7],
    received: u32,
    path_len: u8,
    path_bytes: u8,
    path: [u8; MAX_PATH_SIZE],
}

const NO_ADVERT_PATH: AdvertPath = AdvertPath {
    key_prefix: [0; 7],
    received: 0,
    path_len: 0,
    path_bytes: 0,
    path: [0; MAX_PATH_SIZE],
};

/// A contact's last ADVERT payload (key first), as upstream keeps a blob
/// per contact.
struct StoredAdvert {
    payload: [u8; ADVERT_PAYLOAD_MAX],
    len: u8,
    stamp: u32,
}

/// Repeaters and room servers: login, requests, keep-alive sessions
/// (feature `mcapp-full`).
#[cfg(feature = "mcapp-full")]
mod servers;

struct Live {
    channels: Channels,
    queue: OfflineQueue<{ queue::DEFAULT_SIZE }>,
    pushes: heapless::Deque<Frame, PUSHES>,
    /// The BLE app's frames waiting for an answer (here on the heap, not in
    /// the transports' statics: nRF statics come out of the stack).
    /// Grown on the heap as frames come (up to [`INCOMING`]), so building
    /// `Live` on the stack does not carry 16 frames.
    incoming: alloc::collections::VecDeque<Frame>,
    /// Apps connected now (pushes are only made for them).
    sessions: u8,
    /// Upstream `app_target_ver`.
    app_version: u8,
    sent: [Sent; SENT],
    /// Data between `SIGN_START` and `SIGN_FINISH` (upstream mallocs it
    /// the same way; `None` before a start or when the heap had no room).
    sign: Option<alloc::vec::Vec<u8>>,
    advert_paths: [AdvertPath; ADVERT_PATHS],
    /// RSSI (dBm) and SNR (quarter dB) of the last MeshCore frame heard.
    last_signal: (i8, i8),
    /// The latest ADVERTs, grown on the heap as they come.
    adverts: alloc::vec::Vec<StoredAdvert>,
    advert_clock: u32,
    /// `SET_ADVERT_LATLON` (1e-6 degrees).
    position: Option<(i32, i32)>,
    settings: Settings,
    /// `SET_FLOOD_SCOPE_KEY`: the scope of the app's own floods, until
    /// reboot (upstream keeps it in RAM too).
    scope: repeater::OwnScope,
    /// The last RAW_CUSTOM payload pushed (upstream `wasSeen`).
    last_raw: u32,
    /// Contacts' learned paths (Jenny, 2026-12-11: used for the app's
    /// requests only; texts keep flooding), grown on the heap as they come.
    routes: alloc::vec::Vec<Route>,
    #[cfg(feature = "mcapp-full")]
    pending: servers::Pending,
    #[cfg(feature = "mcapp-full")]
    connections: heapless::Vec<servers::Connection, { servers::CONNECTIONS }>,
}

/// A contact's path, from a PATH it sent (upstream `ContactInfo.out_path`).
#[derive(Clone)]
struct Route {
    key: [u8; 32],
    path_len: u8,
    path: heapless::Vec<u8, { oximesh_meshcore::MAX_PATH_BYTES }>,
}

/// Paths kept (contacts in RAM, plus some for contacts on external flash).
const ROUTES: usize = 64;

impl Live {
    fn new() -> Self {
        Self {
            channels: Channels::new(),
            queue: OfflineQueue::new(),
            pushes: heapless::Deque::new(),
            incoming: alloc::collections::VecDeque::new(),
            sessions: 0,
            app_version: 0,
            sent: [Sent::default(); SENT],
            sign: None,
            advert_paths: [NO_ADVERT_PATH; ADVERT_PATHS],
            last_signal: (0, 0),
            adverts: alloc::vec::Vec::new(),
            advert_clock: 0,
            position: None,
            settings: Settings::DEFAULT,
            scope: repeater::OwnScope::Home,
            last_raw: 0,
            routes: alloc::vec::Vec::new(),
            #[cfg(feature = "mcapp-full")]
            pending: servers::Pending::default(),
            #[cfg(feature = "mcapp-full")]
            connections: heapless::Vec::new(),
        }
    }

    /// Keeps `payload` as the ADVERT of its key; a full store gives up its
    /// oldest one.
    fn store_advert(&mut self, payload: &[u8]) {
        if payload.len() < 32 || payload.len() > ADVERT_PAYLOAD_MAX {
            return;
        }
        self.advert_clock = self.advert_clock.wrapping_add(1);
        let found = self
            .adverts
            .iter()
            .position(|stored| stored.payload[..32] == payload[..32]);
        let index = match found {
            Some(index) => index,
            None if self.adverts.len() < STORED_ADVERTS => {
                if self.adverts.try_reserve(1).is_err() {
                    return;
                }
                self.adverts.push(StoredAdvert {
                    payload: [0; ADVERT_PAYLOAD_MAX],
                    len: 0,
                    stamp: 0,
                });
                self.adverts.len() - 1
            }
            None => match (0..self.adverts.len()).min_by_key(|&i| self.adverts[i].stamp) {
                Some(index) => index,
                None => return,
            },
        };
        let stored = &mut self.adverts[index];
        stored.payload[..payload.len()].copy_from_slice(payload);
        stored.len = payload.len() as u8;
        stored.stamp = self.advert_clock;
    }

    fn advert_of(&self, key: &[u8; 32]) -> Option<&[u8]> {
        self.adverts
            .iter()
            .find(|stored| stored.payload[..32] == key[..])
            .map(|stored| &stored.payload[..usize::from(stored.len)])
    }

    /// Upstream `onDiscoveredContact`: the entry for this key, or the
    /// oldest one, takes the new path.
    fn note_advert_path(&mut self, key: &[u8; 32], received: u32, path_len: u8, path: &[u8]) {
        let mut slot = 0;
        let mut oldest = u32::MAX;
        for (i, entry) in self.advert_paths.iter().enumerate() {
            if entry.key_prefix == key[..7] {
                slot = i;
                break;
            }
            if entry.received < oldest {
                oldest = entry.received;
                slot = i;
            }
        }
        let entry = &mut self.advert_paths[slot];
        entry.key_prefix.copy_from_slice(&key[..7]);
        entry.received = received;
        entry.path_len = path_len;
        let n = path.len().min(MAX_PATH_SIZE);
        entry.path[..n].copy_from_slice(&path[..n]);
        entry.path_bytes = n as u8;
    }

    fn push(&mut self, frame: Frame) {
        if self.sessions == 0 {
            return;
        }
        if self.pushes.is_full() {
            self.pushes.pop_front();
        }
        let _ = self.pushes.push_back(frame);
        for ready in &PUSH_READY {
            ready.signal(());
        }
    }
}

/// Who waits for the app's pushes. Each transport has its own signal: an
/// embassy `Signal` wakes one waiter, and two would wake each other.
#[derive(Clone, Copy, Debug)]
pub enum PushWaiter {
    /// The BLE link (Nordic UART / MeshCore service).
    Ble = 0,
    /// TCP port 5000.
    Tcp = 1,
}

/// Raised whenever a push is queued, so the transports sleep until there
/// is one instead of polling.
static PUSH_READY: [embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
>; 2] = [
    embassy_sync::signal::Signal::new(),
    embassy_sync::signal::Signal::new(),
];

/// Waits until a push may be waiting ([`take_push`] may still find none:
/// another transport can have taken it).
pub async fn push_ready(waiter: PushWaiter) {
    PUSH_READY[waiter as usize].wait().await;
}

static LIVE: Mutex<RefCell<Option<&'static mut Live>>> = Mutex::new(RefCell::new(None));

/// Runs `f` on the state, made on first use (in PSRAM where there is some).
fn with<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        let live = live.get_or_insert_with(place_live);
        f(live)
    })
}

/// Boot: the app's channel list.
pub fn load(files: &mut dyn Files) {
    if !crate::jencore::BUILT {
        return;
    }
    let mut saved = [0u8; channels::SAVED_LEN];
    if let Some(len) = files.read(CHANNELS_FILE, &mut saved) {
        match Channels::decode(&saved[..len]) {
            Some(channels) => with(|live| live.channels = channels),
            None => state::log(format_args!("meshcore app: {CHANNELS_FILE} not understood")),
        }
    }
    let mut position = [0u8; 12];
    if let Some(12) = files.read(POSITION_FILE, &mut position) {
        if position[..4] == POSITION_MAGIC[..] {
            let lat = i32::from_le_bytes([position[4], position[5], position[6], position[7]]);
            let lon = i32::from_le_bytes([position[8], position[9], position[10], position[11]]);
            with(|live| live.position = Some((lat, lon)));
        }
    }
    let mut settings = [0u8; 10];
    if let Some(len) = files.read(SETTINGS_FILE, &mut settings) {
        match Settings::decode(&settings[..len]) {
            Some(settings) => with(|live| live.settings = settings),
            None => state::log(format_args!("meshcore app: {SETTINGS_FILE} not understood")),
        }
    }
    apply_settings();
}

/// Hands the auto-add rules to OxiCore's contacts.
fn apply_settings() {
    let auto_add = with(|live| live.settings.auto_add());
    crate::jc_companion::with_companion(|companion| companion.auto_add = auto_add);
}

/// The node's position for the app (1e-6 degrees): the one the app set,
/// else the node's own.
fn our_position() -> Option<(i32, i32)> {
    with(|live| live.position).or_else(|| {
        state::last_position().map(|position| {
            (
                position.latitude_i().copied().unwrap_or(0) / 10,
                position.longitude_i().copied().unwrap_or(0) / 10,
            )
        })
    })
}

/// The position our ADVERTs carry. Opt-in and manual only (Jenny,
/// 2026-12-02): the app's advert location policy must share it (off by
/// default), and only a position entered with `SET_ADVERT_LATLON` goes
/// out. Never the node's own position: it may come from the GPS.
pub fn advert_position() -> Option<(i32, i32)> {
    if !crate::jencore::BUILT {
        return None;
    }
    with(|live| {
        if live.settings.advert_location == 0 {
            return None;
        }
        live.position.filter(|&(lat, lon)| lat != 0 || lon != 0)
    })
}

/// Writes the app's channel list, the position it set and its settings.
pub fn save(files: &mut dyn Files) -> bool {
    let (saved, position, settings) =
        with(|live| (live.channels.encode(), live.position, live.settings));
    let mut ok = files.write(CHANNELS_FILE, &saved);
    if settings != Settings::DEFAULT || files.size(SETTINGS_FILE).is_some() {
        ok &= files.write(SETTINGS_FILE, &settings.encode());
    }
    if let Some((lat, lon)) = position {
        let mut image = [0u8; 12];
        image[..4].copy_from_slice(POSITION_MAGIC);
        image[4..8].copy_from_slice(&lat.to_le_bytes());
        image[8..12].copy_from_slice(&lon.to_le_bytes());
        ok &= files.write(POSITION_FILE, &image);
    }
    ok
}

/// Copies the kept ADVERT payload of `key` into `out`: its length, 0 for
/// none (for the contacts file).
pub fn copy_advert(key: &[u8; 32], out: &mut [u8]) -> usize {
    if !crate::jencore::BUILT {
        return 0;
    }
    with(|live| match live.advert_of(key) {
        Some(payload) if payload.len() <= out.len() => {
            out[..payload.len()].copy_from_slice(payload);
            payload.len()
        }
        _ => 0,
    })
}

/// An ADVERT payload from the contacts file, kept again.
pub fn restore_advert(payload: &[u8]) {
    if crate::jencore::BUILT {
        with(|live| live.store_advert(payload));
    }
}

/// The kept ADVERTs, order independent (part of the contacts file's).
pub fn adverts_fingerprint() -> u32 {
    if !crate::jencore::BUILT {
        return 0;
    }
    with(|live| {
        live.adverts.iter().fold(0u32, |sum, stored| {
            let hash = stored.payload[..usize::from(stored.len)]
                .iter()
                .fold(2_166_136_261u32, |h, &b| {
                    (h ^ u32::from(b)).wrapping_mul(16_777_619)
                });
            sum.wrapping_add(hash)
        })
    })
}

/// The app's channels as (slot | [`APP_CHANNEL`], secret), for OxiCore's
/// channel-text decoder.
pub fn channel_secrets() -> heapless::Vec<(u8, [u8; 16]), { channels::SLOTS }> {
    if !crate::jencore::BUILT {
        return heapless::Vec::new();
    }
    with(|live| {
        live.channels
            .secrets()
            .map(|(index, secret)| (index | APP_CHANNEL, *secret))
            .collect()
    })
}

/// Upstream `onContactPathUpdated`: a contact sent its path; kept, its
/// record marked changed, and `PATH_UPDATED` pushed.
pub fn learn_path(learned: &companion::LearnedPath) {
    set_route(&learned.key, learned.path_len, &learned.path);
    let now = state::epoch_now().unwrap_or(0);
    crate::jc_companion::with_companion(|companion| {
        if let Some(contact) = companion.contacts.by_key_mut(&learned.key) {
            contact.lastmod = now;
        }
    });
    with(|live| live.push(reply::push_path_updated(&learned.key)));
}

/// Keeps `key`'s path (the oldest goes when the table is full).
fn set_route(key: &[u8; 32], path_len: u8, path: &[u8]) {
    let Ok(path) = heapless::Vec::from_slice(path) else {
        return;
    };
    with(|live| {
        live.routes.retain(|route| &route.key != key);
        if live.routes.len() >= ROUTES {
            live.routes.remove(0);
        }
        live.routes.push(Route {
            key: *key,
            path_len,
            path,
        });
    });
}

/// Forgets `key`'s path (`RESET_PATH`, a removed contact). True when there
/// was one.
fn forget_route(key: &[u8; 32]) -> bool {
    with(|live| {
        let before = live.routes.len();
        live.routes.retain(|route| &route.key != key);
        live.routes.len() != before
    })
}

/// `key`'s path: its length byte and hashes.
fn route_of(
    key: &[u8; 32],
) -> Option<(u8, heapless::Vec<u8, { oximesh_meshcore::MAX_PATH_BYTES }>)> {
    with(|live| {
        live.routes
            .iter()
            .find(|route| &route.key == key)
            .map(|route| (route.path_len, route.path.clone()))
    })
}

/// The contacts file's path of `key` into `out`: its length byte, `0xFF`
/// for none.
pub fn copy_route(key: &[u8; 32], out: &mut [u8]) -> u8 {
    match route_of(key) {
        Some((path_len, path)) if path.len() <= out.len() => {
            out[..path.len()].copy_from_slice(&path);
            path_len
        }
        _ => OUT_PATH_UNKNOWN,
    }
}

/// A path read back from the contacts file.
pub fn restore_route(key: &[u8; 32], path_len: u8, path: &[u8]) {
    set_route(key, path_len, path);
}

/// What the learned paths are, to tell when the contacts file needs a
/// write.
pub fn routes_fingerprint() -> u32 {
    with(|live| {
        live.routes.iter().fold(0u32, |sum, route| {
            let hash = route
                .key
                .iter()
                .chain(&[route.path_len])
                .chain(route.path.iter())
                .fold(2_166_136_261u32, |h, &b| {
                    (h ^ u32::from(b)).wrapping_mul(16_777_619)
                });
            sum.wrapping_add(hash)
        })
    })
}

/// An app connected.
pub fn session_started() {
    with(|live| {
        live.sessions = live.sessions.saturating_add(1);
        live.app_version = 0;
    });
}

/// An app went away.
pub fn session_ended() {
    with(|live| {
        live.sessions = live.sessions.saturating_sub(1);
        if live.sessions == 0 {
            live.pushes.clear();
        }
    });
}

/// The MeshCore app on one BLE connection's Nordic UART service: the first
/// write says whether it is the app (RNode hosts use the same service; RNode
/// over BLE is not in OxiMesh yet, so their writes are ignored), and frames
/// wait here until the transport answers them with [`Answer`].
#[derive(Default)]
pub struct UartLink {
    active: bool,
}

impl UartLink {
    /// A write to the RX characteristic: one frame.
    pub fn write(&mut self, data: &[u8]) {
        use protocol::transport::{on_nordic_uart, Client};
        let Some(&first) = data.first() else {
            return;
        };
        if !self.active {
            if on_nordic_uart(first) != Some(Client::MeshCore) {
                state::log(format_args!("ble: Nordic UART frame {first:#04x} ignored"));
                return;
            }
            self.active = true;
            session_started();
            state::log(format_args!("ble: MeshCore app"));
        }
        // Too long: dropped, as upstream's onWrite, not cut into a different
        // command (review H-17b).
        let Ok(frame) = Frame::from_slice(data) else {
            state::log(format_args!(
                "ble: MeshCore app frame too big, len={}",
                data.len()
            ));
            return;
        };
        let queued = with(|live| {
            if live.incoming.len() >= INCOMING || live.incoming.try_reserve(1).is_err() {
                return false;
            }
            live.incoming.push_back(frame);
            true
        });
        if !queued {
            state::log(format_args!("ble: MeshCore app frame dropped (busy)"));
        }
    }

    /// The app is on this connection.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The next frame to answer.
    pub fn take(&mut self) -> Option<Frame> {
        if !self.active {
            return None;
        }
        with(|live| live.incoming.pop_front())
    }

    /// The connection ended.
    pub fn close(&mut self) {
        if self.active {
            self.active = false;
            with(|live| {
                live.incoming.clear();
                live.incoming.shrink_to_fit();
            });
            session_ended();
        }
    }
}

/// The next frame to push to the connected app.
pub fn take_push() -> Option<Frame> {
    critical_section::with(|cs| {
        LIVE.borrow(cs)
            .borrow_mut()
            .as_mut()
            .and_then(|live| live.pushes.pop_front())
    })
}

fn received(frame: &[u8], signal: &Signal, timestamp: u32) -> Received {
    let path_len = match FrameInfo::parse(frame) {
        Some(info)
            if matches!(
                info.route_type,
                RouteType::Flood | RouteType::TransportFlood
            ) =>
        {
            ((info.path_hash_size.saturating_sub(1)) << 6) | info.path_hash_count
        }
        _ => OUT_PATH_UNKNOWN,
    };
    Received {
        snr_q4: (signal.snr * 4.0) as i8,
        path_len,
        timestamp,
    }
}

/// Every MeshCore packet the radio hears, raw, for the connected app's RX
/// log (upstream `logRxRaw`, before any filtering).
///
/// Dropped rather than queued when the push queue is full, so a burst of
/// packets never pushes out a waiting message or a delivery confirmation.
pub fn log_rx(frame: &[u8], snr: f32, rssi: i32) {
    let snr_q4 = (snr * 4.0).clamp(-128.0, 127.0) as i8;
    let rssi = rssi.clamp(-128, 127) as i8;
    with(|live| {
        live.last_signal = (rssi, snr_q4);
        if live.sessions == 0 || live.pushes.is_full() {
            return;
        }
        if let Some(push) = reply::push_log_rx(snr_q4, rssi, frame) {
            live.push(push);
        }
    });
}

/// What a received OxiCore event means for the app. `jc_key` is the key of
/// the `JC:` channel a channel text came in on. True when the event is the
/// app's alone and must not reach the Meshtastic bridge.
pub fn observe(event: &Event, frame: &[u8], signal: &Signal, jc_key: Option<&[u8]>) -> bool {
    if let (Event::Node { key, .. }, Some(info)) = (event, FrameInfo::parse(frame)) {
        let bytes = usize::from(info.path_hash_count) * usize::from(info.path_hash_size);
        let path = &frame[info.header_len - bytes..info.header_len];
        let path_len = frame[info.header_len - bytes - 1];
        let now = state::epoch_now().unwrap_or(0);
        let payload = &frame[info.header_len..];
        with(|live| {
            live.note_advert_path(key, now, path_len, path);
            live.store_advert(payload);
        });
    }
    match event {
        Event::GroupText {
            channel,
            sender,
            text,
            timestamp,
            ..
        } => {
            let app_only = channel & APP_CHANNEL != 0;
            let received = received(frame, signal, *timestamp);
            // Upstream hands the app the text as it came: "name: text".
            let mut full: heapless::Vec<u8, { companion::MAX_TEXT_LEN + 2 }> = heapless::Vec::new();
            if let Some(sender) = sender {
                let _ = full.extend_from_slice(sender.as_bytes());
                let _ = full.extend_from_slice(b": ");
            }
            let room = full.capacity() - full.len();
            let _ = full.extend_from_slice(&text.as_bytes()[..text.len().min(room)]);
            with(|live| {
                let index = if app_only {
                    Some(channel & !APP_CHANNEL)
                } else {
                    jc_key.and_then(|key| live.channels.index_of(key))
                };
                if let Some(index) = index {
                    let message = reply::channel_message(live.app_version, index, received, &full);
                    queue_message(live, message);
                }
            });
            app_only
        }
        Event::DirectText {
            key,
            text,
            timestamp,
            txt_type,
            author,
            ack,
            ..
        } => {
            let received = received(frame, signal, *timestamp);
            let mut prefix = [0u8; 6];
            prefix.copy_from_slice(&key[..6]);
            #[cfg(feature = "mcapp-full")]
            servers::mark_active(key);
            let extra: &[u8] = if *txt_type == companion::TXT_FLAGS_SIGNED {
                author
            } else {
                &[]
            };
            with(|live| {
                let message = reply::contact_message(
                    live.app_version,
                    &prefix,
                    *txt_type,
                    received,
                    extra,
                    text.as_bytes(),
                );
                queue_message(live, message);
            });
            // Room posts and CLI replies are the MeshCore app's only (Jenny,
            // 2026-12-11); a post's ACK leaves from here then.
            if *txt_type == companion::TXT_FLAGS_PLAIN {
                return false;
            }
            if let Some(ack) = ack {
                crate::jencore::queue_own(ack);
            }
            true
        }
        Event::Node {
            key,
            name,
            kind,
            new_contact,
            kept,
            position,
            advert_timestamp,
            ..
        } => {
            let now = state::epoch_now().unwrap_or(0);
            if matches!(kept, companion::Kept::NotAdded | companion::Kept::Full) {
                // Upstream: a node not added is still shown as new (the app
                // can add it), then CONTACTS_FULL when that was why.
                let mut record = ContactRecord::new(*key, name.as_str());
                record.kind = *kind;
                record.last_advert = *advert_timestamp;
                if let Some((lat, lon)) = position {
                    record.lat = *lat;
                    record.lon = *lon;
                }
                record.lastmod = now;
                with(|live| {
                    live.push(reply::contact(code::PUSH_CODE_NEW_ADVERT, &record));
                    if *kept == companion::Kept::Full {
                        live.push(reply::push_contacts_full());
                    }
                });
                return false;
            }
            if let companion::Kept::Replaced(old) = kept {
                with(|live| live.push(reply::push_contact_deleted(old)));
            }
            let record = crate::jc_companion::with_companion(|companion| {
                let contact = companion.contacts.by_key_mut(key)?;
                contact.lastmod = now;
                Some(record_of(contact))
            });
            if let Some(record) = record {
                let push = if *new_contact {
                    reply::contact(code::PUSH_CODE_NEW_ADVERT, &record)
                } else {
                    reply::push_advert(key)
                };
                with(|live| live.push(push));
            }
            false
        }
        Event::Delivery { .. } => takes_delivery(event),
    }
}

fn queue_message(live: &mut Live, message: Frame) {
    if !live.queue.push(message) {
        state::log(format_args!("meshcore app: queue full, message dropped"));
        return;
    }
    live.push(reply::push_message_waiting());
}

/// A delivery report for a text the app sent: `SEND_CONFIRMED` when it was
/// acknowledged. True when it was the app's (the bridge must not see it).
pub fn takes_delivery(event: &Event) -> bool {
    let Event::Delivery { packet_id, ok, .. } = event else {
        return false;
    };
    let now = state::now_ms();
    with(|live| {
        let Some(sent) = live
            .sent
            .iter_mut()
            .find(|sent| sent.used && sent.ack == *packet_id)
        else {
            return false;
        };
        sent.used = false;
        let round_trip = now.wrapping_sub(sent.at_ms);
        if *ok {
            live.push(reply::push_send_confirmed(*packet_id, round_trip));
        }
        true
    })
}

fn record_of(contact: &companion::Contact) -> ContactRecord {
    let mut record = ContactRecord::new(contact.public_key, contact.name.as_str());
    record.kind = contact.kind;
    if let Some((path_len, path)) = route_of(&contact.public_key) {
        record.out_path_len = path_len;
        record.out_path[..path.len()].copy_from_slice(&path);
    }
    record.flags = contact.app_flags;
    record.last_advert = contact.last_advert;
    if let Some((lat, lon)) = contact.position {
        record.lat = lat;
        record.lon = lon;
    }
    record.lastmod = contact.lastmod;
    record
}

/// One contact frame of a `GET_CONTACTS` listing: the `index`th contact
/// changed after `since`, with its `lastmod`; `None` past the end.
pub fn contact_frame(index: usize, since: u32) -> Option<(Frame, u32)> {
    crate::jc_companion::with_companion(|companion| {
        let contact = companion
            .contacts
            .iter()
            .filter(|contact| contact.lastmod > since || since == 0)
            .nth(index)?;
        Some((
            reply::contact(code::RESP_CODE_CONTACT, &record_of(contact)),
            contact.lastmod,
        ))
    })
}

/// `SET_DEFAULT_FLOOD_SCOPE` (Jenny, 2026-12-02): the scope is OxiCore's
/// home region. A region in the list becomes home; a new one is added (up
/// to OxiCore's limit) and becomes home. Only hashtag regions exist in
/// OxiCore, so the key must be `#name`'s. Clearing is refused: with regions
/// OxiCore always scopes its floods (`/nexus JC REGION OFF` removes them).
/// As `JC REGION`, the change is live at once and kept by `/nexus SAVE`.
fn set_flood_scope(scope: Option<(&[u8], [u8; 16])>) -> Frame {
    use oximesh_meshcore::repeater::Regions;
    let Some((name, key)) = scope else {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    };
    let Ok(name) = core::str::from_utf8(name) else {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    };
    if Regions::key_for(name) != Some(key) {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    state::with_nexus_vault(|vault| {
        let mut regions = oximesh_nexus::jencore::regions(vault);
        if !regions.contains(name) && !regions.add(name) {
            return reply::err(code::ERR_CODE_TABLE_FULL);
        }
        regions.set_home(name);
        oximesh_nexus::jencore::set_regions(vault, &regions);
        reply::ok()
    })
}

/// What a command produced.
pub struct Reply {
    /// The answer.
    pub frame: Frame,
    /// A contact listing follows: send [`contact_frame`]s from 0 with this
    /// `since`, then `END_OF_CONTACTS`.
    pub contacts_since: Option<u32>,
}

/// Every frame one command produces, in order: the answer, then any contact
/// listing and its `END_OF_CONTACTS`. Transports that send frame by frame
/// (TCP, BLE notifications) call [`Answer::next`] until `None`.
pub struct Answer {
    first: Option<Frame>,
    listing: Option<Listing>,
}

struct Listing {
    since: u32,
    index: usize,
    newest: u32,
    /// After RAM: the external flash's files, one at a time.
    #[cfg(feature = "ext-contacts")]
    shard: usize,
    #[cfg(feature = "ext-contacts")]
    from_flash: alloc::vec::Vec<crate::ext_contacts::Record>,
}

impl Answer {
    /// Answers one frame from the app.
    pub fn to(frame: &[u8]) -> Self {
        let reply = handle(frame);
        Self {
            first: Some(reply.frame),
            listing: reply.contacts_since.map(|since| Listing {
                since,
                index: 0,
                newest: 0,
                #[cfg(feature = "ext-contacts")]
                shard: 0,
                #[cfg(feature = "ext-contacts")]
                from_flash: alloc::vec::Vec::new(),
            }),
        }
    }

    /// The next frame to send.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<Frame> {
        if let Some(first) = self.first.take() {
            return Some(first);
        }
        let listing = self.listing.as_mut()?;
        if let Some((contact, lastmod)) = contact_frame(listing.index, listing.since) {
            listing.index += 1;
            listing.newest = listing.newest.max(lastmod);
            return Some(contact);
        }
        // Then the contacts on the external flash, a file at a time.
        #[cfg(feature = "ext-contacts")]
        if let Some(frame) = next_from_flash(listing) {
            return Some(frame);
        }
        let newest = listing.newest;
        self.listing = None;
        Some(reply::end_of_contacts(newest))
    }
}

/// The next contact of a listing from the external flash, loading its
/// files one at a time; `None` past the last.
#[cfg(feature = "ext-contacts")]
#[inline(never)]
fn next_from_flash(listing: &mut Listing) -> Option<Frame> {
    loop {
        if let Some(record) = listing.from_flash.pop() {
            let Some((contact, _)) = crate::ext_contacts::decode(&record[..]) else {
                continue;
            };
            listing.newest = listing.newest.max(contact.lastmod);
            return Some(reply::contact(
                code::RESP_CODE_CONTACT,
                &record_of(&contact),
            ));
        }
        if listing.shard >= 16 || !crate::ext_contacts::active() {
            return None;
        }
        listing.from_flash = crate::ext_contacts::shard_contacts(listing.shard, listing.since);
        listing.shard += 1;
    }
}

impl From<Frame> for Reply {
    fn from(frame: Frame) -> Self {
        Self {
            frame,
            contacts_since: None,
        }
    }
}

/// Upstream `Dispatcher::_err_flags` (`ERR_EVENT_*`), reported in the core
/// stats and never cleared, as upstream (only a restart clears them).
static ERROR_FLAGS: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
/// `ERR_EVENT_FULL`: the TX queue dropped a frame.
pub const ERR_EVENT_FULL: u16 = 1 << 0;
/// `ERR_EVENT_STARTRX_TIMEOUT`: the radio did not go back to receiving.
/// (`ERR_EVENT_CAD_TIMEOUT`, bit 1, never happens: OxiMesh retries channel
/// access instead of giving up after a deadline.)
pub const ERR_EVENT_STARTRX_TIMEOUT: u16 = 1 << 2;

/// Records an upstream error event for the core stats.
pub fn note_error(flag: u16) {
    ERROR_FLAGS.fetch_or(flag, core::sync::atomic::Ordering::Relaxed);
}

/// Answers one frame from the app.
pub fn handle(frame: &[u8]) -> Reply {
    if !crate::jencore::enabled() {
        return reply::err(code::ERR_CODE_BAD_STATE).into();
    }
    match command::parse(frame) {
        Command::DeviceQuery { app_version } => {
            with(|live| live.app_version = app_version);
            device_info().into()
        }
        Command::AppStart => self_info().into(),
        Command::GetTime => reply::current_time(state::epoch_now().unwrap_or(0)).into(),
        Command::SetTime(seconds) => {
            // Upstream: only forward.
            if seconds >= state::epoch_now().unwrap_or(0) {
                state::set_wall_clock(state::ClockQuality::Ntp, seconds, true);
                reply::ok().into()
            } else {
                reply::err(code::ERR_CODE_ILLEGAL_ARG).into()
            }
        }
        Command::GetContacts { since } => {
            let total = crate::jc_companion::contact_count();
            Reply {
                frame: reply::contacts_start(total),
                contacts_since: Some(since),
            }
        }
        Command::GetContact(key) => crate::jc_companion::with_companion(|companion| {
            companion
                .contacts
                .by_key(&key)
                .map(|contact| reply::contact(code::RESP_CODE_CONTACT, &record_of(contact)))
        })
        .or_else(|| {
            crate::ext_contacts::get(&key)
                .map(|(contact, _)| reply::contact(code::RESP_CODE_CONTACT, &record_of(&contact)))
        })
        .unwrap_or_else(|| reply::err(code::ERR_CODE_NOT_FOUND))
        .into(),
        Command::AddUpdateContact { contact, lastmod } => {
            crate::ext_contacts::promote_key(&contact.public_key);
            let now = lastmod.unwrap_or_else(|| state::epoch_now().unwrap_or(0));
            let overwrite = with(|live| live.settings.auto_add().overwrite_oldest());
            // Upstream `addContact`: a full list takes it only in place of
            // its oldest non-favourite, and only with overwrite on.
            let added = crate::jc_companion::with_companion(|companion| {
                let added = companion.contacts.try_add(
                    &contact.public_key,
                    contact.name.as_str(),
                    overwrite,
                )?;
                if let Some(stored) = companion.contacts.by_key_mut(&contact.public_key) {
                    stored.app_flags = contact.flags;
                    stored.last_advert = contact.last_advert;
                    stored.position = (contact.lat != 0 || contact.lon != 0)
                        .then_some((contact.lat, contact.lon));
                    stored.lastmod = now;
                    stored.kind = contact.kind;
                }
                Some(added.1)
            });
            if added.is_some() {
                if contact.out_path_len == OUT_PATH_UNKNOWN
                    || !companion::valid_path_len(contact.out_path_len)
                {
                    forget_route(&contact.public_key);
                } else {
                    let n = companion::path_bytes(contact.out_path_len);
                    set_route(
                        &contact.public_key,
                        contact.out_path_len,
                        &contact.out_path[..n],
                    );
                }
            }
            match added {
                None => reply::err(code::ERR_CODE_TABLE_FULL).into(),
                Some(replaced) => {
                    if let Some(old) = replaced {
                        with(|live| live.push(reply::push_contact_deleted(&old)));
                    }
                    reply::ok().into()
                }
            }
        }
        Command::RemoveContact(key) => {
            forget_route(&key);
            if crate::jc_companion::with_companion(|companion| companion.contacts.remove(&key))
                || crate::ext_contacts::remove(&key)
            {
                reply::ok().into()
            } else {
                reply::err(code::ERR_CODE_NOT_FOUND).into()
            }
        }
        // The learned path goes; requests flood until a new one comes.
        Command::ResetPath(key) => {
            forget_route(&key);
            if crate::jc_companion::with_companion(|companion| {
                companion.contacts.by_key(&key).is_some()
            }) || crate::ext_contacts::holds(&key)
            {
                reply::ok().into()
            } else {
                reply::err(code::ERR_CODE_NOT_FOUND).into()
            }
        }
        Command::SendText {
            txt_type,
            attempt,
            timestamp,
            key_prefix,
            text,
        } => send_text(txt_type, attempt, timestamp, &key_prefix, text).into(),
        Command::SendChannelText {
            txt_type,
            channel,
            timestamp,
            text,
        } => send_channel_text(txt_type, channel, timestamp, text).into(),
        Command::SyncNextMessage => with(|live| live.queue.pop())
            .unwrap_or_else(reply::no_more_messages)
            .into(),
        Command::SendSelfAdvert { flood } => {
            if crate::jencore::advert_now(flood) {
                reply::ok().into()
            } else {
                reply::err(code::ERR_CODE_TABLE_FULL).into()
            }
        }
        Command::SetName(name) => set_name(name).into(),
        Command::SetRadio {
            freq_khz,
            bw_hz,
            sf,
            cr,
            repeat: _,
        } => set_radio(freq_khz, bw_hz, sf, cr).into(),
        Command::SetTxPower(dbm) => set_tx_power(dbm).into(),
        Command::ExportContact(None) => {
            let mut advert = [0u8; repeater::MAX_FRAME_LEN];
            match crate::jencore::self_advert(&mut advert) {
                Some(len) => reply::export_contact(&advert[..len]).into(),
                None => reply::err(code::ERR_CODE_TABLE_FULL).into(),
            }
        }
        // Upstream `CMD_IMPORT_PRIVATE_KEY` (ENABLE_PRIVATE_KEY_IMPORT): a
        // key `validatePrivateKey` refuses is ILLEGAL_ARG; contacts' secrets
        // are worked out again for the new key.
        Command::ImportPrivateKey(key) => {
            if crate::jencore::import_key(key) {
                reply::ok().into()
            } else {
                reply::err(code::ERR_CODE_ILLEGAL_ARG).into()
            }
        }
        Command::SendRawData(args) => send_raw_data(args).into(),
        Command::SendControlData(payload) => send_direct(0x0B, 0, &[], payload).into(),
        Command::SendRawPacket { packet, .. } => send_raw_packet(packet).into(),
        Command::SendChannelData(args) => send_channel_data(args).into(),
        Command::ExportPrivateKey => crate::jencore::peek(|repeater| {
            repeater
                .and_then(|repeater| repeater.identity.as_ref())
                .map(|identity| reply::private_key(&identity.private_key()))
        })
        .unwrap_or_else(|| reply::err(code::ERR_CODE_BAD_STATE))
        .into(),
        Command::Reboot => {
            state::log(format_args!("meshcore app: reboot"));
            crate::jc_companion::flush_if_dirty();
            state::request_reset(1);
            reply::ok().into()
        }
        Command::GetBatteryAndStorage => {
            // Upstream `getStorageUsedKb`/`getStorageTotalKb`: the settings
            // filesystem, as last measured by the storage task.
            let millivolts = state::device_telemetry().voltage_mv.unwrap_or(0);
            let (used, total) = state::storage_usage();
            reply::battery_and_storage(
                millivolts.min(u32::from(u16::MAX)) as u16,
                used / 1024,
                total / 1024,
            )
            .into()
        }
        Command::GetChannel(index) => with(|live| {
            live.channels
                .get(index)
                .map(|channel| reply::channel_info(index, &channel.name, &channel.secret))
        })
        .unwrap_or_else(|| reply::err(code::ERR_CODE_NOT_FOUND))
        .into(),
        Command::SetChannel {
            index,
            name,
            secret,
        } => {
            if with(|live| live.channels.set(index, name, secret)) {
                state::request_save(state::SaveRequest::MeshCoreAppChannels);
                reply::ok().into()
            } else {
                reply::err(code::ERR_CODE_NOT_FOUND).into()
            }
        }
        // No sensor settings.
        Command::GetCustomVars => reply::custom_vars("").into(),
        // Stored as the app sent them and applied to every kind of node.
        Command::GetAutoAddConfig => with(|live| {
            reply::autoadd_config(live.settings.autoadd, live.settings.autoadd_max_hops)
        })
        .into(),
        Command::SetAutoAdd { flags, max_hops } => {
            with(|live| {
                live.settings.autoadd = flags;
                if let Some(hops) = max_hops {
                    live.settings.autoadd_max_hops = hops.min(64);
                }
            });
            apply_settings();
            state::request_save(state::SaveRequest::MeshCoreAppChannels);
            reply::ok().into()
        }
        Command::SetOtherParams {
            manual_add,
            telemetry,
            advert_location,
            multi_acks,
        } => {
            with(|live| {
                let settings = &mut live.settings;
                settings.manual_add = manual_add;
                if let Some(telemetry) = telemetry {
                    settings.telemetry = telemetry & 0x3F;
                    if let Some(location) = advert_location {
                        settings.advert_location = location;
                        if let Some(acks) = multi_acks {
                            settings.multi_acks = acks;
                        }
                    }
                }
            });
            apply_settings();
            state::request_save(state::SaveRequest::MeshCoreAppChannels);
            reply::ok().into()
        }
        // Upstream's default table (the node does not repeat for the app).
        Command::GetAllowedRepeatFrequencies => reply::allowed_repeat_frequencies(&[
            (433_000, 433_000),
            (869_495, 869_495),
            (918_000, 918_000),
        ])
        .into(),
        // OxiCore's home region is upstream's default flood scope: our own
        // floods carry its transport code (same key derivation).
        Command::GetDefaultFloodScope => crate::jencore::with(|repeater| {
            let scope = repeater.regions.home_scope();
            reply::default_flood_scope(scope.as_ref().map(|(name, key)| (*name, key)))
        })
        .into(),
        Command::SetDefaultFloodScope(scope) => set_flood_scope(scope).into(),
        Command::ImportContact(advert) => import_contact(advert).into(),
        Command::SignStart => {
            with(|live| {
                live.sign = None;
                let mut buffer = alloc::vec::Vec::new();
                live.sign = buffer
                    .try_reserve_exact(code::MAX_SIGN_DATA_LEN as usize)
                    .is_ok()
                    .then_some(buffer);
            });
            reply::sign_start(code::MAX_SIGN_DATA_LEN).into()
        }
        Command::SignData(data) => with(|live| match live.sign.as_mut() {
            None => reply::err(code::ERR_CODE_BAD_STATE),
            Some(buffer) if buffer.len() + data.len() > code::MAX_SIGN_DATA_LEN as usize => {
                reply::err(code::ERR_CODE_TABLE_FULL)
            }
            Some(buffer) => {
                buffer.extend_from_slice(data);
                reply::ok()
            }
        })
        .into(),
        Command::SignFinish => {
            let Some(data) = with(|live| live.sign.take()) else {
                return reply::err(code::ERR_CODE_BAD_STATE).into();
            };
            // Signed outside the repeater's lock.
            crate::jencore::peek(|repeater| repeater.and_then(|repeater| repeater.identity.clone()))
                .map(|identity| reply::signature(&identity.sign(&data)))
                .unwrap_or_else(|| reply::err(code::ERR_CODE_BAD_STATE))
                .into()
        }
        Command::SendTrace {
            tag,
            auth,
            flags,
            path,
        } => send_trace(tag, auth, flags, path).into(),
        Command::GetAdvertPath(key) => with(|live| {
            live.advert_paths
                .iter()
                .find(|entry| entry.key_prefix == key[..7])
                .map(|entry| {
                    reply::advert_path(
                        entry.received,
                        entry.path_len,
                        &entry.path[..usize::from(entry.path_bytes)],
                    )
                })
        })
        .unwrap_or_else(|| reply::err(code::ERR_CODE_NOT_FOUND))
        .into(),
        Command::GetStats(kind) => stats(kind).into(),
        Command::ExportContact(Some(key)) => contact_advert(&key, false).into(),
        Command::ShareContact(key) => contact_advert(&key, true).into(),
        Command::SetPosition { lat, lon } => {
            if !(-90_000_000..=90_000_000).contains(&lat)
                || !(-180_000_000..=180_000_000).contains(&lon)
            {
                return reply::err(code::ERR_CODE_ILLEGAL_ARG).into();
            }
            with(|live| live.position = Some((lat, lon)));
            state::request_save(state::SaveRequest::MeshCoreAppChannels);
            reply::ok().into()
        }
        Command::SetDevicePin(pin) => set_device_pin(pin).into(),
        Command::SetPathHashMode(mode) => {
            if mode >= 3 {
                return reply::err(code::ERR_CODE_ILLEGAL_ARG).into();
            }
            state::with_nexus_vault(|vault| {
                oximesh_nexus::jencore::update(vault, |config| config.set_path_hash_size(mode + 1))
            });
            state::request_save(state::SaveRequest::Nexus);
            reply::ok().into()
        }
        // OxiCore's relay timing is ZephCore's adaptive one: there is no
        // upstream rx delay or airtime factor to read or set yet.
        Command::SetTuning | Command::GetTuning => {
            state::log(format_args!(
                "meshcore app: tuning params: the ZephCore relay timing is not configurable yet"
            ));
            reply::err(code::ERR_CODE_UNSUPPORTED_CMD).into()
        }
        Command::RunCli(line) => run_cli(line).into(),
        #[cfg(feature = "mcapp-full")]
        command @ (Command::SendLogin { .. }
        | Command::SendAnonRequest { .. }
        | Command::SendStatusRequest(_)
        | Command::SendTelemetryRequest(_)
        | Command::SendBinaryRequest { .. }
        | Command::SendPathDiscovery(_)
        | Command::HasConnection(_)
        | Command::Logout(_)) => servers::handle(command).into(),
        // Built without the server commands (no `mcapp-full`).
        #[cfg(not(feature = "mcapp-full"))]
        Command::SendLogin { .. }
        | Command::SendAnonRequest { .. }
        | Command::SendStatusRequest(_)
        | Command::SendTelemetryRequest(_)
        | Command::SendBinaryRequest { .. }
        | Command::SendPathDiscovery(_)
        | Command::HasConnection(_)
        | Command::Logout(_) => reply::err(code::ERR_CODE_UNSUPPORTED_CMD).into(),
        Command::SetFloodScope(scope) => {
            let scope = match scope {
                command::FloodScope::Default => repeater::OwnScope::Home,
                command::FloodScope::Key(key) => repeater::OwnScope::Key(key),
                command::FloodScope::Unscoped => repeater::OwnScope::Unscoped,
            };
            with(|live| live.scope = scope);
            reply::ok().into()
        }
        Command::Unsupported(_) => reply::err(code::ERR_CODE_UNSUPPORTED_CMD).into(),
    }
}

/// Upstream `importContact`: the ADVERT is handled as if heard as a flood
/// (its route made FLOOD, transport codes dropped).
fn import_contact(advert: &[u8]) -> Frame {
    let Some(info) = FrameInfo::parse(advert) else {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    };
    if info.payload_type != oximesh_meshcore::PayloadType::Advert {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    let skip = if matches!(
        info.route_type,
        RouteType::TransportFlood | RouteType::TransportDirect
    ) {
        5
    } else {
        1
    };
    let mut frame = [0u8; repeater::MAX_FRAME_LEN];
    let len = 1 + advert.len() - skip;
    frame[0] = (advert[0] & !0x03) | 0x01;
    frame[1..len].copy_from_slice(&advert[skip..]);
    crate::jc_companion::handle_frame(
        &frame[..len],
        Signal {
            snr: 0.0,
            rssi: 0,
            frequency_error: 0.0,
            coding_rate: 0,
        },
    );
    reply::ok()
}

/// Upstream `CMD_SEND_TRACE_PATH`: a direct TRACE along `path`, answered
/// with its tag and the expected round trip.
fn send_trace(tag: u32, auth: u32, flags: u8, path: &[u8]) -> Frame {
    let hash_size_log2 = flags & 0x03;
    if (path.len() >> hash_size_log2) > MAX_PATH_SIZE
        || !path.len().is_multiple_of(1 << hash_size_log2)
    {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    let mut frame = [0u8; repeater::MAX_FRAME_LEN];
    frame[0] = (0x09 << 2) | 0x02;
    frame[2..6].copy_from_slice(&tag.to_le_bytes());
    frame[6..10].copy_from_slice(&auth.to_le_bytes());
    frame[10] = flags;
    let len = 11 + path.len();
    frame[11..len].copy_from_slice(path);
    if !crate::jencore::queue_own(&frame[..len]) {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    }
    let airtime = crate::airtime::packet_time_ms(len, &crate::jencore::tx_link(meshcore_link()));
    let hops = ((path.len() >> hash_size_log2) & 63) as u32;
    let timeout =
        TIMEOUT_BASE_MS + (airtime * DIRECT_PERHOP_FACTOR + DIRECT_PERHOP_EXTRA_MS) * (hops + 1);
    reply::sent(false, tag, timeout)
}

/// Upstream `onTraceRecv`: a TRACE that reached the end of its path here
/// goes to the app (whoever sent it, as upstream).
pub fn trace_heard(frame: &[u8], info: &FrameInfo, snr: f32) {
    let payload = &frame[info.header_len..];
    if info.route_type != RouteType::Direct
        || payload.len() < 9
        || info.path_hash_count as usize >= MAX_PATH_SIZE
    {
        return;
    }
    let tag = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let auth = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let flags = payload[8];
    let hashes = &payload[9..];
    let hash_size_log2 = flags & 0x03;
    let snr_count = usize::from(info.path_hash_count);
    if (snr_count << hash_size_log2) < hashes.len() {
        return;
    }
    let snrs = &frame[info.header_len - snr_count..info.header_len];
    let snrs = &snrs[..(hashes.len() >> hash_size_log2).min(snrs.len())];
    let final_snr = (snr * 4.0).clamp(-128.0, 127.0) as i8;
    if let Some(push) = reply::push_trace(flags, tag, auth, hashes, snrs, final_snr) {
        with(|live| live.push(push));
    }
}

/// What a frame brought for the app: the path a contact sent and (with
/// the server commands) a server's answer.
#[inline(never)]
pub fn after_frame() {
    let (learned, response) = crate::jc_companion::with_companion(|companion| {
        (companion.take_learned_path(), companion.take_response())
    });
    #[cfg(feature = "mcapp-full")]
    servers::after_frame_with(learned, response);
    #[cfg(not(feature = "mcapp-full"))]
    {
        let _ = response;
        if let Some(learned) = learned {
            learn_path(&learned);
        }
    }
}

/// Radio-loop tick: the repeater/room-server sessions' keep-alives.
pub fn tick(now: u32) {
    #[cfg(feature = "mcapp-full")]
    servers::tick(now);
    #[cfg(not(feature = "mcapp-full"))]
    let _ = now;
}

/// The scope the app set for its own floods (`SET_FLOOD_SCOPE_KEY`).
fn app_scope() -> repeater::OwnScope {
    with(|live| live.scope)
}

/// Upstream `onRawDataRecv` / `onControlDataRecv`: a RAW_CUSTOM packet
/// that reached us at the end of its path (once), or a zero-hop CONTROL
/// packet with bit 7 set, pushed to a connected app with its signal.
pub fn data_heard(frame: &[u8], info: &FrameInfo, snr: f32, rssi: i32) {
    use oximesh_meshcore::PayloadType;
    if info.payload_type == PayloadType::Ack && info.payload_len >= 4 {
        #[cfg(feature = "mcapp-full")]
        if let Some(ack) = servers::tag_of(&frame[info.header_len..]) {
            servers::keep_alive_acked(ack);
        }
        return;
    }
    let direct = matches!(
        info.route_type,
        RouteType::Direct | RouteType::TransportDirect
    );
    if !direct || info.path_hash_count != 0 {
        return;
    }
    let payload = &frame[info.header_len..];
    let snr_q4 = (snr * 4.0).clamp(-128.0, 127.0) as i8;
    let rssi = rssi.clamp(-128, 127) as i8;
    with(|live| {
        let push = match info.payload_type {
            PayloadType::RawCustom => {
                let hash = repeater::hash_frame(frame, info);
                if hash == live.last_raw {
                    return;
                }
                live.last_raw = hash;
                reply::push_data(code::PUSH_CODE_RAW_DATA, snr_q4, rssi, 0xFF, payload)
            }
            PayloadType::Control if payload.first().is_some_and(|byte| byte & 0x80 != 0) => {
                // Zero hop: the path byte is the hash size alone.
                let path_len = info.path_hash_size.saturating_sub(1) << 6;
                reply::push_data(
                    code::PUSH_CODE_CONTROL_DATA,
                    snr_q4,
                    rssi,
                    path_len,
                    payload,
                )
            }
            _ => None,
        };
        if let Some(push) = push {
            live.push(push);
        }
    });
}

/// Upstream `CMD_GET_STATS`, from OxiCore's MeshCore traffic (the radio's
/// noise floor and receive errors are the whole radio's).
fn stats(kind: u8) -> Frame {
    let counters = crate::jencore::peek(|repeater| repeater.map(|r| (r.counters, r.queued())));
    let (counters, queued) = counters.unwrap_or_default();
    match kind {
        code::STATS_TYPE_CORE => {
            let millivolts = state::device_telemetry().voltage_mv.unwrap_or(0);
            reply::stats_core(
                millivolts.min(u32::from(u16::MAX)) as u16,
                (state::now_ms64() / 1000) as u32,
                ERROR_FLAGS.load(core::sync::atomic::Ordering::Relaxed),
                queued.min(255) as u8,
            )
        }
        code::STATS_TYPE_RADIO => {
            let (rssi, snr_q4) = with(|live| live.last_signal);
            let noise = crate::radio_stats::noise_floor().clamp(i16::MIN.into(), i16::MAX.into());
            reply::stats_radio(
                noise as i16,
                rssi,
                snr_q4,
                counters.tx_airtime_ms / 1000,
                counters.rx_airtime_ms / 1000,
            )
        }
        code::STATS_TYPE_PACKETS => reply::stats_packets(&reply::PacketStats {
            received: counters.rx_seen,
            sent: counters.tx_flood + counters.tx_direct,
            sent_flood: counters.tx_flood,
            sent_direct: counters.tx_direct,
            received_flood: counters.rx_flood_all,
            received_direct: counters.rx_direct_all,
            receive_errors: state::PACKETS_RX_BAD.load(core::sync::atomic::Ordering::Relaxed),
        }),
        _ => reply::err(code::ERR_CODE_ILLEGAL_ARG),
    }
}

/// `EXPORT_CONTACT` of a contact (its last ADVERT, as a flood with no
/// path) or `SHARE_CONTACT` (that ADVERT sent zero-hop, transport codes 0,
/// as upstream's `shareContactZeroHop`).
fn contact_advert(key: &[u8; 32], share: bool) -> Frame {
    let known =
        crate::jc_companion::with_companion(|companion| companion.contacts.by_key(key).is_some());
    let on_flash = if known {
        None
    } else {
        match crate::ext_contacts::get(key) {
            Some((_, advert)) => Some(advert),
            None => return reply::err(code::ERR_CODE_NOT_FOUND),
        }
    };
    let mut frame = [0u8; repeater::MAX_FRAME_LEN];
    let head = if share { 6 } else { 2 };
    let copy = |frame: &mut [u8], payload: &[u8]| {
        frame[head..head + payload.len()].copy_from_slice(payload);
        Some(head + payload.len())
    };
    let len = match &on_flash {
        Some(advert) if !advert.is_empty() => copy(&mut frame, advert),
        Some(_) => None,
        None => with(|live| {
            live.advert_of(key)
                .and_then(|payload| copy(&mut frame, payload))
        }),
    };
    let Some(len) = len else {
        // Upstream: no stored ADVERT is "not found" for an export and
        // "table full" (could not send) for a share.
        return reply::err(if share {
            code::ERR_CODE_TABLE_FULL
        } else {
            code::ERR_CODE_NOT_FOUND
        });
    };
    if !share {
        frame[0] = (0x04 << 2) | 0x01;
        return reply::export_contact(&frame[..len]);
    }
    frame[0] = (0x04 << 2) | 0x03;
    if crate::jencore::queue_own(&frame[..len]) {
        reply::ok()
    } else {
        reply::err(code::ERR_CODE_TABLE_FULL)
    }
}

/// `SET_DEVICE_PIN`: the Meshtastic BLE PIN (shared, Jenny 2026-12-02). 0
/// is the Meshtastic default, as upstream's 0 is its build default; the
/// BLE stack takes it at the next boot, as upstream.
fn set_device_pin(pin: u32) -> Frame {
    use oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode;
    if pin != 0 && !(100_000..=999_999).contains(&pin) {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    let mut config = state::config();
    let default = crate::defaults::default_config(crate::defaults::board_has_screen());
    let mut bluetooth = config.bluetooth().cloned().unwrap_or_default();
    if pin == 0 {
        let fallback = default.bluetooth().cloned().unwrap_or_default();
        bluetooth
            .set_mode(fallback.mode)
            .set_fixed_pin(fallback.fixed_pin);
    } else {
        bluetooth.set_mode(PairingMode::FixedPin).set_fixed_pin(pin);
    }
    config.set_bluetooth(bluetooth);
    state::set_config(config);
    state::request_save(state::SaveRequest::Config);
    reply::ok()
}

fn device_info() -> Frame {
    let config = state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault));
    let ble_pin = if state::bluetooth_mode()
        == oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::FixedPin
    {
        state::bluetooth_fixed_pin()
    } else {
        0
    };
    let board = state::board_info();
    reply::device_info(&reply::DeviceInfo {
        max_contacts: (companion::CONTACTS_MAX
            + if crate::ext_contacts::active() {
                crate::ext_contacts::MAX
            } else {
                0
            }) as u16,
        max_channels: channels::SLOTS as u8,
        ble_pin,
        build_date: board.build_date,
        manufacturer: board.env,
        version: crate::MESHCORE_VERSION,
        repeat: config.relay,
        path_hash_mode: config.path_hash_size.saturating_sub(1),
    })
}

/// The link OxiCore transmits on: the node's, at the MeshCore tier's SF
/// with TIER on.
pub(crate) fn meshcore_link() -> oximesh_radio::LinkConfig {
    let link = state::link_config();
    crate::tier_radio::raw_link(link, oximesh_hybrid::multi_sf::protocol::MESHCORE).unwrap_or(link)
}

fn self_info() -> Frame {
    let link = meshcore_link();
    let (bw_hz, sf, cr) = match link.modulation {
        oximesh_radio::Modulation::Lora(params) => (
            params.bandwidth_hz,
            params.spreading_factor,
            params.coding_rate,
        ),
        _ => (0, 0, 0),
    };
    let (lat, lon) = our_position().unwrap_or((0, 0));
    let settings = with(|live| live.settings);
    let public_key = crate::jencore::peek(|repeater| {
        repeater
            .and_then(|repeater| repeater.identity.as_ref())
            .map(|identity| identity.public_key)
    })
    .unwrap_or([0; 32]);
    let name = crate::jencore::advert_name();
    reply::self_info(&reply::SelfInfo {
        tx_power_dbm: state::tx_power_dbm(),
        max_tx_power_dbm: match state::region_tx_limit_dbm() {
            0 => 22,
            limit => limit,
        },
        public_key,
        lat,
        lon,
        multi_acks: settings.multi_acks,
        advert_location_policy: settings.advert_location,
        telemetry_modes: settings.telemetry,
        manual_add_contacts: settings.manual_add,
        freq_khz: (link.frequency_hz + 500) / 1000,
        bw_hz,
        sf,
        cr,
        name: &name,
    })
}

fn send_text(txt_type: u8, attempt: u8, timestamp: u32, prefix: &[u8; 6], text: &[u8]) -> Frame {
    match txt_type {
        code::TXT_TYPE_PLAIN => {}
        // Upstream `sendCommandData`: a command line for a repeater or
        // room server, no ACK expected; it floods as texts do (Jenny,
        // 2026-12-11: learned paths for requests only).
        #[cfg(feature = "mcapp-full")]
        servers::TXT_TYPE_CLI_DATA | servers::TXT_TYPE_CLI_COMMAND => {
            return servers::send_command_data(txt_type, attempt, prefix, text);
        }
        _ => return reply::err(code::ERR_CODE_UNSUPPORTED_CMD),
    }
    // A contact on the external flash comes back to be written to.
    let in_ram = crate::jc_companion::with_companion(|companion| {
        companion.contacts.by_prefix(prefix).is_some()
    });
    if !in_ram {
        crate::ext_contacts::promote_prefix(prefix);
    }
    // The receiver reads (and hashes for the ACK) up to the first NUL.
    let text = &text[..text.iter().position(|&b| b == 0).unwrap_or(text.len())];
    let text = utf8_prefix(text);
    // Upstream answers a text that is too long with an error, never cuts it.
    if text.len() > companion::max_direct_text_len(attempt) {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    }
    let now = state::now_ms();
    let path_len =
        state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).own_path_len_byte());
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    let built = crate::jc_companion::with_secret_for(
        |contact| contact.public_key.starts_with(prefix),
        |companion| {
            companion.app_direct_text(prefix, timestamp, attempt, text, now, path_len, &mut out)
        },
    );
    let Some((len, ack, _, given_up)) = built else {
        return reply::err(code::ERR_CODE_NOT_FOUND);
    };
    if let Some(event) = given_up {
        crate::jc_companion::report(event);
    }
    if !crate::jencore::queue_own_scoped(&out[..len], app_scope()) {
        crate::jc_companion::with_companion(|companion| companion.cancel_pending(ack));
        return reply::err(code::ERR_CODE_TABLE_FULL);
    }
    with(|live| {
        let slot = live
            .sent
            .iter()
            .position(|sent| !sent.used)
            .unwrap_or_else(|| {
                (0..SENT)
                    .max_by_key(|&i| now.wrapping_sub(live.sent[i].at_ms))
                    .unwrap_or(0)
            });
        live.sent[slot] = Sent {
            ack,
            at_ms: now,
            used: true,
        };
    });
    let airtime = crate::airtime::packet_time_ms(len, &crate::jencore::tx_link(meshcore_link()));
    reply::sent(true, ack, TIMEOUT_BASE_MS + FLOOD_TIMEOUT_FACTOR * airtime)
}

fn send_channel_text(txt_type: u8, channel: u8, timestamp: u32, text: &[u8]) -> Frame {
    if txt_type != code::TXT_TYPE_PLAIN {
        return reply::err(code::ERR_CODE_UNSUPPORTED_CMD);
    }
    let Some(secret) = with(|live| {
        live.channels
            .get(channel)
            .filter(|slot| slot.is_set())
            .map(|slot| slot.secret)
    }) else {
        return reply::err(code::ERR_CODE_NOT_FOUND);
    };
    let name = crate::jencore::advert_name();
    let path_len =
        state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).own_path_len_byte());
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    let Some((len, _)) = companion::encode_group_text(
        &secret,
        &name,
        timestamp,
        utf8_prefix(text),
        path_len,
        &mut out,
    ) else {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    };
    if !crate::jencore::queue_own_scoped(&out[..len], app_scope()) {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    }
    // Upstream remembers its own frame: an echo from a repeater is not news.
    crate::jc_companion::with_companion(|companion| companion.remember_own(&out[..len]));
    state::log(format_args!("meshcore app: TX channel {channel} len={len}"));
    reply::ok()
}

/// Queues one of our frames; TABLE_FULL when the relay cannot take it.
fn queue(frame: &[u8]) -> Frame {
    if crate::jencore::queue_own(frame) {
        reply::ok()
    } else {
        reply::err(code::ERR_CODE_TABLE_FULL)
    }
}

/// Upstream `sendDirect`/`sendZeroHop` of a raw payload.
fn send_direct(payload_type: u8, path_len: u8, path: &[u8], payload: &[u8]) -> Frame {
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    match companion::encode_direct(payload_type, path_len, path, payload, &mut out) {
        Some(len) => queue(&out[..len]),
        None => reply::err(code::ERR_CODE_TABLE_FULL),
    }
}

/// Upstream `CMD_SEND_RAW_DATA`: a `RAW_CUSTOM` payload (4 bytes at least)
/// along the app's path; flooding it is not supported upstream either.
fn send_raw_data(args: &[u8]) -> Frame {
    let path_len = args[0];
    if !companion::valid_path_len(path_len) {
        return reply::err(code::ERR_CODE_UNSUPPORTED_CMD);
    }
    let at = 1 + companion::path_bytes(path_len);
    match args.get(at..) {
        Some(payload) if payload.len() >= 4 => send_direct(0x0F, path_len, &args[1..at], payload),
        _ => reply::err(code::ERR_CODE_ILLEGAL_ARG),
    }
}

/// Upstream `CMD_SEND_RAW_PACKET`: a packet that parses goes on the air as
/// it is (OxiCore's queue has no per-frame priority; the app's is ignored).
fn send_raw_packet(packet: &[u8]) -> Frame {
    if oximesh_meshcore::FrameInfo::parse(packet).is_none() {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    queue(packet)
}

/// Upstream `CMD_SEND_CHANNEL_DATA`: a `GRP_DATA` datagram on one of the
/// app's channels, flooded (path length 0xFF) or along a path.
fn send_channel_data(args: &[u8]) -> Frame {
    let [channel, path_len, rest @ ..] = args else {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    };
    let flood = *path_len == companion::FLOOD_PATH;
    if !flood && !companion::valid_path_len(*path_len) {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    let path_len_bytes = if flood {
        0
    } else {
        companion::path_bytes(*path_len)
    };
    let (Some(path), Some(&[low, high])) = (
        rest.get(..path_len_bytes),
        rest.get(path_len_bytes..path_len_bytes + 2),
    ) else {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    };
    let data = &rest[path_len_bytes + 2..];
    let data_type = u16::from_le_bytes([low, high]);
    let Some(secret) = with(|live| {
        live.channels
            .get(*channel)
            .filter(|slot| slot.is_set())
            .map(|slot| slot.secret)
    }) else {
        return reply::err(code::ERR_CODE_NOT_FOUND);
    };
    // DATA_TYPE_RESERVED, or too long for a datagram.
    if data_type == 0 || data.len() > companion::MAX_GROUP_DATA_LEN {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    let own_path_len =
        state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).own_path_len_byte());
    let route = (!flood).then_some((*path_len, path));
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    match companion::encode_group_data(&secret, data_type, data, route, own_path_len, &mut out) {
        Some(len) => queue(&out[..len]),
        None => reply::err(code::ERR_CODE_TABLE_FULL),
    }
}

/// `RUN_CLI_COMMAND`: upstream's MeshCore CLI commands first (so apps that
/// send them get what they expect), then Nexus, else upstream's "Unknown
/// command". One reply, cut to the frame.
fn run_cli(line: &[u8]) -> Frame {
    let line = utf8_prefix(line).trim_matches(|c: char| c == ' ' || c == '\r' || c == '\n');
    let (prefix, command) = reply::cli_prefix(line);
    // A password, PSK or key never goes to the log.
    let (shown, cut) = crate::nexus::loggable(command);
    let more = if cut { " ..." } else { "" };
    state::log(format_args!("meshcore app: CLI {shown}{more}"));
    if let Some(text) = meshcore_cli(command) {
        return reply::cli_reply(prefix, &text);
    }
    match crate::nexus::run_cli(command) {
        Some(response) => reply::cli_reply(prefix, response.reply().trim_end()),
        None => reply::cli_reply(prefix, "Unknown command"),
    }
}

/// Upstream companion CLI commands OxiMesh implements (`MyMesh::handleCommand`).
/// None yet: each one goes here when it is built.
fn meshcore_cli(_command: &str) -> Option<heapless::String<160>> {
    None
}

/// The longest valid UTF-8 start of `bytes`.
fn utf8_prefix(bytes: &[u8]) -> &str {
    match core::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => core::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
    }
}

/// `SET_ADVERT_NAME`: OxiCore's own name, as `JC NAME <name>` (Jenny,
/// 2026-12-14; the Meshtastic long name is left alone). A name longer than
/// the policy holds is cut at a character.
fn set_name(name: &[u8]) -> Frame {
    use oximesh_meshcore::policy::{FEATURE_NAME_SET, NAME_LEN};
    let name = oximesh_meshcore_companion::name_from::<39>(name);
    if name.is_empty() {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    let mut len = name.len().min(NAME_LEN - 1);
    while !name.is_char_boundary(len) {
        len -= 1;
    }
    crate::jencore::update_policy(|policy| {
        policy.name = [0; NAME_LEN];
        policy.name[..len].copy_from_slice(&name.as_bytes()[..len]);
        policy.set(FEATURE_NAME_SET, true);
    });
    reply::ok()
}

/// Meshtastic's bandwidth field: kHz, with C++'s codes for the fractional
/// ones (`bwCodeToKHz`).
fn bandwidth_code(bw_hz: u32) -> u16 {
    const FRACTIONAL: [u16; 8] = [8, 10, 16, 21, 31, 42, 62, 200];
    FRACTIONAL
        .into_iter()
        .find(|&code| {
            (oximesh_hybrid::multi_sf::bw_code_to_khz(code) * 1000.0 + 0.5) as u32 == bw_hz
        })
        .unwrap_or((bw_hz / 1000) as u16)
}

/// `SET_RADIO_PARAMS`: upstream's ranges, then the node's LoRa config
/// (applied 5 s later, after the answer); with TIER only the SF, as a
/// choice of MeshCore tier.
fn set_radio(freq_khz: u32, bw_hz: u32, sf: u8, cr: u8) -> Frame {
    if !radio_valid(freq_khz, bw_hz, sf, cr) {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    if crate::tier_radio::active().is_some() {
        return if crate::tier_radio::choose_meshcore_sf(sf) {
            state::log(format_args!("meshcore app: TIER MeshCore SF{sf}"));
            reply::ok()
        } else {
            reply::err(code::ERR_CODE_ILLEGAL_ARG)
        };
    }
    state::stage_lora(lora_with(freq_khz, bw_hz, sf, cr));
    state::log(format_args!(
        "meshcore app: radio {freq_khz} kHz BW {bw_hz} Hz SF{sf} CR{cr} in 5 s"
    ));
    reply::ok()
}

/// Upstream's ranges for the radio settings (`SET_RADIO_PARAMS`, the CLI's
/// `set radio`).
pub(crate) fn radio_valid(freq_khz: u32, bw_hz: u32, sf: u8, cr: u8) -> bool {
    (150_000..=2_500_000).contains(&freq_khz)
        && (5..=12).contains(&sf)
        && (5..=8).contains(&cr)
        && (7_000..=500_000).contains(&bw_hz)
}

/// The node's LoRa config with these radio settings in place of a preset.
pub(crate) fn lora_with(
    freq_khz: u32,
    bw_hz: u32,
    sf: u8,
    cr: u8,
) -> oximesh_proto::meshtastic::Config_::LoRaConfig {
    let mut lora = state::staged_lora();
    lora.set_use_preset(false);
    lora.set_override_frequency(freq_khz as f32 / 1000.0);
    lora.set_bandwidth(bandwidth_code(bw_hz));
    lora.set_spread_factor(u32::from(sf));
    lora.set_coding_rate(cr);
    lora
}

/// The TX power range the node takes (upstream's -9 dBm up to the
/// region's limit, 22 without one).
pub(crate) fn tx_power_valid(dbm: i8) -> bool {
    let limit = match state::region_tx_limit_dbm() {
        0 => 22,
        limit => limit,
    };
    (-9..=limit).contains(&dbm)
}

/// `SET_RADIO_TX_POWER`: the node's LoRa power without TIER; ignored with
/// it.
fn set_tx_power(dbm: i8) -> Frame {
    if !tx_power_valid(dbm) {
        return reply::err(code::ERR_CODE_ILLEGAL_ARG);
    }
    if crate::tier_radio::active().is_none() {
        let mut lora = state::staged_lora();
        lora.set_tx_power(dbm);
        state::stage_lora(lora);
    }
    reply::ok()
}

// Out of line and only once: inlined, the app state built here for
// `place_for_good` reserved its whole size (several KB) in the frame of
// every caller, on every call (stack, 2026-12-07).
#[cold]
#[inline(never)]
fn place_live() -> &'static mut Live {
    state::place_for_good(Live::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The external flash's `sec` partition in RAM, behind the firmware's
    /// hook.
    #[cfg(feature = "ext-contacts")]
    static SEC: critical_section::Mutex<
        RefCell<alloc::collections::BTreeMap<alloc::string::String, alloc::vec::Vec<u8>>>,
    > = critical_section::Mutex::new(RefCell::new(alloc::collections::BTreeMap::new()));

    #[cfg(feature = "ext-contacts")]
    struct SecFiles;

    #[cfg(feature = "ext-contacts")]
    impl Files for SecFiles {
        fn visit(&mut self, _visit: &mut dyn FnMut(&str, u32)) {}
        fn size(&mut self, path: &str) -> Option<u32> {
            critical_section::with(|cs| SEC.borrow(cs).borrow().get(path).map(|f| f.len() as u32))
        }
        fn read(&mut self, path: &str, buf: &mut [u8]) -> Option<usize> {
            critical_section::with(|cs| {
                let map = SEC.borrow(cs).borrow();
                let file = map.get(path)?;
                buf.get_mut(..file.len())?.copy_from_slice(file);
                Some(file.len())
            })
        }
        fn remove(&mut self, path: &str) -> bool {
            critical_section::with(|cs| SEC.borrow(cs).borrow_mut().remove(path).is_some())
        }
        fn write(&mut self, path: &str, data: &[u8]) -> bool {
            critical_section::with(|cs| {
                SEC.borrow(cs)
                    .borrow_mut()
                    .insert(path.into(), data.to_vec())
            });
            true
        }
        fn usage(&mut self) -> (u32, u32) {
            (0, 0)
        }
        fn is_nrf52(&self) -> bool {
            true
        }
    }

    #[cfg(feature = "ext-contacts")]
    fn sec_files(f: &mut dyn FnMut(&mut dyn Files)) -> bool {
        f(&mut SecFiles);
        true
    }

    /// One file in RAM, enough for the contacts file.
    #[cfg(feature = "persona-oxicore")]
    #[derive(Default)]
    struct MemFiles {
        file: alloc::vec::Vec<u8>,
    }

    #[cfg(feature = "persona-oxicore")]
    impl Files for MemFiles {
        fn visit(&mut self, _visit: &mut dyn FnMut(&str, u32)) {}
        fn size(&mut self, _path: &str) -> Option<u32> {
            Some(self.file.len() as u32)
        }
        fn read(&mut self, _path: &str, buf: &mut [u8]) -> Option<usize> {
            let len = self.file.len().min(buf.len());
            buf[..len].copy_from_slice(&self.file[..len]);
            Some(len)
        }
        fn remove(&mut self, _path: &str) -> bool {
            true
        }
        fn write(&mut self, _path: &str, data: &[u8]) -> bool {
            self.file = data.to_vec();
            true
        }
        fn usage(&mut self) -> (u32, u32) {
            (0, 0)
        }
        fn is_nrf52(&self) -> bool {
            false
        }
    }

    /// `RUN_CLI_COMMAND`: Nexus commands with or without the root, the
    /// prefix echoed, unknown ones as upstream.
    #[cfg(feature = "persona-oxicore")]
    #[test]
    fn the_app_cli_runs_nexus_commands() {
        let _nodes = state::node_test_lock();
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.enabled = true)
        });
        let cli = |line: &str| {
            let mut frame = std::vec![code::CMD_RUN_CLI_COMMAND];
            frame.extend_from_slice(line.as_bytes());
            let reply = handle(&frame).frame;
            assert_eq!(reply[0], code::RESP_CODE_CLI_REPLY);
            std::string::String::from_utf8(reply[1..].to_vec()).unwrap()
        };
        assert_eq!(
            cli("SETADSB"),
            "OM ADS-B: OFF 1090MHz frames:0 bad:0 JRAW:off | caps:none"
        );
        assert_eq!(
            cli("ab|/nexus-local setadsb\r\n"),
            "ab|OM ADS-B: OFF 1090MHz frames:0 bad:0 JRAW:off | caps:none"
        );
        assert_eq!(cli("frobnicate"), "Unknown command");
        assert_eq!(cli("ab|frobnicate"), "ab|Unknown command");
        // A broadcast root is not this node's command.
        assert_eq!(cli("/nexus SETADSB"), "Unknown command");
        // A paged report gives its first window only (one reply per
        // command), cut to the frame by the companion crate.
        let lora = cli("LRS");
        assert!(lora.starts_with("OM LORA Status:"));
        assert!(lora.len() < oximesh_meshcore_companion::MAX_FRAME_SIZE);
    }

    /// A room server as the app manages it: login (and its keep-alive
    /// session), a status request, a signed post, logout.
    #[cfg(all(feature = "persona-oxicore", feature = "mcapp-full"))]
    #[test]
    fn a_room_server_session_as_upstream() {
        use oximesh_proto::meshtastic::Config_::LoRaConfig_::RegionCode;
        let _nodes = state::node_test_lock();
        let saved = state::config();
        let mut config = saved.clone();
        let mut lora = config.lora().cloned().unwrap_or_default();
        lora.region = RegionCode::Eu868;
        config.set_lora(lora);
        state::set_config(config);
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.enabled = true)
        });
        session_started();
        while take_push().is_some() {}
        let signal = Signal {
            snr: 5.0,
            rssi: -70,
            frequency_error: 0.0,
            coding_rate: 5,
        };

        crate::jencore::with(|r| r.identity = repeater::Identity::from_seed(&[3; 32]));
        let ours = repeater::Identity::from_seed(&[3; 32]).unwrap();
        crate::jc_companion::with_companion(|companion| {
            companion.set_identity(ours.private_key(), ours.public_key)
        });
        // The room server's ADVERT: a room contact (no manual add).
        let mut server = repeater::Repeater::new();
        server.identity = repeater::Identity::from_seed(&[70; 32]);
        server.node_type = repeater::ADV_TYPE_ROOM;
        let mut advert = [0u8; repeater::MAX_FRAME_LEN];
        let len = server
            .build_advert(&mut advert, "Salon", 1_764_633_600, false)
            .unwrap();
        crate::jc_companion::handle_frame(&advert[..len], signal);
        let room = server.identity.as_ref().unwrap();
        let key = room.public_key;
        let mut get = [0u8; 33];
        get[0] = code::CMD_GET_CONTACT_BY_KEY;
        get[1..].copy_from_slice(&key);
        assert_eq!(handle(&get).frame[33], repeater::ADV_TYPE_ROOM);
        // The server's side, to answer.
        let mut theirs = companion::Companion::new();
        theirs.set_identity(room.private_key(), room.public_key);
        theirs.contacts.upsert(&ours.public_key, "me");
        let answer = |theirs: &mut companion::Companion, payload_type: u8, data: &[u8]| {
            let mut out = [0u8; repeater::MAX_FRAME_LEN];
            let len = theirs
                .contact_datagram(&ours.public_key, payload_type, data, None, 0, &mut out)
                .unwrap();
            crate::jc_companion::handle_frame(&out[..len], signal);
        };

        // SEND_LOGIN: flooded, matched by the server's key prefix.
        let mut login = [0u8; 1 + 32 + 2];
        login[0] = code::CMD_SEND_LOGIN;
        login[1..33].copy_from_slice(&key);
        login[33..].copy_from_slice(b"pw");
        let sent = handle(&login).frame;
        assert_eq!(&sent[..2], &[code::RESP_CODE_SENT, 1]);
        assert_eq!(&sent[2..6], &key[..4]);
        assert!(handle(&{
            let mut has = [0u8; 33];
            has[0] = code::CMD_HAS_CONNECTION;
            has[1..].copy_from_slice(&key);
            has
        })
        .frame
        .starts_with(&[1]));
        // The server accepts: keep-alive 2 x 16 s, admin, ACL 3, level 9.
        let mut ok = [0u8; 13];
        ok[..4].copy_from_slice(&77u32.to_le_bytes());
        ok[4..8].copy_from_slice(&[0, 2, 1, 3]);
        ok[12] = 9;
        while take_push().is_some() {}
        answer(&mut theirs, 0x01, &ok);
        let push = take_push().unwrap();
        assert_eq!(push[0], code::PUSH_CODE_LOGIN_SUCCESS);
        assert_eq!(push[1], 1);
        assert_eq!(&push[2..8], &key[..6]);
        assert_eq!(&push[8..14], &[77, 0, 0, 0, 3, 9]);
        let mut has = [0u8; 33];
        has[0] = code::CMD_HAS_CONNECTION;
        has[1..].copy_from_slice(&key);
        assert_eq!(handle(&has).frame.as_slice(), &[0]);

        // A status request and its answer.
        let mut status = [0u8; 33];
        status[0] = code::CMD_SEND_STATUS_REQ;
        status[1..].copy_from_slice(&key);
        let sent = handle(&status).frame;
        assert_eq!(sent[0], code::RESP_CODE_SENT);
        let tag: [u8; 4] = sent[2..6].try_into().unwrap();
        let mut stats = [0u8; 8];
        stats[..4].copy_from_slice(&tag);
        stats[4..].copy_from_slice(b"STAT");
        answer(&mut theirs, 0x01, &stats);
        let push = take_push().unwrap();
        assert_eq!(
            &push[..8],
            &[&[code::PUSH_CODE_STATUS_RESPONSE, 0][..], &key[..6]].concat()[..]
        );
        assert!(push[8..].starts_with(b"STAT"));

        // A signed post: to the app only, with its author.
        while with(|live| live.queue.pop()).is_some() {}
        let mut post = [0u8; 4 + 1 + 4 + 5];
        post[..4].copy_from_slice(&1_764_633_700u32.to_le_bytes());
        post[4] = companion::TXT_FLAGS_SIGNED << 2;
        post[5..9].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        post[9..].copy_from_slice(b"hello");
        answer(&mut theirs, 0x02, &post);
        let message = handle(&[code::CMD_SYNC_NEXT_MESSAGE]).frame;
        assert_eq!(message[0], code::RESP_CODE_CONTACT_MSG_RECV);
        assert_eq!(message[8], companion::TXT_FLAGS_SIGNED);
        assert!(message.ends_with(&[0xAA, 0xBB, 0xCC, 0xDD, b'h', b'e', b'l', b'l', b'o']));

        // A command line for the server: flooded, no ACK expected.
        let mut cli = heapless::Vec::<u8, 32>::new();
        cli.extend_from_slice(&[code::CMD_SEND_TXT_MSG, servers::TXT_TYPE_CLI_DATA, 0])
            .unwrap();
        cli.extend_from_slice(&1_764_633_800u32.to_le_bytes())
            .unwrap();
        cli.extend_from_slice(&key[..6]).unwrap();
        cli.extend_from_slice(b"ver").unwrap();
        let sent = handle(&cli).frame;
        assert_eq!(&sent[..6], &[code::RESP_CODE_SENT, 1, 0, 0, 0, 0]);

        // A path discovery's answer: pushed with both paths; the contact
        // does not take the path (upstream).
        while take_push().is_some() {}
        with(|live| live.pending.discovery = 0x1234);
        let mut data = heapless::Vec::new();
        data.extend_from_slice(&[0x34, 0x12, 0, 0, 1, 2]).unwrap();
        servers::after_frame_with(
            Some(companion::LearnedPath {
                key,
                path_len: 1,
                path: heapless::Vec::from_slice(&[0x55]).unwrap(),
            }),
            Some(companion::Response {
                key,
                data,
                route: Some((1, heapless::Vec::from_slice(&[0x55]).unwrap())),
                came_along: (2, heapless::Vec::from_slice(&[9, 8]).unwrap()),
                flooded: false,
            }),
        );
        let push = take_push().unwrap();
        assert_eq!(&push[..2], &[code::PUSH_CODE_PATH_DISCOVERY_RESPONSE, 0]);
        assert_eq!(&push[2..8], &key[..6]);
        assert_eq!(&push[8..], &[1, 0x55, 2, 9, 8]);
        assert_eq!(handle(&get).frame[35], OUT_PATH_UNKNOWN);

        // A flooded answer: without a path to the server nothing goes back,
        // with one it is told its path to us (and answers direct after).
        let queued = || crate::jencore::peek(|r| r.map_or(0, |r| r.queued()));
        let before = queued();
        answer(&mut theirs, 0x01, &stats);
        assert_eq!(queued(), before);
        set_route(&key, 1, &[0x55]);
        stats[4..].copy_from_slice(b"MORE");
        answer(&mut theirs, 0x01, &stats);
        assert_eq!(queued(), before + 1);
        forget_route(&key);

        // Silent for 2.5 keep-alives: the session is gone.
        tick(state::now_ms().wrapping_add(81_000));
        assert_eq!(
            handle(&has).frame.as_slice(),
            &[1, code::ERR_CODE_NOT_FOUND]
        );
        // Our own telemetry: the battery as Cayenne LPP.
        let own = handle(&[code::CMD_SEND_TELEMETRY_REQ, 0, 0, 0]).frame;
        assert_eq!(&own[..2], &[code::PUSH_CODE_TELEMETRY_RESPONSE, 0]);
        assert_eq!(&own[2..8], &ours.public_key[..6]);
        assert_eq!(&own[8..10], &[1, 116]);
        let mut logout = has;
        logout[0] = code::CMD_LOGOUT;
        assert_eq!(handle(&logout).frame.as_slice(), &[0]);

        session_ended();
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.enabled = false)
        });
        state::set_config(saved);
    }

    /// The raw sends refuse what upstream refuses.
    #[cfg(feature = "persona-oxicore")]
    #[test]
    fn raw_sends_check_their_arguments_as_upstream() {
        let _nodes = state::node_test_lock();
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.enabled = true)
        });
        let err = |code: u8| [1u8, code];
        // RAW_DATA: flooding is not supported upstream; a short payload is
        // an illegal argument.
        let flood = handle(&[code::CMD_SEND_RAW_DATA, 0xFF, 1, 2, 3, 4]).frame;
        assert_eq!(flood.as_slice(), &err(code::ERR_CODE_UNSUPPORTED_CMD));
        let short = handle(&[code::CMD_SEND_RAW_DATA, 1, 0xAA, 1, 2, 3]).frame;
        assert_eq!(short.as_slice(), &err(code::ERR_CODE_ILLEGAL_ARG));
        // CONTROL_DATA without bit 7 is not a control command at all.
        let plain = handle(&[code::CMD_SEND_CONTROL_DATA, 0x01]).frame;
        assert_eq!(plain.as_slice(), &err(code::ERR_CODE_UNSUPPORTED_CMD));
        // RAW_PACKET that does not parse (payload version 1).
        let bad = handle(&[code::CMD_SEND_RAW_PACKET, 0, 0x41 | 0x40, 0, 1]).frame;
        assert_eq!(bad.as_slice(), &err(code::ERR_CODE_ILLEGAL_ARG));
        // CHANNEL_DATA: reserved data type, unknown channel, bad path.
        let reserved = handle(&[code::CMD_SEND_CHANNEL_DATA, 0, 0xFF, 0, 0, 1]).frame;
        assert_eq!(reserved.as_slice(), &err(code::ERR_CODE_ILLEGAL_ARG));
        let unknown = handle(&[code::CMD_SEND_CHANNEL_DATA, 7, 0xFF, 1, 0, 1]).frame;
        assert_eq!(unknown.as_slice(), &err(code::ERR_CODE_NOT_FOUND));
        let path = handle(&[code::CMD_SEND_CHANNEL_DATA, 0, 0xC0, 1, 0]).frame;
        assert_eq!(path.as_slice(), &err(code::ERR_CODE_ILLEGAL_ARG));
    }

    /// A session as the app runs it, on a node with OxiCore on.
    #[cfg(feature = "persona-oxicore")]
    #[test]
    fn an_app_session_from_handshake_to_a_received_channel_text() {
        let _nodes = state::node_test_lock();
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.enabled = true)
        });
        session_started();

        let info = handle(&[code::CMD_DEVICE_QUERY, 3]).frame;
        assert_eq!(&info[..4], &[13, 14, 16, channels::SLOTS as u8]);
        assert!(handle(&[code::CMD_APP_START, 0, 0, 0, 0, 0, 0, 0, b'x'])
            .frame
            .starts_with(&[5, 1]));

        let public = handle(&[code::CMD_GET_CHANNEL, 0]).frame;
        assert_eq!(&public[2..8], b"Public");
        let mut set = [0u8; 50];
        set[0] = code::CMD_SET_CHANNEL;
        set[1] = 1;
        set[2..8].copy_from_slice(b"Madrid");
        set[34..50].copy_from_slice(&[0x5A; 16]);
        assert_eq!(handle(&set).frame.as_slice(), &[0]);
        assert_eq!(&handle(&[code::CMD_GET_CHANNEL, 1]).frame[2..8], b"Madrid");
        assert_eq!(
            handle(&[code::CMD_GET_CHANNEL, channels::SLOTS as u8])
                .frame
                .as_slice(),
            &[1, code::ERR_CODE_NOT_FOUND]
        );
        assert_eq!(
            handle(&[code::CMD_SYNC_NEXT_MESSAGE]).frame.as_slice(),
            &[10]
        );

        // A channel text on the app's Madrid channel, as the radio hands it.
        while take_push().is_some() {}
        let mut frame = [0u8; repeater::MAX_FRAME_LEN];
        let (len, _) = companion::encode_group_text(
            &[0x5A; 16],
            "Eevee",
            1_764_633_600,
            "hola",
            0x40,
            &mut frame,
        )
        .unwrap();
        let signal = Signal {
            snr: 6.25,
            rssi: -90,
            frequency_error: 0.0,
            coding_rate: 5,
        };
        crate::jc_companion::handle_frame(&frame[..len], signal);
        assert_eq!(
            take_push().unwrap().as_slice(),
            &[code::PUSH_CODE_MSG_WAITING]
        );
        // The RX log push (jencore::handle_frame makes it on a real radio).
        log_rx(&frame[..len], 6.25, -90);
        let log = take_push().unwrap();
        assert_eq!(&log[..3], &[code::PUSH_CODE_LOG_RX_DATA, 25, (-90i8) as u8]);
        assert_eq!(&log[3..], &frame[..len]);
        let message = handle(&[code::CMD_SYNC_NEXT_MESSAGE]).frame;
        assert_eq!(message[0], code::RESP_CODE_CHANNEL_MSG_RECV_V3);
        assert_eq!(message[1], 25, "SNR in quarter dB");
        assert_eq!(message[4], 1, "channel index");
        assert_eq!(&message[7..11], &1_764_633_600u32.to_le_bytes());
        assert_eq!(&message[11..], b"Eevee: hola");
        assert_eq!(
            handle(&[code::CMD_SYNC_NEXT_MESSAGE]).frame.as_slice(),
            &[10]
        );

        // Not done yet, and out of range: always an answer.
        assert_eq!(
            handle(&[code::CMD_SEND_LOGIN, 0]).frame.as_slice(),
            &[1, code::ERR_CODE_UNSUPPORTED_CMD]
        );
        let mut radio = [0u8; 11];
        radio[0] = code::CMD_SET_RADIO_PARAMS;
        radio[1..5].copy_from_slice(&869_525u32.to_le_bytes());
        radio[5..9].copy_from_slice(&250_000u32.to_le_bytes());
        radio[9] = 4;
        radio[10] = 5;
        assert_eq!(
            handle(&radio).frame.as_slice(),
            &[1, code::ERR_CODE_ILLEGAL_ARG]
        );

        // The flood scope is the home region: set from the app, read back.
        let mut scope = [0u8; 48];
        scope[0] = code::CMD_SET_DEFAULT_FLOOD_SCOPE;
        scope[1..9].copy_from_slice(b"es-test1");
        scope[32..48]
            .copy_from_slice(&oximesh_meshcore::repeater::Regions::key_for("es-test1").unwrap());
        assert_eq!(handle(&scope).frame.as_slice(), &[0]);
        let current = handle(&[code::CMD_GET_DEFAULT_FLOOD_SCOPE]).frame;
        assert_eq!(&current[1..9], b"es-test1");
        scope[32] ^= 1;
        assert_eq!(
            handle(&scope).frame.as_slice(),
            &[1, code::ERR_CODE_ILLEGAL_ARG],
            "a key that is not #name's"
        );
        assert_eq!(
            handle(&[code::CMD_SET_DEFAULT_FLOOD_SCOPE])
                .frame
                .as_slice(),
            &[1, code::ERR_CODE_ILLEGAL_ARG]
        );
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::set_regions(vault, &oximesh_meshcore::repeater::Regions::new())
        });

        // The same over BLE: an RNode host's KISS frame is not the app's;
        // the app's first command opens its session.
        let mut link = UartLink::default();
        link.write(&[0xC0, 0x00, 0xC0]);
        assert!(!link.is_active() && link.take().is_none());
        link.write(&[code::CMD_GET_CONTACTS]);
        assert!(link.is_active());
        // meshcore-open's connect burst waits in the queue, in order.
        for command in [
            code::CMD_GET_CUSTOM_VARS,
            code::CMD_GET_AUTOADD_CONFIG,
            code::CMD_GET_ALLOWED_REPEAT_FREQ,
            code::CMD_GET_DEFAULT_FLOOD_SCOPE,
        ] {
            link.write(&[command]);
        }
        let mut answer = Answer::to(&link.take().unwrap());
        let start = answer.next().unwrap();
        assert_eq!(start[0], code::RESP_CODE_CONTACTS_START);
        let total = u32::from_le_bytes([start[1], start[2], start[3], start[4]]);
        let mut contacts = 0;
        let end = loop {
            let frame = answer.next().unwrap();
            if frame[0] != code::RESP_CODE_CONTACT {
                break frame;
            }
            contacts += 1;
        };
        assert_eq!(end[0], code::RESP_CODE_END_OF_CONTACTS);
        assert_eq!(contacts, total);
        assert!(answer.next().is_none());
        let answers: heapless::Vec<u8, 4> = core::iter::from_fn(|| link.take())
            .map(|frame| Answer::to(&frame).next().unwrap()[0])
            .collect();
        assert_eq!(answers.as_slice(), &[21, 25, 26, 28]);
        // A burst of 16 (upstream's queue) is all answered; a 17th is lost.
        for _ in 0..INCOMING + 1 {
            link.write(&[code::CMD_GET_DEVICE_TIME]);
        }
        let answered = core::iter::from_fn(|| link.take()).count();
        assert_eq!(answered, INCOMING);
        link.close();
        assert!(!link.is_active());

        // IMPORT_CONTACT: a friend's ADVERT, exported as a flood that came
        // over two repeaters; then GET_ADVERT_PATH tells how it came.
        state::attach_internal_slots();
        let ours = repeater::Identity::from_seed(&[3; 32]).unwrap();
        crate::jc_companion::with_companion(|companion| {
            companion.set_identity(ours.private_key(), ours.public_key)
        });
        let mut friend = repeater::Repeater::new();
        friend.identity = repeater::Identity::from_seed(&[9; 32]);
        friend.node_type = repeater::ADV_TYPE_CHAT;
        let mut advert = [0u8; repeater::MAX_FRAME_LEN];
        let len = friend
            .build_advert(&mut advert, "Dawn", 1_764_633_600, true)
            .unwrap();
        let mut exported = heapless::Vec::<u8, 260>::new();
        exported
            .extend_from_slice(&[advert[0], 2, 0xA1, 0xB2])
            .unwrap();
        exported.extend_from_slice(&advert[2..len]).unwrap();
        let mut import = heapless::Vec::<u8, 260>::new();
        import.push(code::CMD_IMPORT_CONTACT).unwrap();
        import.extend_from_slice(&exported).unwrap();
        assert_eq!(handle(&import).frame.as_slice(), &[0]);
        let key = friend.identity.as_ref().unwrap().public_key;
        let mut ask = [0u8; 34];
        ask[0] = code::CMD_GET_ADVERT_PATH;
        ask[2..].copy_from_slice(&key);
        let path = handle(&ask).frame;
        assert_eq!(path[0], code::RESP_CODE_ADVERT_PATH);
        assert_eq!(&path[5..], &[2, 0xA1, 0xB2]);
        ask[2] ^= 0xFF;
        assert_eq!(
            handle(&ask).frame.as_slice(),
            &[1, code::ERR_CODE_NOT_FOUND]
        );
        let mut short = import.clone();
        short[1] = 0x05 << 2 | 0x01;
        assert_eq!(
            handle(&short).frame.as_slice(),
            &[1, code::ERR_CODE_ILLEGAL_ARG]
        );

        // The app marks Dawn a favourite with a zero-hop path: GET_CONTACT
        // shows both, and the contacts file (version 3) keeps the flag, her
        // kind, the path and her ADVERT.
        let mut update = [0u8; 136];
        update[0] = code::CMD_ADD_UPDATE_CONTACT;
        update[1..33].copy_from_slice(&key);
        update[33] = 1;
        update[34] = 0x01;
        update[100..104].copy_from_slice(b"Dawn");
        assert_eq!(handle(&update).frame.as_slice(), &[0]);
        let mut get = [0u8; 33];
        get[0] = code::CMD_GET_CONTACT_BY_KEY;
        get[1..].copy_from_slice(&key);
        assert_eq!(handle(&get).frame[34], 0x01);
        assert_eq!(handle(&get).frame[35], 0, "the zero-hop path");
        let mut files = MemFiles::default();
        assert!(crate::jc_companion::save(&mut files));
        let image = &files.file;
        assert_eq!(&image[..4], b"MCC\x03");
        assert_eq!(&image[5..37], &key, "the favourite comes first");
        assert_eq!(
            &image[5 + 72..5 + 75],
            &[0x01, oximesh_meshcore_companion::ADV_TYPE_CHAT, 0]
        );
        let advert_len = usize::from(image[5 + 75]);
        assert_eq!(&image[5 + 76..5 + 76 + advert_len], &advert[2..len]);

        // Dawn sends her path: PATH_UPDATED, and the record shows it.
        while take_push().is_some() {}
        learn_path(&companion::LearnedPath {
            key,
            path_len: 2,
            path: heapless::Vec::from_slice(&[0xA1, 0xB2]).unwrap(),
        });
        let push = take_push().unwrap();
        assert_eq!(push[0], code::PUSH_CODE_PATH_UPDATED);
        assert_eq!(&push[1..], &key);
        let record = handle(&get).frame;
        assert_eq!(&record[35..38], &[2, 0xA1, 0xB2]);
        // RESET_PATH forgets it.
        let mut reset = [0u8; 33];
        reset[0] = code::CMD_RESET_PATH;
        reset[1..].copy_from_slice(&key);
        assert_eq!(handle(&reset).frame.as_slice(), &[0]);
        assert_eq!(handle(&get).frame[35], OUT_PATH_UNKNOWN);

        // EXPORT_CONTACT of the imported friend: its ADVERT as a flood.
        let mut export = [0u8; 33];
        export[0] = code::CMD_EXPORT_CONTACT;
        export[1..].copy_from_slice(&key);
        let exported = handle(&export).frame;
        assert_eq!(&exported[..3], &[code::RESP_CODE_EXPORT_CONTACT, 0x11, 0]);
        assert_eq!(&exported[3..], &advert[2..len]);
        export[1] ^= 0xFF;
        assert_eq!(
            handle(&export).frame.as_slice(),
            &[1, code::ERR_CODE_NOT_FOUND]
        );

        // SET_ADVERT_LATLON: kept, and SELF_INFO shows it.
        let mut latlon = [0u8; 9];
        latlon[0] = code::CMD_SET_ADVERT_LATLON;
        latlon[1..5].copy_from_slice(&40_416_775i32.to_le_bytes());
        latlon[5..9].copy_from_slice(&(-3_703_790i32).to_le_bytes());
        assert_eq!(handle(&latlon).frame.as_slice(), &[0]);
        let me = handle(&[code::CMD_APP_START, 0, 0, 0, 0, 0, 0, 0, b'x']).frame;
        assert_eq!(&me[36..40], &40_416_775i32.to_le_bytes());
        assert_eq!(&me[40..44], &(-3_703_790i32).to_le_bytes());
        latlon[1..5].copy_from_slice(&91_000_000i32.to_le_bytes());
        assert_eq!(
            handle(&latlon).frame.as_slice(),
            &[1, code::ERR_CODE_ILLEGAL_ARG]
        );

        // SET_ADVERT_NAME: OxiCore's name; the Meshtastic one stays.
        let owner = state::our_user().long_name;
        let mut frame = heapless::Vec::<u8, 48>::new();
        frame.push(code::CMD_SET_ADVERT_NAME).unwrap();
        frame.extend_from_slice("Oxi ✨ app".as_bytes()).unwrap();
        assert_eq!(handle(&frame).frame.as_slice(), &[0]);
        assert_eq!(crate::jencore::advert_name().as_str(), "Oxi ✨ app");
        assert_eq!(state::our_user().long_name, owner);
        crate::jencore::update_policy(|policy| {
            policy.set(oximesh_meshcore::policy::FEATURE_NAME_SET, false)
        });

        // SET_DEVICE_PIN: the Meshtastic PIN; 0 is the default again.
        let pin = |pin: u32| {
            let mut frame = [code::CMD_SET_DEVICE_PIN, 0, 0, 0, 0];
            frame[1..].copy_from_slice(&pin.to_le_bytes());
            handle(&frame).frame
        };
        assert_eq!(pin(654_321).as_slice(), &[0]);
        assert_eq!(state::bluetooth_fixed_pin(), 654_321);
        assert_eq!(pin(12_345).as_slice(), &[1, code::ERR_CODE_ILLEGAL_ARG]);
        assert_eq!(pin(0).as_slice(), &[0]);
        assert_eq!(
            state::bluetooth_fixed_pin(),
            crate::defaults::default_config(crate::defaults::board_has_screen())
                .bluetooth()
                .unwrap()
                .fixed_pin
        );

        // SET_PATH_HASH_MODE: JenCore's path hash size.
        assert_eq!(
            handle(&[code::CMD_SET_PATH_HASH_MODE, 0, 1])
                .frame
                .as_slice(),
            &[0]
        );
        let size =
            state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).path_hash_size);
        assert_eq!(size, 2);
        assert_eq!(
            handle(&[code::CMD_SET_PATH_HASH_MODE, 0, 3])
                .frame
                .as_slice(),
            &[1, code::ERR_CODE_ILLEGAL_ARG]
        );
        handle(&[code::CMD_SET_PATH_HASH_MODE, 0, 0]);

        // Tuning: not configurable (ZephCore timing); FACTORY_RESET not yet.
        for command in [
            &[code::CMD_GET_TUNING_PARAMS][..],
            &[code::CMD_SET_TUNING_PARAMS, 0, 0, 0, 0, 0, 0, 0, 0][..],
            &b"\x33reset"[..],
        ] {
            assert_eq!(
                handle(command).frame.as_slice(),
                &[1, code::ERR_CODE_UNSUPPORTED_CMD]
            );
        }

        // SET_OTHER_PARAMS / SET_AUTOADD_CONFIG: kept, shown, applied.
        assert_eq!(
            handle(&[code::CMD_SET_OTHER_PARAMS, 1, 0x26, 1, 2])
                .frame
                .as_slice(),
            &[0]
        );
        assert_eq!(
            handle(&[code::CMD_SET_AUTOADD_CONFIG, 0x01, 90])
                .frame
                .as_slice(),
            &[0]
        );
        let me = handle(&[code::CMD_APP_START, 0, 0, 0, 0, 0, 0, 0, b'x']).frame;
        assert_eq!(&me[44..48], &[2, 1, 0x26, 1]);
        assert_eq!(
            handle(&[code::CMD_GET_AUTOADD_CONFIG]).frame.as_slice(),
            &[code::RESP_CODE_AUTOADD_CONFIG, 0x01, 64]
        );
        // Location shared: our ADVERTs carry the position entered in the
        // app, and never the node's own (GPS) one.
        assert_eq!(advert_position(), Some((40_416_775, -3_703_790)));
        with(|live| live.position = None);
        assert_eq!(
            advert_position(),
            None,
            "no entered position, nothing shared"
        );
        with(|live| live.position = Some((40_416_775, -3_703_790)));
        // Manual add without chat: a new friend is shown, not added.
        while take_push().is_some() {}
        let contacts = crate::jc_companion::contact_count();
        let mut other = repeater::Repeater::new();
        other.identity = repeater::Identity::from_seed(&[11; 32]);
        other.node_type = repeater::ADV_TYPE_CHAT;
        let len2 = other
            .build_advert(&mut advert, "Fay", 1_764_633_700, true)
            .unwrap();
        let mut import = heapless::Vec::<u8, 260>::new();
        import.push(code::CMD_IMPORT_CONTACT).unwrap();
        import.extend_from_slice(&advert[..len2]).unwrap();
        assert_eq!(handle(&import).frame.as_slice(), &[0]);
        assert_eq!(crate::jc_companion::contact_count(), contacts);
        let shown = take_push().unwrap();
        assert_eq!(shown[0], code::PUSH_CODE_NEW_ADVERT);
        assert_eq!(&shown[1..33], &other.identity.as_ref().unwrap().public_key);
        // Back to the defaults.
        handle(&[code::CMD_SET_OTHER_PARAMS, 0, 0, 0, 0]);
        handle(&[code::CMD_SET_AUTOADD_CONFIG, 0x03, 0]);
        assert_eq!(advert_position(), None);

        // Signing: data in two parts, signed with OxiCore's key.
        crate::jencore::with(|r| r.identity = repeater::Identity::from_seed(&[3; 32]));
        assert_eq!(
            handle(&[code::CMD_SIGN_FINISH]).frame.as_slice(),
            &[1, code::ERR_CODE_BAD_STATE]
        );
        let start = handle(&[code::CMD_SIGN_START]).frame;
        assert_eq!(start.as_slice(), &[19, 0, 0, 0x20, 0, 0]);
        assert_eq!(
            handle(&[code::CMD_SIGN_DATA, b'h', b'o']).frame.as_slice(),
            &[0]
        );
        assert_eq!(
            handle(&[code::CMD_SIGN_DATA, b'l', b'a']).frame.as_slice(),
            &[0]
        );
        let signed = handle(&[code::CMD_SIGN_FINISH]).frame;
        assert_eq!(signed[0], code::RESP_CODE_SIGNATURE);
        assert_eq!(&signed[1..], &ours.sign(b"hola"));

        // A TRACE back at its end: the hops' SNRs and ours go to the app.
        while take_push().is_some() {}
        let mut trace = [0u8; 16];
        trace[0] = (0x09 << 2) | 0x02;
        trace[1] = 2; // two SNRs gathered
        trace[2] = 20;
        trace[3] = 0xF8u8;
        trace[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        trace[8..12].copy_from_slice(&7u32.to_le_bytes());
        trace[12] = 0; // 1-byte hashes
        trace[13..15].copy_from_slice(&[0xA1, 0xB2]);
        let info = FrameInfo::parse(&trace[..15]).unwrap();
        trace_heard(&trace[..15], &info, 3.5);
        let push = take_push().unwrap();
        assert_eq!(
            push.as_slice(),
            &[0x89, 0, 2, 0, 0x78, 0x56, 0x34, 0x12, 7, 0, 0, 0, 0xA1, 0xB2, 20, 0xF8, 14]
        );
        // Halfway along its path it is not the app's yet.
        let mut halfway = trace;
        halfway[1] = 1;
        halfway[2..14].copy_from_slice(&trace[3..15]);
        let info = FrameInfo::parse(&halfway[..14]).unwrap();
        trace_heard(&halfway[..14], &info, 3.5);
        assert!(take_push().is_none());

        // RAW_CUSTOM at the end of its path: pushed once, with the signal.
        let raw = [(0x0F << 2) | 0x02, 0, 0xDE, 0xAD];
        let info = FrameInfo::parse(&raw).unwrap();
        data_heard(&raw, &info, 2.5, -70);
        assert_eq!(
            take_push().unwrap().as_slice(),
            &[0x84, 10, (-70i8) as u8, 0xFF, 0xDE, 0xAD]
        );
        data_heard(&raw, &info, 2.5, -70);
        assert!(take_push().is_none(), "the same packet again");
        // Flooded raw data is not upstream's to push.
        let flooded = [(0x0F << 2) | 0x01, 0, 0xBE, 0xEF];
        let info = FrameInfo::parse(&flooded).unwrap();
        data_heard(&flooded, &info, 2.5, -70);
        assert!(take_push().is_none());
        // Zero-hop CONTROL with bit 7: pushed; without it: not.
        let control = [(0x0B << 2) | 0x02, 0, 0x81, 7];
        let info = FrameInfo::parse(&control).unwrap();
        data_heard(&control, &info, -1.0, -100);
        assert_eq!(
            take_push().unwrap().as_slice(),
            &[0x8E, (-4i8) as u8, (-100i8) as u8, 0, 0x81, 7]
        );
        let quiet = [(0x0B << 2) | 0x02, 0, 0x01, 7];
        let info = FrameInfo::parse(&quiet).unwrap();
        data_heard(&quiet, &info, -1.0, -100);
        assert!(take_push().is_none());

        // SET_FLOOD_SCOPE_KEY: a key, unscoped, and back to the default.
        let mut scope = [0u8; 18];
        scope[0] = code::CMD_SET_FLOOD_SCOPE_KEY;
        scope[2..].copy_from_slice(&[7; 16]);
        assert_eq!(handle(&scope).frame.as_slice(), &[0]);
        assert_eq!(app_scope(), repeater::OwnScope::Key([7; 16]));
        assert_eq!(
            handle(&[code::CMD_SET_FLOOD_SCOPE_KEY, 1]).frame.as_slice(),
            &[0]
        );
        assert_eq!(app_scope(), repeater::OwnScope::Unscoped);
        assert_eq!(
            handle(&[code::CMD_SET_FLOOD_SCOPE_KEY, 0]).frame.as_slice(),
            &[0]
        );
        assert_eq!(app_scope(), repeater::OwnScope::Home);

        // GET_STATS: each type, and a bad one.
        assert_eq!(&handle(&[code::CMD_GET_STATS, 0]).frame[..2], &[24, 0]);
        assert_eq!(handle(&[code::CMD_GET_STATS, 0]).frame.len(), 11);
        assert_eq!(handle(&[code::CMD_GET_STATS, 1]).frame.len(), 14);
        let packets = handle(&[code::CMD_GET_STATS, 2]).frame;
        assert_eq!(&packets[..2], &[24, 2]);
        assert_eq!(packets.len(), 2 + 7 * 4);
        assert_eq!(
            handle(&[code::CMD_GET_STATS, 3]).frame.as_slice(),
            &[1, code::ERR_CODE_ILLEGAL_ARG]
        );

        // Contacts beyond the 32 in RAM go to the external flash and come
        // back when needed.
        #[cfg(feature = "ext-contacts")]
        {
            use crate::ext_contacts;
            state::install_ext_files(sec_files);
            ext_contacts::service();
            assert!(ext_contacts::active());
            let before = crate::jc_companion::contact_count();
            let key = |i: u8| {
                let mut key = [0x60 + i; 32];
                key[1] = i;
                key
            };
            let ram_before = crate::jc_companion::with_companion(|c| c.contacts.len());
            for i in 0..40u8 {
                let mut name = heapless::String::<16>::new();
                let _ = core::fmt::Write::write_fmt(&mut name, format_args!("Friend {i}"));
                crate::jc_companion::with_companion(|c| {
                    c.contacts.try_add(&key(i), &name, false);
                });
            }
            let on_flash = ext_contacts::count();
            assert!(on_flash >= 8, "pushed out: {on_flash}");
            assert_eq!(
                crate::jc_companion::contact_count(),
                before + 40,
                "none forgotten (RAM had {ram_before})"
            );
            // The flash task writes them, one file per key's first digit.
            ext_contacts::service();
            let files = critical_section::with(|cs| SEC.borrow(cs).borrow().len());
            assert!(files >= 1);
            // Found without coming back, and listed.
            let first = key(0);
            assert!(ext_contacts::holds(&first));
            let mut get = [0u8; 33];
            get[0] = code::CMD_GET_CONTACT_BY_KEY;
            get[1..].copy_from_slice(&first);
            let found = handle(&get).frame;
            assert_eq!(found[0], code::RESP_CODE_CONTACT);
            assert_eq!(&found[1..33], &first);
            let mut listing = Answer::to(&[code::CMD_GET_CONTACTS]);
            let start = listing.next().unwrap();
            let total = u32::from_le_bytes([start[1], start[2], start[3], start[4]]);
            let listed = core::iter::from_fn(|| listing.next())
                .filter(|frame| frame[0] == code::RESP_CODE_CONTACT)
                .count();
            assert_eq!(listed as u32, total, "RAM and flash, each once");
            assert_eq!(total, before + 40);
            // A send to it brings it back into RAM (another goes out).
            let num = ext_contacts::get(&first).unwrap().0.node_num;
            assert!(ext_contacts::promote_key(&first));
            let back = crate::jc_companion::with_companion(|c| c.contacts.by_key(&first).cloned());
            assert_eq!(back.unwrap().node_num, num, "same Meshtastic node");
            assert!(!ext_contacts::holds(&first));
            assert_eq!(crate::jc_companion::contact_count(), before + 40);
            // Removing one that is only on flash.
            let gone = (0..40u8).map(key).find(ext_contacts::holds).unwrap();
            let mut remove = [0u8; 33];
            remove[0] = code::CMD_REMOVE_CONTACT;
            remove[1..].copy_from_slice(&gone);
            assert_eq!(handle(&remove).frame.as_slice(), &[0]);
            assert!(!ext_contacts::holds(&gone));
            ext_contacts::service();
            assert_eq!(crate::jc_companion::contact_count(), before + 39);

            // A DM from a contact that is only on flash: it comes back into
            // RAM before OxiCore decodes the frame, and the text arrives.
            let friend = repeater::Identity::from_seed(&[21; 32]).unwrap();
            let mut advert = [0u8; repeater::MAX_FRAME_LEN];
            let mut relay = repeater::Repeater::new();
            relay.identity = Some(friend.clone());
            relay.node_type = repeater::ADV_TYPE_CHAT;
            let len = relay
                .build_advert(&mut advert, "Gardevoir", 1_764_633_800, false)
                .unwrap();
            crate::jc_companion::handle_frame(
                &advert[..len],
                Signal {
                    snr: 0.0,
                    rssi: 0,
                    frequency_error: 0.0,
                    coding_rate: 0,
                },
            );
            assert!(crate::jc_companion::with_companion(|c| c
                .contacts
                .by_key(&friend.public_key)
                .is_some()));
            for i in 40..80u8 {
                let mut name = heapless::String::<16>::new();
                let _ = core::fmt::Write::write_fmt(&mut name, format_args!("Friend {i}"));
                crate::jc_companion::with_companion(|c| {
                    c.contacts.try_add(&key(i), &name, false);
                });
            }
            assert!(
                ext_contacts::holds(&friend.public_key),
                "pushed out to flash"
            );
            ext_contacts::service();
            // The friend's side: knows us from our ADVERT, writes to us.
            let mut theirs = companion::Companion::new();
            theirs.set_identity(friend.private_key(), friend.public_key);
            let mut ours = repeater::Repeater::new();
            ours.identity = repeater::Identity::from_seed(&[3; 32]);
            ours.node_type = repeater::ADV_TYPE_CHAT;
            let len = ours
                .build_advert(&mut advert, "Snivy", 1_764_633_800, false)
                .unwrap();
            let Some(companion::Event::Node { num: us, .. }) =
                theirs.handle_frame(&advert[..len], core::iter::empty(), 0)
            else {
                panic!("they learn us");
            };
            let mut dm = [0u8; repeater::MAX_FRAME_LEN];
            let (dm_len, _) = theirs
                .direct_text(us, 1, "from the flash 🌸", 1_764_633_900, 0, 0, &mut dm)
                .unwrap();
            while with(|live| live.queue.pop()).is_some() {}
            crate::jc_companion::handle_frame(
                &dm[..dm_len],
                Signal {
                    snr: 4.0,
                    rssi: -80,
                    frequency_error: 0.0,
                    coding_rate: 5,
                },
            );
            assert!(!ext_contacts::holds(&friend.public_key), "back in RAM");
            let message = handle(&[code::CMD_SYNC_NEXT_MESSAGE]).frame;
            assert!(matches!(
                message[0],
                code::RESP_CODE_CONTACT_MSG_RECV | code::RESP_CODE_CONTACT_MSG_RECV_V3
            ));
            assert!(message.ends_with("from the flash 🌸".as_bytes()));
        }

        session_ended();
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.enabled = false)
        });
    }

    #[test]
    fn bandwidths_map_to_meshtastic_codes() {
        assert_eq!(bandwidth_code(62_500), 62);
        assert_eq!(bandwidth_code(31_250), 31);
        assert_eq!(bandwidth_code(7_800), 8);
        assert_eq!(bandwidth_code(125_000), 125);
        assert_eq!(bandwidth_code(250_000), 250);
    }

    #[test]
    fn utf8_text_is_cut_before_a_broken_character() {
        assert_eq!(utf8_prefix("añ".as_bytes()), "añ");
        assert_eq!(utf8_prefix(&"añ".as_bytes()[..2]), "a");
    }
}
