// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! A MeshCore room server, as upstream's
//! (`examples/simple_room_server/MyMesh.cpp`): people log in with the room
//! password, post texts, and the server pushes every post to the other
//! members, one at a time, each waiting for its ACK.
//!
//! Not in C++ Nexus; designed with Jenny (2026-12-13). The room has its own
//! identity next to the node's (so the node stays a companion and a
//! repeater), it is off until a password is set or it is declared open,
//! members and posts survive a reboot, and an admin login gets no command
//! line (that is repeater admin's, on the node's own identity). This module
//! does the keys, the members, the posts and the framing; the node sends,
//! saves and answers the status requests.

use heapless::{String, Vec};
use sha2::{Digest, Sha256};

use crate::admin::{
    self, ReplyTo, Route, MAX_ANSWER, NO_PATH, PASSWORD_LEN, ROLE_ADMIN, ROLE_MASK,
};
use crate::companion::{self, MAX_CIPHER_LEN};
use crate::repeater::MAX_FRAME_LEN;
use crate::{FrameInfo, PayloadType, MAX_PATH_BYTES};

/// Members at once (upstream `MAX_CLIENTS`).
pub const MEMBERS: usize = 32;
/// Posts kept (upstream `MAX_UNSYNCED_POSTS` is 32).
pub const POSTS: usize = 64;
/// Upstream `MAX_POST_TEXT_LEN`.
pub const MAX_POST_LEN: usize = 160 - 9;
/// The room's name: what an ADVERT has room for.
pub const NAME_LEN: usize = 31;
/// Upstream `PERM_ACL_READ_WRITE`.
pub const ROLE_READ_WRITE: u8 = 2;
/// Upstream `FIRMWARE_VER_LEVEL` of the room server.
pub const VER_LEVEL: u8 = 1;
/// Upstream `REQ_TYPE_KEEP_ALIVE`.
pub const REQ_KEEP_ALIVE: u8 = 0x02;

// Upstream's timing.
const PUSH_NOTIFY_DELAY_MS: u32 = 2000;
const SYNC_PUSH_INTERVAL_MS: u32 = 1200;
const PUSH_ACK_TIMEOUT_FLOOD_MS: u32 = 12_000;
const PUSH_TIMEOUT_BASE_MS: u32 = 4000;
const PUSH_ACK_TIMEOUT_FACTOR_MS: u32 = 2000;
const POST_SYNC_DELAY_MS: u32 = 6000;
const MAX_PUSH_FAILURES: u8 = 3;

/// The settings file: magic, flags, the identity's seed, the name and the
/// two passwords.
pub const SETTINGS_FILE_LEN: usize = 4 + 1 + 32 + (NAME_LEN + 1) + 2 * (PASSWORD_LEN + 1);
const SETTINGS_MAGIC: &[u8; 4] = b"OXR1";

const MEMBER_RECORD: usize = 32 + 32 + 1 + 1 + MAX_PATH_BYTES + 4 + 4;
const DATA_MAGIC: &[u8; 4] = b"OXD1";
/// The largest members-and-posts file.
pub const DATA_FILE_MAX: usize =
    4 + 2 + MEMBERS * MEMBER_RECORD + POSTS * (32 + 4 + 1 + MAX_POST_LEN);

/// What the owner sets (`JC ROOM`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// The room answers and advertises.
    pub on: bool,
    /// Anyone may join, whatever password they send.
    pub open: bool,
    /// The name in its ADVERTs.
    pub name: String<NAME_LEN>,
    /// The room password: read and write.
    pub password: String<PASSWORD_LEN>,
    /// The admin password; empty: no admin logins.
    pub admin_password: String<PASSWORD_LEN>,
}

impl Settings {
    /// Whether the room may be switched on: it needs a password, or to be
    /// declared open (no default passwords, unlike upstream).
    pub fn can_switch_on(&self) -> bool {
        self.open || !self.password.is_empty()
    }

    /// The role `password` gives (upstream `onAnonDataRecv`); `None`: no
    /// answer.
    pub fn role_for(&self, password: &str) -> Option<u8> {
        if !self.admin_password.is_empty() && password == self.admin_password.as_str() {
            return Some(ROLE_ADMIN);
        }
        if !self.password.is_empty() && password == self.password.as_str() {
            return Some(ROLE_READ_WRITE);
        }
        self.open.then_some(ROLE_READ_WRITE)
    }

    /// The settings file, with the identity's `seed`.
    pub fn encode(&self, seed: &[u8; 32]) -> [u8; SETTINGS_FILE_LEN] {
        let mut out = [0u8; SETTINGS_FILE_LEN];
        out[..4].copy_from_slice(SETTINGS_MAGIC);
        out[4] = u8::from(self.on) | (u8::from(self.open) << 1);
        out[5..37].copy_from_slice(seed);
        let mut at = 37;
        for (text, room) in [
            (self.name.as_str(), NAME_LEN + 1),
            (self.password.as_str(), PASSWORD_LEN + 1),
            (self.admin_password.as_str(), PASSWORD_LEN + 1),
        ] {
            out[at..at + text.len()].copy_from_slice(text.as_bytes());
            at += room;
        }
        out
    }

    /// Reads [`Self::encode`]'s file: the settings and the seed.
    pub fn decode(file: &[u8]) -> Option<(Self, [u8; 32])> {
        if file.len() != SETTINGS_FILE_LEN || &file[..4] != SETTINGS_MAGIC || file[4] > 3 {
            return None;
        }
        let seed: [u8; 32] = file[5..37].try_into().ok()?;
        let text = |at: usize, room: usize| {
            let field = &file[at..at + room];
            let end = field.iter().position(|&b| b == 0)?;
            core::str::from_utf8(&field[..end]).ok()
        };
        let name_at = 37;
        let password_at = name_at + NAME_LEN + 1;
        let admin_at = password_at + PASSWORD_LEN + 1;
        Some((
            Self {
                on: file[4] & 1 != 0,
                open: file[4] & 2 != 0,
                name: name(text(name_at, NAME_LEN + 1)?)?,
                password: admin::password(text(password_at, PASSWORD_LEN + 1)?)?,
                admin_password: admin::password(text(admin_at, PASSWORD_LEN + 1)?)?,
            },
            seed,
        ))
    }
}

/// A room name: printable, at most [`NAME_LEN`] bytes.
pub fn name(text: &str) -> Option<String<NAME_LEN>> {
    if text.chars().any(char::is_control) {
        return None;
    }
    String::try_from(text).ok()
}

/// One post. All zeros: an empty place.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Post {
    author: [u8; 32],
    /// By our clock, never the same twice; 0: empty.
    timestamp: u32,
    len: u8,
    text: [u8; MAX_POST_LEN],
}

impl Post {
    /// An empty place.
    pub const EMPTY: Self = Self {
        author: [0; 32],
        timestamp: 0,
        len: 0,
        text: [0; MAX_POST_LEN],
    };

    fn text(&self) -> &[u8] {
        &self.text[..usize::from(self.len)]
    }
}

