// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! MeshCore remote admin of this node: people log in with the admin or the
//! guest password from the MeshCore app (or `meshcore-cli`), as on an
//! upstream or ZephCore repeater, and get its status, telemetry,
//! neighbours and, as admins, a command line.
//!
//! Not in C++ Nexus; designed with Jenny (2026-12-12):
//!
//! - Two passwords, each with its enable bit, both off until set
//!   (`JC ADMIN`, `JC GUEST`), and upstream v1.19's read-only one, on while
//!   it is set (`JC READONLY`); saved in their own file at once.
//! - Logins are answered whenever a bit is on, whatever the role.
//! - The clients live in RAM: nothing is written on a login.
//! - The command line takes upstream's repeater commands, and any Nexus
//!   command (run as a local one: an admin password is as good as a
//!   trusted Nexus key).
//! - `set radio`, `set tx` and `tempradio` change the node's LoRa config
//!   only without TIER; with TIER they are refused (Nexus commands still
//!   do what they do).
//!
//! The protocol is `oximesh_meshcore::admin`; this module answers.

use core::cell::RefCell;
use core::fmt::Write as _;

use critical_section::Mutex;
use heapless::{String, Vec};
use oximesh_meshcore::admin::{self, Access, Incoming, ReplyTo, Server, MAX_ANSWER, MAX_TEXT};
use oximesh_meshcore::repeater::{self, OwnScope};
use oximesh_meshcore::{FrameInfo, PayloadType};
use oximesh_proto::meshtastic::Config_::LoRaConfig;
use oximesh_store::lfs::Files;

use crate::state;

/// Who may log in ([`Access::encode`]).
pub const ACCESS_FILE: &str = "/prefs/jencore_admin.bin";
/// The longest reply to a command line: four messages.
const REPLY_MAX: usize = 4 * MAX_TEXT;
/// What a setting kept in the Nexus vault answers: it is the live value,
/// and `SAVE` (a Nexus command, so it works from here) writes it.
const UNTIL_REBOOT: &str = " - until reboot (SAVE keeps it)";
const PASSWORDS_CLASH: &str = "Error, the passwords must differ";
const TIER_READ_ONLY: &str = "ERR: read only with TIER (use Nexus commands)";

type Text = String<REPLY_MAX>;

/// An admin's command line, waiting for the radio loop's tick.
struct Command {
    key: [u8; 32],
    timestamp: u32,
    text: String<MAX_TEXT>,
    scope: OwnScope,
    hash_size_bits: u8,
    /// The SF it was heard on, for the reply.
    sf: u8,
}

/// A reply on its way out, one message per tick.
struct Reply {
    key: [u8; 32],
    /// The command's `xx|` prefix, reflected on every message.
    prefix: String<3>,
    text: Text,
    sent: usize,
    scope: OwnScope,
    hash_size_bits: u8,
    sf: u8,
}

/// Everything behind a first login, allocated then (PSRAM when the board
/// has it).
struct Session {
    server: Server,
    command: Option<Command>,
    reply: Option<Reply>,
    /// `tempradio`: when (uptime ms) the LoRa config it replaced comes back.
    temp_radio: Option<(u32, LoRaConfig)>,
}

struct Live {
    session: Option<&'static mut Session>,
    access: Access,
}

static LIVE: Mutex<RefCell<Live>> = Mutex::new(RefCell::new(Live {
    session: None,
    access: Access {
        admin_enabled: false,
        guest_enabled: false,
        admin_password: String::new(),
        guest_password: String::new(),
        ro_password: String::new(),
    },
}));

#[cold]
#[inline(never)]
fn place_session() -> &'static mut Session {
    state::place_for_good(Session {
        server: Server::new(),
        command: None,
        reply: None,
        temp_radio: None,
    })
}

fn with_session<R>(f: impl FnOnce(&mut Session, &Access) -> R) -> R {
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        let live = &mut *live;
        f(live.session.get_or_insert_with(place_session), &live.access)
    })
}

/// [`with_session`] when someone logged in before; never allocates.
fn with_existing<R>(f: impl FnOnce(&mut Session, &Access) -> R) -> Option<R> {
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        let live = &mut *live;
        live.session
            .as_deref_mut()
            .map(|session| f(session, &live.access))
    })
}

/// Who may log in.
pub fn access() -> Access {
    critical_section::with(|cs| LIVE.borrow(cs).borrow().access.clone())
}

/// Clients logged in.
pub fn clients() -> u8 {
    with_existing(|session, _| session.server.clients().len() as u8).unwrap_or(0)
}

/// `JC ADMIN` / `JC GUEST`: stores who may log in, saves it, and logs
/// every client out.
pub fn set_access(access: Access) {
    store_access(access);
    with_existing(|session, _| session.server.clear());
}

/// The command line's `password` / `set guest.password`: as
/// [`set_access`], and the clients stay (upstream keeps them too).
fn store_access(access: Access) {
    critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().access = access);
    state::request_save(state::SaveRequest::JenCoreAdmin);
}

/// The command line's password changes: `access` with one of them changed,
/// saved unless two are now the same (upstream v1.19).
fn change_password(change: impl FnOnce(&mut Access)) -> bool {
    let mut access = access();
    change(&mut access);
    let differ = access.passwords_differ();
    if differ {
        store_access(access);
    }
    differ
}

/// A command line our app sent another node (timestamp, flags, text). If
/// that node is an admin here, the line must not run on us when somebody
/// sends it back.
pub fn note_sent(plain: &[u8]) {
    with_existing(|session, _| session.server.note_sent(plain));
}

/// Boot: the saved passwords and enable bits.
pub fn load(files: &mut dyn Files) {
    let mut file = [0u8; admin::FILE_LEN];
    let Some(len) = files.read(ACCESS_FILE, &mut file) else {
        return;
    };
    match file.get(..len).and_then(Access::decode) {
        Some(access) => {
            critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().access = access);
        }
        None => state::log(format_args!("jencore: {ACCESS_FILE} rejected")),
    }
}

/// Writes [`ACCESS_FILE`].
pub fn save(files: &mut dyn Files) -> bool {
    files.write(ACCESS_FILE, &access().encode())
}

/// Our MeshCore key pair.
pub(crate) fn identity() -> Option<([u8; 64], [u8; 32])> {
    crate::jencore::peek(|repeater| {
        repeater
            .and_then(|repeater| repeater.identity.as_ref())
            .map(|identity| (identity.private_key(), identity.public_key))
    })
}

