// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The OxiCore room server: a MeshCore room on this node, with an identity
//! of its own next to the node's, so the node stays a companion and a
//! repeater while it hosts the room (docs/oxicore-room-server.md).
//!
//! Not in C++ Nexus; designed with Jenny (2026-12-13):
//!
//! - Boards with PSRAM only: members, posts and buffers live there.
//! - Off until `JC ROOM ON`, which needs a room password or `OPEN`.
//! - The key and the settings are saved at once in their own file; the
//!   members and posts at most once an hour and before a graceful reboot.
//! - The MeshCore app on this node reaches its own room without the radio:
//!   frames between the two identities are handed over on the next tick.
//!
//! The protocol is `oximesh_meshcore::room`; this module sends, saves and
//! answers the status requests.

use core::cell::RefCell;

use critical_section::Mutex;
use heapless::Vec;
use oximesh_meshcore::admin::{self, ReplyTo, MAX_ANSWER};
use oximesh_meshcore::repeater::{self, Identity, OwnScope, MAX_FRAME_LEN};
use oximesh_meshcore::room::{self, Incoming, Member, Post, Room, Settings, StartError, View};
use oximesh_meshcore::{companion, FrameInfo, PayloadType};
use oximesh_store::lfs::Files;

use crate::state;

/// The room's identity and settings ([`Settings::encode`]).
pub const SETTINGS_FILE: &str = "/prefs/oxicore_room.bin";
/// Its members and posts ([`Room::encode`]).
pub const DATA_FILE: &str = "/prefs/oxicore_room_data.bin";
/// Members and posts are written at most this often (flash writes stay
/// rare), and before a graceful reboot.
const DATA_SAVE_MIN_MS: u32 = 60 * 60 * 1000;
/// Frames waiting to cross between the node's two identities.
const LOCAL_FRAMES: usize = 4;
/// The room's ADVERTs follow the node's own by this much.
const ADVERT_OFFSET_MS: u32 = 30_000;

/// A frame from one of our identities for the other. All zeros: empty.
#[derive(Clone, Copy)]
#[repr(C)]
struct LocalFrame {
    len: u16,
    to_room: u8,
    data: [u8; MAX_FRAME_LEN],
}

/// The room's key pair, from its seed.
#[derive(Clone, Copy)]
struct Keys {
    seed: [u8; 32],
    private: [u8; 64],
    key: [u8; 32],
}

/// Everything in PSRAM, there from the first `JC ROOM ON` (or from boot,
/// for a node that has a room).
struct Running {
    room: Room<'static>,
    /// The file being written or read.
    scratch: &'static mut [u8],
    scratch_len: usize,
    local: &'static mut [LocalFrame],
    /// The node's own key and the secret it shares with the room.
    main: Option<([u8; 32], [u8; 32])>,
    next_local_advert: u32,
    next_flood_advert: u32,
    data_dirty: bool,
    last_data_save_ms: u32,
}

struct Live {
    settings: Settings,
    keys: Option<Keys>,
    running: Option<Running>,
}

static LIVE: Mutex<RefCell<Live>> = Mutex::new(RefCell::new(Live {
    settings: Settings {
        on: false,
        open: false,
        name: heapless::String::new(),
        password: heapless::String::new(),
        admin_password: heapless::String::new(),
    },
    keys: None,
    running: None,
}));

fn with_live<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    critical_section::with(|cs| f(&mut LIVE.borrow(cs).borrow_mut()))
}

/// The running room, while it is switched on.
fn with_room<R>(f: impl FnOnce(&mut Running, &Settings, &Keys) -> R) -> Option<R> {
    with_live(|live| {
        if !live.settings.on {
            return None;
        }
        let keys = live.keys.as_ref()?;
        let running = live.running.as_mut()?;
        Some(f(running, &live.settings, keys))
    })
}

fn keys_from(seed: [u8; 32]) -> Option<Keys> {
    let identity = Identity::from_seed(&seed)?;
    Some(Keys {
        seed,
        private: identity.private_key(),
        key: identity.public_key,
    })
}

/// The PSRAM the room lives in; `None` on a board without (room for) it.
fn storage() -> Option<Running> {
    // SAFETY: all-zero bytes are an empty post, an unused member, an empty
    // local frame and plain bytes.
    let (members, posts, local, scratch) = unsafe {
        (
            state::psram_zeroed::<Member>(room::MEMBERS)?,
            state::psram_zeroed::<Post>(room::POSTS)?,
            state::psram_zeroed::<LocalFrame>(LOCAL_FRAMES)?,
            state::psram_zeroed::<u8>(room::DATA_FILE_MAX)?,
        )
    };
    let now = state::now_ms();
    Some(Running {
        room: Room::new(members, posts),
        scratch,
        scratch_len: 0,
        local,
        main: None,
        next_local_advert: 0,
        next_flood_advert: 0,
        data_dirty: false,
        last_data_save_ms: now,
    })
}

