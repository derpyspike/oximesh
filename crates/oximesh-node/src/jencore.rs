// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! OxiCore, the JenCore/MeshCore persona on the node (C++ `jencoreRepeater`
//! in `RadioLibInterface`, `JenCoreStore`, `JenCoreVault`).
//!
//! The relay lives on the heap from the first time it is needed; its
//! settings are read from the Nexus vault on every use, so a `JC` command
//! takes effect at once. The identity seed (`/prefs/jencore_identity.bin`)
//! and the policy (`/jencore.bin`) are loaded at boot by the storage task.

use core::cell::RefCell;
use core::sync::atomic::{AtomicU8, Ordering};

use critical_section::Mutex;
use oximesh_meshcore::policy::{self, Policy};
use oximesh_meshcore::repeater::{self, Identity, Repeater, Rng};
use oximesh_proto::meshtastic::Config_::DeviceConfig_::{RebroadcastMode, Role};
use oximesh_radio::{LinkConfig, Modulation};
use oximesh_store::lfs::Files;

use crate::slot::Slot;
use crate::state;

/// The identity seed file.
pub const IDENTITY_FILE: &str = "/prefs/jencore_identity.bin";
/// Pre-rename name of the identity file, still read.
const LEGACY_IDENTITY_FILE: &str = "/prefs/meshcore_identity.bin";
/// The policy file.
pub const POLICY_FILE: &str = "/jencore.bin";
const POLICY_MAGIC: &[u8; 4] = b"JCor";
const POLICY_VERSION: u32 = 2;
const POLICY_FILE_LEN: usize = 4 + 4 + policy::ENCODED_LEN + 4;

/// JenCore's sync word (SX126x register for 0x12).
pub const SYNC_WORD: u16 = 0x1424;
/// The SX126x hybrid receive word: hears 0x12 and 0x2B frames.
pub const HYBRID_SYNC_WORD: u16 = 0x14B4;

/// Our MeshCore secret as `/prefs/jencore_identity.bin` holds it: a 32-byte
/// seed (C++ JenCore's format) or, after the MeshCore app imported one, a
/// 64-byte private key, which C++ cannot read (Jenny, 2026-12-11).
#[derive(Clone, Copy)]
enum Secret {
    Seed([u8; 32]),
    Key([u8; 64]),
}

impl Secret {
    fn identity(&self) -> Option<Identity> {
        match self {
            Secret::Seed(seed) => Identity::from_seed(seed),
            Secret::Key(key) => Identity::from_private_key(key),
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Secret::Seed(seed) => seed,
            Secret::Key(key) => key,
        }
    }
}

/// Empty is all zeros, so the static costs no flash (see `Slot`).
struct Live {
    /// Created on first use, never freed: in PSRAM on boards that have it.
    repeater: Option<&'static mut Repeater>,
    policy: Policy,
    secret: Slot<Secret>,
    /// An imported key still to be written to the identity file.
    secret_unsaved: bool,
    identity_requested: bool,
    /// C++ `hybridSyncEnabled`, inverted: on by default, not saved.
    hybrid_off: bool,
    /// Automatic ADVERT deadlines (0 = off), armed on the first tick.
    next_local_advert: u32,
    next_flood_advert: u32,
    schedule_armed: bool,
}

static LIVE: Mutex<RefCell<Live>> = Mutex::new(RefCell::new(Live {
    repeater: None,
    policy: Policy {
        features: 0,
        name: [0; policy::NAME_LEN],
        burner_count: 0,
        fake_hops: 0,
        fake_fixed_count: 0,
        burners: [[0; policy::BURNER_LEN]; policy::BURNER_SLOTS],
        fake_fixed: [[0; policy::BURNER_LEN]; policy::BURNER_SLOTS],
    },
    secret: Slot::new(),
    secret_unsaved: false,
    identity_requested: false,
    hybrid_off: false,
    next_local_advert: 0,
    next_flood_advert: 0,
    schedule_armed: false,
}));