/// Upstream `ClientInfo` with its room part: someone who logged in. All
/// zeros is a valid (unused) member.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Member {
    key: [u8; 32],
    secret: [u8; 32],
    out_path: [u8; MAX_PATH_BYTES],
    /// Their clock at their last accepted frame (replay guard).
    last_timestamp: u32,
    /// Their clock at their last accepted request, counted on its own.
    last_request: u32,
    /// Our uptime (seconds, never 0) when we last heard them; 0: not since
    /// boot, so nothing is pushed to them yet.
    last_activity: u32,
    /// The newest post they have.
    sync_since: u32,
    /// The ACK the post we pushed is waiting for; 0: none.
    pending_ack: u32,
    push_timestamp: u32,
    ack_deadline_ms: u32,
    permissions: u8,
    out_path_len: u8,
    push_failures: u8,
}

impl Member {
    /// An unused member.
    pub const EMPTY: Self = Self {
        key: [0; 32],
        secret: [0; 32],
        out_path: [0; MAX_PATH_BYTES],
        last_timestamp: 0,
        last_request: 0,
        last_activity: 0,
        sync_since: 0,
        pending_ack: 0,
        push_timestamp: 0,
        ack_deadline_ms: 0,
        permissions: 0,
        out_path_len: NO_PATH,
        push_failures: 0,
    };

    fn is_admin(&self) -> bool {
        self.permissions & ROLE_MASK == ROLE_ADMIN
    }

    fn route(&self) -> Option<(u8, &[u8])> {
        (self.out_path_len != NO_PATH).then(|| {
            (
                self.out_path_len,
                &self.out_path[..companion::path_bytes(self.out_path_len)],
            )
        })
    }

    fn reply_route(&self, flood: bool, frame: &[u8], info: &FrameInfo) -> Route {
        if flood {
            let (path_len, path) = companion::path_of(frame, info);
            return Route::PathReturn(path_len, path);
        }
        match self.route() {
            Some((path_len, path)) => {
                Route::Direct(path_len, Vec::from_slice(path).unwrap_or_default())
            }
            None => Route::Flood,
        }
    }
}

/// An ACK for a member: upstream `createAck`, DIRECT along their path or a
/// flood.
#[derive(Clone, Debug)]
pub struct AckTo {
    /// The member's key.
    pub key: [u8; 32],
    hash: u32,
    /// A keep-alive's ACK ends with the posts still to come.
    extra: Option<u8>,
    route: Option<(u8, Vec<u8, MAX_PATH_BYTES>)>,
    hash_size_bits: u8,
}

impl AckTo {
    /// The ACK goes out as a flood.
    pub fn floods(&self) -> bool {
        self.route.is_none()
    }

    /// The ACK frame.
    pub fn frame(&self, out: &mut [u8; MAX_FRAME_LEN]) -> Option<usize> {
        let mut payload = [0u8; 5];
        payload[..4].copy_from_slice(&self.hash.to_le_bytes());
        let len = match self.extra {
            Some(extra) => {
                payload[4] = extra;
                5
            }
            None => 4,
        };
        let route = self.route.as_ref().map(|(len, path)| (*len, &path[..]));
        companion::routed(0x03, &payload[..len], route, self.hash_size_bits, out)
    }
}

/// What a frame for the room asks.
#[derive(Clone, Debug)]
pub enum Incoming {
    /// A login that passed: answer with [`Room::login_ok`].
    Login {
        /// Where the answer goes.
        reply: ReplyTo,
        /// The member's permissions.
        permissions: u8,
    },
    /// A member's request (status, telemetry, access list): its type, then
    /// its parameters.
    Request {
        /// Where the answer goes.
        reply: ReplyTo,
        /// The member's permissions.
        permissions: u8,
        /// The sender's timestamp, the answer's tag.
        timestamp: u32,
        /// Type and parameters.
        data: Vec<u8, MAX_ANSWER>,
    },
    /// A post (stored unless it was a retry) or a keep-alive: send the ACK.
    Ack(AckTo),
    /// Ours, and nothing to answer.
    Nothing,
}

/// A post on its way to a member ([`Room::push`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pushed {
    /// The frame's length.
    pub len: usize,
    /// It goes out as a flood.
    pub floods: bool,
    /// The member's key.
    pub to: [u8; 32],
}

/// The room: its members and posts, in storage the node hands in (PSRAM).
pub struct Room<'a> {
    members: &'a mut [Member],
    member_count: usize,
    posts: &'a mut [Post],
    /// Where the next post goes: the oldest place of the ring.
    next_post: usize,
    next_member: usize,
    next_push_ms: u32,
    newest_post_time: u32,
    newest_post_ms: u32,
    /// Posts taken since boot (upstream `n_posted`).
    pub posted: u16,
    /// Posts pushed since boot (upstream `n_post_push`).
    pub pushed: u16,
    dirty: bool,
    /// Wrong passwords ([`admin::LoginLimit`]).
    pub logins: admin::LoginLimit,
}

impl<'a> Room<'a> {
    /// An empty room in `members` and `posts` (zeroed storage is fine).
    pub fn new(members: &'a mut [Member], posts: &'a mut [Post]) -> Self {
        Self {
            members,
            member_count: 0,
            posts,
            next_post: 0,
            next_member: 0,
            next_push_ms: 0,
            newest_post_time: 0,
            newest_post_ms: 0,
            posted: 0,
            pushed: 0,
            dirty: false,
            logins: admin::LoginLimit::new(),
        }
    }

    /// Members in the list.
    pub fn member_count(&self) -> usize {
        self.member_count
    }

    /// Posts kept.
    pub fn post_count(&self) -> usize {
        self.posts.iter().filter(|post| post.timestamp != 0).count()
    }

    /// Everybody out and every post gone (`JC ROOM RESET`).
    pub fn reset(&mut self) {
        self.member_count = 0;
        self.next_member = 0;
        self.posts.fill(Post::EMPTY);
        self.next_post = 0;
        self.dirty = true;
    }

    /// Every member but the admins out: they log in again with the new
    /// password (Jenny, 2026-12-20: on a password or OPEN change). How
    /// many left.
    pub fn evict_non_admins(&mut self) -> usize {
        let mut kept = 0;
        for index in 0..self.member_count {
            if self.members[index].is_admin() {
                self.members[kept] = self.members[index];
                kept += 1;
            }
        }
        let evicted = self.member_count - kept;
        self.members[kept..self.member_count].fill(Member::EMPTY);
        self.member_count = kept;
        self.next_member = 0;
        self.dirty |= evicted > 0;
        evicted
    }

    /// True once after a change worth saving.
    pub fn take_dirty(&mut self) -> bool {
        core::mem::take(&mut self.dirty)
    }

    fn index_of(&self, key: &[u8; 32]) -> Option<usize> {
        self.members[..self.member_count]
            .iter()
            .position(|member| &member.key == key)
    }

    /// Upstream `putClient`: the member with `key`, taking the place of
    /// the least active one that is not an admin when the list is full.
    fn put(&mut self, key: &[u8; 32]) -> Option<usize> {
        if let Some(index) = self.index_of(key) {
            return Some(index);
        }
        let index = if self.member_count < self.members.len() {
            self.member_count += 1;
            self.member_count - 1
        } else {
            self.members
                .iter()
                .enumerate()
                .filter(|(_, member)| !member.is_admin())
                .min_by_key(|(_, member)| member.last_activity)
                .map(|(index, _)| index)?
        };
        self.members[index] = Member {
            key: *key,
            ..Member::EMPTY
        };
        Some(index)
    }

