//! Remote administration of this node over MeshCore, the server side of
//! upstream's repeater (`examples/simple_repeater/MyMesh.cpp`, `ClientACL`):
//! a login with the admin or guest password (`ANON_REQ`), then requests
//! (`REQ`), command lines (`TXT_MSG`) and the path back (`PATH`) from the
//! clients that logged in.
//!
//! Not in C++ Nexus; designed with Jenny (2026-12-12): each password has
//! its own enable bit, both off until set, and the client list lives in
//! RAM only (nothing is written on a login; after a reboot clients log in
//! again). This module does the keys, the client list and the framing; the
//! node answers the requests.

use heapless::{String, Vec};

use crate::companion::{self, MAX_CIPHER_LEN};
use crate::repeater::MAX_FRAME_LEN;
use crate::{FrameInfo, PayloadType, RouteType, MAX_PATH_BYTES};

/// Upstream `PERM_ACL_ROLE_MASK`.
pub const ROLE_MASK: u8 = 3;
/// Upstream `PERM_ACL_GUEST`.
pub const ROLE_GUEST: u8 = 0;
/// Upstream `PERM_ACL_ADMIN`.
pub const ROLE_ADMIN: u8 = 3;
/// Upstream `NodePrefs::password` holds 15 characters.
pub const PASSWORD_LEN: usize = 15;
/// Clients kept (upstream `MAX_CLIENTS` is 32; ours live in RAM).
pub const CLIENTS: usize = 8;
/// Upstream `OUT_PATH_UNKNOWN`.
pub const NO_PATH: u8 = 0xFF;
/// Upstream `FIRMWARE_VER_LEVEL`.
pub const VER_LEVEL: u8 = 2;

/// Upstream `REQ_TYPE_GET_STATUS`.
pub const REQ_GET_STATUS: u8 = 0x01;
/// Upstream `REQ_TYPE_GET_TELEMETRY_DATA`.
pub const REQ_GET_TELEMETRY: u8 = 0x03;
/// Upstream `REQ_TYPE_GET_ACCESS_LIST`.
pub const REQ_GET_ACCESS_LIST: u8 = 0x05;
/// Upstream `REQ_TYPE_GET_NEIGHBOURS`.
pub const REQ_GET_NEIGHBOURS: u8 = 0x06;
/// Upstream `REQ_TYPE_GET_OWNER_INFO`.
pub const REQ_GET_OWNER_INFO: u8 = 0x07;
/// Upstream `ANON_REQ_TYPE_REGIONS`.
pub const ANON_REGIONS: u8 = 0x01;
/// Upstream `ANON_REQ_TYPE_OWNER`.
pub const ANON_OWNER: u8 = 0x02;
/// Upstream `ANON_REQ_TYPE_BASIC`.
pub const ANON_BASIC: u8 = 0x03;

/// The longest answer to a request (upstream `reply_data`, less the
/// cipher's padding).
pub const MAX_ANSWER: usize = 160;
/// The longest command line or reply text.
pub const MAX_TEXT: usize = companion::MAX_TEXT_LEN;

const FILE_MAGIC: &[u8; 4] = b"JCA\x01";
/// The access file: magic, the enable bits, both passwords NUL padded.
pub const FILE_LEN: usize = 4 + 1 + 2 * (PASSWORD_LEN + 1);
const BIT_ADMIN: u8 = 0x01;
const BIT_GUEST: u8 = 0x02;

/// Who may log in: the two passwords and their enable bits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// Admin logins are answered (needs a password).
    pub admin_enabled: bool,
    /// Guest logins are answered (an empty password lets anyone in, as
    /// upstream's default).
    pub guest_enabled: bool,
    /// The admin password.
    pub admin_password: String<PASSWORD_LEN>,
    /// The guest password.
    pub guest_password: String<PASSWORD_LEN>,
}

impl Access {
    /// Nobody can log in.
    pub fn is_off(&self) -> bool {
        !self.admin_on() && !self.guest_enabled
    }

    /// Admin logins work: enabled, and there is a password.
    pub fn admin_on(&self) -> bool {
        self.admin_enabled && !self.admin_password.is_empty()
    }

    /// Upstream `handleLoginReq`: the role `password` opens, the admin
    /// password first.
    pub fn role_for(&self, password: &str) -> Option<u8> {
        if self.admin_on() && password == self.admin_password.as_str() {
            Some(ROLE_ADMIN)
        } else if self.guest_enabled && password == self.guest_password.as_str() {
            Some(ROLE_GUEST)
        } else {
            None
        }
    }

    /// `client`'s role is still switched on (the roles between guest and
    /// admin, which only `setperm` gives, have no switch).
    fn allows(&self, client: &Client) -> bool {
        match client.permissions & ROLE_MASK {
            ROLE_ADMIN => self.admin_on(),
            ROLE_GUEST => self.guest_enabled,
            _ => true,
        }
    }

    /// The access file.
    pub fn encode(&self) -> [u8; FILE_LEN] {
        let mut out = [0u8; FILE_LEN];
        out[..4].copy_from_slice(FILE_MAGIC);
        out[4] =
            u8::from(self.admin_enabled) * BIT_ADMIN + u8::from(self.guest_enabled) * BIT_GUEST;
        out[5..5 + self.admin_password.len()].copy_from_slice(self.admin_password.as_bytes());
        let guest = 5 + PASSWORD_LEN + 1;
        out[guest..guest + self.guest_password.len()]
            .copy_from_slice(self.guest_password.as_bytes());
        out
    }