/// Arduino `random(lo, hi)` from the platform RNG.
pub struct PlatformRng;

impl Rng for PlatformRng {
    fn random(&mut self, lo: u32, hi: u32) -> u32 {
        if hi <= lo {
            lo
        } else {
            lo + state::random_u32() % (hi - lo)
        }
    }
}

/// OxiCore is built into this firmware.
pub const BUILT: bool = cfg!(feature = "persona-oxicore");

/// The master switch (`JC ON`/`OFF`); always off without the persona.
pub fn enabled() -> bool {
    BUILT && state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).enabled)
}

/// `JC BRIDGE`: MeshCore traffic is turned into Meshtastic packets for the
/// phone and back. Off by default; always off without the persona.
pub fn bridge() -> bool {
    BUILT && state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault).bridge)
}

/// Runs `f` on the relay with its settings fresh from the vault.
pub fn with<R>(f: impl FnOnce(&mut Repeater) -> R) -> R {
    let (config, regions) = state::with_nexus_vault(|vault| {
        (
            oximesh_nexus::jencore::config(vault),
            oximesh_nexus::jencore::regions(vault),
        )
    });
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        let live = &mut *live;
        let repeater = live.repeater.get_or_insert_with(place_repeater);
        repeater.config = config;
        repeater.regions = regions;
        repeater.policy = live.policy;
        if repeater.identity.is_none() {
            repeater.identity = live.secret.as_ref().and_then(Secret::identity);
        }
        f(repeater)
    })
}

/// The relay's counters and identity without allocating it.
pub fn peek<R>(f: impl FnOnce(Option<&Repeater>) -> R) -> R {
    critical_section::with(|cs| f(LIVE.borrow(cs).borrow().repeater.as_deref()))
}

/// The policy.
pub fn policy() -> Policy {
    critical_section::with(|cs| LIVE.borrow(cs).borrow().policy)
}

/// Changes the policy and saves `/jencore.bin` (C++ `savePolicy`).
pub fn update_policy(change: impl FnOnce(&mut Policy)) {
    critical_section::with(|cs| change(&mut LIVE.borrow(cs).borrow_mut().policy));
    state::request_save(state::SaveRequest::JenCorePolicy);
}

/// The hybrid receive word is on (never without the persona).
pub fn hybrid() -> bool {
    // Without Meshtastic there is no 0x2B traffic to hear: the plain word.
    BUILT && crate::MESHTASTIC && critical_section::with(|cs| !LIVE.borrow(cs).borrow().hybrid_off)
}

/// `JC HYBRID ON/OFF`: the radio listens on the new word from the next
/// receive.
pub fn set_hybrid(on: bool) {
    critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().hybrid_off = !on);
    let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::ReloadLink);
}

/// The link the radio listens on: ours, on the hybrid word when it is on.
pub fn rx_link(link: LinkConfig) -> LinkConfig {
    if hybrid() {
        with_sync(link, HYBRID_SYNC_WORD)
    } else {
        link
    }
}

/// `link` on a LoRa sync word; an FLRC link keeps its own.
fn with_sync(mut link: LinkConfig, sync: u16) -> LinkConfig {
    if !crate::alt_modem::is_alt(&link) {
        link.sync_word = oximesh_radio::SyncWord::Lora(sync);
    }
    link
}

/// The link our JenCore frames go out on: sync 0x12, and JenCore's longer
/// preamble at low SF (32 at SF <= 8, C++ `preambleLengthForSF`).
pub fn tx_link(link: LinkConfig) -> LinkConfig {
    let mut link = with_sync(link, SYNC_WORD);
    if let Modulation::Lora(params) = &link.modulation {
        let symbols = if params.spreading_factor <= 8 { 32 } else { 16 };
        link.preamble = oximesh_radio::Preamble::LoraSymbols(symbols);
    }
    link
}