/// Boot: the saved identity and settings, and for a node that has a room
/// its members and posts.
pub fn load(files: &mut dyn Files) {
    let mut file = [0u8; room::SETTINGS_FILE_LEN];
    let loaded = match files.read(SETTINGS_FILE, &mut file) {
        Some(room::SETTINGS_FILE_LEN) => Settings::decode(&file),
        Some(_) => None,
        None => return,
    };
    let Some((settings, keys)) =
        loaded.and_then(|(settings, seed)| Some((settings, keys_from(seed)?)))
    else {
        state::log(format_args!("jencore room: {SETTINGS_FILE} rejected"));
        return;
    };
    let Some(mut running) = storage() else {
        state::log(format_args!("jencore room: no PSRAM, the room stays off"));
        // (No struct update syntax here: rustc 1.95 breaks on it.)
        let mut settings = settings;
        settings.on = false;
        with_live(|live| {
            live.settings = settings;
            live.keys = Some(keys);
        });
        return;
    };
    if let Some(len) = files.read(DATA_FILE, running.scratch) {
        if !running.room.decode(&running.scratch[..len]) {
            state::log(format_args!("jencore room: {DATA_FILE} rejected"));
        }
    }
    state::log(format_args!(
        "jencore room: {} member(s), {} post(s), {}",
        running.room.member_count(),
        running.room.post_count(),
        if settings.on { "on" } else { "off" }
    ));
    with_live(|live| {
        live.settings = settings;
        live.keys = Some(keys);
        live.running = Some(running);
    });
    arm_adverts();
}

/// Writes [`SETTINGS_FILE`].
pub fn save_settings(files: &mut dyn Files) -> bool {
    let Some(file) = with_live(|live| {
        live.keys
            .as_ref()
            .map(|keys| live.settings.encode(&keys.seed))
    }) else {
        return true;
    };
    files.write(SETTINGS_FILE, &file)
}

/// Writes [`DATA_FILE`]: encoded under the lock, written outside it (only
/// the storage task uses the scratch buffer after boot).
pub fn save_data(files: &mut dyn Files) -> bool {
    let scratch = with_live(|live| {
        let running = live.running.as_mut()?;
        running.scratch_len = running.room.encode(running.scratch);
        let scratch: *const [u8] = &running.scratch[..running.scratch_len];
        Some(scratch)
    });
    let Some(scratch) = scratch else {
        return true;
    };
    // SAFETY: the buffer is PSRAM placed for good; only this function
    // writes it, and only from the storage task.
    files.write(DATA_FILE, unsafe { &*scratch })
}

/// Asks for a write of changed members and posts; true when one was asked
/// for (before a graceful reboot).
pub fn flush_if_dirty() -> bool {
    let dirty = with_live(|live| {
        live.running
            .as_mut()
            .is_some_and(|running| core::mem::take(&mut running.data_dirty))
    });
    if dirty {
        with_live(|live| {
            if let Some(running) = live.running.as_mut() {
                running.last_data_save_ms = state::now_ms();
            }
        });
        state::request_save(state::SaveRequest::OxiCoreRoomData);
    }
    dirty
}

/// `JC ROOM`: what it shows.
pub fn view() -> View {
    with_live(|live| View {
        settings: live.settings.clone(),
        key: live.keys.as_ref().map(|keys| keys.key),
        members: live
            .running
            .as_ref()
            .map_or(0, |running| running.room.member_count() as u8),
        posts: live
            .running
            .as_ref()
            .map_or(0, |running| running.room.post_count() as u8),
    })
}

/// A fresh identity whose key starts with another byte than the node's own
/// (MeshCore addresses a datagram by that byte).
fn new_keys() -> Option<Keys> {
    let main = main_identity().map(|(_, key)| key[0]);
    for _ in 0..32 {
        let mut seed = [0u8; 32];
        state::random_bytes(&mut seed);
        if seed == [0; 32] {
            return None;
        }
        match keys_from(seed) {
            Some(keys) if Some(keys.key[0]) != main => return Some(keys),
            _ => {}
        }
    }
    None
}