    /// One received frame. `None`: not for the room. `anon_secret` is
    /// [`admin::anon_secret`]'s for this frame with the room's key;
    /// `now_s` and `now_ms` are our uptime, `epoch` our clock (0: none).
    #[allow(clippy::too_many_arguments)]
    pub fn receive(
        &mut self,
        anon_secret: Option<&[u8; 32]>,
        our_key: &[u8; 32],
        settings: &Settings,
        frame: &[u8],
        info: &FrameInfo,
        now_s: u32,
        now_ms: u32,
        epoch: u32,
    ) -> Option<Incoming> {
        if !settings.on {
            return None;
        }
        let payload = frame.get(info.header_len..)?;
        if info.payload_type == PayloadType::Ack {
            // Upstream `onAckRecv`: no addressee, the hash says whose it is.
            let hash = u32::from_le_bytes(payload.get(..4)?.try_into().ok()?);
            return self.ack(hash).then_some(Incoming::Nothing);
        }
        if payload.first() != Some(&our_key[0]) {
            return None;
        }
        match info.payload_type {
            PayloadType::AnonymousRequest => {
                self.login(anon_secret?, settings, frame, info, now_s, now_ms)
            }
            PayloadType::Request | PayloadType::TextMessage | PayloadType::Path => {
                self.member_frame(frame, info, now_s, now_ms, epoch)
            }
            _ => None,
        }
    }

    /// Upstream `onAnonDataRecv`: their time, the newest post they have,
    /// the password.
    fn login(
        &mut self,
        secret: &[u8; 32],
        settings: &Settings,
        frame: &[u8],
        info: &FrameInfo,
        now_s: u32,
        now_ms: u32,
    ) -> Option<Incoming> {
        let payload = &frame[info.header_len..];
        if payload.len() < 1 + 32 + 2 + 16 {
            return None;
        }
        let key: [u8; 32] = payload[1..33].try_into().ok()?;
        let cipher = &payload[35..];
        if !cipher.len().is_multiple_of(16) || cipher.len() > MAX_CIPHER_LEN {
            return None;
        }
        if companion::hmac2(secret, cipher) != payload[33..35] {
            return None;
        }
        let mut plain = [0u8; MAX_CIPHER_LEN];
        let len = companion::aes_decrypt(secret, cipher, &mut plain);
        if len < 9 {
            return Some(Incoming::Nothing);
        }
        let timestamp = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
        let sync_since = u32::from_le_bytes([plain[4], plain[5], plain[6], plain[7]]);
        let password = admin::text_of(&plain[8..len]);
        if self.logins.blocked(now_s) {
            return Some(Incoming::Nothing);
        }
        // An empty password opens for someone already in the list, who
        // keeps their role and their place in the posts.
        let known = if password.is_empty() {
            self.index_of(&key)
        } else {
            None
        };
        let index = match known {
            Some(index) => {
                if timestamp <= self.members[index].last_timestamp {
                    return Some(Incoming::Nothing);
                }
                index
            }
            None => {
                let Some(role) = settings.role_for(password) else {
                    // Upstream: no answer, the client times out.
                    self.logins.failed(now_s);
                    return Some(Incoming::Nothing);
                };
                // A new member starts at timestamp 0, so only a timestamp-0
                // login fails the replay check below. Upstream takes the
                // slot first and leaves a member with an all-zero secret,
                // whose datagrams anyone can forge and whose pushed posts
                // anyone can read; refuse it before taking one.
                if timestamp == 0 {
                    return Some(Incoming::Nothing);
                }
                let Some(index) = self.put(&key) else {
                    return Some(Incoming::Nothing);
                };
                let member = &mut self.members[index];
                if timestamp <= member.last_timestamp {
                    return Some(Incoming::Nothing);
                }
                member.sync_since = sync_since;
                member.permissions = (member.permissions & !ROLE_MASK) | role;
                index
            }
        };
        let flood = admin::is_flood(info);
        let member = &mut self.members[index];
        member.secret = *secret;
        member.last_timestamp = timestamp;
        // A request older than the login is a replay.
        member.last_request = member.last_request.max(timestamp - 1);
        member.last_activity = now_s.max(1);
        member.pending_ack = 0;
        member.push_failures = 0;
        if flood {
            // Upstream: the path back is found again.
            member.out_path_len = NO_PATH;
        }
        let reply = ReplyTo {
            key,
            secret: *secret,
            route: member.reply_route(flood, frame, info),
            hash_size_bits: info.path_hash_size.saturating_sub(1) << 6,
        };
        let permissions = member.permissions;
        self.dirty = true;
        // The answer gets there before the first post.
        self.next_push_ms = now_ms.wrapping_add(PUSH_NOTIFY_DELAY_MS);
        Some(Incoming::Login { reply, permissions })
    }

    /// Upstream `onPeerDataRecv` / `onPeerPathRecv`: a frame from a member.
    fn member_frame(
        &mut self,
        frame: &[u8],
        info: &FrameInfo,
        now_s: u32,
        now_ms: u32,
        epoch: u32,
    ) -> Option<Incoming> {
        let payload = &frame[info.header_len..];
        let src = *payload.get(1)?;
        let mut plain = [0u8; MAX_CIPHER_LEN];
        let (index, len) = (0..self.member_count).find_map(|index| {
            let member = &self.members[index];
            if member.key[0] != src {
                return None;
            }
            companion::open_datagram(&member.secret, info.payload_type, frame, info, &mut plain)
                .map(|len| (index, len))
        })?;
        let flood = admin::is_flood(info);
        let hash_size_bits = info.path_hash_size.saturating_sub(1) << 6;
        let timestamp = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
        match info.payload_type {
            PayloadType::Path => {
                let path_len = plain[0];
                let n = companion::path_bytes(path_len);
                if !companion::valid_path_len(path_len) || 1 + n >= len {
                    return Some(Incoming::Nothing);
                }
                let member = &mut self.members[index];
                member.out_path[..n].copy_from_slice(&plain[1..1 + n]);
                member.out_path_len = path_len;
                member.last_activity = now_s.max(1);
                self.dirty = true;
                // An ACK may ride along (upstream `extra_type`).
                if plain[1 + n] == 0x03 && len >= 2 + n + 4 {
                    let at = 2 + n;
                    self.ack(u32::from_le_bytes([
                        plain[at],
                        plain[at + 1],
                        plain[at + 2],
                        plain[at + 3],
                    ]));
                }
                Some(Incoming::Nothing)
            }
            PayloadType::TextMessage if len > 5 => {
                let member = &mut self.members[index];
                // Only a post: plain text from someone who may write. A
                // command line is repeater admin's, not the room's.
                if plain[4] >> 2 != companion::TXT_FLAGS_PLAIN
                    || member.permissions & ROLE_MASK == admin::ROLE_GUEST
                    || !companion::valid_text(&plain[5..len])
                    || timestamp < member.last_timestamp
                {
                    return Some(Incoming::Nothing);
                }
                // The same timestamp again is a retry: ACKed, not stored twice.
                let retry = timestamp == member.last_timestamp;
                member.last_timestamp = timestamp;
                member.last_activity = now_s.max(1);
                member.push_failures = 0;
                let text_len = plain[5..len]
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(len - 5);
                // Upstream's ACK: the message as sent, then the writer's key.
                let hash = hash4(&plain[..5 + text_len], &member.key);
                let ack = AckTo {
                    key: member.key,
                    hash,
                    extra: None,
                    route: member
                        .route()
                        .map(|(len, path)| (len, Vec::from_slice(path).unwrap_or_default())),
                    hash_size_bits,
                };
                if !retry {
                    let author = member.key;
                    self.add_post(&author, &plain[5..5 + text_len], epoch, now_ms);
                }
                Some(Incoming::Ack(ack))
            }
            PayloadType::Request if len >= 5 => {
                let member = &mut self.members[index];
                if timestamp < member.last_request {
                    return Some(Incoming::Nothing);
                }
                member.last_request = timestamp;
                member.last_activity = now_s.max(1);
                member.push_failures = 0;
                if plain[4] == REQ_KEEP_ALIVE && !flood {
                    // The newest post they have, when they say so.
                    let since = u32::from_le_bytes([plain[5], plain[6], plain[7], plain[8]]);
                    if since > 0 {
                        member.sync_since = since;
                        self.dirty = true;
                    }
                    member.pending_ack = 0;
                    // Upstream: answered only along a known path.
                    let Some((path_len, path)) = member.route() else {
                        return Some(Incoming::Nothing);
                    };
                    let ack = AckTo {
                        key: member.key,
                        hash: hash4(&plain[..9], &member.key),
                        extra: None,
                        route: Some((path_len, Vec::from_slice(path).unwrap_or_default())),
                        hash_size_bits,
                    };
                    let key = member.key;
                    return Some(Incoming::Ack(AckTo {
                        extra: Some(self.unsynced(&key)),
                        ..ack
                    }));
                }
                let reply = ReplyTo {
                    key: member.key,
                    secret: member.secret,
                    route: member.reply_route(flood, frame, info),
                    hash_size_bits,
                };
                Some(Incoming::Request {
                    permissions: member.permissions,
                    timestamp,
                    data: Vec::from_slice(&plain[4..len.min(4 + MAX_ANSWER)]).unwrap_or_default(),
                    reply,
                })
            }
            _ => Some(Incoming::Nothing),
        }
    }