/// Boot: the identity seed and the policy.
pub fn load(files: &mut dyn Files) {
    if !BUILT {
        return;
    }
    let mut buffer = [0u8; 64];
    let secret = [IDENTITY_FILE, LEGACY_IDENTITY_FILE]
        .iter()
        .find_map(|path| match files.read(path, &mut buffer) {
            Some(32) => Some(Secret::Seed(buffer[..32].try_into().ok()?)),
            Some(64) => Some(Secret::Key(buffer)),
            _ => None,
        });
    let mut file = [0u8; POLICY_FILE_LEN];
    let policy = match files.read(POLICY_FILE, &mut file) {
        Some(POLICY_FILE_LEN) => decode_policy(&file),
        Some(_) => {
            state::log(format_args!("jencore: {POLICY_FILE} invalid size"));
            None
        }
        None => None,
    };
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        if let Some(secret) = secret {
            live.secret.set(secret);
        }
        if let Some(policy) = policy {
            live.policy = policy;
        }
    });
    #[cfg(feature = "oxicore-repeater-admin")]
    crate::jc_admin::load(files);
    #[cfg(feature = "oxicore-room-server")]
    crate::jc_room::load(files);
}

fn decode_policy(file: &[u8; POLICY_FILE_LEN]) -> Option<Policy> {
    let crc = u32::from_le_bytes(file[POLICY_FILE_LEN - 4..].try_into().ok()?);
    let version = u32::from_le_bytes(file[4..8].try_into().ok()?);
    if &file[..4] != POLICY_MAGIC
        || version != POLICY_VERSION
        || oximesh_crypto::crc32(&file[..POLICY_FILE_LEN - 4]) != crc
    {
        state::log(format_args!("jencore: {POLICY_FILE} rejected"));
        return None;
    }
    Some(Policy::decode(
        file[8..8 + policy::ENCODED_LEN].try_into().ok()?,
    ))
}

/// Writes `/jencore.bin`.
pub fn save_policy(files: &mut dyn Files) -> bool {
    if !BUILT {
        return false;
    }
    let mut file = [0u8; POLICY_FILE_LEN];
    file[..4].copy_from_slice(POLICY_MAGIC);
    file[4..8].copy_from_slice(&POLICY_VERSION.to_le_bytes());
    let mut policy = policy();
    policy.sanitize();
    file[8..8 + policy::ENCODED_LEN].copy_from_slice(&policy.encode());
    let crc = oximesh_crypto::crc32(&file[..POLICY_FILE_LEN - 4]);
    file[POLICY_FILE_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
    files.write(POLICY_FILE, &file)
}

/// Storage task: C++ `loadOrCreateSeed` plus the retry on a key JenCore
/// rejects. Creates and saves a seed when there is none.
pub fn ensure_identity(files: &mut dyn Files) {
    if !BUILT {
        return;
    }
    let (have, unsaved) = critical_section::with(|cs| {
        let live = LIVE.borrow(cs).borrow();
        let have = live.secret.as_ref().and_then(Secret::identity).is_some();
        (
            have,
            live.secret
                .as_ref()
                .copied()
                .filter(|_| live.secret_unsaved),
        )
    });
    if let Some(secret) = unsaved {
        // An imported key (`IMPORT_PRIVATE_KEY`).
        if files.write(IDENTITY_FILE, secret.bytes()) {
            critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().secret_unsaved = false);
        } else {
            state::log(format_args!("jencore: could not save the imported key"));
        }
    }
    if have {
        return;
    }
    for _ in 0..8 {
        let mut seed = [0u8; 32];
        state::random_bytes(&mut seed);
        if seed == [0; 32] {
            state::log(format_args!("jencore: no entropy, not creating a key"));
            return;
        }
        if Identity::from_seed(&seed).is_none() {
            continue;
        }
        if !files.write(IDENTITY_FILE, &seed) {
            state::log(format_args!(
                "jencore: could not save {IDENTITY_FILE}, the key will change on reboot"
            ));
        }
        critical_section::with(|cs| LIVE.borrow(cs).borrow_mut().secret.set(Secret::Seed(seed)));
        state::log(format_args!("jencore: identity created"));
        return;
    }
}

