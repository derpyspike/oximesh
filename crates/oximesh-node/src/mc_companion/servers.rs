// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Repeaters and room servers in the MeshCore app, as upstream
//! `BaseChatMesh`/`MyMesh` (Jenny, 2026-12-11): login and keep-alive
//! sessions, status, telemetry, binary and anonymous requests, path
//! discovery, CLI command lines, and their answers.

use super::*;

/// A server we are logged in to (upstream `ConnectionInfo`), kept alive
/// along its learned path.
#[derive(Clone, Copy)]
pub(super) struct Connection {
    key: [u8; 32],
    keep_alive_ms: u32,
    next_ping_ms: u32,
    /// The ACK hash of the last keep-alive (0: none waiting).
    expected_ack: u32,
    last_activity_ms: u32,
}

/// Servers kept logged in at once (upstream 16; RAM).
pub(super) const CONNECTIONS: usize = 8;

/// The answers the app waits for (upstream `pending_*`): only the newest
/// request's, as upstream (`clearPendingReqs`).
#[derive(Clone, Copy, Default)]
pub(super) struct Pending {
    /// A login: the server's key prefix.
    pub(super) login: u32,
    /// A status request: the server's key prefix (upstream's legacy match).
    pub(super) status: u32,
    /// A telemetry request's tag.
    pub(super) telemetry: u32,
    /// A binary or anonymous request's tag.
    pub(super) request: u32,
    /// A path discovery's tag.
    pub(super) discovery: u32,
}

/// The server commands (`SEND_LOGIN` and the others).
pub(super) fn handle(command: Command) -> Frame {
    match command {
        Command::SendLogin { key, password } => servers::send_login(&key, password),
        Command::SendAnonRequest { key, data } => servers::send_anon_request(&key, data),
        Command::SendStatusRequest(key) => {
            let body = servers::request_body(companion::REQ_GET_STATUS, 0);
            servers::send_request(&key, &body, servers::Awaits::Status)
        }
        Command::SendTelemetryRequest(Some(key)) => {
            let body = servers::request_body(companion::REQ_GET_TELEMETRY, 0);
            servers::send_request(&key, &body, servers::Awaits::Telemetry)
        }
        Command::SendTelemetryRequest(None) => servers::own_telemetry(),
        Command::SendBinaryRequest { key, data } => {
            servers::send_request(&key, data, servers::Awaits::Binary)
        }
        // Upstream: a flooded telemetry request for the base data only,
        // whose answer comes back in a PATH.
        Command::SendPathDiscovery(key) => {
            let body = servers::request_body(companion::REQ_GET_TELEMETRY, !0x01);
            servers::send_request(&key, &body, servers::Awaits::Discovery)
        }
        Command::HasConnection(key) => {
            if with(|live| live.connections.iter().any(|c| c.key == key)) {
                reply::ok()
            } else {
                reply::err(code::ERR_CODE_NOT_FOUND)
            }
        }
        Command::Logout(key) => {
            with(|live| live.connections.retain(|c| c.key != key));
            reply::ok()
        }
        _ => reply::err(code::ERR_CODE_UNSUPPORTED_CMD),
    }
}

fn key_prefix(key: &[u8; 32]) -> u32 {
    u32::from_le_bytes([key[0], key[1], key[2], key[3]])
}

/// Upstream `sendRequest(recipient, req_type)`'s body after the tag: the
/// type, a byte upstream sets to 0 (path discovery: the inverse permission
/// mask), three reserved and four random bytes.
pub(super) fn request_body(kind: u8, second: u8) -> [u8; 9] {
    let mut body = [0u8; 9];
    body[0] = kind;
    body[1] = second;
    body[5..].copy_from_slice(&state::random_u32().to_le_bytes());
    body
}

/// Our ADVERTs' path hash size, as a flood's path length byte.
fn own_path_len() -> u8 {
    state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).own_path_len_byte())
}