    /// Reads [`Self::encode`]'s file.
    pub fn decode(file: &[u8]) -> Option<Self> {
        if file.len() != FILE_LEN || &file[..4] != FILE_MAGIC {
            return None;
        }
        let guest = 5 + PASSWORD_LEN + 1;
        Some(Self {
            admin_enabled: file[4] & BIT_ADMIN != 0,
            guest_enabled: file[4] & BIT_GUEST != 0,
            admin_password: password(text_of(&file[5..5 + PASSWORD_LEN]))?,
            guest_password: password(text_of(&file[guest..guest + PASSWORD_LEN]))?,
        })
    }
}

/// `text` as a password: at most 15 bytes, no control characters (a login
/// whose first byte is below a space is another request).
pub fn password(text: &str) -> Option<String<PASSWORD_LEN>> {
    if text.bytes().any(|byte| byte < b' ') {
        return None;
    }
    String::try_from(text).ok()
}

/// The text up to the first NUL (its valid UTF-8 start).
pub(crate) fn text_of(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    match core::str::from_utf8(&bytes[..end]) {
        Ok(text) => text,
        Err(error) => core::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
    }
}

/// Upstream `ClientInfo`: someone who logged in.
#[derive(Clone, Debug)]
pub struct Client {
    /// Their public key.
    pub key: [u8; 32],
    secret: [u8; 32],
    /// Upstream `permissions`: the role in the low two bits.
    pub permissions: u8,
    /// The path back to them ([`NO_PATH`]: flood).
    pub out_path_len: u8,
    out_path: [u8; MAX_PATH_BYTES],
    /// Their clock at their last accepted frame (replay guard).
    last_timestamp: u32,
    /// Our uptime at it, in seconds.
    last_activity: u32,
}

impl Client {
    /// Upstream `isAdmin`.
    pub fn is_admin(&self) -> bool {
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
}

/// Upstream `RateLimiter`: at most `max` in each window of `secs`.
#[derive(Clone, Copy, Debug)]
pub struct RateLimiter {
    start: u32,
    secs: u32,
    max: u16,
    count: u16,
}

impl RateLimiter {
    /// `max` every `secs` seconds.
    pub const fn new(max: u16, secs: u32) -> Self {
        Self {
            start: 0,
            secs,
            max,
            count: 0,
        }
    }

    /// Counts one more at `now` (seconds); false past the limit.
    pub fn allow(&mut self, now: u32) -> bool {
        if self.count != 0 && now.wrapping_sub(self.start) < self.secs {
            self.count = self.count.saturating_add(1);
            self.count <= self.max
        } else {
            self.start = now;
            self.count = 1;
            true
        }
    }
}

/// How an answer travels (upstream `chooseReplyRoute`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// The request was a flood: a `PATH` return carrying the answer and the
    /// path the request took.
    PathReturn(u8, Vec<u8, MAX_PATH_BYTES>),
    /// DIRECT along this path.
    Direct(u8, Vec<u8, MAX_PATH_BYTES>),
    /// No path known: a flood.
    Flood,
}

/// Where the answer to one request goes.
#[derive(Clone, Debug)]
pub struct ReplyTo {
    /// The requester's key.
    pub key: [u8; 32],
    pub(crate) secret: [u8; 32],
    pub(crate) route: Route,
    /// Their path hash size, in a path length byte's top bits.
    pub(crate) hash_size_bits: u8,
}

impl ReplyTo {
    /// The answer goes out as a flood (the caller scopes it as upstream's
    /// `sendFloodReply`).
    pub fn floods(&self) -> bool {
        !matches!(self.route, Route::Direct(..))
    }

    /// Upstream `createPathReturn` / `createDatagram` of a `RESPONSE` with
    /// `data`, routed as the request asks.
    pub fn response(
        &self,
        our_hash: u8,
        data: &[u8],
        out: &mut [u8; MAX_FRAME_LEN],
    ) -> Option<usize> {
        let dest = self.key[0];
        match &self.route {
            Route::PathReturn(path_len, path) => {
                let mut plain = [0u8; MAX_CIPHER_LEN];
                let len = 1 + path.len() + 1 + data.len();
                if len > MAX_CIPHER_LEN {
                    return None;
                }
                plain[0] = *path_len;
                plain[1..1 + path.len()].copy_from_slice(path);
                plain[1 + path.len()] = 0x01;
                plain[2 + path.len()..len].copy_from_slice(data);
                sealed(
                    &self.secret,
                    0x08,
                    dest,
                    our_hash,
                    &plain[..len],
                    None,
                    self.hash_size_bits,
                    out,
                )
            }
            Route::Direct(path_len, path) => sealed(
                &self.secret,
                0x01,
                dest,
                our_hash,
                data,
                Some((*path_len, path)),
                0,
                out,
            ),
            Route::Flood => sealed(
                &self.secret,
                0x01,
                dest,
                our_hash,
                data,
                None,
                self.hash_size_bits,
                out,
            ),
        }
    }
}