pub(crate) fn uptime_s() -> u32 {
    (state::now_ms64() / 1000) as u32
}

/// Upstream `getCurrentTimeUnique`: our clock, never the same twice.
pub(crate) fn unique_timestamp() -> u32 {
    let now = state::epoch_now().unwrap_or(0);
    crate::jc_companion::with_companion(|companion| companion.next_tx_timestamp(now))
}

/// A received frame, before the companion: true when it was for the admin
/// server (a login, a request, a command line, a client's path).
pub fn handle_frame(frame: &[u8], info: &FrameInfo, snr: f32, rssi: i32) -> bool {
    let access = access();
    if access.is_off() {
        return false;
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
    let Some((private, our_key)) = identity() else {
        return false;
    };
    // The key exchange of a login runs before the lock, not in it.
    let anon_secret = admin::anon_secret(&private, &our_key, frame, info);
    let now_s = uptime_s();
    let (incoming, limited) = with_session(|session, access| {
        let incoming =
            session
                .server
                .receive(anon_secret.as_ref(), &our_key, access, frame, info, now_s);
        (incoming, session.server.logins.take_tripped())
    });
    if limited {
        state::log(format_args!(
            "jencore admin: 4 wrong passwords, logins ignored for up to 180 s"
        ));
    }
    let Some(incoming) = incoming else {
        return false;
    };
    answer(incoming, frame, info, our_key[0], snr, rssi);
    true
}

/// Upstream `sendFloodReply`: the scope the answer to `frame` floods with.
pub(crate) fn reply_scope(frame: &[u8], info: &FrameInfo) -> OwnScope {
    state::with_nexus_vault(|vault| oximesh_nexus::jencore::regions(vault)).reply_scope(frame, info)
}

#[inline(never)]
fn answer(incoming: Incoming, frame: &[u8], info: &FrameInfo, our_hash: u8, snr: f32, rssi: i32) {
    let mut data: Vec<u8, MAX_ANSWER> = Vec::new();
    let reply = match incoming {
        Incoming::Nothing => return,
        Incoming::Login { reply, permissions } => {
            state::log(format_args!(
                "jencore admin: login {:02x}{:02x}{:02x}{:02x} perms={permissions}",
                reply.key[0], reply.key[1], reply.key[2], reply.key[3]
            ));
            let ok = Server::login_ok(unique_timestamp(), permissions, state::random_u32());
            let _ = data.extend_from_slice(&ok);
            reply
        }
        Incoming::Anon {
            reply,
            kind,
            timestamp,
        } => {
            let _ = data.extend_from_slice(&timestamp.to_le_bytes());
            let _ = data.extend_from_slice(&state::epoch_now().unwrap_or(0).to_le_bytes());
            anonymous(kind, &mut data);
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
        Incoming::Command {
            key,
            timestamp,
            text,
        } => {
            let command = Command {
                key,
                timestamp,
                text,
                scope: reply_scope(frame, info),
                hash_size_bits: info.path_hash_size.saturating_sub(1) << 6,
                sf: crate::radio_task::rx_sf_tier() & 0x0F,
            };
            with_session(|session, _| session.command = Some(command));
            return;
        }
    };
    send_response(&reply, &data, frame, info, our_hash);
}

#[inline(never)]
fn send_response(reply: &ReplyTo, data: &[u8], frame: &[u8], info: &FrameInfo, our_hash: u8) {
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    let Some(len) = reply.response(our_hash, data, &mut out) else {
        return;
    };
    let scope = if reply.floods() {
        reply_scope(frame, info)
    } else {
        OwnScope::Home
    };
    if !crate::jencore::queue_own_scoped(&out[..len], scope) {
        state::log(format_args!("jencore admin: answer not queued"));
    }
}

/// Upstream `handleAnonRegionsReq` / `OwnerReq` / `ClockReq`, after the
/// tag and our clock.
fn anonymous(kind: u8, out: &mut Vec<u8, MAX_ANSWER>) {
    match kind {
        admin::ANON_REGIONS => {
            let regions = state::with_nexus_vault(|vault| oximesh_nexus::jencore::regions(vault));
            let mut names: String<{ MAX_ANSWER - 8 }> = String::new();
            if regions.allow_unscoped {
                let _ = names.push('*');
            }
            for name in regions.names() {
                let name = name.strip_prefix('#').unwrap_or(name);
                if names.len() + name.len() + 1 > names.capacity() {
                    break;
                }
                if !names.is_empty() {
                    let _ = names.push(',');
                }
                let _ = names.push_str(name);
            }
            let _ = out.extend_from_slice(names.as_bytes());
        }
        admin::ANON_OWNER => {
            // Upstream: name, a newline, the owner info (we keep none).
            let _ = out.extend_from_slice(crate::jencore::advert_name().as_bytes());
            let _ = out.push(b'\n');
        }
        _ => {
            // Upstream's features byte: bit 7 says the repeater is off.
            let relays = crate::jencore::can_relay()
                && state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).relay);
            let _ = out.push(if relays { 0 } else { 0x80 });
        }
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
        admin::REQ_GET_STATUS => status(snr, rssi, out),
        admin::REQ_GET_TELEMETRY => {
            // Cayenne LPP: channel 1, voltage (0.01 V), as upstream's base
            // telemetry.
            let centivolts = state::device_telemetry().voltage_mv.unwrap_or(0) / 10;
            let centivolts = centivolts.min(u32::from(u16::MAX)) as u16;
            let _ = out.extend_from_slice(&[1, 116]);
            let _ = out.extend_from_slice(&centivolts.to_be_bytes());
        }
        admin::REQ_GET_ACCESS_LIST if admin && at(1) == 0 && at(2) == 0 => {
            with_existing(|session, _| session.server.access_list(out));
        }
        admin::REQ_GET_NEIGHBOURS if at(1) == 0 => neighbours(request, out),
        admin::REQ_GET_OWNER_INFO => {
            // Upstream: version, name, owner info (we keep none).
            for part in [
                "OxiMesh ",
                crate::VERSION_ID,
                "\n",
                crate::jencore::advert_name().as_str(),
                "\n",
            ] {
                let _ = out.extend_from_slice(part.as_bytes());
            }
        }
        _ => return false,
    }
    true
}