/// A request to a server, sealed for it (`anon`: an `ANON_REQ` with our
/// key in clear), along its learned path or flooded with the app's scope
/// (Jenny, 2026-12-11: learned paths for the app's requests only). Whether
/// it flooded, and upstream's timeout for its answer.
fn send_to_server(
    key: &[u8; 32],
    plain: &[u8],
    anon: bool,
    flood: bool,
) -> Result<(bool, u32), u8> {
    crate::ext_contacts::promote_key(key);
    let route = if flood { None } else { route_of(key) };
    let route_ref = route
        .as_ref()
        .map(|(path_len, path)| (*path_len, path.as_slice()));
    let path_len = own_path_len();
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    // The key exchange runs before the lock, not in it (review H-14b).
    let built = if anon {
        let secret = crate::jc_companion::make_secret(key).ok_or(code::ERR_CODE_TABLE_FULL)?;
        crate::jc_companion::with_companion(|companion| {
            companion.anon_datagram(key, &secret, plain, route_ref, path_len, &mut out)
        })
    } else {
        crate::jc_companion::with_secret_for(
            |contact| &contact.public_key == key,
            |companion| companion.contact_datagram(key, 0x00, plain, route_ref, path_len, &mut out),
        )
    };
    let Some(len) = built else {
        return Err(code::ERR_CODE_TABLE_FULL);
    };
    let queued = if route.is_some() {
        crate::jencore::queue_own(&out[..len])
    } else {
        crate::jencore::queue_own_scoped(&out[..len], app_scope())
    };
    if !queued {
        return Err(code::ERR_CODE_TABLE_FULL);
    }
    let airtime = crate::airtime::packet_time_ms(len, &crate::jencore::tx_link(meshcore_link()));
    Ok(match route {
        Some((path_len, _)) => {
            let hops = u32::from(path_len & 63);
            let per_hop = airtime * DIRECT_PERHOP_FACTOR + DIRECT_PERHOP_EXTRA_MS;
            (false, TIMEOUT_BASE_MS + per_hop * (hops + 1))
        }
        None => (true, TIMEOUT_BASE_MS + FLOOD_TIMEOUT_FACTOR * airtime),
    })
}

/// A unique request tag (upstream `getCurrentTimeUnique`).
fn next_tag() -> u32 {
    let now = state::epoch_now().unwrap_or(0);
    crate::jc_companion::with_companion(|companion| companion.next_tx_timestamp(now))
}

/// A contact in RAM or on the external flash.
fn contact_known(key: &[u8; 32]) -> bool {
    crate::jc_companion::with_companion(|companion| companion.contacts.by_key(key).is_some())
        || crate::ext_contacts::holds(key)
}

/// The tag, then `body`: upstream's request plaintext. `None` when it is
/// too long (upstream `MSG_SEND_FAILED`).
fn tagged(tag: u32, body: &[u8]) -> Option<heapless::Vec<u8, { companion::MAX_CIPHER_LEN }>> {
    if body.len() > companion::MAX_CIPHER_LEN - 16 - 4 {
        return None;
    }
    let mut plain = heapless::Vec::new();
    plain.extend_from_slice(&tag.to_le_bytes()).ok()?;
    plain.extend_from_slice(body).ok()?;
    Some(plain)
}

/// The answer a request waits for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Awaits {
    Status,
    Telemetry,
    Binary,
    Discovery,
}

/// Upstream `sendRequest`: the tag, then `body`, to a contact (a path
/// discovery always floods); the answer is matched as upstream.
#[inline(never)]
pub(super) fn send_request(key: &[u8; 32], body: &[u8], awaits: Awaits) -> Frame {
    if !contact_known(key) {
        return reply::err(code::ERR_CODE_NOT_FOUND);
    }
    let tag = next_tag();
    let Some(plain) = tagged(tag, body) else {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    };
    match send_to_server(key, &plain, false, awaits == Awaits::Discovery) {
        Err(error) => reply::err(error),
        Ok((flooded, timeout)) => {
            with(|live| {
                live.pending = Pending::default();
                match awaits {
                    Awaits::Status => live.pending.status = key_prefix(key),
                    Awaits::Telemetry => live.pending.telemetry = tag,
                    Awaits::Binary => live.pending.request = tag,
                    Awaits::Discovery => live.pending.discovery = tag,
                }
            });
            reply::sent(flooded, tag, timeout)
        }
    }
}

