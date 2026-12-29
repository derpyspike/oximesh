// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The OxiCore companion on the node (C++ `jencoreCompanion` with its
//! `MeshService` hooks and `JenCoreStore` contacts): JenCore texts become
//! Meshtastic packets for the phone, and the phone's texts on `JC:` channels
//! or to JenCore contacts leave as JenCore frames.
//!
//! Bridged senders get nodes of their own (`name (JC)`, `M` in the top byte)
//! so the phone shows names; those packets are local news only, never sent.

use alloc::vec::Vec;
use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_mesh::NodeNum;
use oximesh_meshcore::companion::{self, Companion, Event, Name, PSEUDO_NODE_NUM, SAVED_IMAGE_MAX};
use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;
use oximesh_proto::meshtastic::{
    Data, HardwareModel, MeshPacket, MeshPacket_, PortNum, Position, Position_, Routing_, User,
};
use oximesh_store::lfs::Files;

use crate::state;

/// The contacts file.
pub const CONTACTS_FILE: &str = "/prefs/jencore_contacts.bin";
const LEGACY_CONTACTS_FILE: &str = "/prefs/meshcore_contacts.bin";
/// Contacts learned from adverts are written at most once a day (Jenny,
/// 2026-11-30; C++ `CONTACTS_SAVE_MIN_MS` is 10 minutes), and before a
/// graceful reboot. Boot counts as a save.
const CONTACTS_SAVE_MIN_MS: u32 = 24 * 60 * 60 * 1000;

/// Asks for a write of changed contacts; true when one was asked for
/// (before a graceful reboot).
#[inline(never)]
pub fn flush_if_dirty() -> bool {
    let loaded = critical_section::with(|cs| LIVE.borrow(cs).borrow().loaded);
    if !loaded {
        return false;
    }
    let fingerprint = fingerprint();
    let save = critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        let changed = live.fingerprint != fingerprint;
        live.fingerprint = fingerprint;
        changed
    });
    if save {
        state::request_save(state::SaveRequest::JenCoreContacts);
    }
    save
}

struct Live {
    /// Created on first use, never freed: in PSRAM on boards that have it.
    companion: Option<&'static mut Companion>,
    /// The contacts file read at boot, imported once we have an identity.
    saved: Option<Vec<u8>>,
    loaded: bool,
    fingerprint: u32,
    last_save_ms: u32,
}

static LIVE: Mutex<RefCell<Live>> = Mutex::new(RefCell::new(Live {
    companion: None,
    saved: None,
    loaded: false,
    fingerprint: 0,
    last_save_ms: 0,
}));

// Out of line and only once: inlined, the companion built here for
// `place_for_good` reserved its whole size (several KB) in the frame of
// every caller, on every call (stack, 2026-12-07).
#[cold]
#[inline(never)]
fn place_companion() -> &'static mut Companion {
    crate::state::place_for_good(Companion::new())
}

/// Runs `f` on the companion (allocated on first use, given our identity).
/// Contacts it pushes out of RAM go to the external flash where there is
/// one with room ([`crate::ext_contacts`]).
fn with<R>(f: impl FnOnce(&mut Companion) -> R) -> R {
    let mut f = Some(f);
    let mut result = None;
    enter(&mut |companion| result = f.take().map(|f| f(companion)));
    // `enter` always runs the closure once.
    result.unwrap_or_else(|| unreachable!())
}

/// The body of [`with`], once for all its callers (not one copy each: the
/// nRF `-oxicore` images are short of flash).
#[inline(never)]
fn enter(f: &mut dyn FnMut(&mut Companion)) {
    let identity = crate::jencore::peek(|repeater| {
        repeater
            .and_then(|repeater| repeater.identity.as_ref())
            .map(|identity| (identity.private_key(), identity.public_key))
    });
    let room = (
        crate::ext_contacts::has_room(false),
        crate::ext_contacts::has_room(true),
    );
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        let companion = live.companion.get_or_insert_with(place_companion);
        // Installed once, and again after the app imported another key.
        if let Some((private, key)) = identity {
            if companion.identity_key() != Some(key) {
                companion.set_identity(private, key);
            }
        }
        companion.contacts.spill = if companion.auto_add.overwrite_oldest() {
            room.1
        } else {
            room.0
        };
        f(companion);
        if crate::ext_contacts::ENABLED {
            hand_over_spilled(companion);
        }
    })
}

/// Contacts pushed out of RAM to the external flash (queued: no flash I/O
/// here). One copy, not one per `with` caller.
#[inline(never)]
fn hand_over_spilled(companion: &mut Companion) {
    for contact in companion.contacts.take_spilled() {
        crate::ext_contacts::spill(&contact);
    }
}