    /// Upstream `storePost`: `text` by `author` into the ring (cut to
    /// [`MAX_POST_LEN`]), with a timestamp newer than every post before.
    pub fn add_post(&mut self, author: &[u8; 32], text: &[u8], epoch: u32, now_ms: u32) {
        let len = text.len().min(MAX_POST_LEN);
        let post = &mut self.posts[self.next_post];
        *post = Post::EMPTY;
        post.author = *author;
        post.text[..len].copy_from_slice(&text[..len]);
        post.len = len as u8;
        self.newest_post_time = epoch.max(self.newest_post_time.wrapping_add(1)).max(1);
        post.timestamp = self.newest_post_time;
        self.newest_post_ms = now_ms;
        self.next_post = (self.next_post + 1) % self.posts.len();
        self.next_push_ms = now_ms.wrapping_add(PUSH_NOTIFY_DELAY_MS);
        self.posted = self.posted.wrapping_add(1);
        self.dirty = true;
    }

    /// Upstream `getUnsyncedCount`: posts `key` has still to get.
    pub fn unsynced(&self, key: &[u8; 32]) -> u8 {
        let Some(index) = self.index_of(key) else {
            return 0;
        };
        let since = self.members[index].sync_since;
        self.posts
            .iter()
            .filter(|post| post.timestamp > since && &post.author != key)
            .count() as u8
    }

    /// Upstream `processAck`: the member whose pushed post `hash` confirms
    /// has it now.
    pub fn ack(&mut self, hash: u32) -> bool {
        for member in &mut self.members[..self.member_count] {
            if member.pending_ack != 0 && member.pending_ack == hash {
                member.pending_ack = 0;
                member.push_failures = 0;
                member.sync_since = member.push_timestamp;
                self.dirty = true;
                return true;
            }
        }
        false
    }

    /// Upstream's push loop, one step when it is due: ACKs that timed out
    /// count as failures, then the next member in turn gets their next
    /// post. `attempt` is a random byte (it makes a retry a new packet).
    pub fn push(
        &mut self,
        our_hash: u8,
        now_ms: u32,
        attempt: u8,
        flood_path_len: u8,
        out: &mut [u8; MAX_FRAME_LEN],
    ) -> Option<Pushed> {
        let passed = |at: u32| now_ms.wrapping_sub(at) < 0x8000_0000;
        if self.member_count == 0 || !passed(self.next_push_ms) {
            return None;
        }
        for member in &mut self.members[..self.member_count] {
            if member.pending_ack != 0 && passed(member.ack_deadline_ms) {
                member.push_failures = member.push_failures.saturating_add(1);
                member.pending_ack = 0;
            }
        }
        let index = self.next_member % self.member_count;
        self.next_member = (index + 1) % self.member_count;
        let pushed = self.push_to(index, our_hash, now_ms, attempt, flood_path_len, out);
        // Nothing for this member: the next one's turn comes sooner.
        self.next_push_ms = now_ms.wrapping_add(if pushed.is_some() {
            SYNC_PUSH_INTERVAL_MS
        } else {
            SYNC_PUSH_INTERVAL_MS / 8
        });
        pushed
    }

    /// Upstream `pushPostToClient` for the oldest post member `index` has
    /// not got.
    fn push_to(
        &mut self,
        index: usize,
        our_hash: u8,
        now_ms: u32,
        attempt: u8,
        flood_path_len: u8,
        out: &mut [u8; MAX_FRAME_LEN],
    ) -> Option<Pushed> {
        let member = &self.members[index];
        if member.pending_ack != 0
            || member.last_activity == 0
            || member.push_failures >= MAX_PUSH_FAILURES
        {
            return None;
        }
        // The newest post waits a moment, so its writer's ACK goes first.
        let settled = now_ms.wrapping_sub(self.newest_post_ms) >= POST_SYNC_DELAY_MS;
        let post = (0..self.posts.len())
            .map(|k| &self.posts[(self.next_post + k) % self.posts.len()])
            .find(|post| {
                post.timestamp > member.sync_since
                    && post.author != member.key
                    && (settled || post.timestamp != self.newest_post_time)
            })?;
        let mut plain = [0u8; 9 + MAX_POST_LEN];
        plain[..4].copy_from_slice(&post.timestamp.to_le_bytes());
        plain[4] = (companion::TXT_FLAGS_SIGNED << 2) | (attempt & 3);
        plain[5..9].copy_from_slice(&post.author[..4]);
        let len = 9 + post.text().len();
        plain[9..len].copy_from_slice(post.text());
        let route = member.route();
        let frame_len = admin::sealed(
            &member.secret,
            0x02,
            member.key[0],
            our_hash,
            &plain[..len],
            route,
            flood_path_len,
            out,
        )?;
        let timeout = match route {
            Some((path_len, _)) => {
                PUSH_TIMEOUT_BASE_MS + PUSH_ACK_TIMEOUT_FACTOR_MS * (u32::from(path_len & 63) + 1)
            }
            None => PUSH_ACK_TIMEOUT_FLOOD_MS,
        };
        let pushed = Pushed {
            len: frame_len,
            floods: route.is_none(),
            to: member.key,
        };
        let (hash, timestamp) = (hash4(&plain[..len], &member.key), post.timestamp);
        let member = &mut self.members[index];
        // 0 means "none waiting": a hash of 0 (one in four billion) is
        // counted as a failure and pushed again.
        member.pending_ack = hash;
        member.push_timestamp = timestamp;
        member.ack_deadline_ms = now_ms.wrapping_add(timeout);
        self.pushed = self.pushed.wrapping_add(1);
        Some(pushed)
    }