/// Upstream `CMD_IMPORT_PRIVATE_KEY`: `key` (MeshCore's 64-byte form)
/// becomes our identity at once and is saved; false when upstream's
/// `validatePrivateKey` refuses it.
pub fn import_key(key: &[u8; 64]) -> bool {
    let Some(identity) = Identity::from_private_key(key) else {
        return false;
    };
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        live.secret.set(Secret::Key(*key));
        live.secret_unsaved = true;
        if let Some(repeater) = live.repeater.as_deref_mut() {
            repeater.identity = Some(identity);
        }
    });
    state::request_save(state::SaveRequest::JenCoreIdentity);
    true
}

/// C++ `refreshJenCoreAdvertSchedule`: the next automatic ADVERTs, one
/// interval from now (0 = off). The room server's follow the same
/// intervals, so they are armed again too (review M-14c).
pub fn refresh_advert_schedule() {
    let now = state::now_ms();
    let config = state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault));
    let next = |minutes: u16| {
        if minutes == 0 {
            0
        } else {
            now.wrapping_add(u32::from(minutes) * 60_000)
        }
    };
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        live.next_local_advert = next(config.advert_local_min);
        live.next_flood_advert = next(config.advert_flood_min);
        live.schedule_armed = true;
    });
    #[cfg(feature = "oxicore-room-server")]
    crate::jc_room::arm_adverts();
}

/// Our identity is installed, or asked for (C++ creates it on first use).
fn identity_ready() -> bool {
    let ready = with(|repeater| repeater.identity.is_some());
    if !ready {
        let ask = critical_section::with(|cs| {
            let mut live = LIVE.borrow(cs).borrow_mut();
            let ask = !live.identity_requested;
            live.identity_requested = true;
            ask
        });
        if ask {
            state::request_save(state::SaveRequest::JenCoreIdentity);
        }
    }
    ready
}

/// C++ `sendJenCoreAdvertNow` / the scheduled ADVERT: signed with our
/// identity, named after the policy or the owner (`OxiCore-xxxx` without
/// either). False without an identity, a valid time or queue room.
/// The name our ADVERTs carry: the policy's, else the owner's long name,
/// else `OxiCore-xxxx`.
pub fn advert_name() -> heapless::String<40> {
    let owner = state::our_user();
    let policy = policy();
    let name = policy.advert_name(owner.long_name.as_str());
    let mut out = heapless::String::new();
    if name.is_empty() {
        let _ = core::fmt::Write::write_fmt(
            &mut out,
            format_args!("OxiCore-{:04x}", state::our_num() & 0xFFFF),
        );
    } else {
        let mut len = name.len().min(out.capacity());
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        let _ = out.push_str(&name[..len]);
    }
    out
}

/// Our signed ADVERT as a flood frame, not sent (the MeshCore app's
/// `EXPORT_CONTACT` for ourselves); `None` without identity or time.
pub fn self_advert(out: &mut [u8; repeater::MAX_FRAME_LEN]) -> Option<usize> {
    signed_advert(out, true)
}

/// Our signed ADVERT. Signed outside the repeater's lock: no interrupt runs
/// under it, and a signature takes tens of milliseconds.
#[inline(never)]
fn signed_advert(out: &mut [u8; repeater::MAX_FRAME_LEN], flood: bool) -> Option<usize> {
    let now_s = state::epoch_now()?;
    let role = crate::routing::role().0 as u32;
    let position = crate::mc_companion::advert_position();
    let advertiser = with(|repeater| {
        repeater.node_type = repeater.config.advert_type_for_role(role);
        repeater.advert_position = position;
        repeater.advertiser(flood)
    })?;
    Some(advertiser.frame(&advert_name(), now_s, out))
}