/// Upstream `createDatagram`: `dest | src | MAC | AES blocks` as
/// `payload_type`, DIRECT along `route` or flooded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sealed(
    secret: &[u8; 32],
    payload_type: u8,
    dest: u8,
    src: u8,
    plain: &[u8],
    route: Option<(u8, &[u8])>,
    flood_path_len: u8,
    out: &mut [u8; MAX_FRAME_LEN],
) -> Option<usize> {
    if plain.len() > MAX_CIPHER_LEN {
        return None;
    }
    let mut payload = [0u8; 4 + MAX_CIPHER_LEN];
    let len = companion::aes_encrypt(secret, plain, &mut payload[4..]);
    if len == 0 {
        return None;
    }
    payload[0] = dest;
    payload[1] = src;
    let mac = companion::hmac2(secret, &payload[4..4 + len]);
    payload[2..4].copy_from_slice(&mac);
    companion::routed(
        payload_type,
        &payload[..4 + len],
        route,
        flood_path_len,
        out,
    )
}

/// What a frame for the server asks.
#[derive(Clone, Debug)]
pub enum Incoming {
    /// A login that passed: answer with [`Server::login_ok`].
    Login {
        /// Where the answer goes.
        reply: ReplyTo,
        /// The client's permissions.
        permissions: u8,
    },
    /// An anonymous request ([`ANON_REGIONS`], [`ANON_OWNER`],
    /// [`ANON_BASIC`]), within the rate limit.
    Anon {
        /// Where the answer goes.
        reply: ReplyTo,
        /// Which one.
        kind: u8,
        /// The sender's timestamp, the answer's tag.
        timestamp: u32,
    },
    /// A client's request: its type, then its parameters.
    Request {
        /// Where the answer goes.
        reply: ReplyTo,
        /// The client's permissions.
        permissions: u8,
        /// The sender's timestamp, the answer's tag.
        timestamp: u32,
        /// Type and parameters.
        data: Vec<u8, MAX_ANSWER>,
    },
    /// An admin's command line; the reply goes out with [`Server::text`].
    Command {
        /// The admin's key.
        key: [u8; 32],
        /// The sender's timestamp.
        timestamp: u32,
        /// The line.
        text: String<MAX_TEXT>,
    },
    /// Ours, and nothing to answer (a path stored, a repeat, a refusal).
    Nothing,
}

/// The server's state: who logged in.
pub struct Server {
    clients: Vec<Client, CLIENTS>,
    anon: RateLimiter,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

impl Server {
    /// Nobody logged in.
    pub const fn new() -> Self {
        Self {
            clients: Vec::new(),
            // Upstream `anon_limiter(4, 180)`.
            anon: RateLimiter::new(4, 180),
        }
    }

    /// The clients, for the access list.
    pub fn clients(&self) -> &[Client] {
        &self.clients
    }

    /// Everybody out (a password or an enable bit changed).
    pub fn clear(&mut self) {
        self.clients.clear();
    }

    fn index_of(&self, key: &[u8]) -> Option<usize> {
        self.clients
            .iter()
            .position(|client| client.key.starts_with(key))
    }