/// Upstream `RepeaterStats` (56 bytes, little endian), from OxiCore's
/// counters: the MeshCore side of the node.
pub(crate) fn status(snr: f32, rssi: i32, out: &mut Vec<u8, MAX_ANSWER>) {
    let (counters, queued) = crate::jencore::peek(|repeater| {
        repeater.map_or((Default::default(), 0), |repeater: &repeater::Repeater| {
            (repeater.counters, repeater.queued())
        })
    });
    let mut stats = [0u8; 56];
    let mut put = |at: usize, len: usize, value: u32| {
        stats[at..at + len].copy_from_slice(&value.to_le_bytes()[..len]);
    };
    let short = |value: u32| value.min(u32::from(u16::MAX));
    put(
        0,
        2,
        short(state::device_telemetry().voltage_mv.unwrap_or(0)),
    );
    put(2, 2, queued as u32);
    put(4, 2, crate::radio_stats::noise_floor() as u32);
    put(6, 2, rssi as u32);
    let words = [
        counters.rx_seen,
        counters.tx_flood.wrapping_add(counters.tx_direct),
        counters.tx_airtime_ms / 1000,
        uptime_s(),
        counters.tx_flood,
        counters.tx_direct,
        counters.rx_flood_all,
        counters.rx_direct_all,
    ];
    for (index, word) in words.into_iter().enumerate() {
        put(8 + index * 4, 4, word);
    }
    // 40: err_events (none), 42: last SNR x4, 44: direct dups (not
    // counted), 46: flood dups.
    put(42, 2, (snr * 4.0) as i32 as u32);
    put(46, 2, short(counters.rx_dup));
    put(48, 4, counters.rx_airtime_ms / 1000);
    put(
        52,
        4,
        state::PACKETS_RX_BAD.load(core::sync::atomic::Ordering::Relaxed),
    );
    let _ = out.extend_from_slice(&stats);
}

/// Our neighbours, sorted as upstream's `order_by`: 0 newest first, 1
/// oldest first, 2 strongest first, 3 weakest first. They are the nodes
/// that answered `JC DISCOVER` (upstream lists repeaters whose zero-hop
/// ADVERT it heard), with the SNR they heard us at.
fn sorted_neighbours(order_by: u8) -> Vec<repeater::Neighbor, { repeater::MAX_NEIGHBORS }> {
    let mut list: Vec<repeater::Neighbor, { repeater::MAX_NEIGHBORS }> =
        crate::jencore::peek(|repeater| {
            repeater.map_or_else(Vec::new, |repeater| {
                Vec::from_slice(repeater.neighbors()).unwrap_or_default()
            })
        });
    let now = state::now_ms();
    let rank = |neighbor: &repeater::Neighbor| -> i64 {
        let age = i64::from(now.wrapping_sub(neighbor.seen_ms));
        match order_by {
            1 => -age,
            2 => -i64::from(neighbor.snr_q4),
            3 => i64::from(neighbor.snr_q4),
            _ => age,
        }
    };
    // A handful of entries: an insertion sort, not the library's.
    for i in 1..list.len() {
        let mut j = i;
        while j > 0 && rank(&list[j - 1]) > rank(&list[j]) {
            list.swap(j - 1, j);
            j -= 1;
        }
    }
    list
}

/// Upstream `REQ_TYPE_GET_NEIGHBOURS`: the total, the count sent, then per
/// neighbour a key prefix, the seconds since it was heard and its SNR x4.
fn neighbours(request: &[u8], out: &mut Vec<u8, MAX_ANSWER>) {
    let at = |index: usize| request.get(index).copied().unwrap_or(0);
    let count = usize::from(at(2));
    let offset = usize::from(u16::from_le_bytes([at(3), at(4)]));
    let prefix = usize::from(at(6)).min(32);
    let list = sorted_neighbours(at(5));
    let now = state::now_ms();
    let total_at = out.len();
    let _ = out.extend_from_slice(&[0; 4]);
    let mut sent = 0u16;
    // Upstream's results buffer is 130 bytes.
    for neighbor in list.iter().skip(offset).take(count) {
        if out.len() - total_at - 4 + prefix + 5 > 130 {
            break;
        }
        let _ = out.extend_from_slice(&neighbor.public_key[..prefix]);
        let ago = now.wrapping_sub(neighbor.seen_ms) / 1000;
        let _ = out.extend_from_slice(&ago.to_le_bytes());
        let _ = out.push(neighbor.snr_q4 as u8);
        sent += 1;
    }
    out[total_at..total_at + 2].copy_from_slice(&(list.len() as u16).to_le_bytes());
    out[total_at + 2..total_at + 4].copy_from_slice(&sent.to_le_bytes());
}

/// Radio loop tick: a waiting command line runs here (not inside the
/// receive path), its reply goes out one message at a time, and a
/// `tempradio` ends.
pub fn tick(now: u32) {
    let Some((command, revert)) = with_existing(|session, _| {
        let revert = match &session.temp_radio {
            Some((at, _)) if (now.wrapping_sub(*at) as i32) >= 0 => session.temp_radio.take(),
            _ => None,
        };
        (session.command.take(), revert)
    }) else {
        return;
    };
    if let Some((_, lora)) = revert {
        state::log(format_args!("jencore admin: tempradio over"));
        // Staged: it is saved too, so the file surely holds it again.
        state::stage_lora(lora);
    }
    if let Some(command) = command {
        run(command);
    }
    send_next();
}

/// Runs one command line and keeps its reply for [`send_next`].
#[inline(never)]
fn run(command: Command) {
    let line = command.text.trim_matches(' ');
    // Upstream: an optional `xx|` prefix (the companion's CLI) is
    // reflected.
    let (prefix, line) = match line.as_bytes() {
        bytes if bytes.len() > 4 && bytes[2] == b'|' && line.is_char_boundary(3) => {
            (&line[..3], &line[3..])
        }
        _ => ("", line),
    };
    // A password, PSK or key never goes to the log.
    let (shown, cut) = crate::nexus::loggable(line);
    let more = if cut { " ..." } else { "" };
    state::log(format_args!("jencore admin: CLI {shown}{more}"));
    let mut reply = Reply {
        key: command.key,
        prefix: String::try_from(prefix).unwrap_or_default(),
        text: String::new(),
        sent: 0,
        scope: command.scope,
        hash_size_bits: command.hash_size_bits,
        sf: command.sf,
    };
    let nexus = strip_word(line, "nexus");
    if nexus.is_some() || !upstream_cli(line, &command, &mut reply.text) {
        nexus_cli(nexus.unwrap_or(line), &mut reply.text);
    }
    if reply.text.is_empty() {
        return;
    }
    with_session(|session, _| session.reply = Some(reply));
}