/// A contact back from the external flash, as it was.
pub(crate) fn restore_contact(contact: companion::Contact) {
    with(|companion| {
        companion.contacts.restore(contact);
    });
}

/// Runs `f` on the companion (the MeshCore app shares its contacts).
pub(crate) fn with_companion<R>(f: impl FnOnce(&mut Companion) -> R) -> R {
    with(f)
}

/// Our MeshCore private key, read without the companion's lock.
fn our_private() -> Option<[u8; 64]> {
    crate::jencore::peek(|repeater| {
        repeater
            .and_then(|repeater| repeater.identity.as_ref())
            .map(|identity| identity.private_key())
    })
}

/// The secret we share with `key`, made here with interrupts on (review
/// H-14b): an X25519 is ~43 ms on the ESP32-S3, and inside [`with`] (a
/// critical section) it masked interrupts that long, on a frame anyone
/// could send.
pub(crate) fn make_secret(key: &[u8; 32]) -> Option<[u8; 32]> {
    companion::shared_secret(&our_private()?, key)
}

/// Makes `keys`' secrets outside the lock and hands them to the
/// companion, so what [`with`] runs next finds them made.
#[inline(never)]
fn make_secrets(keys: &[[u8; 32]]) {
    for key in keys {
        if let Some(secret) = make_secret(key) {
            with(|companion| companion.install_secret(key, secret));
        }
    }
}

/// [`with_companion`], after making outside the lock the secret of the
/// contact `which` picks, if it is not made yet.
pub(crate) fn with_secret_for<R>(
    which: impl Fn(&companion::Contact) -> bool,
    f: impl FnOnce(&mut Companion) -> R,
) -> R {
    if let Some(key) = with(|companion| companion.secret_needed(&which)) {
        make_secrets(&[key]);
    }
    with(f)
}

/// Whether `frame` opens with the secret we share with `key` (a contact on
/// the external flash), checked without the lock.
pub(crate) fn opens_from(key: &[u8; 32], frame: &[u8]) -> bool {
    make_secret(key).is_some_and(|secret| Companion::opens_with(&secret, frame))
}

/// Hands an event the MeshCore app did not take to the Meshtastic bridge.
pub(crate) fn report(event: Event) {
    if !crate::mc_companion::takes_delivery(&event) {
        apply(event, None);
    }
}

/// Contacts held, without allocating the companion.
pub fn contact_count() -> u32 {
    let ram = critical_section::with(|cs| {
        LIVE.borrow(cs)
            .borrow()
            .companion
            .as_ref()
            .map_or(0, |companion| companion.contacts.len() as u32)
    });
    ram + crate::ext_contacts::count() as u32
}

/// The contacts as (node, name, key), for `JC CONTACTS` and trace names.
pub fn contacts() -> Vec<(u32, Name, [u8; 32])> {
    critical_section::with(|cs| {
        LIVE.borrow(cs)
            .borrow()
            .companion
            .as_ref()
            .map_or_else(Vec::new, |companion| {
                companion
                    .contacts
                    .iter()
                    .map(|c| (c.node_num, c.name.clone(), c.public_key))
                    .collect()
            })
    })
}

/// C++ `isJenCoreChannel` / `getJenCoreKey`: our `JC:` (or `MC:`) channels
/// with a 16- or 32-byte PSK, as (slot, key).
fn jc_channels() -> heapless::Vec<(u8, heapless::Vec<u8, 32>), 8> {
    let file = state::channels();
    let mut out = heapless::Vec::new();
    for (slot, channel) in file.channels.iter().enumerate() {
        if let Some(key) = jc_key(channel) {
            let _ = out.push((slot as u8, key));
        }
    }
    out
}

fn jc_key(channel: &oximesh_proto::meshtastic::Channel) -> Option<heapless::Vec<u8, 32>> {
    use oximesh_proto::meshtastic::Channel_::Role as ChannelRole;
    let settings = channel.settings()?;
    if channel.role == ChannelRole::Disabled {
        return None;
    }
    let name = settings.name.as_str();
    if !(name.starts_with("JC:") || name.starts_with("MC:")) {
        return None;
    }
    let psk = settings.psk.as_slice();
    let len = companion::normalized_key_len(psk)?;
    heapless::Vec::from_slice(&psk[..len]).ok()
}

/// `channel` is a JenCore channel.
pub fn is_jc_channel(slot: u8) -> bool {
    jc_channels().iter().any(|(s, _)| *s == slot)
}

fn path_len_byte() -> u8 {
    state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).own_path_len_byte())
}