    /// Upstream `putClient`: the client with `key`, taking the place of
    /// the least active one that is not an admin when the list is full.
    /// `None` when every place is an admin's.
    fn put(&mut self, key: &[u8; 32], secret: &[u8; 32]) -> Option<usize> {
        if let Some(index) = self.index_of(key) {
            return Some(index);
        }
        let fresh = Client {
            key: *key,
            secret: *secret,
            permissions: 0,
            out_path_len: NO_PATH,
            out_path: [0; MAX_PATH_BYTES],
            last_timestamp: 0,
            last_activity: 0,
        };
        if self.clients.push(fresh.clone()).is_ok() {
            return Some(self.clients.len() - 1);
        }
        let oldest = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, client)| !client.is_admin())
            .min_by_key(|(_, client)| client.last_activity)
            .map(|(index, _)| index)?;
        self.clients[oldest] = fresh;
        Some(oldest)
    }

    /// Upstream `applyPermissions` (`setperm`): guest removes the client
    /// (a key prefix is enough), any other role needs the whole key and
    /// the secret we share with it ([`companion::shared_secret`]).
    pub fn set_permissions(
        &mut self,
        key: &[u8],
        secret: Option<[u8; 32]>,
        permissions: u8,
    ) -> bool {
        if permissions & ROLE_MASK == ROLE_GUEST {
            return match self.index_of(key) {
                Some(index) if !key.is_empty() => {
                    self.clients.remove(index);
                    true
                }
                _ => false,
            };
        }
        let Ok(key) = <[u8; 32]>::try_from(key) else {
            return false;
        };
        let Some(secret) = secret else {
            return false;
        };
        match self.put(&key, &secret) {
            Some(index) => {
                self.clients[index].permissions = permissions;
                true
            }
            None => false,
        }
    }

    /// One received frame. `None`: not for the server. `anon_secret` is
    /// [`anon_secret`]'s for this frame (the key exchange is the caller's,
    /// so it can run outside a lock); `now_s` is our uptime in seconds.
    pub fn receive(
        &mut self,
        anon_secret: Option<&[u8; 32]>,
        our_key: &[u8; 32],
        access: &Access,
        frame: &[u8],
        info: &FrameInfo,
        now_s: u32,
    ) -> Option<Incoming> {
        if access.is_off() {
            return None;
        }
        let payload = frame.get(info.header_len..)?;
        if payload.first() != Some(&our_key[0]) {
            return None;
        }
        match info.payload_type {
            PayloadType::AnonymousRequest => self.anon(anon_secret?, access, frame, info, now_s),
            PayloadType::Request | PayloadType::TextMessage | PayloadType::Path => {
                self.client_frame(access, frame, info, now_s)
            }
            _ => None,
        }
    }

    /// Upstream `onAnonDataRecv`.
    fn anon(
        &mut self,
        secret: &[u8; 32],
        access: &Access,
        frame: &[u8],
        info: &FrameInfo,
        now_s: u32,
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
        let secret = *secret;
        let mut plain = [0u8; MAX_CIPHER_LEN];
        let len = companion::aes_decrypt(&secret, cipher, &mut plain);
        if len < 5 {
            return None;
        }
        let timestamp = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
        let flood = is_flood(info);
        let hash_size_bits = (info.path_hash_size.saturating_sub(1)) << 6;
        if plain[4] == 0 || plain[4] >= b' ' {
            let Some(index) = self.login(access, &key, &secret, text_of(&plain[4..len]), timestamp)
            else {
                return Some(Incoming::Nothing);
            };
            let client = &mut self.clients[index];
            client.last_timestamp = timestamp;
            client.last_activity = now_s;
            if flood {
                // Upstream: the path back is found again.
                client.out_path_len = NO_PATH;
            }
            let route = if flood {
                let (path_len, path) = companion::path_of(frame, info);
                Route::PathReturn(path_len, path)
            } else {
                match client.route() {
                    Some((path_len, path)) => {
                        Route::Direct(path_len, Vec::from_slice(path).unwrap_or_default())
                    }
                    None => Route::Flood,
                }
            };
            return Some(Incoming::Login {
                permissions: client.permissions,
                reply: ReplyTo {
                    key,
                    secret,
                    route,
                    hash_size_bits,
                },
            });
        }
        // The other anonymous requests: DIRECT only, with the path to
        // answer along, and rate limited.
        let kind = plain[4];
        if flood || !matches!(kind, ANON_REGIONS | ANON_OWNER | ANON_BASIC) || len < 6 {
            return Some(Incoming::Nothing);
        }
        let path_len = plain[5];
        if !companion::valid_path_len(path_len) || 6 + companion::path_bytes(path_len) > len {
            return Some(Incoming::Nothing);
        }
        if !self.anon.allow(now_s) {
            return Some(Incoming::Nothing);
        }
        let path = &plain[6..6 + companion::path_bytes(path_len)];
        Some(Incoming::Anon {
            kind,
            timestamp,
            reply: ReplyTo {
                key,
                secret,
                route: Route::Direct(path_len, Vec::from_slice(path).unwrap_or_default()),
                hash_size_bits,
            },
        })
    }

    /// Upstream `handleLoginReq`: an empty password opens for a client
    /// already in the list; else the password names the role. A timestamp
    /// that is not newer than the client's last is a replay.
    fn login(
        &mut self,
        access: &Access,
        key: &[u8; 32],
        secret: &[u8; 32],
        password: &str,
        timestamp: u32,
    ) -> Option<usize> {
        let fresh = |client: &Client| timestamp > client.last_timestamp;
        if password.is_empty() {
            if let Some(index) = self.index_of(key) {
                let client = &self.clients[index];
                return (fresh(client) && access.allows(client)).then_some(index);
            }
        }
        let role = access.role_for(password)?;
        let index = self.put(key, secret)?;
        let client = &mut self.clients[index];
        if !fresh(client) {
            return None;
        }
        client.permissions = (client.permissions & !ROLE_MASK) | role;
        client.secret = *secret;
        Some(index)
    }

    /// Upstream `onPeerDataRecv` / `onPeerPathRecv`: a frame from a client.
    fn client_frame(
        &mut self,
        access: &Access,
        frame: &[u8],
        info: &FrameInfo,
        now_s: u32,
    ) -> Option<Incoming> {
        let payload = &frame[info.header_len..];
        let src = *payload.get(1)?;
        let mut plain = [0u8; MAX_CIPHER_LEN];
        let (index, len) = (0..self.clients.len()).find_map(|index| {
            let client = &self.clients[index];
            if client.key[0] != src {
                return None;
            }
            companion::open_datagram(&client.secret, info.payload_type, frame, info, &mut plain)
                .map(|len| (index, len))
        })?;
        let flood = is_flood(info);
        let hash_size_bits = (info.path_hash_size.saturating_sub(1)) << 6;
        let client = &mut self.clients[index];
        // A client whose role was switched off since is not answered.
        let allowed = access.allows(client);
        match info.payload_type {
            PayloadType::Path => {
                let path_len = plain[0];
                if companion::valid_path_len(path_len) && 1 + companion::path_bytes(path_len) < len
                {
                    let n = companion::path_bytes(path_len);
                    client.out_path[..n].copy_from_slice(&plain[1..1 + n]);
                    client.out_path_len = path_len;
                    client.last_activity = now_s;
                }
                Some(Incoming::Nothing)
            }
            PayloadType::Request if len >= 5 && allowed => {
                let timestamp = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
                if timestamp <= client.last_timestamp {
                    return Some(Incoming::Nothing);
                }
                client.last_timestamp = timestamp;
                client.last_activity = now_s;
                let route = if flood {
                    let (path_len, path) = companion::path_of(frame, info);
                    Route::PathReturn(path_len, path)
                } else {
                    match client.route() {
                        Some((path_len, path)) => {
                            Route::Direct(path_len, Vec::from_slice(path).unwrap_or_default())
                        }
                        None => Route::Flood,
                    }
                };
                Some(Incoming::Request {
                    permissions: client.permissions,
                    timestamp,
                    data: Vec::from_slice(&plain[4..len.min(4 + MAX_ANSWER)]).unwrap_or_default(),
                    reply: ReplyTo {
                        key: client.key,
                        secret: client.secret,
                        route,
                        hash_size_bits,
                    },
                })
            }
            // A command line. Upstream also takes plain texts as commands
            // (its legacy CLI); here a plain text to the node is a chat
            // message, so only the CLI types count.
            PayloadType::TextMessage if len > 5 && allowed && client.is_admin() => {
                let txt_type = plain[4] >> 2;
                if txt_type != companion::TXT_FLAGS_CLI_DATA && txt_type != TXT_CLI_COMMAND {
                    return None;
                }
                let timestamp = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
                if timestamp <= client.last_timestamp {
                    // A retry or a replay: upstream runs neither again.
                    return Some(Incoming::Nothing);
                }
                client.last_timestamp = timestamp;
                client.last_activity = now_s;
                Some(Incoming::Command {
                    key: client.key,
                    timestamp,
                    text: String::try_from(text_of(&plain[5..len])).unwrap_or_default(),
                })
            }
            PayloadType::TextMessage => None,
            _ => Some(Incoming::Nothing),
        }
    }

    /// Upstream's login answer: our time, `RESP_SERVER_LOGIN_OK`, the
    /// admin flag, the permissions, four random bytes and the firmware
    /// level.
    pub fn login_ok(now_unique: u32, permissions: u8, random: u32) -> [u8; 13] {
        let mut out = [0u8; 13];
        out[..4].copy_from_slice(&now_unique.to_le_bytes());
        out[6] = u8::from(permissions & ROLE_MASK == ROLE_ADMIN);
        out[7] = permissions;
        out[8..12].copy_from_slice(&random.to_le_bytes());
        out[12] = VER_LEVEL;
        out
    }

    /// Upstream `REQ_TYPE_GET_ACCESS_LIST`: each client's key prefix and
    /// permissions, after the four tag bytes already in `out`.
    pub fn access_list(&self, out: &mut Vec<u8, MAX_ANSWER>) {
        for client in &self.clients {
            if client.permissions == 0 || out.len() + 7 > MAX_ANSWER {
                continue;
            }
            let _ = out.extend_from_slice(&client.key[..6]);
            let _ = out.push(client.permissions);
        }
    }

    /// A reply line for the admin `key` (upstream: `TXT_TYPE_CLI_DATA`,
    /// DIRECT along the stored path, else a flood). `None` when they are
    /// gone or it does not fit; the bool says it floods.
    pub fn text(
        &self,
        key: &[u8; 32],
        our_hash: u8,
        timestamp: u32,
        text: &str,
        flood_path_len: u8,
        out: &mut [u8; MAX_FRAME_LEN],
    ) -> Option<(usize, bool)> {
        let client = &self.clients[self.index_of(key)?];
        let text = &text[..floor_char_boundary(text, MAX_TEXT)];
        let mut plain = [0u8; 5 + MAX_TEXT];
        plain[..4].copy_from_slice(&timestamp.to_le_bytes());
        plain[4] = companion::TXT_FLAGS_CLI_DATA << 2;
        plain[5..5 + text.len()].copy_from_slice(text.as_bytes());
        let route = client.route();
        let len = sealed(
            &client.secret,
            0x02,
            key[0],
            our_hash,
            &plain[..5 + text.len()],
            route,
            flood_path_len,
            out,
        )?;
        Some((len, route.is_none()))
    }
}