/// `line` after `word` and a space, any case.
fn strip_word<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let head = line.get(..word.len())?;
    let rest = &line[word.len()..];
    (head.eq_ignore_ascii_case(word) && rest.starts_with(' ')).then(|| rest.trim_start_matches(' '))
}

/// Appends as much of `text` as fits.
fn push(out: &mut Text, text: &str) {
    let room = out.capacity() - out.len();
    let _ = out.push_str(&text[..admin::floor_char_boundary(text, room)]);
}

/// A Nexus command, as the serial console runs it; upstream's "Unknown
/// command" when Nexus has none.
#[inline(never)]
fn nexus_cli(line: &str, out: &mut Text) {
    match crate::nexus::run_cli(line) {
        Some(response) => {
            push(out, response.reply().trim_end());
            let report = response.report_text().trim_end();
            if !report.is_empty() {
                if !out.is_empty() {
                    push(out, "\n");
                }
                push(out, report);
            }
            if out.is_empty() {
                push(out, "OK");
            }
        }
        None => push(out, "Unknown command"),
    }
}

/// The next message of the reply, when OxiCore's queue has no frame of
/// ours waiting.
#[inline(never)]
fn send_next() {
    let pending = with_existing(|session, _| session.reply.is_some()).unwrap_or(false);
    if !pending || crate::jencore::peek(|r| r.is_some_and(|r| r.has_pending_own())) {
        return;
    }
    let Some((_, our_key)) = identity() else {
        return;
    };
    let timestamp = unique_timestamp();
    let mut out = [0u8; repeater::MAX_FRAME_LEN];
    let built = with_existing(|session, _| {
        let reply = session.reply.as_mut()?;
        let rest = &reply.text[reply.sent..];
        let room = MAX_TEXT - reply.prefix.len();
        let mut take = admin::floor_char_boundary(rest, room);
        // A cut inside the text is made at a line end when there is one in
        // the second half.
        if take < rest.len() {
            if let Some(line_end) = rest[..take].rfind('\n').filter(|&at| at >= take / 2) {
                take = line_end + 1;
            }
        }
        let mut message: String<MAX_TEXT> = String::new();
        let _ = message.push_str(&reply.prefix);
        let _ = message.push_str(rest[..take].trim_end_matches('\n'));
        let sent = session.server.text(
            &reply.key,
            our_key[0],
            timestamp,
            &message,
            reply.hash_size_bits,
            &mut out,
        );
        let (scope, sf) = (reply.scope, reply.sf);
        reply.sent += take;
        if reply.sent >= reply.text.len() || sent.is_none() {
            // Done, or the admin is gone.
            session.reply = None;
        }
        sent.map(|(len, floods)| (len, if floods { scope } else { OwnScope::Home }, sf))
    })
    .flatten();
    if let Some((len, scope, sf)) = built {
        if !crate::jencore::queue_answer(&out[..len], scope, sf) {
            // No room or no transmitting: the rest is dropped.
            with_existing(|session, _| session.reply = None);
        }
    }
}

/// `value` (thousandths) as a decimal without trailing zeros.
fn write_milli(out: &mut Text, value: u32) {
    let _ = write!(out, "{}", value / 1000);
    let fraction = value % 1000;
    if fraction != 0 {
        let mut digits: String<3> = String::new();
        let _ = write!(digits, "{fraction:03}");
        let _ = write!(out, ".{}", digits.trim_end_matches('0'));
    }
}

/// A decimal such as `869.525` in thousandths; `None` when it is not one.
fn parse_milli(text: &str) -> Option<u32> {
    let text = text.trim_matches(' ');
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() || fraction.len() > 6 {
        return None;
    }
    let mut value = whole.parse::<u32>().ok()?.checked_mul(1000)?;
    let mut scale = 100;
    for digit in fraction.bytes().take(3) {
        if !digit.is_ascii_digit() {
            return None;
        }
        value += u32::from(digit - b'0') * scale;
        scale /= 10;
    }
    Some(value)
}

/// Hour, minute, day, month and year (UTC) of epoch seconds.
fn utc(epoch: u32) -> (u32, u32, u32, u32, u32) {
    let days = epoch / 86_400;
    let secs = epoch % 86_400;
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u32::from(month <= 2);
    (secs / 3600, secs % 3600 / 60, day, month, year)
}

fn write_clock(out: &mut Text, epoch: u32) {
    let (hour, minute, day, month, year) = utc(epoch);
    let _ = write!(out, "{hour:02}:{minute:02} - {day}/{month}/{year} UTC");
}

/// Upstream's `clock sync` and `time`: the clock only goes forward.
fn set_clock(epoch: u32, out: &mut Text) -> bool {
    // 0 is `time <not a number>`: a clockless node was set to 1970 (review
    // H-17c); upstream's clock starts at 15 May 2024, so it refuses 0 too.
    if epoch == 0 || state::epoch_now().is_some_and(|now| epoch <= now) {
        return false;
    }
    state::set_wall_clock(state::ClockQuality::Ntp, epoch, true);
    push(out, "OK - clock set: ");
    write_clock(out, epoch);
    true
}

fn tier_on() -> bool {
    crate::tier_radio::active().is_some()
}

fn temp_radio_running() -> bool {
    with_existing(|session, _| session.temp_radio.is_some()).unwrap_or(false)
}

fn update_config(change: impl FnOnce(&mut repeater::Config)) {
    state::with_nexus_vault(|vault| oximesh_nexus::jencore::update(vault, change));
}

fn config() -> repeater::Config {
    state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault))
}