/// Boot: the saved contacts, imported once the identity is there.
pub fn load(files: &mut dyn Files) {
    if !crate::jencore::BUILT {
        return;
    }
    let mut image = alloc::vec![0u8; SAVED_IMAGE_MAX];
    let len = [CONTACTS_FILE, LEGACY_CONTACTS_FILE]
        .iter()
        .find_map(|path| files.read(path, &mut image));
    if let Some(len) = len {
        image.truncate(len);
        critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().saved = Some(image));
    }
}

/// Writes the contacts file (version 3: with each contact's flags, kind,
/// learned path and last ADVERT; on the heap, it is 4.4 KiB at most).
pub fn save(files: &mut dyn Files) -> bool {
    let mut image = alloc::vec![0u8; SAVED_IMAGE_MAX];
    let len = with(|companion| {
        companion.export_contacts(
            &mut image,
            crate::mc_companion::copy_advert,
            crate::mc_companion::copy_route,
        )
    });
    files.write(CONTACTS_FILE, &image[..len])
}

/// What the contacts file holds, to tell when it needs a write: the
/// contacts, the kept ADVERTs and the learned paths.
fn fingerprint() -> u32 {
    with(|companion| companion.contacts_fingerprint())
        ^ crate::mc_companion::adverts_fingerprint()
        ^ crate::mc_companion::routes_fingerprint()
}

/// Radio-loop tick (C++ `jencoreServiceTick`): restore the contacts once,
/// time out deliveries, save the contacts when they changed.
pub fn tick(now: u32) {
    if !crate::jencore::enabled() {
        return;
    }
    let has_identity = crate::jencore::peek(|r| r.is_some_and(|r| r.identity.is_some()));
    if !has_identity {
        return;
    }
    crate::mc_companion::tick(now);
    let saved = critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        if live.loaded {
            return None;
        }
        live.loaded = true;
        live.last_save_ms = now;
        Some(live.saved.take())
    });
    if let Some(saved) = saved {
        let mut events: Vec<Event> = Vec::new();
        let loaded = saved.map_or(0, |image| {
            with(|companion| {
                companion.import_contacts(
                    &image,
                    |event| events.push(event),
                    |_, payload| crate::mc_companion::restore_advert(payload),
                    crate::mc_companion::restore_route,
                )
            })
        });
        for event in events {
            apply(event, None);
        }
        if loaded > 0 {
            state::log(format_args!("jencore: {loaded} contacts restored"));
        }
        let fingerprint = fingerprint();
        critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().fingerprint = fingerprint);
    }
    let mut events: Vec<Event> = Vec::new();
    with(|companion| companion.service(now, |event| events.push(event)));
    for event in events {
        report(event);
    }
    let fingerprint = fingerprint();
    let save = critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        let due = live.fingerprint != fingerprint
            && now.wrapping_sub(live.last_save_ms) >= CONTACTS_SAVE_MIN_MS;
        if due {
            live.fingerprint = fingerprint;
            live.last_save_ms = now;
        }
        due
    });
    if save {
        state::request_save(state::SaveRequest::JenCoreContacts);
    }
}

/// What the radio knew about a frame, for the bridged packet.
#[derive(Clone, Copy)]
pub struct Signal {
    /// SNR in dB.
    pub snr: f32,
    /// RSSI in dBm.
    pub rssi: i32,
    /// Frequency error in Hz (C++ `lastRxFreqErr`).
    pub frequency_error: f32,
    /// Raw LoRa header coding rate (C++ `lastRxCodingRate`).
    pub coding_rate: u8,
}

/// C++ `jen_core_meta` for the frame being handled: `MeshPacket.jc_flags`,
/// `jc_relay_node` and `jc_path`, for the phone only.
#[derive(Clone)]
struct Meta {
    signal: Signal,
    flags: u16,
    relay: u16,
    path: heapless::Vec<u8, JC_PATH_CAP>,
    hops: u8,
}

/// C++ `jen_core_meta::PATH_CAP`: `MeshPacket.jc_path`'s size (20 bytes
/// since Nexus 2.8.301, 24 before).
const JC_PATH_CAP: usize = 20;

/// C++ `packFlags`.
fn pack_flags(
    info: &oximesh_meshcore::FrameInfo,
    frame: &[u8],
    truncated: bool,
    region: Option<u8>,
) -> u16 {
    use oximesh_meshcore::RouteType;
    let route: u16 = match info.route_type {
        RouteType::TransportFlood => 0,
        RouteType::Flood => 1,
        RouteType::Direct => 2,
        RouteType::TransportDirect => 3,
    };
    let scoped = route == 0 && frame.len() >= 5 && u16::from_le_bytes([frame[1], frame[2]]) != 0;
    let mut flags = 1u16;
    if scoped {
        flags |= 1 << 1;
    }
    if truncated {
        flags |= 1 << 2;
    }
    flags |= route << 3;
    flags |= u16::from((frame[0] >> 2) & 0x0F) << 5;
    flags |= u16::from((info.path_hash_size.max(1) - 1) & 0x03) << 9;
    flags |= u16::from(region.unwrap_or(0x07) & 0x07) << 11;
    flags
}