    /// Upstream's login answer: our time, `RESP_SERVER_LOGIN_OK`, the
    /// admin flag (2: a guest), the permissions, four random bytes and
    /// the firmware level.
    pub fn login_ok(now_unique: u32, permissions: u8, random: u32) -> [u8; 13] {
        let mut out = [0u8; 13];
        out[..4].copy_from_slice(&now_unique.to_le_bytes());
        out[6] = match permissions {
            0 => 2,
            _ if permissions & ROLE_MASK == ROLE_ADMIN => 1,
            _ => 0,
        };
        out[7] = permissions;
        out[8..12].copy_from_slice(&random.to_le_bytes());
        out[12] = VER_LEVEL;
        out
    }

    /// Upstream `REQ_TYPE_GET_ACCESS_LIST`: each admin's key prefix and
    /// permissions, after the four tag bytes already in `out`.
    pub fn access_list(&self, out: &mut Vec<u8, MAX_ANSWER>) {
        for member in &self.members[..self.member_count] {
            if !member.is_admin() || out.len() + 7 > MAX_ANSWER {
                continue;
            }
            let _ = out.extend_from_slice(&member.key[..6]);
            let _ = out.push(member.permissions);
        }
    }

    /// The members-and-posts file into `out` ([`DATA_FILE_MAX`] is always
    /// enough): its length.
    pub fn encode(&self, out: &mut [u8]) -> usize {
        let posts = self.post_count();
        out[..4].copy_from_slice(DATA_MAGIC);
        out[4] = self.member_count as u8;
        out[5] = posts as u8;
        let mut at = 6;
        for member in &self.members[..self.member_count] {
            let record = &mut out[at..at + MEMBER_RECORD];
            record[..32].copy_from_slice(&member.key);
            record[32..64].copy_from_slice(&member.secret);
            record[64] = member.permissions;
            record[65] = member.out_path_len;
            record[66..66 + MAX_PATH_BYTES].copy_from_slice(&member.out_path);
            let tail = 66 + MAX_PATH_BYTES;
            record[tail..tail + 4].copy_from_slice(&member.last_timestamp.to_le_bytes());
            record[tail + 4..tail + 8].copy_from_slice(&member.sync_since.to_le_bytes());
            at += MEMBER_RECORD;
        }
        // Oldest first, so the ring fills again in the same order.
        for k in 0..self.posts.len() {
            let post = &self.posts[(self.next_post + k) % self.posts.len()];
            if post.timestamp == 0 {
                continue;
            }
            out[at..at + 32].copy_from_slice(&post.author);
            out[at + 32..at + 36].copy_from_slice(&post.timestamp.to_le_bytes());
            out[at + 36] = post.len;
            out[at + 37..at + 37 + post.text().len()].copy_from_slice(post.text());
            at += 37 + post.text().len();
        }
        at
    }

    /// Reads [`Self::encode`]'s file into an empty room; false (and still
    /// empty) when it is not one. Nobody is pushed to before they are
    /// heard again.
    pub fn decode(&mut self, file: &[u8]) -> bool {
        self.reset();
        self.dirty = false;
        let loaded = self.decode_into(file).is_some();
        if !loaded {
            self.reset();
            self.dirty = false;
        }
        loaded
    }

    fn decode_into(&mut self, file: &[u8]) -> Option<()> {
        if file.get(..4)? != DATA_MAGIC {
            return None;
        }
        let members = usize::from(*file.get(4)?);
        let posts = usize::from(*file.get(5)?);
        if members > self.members.len() || posts > self.posts.len() {
            return None;
        }
        let mut at = 6;
        for index in 0..members {
            let record = file.get(at..at + MEMBER_RECORD)?;
            let out_path_len = record[65];
            if out_path_len != NO_PATH && !companion::valid_path_len(out_path_len) {
                return None;
            }
            let tail = 66 + MAX_PATH_BYTES;
            let last_timestamp = u32::from_le_bytes(record[tail..tail + 4].try_into().ok()?);
            self.members[index] = Member {
                key: record[..32].try_into().ok()?,
                secret: record[32..64].try_into().ok()?,
                permissions: record[64],
                out_path_len,
                out_path: record[66..tail].try_into().ok()?,
                last_timestamp,
                last_request: last_timestamp,
                sync_since: u32::from_le_bytes(record[tail + 4..tail + 8].try_into().ok()?),
                ..Member::EMPTY
            };
            at += MEMBER_RECORD;
        }
        self.member_count = members;
        for index in 0..posts {
            let head = file.get(at..at + 37)?;
            let len = usize::from(head[36]);
            if len > MAX_POST_LEN {
                return None;
            }
            let timestamp = u32::from_le_bytes(head[32..36].try_into().ok()?);
            if timestamp == 0 {
                return None;
            }
            let text = file.get(at + 37..at + 37 + len)?;
            let post = &mut self.posts[index];
            post.author = head[..32].try_into().ok()?;
            post.timestamp = timestamp;
            post.len = len as u8;
            post.text[..len].copy_from_slice(text);
            self.newest_post_time = self.newest_post_time.max(timestamp);
            at += 37 + len;
        }
        self.next_post = posts % self.posts.len();
        (at == file.len()).then_some(())
    }
}

/// Whether `frame` is a datagram from `sender` for the node whose key
/// starts with `dest`, sealed with the `secret` those two share: what the
/// node's own app sends its own room. Only the MAC is checked.
pub fn sealed_between(
    secret: &[u8; 32],
    dest: u8,
    sender: &[u8; 32],
    frame: &[u8],
    info: &FrameInfo,
) -> bool {
    let Some(payload) = frame.get(info.header_len..) else {
        return false;
    };
    if payload.first() != Some(&dest) {
        return false;
    }
    let (mac, cipher) = match info.payload_type {
        PayloadType::AnonymousRequest if payload.len() >= 35 && payload[1..33] == sender[..] => {
            (&payload[33..35], &payload[35..])
        }
        PayloadType::Request | PayloadType::TextMessage | PayloadType::Path
            if payload.len() >= 4 && payload[1] == sender[0] =>
        {
            (&payload[2..4], &payload[4..])
        }
        _ => return false,
    };
    !cipher.is_empty() && companion::hmac2(secret, cipher) == mac
}

/// What `JC ROOM` shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// The settings.
    pub settings: Settings,
    /// The room's public key, once it has one.
    pub key: Option<[u8; 32]>,
    /// Members in the list.
    pub members: u8,
    /// Posts kept.
    pub posts: u8,
}