/// Upstream's repeater commands (`MyMesh::handleCommand`, `CommonCLI`,
/// `CommonRadioPrefs`) that mean something on this node. False: not one of
/// them (Nexus is asked next).
#[inline(never)]
fn upstream_cli(line: &str, command: &Command, out: &mut Text) -> bool {
    if line == "reboot" {
        state::request_reset(5);
        push(out, "OK - reboot in 5 s");
    } else if line == "advert" || line == "advert.zerohop" {
        let flood = line == "advert";
        push(
            out,
            match (crate::jencore::advert_now(flood), flood) {
                (true, true) => "OK - Advert sent",
                (true, false) => "OK - zerohop advert sent",
                (false, _) => "ERR: advert not queued",
            },
        );
    } else if line == "clock" {
        match state::epoch_now() {
            Some(now) => write_clock(out, now),
            None => push(out, "(clock not set)"),
        }
    } else if line == "clock sync" {
        if !set_clock(command.timestamp.saturating_add(1), out) {
            push(out, "ERR: clock cannot go backwards");
        }
    } else if let Some(arg) = line.strip_prefix("time ") {
        if !set_clock(arg.trim_matches(' ').parse().unwrap_or(0), out) {
            push(out, "(ERR: clock cannot go backwards)");
        }
    } else if line == "neighbors" {
        let now = state::now_ms();
        for neighbor in &sorted_neighbours(0) {
            if out.len() >= 134 {
                break;
            }
            let key = &neighbor.public_key;
            let _ = write!(
                out,
                "{}{:02x}{:02x}{:02x}{:02x}:{}:{}",
                if out.is_empty() { "" } else { "\n" },
                key[0],
                key[1],
                key[2],
                key[3],
                now.wrapping_sub(neighbor.seen_ms) / 1000,
                neighbor.snr_q4
            );
        }
        if out.is_empty() {
            push(out, "-none-");
        }
    } else if line == "discover.neighbors" {
        push(
            out,
            match crate::jencore::discover() {
                Some(_) => "OK - Discover sent",
                None => "ERR: discover not queued",
            },
        );
    } else if line == "clear stats" {
        crate::jencore::with(|repeater| repeater.counters = Default::default());
        push(out, "(OK - stats reset)");
    } else if line == "ver" {
        let _ = write!(
            out,
            "OxiMesh {} (Build: {})",
            crate::VERSION_ID,
            state::board_info().build_date
        );
    } else if line == "board" {
        push(out, state::board_info().env);
    } else if let Some(new) = line.strip_prefix("password ") {
        match admin::password(new).filter(|new| !new.is_empty()) {
            Some(new) => {
                if change_password(|access| access.admin_password = new.clone()) {
                    let _ = write!(out, "password now: {new}");
                } else {
                    push(out, PASSWORDS_CLASH);
                }
            }
            None => push(out, "Error, 1 to 15 characters"),
        }
    } else if let Some(arg) = line.strip_prefix("setperm ") {
        set_permissions(arg, out);
    } else if let Some(arg) = line.strip_prefix("tempradio ") {
        temp_radio(arg, out);
    } else if let Some(name) = line.strip_prefix("get ") {
        return get(name.trim_matches(' '), out);
    } else if let Some(setting) = line.strip_prefix("set ") {
        return set(setting, out);
    } else {
        return false;
    }
    true
}

/// Upstream `setperm {pubkey-hex} {permissions}`. The list is in RAM: it
/// lasts until the next boot.
fn set_permissions(arg: &str, out: &mut Text) {
    let Some((hex, permissions)) = arg.split_once(' ') else {
        return push(out, "Err - bad params");
    };
    let mut key = [0u8; 32];
    let len = (hex.len() / 2).min(32);
    for (i, byte) in key[..len].iter_mut().enumerate() {
        match hex
            .get(i * 2..i * 2 + 2)
            .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        {
            Some(value) => *byte = value,
            None => return push(out, "Err - bad pubkey"),
        }
    }
    let permissions = permissions.trim_matches(' ').parse::<u8>().unwrap_or(0);
    // A whole key gets its secret here, outside the lock.
    let secret = (len == 32)
        .then(identity)
        .flatten()
        .and_then(|(private, _)| oximesh_meshcore::companion::shared_secret(&private, &key));
    let done = with_session(|session, _| {
        session
            .server
            .set_permissions(&key[..len], secret, permissions)
    });
    push(out, if done { "OK" } else { "Err - invalid params" });
}

/// `freq,bw,sf,cr[,minutes]`: kHz, Hz, SF, CR and the fifth number.
fn radio_params(arg: &str) -> Option<(u32, u32, u8, u8, u32)> {
    let mut parts = arg.split(',');
    let freq_khz = parse_milli(parts.next()?)?;
    let bw_hz = parse_milli(parts.next()?)?;
    let sf = parts.next()?.trim_matches(' ').parse().ok()?;
    let cr = parts.next()?.trim_matches(' ').parse().ok()?;
    let minutes = parts
        .next()
        .and_then(|minutes| minutes.trim_matches(' ').parse().ok())
        .unwrap_or(0);
    crate::mc_companion::radio_valid(freq_khz, bw_hz, sf, cr)
        .then_some((freq_khz, bw_hz, sf, cr, minutes))
}

/// Upstream `tempradio {freq},{bw},{sf},{cr},{minutes}`: the radio
/// settings for a while (not saved), then the ones before come back.
fn temp_radio(arg: &str, out: &mut Text) {
    if tier_on() {
        return push(out, TIER_READ_ONLY);
    }
    let Some((freq_khz, bw_hz, sf, cr, minutes)) =
        radio_params(arg).filter(|params| (1..=1440).contains(&params.4))
    else {
        return push(out, "Error, invalid params");
    };
    let before = state::config().lora.clone();
    let until = state::now_ms().wrapping_add(minutes * 60_000);
    // A second `tempradio` keeps the first one's way back.
    with_session(|session, _| match &mut session.temp_radio {
        Some((at, _)) => *at = until,
        None => session.temp_radio = Some((until, before)),
    });
    let mut config = state::config();
    config.set_lora(crate::mc_companion::lora_with(freq_khz, bw_hz, sf, cr));
    state::set_config(config);
    let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::ReloadLink);
    let _ = write!(out, "OK - temp params for {minutes} mins");
}

/// Upstream `get {name}`. False: a name we do not have.
fn get(name: &str, out: &mut Text) -> bool {
    let config = config();
    push(out, "> ");
    let number = match name {
        "flood.max" => i32::from(config.flood_max),
        "flood.max.unscoped" => i32::from(config.flood_max_unscoped),
        "flood.max.advert" => i32::from(config.flood_max_advert),
        "advert.interval" => i32::from(config.advert_local_min),
        "flood.advert.interval" => i32::from(config.advert_flood_min / 60),
        "path.hash.mode" => i32::from(config.path_hash_size) - 1,
        "tx" => i32::from(state::tx_power_dbm()),
        _ => return get_text(name, config.relay, out),
    };
    let _ = write!(out, "{number}");
    true
}