/// Upstream `sendLogin`: our time (and a room server's sync point), then
/// the password (15 bytes at most), as an `ANON_REQ`.
#[inline(never)]
pub(super) fn send_login(key: &[u8; 32], password: &[u8]) -> Frame {
    crate::ext_contacts::promote_key(key);
    let contact = crate::jc_companion::with_companion(|companion| {
        companion
            .contacts
            .by_key(key)
            .map(|contact| (contact.kind, contact.sync_since))
    });
    let Some((kind, sync_since)) = contact else {
        return reply::err(code::ERR_CODE_NOT_FOUND);
    };
    let mut plain = [0u8; 4 + 4 + 15];
    plain[..4].copy_from_slice(&next_tag().to_le_bytes());
    let mut len = 4;
    if kind == repeater::ADV_TYPE_ROOM {
        plain[4..8].copy_from_slice(&sync_since.to_le_bytes());
        len = 8;
    }
    let password = &password[..password.len().min(15)];
    plain[len..len + password.len()].copy_from_slice(password);
    len += password.len();
    match send_to_server(key, &plain[..len], true, false) {
        Err(error) => reply::err(error),
        Ok((flooded, timeout)) => {
            let shown = with(|live| {
                live.pending = Pending::default();
                live.pending.login = key_prefix(key);
                live.pending.login
            });
            reply::sent(flooded, shown, timeout)
        }
    }
}

/// Upstream `CMD_SEND_ANON_REQ`: a node that is not a contact becomes one
/// (no name, kind none, zero hop away), as upstream.
#[inline(never)]
pub(super) fn send_anon_request(key: &[u8; 32], data: &[u8]) -> Frame {
    if !contact_known(key) {
        let overwrite = with(|live| live.settings.auto_add().overwrite_oldest());
        let now = state::epoch_now().unwrap_or(0);
        let added = crate::jc_companion::with_companion(|companion| {
            let added = companion.contacts.try_add(key, "", overwrite);
            if let Some(contact) = companion.contacts.by_key_mut(key) {
                contact.kind = 0;
                contact.lastmod = now;
            }
            added
        });
        if added.is_none() {
            return reply::err(code::ERR_CODE_TABLE_FULL);
        }
        set_route(key, 0, &[]);
    }
    let tag = next_tag();
    let Some(plain) = tagged(tag, data) else {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    };
    match send_to_server(key, &plain, true, false) {
        Err(error) => reply::err(error),
        Ok((flooded, timeout)) => {
            with(|live| {
                live.pending = Pending::default();
                live.pending.request = tag;
            });
            reply::sent(flooded, tag, timeout)
        }
    }
}

/// Upstream's self telemetry request: our battery voltage (Cayenne LPP,
/// channel 1, 0.01 V) as a `TELEMETRY_RESPONSE` from our own key.
pub(super) fn own_telemetry() -> Frame {
    let our_key = crate::jc_companion::with_companion(|companion| companion.identity_key())
        .unwrap_or([0; 32]);
    let centivolts = state::device_telemetry().voltage_mv.unwrap_or(0) / 10;
    let centivolts = centivolts.min(u32::from(u16::MAX)) as u16;
    let mut lpp = [1, 116, 0, 0];
    lpp[2..].copy_from_slice(&centivolts.to_be_bytes());
    reply::push_answer(code::PUSH_CODE_TELEMETRY_RESPONSE, &our_key[..6], &lpp)
}

/// What a frame brought for the app's servers: the path a contact sent
/// (unless it answers a path discovery: upstream keeps that one out of the
/// contact) and a server's answer.
pub(super) fn after_frame_with(
    learned: Option<companion::LearnedPath>,
    response: Option<companion::Response>,
) {
    if let Some(response) = &response {
        if let (Some((path_len, path)), Some(tag)) = (&response.route, tag_of(&response.data)) {
            let discovery = with(|live| {
                let matched = response.data.len() > 4 && tag != 0 && live.pending.discovery == tag;
                if matched {
                    live.pending.discovery = 0;
                    live.push(reply::push_path_discovery(
                        &response.key,
                        (*path_len, path),
                        (response.came_along.0, &response.came_along.1),
                    ));
                }
                matched
            });
            if discovery {
                return;
            }
        }
    }
    if let Some(learned) = learned {
        learn_path(&learned);
    }
    if let Some(response) = response {
        contact_response(&response);
        if response.flooded {
            return_path(&response);
        }
    }
}