/// `JC ROOM`: stores the settings and saves them at once. Switching on
/// makes the identity and takes the PSRAM the first time.
pub fn set(mut settings: Settings) -> Result<(), StartError> {
    if settings.on {
        if !settings.can_switch_on() {
            return Err(StartError::NoPassword);
        }
        // The memory first: a board without PSRAM gets no key either.
        if with_live(|live| live.running.is_none()) {
            let running = storage().ok_or(StartError::NoMemory)?;
            with_live(|live| live.running = Some(running));
        }
        if with_live(|live| live.keys.is_none()) {
            let keys = new_keys().ok_or(StartError::NoIdentity)?;
            with_live(|live| live.keys = Some(keys));
            state::log(format_args!("jencore room: identity created"));
        }
    }
    if settings.name.is_empty() {
        settings.name = default_name();
    }
    let (switched_on, evicted) = with_live(|live| {
        let switched_on = settings.on && !live.settings.on;
        // A new password or OPEN setting: members who joined under the old
        // one log in again; admins stay (Jenny, 2026-12-20).
        let access_changed =
            settings.password != live.settings.password || settings.open != live.settings.open;
        let evicted = match live.running.as_mut() {
            Some(running) if access_changed => running.room.evict_non_admins(),
            _ => 0,
        };
        live.settings = settings;
        (switched_on, evicted)
    });
    if evicted > 0 {
        state::log(format_args!(
            "jencore room: access changed, {evicted} member(s) must log in again"
        ));
    }
    if switched_on {
        arm_adverts();
    }
    state::request_save(state::SaveRequest::OxiCoreRoom);
    Ok(())
}

/// `<node name> Room`, cut to what an ADVERT holds.
fn default_name() -> heapless::String<{ room::NAME_LEN }> {
    let node = crate::jencore::advert_name();
    let mut keep = node.len().min(room::NAME_LEN - " Room".len());
    while !node.is_char_boundary(keep) {
        keep -= 1;
    }
    let mut name = heapless::String::new();
    let _ = name.push_str(&node[..keep]);
    let _ = name.push_str(" Room");
    name
}

/// `JC ROOM RESET`: every member out and every post gone.
pub fn reset() {
    with_live(|live| {
        if let Some(running) = live.running.as_mut() {
            running.room.reset();
            running.room.take_dirty();
            running.data_dirty = true;
        }
    });
    flush_if_dirty();
}

/// `JC ROOM POST`: a post by the room itself (upstream `addSystemPost`);
/// false while the room is off.
pub fn post(text: &str) -> bool {
    let epoch = state::epoch_now().unwrap_or(0);
    let now = state::now_ms();
    with_room(|running, _, keys| {
        running
            .room
            .add_post(&keys.key, text.as_bytes(), epoch, now);
    })
    .is_some()
}

/// The node's own MeshCore key pair.
fn main_identity() -> Option<([u8; 64], [u8; 32])> {
    crate::jc_admin::identity()
}

/// The next automatic ADVERTs: the node's intervals, a little after its
/// own.
pub(crate) fn arm_adverts() {
    let now = state::now_ms();
    let config = state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault));
    let next = |minutes: u16| now.wrapping_add(u32::from(minutes) * 60_000 + ADVERT_OFFSET_MS);
    with_live(|live| {
        if let Some(running) = live.running.as_mut() {
            running.next_local_advert = next(config.advert_local_min);
            running.next_flood_advert = next(config.advert_flood_min);
        }
    });
}

/// `JC ROOM ADVERT [LOCAL]` and the scheduled ones: the room's signed
/// ADVERT, as a room server, without a position. False while the room is
/// off, without a clock or without queue room.
pub fn advert_now(flood: bool) -> bool {
    let Some(now_s) = state::epoch_now() else {
        return false;
    };
    let Some((seed, name)) = with_room(|_, settings, keys| (keys.seed, settings.name.clone()))
    else {
        return false;
    };
    let Some(identity) = Identity::from_seed(&seed) else {
        return false;
    };
    let (path_len, tag) = crate::jencore::with(|repeater| {
        (
            flood.then(|| repeater.config.own_path_len_byte()),
            repeater.config.firmware_tag(),
        )
    });
    let mut frame = [0u8; MAX_FRAME_LEN];
    let len = repeater::advert_frame(
        &identity,
        repeater::ADV_TYPE_ROOM,
        None,
        tag,
        &name,
        now_s,
        path_len,
        &mut frame,
    );
    // The node's own app sees its room too.
    hand_over(&frame[..len], false);
    let queued = crate::jencore::queue_radio(&frame[..len], OwnScope::Home);
    if queued {
        state::log(format_args!(
            "jencore room: {} ADVERT queued",
            if flood { "flood" } else { "zero-hop" }
        ));
    }
    queued
}