fn queue_advert(flood: bool) -> bool {
    let mut frame = [0u8; repeater::MAX_FRAME_LEN];
    let Some(len) = signed_advert(&mut frame, flood) else {
        return false;
    };
    let now = state::now_ms();
    let queued = with(|repeater| repeater.queue_own_frame(&frame[..len], 0, now));
    if queued {
        state::log(format_args!(
            "jencore: {} ADVERT queued",
            if flood { "flood" } else { "zero-hop" }
        ));
    }
    queued
}

/// `JC ADVERT [LOCAL]`: false without an identity, time or queue room.
pub fn advert_now(flood: bool) -> bool {
    if !enabled() || !identity_ready() || !queue_advert(flood) {
        return false;
    }
    let config = state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault));
    let now = state::now_ms();
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        if flood && config.advert_flood_min != 0 {
            live.next_flood_advert = now.wrapping_add(u32::from(config.advert_flood_min) * 60_000);
        }
        if !flood && config.advert_local_min != 0 {
            live.next_local_advert = now.wrapping_add(u32::from(config.advert_local_min) * 60_000);
        }
    });
    true
}

/// `JC DISCOVER`: the zero-hop request; its tag, or `None` when it could not
/// be queued.
pub fn discover() -> Option<u32> {
    if !enabled() {
        return None;
    }
    let tag = loop {
        let tag = state::random_u32() & 0x7FFF_FFFF;
        if tag != 0 {
            break tag;
        }
    };
    let now = state::now_ms();
    if !queue_own(&Repeater::discovery_request(tag)) {
        return None;
    }
    with(|repeater| repeater.start_discovery(tag, now));
    Some(tag)
}

/// Radio loop tick (C++ `jencoreAdvertTick`): the identity once enabled,
/// then the automatic ADVERTs.
pub fn tick() {
    if !BUILT {
        return;
    }
    let armed = critical_section::with(|cs| LIVE.borrow(cs).borrow().schedule_armed);
    if !armed {
        refresh_advert_schedule();
    }
    if !enabled() || !identity_ready() {
        return;
    }
    if with(|repeater| repeater.has_pending_own()) {
        return;
    }
    let config = state::with_nexus_vault(|vault| oximesh_nexus::jencore::config(vault));
    let now = state::now_ms();
    let (local_at, flood_at) = critical_section::with(|cs| {
        let live = LIVE.borrow(cs).borrow();
        (live.next_local_advert, live.next_flood_advert)
    });
    let passed = |at: u32| now.wrapping_sub(at) < 0x8000_0000;
    let flood_due = config.advert_flood_min != 0 && passed(flood_at);
    let local_due = config.advert_local_min != 0 && passed(local_at);
    if !flood_due && !local_due {
        return;
    }
    // A flood reaches the neighbours too: it stands in for a due local one.
    if !queue_advert(flood_due) {
        return;
    }
    critical_section::with(|cs| {
        let mut live = LIVE.borrow(cs).borrow_mut();
        if flood_due {
            live.next_flood_advert = now.wrapping_add(u32::from(config.advert_flood_min) * 60_000);
        }
        if config.advert_local_min != 0 {
            live.next_local_advert = now.wrapping_add(u32::from(config.advert_local_min) * 60_000);
        }
    });
}

fn client_mute() -> bool {
    crate::routing::role() == Role::ClientMute
}

/// C++ `canRelay`: a mute node or rebroadcast NONE relays nothing.
pub fn can_relay() -> bool {
    !client_mute() && crate::routing::mode() != RebroadcastMode::None
}

/// Upstream v1.19 `lastRxHadCRC`: MeshCore frames always carry a CRC, so
/// one whose header says it has none was never checked and is dropped. A
/// raw-tunnel listener (JRAW) still gets it.
#[cold]
#[inline(never)]
fn drop_unchecked(frame: &[u8], heard: &crate::nexus::jctrace::Heard) {
    state::PACKETS_RX_BAD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    state::log(format_args!("jencore: frame without a CRC dropped"));
    crate::jc_companion::forward_raw(
        frame,
        &crate::jc_companion::Signal {
            snr: heard.snr,
            rssi: heard.rssi,
            frequency_error: heard.frequency_error,
            coding_rate: heard.coding_rate.unwrap_or(0),
        },
    );
}