/// C++ `resolveRelayNode`: the contact or known node behind a path hash.
fn relay_node(hash: &[u8]) -> u32 {
    let contact = contacts()
        .into_iter()
        .find(|(_, _, key)| key.starts_with(hash));
    if let Some((num, _, _)) = contact {
        return num;
    }
    critical_section::with(|cs| {
        state::NODES
            .borrow(cs)
            .borrow()
            .iter()
            .find(|r| r.user.public_key.len() == 32 && r.user.public_key.starts_with(hash))
            .map_or(0, |r| r.num.as_u32())
    })
}

/// C++ `copyPathTail`: the most recent whole hashes that fit `jc_path`,
/// and whether any hop was dropped.
fn path_tail(path: &[u8], hash_size: usize) -> (&[u8], bool) {
    if path.is_empty() || hash_size == 0 {
        return (&[], false);
    }
    let keep = (JC_PATH_CAP / hash_size).min(path.len() / hash_size) * hash_size;
    (&path[path.len() - keep..], keep < path.len())
}

fn meta(frame: &[u8], signal: Signal) -> Option<Meta> {
    let info = oximesh_meshcore::FrameInfo::parse(frame)?;
    let size = usize::from(info.path_hash_size);
    let path = info.path(frame).unwrap_or(&[]);
    let (tail, truncated) = path_tail(path, size);
    let relay = path
        .len()
        .checked_sub(size)
        .filter(|_| info.path_hash_count > 0)
        .map_or(0, |at| relay_node(&path[at..]) as u16);
    let region = crate::jencore::with(|repeater| repeater.regions.resolve(frame, &info));
    Some(Meta {
        signal,
        flags: pack_flags(&info, frame, truncated, region),
        relay,
        path: heapless::Vec::from_slice(tail).unwrap_or_default(),
        hops: info.path_hash_count,
    })
}

/// C++ `handleFrame`: a received JenCore frame (before the relay sees it).
/// True when it was addressed to us (so it must not be relayed).
///
/// Its stages run out of line one after another: inlined, all of them sat in
/// one 9 KB frame under the radio and BLE chains (stack, 2026-12-07).
pub fn handle_frame(frame: &[u8], signal: Signal) -> bool {
    forward_raw(frame, &signal);
    fetch_needed_contact(frame);
    let (decoded, for_us) = decode(frame);
    if let Some((event, jc_key)) = decoded {
        deliver(event, jc_key.as_deref(), frame, signal);
    }
    for_us
}

/// The frame to a raw-tunnel listener (JRAW), as heard.
#[inline(never)]
pub(crate) fn forward_raw(frame: &[u8], signal: &Signal) {
    crate::raw_tunnel::forward(
        crate::raw_tunnel::Kind::MeshCore,
        frame,
        crate::rx_meta::RxMeta {
            snr_q4: (signal.snr * 4.0) as i16,
            rssi_dbm: signal.rssi as i16,
            sf_tier: crate::radio_task::rx_sf_tier(),
            frequency_error_hz: signal.frequency_error,
            coding_rate: signal.coding_rate,
        },
    );
}

/// A contact the frame needs comes back from the external flash first.
#[inline(never)]
fn fetch_needed_contact(frame: &[u8]) {
    if crate::ext_contacts::active() {
        let our_byte = crate::jencore::peek(|repeater| {
            repeater
                .and_then(|repeater| repeater.identity.as_ref())
                .map(|identity| identity.public_key[0])
        });
        if let Some(our_byte) = our_byte {
            crate::ext_contacts::before_frame(frame, our_byte);
        }
    }
}

/// A decoded event and, for a group text, its JenCore channel key.
type Decoded = (Event, Option<heapless::Vec<u8, 32>>);