/// Upstream `handleReturnPathRetry`: a server we have a path to still
/// floods its answers, so it has none to us. It gets the path its answer
/// came along, sent direct, and can answer direct from then on.
#[inline(never)]
fn return_path(response: &companion::Response) {
    let Some((path_len, path)) = route_of(&response.key) else {
        return;
    };
    let (came_len, came) = &response.came_along;
    // Upstream `createPathReturn` without an extra: the path, a dummy type
    // and four random bytes that make the packet unique.
    let mut plain: heapless::Vec<u8, { 1 + oximesh_meshcore::MAX_PATH_BYTES + 5 }> =
        heapless::Vec::new();
    let _ = plain.push(*came_len);
    let _ = plain.extend_from_slice(came);
    let _ = plain.push(0xFF);
    let _ = plain.extend_from_slice(&state::random_u32().to_le_bytes());
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    let built = crate::jc_companion::with_companion(|companion| {
        companion.contact_datagram(
            &response.key,
            0x08,
            &plain,
            Some((path_len, &path)),
            0,
            &mut out,
        )
    });
    if let Some(len) = built {
        crate::jencore::queue_own_after(&out[..len], RETURN_PATH_DELAY_MS);
    }
}

/// Upstream's delay for it: the flooded answer is relayed first.
const RETURN_PATH_DELAY_MS: u32 = 3000;

pub(super) fn tag_of(data: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(..4)?.try_into().ok()?))
}

/// Upstream `onContactResponse`: a login's result (and its keep-alive),
/// or the answer to the pending status, telemetry or binary request; any
/// other answer goes to the app as a binary response.
fn contact_response(response: &companion::Response) {
    let key = &response.key;
    let data = response.data.as_slice();
    let Some(tag) = tag_of(data) else {
        return;
    };
    mark_active(key);
    let now = state::now_ms();
    with(|live| {
        let prefix = key_prefix(key);
        let push = if live.pending.login != 0 && live.pending.login == prefix {
            live.pending.login = 0;
            if data.get(4..6) == Some(b"OK".as_slice()) {
                reply::push_login_success(0, key, None)
            } else if data.get(4) == Some(&0) && data.len() >= 13 {
                let keep_alive_s = u32::from(data[5]) * 16;
                if keep_alive_s > 0 {
                    start_connection(live, key, keep_alive_s * 1000, now);
                }
                reply::push_login_success(data[6], key, Some((tag, data[7], data[12])))
            } else {
                reply::push_answer(code::PUSH_CODE_LOGIN_FAIL, &key[..6], &[])
            }
        } else if data.len() > 4 && live.pending.status != 0 && live.pending.status == prefix {
            live.pending.status = 0;
            reply::push_answer(code::PUSH_CODE_STATUS_RESPONSE, &key[..6], &data[4..])
        } else if data.len() > 4 && live.pending.telemetry != 0 && live.pending.telemetry == tag {
            live.pending.telemetry = 0;
            reply::push_answer(code::PUSH_CODE_TELEMETRY_RESPONSE, &key[..6], &data[4..])
        } else if data.len() > 4 && live.pending.request != 0 && live.pending.request == tag {
            live.pending.request = 0;
            reply::push_answer(
                code::PUSH_CODE_BINARY_RESPONSE,
                &tag.to_le_bytes(),
                &data[4..],
            )
        } else {
            // Unhandled (pushed telemetry and so on): to the app as it came.
            reply::push_answer(code::PUSH_CODE_BINARY_RESPONSE, &[], data)
        };
        live.push(push);
    });
}

/// Upstream `startConnection`: the server's slot, or a free one (none when
/// the table is full).
fn start_connection(live: &mut Live, key: &[u8; 32], keep_alive_ms: u32, now: u32) {
    let connection = Connection {
        key: *key,
        keep_alive_ms,
        next_ping_ms: now.wrapping_add(keep_alive_ms),
        expected_ack: 0,
        last_activity_ms: now,
    };
    if let Some(slot) = live.connections.iter_mut().find(|c| &c.key == key) {
        *slot = connection;
    } else {
        let _ = live.connections.push(connection);
    }
}

/// Upstream `markConnectionActive`: heard from a server we are logged in to.
pub(super) fn mark_active(key: &[u8; 32]) {
    let now = state::now_ms();
    with(|live| {
        if let Some(c) = live.connections.iter_mut().find(|c| &c.key == key) {
            c.last_activity_ms = now;
            c.next_ping_ms = now.wrapping_add(c.keep_alive_ms);
        }
    });
}