/// Puts `frame` in the hand-over queue; false when it is full.
fn hand_over(frame: &[u8], to_room: bool) -> bool {
    with_live(|live| {
        let Some(running) = live.running.as_mut() else {
            return false;
        };
        let Some(slot) = running.local.iter_mut().find(|slot| slot.len == 0) else {
            return false;
        };
        slot.data[..frame.len()].copy_from_slice(frame);
        slot.len = frame.len() as u16;
        slot.to_room = u8::from(to_room);
        true
    })
}

/// One of the node's own frames, about to be queued for the radio: true
/// when it was for our own room and went there instead (a login, a post, a
/// request or a path from the node's app, or its ACK of a pushed post).
pub fn take_local(frame: &[u8]) -> bool {
    if frame.len() > MAX_FRAME_LEN || !with_live(|live| live.settings.on && live.running.is_some())
    {
        return false;
    }
    let Some(info) = FrameInfo::parse(frame) else {
        return false;
    };
    if info.payload_type == PayloadType::Ack {
        let Some(hash) = frame
            .get(info.header_len..info.header_len + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_le_bytes)
        else {
            return false;
        };
        return with_room(|running, _, _| {
            let ours = running.room.ack(hash);
            running.data_dirty |= running.room.take_dirty();
            ours
        })
        .unwrap_or(false);
    }
    if !matches!(
        info.payload_type,
        PayloadType::AnonymousRequest
            | PayloadType::Request
            | PayloadType::TextMessage
            | PayloadType::Path
    ) {
        return false;
    }
    let Some((main_key, secret, room_hash)) = main_secret() else {
        return false;
    };
    room::sealed_between(&secret, room_hash, &main_key, frame, &info) && hand_over(frame, true)
}

/// The node's own key, the secret it shares with the room (worked out
/// once per key) and the room key's first byte.
fn main_secret() -> Option<([u8; 32], [u8; 32], u8)> {
    let (_, main_key) = main_identity()?;
    let (cached, private, room_hash) = with_room(|running, _, keys| {
        (
            running.main.filter(|(key, _)| key == &main_key),
            keys.private,
            keys.key[0],
        )
    })?;
    if let Some((_, secret)) = cached {
        return Some((main_key, secret, room_hash));
    }
    // The key exchange runs outside the lock.
    let secret = companion::shared_secret(&private, &main_key)?;
    with_room(|running, _, _| running.main = Some((main_key, secret)));
    Some((main_key, secret, room_hash))
}

/// One of the room's frames for the member `to`: handed over when that is
/// the node's own app, else queued for the radio.
fn send(frame: &[u8], to: &[u8; 32], scope: OwnScope) -> bool {
    let local = main_identity().is_some_and(|(_, key)| &key == to);
    if local && hand_over(frame, false) {
        return true;
    }
    crate::jencore::queue_radio(frame, scope)
}

/// A received frame, before repeater admin and the companion: true when
/// it was for the room (a login, a post, a request, a member's path, the
/// ACK of a pushed post).
pub fn handle_frame(frame: &[u8], info: &FrameInfo, snr: f32, rssi: i32) -> bool {
    if !matches!(
        info.payload_type,
        PayloadType::AnonymousRequest
            | PayloadType::Request
            | PayloadType::TextMessage
            | PayloadType::Path
            | PayloadType::Ack
    ) {
        return false;
    }
    let Some((private, key)) = with_room(|_, _, keys| (keys.private, keys.key)) else {
        return false;
    };
    // The key exchange of a login runs before the lock, not in it.
    let anon_secret = admin::anon_secret(&private, &key, frame, info);
    let now = state::now_ms();
    let epoch = state::epoch_now().unwrap_or(0);
    let incoming = with_room(|running, settings, _| {
        let incoming = running.room.receive(
            anon_secret.as_ref(),
            &key,
            settings,
            frame,
            info,
            crate::jc_admin::uptime_s(),
            now,
            epoch,
        );
        running.data_dirty |= running.room.take_dirty();
        (incoming, running.room.logins.take_tripped())
    });
    let (incoming, limited) = incoming.unwrap_or((None, false));
    if limited {
        state::log(format_args!(
            "jencore room: 4 wrong passwords, logins ignored for up to 180 s"
        ));
    }
    let Some(incoming) = incoming else {
        return false;
    };
    answer(incoming, frame, info, &key, snr, rssi);
    true
}