/// A received frame: true when it was JenCore's (and must not reach the
/// Meshtastic router). `decodes_as_meshtastic` is C++
/// `isMeshtasticOnOurChannels`.
pub fn handle_frame(
    frame: &[u8],
    heard: &crate::nexus::jctrace::Heard,
    airtime_ms: u32,
    decodes_as_meshtastic: impl FnOnce() -> bool,
) -> bool {
    if !enabled() {
        return false;
    }
    let Some(info) = repeater::looks_like_jencore(frame, state::our_num()) else {
        return false;
    };
    if decodes_as_meshtastic() {
        return false;
    }
    if heard.no_crc {
        drop_unchecked(frame, heard);
        return true;
    }
    state::log(format_args!(
        "jencore: frame len={} type=0x{:02x} path={}/{}",
        frame.len(),
        (frame[0] >> 2) & 0x0F,
        info.path_hash_count,
        info.path_hash_size
    ));
    // What we queue while handling it answers it: on the SF it came on, as
    // Meshtastic replies do (Jenny, 2026-12-23).
    let rx_sf = crate::radio_task::rx_sf_tier() & 0x0F;
    REPLY_SF.store(rx_sf, Ordering::Relaxed);
    // The MeshCore app's RX log sees every packet, as upstream's.
    crate::mc_companion::log_rx(frame, heard.snr, heard.rssi);
    // Regions gate forwarding only (the repeater checks them), as upstream:
    // our companion still sees a frame scoped to a region we don't repeat.
    #[cfg(not(feature = "oxicore-repeater-admin"))]
    let for_us = crate::jc_companion::handle_frame(
        frame,
        crate::jc_companion::Signal {
            snr: heard.snr,
            rssi: heard.rssi,
            frequency_error: heard.frequency_error,
            coding_rate: heard.coding_rate.unwrap_or(0),
        },
    );
    #[cfg(feature = "oxicore-repeater-admin")]
    let for_us = admin_then_companion(frame, &info, heard);
    if info.payload_type == oximesh_meshcore::PayloadType::Trace {
        crate::nexus::jctrace::observe(frame, &info, heard);
        crate::mc_companion::trace_heard(frame, &info, heard.snr);
    }
    crate::mc_companion::data_heard(frame, &info, heard.snr, heard.rssi);
    let now = state::now_ms();
    // Upstream's do-not-retransmit: a frame we decrypted as addressed to us
    // is not relayed.
    let relay = can_relay() && !for_us;
    let answer = !client_mute();
    let relay_sfs =
        crate::tier_radio::split_targets(oximesh_hybrid::multi_sf::protocol::MESHCORE, rx_sf);
    with(|repeater| {
        repeater.relay_sfs = relay_sfs;
        repeater.reply_sf = rx_sf;
        repeater.handle_received(
            frame,
            heard.snr,
            airtime_ms,
            relay,
            answer,
            now,
            &mut PlatformRng,
        );
        repeater.counters.rx_airtime_ms = repeater.counters.rx_airtime_ms.wrapping_add(airtime_ms);
        repeater.reply_sf = 0;
    });
    REPLY_SF.store(0, Ordering::Relaxed);
    true
}