/// The companion's reading of the frame: the event (with the JenCore
/// channel key of a group text), and whether it was addressed to us.
#[inline(never)]
fn decode(frame: &[u8]) -> (Option<Decoded>, bool) {
    // The signature of an ADVERT takes tens of milliseconds: not under the
    // companion's lock, where no interrupt runs.
    let advert = oximesh_meshcore::FrameInfo::parse(frame)
        .filter(|info| info.payload_type == oximesh_meshcore::PayloadType::Advert)
        .map(|info| oximesh_meshcore::repeater::verify_advert(&frame[info.header_len..]));
    if advert == Some(false) {
        return (None, false);
    }
    let channels = jc_channels();
    // The MeshCore app's own channels too, marked so their texts stay the
    // app's.
    let app_channels = crate::mc_companion::channel_secrets();
    let path_len = path_len_byte();
    let wanted = with(|companion| companion.frame_secrets_needed(frame));
    make_secrets(&wanted);
    let (event, for_us, news) = with(|companion| {
        if advert.is_some() {
            companion.advert_is_verified();
        }
        let event = companion.handle_frame(
            frame,
            channels
                .iter()
                .map(|(slot, key)| (*slot, key.as_slice()))
                .chain(
                    app_channels
                        .iter()
                        .map(|(slot, key)| (*slot, key.as_slice())),
                ),
            path_len,
        );
        (
            event,
            companion.addressed_to_us(),
            companion.has_server_news(),
        )
    });
    if news {
        crate::mc_companion::after_frame();
    }
    let decoded = event.map(|event| {
        let jc_key = match &event {
            Event::GroupText { channel, .. } => channels
                .iter()
                .find(|(slot, _)| slot == channel)
                .map(|(_, key)| key.clone()),
            _ => None,
        };
        (event, jc_key)
    });
    (decoded, for_us)
}

/// The event to the MeshCore app (`observe`) or else to the phone (`apply`).
#[inline(never)]
fn deliver(event: Event, jc_key: Option<&[u8]>, frame: &[u8], signal: Signal) {
    if crate::mc_companion::observe(&event, frame, &signal, jc_key) {
        return;
    }
    if !crate::jencore::bridge() {
        unbridged(event);
        return;
    }
    apply(event, meta(frame, signal).as_ref());
}

/// `JC BRIDGE OFF`: nothing reaches the Meshtastic app. A DM still gets
/// its ACK when a MeshCore app can read it (the app queues it); without
/// the app nobody would, so the sender is not told it was delivered.
#[inline(never)]
fn unbridged(event: Event) {
    if let Event::DirectText { ack: Some(ack), .. } = event {
        if crate::mc_companion::APP_BUILT && !crate::jencore::queue_own(&ack) {
            state::log(format_args!("jencore: ACK could not be queued"));
        }
    }
}