#[inline(never)]
fn answer(incoming: Incoming, frame: &[u8], info: &FrameInfo, key: &[u8; 32], snr: f32, rssi: i32) {
    let mut data: Vec<u8, MAX_ANSWER> = Vec::new();
    let reply = match incoming {
        Incoming::Nothing => return,
        Incoming::Login { reply, permissions } => {
            state::log(format_args!(
                "jencore room: login {:02x}{:02x}{:02x}{:02x} perms={permissions}",
                reply.key[0], reply.key[1], reply.key[2], reply.key[3]
            ));
            let ok = Room::login_ok(
                crate::jc_admin::unique_timestamp(),
                permissions,
                state::random_u32(),
            );
            let _ = data.extend_from_slice(&ok);
            reply
        }
        Incoming::Request {
            reply,
            permissions,
            timestamp,
            data: request,
        } => {
            let _ = data.extend_from_slice(&timestamp.to_le_bytes());
            if !request_answer(permissions, &request, snr, rssi, &mut data) {
                return;
            }
            reply
        }
        Incoming::Ack(ack) => {
            let mut out = [0u8; MAX_FRAME_LEN];
            if let Some(len) = ack.frame(&mut out) {
                let scope = if ack.floods() {
                    crate::jc_admin::reply_scope(frame, info)
                } else {
                    OwnScope::Home
                };
                send(&out[..len], &ack.key, scope);
            }
            return;
        }
    };
    send_response(&reply, &data, frame, info, key[0]);
}

fn send_response(reply: &ReplyTo, data: &[u8], frame: &[u8], info: &FrameInfo, our_hash: u8) {
    let mut out = [0u8; MAX_FRAME_LEN];
    let Some(len) = reply.response(our_hash, data, &mut out) else {
        return;
    };
    let scope = if reply.floods() {
        crate::jc_admin::reply_scope(frame, info)
    } else {
        OwnScope::Home
    };
    if !send(&out[..len], &reply.key, scope) {
        state::log(format_args!("jencore room: answer not queued"));
    }
}

/// Upstream `handleRequest`, after the tag. False: no answer.
fn request_answer(
    permissions: u8,
    request: &[u8],
    snr: f32,
    rssi: i32,
    out: &mut Vec<u8, MAX_ANSWER>,
) -> bool {
    let at = |index: usize| request.get(index).copied().unwrap_or(0);
    let admin = permissions & admin::ROLE_MASK == admin::ROLE_ADMIN;
    match at(0) {
        admin::REQ_GET_STATUS => {
            // Upstream `ServerStats`: the repeater's first 48 bytes, then
            // the posts taken and pushed.
            let mut stats: Vec<u8, MAX_ANSWER> = Vec::new();
            crate::jc_admin::status(snr, rssi, &mut stats);
            let _ = out.extend_from_slice(&stats[..48]);
            let (posted, pushed) =
                with_room(|running, _, _| (running.room.posted, running.room.pushed))
                    .unwrap_or((0, 0));
            let _ = out.extend_from_slice(&posted.to_le_bytes());
            let _ = out.extend_from_slice(&pushed.to_le_bytes());
        }
        admin::REQ_GET_TELEMETRY => {
            // Cayenne LPP: channel 1, voltage (0.01 V), upstream's base
            // telemetry.
            let centivolts = state::device_telemetry().voltage_mv.unwrap_or(0) / 10;
            let centivolts = centivolts.min(u32::from(u16::MAX)) as u16;
            let _ = out.extend_from_slice(&[1, 116]);
            let _ = out.extend_from_slice(&centivolts.to_be_bytes());
        }
        admin::REQ_GET_ACCESS_LIST if admin && at(1) == 0 && at(2) == 0 => {
            with_room(|running, _, _| running.room.access_list(out));
        }
        _ => return false,
    }
    true
}

/// Radio loop tick: frames crossing between our two identities, the next
/// push, the automatic ADVERTs and the hourly save.
pub fn tick(now: u32) {
    if !with_live(|live| live.running.is_some()) {
        return;
    }
    deliver_local();
    let Some((key, save)) = with_room(|running, _, keys| {
        // A post by the room itself (`JC ROOM POST`) is noticed here.
        running.data_dirty |= running.room.take_dirty();
        let save =
            running.data_dirty && now.wrapping_sub(running.last_data_save_ms) >= DATA_SAVE_MIN_MS;
        (keys.key, save)
    }) else {
        return;
    };
    if save {
        flush_if_dirty();
    }
    if !crate::jencore::enabled() || !state::tx_enabled() {
        return;
    }
    // One of our frames at a time through the queue.
    if crate::jencore::with(|repeater| repeater.has_pending_own()) {
        return;
    }
    let flood_path_len = crate::jencore::with(|repeater| repeater.config.own_path_len_byte());
    let mut out = [0u8; MAX_FRAME_LEN];
    let attempt = state::random_u32() as u8;
    let pushed = with_room(|running, _, _| {
        running
            .room
            .push(key[0], now, attempt, flood_path_len, &mut out)
    })
    .flatten();
    if let Some(pushed) = pushed {
        send(&out[..pushed.len], &pushed.to, OwnScope::Home);
        return;
    }
    adverts(now);
}