/// Why the room could not be switched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    /// Neither a room password nor declared open.
    NoPassword,
    /// No PSRAM (or none left) for the members and posts.
    NoMemory,
    /// No identity could be made (no entropy).
    NoIdentity,
}

/// SHA-256(`data` | `key`)[..4], upstream's ACK hash.
fn hash4(data: &[u8], key: &[u8; 32]) -> u32 {
    let mut sha = Sha256::new();
    sha.update(data);
    sha.update(key);
    let digest = sha.finalize();
    u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::companion::{Companion, Event};
    use crate::repeater::Identity;

    fn identity(byte: u8) -> Identity {
        (byte..)
            .find_map(|byte| Identity::from_seed(&[byte; 32]))
            .unwrap()
    }

    /// A companion as a member's app: it builds what the app sends and
    /// reads what the room sends.
    fn client_of(identity: &Identity, room: &Identity) -> Companion {
        let mut companion = Companion::new();
        companion.set_identity(identity.private_key(), identity.public_key);
        companion.contacts.upsert(&room.public_key, "room");
        companion
    }

    fn settings() -> Settings {
        Settings {
            on: true,
            open: false,
            name: name("Sala").unwrap(),
            password: admin::password("hola").unwrap(),
            admin_password: admin::password("secreto").unwrap(),
        }
    }

    struct Storage {
        members: [Member; MEMBERS],
        posts: [Post; POSTS],
    }

    fn storage() -> std::boxed::Box<Storage> {
        std::boxed::Box::new(Storage {
            members: [Member::EMPTY; MEMBERS],
            posts: [Post::EMPTY; POSTS],
        })
    }

    fn login_frame(
        client: &Companion,
        room: &Identity,
        timestamp: u32,
        since: u32,
        password: &str,
        route: Option<(u8, &[u8])>,
    ) -> ([u8; MAX_FRAME_LEN], usize) {
        let mut plain = [0u8; 8 + PASSWORD_LEN];
        plain[..4].copy_from_slice(&timestamp.to_le_bytes());
        plain[4..8].copy_from_slice(&since.to_le_bytes());
        plain[8..8 + password.len()].copy_from_slice(password.as_bytes());
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = client
            .anon_datagram(
                &room.public_key,
                &client.make_secret(&room.public_key).unwrap(),
                &plain[..8 + password.len()],
                route,
                0,
                &mut out,
            )
            .unwrap();
        (out, len)
    }

    fn post_frame(
        client: &mut Companion,
        room: &Identity,
        timestamp: u32,
        text: &str,
    ) -> ([u8; MAX_FRAME_LEN], usize) {
        let mut plain = [0u8; 5 + MAX_POST_LEN];
        plain[..4].copy_from_slice(&timestamp.to_le_bytes());
        plain[5..5 + text.len()].copy_from_slice(text.as_bytes());
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = client
            .contact_datagram(
                &room.public_key,
                0x02,
                &plain[..5 + text.len()],
                Some((0, &[])),
                0,
                &mut out,
            )
            .unwrap();
        (out, len)
    }

    fn receive(
        room: &mut Room,
        us: &Identity,
        settings: &Settings,
        frame: &[u8],
        now_ms: u32,
    ) -> Option<Incoming> {
        let info = FrameInfo::parse(frame).unwrap();
        let secret = admin::anon_secret(&us.private_key(), &us.public_key, frame, &info);
        room.receive(
            secret.as_ref(),
            &us.public_key,
            settings,
            frame,
            &info,
            now_ms / 1000,
            now_ms,
            1_800_000_000 + now_ms / 1000,
        )
    }

    /// Logs `client` in with `password` over a zero-hop DIRECT frame.
    fn join(
        room: &mut Room,
        us: &Identity,
        client: &Companion,
        timestamp: u32,
        password: &str,
    ) -> u8 {
        let (frame, len) = login_frame(client, us, timestamp, 0, password, Some((0, &[])));
        match receive(room, us, &settings(), &frame[..len], 0) {
            Some(Incoming::Login { permissions, .. }) => permissions,
            other => panic!("no login: {other:?}"),
        }
    }

    /// The member's path to us is known once they sent it.
    fn learn_path(room: &mut Room, key: &[u8; 32]) {
        let index = room.index_of(key).unwrap();
        room.members[index].out_path_len = 0;
    }

    #[test]
    fn the_settings_file_round_trips() {
        let settings = settings();
        let seed = [7u8; 32];
        assert_eq!(
            Settings::decode(&settings.encode(&seed)),
            Some((settings, seed))
        );
        assert_eq!(
            Settings::decode(&Settings::default().encode(&[0; 32])),
            Some((Settings::default(), [0; 32]))
        );
        assert!(Settings::decode(&[0; SETTINGS_FILE_LEN]).is_none());
        assert!(name("a\nb").is_none());
        assert!(name("0123456789012345678901234567890x").is_none());
    }

    #[test]
    fn a_room_needs_a_password_or_to_be_open() {
        let mut room = Settings::default();
        assert!(!room.can_switch_on());
        assert_eq!(room.role_for(""), None);
        room.password = admin::password("hola").unwrap();
        assert!(room.can_switch_on());
        assert_eq!(room.role_for("hola"), Some(ROLE_READ_WRITE));
        assert_eq!(room.role_for("otra"), None);
        // No admin password: no admin logins, not even with an empty one.
        assert_eq!(room.role_for(""), None);
        room.admin_password = admin::password("secreto").unwrap();
        assert_eq!(room.role_for("secreto"), Some(ROLE_ADMIN));
        let open = Settings {
            open: true,
            ..Settings::default()
        };
        assert!(open.can_switch_on());
        assert_eq!(open.role_for(""), Some(ROLE_READ_WRITE));
        assert_eq!(open.role_for("whatever"), Some(ROLE_READ_WRITE));
    }

    #[test]
    fn a_flood_login_is_answered_with_a_path_return() {
        let us = identity(1);
        let them = identity(40);
        let mut client = client_of(&them, &us);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        let (frame, len) = login_frame(&client, &us, 1000, 0, "hola", None);
        let Some(Incoming::Login { reply, permissions }) =
            receive(&mut room, &us, &settings(), &frame[..len], 0)
        else {
            panic!("no login");
        };
        assert_eq!(permissions, ROLE_READ_WRITE);
        assert!(reply.floods());
        assert_eq!(room.member_count(), 1);
        let answer = Room::login_ok(5000, permissions, 0x1122_3344);
        assert_eq!((answer[4], answer[6], answer[7], answer[12]), (0, 0, 2, 1));
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = reply.response(us.public_key[0], &answer, &mut out).unwrap();
        let _ = client.handle_frame(&out[..len], core::iter::empty(), 0);
        assert_eq!(client.take_learned_path().unwrap().key, us.public_key);
        assert_eq!(&client.take_response().unwrap().data[..13], &answer);

        // The same login again is a replay; a wrong password gets no answer
        // and no place in the list.
        assert!(matches!(
            receive(&mut room, &us, &settings(), &frame[..len.max(1)], 0),
            None | Some(Incoming::Nothing)
        ));
        let other = client_of(&identity(80), &us);
        let (frame, len) = login_frame(&other, &us, 1000, 0, "otra", None);
        assert!(matches!(
            receive(&mut room, &us, &settings(), &frame[..len], 0),
            Some(Incoming::Nothing)
        ));
        assert_eq!(room.member_count(), 1);
        // The room off: not ours at all.
        let off = Settings {
            on: false,
            ..settings()
        };
        let (frame, len) = login_frame(&other, &us, 1001, 0, "hola", None);
        assert!(receive(&mut room, &us, &off, &frame[..len], 0).is_none());
    }

    #[test]
    fn a_timestamp_zero_login_leaves_no_zero_secret_member() {
        let us = identity(1);
        let client = client_of(&identity(40), &us);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        let (frame, len) = login_frame(&client, &us, 0, 0, "hola", None);
        assert!(matches!(
            receive(&mut room, &us, &settings(), &frame[..len], 0),
            Some(Incoming::Nothing)
        ));
        assert_eq!(room.member_count(), 0);
    }

    #[test]
    fn a_post_is_acked_and_pushed_to_the_others() {
        let us = identity(1);
        let (ana, ben) = (identity(40), identity(80));
        let mut ana_app = client_of(&ana, &us);
        let mut ben_app = client_of(&ben, &us);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        assert_eq!(
            join(&mut room, &us, &ana_app, 1000, "hola"),
            ROLE_READ_WRITE
        );
        assert_eq!(join(&mut room, &us, &ben_app, 1000, "secreto"), ROLE_ADMIN);
        learn_path(&mut room, &ana.public_key);
        learn_path(&mut room, &ben.public_key);

        // Ana posts: ACKed with upstream's hash, along her path.
        let (frame, len) = post_frame(&mut ana_app, &us, 2000, "buenas");
        let Some(Incoming::Ack(ack)) = receive(&mut room, &us, &settings(), &frame[..len], 10_000)
        else {
            panic!("no ACK");
        };
        assert!(!ack.floods());
        let mut out = [0u8; MAX_FRAME_LEN];
        let ack_len = ack.frame(&mut out).unwrap();
        let expected = companion::ack_hash(2000, 0, "buenas", &ana.public_key);
        assert_eq!(&out[ack_len - 4..ack_len], &expected.to_le_bytes());
        assert_eq!((room.post_count(), room.posted), (1, 1));
        assert_eq!(room.unsynced(&ben.public_key), 1);
        assert_eq!(room.unsynced(&ana.public_key), 0, "not her own post");

        // Her retry (the same timestamp) is ACKed again, not stored twice;
        // an older timestamp is a replay.
        assert!(matches!(
            receive(&mut room, &us, &settings(), &frame[..len], 10_500),
            Some(Incoming::Ack(_))
        ));
        assert_eq!(room.post_count(), 1);
        let (old, old_len) = post_frame(&mut ana_app, &us, 1500, "vieja");
        assert!(matches!(
            receive(&mut room, &us, &settings(), &old[..old_len], 10_600),
            Some(Incoming::Nothing)
        ));
        assert_eq!(room.post_count(), 1);
        // A garbled post is neither stored nor ACKed.
        let (bad, bad_len) = post_frame(&mut ana_app, &us, 2001, "a\u{1}b");
        assert!(matches!(
            receive(&mut room, &us, &settings(), &bad[..bad_len], 10_700),
            Some(Incoming::Nothing)
        ));
        assert_eq!(room.post_count(), 1);

        // Not pushed while the post is fresh; then to Ben, never to Ana.
        let mut pushes = std::vec::Vec::new();
        for step in 0..40u32 {
            let now = 12_600 + step * 200;
            if let Some(pushed) = room.push(us.public_key[0], now, 1, 0, &mut out) {
                pushes.push((now, pushed, out));
            }
        }
        assert_eq!(pushes.len(), 1, "one push, then it waits for the ACK");
        let (at, pushed, frame) = &pushes[0];
        assert!(*at >= 16_000, "the newest post waits 6 s");
        assert_eq!((pushed.to, pushed.floods), (ben.public_key, false));
        let Some(Event::DirectText {
            text,
            txt_type,
            author,
            ack,
            ..
        }) = ben_app.handle_frame(&frame[..pushed.len], core::iter::empty(), 0)
        else {
            panic!("Ben's app did not read the post");
        };
        assert_eq!(text.as_str(), "buenas");
        assert_eq!(txt_type, companion::TXT_FLAGS_SIGNED);
        assert_eq!(author, ana.public_key[..4]);

        // Ben's ACK moves his place on: nothing left for him.
        let ack = ack.unwrap();
        assert!(matches!(
            receive(&mut room, &us, &settings(), &ack, 21_000),
            Some(Incoming::Nothing)
        ));
        assert_eq!(room.unsynced(&ben.public_key), 0);
        for step in 0..20u32 {
            assert!(room
                .push(us.public_key[0], 22_000 + step * 200, 1, 0, &mut out)
                .is_none());
        }
        assert_eq!(room.pushed, 1);
        // Someone else's ACK is not ours.
        let stray = companion::encode_ack(0x0BAD_F00D, 0);
        assert!(receive(&mut room, &us, &settings(), &stray, 23_000).is_none());
    }

    #[test]
    fn three_missed_acks_stop_the_pushes_until_the_member_is_heard() {
        let us = identity(1);
        let (ana, ben) = (identity(40), identity(80));
        let mut ana_app = client_of(&ana, &us);
        let mut ben_app = client_of(&ben, &us);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        join(&mut room, &us, &ana_app, 1000, "hola");
        join(&mut room, &us, &ben_app, 1000, "hola");
        learn_path(&mut room, &ben.public_key);
        let (frame, len) = post_frame(&mut ana_app, &us, 2000, "hola");
        receive(&mut room, &us, &settings(), &frame[..len], 0);

        let mut out = [0u8; MAX_FRAME_LEN];
        let mut pushes = 0;
        for step in 0..600u32 {
            if room
                .push(us.public_key[0], 6000 + step * 200, step as u8, 0, &mut out)
                .is_some()
            {
                pushes += 1;
            }
        }
        assert_eq!(pushes, 3);
        // A keep-alive from Ben: he is back, and the post goes out again.
        let (frame, len, _) = {
            let mut frame = [0u8; MAX_FRAME_LEN];
            let (len, ack) = ben_app
                .keep_alive(&us.public_key, 3000, (0, &[]), &mut frame)
                .unwrap();
            (frame, len, ack)
        };
        assert!(matches!(
            receive(&mut room, &us, &settings(), &frame[..len], 130_000),
            Some(Incoming::Ack(_))
        ));
        let again = (0..20u32).any(|step| {
            room.push(us.public_key[0], 131_000 + step * 200, 0, 0, &mut out)
                .is_some()
        });
        assert!(again);
    }

    #[test]
    fn a_keep_alive_is_acked_with_the_posts_to_come() {
        let us = identity(1);
        let (ana, ben) = (identity(40), identity(80));
        let mut ana_app = client_of(&ana, &us);
        let mut ben_app = client_of(&ben, &us);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        join(&mut room, &us, &ana_app, 1000, "hola");
        join(&mut room, &us, &ben_app, 1000, "hola");
        for (at, text) in [(2000, "una"), (2001, "dos")] {
            let (frame, len) = post_frame(&mut ana_app, &us, at, text);
            receive(&mut room, &us, &settings(), &frame[..len], 0);
        }
        let mut frame = [0u8; MAX_FRAME_LEN];
        let (len, expected) = ben_app
            .keep_alive(&us.public_key, 3000, (0, &[]), &mut frame)
            .unwrap();
        // Without a path back there is no answer (upstream).
        assert!(matches!(
            receive(&mut room, &us, &settings(), &frame[..len], 1000),
            Some(Incoming::Nothing)
        ));
        learn_path(&mut room, &ben.public_key);
        let (len, expected2) = ben_app
            .keep_alive(&us.public_key, 3001, (0, &[]), &mut frame)
            .unwrap();
        assert_ne!(expected, expected2);
        let Some(Incoming::Ack(ack)) = receive(&mut room, &us, &settings(), &frame[..len], 2000)
        else {
            panic!("no ACK");
        };
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = ack.frame(&mut out).unwrap();
        assert_eq!(&out[len - 5..len - 1], &expected2.to_le_bytes());
        assert_eq!(out[len - 1], 2, "two posts to come");
    }

    /// Jenny, 2026-12-21: 4 wrong passwords in 180 s, then every login is
    /// ignored until the window ends.
    #[test]
    fn wrong_passwords_stop_room_logins_for_the_window() {
        let us = identity(1);
        let ana = client_of(&identity(40), &us);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        let login = |room: &mut Room, at: u32, password: &str, now_ms: u32| {
            let (frame, len) = login_frame(&ana, &us, at, 0, password, Some((0, &[])));
            matches!(
                receive(room, &us, &settings(), &frame[..len], now_ms),
                Some(Incoming::Login { .. })
            )
        };
        for try_ in 1..=4u32 {
            assert!(!login(&mut room, 1000 + try_, "nope", try_ * 10_000));
        }
        assert!(room.logins.take_tripped());
        assert!(
            !login(&mut room, 1005, "hola", 60_000),
            "right one ignored too"
        );
        assert!(login(&mut room, 1006, "hola", 200_000));
        assert_eq!(room.member_count(), 1);
    }

    #[test]
    fn an_access_change_evicts_all_but_the_admins() {
        let us = identity(1);
        let (ana, ben, cai) = (identity(40), identity(80), identity(120));
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        join(&mut room, &us, &client_of(&ana, &us), 1000, "hola");
        join(&mut room, &us, &client_of(&ben, &us), 1000, "secreto");
        join(&mut room, &us, &client_of(&cai, &us), 1000, "hola");
        room.take_dirty();
        assert_eq!(room.member_count(), 3);
        assert_eq!(room.evict_non_admins(), 2);
        assert!(room.take_dirty());
        assert_eq!(room.member_count(), 1);
        let mut list: Vec<u8, MAX_ANSWER> = Vec::new();
        room.access_list(&mut list);
        assert_eq!(&list[..6], &ben.public_key[..6], "the admin stays");
        assert_eq!(room.evict_non_admins(), 0);
        assert!(!room.take_dirty());
    }

    #[test]
    fn members_and_posts_survive_the_file() {
        let us = identity(1);
        let (ana, ben) = (identity(40), identity(80));
        let mut ana_app = client_of(&ana, &us);
        let ben_app = client_of(&ben, &us);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        join(&mut room, &us, &ana_app, 1000, "hola");
        join(&mut room, &us, &ben_app, 1000, "secreto");
        learn_path(&mut room, &ben.public_key);
        for (at, text) in [(2000, "una"), (2001, "dos"), (2002, "")] {
            let (frame, len) = post_frame(&mut ana_app, &us, at, text);
            receive(&mut room, &us, &settings(), &frame[..len], 0);
        }
        assert!(room.take_dirty());
        assert!(!room.take_dirty());
        let mut file = std::vec![0u8; DATA_FILE_MAX];
        let len = room.encode(&mut file);
        assert!(len < DATA_FILE_MAX);

        let mut store2 = storage();
        let mut loaded = Room::new(&mut store2.members, &mut store2.posts);
        assert!(loaded.decode(&file[..len]));
        assert!(!loaded.take_dirty());
        // The empty text is a post too, as upstream.
        assert_eq!((loaded.member_count(), loaded.post_count()), (2, 3));
        assert_eq!(loaded.unsynced(&ben.public_key), 3);
        let mut list: Vec<u8, MAX_ANSWER> = Vec::new();
        loaded.access_list(&mut list);
        assert_eq!(&list[..6], &ben.public_key[..6], "only the admin");
        assert_eq!(list.len(), 7);
        // Nobody has been heard since the boot: nothing is pushed yet.
        let mut out = [0u8; MAX_FRAME_LEN];
        assert!((0..40u32).all(|step| loaded
            .push(us.public_key[0], 60_000 + step * 200, 0, 0, &mut out)
            .is_none()));
        // Ben comes back with an empty password: still the admin, still three
        // posts to get, and they are pushed along his saved path.
        let (frame, flen) = login_frame(&ben_app, &us, 5000, 0, "", Some((0, &[])));
        let Some(Incoming::Login { permissions, reply }) =
            receive(&mut loaded, &us, &settings(), &frame[..flen], 70_000)
        else {
            panic!("no login");
        };
        assert_eq!(permissions, ROLE_ADMIN);
        assert!(!reply.floods());
        let pushed = (0..40u32)
            .find_map(|step| loaded.push(us.public_key[0], 72_000 + step * 200, 0, 0, &mut out))
            .expect("a push");
        assert_eq!((pushed.to, pushed.floods), (ben.public_key, false));
        // A new post is newer than the loaded ones, whatever the clock says.
        loaded.add_post(&us.public_key, b"sistema", 0, 80_000);
        assert_eq!(loaded.unsynced(&ben.public_key), 4);

        // A cut or foreign file leaves the room empty.
        assert!(!loaded.decode(&file[..len - 1]));
        assert_eq!((loaded.member_count(), loaded.post_count()), (0, 0));
        assert!(!loaded.decode(b"nope"));
    }

    #[test]
    fn the_oldest_post_makes_room_and_the_list_keeps_its_admins() {
        let us = identity(1);
        let mut store = storage();
        let mut room = Room::new(&mut store.members, &mut store.posts);
        for n in 0..POSTS as u32 + 3 {
            room.add_post(&us.public_key, &n.to_le_bytes(), 1000, n);
        }
        assert_eq!(room.post_count(), POSTS);
        let oldest = &room.posts[room.next_post];
        assert_eq!(oldest.text(), &3u32.to_le_bytes());
        // A long text is cut to what a post holds.
        room.add_post(&us.public_key, &[b'x'; 200], 0, 0);
        let newest = &room.posts[(room.next_post + POSTS - 1) % POSTS];
        assert_eq!(newest.text().len(), MAX_POST_LEN);

        let admin = client_of(&identity(40), &us);
        assert_eq!(join(&mut room, &us, &admin, 1000, "secreto"), ROLE_ADMIN);
        for n in 0..MEMBERS as u8 + 4 {
            let member = client_of(&identity(100 + n), &us);
            join(&mut room, &us, &member, 1000, "hola");
        }
        assert_eq!(room.member_count(), MEMBERS);
        assert!(room.index_of(&identity(40).public_key).is_some());
    }
}