/// The C++ `RX_SRC_LOCAL` packet for the phone: never relayed, as if one
/// hop away.
fn local_packet(from: u32, to: u32, channel: u8, data: Data, hops: u8) -> MeshPacket {
    let (hop_start, hop_limit) = companion::hop_fields(hops);
    let mut data = data;
    data.set_bitfield(0);
    MeshPacket {
        r#from,
        r#to,
        r#id: state::next_packet_id(),
        r#channel,
        r#hop_start,
        r#hop_limit,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    }
}

/// C++ `ensureSenderNode` (and `ensurePseudoNode`): a node named
/// `name (JC)` for a bridged sender, announced to the phone when new or
/// changed. A real Meshtastic node with that number is never renamed.
fn ensure_node(num: u32, name: &str, messagable: bool, key: Option<&[u8; 32]>, role: Role) {
    let long_name: heapless::String<39> = if num == PSEUDO_NODE_NUM {
        heapless::String::try_from("OxiCore").unwrap_or_default()
    } else {
        let mut long = heapless::String::new();
        let keep = name.len().min(39 - 5);
        let mut keep = keep;
        while !name.is_char_boundary(keep) {
            keep -= 1;
        }
        let _ = long.push_str(&name[..keep]);
        let _ = long.push_str(" (JC)");
        long
    };
    let short: heapless::String<4> = if num == PSEUDO_NODE_NUM {
        heapless::String::try_from("JC").unwrap_or_default()
    } else {
        let mut keep = name.len().min(4);
        while !name.is_char_boundary(keep) {
            keep -= 1;
        }
        heapless::String::try_from(&name[..keep]).unwrap_or_default()
    };
    let mut user = User::default();
    user.set_long_name(heapless::String::try_from(long_name.as_str()).unwrap_or_default());
    user.set_short_name(heapless::String::try_from(short.as_str()).unwrap_or_default());
    user.set_hw_model(HardwareModel::Unset);
    user.set_role(role);
    user.set_is_unmessagable(!messagable);
    if let Some(key) = key {
        user.set_public_key(heapless::Vec::from_slice(key).unwrap_or_default());
    }
    let changed = critical_section::with(|cs| {
        let mut nodes = state::NODES.borrow(cs).borrow_mut();
        let now = oximesh_time::Millis::from_millis(state::now_ms());
        let record = nodes.ensure(NodeNum::from_u32(num), now);
        if !record.user.long_name.is_empty() && record.user.hw_model != HardwareModel::Unset {
            return false;
        }
        if record.user.long_name == user.long_name
            && record.user.short_name == user.short_name
            && record.user.is_unmessagable == user.is_unmessagable
            && record.user.role == user.role
            && record.user.public_key == user.public_key
        {
            return false;
        }
        record.user = user.clone();
        true
    });
    if changed {
        let mut data = Data::default();
        if oximesh_mesh::payload::encode_user(&user, &mut data).is_ok() {
            state::queue_phone_packet(local_packet(num, u32::MAX, 0, data, 1));
        }
    }
}

fn retire(num: u32) {
    if num == 0 {
        return;
    }
    critical_section::with(|cs| {
        let mut nodes = state::NODES.borrow(cs).borrow_mut();
        let ours = nodes.get(NodeNum::from_u32(num)).is_some_and(|record| {
            record.user.hw_model == HardwareModel::Unset && !record.is_favorite
        });
        if ours {
            nodes.remove(NodeNum::from_u32(num));
        }
    });
}

/// C++ `announcePosition`: a moved node's position (1e-6 degrees on air,
/// 1e-7 in Meshtastic), as a manual fix.
fn update_position(num: u32, (lat, lon): (i32, i32)) {
    let (lat, lon) = (lat.saturating_mul(10), lon.saturating_mul(10));
    let known = critical_section::with(|cs| {
        state::NODES
            .borrow(cs)
            .borrow()
            .position(NodeNum::from_u32(num))
            .is_some_and(|p| p.latitude_i == lat && p.longitude_i == lon)
    });
    if known {
        return;
    }
    let mut position = Position::default();
    position
        .set_latitude_i(lat)
        .set_longitude_i(lon)
        .set_location_source(Position_::LocSource::LocManual)
        .set_time(state::epoch_now().unwrap_or(0));
    let mut data = Data::default();
    if oximesh_mesh::payload::encode_position(&position, &mut data).is_ok() {
        state::queue_phone_packet(local_packet(num, u32::MAX, 0, data, 1));
    }
}

fn text_data(text: &str) -> Data {
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    data.set_payload(
        heapless::Vec::from_slice(&text.as_bytes()[..text.len().min(233)]).unwrap_or_default(),
    );
    data
}

/// C++ `jen_core_meta::apply` plus the RX signal.
fn with_meta(mut packet: MeshPacket, meta: Option<&Meta>) -> MeshPacket {
    if let Some(meta) = meta {
        packet.rx_snr = meta.signal.snr;
        // Explicit presence: without it the RSSI is not encoded.
        packet.set_rx_rssi(meta.signal.rssi);
        packet.set_rx_sf_tier(crate::radio_task::rx_sf_tier());
        packet.rx_frequency_error = meta.signal.frequency_error;
        packet.rx_coding_rate = meta.signal.coding_rate;
        packet.set_jc_flags(meta.flags);
        packet.set_jc_relay_node(meta.relay);
        packet.set_jc_path(meta.path.clone());
    }
    packet
}

/// C++ `reportDelivery`: the phone's ACK (or failure) for its text, with
/// the frame that settled it (an ACK or a re-flood) when there was one.
fn report_delivery(from: u32, packet_id: u32, ok: bool, meta: Option<&Meta>) {
    let reason = if ok {
        Routing_::Error::None
    } else {
        Routing_::Error::MaxRetransmit
    };
    let data = oximesh_mesh::payload::nak_data(packet_id, reason);
    let hops = meta.map_or(0, |meta| meta.hops);
    let packet = local_packet(from, state::our_num(), 0, data, hops);
    state::queue_phone_packet(with_meta(packet, meta));
}

fn apply(event: Event, meta: Option<&Meta>) {
    match event {
        event @ Event::GroupText { .. } => group_text(event, meta),
        event @ Event::DirectText { .. } => direct_text(event, meta),
        Event::Node {
            num,
            name,
            key,
            kind,
            position,
            retire: old,
            kept,
            ..
        } => {
            // Room servers and sensors are the MeshCore app's only.
            let repeater = kind == oximesh_meshcore::repeater::ADV_TYPE_REPEATER;
            if kind != oximesh_meshcore::repeater::ADV_TYPE_CHAT && !repeater {
                return;
            }
            let role = if repeater {
                Role::Repeater
            } else {
                Role::Client
            };
            // A chat node the app's auto-add rules left out is shown, as a
            // repeater is, but cannot be messaged until it is a contact.
            let contact = !matches!(kept, companion::Kept::NotAdded | companion::Kept::Full);
            ensure_node(num, &name, !repeater && contact, Some(&key), role);
            old.into_iter().for_each(retire);
            if let Some(position) = position {
                update_position(num, position);
            }
        }
        Event::Delivery {
            from,
            packet_id,
            ok,
        } => report_delivery(from, packet_id, ok, meta),
    }
}

// The text arms of `apply`, each out of line: inlined, the packets every arm
// builds all sat in `apply`'s frame at once (8 KB, on the radio and BLE
// chains; stack, 2026-12-07).

#[inline(never)]
fn group_text(event: Event, meta: Option<&Meta>) {
    let Event::GroupText {
        channel,
        from,
        sender,
        contact_key,
        text,
        hops,
        ..
    } = event
    else {
        return;
    };
    match (&sender, contact_key) {
        (Some(name), Some(key)) => ensure_node(from, name, true, Some(&key), Role::Client),
        (Some(name), None) => {
            let taken = critical_section::with(|cs| {
                LIVE.borrow(cs)
                    .borrow()
                    .companion
                    .as_ref()
                    .is_some_and(|c| c.contacts.by_node_num(from).is_some())
            });
            if !taken {
                ensure_node(from, name, false, None, Role::Client);
            }
        }
        _ => ensure_node(PSEUDO_NODE_NUM, "", false, None, Role::Client),
    }
    let packet = with_meta(
        local_packet(from, u32::MAX, channel, text_data(&text), hops),
        meta,
    );
    if let (Some(name), true) = (&sender, from != PSEUDO_NODE_NUM) {
        let id = packet.id;
        with(|companion| companion.note_recent(id, name));
    }
    state::log(format_args!(
        "jencore: group text ch={channel} len={}",
        text.len()
    ));
    state::queue_phone_packet(packet);
}

#[inline(never)]
fn direct_text(event: Event, meta: Option<&Meta>) {
    let Event::DirectText {
        from,
        name,
        key,
        text,
        hops,
        ack,
        ..
    } = event
    else {
        return;
    };
    ensure_node(from, &name, true, Some(&key), Role::Client);
    direct_text_to_phone(from, &name, &text, hops, meta);
    // After the phone packet's frame is gone: the ACK's crypto is deep.
    if ack.is_some_and(|ack| !crate::jencore::queue_own(&ack)) {
        state::log(format_args!("jencore: ACK could not be queued"));
    }
}

#[inline(never)]
fn direct_text_to_phone(from: u32, name: &str, text: &str, hops: u8, meta: Option<&Meta>) {
    let packet = with_meta(
        local_packet(from, state::our_num(), 0, text_data(text), hops),
        meta,
    );
    state::log(format_args!(
        "jencore: direct text from {name} len={}",
        text.len()
    ));
    state::queue_phone_packet(packet);
}

/// C++ `MeshService::sendToMesh` for JenCore: a text to a contact leaves as
/// a `TXT_MSG`, a broadcast text on a `JC:` channel as a `GRP_TXT`, and
/// anything else on a `JC:` channel is dropped. True when the packet was
/// taken (sent or refused) and must not go out as Meshtastic.
// Out of line: inlined, its JenCore send (a few KB of frames and crypto)
// sat in `send_phone_packet`'s frame under every phone packet's Meshtastic
// path too (stack, 2026-12-07).
#[inline(never)]
pub fn phone_send(packet: &MeshPacket) -> bool {
    if !crate::jencore::enabled() {
        return false;
    }
    let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
        return false;
    };
    let is_text = data.portnum == PortNum::TextMessageApp;
    if is_text {
        // A contact on the external flash comes back to be written to.
        crate::ext_contacts::promote_node(packet.to);
    }
    let to_contact = is_text
        && critical_section::with(|cs| {
            LIVE.borrow(cs)
                .borrow()
                .companion
                .as_ref()
                .is_some_and(|c| c.contacts.by_node_num(packet.to).is_some())
        });
    let channel = packet.channel;
    let to_us = packet.to == state::our_num();
    if !to_contact && (to_us || !is_jc_channel(channel)) {
        return false;
    }
    if !crate::jencore::bridge() {
        // Not sent as Meshtastic either: that would put a MeshCore
        // channel's key on Meshtastic traffic.
        state::log(format_args!(
            "jencore: bridge off, phone packet 0x{:08X} dropped",
            packet.id
        ));
        state::queue_phone_nak(packet.id, channel, Routing_::Error::NoInterface);
        return true;
    }
    let text = core::str::from_utf8(data.payload.as_slice()).unwrap_or("");
    let sent = if to_contact {
        direct(packet.to, packet.id, text)
    } else if is_text && packet.to == u32::MAX {
        group(channel, data.reply_id, packet.id, text)
    } else {
        state::log(format_args!(
            "jencore: dropping port {} on OxiCore channel {channel}: only broadcast text is bridged",
            data.portnum.0
        ));
        return true;
    };
    if !sent {
        let data = oximesh_mesh::payload::nak_data(packet.id, Routing_::Error::NoInterface);
        state::queue_phone_packet(local_packet(
            state::our_num(),
            state::our_num(),
            channel,
            data,
            0,
        ));
    }
    true
}