/// Upstream `checkConnections`: drops a server not heard for 2.5 keep-alive
/// intervals, and sends a due keep-alive along its learned path (none
/// without one).
pub(super) fn tick(now: u32) {
    let mut due: heapless::Vec<[u8; 32], CONNECTIONS> = heapless::Vec::new();
    with(|live| {
        live.connections
            .retain(|c| now.wrapping_sub(c.last_activity_ms) < c.keep_alive_ms / 2 * 5);
        for c in &live.connections {
            if (now.wrapping_sub(c.next_ping_ms) as i32) >= 0 {
                let _ = due.push(c.key);
            }
        }
    });
    for key in due {
        // A server spilled to the external flash comes back: its keep-alive
        // needs the contact, or the login expires (review H-14a).
        crate::ext_contacts::promote_key(&key);
        let Some((path_len, path)) = route_of(&key) else {
            continue;
        };
        let epoch = state::epoch_now().unwrap_or(0);
        let mut out = [0u8; repeater::MAX_FRAME_LEN];
        let built = crate::jc_companion::with_companion(|companion| {
            companion.keep_alive(&key, epoch, (path_len, &path), &mut out)
        });
        let Some((len, ack)) = built else {
            continue;
        };
        if crate::jencore::queue_own(&out[..len]) {
            with(|live| {
                if let Some(c) = live.connections.iter_mut().find(|c| c.key == key) {
                    c.expected_ack = ack;
                    c.next_ping_ms = now.wrapping_add(c.keep_alive_ms);
                }
            });
        }
    }
}

/// Upstream `checkConnectionsAck`: an ACK for a keep-alive.
pub(super) fn keep_alive_acked(ack: u32) {
    let now = state::now_ms();
    with(|live| {
        if let Some(c) = live
            .connections
            .iter_mut()
            .find(|c| c.expected_ack != 0 && c.expected_ack == ack)
        {
            c.expected_ack = 0;
            c.last_activity_ms = now;
            c.next_ping_ms = now.wrapping_add(c.keep_alive_ms);
        }
    });
}

/// Upstream `TXT_TYPE_CLI_DATA` and `TXT_TYPE_CLI_COMMAND`.
pub(super) const TXT_TYPE_CLI_DATA: u8 = 1;
pub(super) const TXT_TYPE_CLI_COMMAND: u8 = 3;

/// Upstream `sendCommandData`: the timestamp, the flags (attempt and text
/// type) and the command line, to a contact, flooded with the app's scope.
pub(super) fn send_command_data(txt_type: u8, attempt: u8, prefix: &[u8; 6], text: &[u8]) -> Frame {
    let text = &text[..text.iter().position(|&b| b == 0).unwrap_or(text.len())];
    if text.len() > companion::MAX_TEXT_LEN {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    }
    crate::ext_contacts::promote_prefix(prefix);
    let key = crate::jc_companion::with_companion(|companion| {
        companion.contacts.by_prefix(prefix).map(|c| c.public_key)
    });
    let Some(key) = key else {
        return reply::err(code::ERR_CODE_NOT_FOUND);
    };
    // The node's clock, not the app's timestamp, as upstream: the server's
    // replay check refuses a timestamp it has seen (review H-15).
    let timestamp = next_tag();
    let mut plain = [0u8; 5 + companion::MAX_TEXT_LEN];
    plain[..4].copy_from_slice(&timestamp.to_le_bytes());
    plain[4] = (attempt & 3) | (txt_type << 2);
    plain[5..5 + text.len()].copy_from_slice(text);
    #[cfg(feature = "oxicore-repeater-admin")]
    crate::jc_admin::note_sent(&plain[..5 + text.len()]);
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    let path_len = own_path_len();
    let built = crate::jc_companion::with_companion(|companion| {
        companion.contact_datagram(
            &key,
            0x02,
            &plain[..5 + text.len()],
            None,
            path_len,
            &mut out,
        )
    });
    let Some(len) = built else {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    };
    if !crate::jencore::queue_own_scoped(&out[..len], app_scope()) {
        return reply::err(code::ERR_CODE_TABLE_FULL);
    }
    let airtime = crate::airtime::packet_time_ms(len, &crate::jencore::tx_link(meshcore_link()));
    reply::sent(true, 0, TIMEOUT_BASE_MS + FLOOD_TIMEOUT_FACTOR * airtime)
}