/// [`get`]'s settings that are not one number.
fn get_text(name: &str, relay: bool, out: &mut Text) -> bool {
    match name {
        "name" => push(out, &crate::jencore::advert_name()),
        "repeat" => push(out, if relay { "on" } else { "off" }),
        "guest.password" => push(out, &access().guest_password),
        "ro.password" => push(out, &access().ro_password),
        "public.key" => {
            for byte in identity().map_or([0; 32], |(_, key)| key) {
                let _ = write!(out, "{byte:02x}");
            }
        }
        "role" => {
            let role = crate::routing::role().0 as u32;
            push(
                out,
                if repeater::node_type_for_role(role) == repeater::ADV_TYPE_REPEATER {
                    "repeater"
                } else {
                    "companion"
                },
            );
        }
        "radio" | "freq" => {
            let link = crate::mc_companion::meshcore_link();
            write_milli(out, (link.frequency_hz + 500) / 1000);
            if let (true, oximesh_radio::Modulation::Lora(params)) =
                (name == "radio", link.modulation)
            {
                push(out, ",");
                write_milli(out, params.bandwidth_hz);
                let _ = write!(out, ",{},{}", params.spreading_factor, params.coding_rate);
            }
        }
        _ => {
            out.clear();
            return false;
        }
    }
    true
}

/// Upstream `set {name} {value}`. False: a name we do not have. These
/// settings live in the Nexus vault: the change is the live value, and the
/// reply says it lasts until a `SAVE`.
fn set(setting: &str, out: &mut Text) -> bool {
    let (name, value) = setting.split_once(' ').unwrap_or((setting, ""));
    let number = value.trim_matches(' ').parse::<u32>().unwrap_or(u32::MAX);
    let done = match name {
        "repeat" => {
            let on = !value.starts_with("off");
            update_config(|config| config.relay = on);
            Ok(if on {
                "OK - repeat is now ON"
            } else {
                "OK - repeat is now OFF"
            })
        }
        "flood.max" | "flood.max.unscoped" | "flood.max.advert" if number <= 64 => {
            let max = number as u8;
            update_config(|config| {
                let (mut all, mut unscoped, mut advert) = (
                    config.flood_max,
                    config.flood_max_unscoped,
                    config.flood_max_advert,
                );
                match name {
                    "flood.max" => all = max,
                    "flood.max.unscoped" => unscoped = max,
                    _ => advert = max,
                }
                config.set_flood_limits(all, unscoped, advert);
            });
            Ok("OK")
        }
        "flood.max" | "flood.max.unscoped" | "flood.max.advert" => Err("Error, max 64"),
        "advert.interval" | "flood.advert.interval" => {
            // Local: minutes, 60 to 240. Flood: hours, 3 to 168. 0: off.
            let flood = name == "flood.advert.interval";
            let range = if flood { 3..=168 } else { 60..=240 };
            if number == 0 || range.contains(&number) {
                update_config(|config| {
                    let (local, far) = if flood {
                        (config.advert_local_min, (number * 60) as u16)
                    } else {
                        (number as u16, config.advert_flood_min)
                    };
                    config.set_advert_intervals(local, far);
                });
                crate::jencore::refresh_advert_schedule();
                Ok("OK")
            } else if flood {
                Err("Error: interval range is 3-168 hours")
            } else {
                Err("Error: interval range is 60-240 minutes")
            }
        }
        "path.hash.mode" if number <= 2 => {
            update_config(|config| config.set_path_hash_size(number as u8 + 1));
            Ok("OK")
        }
        "path.hash.mode" => Err("Error, must be 0,1, or 2"),
        _ => return set_saved(name, value, out),
    };
    match done {
        Ok(text) => {
            push(out, text);
            push(out, UNTIL_REBOOT);
        }
        Err(text) => push(out, text),
    }
    true
}