/// C++ `sendJenCoreDirectText`.
fn direct(to: u32, packet_id: u32, text: &str) -> bool {
    let Some(now_s) = state::epoch_now() else {
        state::log(format_args!("jencore: direct TX failed, no valid time"));
        return false;
    };
    let now = state::now_ms();
    let path_len = path_len_byte();
    let mut frame = [0u8; oximesh_meshcore::repeater::MAX_FRAME_LEN];
    let built = with_secret_for(
        |contact| {
            contact.node_num == to && contact.kind == oximesh_meshcore::repeater::ADV_TYPE_CHAT
        },
        |companion| companion.direct_text(to, packet_id, text, now_s, now, path_len, &mut frame),
    );
    let Some((len, given_up)) = built else {
        return false;
    };
    if let Some(event) = given_up {
        apply(event, None);
    }
    // Not queued: the caller tells the phone now, so the pending ACK must
    // not time out into a second failure (review M-13c).
    let queued = crate::jencore::queue_own(&frame[..len]);
    if !queued {
        with(|companion| companion.cancel_pending_packet(packet_id));
    }
    queued
}

/// C++ `sendJenCoreGroupText`: mentions rewritten, sent as the policy name
/// (or owner), tracked until a repeater re-floods it.
fn group(channel: u8, reply_id: u32, packet_id: u32, text: &str) -> bool {
    let Some((_, key)) = jc_channels().into_iter().find(|(slot, _)| *slot == channel) else {
        return false;
    };
    let Some(now_s) = state::epoch_now() else {
        state::log(format_args!(
            "jencore: TX failed on ch={channel}, no valid time"
        ));
        return false;
    };
    let known: Vec<heapless::String<39>> = critical_section::with(|cs| {
        state::NODES
            .borrow(cs)
            .borrow()
            .iter()
            .filter(|r| r.num.as_u32() >> 24 == 0x4D)
            .filter_map(|r| {
                let name = r.user.long_name.as_str();
                name.strip_suffix(" (JC)")
                    .or_else(|| name.strip_suffix(" (MC)"))
                    .and_then(|name| heapless::String::try_from(name).ok())
            })
            .collect()
    });
    let owner = state::our_user();
    let fallback = if !owner.long_name.is_empty() {
        owner.long_name.as_str()
    } else if !owner.short_name.is_empty() {
        owner.short_name.as_str()
    } else {
        "OxiCore"
    };
    let policy = crate::jencore::policy();
    let sender = policy.advert_name(fallback);
    let path_len = path_len_byte();
    let mut frame = [0u8; oximesh_meshcore::repeater::MAX_FRAME_LEN];
    let encoded = with(|companion| {
        let prepared =
            companion.prepare_group_text(text, reply_id, known.iter().map(|n| n.as_str()));
        let timestamp = companion.next_tx_timestamp(now_s);
        companion::encode_group_text(&key, sender, timestamp, &prepared, path_len, &mut frame)
    });
    let Some((len, truncated)) = encoded else {
        return false;
    };
    if !crate::jencore::queue_own(&frame[..len]) {
        return false;
    }
    if truncated {
        state::log(format_args!(
            "jencore: text cut to fit {} bytes",
            companion::MAX_TEXT_LEN
        ));
    }
    let now = state::now_ms();
    if let Some(event) = with(|companion| companion.track_group_text(&frame[..len], packet_id, now))
    {
        apply(event, None);
    }
    state::log(format_args!("jencore: TX ch={channel} len={len}"));
    true
}

#[cfg(test)]
mod path_tests {
    use super::path_tail;

    #[test]
    fn the_path_keeps_the_newest_whole_hashes_in_20_bytes() {
        let path: [u8; 30] = core::array::from_fn(|index| index as u8);
        // 3-byte hashes: 6 fit (18 bytes), the newest ones.
        assert_eq!(path_tail(&path, 3), (&path[12..], true));
        // 2-byte hashes: 10 fit exactly.
        assert_eq!(path_tail(&path, 2), (&path[10..], true));
        // 1-byte hashes: 20 of the 30.
        assert_eq!(path_tail(&path, 1), (&path[10..], true));
        // A short path is kept whole.
        assert_eq!(path_tail(&path[..9], 3), (&path[..9], false));
        assert_eq!(path_tail(&[], 3), (&[][..], false));
    }
}