/// Remote admin first (a login, a request, a client's path, an admin's
/// command line), then the companion, which sees every frame but a command
/// line: that is no chat text. True when the frame was for us.
#[cfg(feature = "oxicore-repeater-admin")]
#[inline(never)]
fn admin_then_companion(
    frame: &[u8],
    info: &oximesh_meshcore::FrameInfo,
    heard: &crate::nexus::jctrace::Heard,
) -> bool {
    let signal = crate::jc_companion::Signal {
        snr: heard.snr,
        rssi: heard.rssi,
        frequency_error: heard.frequency_error,
        coding_rate: heard.coding_rate.unwrap_or(0),
    };
    // The room has its own key: a frame for it is nobody else's.
    #[cfg(feature = "oxicore-room-server")]
    if crate::jc_room::handle_frame(frame, info, heard.snr, heard.rssi) {
        return true;
    }
    let admin = crate::jc_admin::handle_frame(frame, info, heard.snr, heard.rssi);
    if admin && info.payload_type == oximesh_meshcore::PayloadType::TextMessage {
        crate::jc_companion::forward_raw(frame, &signal);
        true
    } else {
        crate::jc_companion::handle_frame(frame, signal) || admin
    }
}

/// The SF of the request being answered (0: none), for the frames queued
/// meanwhile.
static REPLY_SF: AtomicU8 = AtomicU8::new(0);

/// C++ `queueJenCoreFrame`: one of our frames (discovery, trace, companion
/// text), when JenCore is on and we may transmit. A used-up duty cycle does
/// not refuse it: it waits in the queue, as upstream (review RT-09).
pub fn queue_own(frame: &[u8]) -> bool {
    queue_own_scoped(frame, repeater::OwnScope::Home)
}

/// [`queue_own`] for the MeshCore app's floods, with the scope it set.
pub fn queue_own_scoped(frame: &[u8], scope: repeater::OwnScope) -> bool {
    // What the node's app sends its own room never needs the radio.
    #[cfg(feature = "oxicore-room-server")]
    if enabled() && crate::jc_room::take_local(frame) {
        return true;
    }
    queue_radio(frame, scope)
}

/// [`queue_own_scoped`] for the answer to a request heard on `sf`, sent
/// after the request was handled.
#[cfg(feature = "oxicore-repeater-admin")]
pub(crate) fn queue_answer(frame: &[u8], scope: repeater::OwnScope, sf: u8) -> bool {
    REPLY_SF.store(sf, Ordering::Relaxed);
    let queued = queue_own_scoped(frame, scope);
    REPLY_SF.store(0, Ordering::Relaxed);
    queued
}

/// [`queue_own`] for a DIRECT frame that goes out `delay_ms` from now.
#[cfg(feature = "mcapp-full")]
pub(crate) fn queue_own_after(frame: &[u8], delay_ms: u32) -> bool {
    queue_after(frame, repeater::OwnScope::Home, delay_ms)
}

/// [`queue_own_scoped`] straight to the radio queue (the room's own frames
/// come this way).
pub(crate) fn queue_radio(frame: &[u8], scope: repeater::OwnScope) -> bool {
    queue_after(frame, scope, 0)
}

#[inline(never)] // nRF flash
fn queue_after(frame: &[u8], scope: repeater::OwnScope, delay_ms: u32) -> bool {
    if !enabled() || !state::tx_enabled() {
        return false;
    }
    let now = state::now_ms();
    with(|repeater| {
        repeater.reply_sf = REPLY_SF.load(Ordering::Relaxed);
        let queued = repeater.queue_own_scoped(frame, scope, delay_ms, now);
        repeater.reply_sf = 0;
        queued
    })
}

/// A companion contact whose key starts with `hash`.
pub fn contact_name(hash: &[u8]) -> Option<heapless::String<39>> {
    crate::jc_companion::contacts()
        .into_iter()
        .find(|(_, name, key)| !name.is_empty() && key.starts_with(hash))
        .map(|(_, name, _)| name)
}

fn with_existing(f: impl FnOnce(&mut Repeater)) {
    critical_section::with(|cs| {
        if let Some(repeater) = LIVE.borrow(cs).borrow_mut().repeater.as_deref_mut() {
            f(repeater);
        }
    });
}