fn adverts(now: u32) {
    let config = state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault));
    let passed = |at: u32| now.wrapping_sub(at) < 0x8000_0000;
    let Some((local_due, flood_due)) = with_room(|running, _, _| {
        (
            config.advert_local_min != 0 && passed(running.next_local_advert),
            config.advert_flood_min != 0 && passed(running.next_flood_advert),
        )
    }) else {
        return;
    };
    if !flood_due && !local_due {
        return;
    }
    // A flood reaches the neighbours too: it stands in for a due local one.
    if !advert_now(flood_due) {
        return;
    }
    with_room(|running, _, _| {
        if flood_due {
            running.next_flood_advert =
                now.wrapping_add(u32::from(config.advert_flood_min) * 60_000);
        }
        if config.advert_local_min != 0 {
            running.next_local_advert =
                now.wrapping_add(u32::from(config.advert_local_min) * 60_000);
        }
    });
}

/// Hands the waiting frames to the identity they are for, as if heard
/// with a perfect signal and no hops.
fn deliver_local() {
    // An answer may cross back in the same tick; no more than that.
    for _ in 0..2 * LOCAL_FRAMES {
        let mut frame = [0u8; MAX_FRAME_LEN];
        let taken = with_live(|live| {
            let slot = live
                .running
                .as_mut()?
                .local
                .iter_mut()
                .find(|slot| slot.len != 0)?;
            let len = usize::from(slot.len);
            frame[..len].copy_from_slice(&slot.data[..len]);
            slot.len = 0;
            Some((len, slot.to_room != 0))
        });
        let Some((len, to_room)) = taken else {
            return;
        };
        let frame = &frame[..len];
        if to_room {
            if let Some(info) = FrameInfo::parse(frame) {
                handle_frame(frame, &info, 0.0, 0);
            }
        } else {
            crate::jc_companion::handle_frame(
                frame,
                crate::jc_companion::Signal {
                    snr: 0.0,
                    rssi: 0,
                    frequency_error: 0.0,
                    coding_rate: 0,
                },
            );
        }
    }
}

#[cfg(all(test, feature = "mcapp-full"))]
mod tests {
    extern crate std;

    use super::*;
    use oximesh_meshcore::companion::{Companion, Event, TXT_FLAGS_SIGNED};
    use oximesh_meshcore_companion::code;
    use std::collections::HashMap;
    use std::string::String as StdString;
    use std::vec::Vec as StdVec;

    use crate::mc_companion::{handle, take_push};

    /// OxiCore's queued frames, as if each went on air.
    fn sent_frames() -> StdVec<StdVec<u8>> {
        let mut frames = StdVec::new();
        let mut out = [0u8; MAX_FRAME_LEN];
        while let Some((len, own)) = crate::jencore::take_due(&mut out) {
            crate::jencore::sent(own, 0, out[0]);
            frames.push(out[..len].to_vec());
        }
        frames
    }

    #[derive(Default)]
    struct MemFiles(HashMap<StdString, StdVec<u8>>);

    impl Files for MemFiles {
        fn visit(&mut self, _visit: &mut dyn FnMut(&str, u32)) {}
        fn size(&mut self, path: &str) -> Option<u32> {
            self.0.get(path).map(|file| file.len() as u32)
        }
        fn read(&mut self, path: &str, buf: &mut [u8]) -> Option<usize> {
            let file = self.0.get(path)?;
            buf[..file.len()].copy_from_slice(file);
            Some(file.len())
        }
        fn remove(&mut self, path: &str) -> bool {
            self.0.remove(path).is_some()
        }
        fn write(&mut self, path: &str, data: &[u8]) -> bool {
            self.0.insert(path.into(), data.to_vec());
            true
        }
        fn usage(&mut self) -> (u32, u32) {
            (0, 0)
        }
        fn is_nrf52(&self) -> bool {
            false
        }
    }