/// The secret an `ANON_REQ` to us is sealed with (the sender's key is in
/// the frame): `None` for another frame, another node, or a bad key.
pub fn anon_secret(
    private: &[u8; 64],
    our_key: &[u8; 32],
    frame: &[u8],
    info: &FrameInfo,
) -> Option<[u8; 32]> {
    let payload = frame.get(info.header_len..)?;
    if info.payload_type != PayloadType::AnonymousRequest
        || payload.len() < 1 + 32 + 2 + 16
        || payload[0] != our_key[0]
    {
        return None;
    }
    companion::shared_secret(private, payload[1..33].try_into().ok()?)
}

/// Upstream `TXT_TYPE_CLI_COMMAND`.
const TXT_CLI_COMMAND: u8 = 3;

pub(crate) fn is_flood(info: &FrameInfo) -> bool {
    matches!(
        info.route_type,
        RouteType::Flood | RouteType::TransportFlood
    )
}

/// The largest `index <= max` on a character boundary of `text`.
pub fn floor_char_boundary(text: &str, max: usize) -> usize {
    if max >= text.len() {
        return text.len();
    }
    (0..=max)
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::Companion;
    use crate::repeater::Identity;

    fn identity(byte: u8) -> Identity {
        (byte..)
            .find_map(|byte| Identity::from_seed(&[byte; 32]))
            .unwrap()
    }

    /// A companion logged in as the client, to build what the app sends
    /// and read what comes back.
    fn client_of(identity: &Identity) -> Companion {
        let mut companion = Companion::new();
        companion.set_identity(identity.private_key(), identity.public_key);
        companion
    }

    fn access() -> Access {
        Access {
            admin_enabled: true,
            guest_enabled: true,
            admin_password: password("secreto").unwrap(),
            guest_password: password("hola").unwrap(),
        }
    }

    fn login_frame(
        client: &Companion,
        server_key: &[u8; 32],
        timestamp: u32,
        password: &str,
        route: Option<(u8, &[u8])>,
    ) -> ([u8; MAX_FRAME_LEN], usize) {
        let mut plain = [0u8; 4 + PASSWORD_LEN];
        plain[..4].copy_from_slice(&timestamp.to_le_bytes());
        plain[4..4 + password.len()].copy_from_slice(password.as_bytes());
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = client
            .anon_datagram(server_key, &plain[..4 + password.len()], route, 0, &mut out)
            .unwrap();
        (out, len)
    }

    fn receive(
        server: &mut Server,
        us: &Identity,
        access: &Access,
        frame: &[u8],
    ) -> Option<Incoming> {
        let info = FrameInfo::parse(frame).unwrap();
        let secret = anon_secret(&us.private_key(), &us.public_key, frame, &info);
        server.receive(secret.as_ref(), &us.public_key, access, frame, &info, 100)
    }

    #[test]
    fn the_access_file_round_trips() {
        let access = access();
        assert_eq!(Access::decode(&access.encode()), Some(access));
        assert_eq!(
            Access::decode(&Access::default().encode()),
            Some(Access::default())
        );
        assert!(Access::decode(&[0; FILE_LEN]).is_none());
        assert!(password("0123456789abcdef").is_none());
        assert!(password("a\tb").is_none());
    }

    #[test]
    fn passwords_name_roles_only_while_enabled() {
        let mut access = access();
        assert_eq!(access.role_for("secreto"), Some(ROLE_ADMIN));
        assert_eq!(access.role_for("hola"), Some(ROLE_GUEST));
        assert_eq!(access.role_for("otra"), None);
        assert_eq!(access.role_for(""), None);
        access.admin_enabled = false;
        assert_eq!(access.role_for("secreto"), None);
        access.guest_enabled = false;
        assert!(access.is_off());
        // An enabled admin without a password lets nobody in.
        let empty = Access {
            admin_enabled: true,
            ..Access::default()
        };
        assert!(empty.is_off());
        assert_eq!(empty.role_for(""), None);
        // An enabled guest without a password lets anyone in (upstream).
        let open = Access {
            guest_enabled: true,
            ..Access::default()
        };
        assert_eq!(open.role_for(""), Some(ROLE_GUEST));
    }

    #[test]
    fn a_flood_login_is_answered_with_a_path_return() {
        let us = identity(1);
        let them = identity(40);
        let mut client = client_of(&them);
        client.contacts.upsert(&us.public_key, "node");
        let mut server = Server::new();
        let (frame, len) = login_frame(&client, &us.public_key, 1000, "secreto", None);
        // Two repeaters on the way in.
        let mut heard = [0u8; MAX_FRAME_LEN];
        heard[0] = frame[0];
        heard[1] = 2;
        heard[2] = 0xAA;
        heard[3] = 0xBB;
        heard[4..len + 2].copy_from_slice(&frame[2..len]);
        let heard = &heard[..len + 2];
        let Some(Incoming::Login { reply, permissions }) =
            receive(&mut server, &us, &access(), heard)
        else {
            panic!("no login");
        };
        assert_eq!(permissions, ROLE_ADMIN);
        assert!(reply.floods());
        assert!(server.clients()[0].is_admin());
        let answer = Server::login_ok(5000, permissions, 0x1122_3344);
        assert_eq!(answer[4], 0);
        assert_eq!(answer[6], 1);
        assert_eq!(answer[12], VER_LEVEL);
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = reply.response(us.public_key[0], &answer, &mut out).unwrap();
        // The client's companion reads it as upstream's: the path the
        // login took, and the answer along with it.
        let _ = client.handle_frame(&out[..len], core::iter::empty(), 0);
        let learned = client.take_learned_path().expect("path learned");
        assert_eq!(learned.key, us.public_key);
        assert_eq!(
            (learned.path_len, &learned.path[..]),
            (2, &[0xAA, 0xBB][..])
        );
        let response = client.take_response().expect("response");
        assert_eq!(&response.data[..13], &answer);

        // The same login heard again (another copy of the flood): a replay.
        assert!(matches!(
            receive(&mut server, &us, &access(), heard),
            Some(Incoming::Nothing)
        ));
        // A wrong password: ours, not answered, nobody added.
        let (frame, len) = login_frame(&client, &us.public_key, 2000, "otra", None);
        let other = identity(90);
        let stranger = client_of(&other);
        let (bad, bad_len) = login_frame(&stranger, &us.public_key, 2000, "otra", None);
        assert!(matches!(
            receive(&mut server, &us, &access(), &bad[..bad_len]),
            Some(Incoming::Nothing)
        ));
        assert_eq!(server.clients().len(), 1);
        // A known client with a wrong password keeps its place and role.
        assert!(matches!(
            receive(&mut server, &us, &access(), &frame[..len]),
            Some(Incoming::Nothing)
        ));
        assert!(server.clients()[0].is_admin());
        // With everything off the server does not even look.
        assert!(receive(&mut server, &us, &Access::default(), &frame[..len]).is_none());
    }

    #[test]
    fn requests_commands_and_paths_from_a_client() {
        let us = identity(1);
        let them = identity(40);
        let mut client = client_of(&them);
        client.contacts.upsert(&us.public_key, "node");
        let mut server = Server::new();
        let (frame, len) = login_frame(&client, &us.public_key, 1000, "secreto", Some((0, &[])));
        let Some(Incoming::Login { reply, .. }) =
            receive(&mut server, &us, &access(), &frame[..len])
        else {
            panic!("no login");
        };
        // A direct login with no path known: the answer floods.
        assert!(reply.floods());

        // A status request, direct.
        let mut out = [0u8; MAX_FRAME_LEN];
        let mut request = [0u8; 9];
        request[..4].copy_from_slice(&1001u32.to_le_bytes());
        request[4] = REQ_GET_STATUS;
        let len = client
            .contact_datagram(&us.public_key, 0x00, &request, Some((0, &[])), 0, &mut out)
            .unwrap();
        let Some(Incoming::Request {
            reply,
            permissions,
            timestamp,
            data,
        }) = receive(&mut server, &us, &access(), &out[..len])
        else {
            panic!("no request");
        };
        assert_eq!(
            (permissions, timestamp, data[0]),
            (ROLE_ADMIN, 1001, REQ_GET_STATUS)
        );
        let mut answer = [0u8; MAX_FRAME_LEN];
        let answer_len = reply
            .response(us.public_key[0], &[1, 2, 3, 4, 9], &mut answer)
            .unwrap();
        let _ = client.handle_frame(&answer[..answer_len], core::iter::empty(), 0);
        assert_eq!(&client.take_response().unwrap().data[..5], &[1, 2, 3, 4, 9]);
        // The same request again is a replay.
        assert!(matches!(
            receive(&mut server, &us, &access(), &out[..len]),
            Some(Incoming::Nothing)
        ));

        // The client tells us its path (a PATH with two hops).
        let secret = companion::shared_secret(&them.private_key(), &us.public_key).unwrap();
        let path_plain = [2u8, 0x11, 0x22, 0xFF, 1, 2, 3, 4];
        let len = sealed(
            &secret,
            0x08,
            us.public_key[0],
            them.public_key[0],
            &path_plain,
            None,
            0,
            &mut out,
        )
        .unwrap();
        assert!(matches!(
            receive(&mut server, &us, &access(), &out[..len]),
            Some(Incoming::Nothing)
        ));
        assert_eq!(server.clients()[0].out_path_len, 2);

        // A command line (CLI data); the reply goes direct along that path.
        let mut text = [0u8; 5 + 3];
        text[..4].copy_from_slice(&1002u32.to_le_bytes());
        text[4] = companion::TXT_FLAGS_CLI_DATA << 2;
        text[5..].copy_from_slice(b"ver");
        let len = client
            .contact_datagram(&us.public_key, 0x02, &text, None, 0, &mut out)
            .unwrap();
        let Some(Incoming::Command {
            key,
            timestamp,
            text: line,
        }) = receive(&mut server, &us, &access(), &out[..len])
        else {
            panic!("no command");
        };
        assert_eq!(
            (key, timestamp, line.as_str()),
            (them.public_key, 1002, "ver")
        );
        let (len, floods) = server
            .text(&key, us.public_key[0], 7000, "OxiMesh", 0, &mut out)
            .unwrap();
        assert!(!floods);
        assert_eq!(out[0] & 0x03, 0x02);
        assert_eq!(&out[1..4], &[2, 0x11, 0x22]);
        let info = FrameInfo::parse(&out[..len]).unwrap();
        let read = companion::decode_direct_text(
            &secret,
            &out[..len],
            &info,
            &us.public_key,
            &them.public_key,
        )
        .unwrap();
        assert_eq!(read.text.as_str(), "OxiMesh");
        assert_eq!(read.txt_type, companion::TXT_FLAGS_CLI_DATA);

        // A plain text from the admin is chat: not the server's.
        text[4] = 0;
        text[..4].copy_from_slice(&1003u32.to_le_bytes());
        let len = client
            .contact_datagram(&us.public_key, 0x02, &text, None, 0, &mut out)
            .unwrap();
        assert!(receive(&mut server, &us, &access(), &out[..len]).is_none());

        // With the admin role off, the admin's requests are not answered,
        // and neither is its login with an empty password.
        let mut off = access();
        off.admin_enabled = false;
        let (frame, frame_len) = login_frame(&client, &us.public_key, 1900, "", None);
        assert!(matches!(
            receive(&mut server, &us, &off, &frame[..frame_len]),
            Some(Incoming::Nothing)
        ));
        assert!(matches!(
            receive(&mut server, &us, &access(), &frame[..frame_len]),
            Some(Incoming::Login {
                permissions: ROLE_ADMIN,
                ..
            })
        ));
        request[..4].copy_from_slice(&1901u32.to_le_bytes());
        let len = client
            .contact_datagram(&us.public_key, 0x00, &request, None, 0, &mut out)
            .unwrap();
        assert!(matches!(
            receive(&mut server, &us, &off, &out[..len]),
            Some(Incoming::Nothing)
        ));
    }

    #[test]
    fn guests_send_no_commands_and_the_list_keeps_admins() {
        let us = identity(1);
        let mut server = Server::new();
        let admin = identity(40);
        let (frame, len) = login_frame(&client_of(&admin), &us.public_key, 10, "secreto", None);
        assert!(receive(&mut server, &us, &access(), &frame[..len]).is_some());
        // Guests fill the rest, then push each other out; the admin stays.
        let mut last = None;
        for n in 0..CLIENTS as u8 + 2 {
            let guest = identity(100 + n * 3);
            let mut client = client_of(&guest);
            client.contacts.upsert(&us.public_key, "node");
            let (frame, len) = login_frame(&client, &us.public_key, 10, "hola", None);
            let info = FrameInfo::parse(&frame[..len]).unwrap();
            let secret = anon_secret(&us.private_key(), &us.public_key, &frame[..len], &info);
            let incoming = server.receive(
                secret.as_ref(),
                &us.public_key,
                &access(),
                &frame[..len],
                &info,
                200 + u32::from(n),
            );
            assert!(matches!(
                incoming,
                Some(Incoming::Login { permissions: 0, .. })
            ));
            last = Some((guest, client));
        }
        assert_eq!(server.clients().len(), CLIENTS);
        assert!(server
            .clients()
            .iter()
            .any(|c| c.key == admin.public_key && c.is_admin()));
        // The access list names only clients with permissions (the admin).
        let mut list = Vec::new();
        server.access_list(&mut list);
        assert_eq!(list.len(), 7);
        assert_eq!(&list[..6], &admin.public_key[..6]);
        assert_eq!(list[6], ROLE_ADMIN);

        // A guest's command line is not run: it is left to the chat side.
        let (guest, mut client) = last.unwrap();
        let mut text = [0u8; 5 + 6];
        text[..4].copy_from_slice(&11u32.to_le_bytes());
        text[4] = companion::TXT_FLAGS_CLI_DATA << 2;
        text[5..].copy_from_slice(b"reboot");
        let mut out = [0u8; MAX_FRAME_LEN];
        let len = client
            .contact_datagram(&us.public_key, 0x02, &text, None, 0, &mut out)
            .unwrap();
        assert!(receive(&mut server, &us, &access(), &out[..len]).is_none());

        // setperm: a whole key makes an admin, guest removes by prefix.
        let shared = companion::shared_secret(&us.private_key(), &guest.public_key);
        assert!(shared.is_some());
        assert!(server.set_permissions(&guest.public_key, shared, ROLE_ADMIN));
        assert!(!server.set_permissions(&identity(77).public_key, None, ROLE_ADMIN));
        assert!(server
            .clients()
            .iter()
            .any(|c| c.key == guest.public_key && c.is_admin()));
        assert!(!server.set_permissions(&guest.public_key[..4], shared, ROLE_ADMIN));
        assert!(server.set_permissions(&guest.public_key[..4], None, ROLE_GUEST));
        assert!(!server.clients().iter().any(|c| c.key == guest.public_key));
        assert!(!server.set_permissions(&[], None, ROLE_GUEST));
        server.clear();
        assert!(server.clients().is_empty());
    }

    #[test]
    fn anonymous_requests_are_direct_and_rate_limited() {
        let us = identity(1);
        let them = identity(40);
        let client = client_of(&them);
        let mut server = Server::new();
        let request = |timestamp: u32, route: Option<(u8, &[u8])>| {
            let mut plain = [0u8; 8];
            plain[..4].copy_from_slice(&timestamp.to_le_bytes());
            plain[4] = ANON_BASIC;
            plain[5] = 2;
            plain[6] = 0x77;
            plain[7] = 0x88;
            let mut out = [0u8; MAX_FRAME_LEN];
            let len = client
                .anon_datagram(&us.public_key, &plain, route, 0, &mut out)
                .unwrap();
            (out, len)
        };
        // Flooded: refused.
        let (frame, len) = request(1, None);
        assert!(matches!(
            receive(&mut server, &us, &access(), &frame[..len]),
            Some(Incoming::Nothing)
        ));
        // Direct: answered along the path it names, four times per window.
        for n in 0..4 {
            let (frame, len) = request(2 + n, Some((0, &[])));
            let Some(Incoming::Anon {
                reply,
                kind,
                timestamp,
            }) = receive(&mut server, &us, &access(), &frame[..len])
            else {
                panic!("no anon request {n}");
            };
            assert_eq!((kind, timestamp), (ANON_BASIC, 2 + n));
            assert!(!reply.floods());
            let mut out = [0u8; MAX_FRAME_LEN];
            let len = reply.response(us.public_key[0], &[0; 9], &mut out).unwrap();
            assert_eq!(out[0] & 0x03, 0x02);
            assert_eq!(&out[1..4], &[2, 0x77, 0x88]);
            assert!(len > 4);
        }
        let (frame, len) = request(9, Some((0, &[])));
        assert!(matches!(
            receive(&mut server, &us, &access(), &frame[..len]),
            Some(Incoming::Nothing)
        ));
        assert!(server.clients().is_empty());
    }

    #[test]
    fn the_rate_limiter_is_upstreams() {
        let mut limiter = RateLimiter::new(2, 10);
        assert!(limiter.allow(0));
        assert!(limiter.allow(1));
        assert!(!limiter.allow(2));
        assert!(limiter.allow(10));
    }
}