/// Something went on air: hold the next JenCore frame back a few slots.
pub fn after_transmit(slot_ms: u32) {
    let now = state::now_ms();
    with_existing(|repeater| repeater.after_transmit(slot_ms, now, &mut PlatformRng));
}

/// Milliseconds until the relay wants the radio, capped at `cap`.
/// `retry_at` is a busy-channel backoff in progress.
pub fn wake_in_ms(now: u32, retry_at: Option<u32>, cap: u64) -> u64 {
    if !enabled() {
        return cap;
    }
    let wait = peek(|repeater| {
        let repeater = repeater.filter(|repeater| repeater.has_pending())?;
        Some(if repeater.is_relay_due(now) {
            retry_at.map_or(1, |at| at.wrapping_sub(now).clamp(1, 0x7FFF_FFFF))
        } else {
            repeater.relay_due_in_ms(now) + 1
        })
    });
    wait.map_or(cap, |wait| u64::from(wait).min(cap))
}

/// A queued frame is due and the relay is on.
pub fn relay_due(now: u32) -> bool {
    enabled() && peek(|repeater| repeater.is_some_and(|repeater| repeater.is_relay_due(now)))
}

/// Takes the due frame: its length and whether it is ours.
pub fn take_due(out: &mut [u8; repeater::MAX_FRAME_LEN]) -> Option<(usize, bool)> {
    let now = state::now_ms();
    // An ADVERT to relay is checked first, outside the lock (as signing).
    while let Some((len, hash)) =
        peek(|repeater| repeater.and_then(|repeater| repeater.advert_to_check(out, now)))
    {
        let valid = oximesh_meshcore::FrameInfo::parse(&out[..len])
            .is_some_and(|info| repeater::verify_advert(&out[info.header_len..len]));
        with_existing(|repeater| repeater.advert_checked(hash, valid));
    }
    let mut taken = None;
    with_existing(|repeater| {
        taken = repeater
            .take_pending(out, now)
            .map(|len| (len, repeater.pending_is_own(now)));
    });
    taken
}

/// The SF the taken frame goes out on (`TIER SPLIT`), 0 for MeshCore's tier.
pub fn taken_sf() -> u8 {
    let now = state::now_ms();
    peek(|repeater| repeater.map_or(0, |repeater| repeater.pending_sf(now)))
}

/// The taken frame went on air; `header` is its first byte.
pub fn sent(own: bool, airtime_ms: u32, header: u8) {
    let now = state::now_ms();
    with_existing(|repeater| {
        if !own {
            repeater.mark_relayed();
        }
        // Route types 0 and 1 are floods, 2 and 3 direct.
        if header & 0x02 == 0 {
            repeater.counters.tx_flood += 1;
        } else {
            repeater.counters.tx_direct += 1;
        }
        repeater.counters.tx_airtime_ms = repeater.counters.tx_airtime_ms.wrapping_add(airtime_ms);
        repeater.pending_sent(now);
    });
}

/// The taken frame may never go out (TX disabled, duty cycle): drop it.
pub fn refused() {
    let now = state::now_ms();
    with_existing(|repeater| {
        repeater.clear_pending(now);
        repeater.counters.tx_dropped += 1;
    });
}

/// The radio (`channel` false) or the channel was busy: the backoff.
pub fn deferred(channel: bool, slot_ms: u32) -> u32 {
    let mut backoff = slot_ms.max(20);
    with_existing(|repeater| {
        if channel {
            repeater.counters.defer_channel += 1;
        } else {
            repeater.counters.defer_radio += 1;
        }
        backoff = repeater.busy_backoff_ms(slot_ms, &mut PlatformRng);
    });
    backoff
}

// Out of line and only once: inlined, the repeater built here for
// `place_for_good` reserved its whole size (several KB) in the frame of
// every caller, on every call (stack, 2026-12-07).
#[cold]
#[inline(never)]
fn place_repeater() -> &'static mut Repeater {
    crate::state::place_for_good(Repeater::new())
}