    /// The node's own MeshCore app joins the node's own room and posts,
    /// all without the radio; someone else logs in over the air and gets
    /// the post pushed; a reboot keeps the members and the posts.
    #[test]
    fn the_nodes_app_and_a_remote_member_share_the_room() {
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
        let ours = Identity::from_seed(&[3; 32]).unwrap();
        crate::jencore::with(|repeater| repeater.identity = Identity::from_seed(&[3; 32]));
        crate::jc_companion::with_companion(|companion| {
            companion.set_identity(ours.private_key(), ours.public_key)
        });
        crate::mc_companion::session_started();
        let _ = sent_frames();
        while take_push().is_some() {}

        // No PSRAM: no room.
        let wanted = Settings {
            on: true,
            open: false,
            name: room::name("Sala").unwrap(),
            password: admin::password("hola").unwrap(),
            admin_password: heapless::String::new(),
        };
        state::set_psram(0, 0);
        assert_eq!(set(wanted.clone()), Err(StartError::NoMemory));
        let psram: &'static mut [u64] = StdVec::leak(std::vec![0u64; 32 * 1024]);
        state::set_psram(psram.as_mut_ptr() as usize, core::mem::size_of_val(psram));
        assert_eq!(
            set(Settings {
                password: heapless::String::new(),
                ..wanted.clone()
            }),
            Err(StartError::NoPassword)
        );
        // (The host has no random source: the test brings the seed.)
        assert_eq!(set(wanted.clone()), Err(StartError::NoIdentity));
        with_live(|live| live.keys = keys_from([44; 32]));
        assert_eq!(set(wanted.clone()), Ok(()));
        let room_key = view().key.expect("the room has a key");
        assert_ne!(room_key[0], ours.public_key[0]);
        let signal = crate::jc_companion::Signal {
            snr: 5.0,
            rssi: -70,
            frequency_error: 0.0,
            coding_rate: 5,
        };

        // The room's ADVERT makes it a contact of the node's own app.
        let seed = with_live(|live| live.keys.unwrap().seed);
        let mut advert = [0u8; MAX_FRAME_LEN];
        let len = repeater::advert_frame(
            &Identity::from_seed(&seed).unwrap(),
            repeater::ADV_TYPE_ROOM,
            None,
            None,
            "Sala",
            1_764_633_600,
            None,
            &mut advert,
        );
        crate::jc_companion::handle_frame(&advert[..len], signal);

        // The app logs in: the login and its answer never reach the radio.
        let mut login = StdVec::from([code::CMD_SEND_LOGIN]);
        login.extend_from_slice(&room_key);
        login.extend_from_slice(b"hola");
        assert_eq!(handle(&login).frame[0], code::RESP_CODE_SENT);
        while take_push().is_some() {}
        let start = state::now_ms();
        tick(start);
        assert_eq!(view().members, 1);
        // The answer came as a path return: the path first, then the login.
        let pushes: StdVec<_> = core::iter::from_fn(take_push).collect();
        assert_eq!(pushes[0][0], code::PUSH_CODE_PATH_UPDATED);
        let push = pushes
            .iter()
            .find(|push| push[0] == code::PUSH_CODE_LOGIN_SUCCESS)
            .expect("the app hears the login answer");
        assert_eq!(&push[2..8], &room_key[..6]);

        // The app posts: stored, ACKed, still nothing on air.
        let mut text = StdVec::from([code::CMD_SEND_TXT_MSG, 0, 0]);
        // Newer than the login's timestamp, whatever clock another test set
        // (an older one would be a replay).
        text.extend_from_slice(&4_000_000_000u32.to_le_bytes());
        text.extend_from_slice(&room_key[..6]);
        text.extend_from_slice(b"hola sala");
        assert_eq!(handle(&text).frame[0], code::RESP_CODE_SENT);
        tick(start);
        tick(start);
        assert_eq!(view().posts, 1);
        assert!(
            sent_frames().is_empty(),
            "the node's own room needs no radio"
        );

        // Someone else logs in over the air.
        let them = Identity::from_seed(&[72; 32]).unwrap();
        let mut client = Companion::new();
        client.set_identity(them.private_key(), them.public_key);
        client.contacts.upsert(&room_key, "room");
        let mut plain = [0u8; 12];
        plain[..4].copy_from_slice(&50u32.to_le_bytes());
        plain[8..].copy_from_slice(b"hola");
        let mut frame = [0u8; MAX_FRAME_LEN];
        let len = client
            .anon_datagram(
                &room_key,
                &client.make_secret(&room_key).unwrap(),
                &plain,
                None,
                0,
                &mut frame,
            )
            .unwrap();
        let info = FrameInfo::parse(&frame[..len]).unwrap();
        assert!(handle_frame(&frame[..len], &info, 5.0, -70));
        // A wrong password: the room's, and no answer.
        plain[..4].copy_from_slice(&51u32.to_le_bytes());
        plain[8..].copy_from_slice(b"otra");
        let other = Identity::from_seed(&[92; 32]).unwrap();
        let mut stranger = Companion::new();
        stranger.set_identity(other.private_key(), other.public_key);
        let len = stranger
            .anon_datagram(
                &room_key,
                &stranger.make_secret(&room_key).unwrap(),
                &plain,
                None,
                0,
                &mut frame,
            )
            .unwrap();
        let info = FrameInfo::parse(&frame[..len]).unwrap();
        assert!(handle_frame(&frame[..len], &info, 5.0, -70));
        assert_eq!(view().members, 2);
        let frames = sent_frames();
        assert_eq!(frames.len(), 1, "one login answer");
        let _ = client.handle_frame(&frames[0], core::iter::empty(), 0);
        let ok = client.take_response().expect("login answer");
        // RESP_SERVER_LOGIN_OK, not an admin, read and write, level 1.
        assert_eq!(
            (ok.data[4], ok.data[6], ok.data[7], ok.data[12]),
            (0, 0, room::ROLE_READ_WRITE, room::VER_LEVEL)
        );

        // The post is pushed to them over the air, signed with its author.
        let mut pushed = StdVec::new();
        for step in 0..12u32 {
            tick(start.wrapping_add(10_000 + step * 1300));
            pushed.extend(sent_frames());
        }
        let post = pushed
            .iter()
            .find_map(
                |frame| match client.handle_frame(frame, core::iter::empty(), 0) {
                    Some(Event::DirectText {
                        text,
                        txt_type,
                        author,
                        ..
                    }) => Some((text, txt_type, author)),
                    _ => None,
                },
            )
            .expect("the post reached the remote member");
        assert_eq!(post.0.as_str(), "hola sala");
        assert_eq!(post.1, TXT_FLAGS_SIGNED);
        assert_eq!(post.2, ours.public_key[..4]);

        // A post by the room itself reaches the node's own app locally.
        assert!(post_from_room("aviso"));
        for step in 0..12u32 {
            tick(start.wrapping_add(40_000 + step * 1300));
        }
        let mut found = false;
        for _ in 0..8 {
            let message = handle(&[code::CMD_SYNC_NEXT_MESSAGE]).frame;
            if message[0] != code::RESP_CODE_CONTACT_MSG_RECV {
                break;
            }
            if message.ends_with(b"aviso") {
                assert_eq!(message[8], TXT_FLAGS_SIGNED);
                found = true;
            }
        }
        assert!(found, "the app got the room's own post");
        // The app's ACK crossed back too: nothing left for it.
        let left = with_room(|running, _, _| running.room.unsynced(&ours.public_key));
        assert_eq!(left, Some(0));

        // A reboot: both files, and everything is there again.
        let mut files = MemFiles::default();
        assert!(flush_if_dirty());
        assert!(save_settings(&mut files) && save_data(&mut files));
        with_live(|live| {
            live.settings = Settings::default();
            live.keys = None;
            live.running = None;
        });
        assert_eq!(view().key, None);
        load(&mut files);
        let after = view();
        assert_eq!(after.settings, wanted);
        assert_eq!(
            (after.key, after.members, after.posts),
            (Some(room_key), 2, 2)
        );

        // Review M-14c: a new advert interval moves the room's next
        // ADVERTs too, not only the node's.
        let intervals = state::with_nexus_vault(|vault| {
            let config = oximesh_nexus::jencore::config(vault);
            (config.advert_local_min, config.advert_flood_min)
        });
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.set_advert_intervals(240, 0))
        });
        let before = state::now_ms();
        crate::jencore::refresh_advert_schedule();
        let after = state::now_ms();
        let next = with_room(|running, _, _| running.next_local_advert).unwrap();
        let offset = next.wrapping_sub(240 * 60_000 + ADVERT_OFFSET_MS);
        assert!(offset.wrapping_sub(before) <= after.wrapping_sub(before));
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| {
                config.set_advert_intervals(intervals.0, intervals.1)
            })
        });

        // Off: its frames are nobody's again.
        assert_eq!(
            set(Settings {
                on: false,
                ..wanted
            }),
            Ok(())
        );
        let info = FrameInfo::parse(&frame[..len]).unwrap();
        assert!(!handle_frame(&frame[..len], &info, 5.0, -70));
        assert!(!post_from_room("nadie"));

        let _ = sent_frames();
        crate::mc_companion::session_ended();
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| config.enabled = false)
        });
        state::set_config(saved);
    }

    fn post_from_room(text: &str) -> bool {
        post(text)
    }
}