/// [`set`]'s settings that are saved at once: the guest password, and the
/// radio ones (the node's LoRa config; refused with TIER).
fn set_saved(name: &str, value: &str, out: &mut Text) -> bool {
    let reply = match name {
        "guest.password" | "ro.password" => match admin::password(value) {
            Some(new) => {
                let changed = change_password(|access| {
                    if name == "ro.password" {
                        access.ro_password = new;
                    } else {
                        access.guest_password = new;
                    }
                });
                if changed {
                    "OK"
                } else {
                    PASSWORDS_CLASH
                }
            }
            None => "Error, at most 15 characters",
        },
        "radio" | "tx" if tier_on() => TIER_READ_ONLY,
        // Saving now would keep the temporary settings for good.
        "radio" | "tx" if temp_radio_running() => "ERR: tempradio is running",
        "radio" => match radio_params(value) {
            Some((freq_khz, bw_hz, sf, cr, _)) => {
                // Not upstream's "reboot to apply": the node's LoRa config
                // changes 5 s from now, and is saved.
                state::stage_lora(crate::mc_companion::lora_with(freq_khz, bw_hz, sf, cr));
                "OK - applies in 5 s"
            }
            None => "Error, invalid radio params",
        },
        "tx" => match value.trim_matches(' ').parse::<i8>() {
            Ok(dbm) if crate::mc_companion::tx_power_valid(dbm) => {
                let mut lora = state::config().lora.clone();
                lora.set_tx_power(dbm);
                state::stage_lora(lora);
                "OK"
            }
            _ => "Error, invalid tx power",
        },
        _ => return false,
    };
    push(out, reply);
    true
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use oximesh_meshcore::companion::{self, Companion};
    use oximesh_meshcore::repeater::Identity;
    use std::string::String as StdString;
    use std::vec::Vec as StdVec;

    /// OxiCore's queued frames, as if each went on air.
    fn sent_frames() -> StdVec<StdVec<u8>> {
        let mut frames = StdVec::new();
        let mut out = [0u8; repeater::MAX_FRAME_LEN];
        while let Some((len, own)) = crate::jencore::take_due(&mut out) {
            crate::jencore::sent(own, 0, out[0]);
            frames.push(out[..len].to_vec());
        }
        frames
    }

    /// A whole session as the MeshCore app drives it: an admin logs in,
    /// asks for the status and uses the command line (upstream commands
    /// and Nexus ones); a guest logs in and gets no command line.
    #[test]
    fn a_remote_admin_session() {
        use oximesh_proto::meshtastic::Config_::LoRaConfig_::RegionCode;
        let _nodes = state::node_test_lock();
        let saved = state::config();
        let mut config = saved.clone();
        let mut lora = config.lora().cloned().unwrap_or_default();
        lora.region = RegionCode::Eu868;
        config.set_lora(lora);
        state::set_config(config);
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| {
                config.enabled = true;
                config.relay = true;
            })
        });
        let ours = Identity::from_seed(&[3; 32]).unwrap();
        crate::jencore::with(|repeater| repeater.identity = Identity::from_seed(&[3; 32]));
        let _ = sent_frames();

        // Off: a login is not even looked at.
        let them = Identity::from_seed(&[70; 32]).unwrap();
        let mut client = Companion::new();
        client.set_identity(them.private_key(), them.public_key);
        client.contacts.upsert(&ours.public_key, "node");
        let secret = companion::shared_secret(&them.private_key(), &ours.public_key).unwrap();
        let login = |client: &Companion, timestamp: u32, password: &str| {
            let mut plain = [0u8; 4 + admin::PASSWORD_LEN];
            plain[..4].copy_from_slice(&timestamp.to_le_bytes());
            plain[4..4 + password.len()].copy_from_slice(password.as_bytes());
            let mut out = [0u8; repeater::MAX_FRAME_LEN];
            let len = client
                .anon_datagram(
                    &ours.public_key,
                    &client.make_secret(&ours.public_key).unwrap(),
                    &plain[..4 + password.len()],
                    None,
                    0,
                    &mut out,
                )
                .unwrap();
            let info = FrameInfo::parse(&out[..len]).unwrap();
            handle_frame(&out[..len], &info, 5.0, -70)
        };
        set_access(Access::default());
        assert!(!login(&client, 10, "secreto"));
        assert_eq!(clients(), 0);

        set_access(Access {
            admin_enabled: true,
            guest_enabled: true,
            admin_password: admin::password("secreto").unwrap(),
            guest_password: String::new(),
            ro_password: String::new(),
        });
        assert!(login(&client, 11, "secreto"));
        assert_eq!(clients(), 1);
        let frames = sent_frames();
        assert_eq!(frames.len(), 1);
        let _ = client.handle_frame(&frames[0], core::iter::empty(), 0);
        let ok = client.take_response().expect("login answer");
        // RESP_SERVER_LOGIN_OK, admin, permissions 3, firmware level 2.
        assert_eq!(
            (ok.data[4], ok.data[6], ok.data[7], ok.data[12]),
            (0, 1, 3, 2)
        );

        // A status request: upstream's 56-byte RepeaterStats after the tag.
        let mut timestamp = 20u32;
        let mut request = |client: &mut Companion, payload_type: u8, body: &[u8]| {
            timestamp += 1;
            let mut plain = [0u8; 4 + 64];
            plain[..4].copy_from_slice(&timestamp.to_le_bytes());
            plain[4..4 + body.len()].copy_from_slice(body);
            let mut out = [0u8; repeater::MAX_FRAME_LEN];
            let len = client
                .contact_datagram(
                    &ours.public_key,
                    payload_type,
                    &plain[..4 + body.len()],
                    None,
                    0,
                    &mut out,
                )
                .unwrap();
            let info = FrameInfo::parse(&out[..len]).unwrap();
            (handle_frame(&out[..len], &info, 5.0, -70), timestamp)
        };
        let (taken, tag) = request(&mut client, 0x00, &[admin::REQ_GET_STATUS, 0, 0, 0, 0]);
        assert!(taken);
        let frames = sent_frames();
        assert_eq!(frames.len(), 1);
        let _ = client.handle_frame(&frames[0], core::iter::empty(), 0);
        let status = client.take_response().expect("status");
        assert_eq!(&status.data[..4], &tag.to_le_bytes());
        // Padded to the cipher block: the struct is the first 56 bytes.
        assert!(status.data.len() >= 4 + 56);
        assert_eq!(i16::from_le_bytes([status.data[10], status.data[11]]), -70);
        assert_eq!(i16::from_le_bytes([status.data[46], status.data[47]]), 20);
        // The access list (admins only): our one admin.
        let (taken, _) = request(&mut client, 0x00, &[admin::REQ_GET_ACCESS_LIST, 0, 0]);
        assert!(taken);
        let _ = client.handle_frame(&sent_frames()[0], core::iter::empty(), 0);
        let list = client.take_response().expect("access list");
        assert_eq!(&list.data[4..10], &them.public_key[..6]);
        assert_eq!(list.data[10], admin::ROLE_ADMIN);

        // The command line: each line runs on the tick, the reply comes as
        // CLI data.
        let mut cli = |client: &mut Companion, line: &str| -> StdVec<StdString> {
            let mut body = [0u8; 64];
            body[0] = companion::TXT_FLAGS_CLI_DATA << 2;
            body[1..1 + line.len()].copy_from_slice(line.as_bytes());
            let (taken, _) = request(client, 0x02, &body[..1 + line.len()]);
            assert!(taken, "{line}");
            assert!(sent_frames().is_empty());
            let mut replies = StdVec::new();
            for _ in 0..8 {
                tick(state::now_ms());
                for frame in sent_frames() {
                    let info = FrameInfo::parse(&frame).unwrap();
                    let text = companion::decode_direct_text(
                        &secret,
                        &frame,
                        &info,
                        &ours.public_key,
                        &them.public_key,
                    )
                    .expect("a text for the admin");
                    assert_eq!(text.txt_type, companion::TXT_FLAGS_CLI_DATA);
                    replies.push(StdString::from(text.text.as_str()));
                }
            }
            replies
        };
        let ver = cli(&mut client, "ver");
        assert_eq!(ver.len(), 1);
        assert!(
            ver[0].starts_with(&std::format!("OxiMesh {} (Build: ", crate::VERSION_ID)),
            "{}",
            ver[0]
        );
        assert_eq!(cli(&mut client, "get repeat"), ["> on"]);
        assert_eq!(
            cli(&mut client, "set repeat off"),
            ["OK - repeat is now OFF - until reboot (SAVE keeps it)"]
        );
        assert!(!super::config().relay);
        assert_eq!(cli(&mut client, "ab|get repeat"), ["ab|> off"]);
        assert_eq!(
            cli(&mut client, "set flood.max 9"),
            ["OK - until reboot (SAVE keeps it)"]
        );
        assert_eq!(cli(&mut client, "get flood.max"), ["> 9"]);
        assert_eq!(cli(&mut client, "set flood.max 65"), ["Error, max 64"]);
        assert_eq!(
            cli(&mut client, "set advert.interval 30"),
            ["Error: interval range is 60-240 minutes"]
        );
        let key = cli(&mut client, "get public.key");
        assert_eq!(key[0].len(), 2 + 64);
        assert!(key[0].starts_with(&std::format!(
            "> {:02x}{:02x}",
            ours.public_key[0],
            ours.public_key[1]
        )));
        assert_eq!(cli(&mut client, "neighbors"), ["-none-"]);
        assert_eq!(cli(&mut client, "set guest.password hola"), ["OK"]);
        assert_eq!(cli(&mut client, "get guest.password"), ["> hola"]);
        assert_eq!(cli(&mut client, "password nuevo"), ["password now: nuevo"]);
        assert_eq!(access().admin_password.as_str(), "nuevo");
        // The admin stays logged in through its own password change.
        assert_eq!(clients(), 1);
        // Nexus commands: what upstream's CLI does not know, or by name.
        assert_eq!(
            cli(&mut client, "SETADSB"),
            ["OM ADS-B: OFF 1090MHz frames:0 bad:0 JRAW:off | caps:none"]
        );
        assert_eq!(
            cli(&mut client, "nexus JC ADMIN"),
            ["OM OXICORE: remote admin: ADMIN ON (password set) | GUEST ON (password set) | READONLY (password none) | 1 client(s)"]
        );
        assert_eq!(cli(&mut client, "frobnicate"), ["Unknown command"]);
        assert_eq!(cli(&mut client, "get frobnicate"), ["Unknown command"]);
        assert_eq!(cli(&mut client, "set ro.password mirar"), ["OK"]);
        assert_eq!(cli(&mut client, "get ro.password"), ["> mirar"]);
        for clash in [
            "password mirar",
            "set guest.password mirar",
            "set ro.password hola",
        ] {
            assert_eq!(cli(&mut client, clash), [PASSWORDS_CLASH]);
        }
        assert_eq!(cli(&mut client, "set ro.password "), ["OK"]);
        assert!(access().ro_password.is_empty());
        // A long report comes as several messages, at most four.
        let lora = cli(&mut client, "LRS");
        assert!(lora[0].starts_with("OM LORA Status:"), "{}", lora[0]);
        assert!(lora.len() > 1 && lora.len() <= 4, "{} messages", lora.len());
        assert!(lora.iter().all(|message| message.len() <= MAX_TEXT));

        // A guest: logs in with the guest password, gets the status, and
        // its command line is left to the chat side.
        let guest = Identity::from_seed(&[90; 32]).unwrap();
        let mut visitor = Companion::new();
        visitor.set_identity(guest.private_key(), guest.public_key);
        visitor.contacts.upsert(&ours.public_key, "node");
        assert!(login(&visitor, 5, "hola"));
        assert_eq!(clients(), 2);
        let _ = visitor.handle_frame(&sent_frames()[0], core::iter::empty(), 0);
        let ok = visitor.take_response().expect("guest login");
        assert_eq!((ok.data[4], ok.data[6], ok.data[7]), (0, 0, 0));
        let (taken, _) = request(&mut visitor, 0x00, &[admin::REQ_GET_ACCESS_LIST, 0, 0]);
        assert!(taken);
        assert!(sent_frames().is_empty());
        let mut body = [0u8; 7];
        body[0] = companion::TXT_FLAGS_CLI_DATA << 2;
        body[1..].copy_from_slice(b"reboot");
        let (taken, _) = request(&mut visitor, 0x02, &body);
        assert!(!taken);

        // From the radio: a frame whose header says it has no CRC is
        // dropped, the same frame with one is a login.
        let late = Identity::from_seed(&[110; 32]).unwrap();
        let mut newcomer = Companion::new();
        newcomer.set_identity(late.private_key(), late.public_key);
        let mut out = [0u8; repeater::MAX_FRAME_LEN];
        let len = newcomer
            .anon_datagram(
                &ours.public_key,
                &newcomer.make_secret(&ours.public_key).unwrap(),
                b"\x07\0\0\0hola",
                None,
                0,
                &mut out,
            )
            .unwrap();
        for no_crc in [true, false] {
            let heard = crate::nexus::jctrace::Heard {
                snr: 5.0,
                rssi: -70,
                frequency_error: 0.0,
                coding_rate: Some(1),
                no_crc,
            };
            let known = clients();
            assert!(crate::jencore::handle_frame(
                &out[..len],
                &heard,
                50,
                || false
            ));
            assert_eq!(clients(), known + u8::from(!no_crc));
        }

        // `JC ADMIN OFF` (any change from Nexus) logs everybody out.
        set_access(Access::default());
        assert_eq!(clients(), 0);
        let (taken, _) = request(&mut client, 0x00, &[admin::REQ_GET_STATUS, 0, 0, 0, 0]);
        assert!(!taken);

        crate::jencore::with(|repeater| repeater.identity = None);
        state::with_nexus_vault(|vault| {
            oximesh_nexus::jencore::update(vault, |config| *config = Default::default())
        });
        state::set_config(saved);
    }

    #[test]
    fn decimals_parse_and_print_in_thousandths() {
        assert_eq!(parse_milli("869.525"), Some(869_525));
        assert_eq!(parse_milli(" 62.5 "), Some(62_500));
        assert_eq!(parse_milli("250"), Some(250_000));
        assert_eq!(parse_milli("7.8125"), Some(7_812));
        assert_eq!(parse_milli(".5"), None);
        assert_eq!(parse_milli("8x"), None);
        assert_eq!(parse_milli("8.x"), None);
        let mut out = Text::new();
        write_milli(&mut out, 869_525);
        push(&mut out, ",");
        write_milli(&mut out, 62_500);
        push(&mut out, ",");
        write_milli(&mut out, 250_000);
        assert_eq!(out.as_str(), "869.525,62.5,250");
    }

    #[test]
    fn the_clock_prints_as_upstreams() {
        let mut out = Text::new();
        // 15 May 2024, 10:52:31 UTC (upstream's `clkreboot` time).
        write_clock(&mut out, 1_715_770_351);
        assert_eq!(out.as_str(), "10:52 - 15/5/2024 UTC");
        out.clear();
        write_clock(&mut out, 951_782_400);
        assert_eq!(out.as_str(), "00:00 - 29/2/2000 UTC");
    }

    #[test]
    fn radio_parameters_are_upstreams_ranges() {
        assert_eq!(
            radio_params("869.525,250,11,5"),
            Some((869_525, 250_000, 11, 5, 0))
        );
        assert_eq!(
            radio_params("869.618, 62.5, 8, 8, 30"),
            Some((869_618, 62_500, 8, 8, 30))
        );
        assert_eq!(radio_params("869.525,250,13,5"), None);
        assert_eq!(radio_params("100,250,11,5"), None);
        assert_eq!(radio_params("869.525,250,11"), None);
        assert_eq!(strip_word("nexus JC STATUS", "nexus"), Some("JC STATUS"));
        assert_eq!(strip_word("NEXUS  SAVE", "nexus"), Some("SAVE"));
        assert_eq!(strip_word("nexusx", "nexus"), None);
        assert_eq!(strip_word("ver", "nexus"), None);
    }
}
