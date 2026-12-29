// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Shared firmware state.
//!
//! The radio, phone, storage and UI tasks need a small amount of common state.
//! This module keeps it in fixed, allocation-free containers and uses a critical
//! section only for very short table operations. No lock is held across an
//! await.

use core::cell::RefCell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering};
pub use oximesh_nexus::BoardInfo;
use oximesh_store::nexus_vault::{fields, NexusVault};

use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use heapless::{Deque, String, Vec};
use oximesh_crypto::{ChannelKey, PkiIdentity};
use oximesh_mesh::{
    channel_hash, expand_psk, ChannelEntry, ChannelHash, ChannelTable, NodeTable, RouteHealth,
    MAX_NODES,
};
use oximesh_persona::PersonaId;
#[cfg(feature = "module-status-message-rx")]
use oximesh_proto::meshtastic::NodeStatusEntry;
use oximesh_proto::meshtastic::{
    ChannelFile, DeviceState, DeviceUIConfig, EnvironmentMetrics, HardwareModel, LocalConfig,
    LocalModuleConfig, MeshPacket, MeshPacket_, NodePositionEntry, PortNum, Position, PowerMetrics,
    User,
};
#[cfg(not(feature = "no-metric-satellites"))]
use oximesh_proto::meshtastic::{NodeEnvironmentEntry, NodeTelemetryEntry};
use oximesh_radio::{LinkConfig, LoRaParams, MESHTASTIC_LORA_SYNCWORD};

use crate::defaults::{
    default_channels, default_config, default_device_state, default_module_config, default_user,
};
use crate::gps::GpsStatus;
use crate::Loaded;

/// Temporary bench identity. PKI-derived node numbers land with the PKI work.
pub const DEFAULT_NODE_NUM: u32 = 0x0BAD_C0DE;

/// Rolling low packet-id bits.
static PACKET_COUNTER: AtomicU32 = AtomicU32::new(0);
/// C++ `ID_COUNTER_MASK`: ten rolling bits under 22 random bits.
const ID_COUNTER_MASK: u32 = 0x03FF;

/// Returns a randomized Meshtastic packet id.
///
/// The low ten bits roll; the high 22 bits come from the platform RNG. This
/// matches the oracle's `generatePacketId()` and avoids replay/dedup collisions
/// after a reboot. On hosts without an RNG the high bits stay zero, but the
/// rolling counter keeps ids unique.
pub fn next_packet_id() -> u32 {
    let counter = PACKET_COUNTER.fetch_add(1, Ordering::Relaxed) & ID_COUNTER_MASK;
    let random = (random_u32() & 0x003F_FFFF) << 10;
    let id = random | counter;
    if id == 0 {
        1
    } else {
        id
    }
}

/// The name C++'s default channel goes by: it has none, so it shows (and
/// hashes) as its preset's, LONG_FAST.
pub const DEFAULT_CHANNEL_NAME: &str = "LongFast";

/// Default one-byte shorthand PSK.
pub const DEFAULT_CHANNEL_PSK: &[u8] = &[1];

/// Default hop budget for locally originated packets.
pub const DEFAULT_HOP_LIMIT: u8 = 3;

/// A command from a task to the radio owner.
#[derive(Clone, Debug, PartialEq)]
pub enum RadioCommand {
    /// Transmit a packet the phone asked us to send.
    SendPacket(MeshPacket),
    /// Transmit a Nexus `SENDNODE` NodeInfo as from another node, keeping
    /// its `from` and hop start (never signed).
    SendInjected(MeshPacket),
    /// Broadcast our current NodeInfo.
    SendNodeInfo,
    /// Re-read the stored LoRa configuration and reconfigure the receiver.
    ReloadLink,
    /// Broadcast a module payload such as position or telemetry.
    SendBroadcast(oximesh_proto::meshtastic::Data),
    /// Broadcast a module payload on one channel (its index).
    SendOnChannel(oximesh_proto::meshtastic::Data, u8),
    /// Send Nexus replies whose storage work finished (`nexus::deferred`).
    SendDeferredReplies,
    /// A frame from MQTT (broker or phone proxy) to handle as received.
    MqttDownlink(heapless::Vec<u8, 255>),
    /// An RNode payload from the phone's raw tunnel to transmit.
    RNodeTx(heapless::Vec<u8, 255>),
    /// Look at the power state again (a deep sleep wants the radio off).
    CheckPower,
    /// An IP frame from the IP modem's client to transmit.
    #[cfg(feature = "ip-modem")]
    IpTx(crate::ip_modem::Frame),
    /// Send the MeshBeacon (`crate::mesh_beacon`).
    #[cfg(feature = "module-mesh-beacon")]
    SendMeshBeacon,
    /// Send an update message (`crate::ota_update`) to a neighbour.
    #[cfg(feature = "radio-ota")]
    SendOta {
        /// The neighbour, or broadcast.
        to: u32,
        /// Channel index.
        channel: u8,
        /// The message.
        payload: heapless::Vec<u8, 233>,
    },
}

/// A save request for the storage task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveRequest {
    /// Run waiting Nexus file commands (LS, CAT, RM, LOAD...).
    NexusFiles,
    /// Answer waiting XModem packets from the app (`crate::xmodem`).
    #[cfg(feature = "xmodem")]
    Xmodem,
    /// Save `/prefs/config.proto`.
    Config,
    /// Save `/prefs/channels.proto`.
    Channels,
    /// Save `/prefs/device.proto`.
    Device,
    /// Save `/prefs/module.proto`.
    ModuleConfig,
    /// Save `/prefs/nodes.proto`.
    Nodes,
    /// Save `/prefs/uiconfig.proto`.
    UiConfig,
    /// Reset config, channels, modules and UI to defaults.
    FactoryResetConfig,
    /// Erase all `/prefs` state.
    FactoryResetDevice,
    /// Erase `/prefs/nodes.proto`.
    NodedbReset,
    /// Delete the path held in [`pending_delete_file`].
    DeleteFile,
    /// Save the Rust-owned canned-message and ringtone strings.
    AdminStrings,
    /// Copy `/prefs` to the flash backup directory.
    BackupPreferences,
    /// Restore `/prefs` from the flash backup directory.
    RestorePreferences,
    /// Remove the flash backup directory.
    RemoveBackupPreferences,
    /// Save the Rust-owned TIER/firewall state.
    Nexus,
    /// Save `/prefs/hopScalingState.bin` (after HopScaling's hourly roll).
    HopScaling,
    /// Save `/jencore.bin` (a `JC` policy change).
    JenCorePolicy,
    /// Load or create the JenCore identity seed.
    JenCoreIdentity,
    /// Save `/prefs/jencore_contacts.bin`.
    JenCoreContacts,
    /// Save `/prefs/jencore_admin.bin` (the remote admin passwords).
    #[cfg(feature = "oxicore-repeater-admin")]
    JenCoreAdmin,
    /// Save `/prefs/oxicore_room.bin` (the room's identity and settings).
    #[cfg(feature = "oxicore-room-server")]
    OxiCoreRoom,
    /// Save `/prefs/oxicore_room_data.bin` (the room's members and posts).
    #[cfg(feature = "oxicore-room-server")]
    OxiCoreRoomData,
    /// Save the MeshCore app's channel list.
    MeshCoreAppChannels,
    #[cfg(feature = "ble")]
    /// Save the Rust-only BLE bond cache.
    BleBonds,
    /// Rewrite the Oxi Backup page from the live settings (when it changed).
    OxiBackup,
    /// Persist the waypoints (`crate::waypoints`).
    #[cfg(feature = "module-waypoint")]
    Waypoints,
    /// Persist the LoRaWAN settings and session (`crate::jenwan`).
    #[cfg(feature = "jenwan")]
    JenWan,
    /// Persist the received texts (`crate::message_history`).
    #[cfg(feature = "module-message-history")]
    Messages,
}

/// Events to deliver to the phone task.
///
/// The packet variant is deliberately inline: phone queues are fixed-size and
/// avoiding a heap allocation on the receive path matters more than enum size.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum PhoneEvent {
    /// A received mesh packet.
    Packet(MeshPacket),
    /// A short diagnostic line for the phone console.
    Log(String<64>),
    /// A warning the app shows (`ClientNotification`).
    Notice(oximesh_phone::Notification),
    /// The node's XModem answer (file transfer).
    #[cfg(feature = "xmodem")]
    Xmodem(oximesh_proto::meshtastic::XModem),
}

/// True once a phone client has sent its first valid frame.
pub static PHONE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// True when this boot started the Wi-Fi station. The config is read only at
/// boot, so this, not the saved setting, says whether Wi-Fi is running.
pub static WIFI_STARTED: AtomicBool = AtomicBool::new(false);

/// Number of phone sessions that have completed the config handshake.
///
/// Text packets are kept in [`TEXT_BACKLOG`] while this is zero so a phone that
/// connects later still sees messages that arrived while it was away.
static PHONE_STREAMING: AtomicU8 = AtomicU8::new(0);

/// Maximum text packets retained while no phone is streaming.
const TEXT_BACKLOG_SLOTS: usize = 8;

crate::psram_cell::psram_static! {
    /// Text packets received while no phone was streaming.
    static TEXT_BACKLOG: Deque<MeshPacket, TEXT_BACKLOG_SLOTS> = Deque::new();
}

/// True while a BLE client is connected.
pub static BLE_CONNECTED: AtomicBool = AtomicBool::new(false);

/// Current random BLE pairing PIN, shown on the RADIO tab.
static BLE_PIN: Mutex<RefCell<Option<u32>>> = Mutex::new(RefCell::new(None));

/// True while the BLE stack is actively asking for a passkey.
static BLE_PAIRING: AtomicBool = AtomicBool::new(false);

/// Encoded BLE bonds, loaded at boot and updated after pairing.
#[cfg(feature = "ble")]
static BLE_BONDS: Mutex<RefCell<Vec<u8, 512>>> = Mutex::new(RefCell::new(Vec::new()));

/// Stable device identifier derived from the MCU MAC/FICR.
static DEVICE_ID: Mutex<RefCell<Vec<u8, 16>>> = Mutex::new(RefCell::new(Vec::new()));

/// Set by the button task to request the next status tab.
static NEXT_SCREEN_REQUEST: AtomicBool = AtomicBool::new(false);

/// Set by the D-pad to request the previous status tab.
static PREVIOUS_SCREEN_REQUEST: AtomicBool = AtomicBool::new(false);

/// Set by the button task to jump to the channel message screen.
static CHAT_SCREEN_REQUEST: AtomicBool = AtomicBool::new(false);

/// Wakes the display task early: a screen request or pairing prompt is
/// waiting. Without it the display would have to poll for these.
pub static SCREEN_WAKE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// The Nexus GPIO watch changed pins: the platform's watch task re-arms.
pub static GPIO_WATCH_CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// A vault with watched pins was loaded: the watch task restores them.
static GPIO_WATCH_RESTORE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Marks the loaded vault's watched pins for restoring and wakes the watch.
pub fn gpio_watch_loaded() {
    GPIO_WATCH_RESTORE.store(true, Ordering::Relaxed);
    GPIO_WATCH_CHANGED.signal(());
}

/// Gives the watched pins of a just-loaded vault their pull-up (as
/// `GPIO WATCH <pin>` does) and records their levels, so loading does not
/// itself raise alerts. Called by the watch task, which runs after the GPIO
/// driver is installed. Pins the driver refuses are logged and skipped.
pub fn gpio_watch_restore() {
    if !GPIO_WATCH_RESTORE.swap(false, Ordering::Relaxed) {
        return;
    }
    let Some(driver) = gpio_driver() else {
        return;
    };
    let mask = gpio_watch_mask();
    for pin in (0..64u8).filter(|&pin| mask & (1 << pin) != 0) {
        if driver
            .mode(pin, oximesh_nexus::context::GpioMode::PullUp)
            .is_err()
        {
            log(format_args!("nexus: GPIO watch skips pin {pin} (refused)"));
            continue;
        }
        let high = driver.level(pin).unwrap_or(false);
        with_gpio_watch_prev(|prev| {
            if high {
                *prev |= 1 << pin;
            } else {
                *prev &= !(1 << pin);
            }
        });
    }
    log(format_args!(
        "nexus: GPIO watch resumed (mask 0x{mask:016X})"
    ));
}

/// The pins Nexus `GPIO WATCH` watches.
pub fn gpio_watch_mask() -> u64 {
    with_nexus_vault(|vault| vault.u64(oximesh_store::nexus_vault::fields::GPIO_WATCH_MASK))
}

/// Set when something should light a dark screen without changing the tab
/// (a received text message, the first press on a dark screen).
static SCREEN_WAKE_REQUEST: AtomicBool = AtomicBool::new(false);

/// Published by the display task while the panel is switched off, so input
/// tasks can turn the first press into a wake-up instead of an action.
static SCREEN_DARK: AtomicBool = AtomicBool::new(false);

/// Channel selected for the CHAN screen and channel-specific sends.
static SELECTED_CHANNEL: AtomicU8 = AtomicU8::new(0);

/// Packets received from the radio.
pub static PACKETS_RX: AtomicU32 = AtomicU32::new(0);

/// Packets transmitted by the radio.
pub static PACKETS_TX: AtomicU32 = AtomicU32::new(0);
/// Frames received with a CRC or header error (C++ `rxBad`).
pub static PACKETS_RX_BAD: AtomicU32 = AtomicU32::new(0);
/// Packets dropped as duplicates (C++ `Router::rxDupe`).
pub static PACKETS_RX_DUPE: AtomicU32 = AtomicU32::new(0);
/// Relayed frames transmitted (C++ `txRelay`).
pub static PACKETS_TX_RELAY: AtomicU32 = AtomicU32::new(0);
/// Frames dropped before transmission because the queue was full (C++ `txDrop`).
pub static PACKETS_TX_DROP: AtomicU32 = AtomicU32::new(0);
/// Queued relays cancelled because another node relayed first (C++ `txRelayCanceled`).
pub static PACKETS_RELAY_CANCELED: AtomicU32 = AtomicU32::new(0);
/// Meshtastic sends that found the channel busy (C++ `meshtasticCadBusy`).
pub static MESHTASTIC_CAD_BUSY: AtomicU32 = AtomicU32::new(0);
/// Meshtastic airtime sent, ms (C++ `meshtasticTxAirtimeMs`).
pub static MESHTASTIC_TX_AIRTIME_MS: AtomicU32 = AtomicU32::new(0);
/// Meshtastic airtime heard, ms (C++ `meshtasticRxAirtimeMs`).
pub static MESHTASTIC_RX_AIRTIME_MS: AtomicU32 = AtomicU32::new(0);

/// Persona radio/host counters for the status screens.
static PERSONA_CORE_RX: AtomicU32 = AtomicU32::new(0);
static PERSONA_CORE_TX: AtomicU32 = AtomicU32::new(0);
static PERSONA_CORE_LAST: AtomicU32 = AtomicU32::new(0);
static PERSONA_RNODE_RX: AtomicU32 = AtomicU32::new(0);
static PERSONA_RNODE_TX: AtomicU32 = AtomicU32::new(0);
static PERSONA_RNODE_LAST: AtomicU32 = AtomicU32::new(0);

/// Persona counters exposed to the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PersonaStatus {
    /// OxiCore frames received.
    pub core_rx: u32,
    /// OxiCore frames transmitted.
    pub core_tx: u32,
    /// Length of the last OxiCore frame.
    pub core_last: u32,
    /// OxiRNode frames received.
    pub rnode_rx: u32,
    /// OxiRNode frames transmitted.
    pub rnode_tx: u32,
    /// Length of the last OxiRNode frame.
    pub rnode_last: u32,
    /// True while a KISS host is connected.
    pub host_connected: bool,
}

/// Records a persona radio frame.
pub fn note_persona_rx(persona: PersonaId, len: usize) {
    match persona {
        PersonaId::OxiCore => {
            PERSONA_CORE_RX.fetch_add(1, Ordering::Relaxed);
            PERSONA_CORE_LAST.store(len as u32, Ordering::Relaxed);
        }
        PersonaId::OxiRNode => {
            PERSONA_RNODE_RX.fetch_add(1, Ordering::Relaxed);
            PERSONA_RNODE_LAST.store(len as u32, Ordering::Relaxed);
        }
        PersonaId::Meshtastic | PersonaId::JenWan => {}
    }
}

/// Records a persona transmit.
pub fn note_persona_tx(persona: PersonaId) {
    match persona {
        PersonaId::OxiCore => {
            PERSONA_CORE_TX.fetch_add(1, Ordering::Relaxed);
        }
        PersonaId::OxiRNode => {
            PERSONA_RNODE_TX.fetch_add(1, Ordering::Relaxed);
        }
        PersonaId::Meshtastic | PersonaId::JenWan => {}
    }
}

/// Copies the persona counters for the UI.
pub fn persona_status() -> PersonaStatus {
    PersonaStatus {
        core_rx: PERSONA_CORE_RX.load(Ordering::Relaxed),
        core_tx: PERSONA_CORE_TX.load(Ordering::Relaxed),
        core_last: PERSONA_CORE_LAST.load(Ordering::Relaxed),
        rnode_rx: PERSONA_RNODE_RX.load(Ordering::Relaxed),
        rnode_tx: PERSONA_RNODE_TX.load(Ordering::Relaxed),
        rnode_last: PERSONA_RNODE_LAST.load(Ordering::Relaxed),
        host_connected: crate::rnode::connected(),
    }
}

/// True once a phone, GPS or another source has supplied wall-clock time.
static CLOCK_SET: AtomicBool = AtomicBool::new(false);

/// A function the platform installs once at boot (no address casts: the
/// `fn` itself is kept).
type Hook<F> = Mutex<core::cell::Cell<Option<F>>>;

fn hook<F: Copy>(slot: &Hook<F>) -> Option<F> {
    critical_section::with(|cs| slot.borrow(cs).get())
}

fn install<F: Copy>(slot: &Hook<F>, f: F) {
    critical_section::with(|cs| slot.borrow(cs).set(Some(f)));
}

/// Platform-provided millisecond clock.
static CLOCK: Hook<fn() -> u32> = Mutex::new(core::cell::Cell::new(None));
/// Platform-provided logger.
static LOGGER: Hook<fn(core::fmt::Arguments<'_>)> = Mutex::new(core::cell::Cell::new(None));
/// The external flash's `sec` partition as files, when the board has one
/// (`ext_flash`): runs the closure with it, false when it is not ready.
pub type ExtFiles = fn(&mut dyn FnMut(&mut dyn oximesh_store::lfs::Files)) -> bool;
static EXT_FILES: Hook<ExtFiles> = Mutex::new(core::cell::Cell::new(None));

/// Boot: hands over the external flash's `sec` partition.
pub fn install_ext_files(f: ExtFiles) {
    install(&EXT_FILES, f);
}

/// Runs `f` with the external flash's `sec` partition; false without one
/// or while it is not ready. Never call it inside a critical section: the
/// flash is slow and blocking.
pub fn with_ext_files(f: &mut dyn FnMut(&mut dyn oximesh_store::lfs::Files)) -> bool {
    hook(&EXT_FILES).is_some_and(|run| run(f))
}

/// Platform-provided random byte source.
static RANDOM: Hook<fn(&mut [u8])> = Mutex::new(core::cell::Cell::new(None));
/// Platform reset callback.
static RESET: Hook<fn() -> !> = Mutex::new(core::cell::Cell::new(None));
/// Platform shutdown callback.
static SHUTDOWN: Hook<fn() -> !> = Mutex::new(core::cell::Cell::new(None));
/// Platform DFU callback.
static DFU: Hook<fn() -> !> = Mutex::new(core::cell::Cell::new(None));
/// Platform callback for the bootloader's Bluetooth update mode.
static BLE_DFU: Hook<fn() -> !> = Mutex::new(core::cell::Cell::new(None));
/// Platform OTA-loader preparation callback.
/// Power action queued by admin.
static POWER_ACTION: AtomicU8 = AtomicU8::new(0);
/// Admin session passkey and issue time.
static ADMIN_SESSION: Mutex<RefCell<AdminSession>> = Mutex::new(RefCell::new(AdminSession::new()));
struct AdminSession {
    key: [u8; 8],
    issued_ms: u32,
    valid: bool,
}

impl AdminSession {
    const fn new() -> Self {
        Self {
            key: [0; 8],
            issued_ms: 0,
            valid: false,
        }
    }
}

/// Returns the current admin session passkey, rotating it every 150 s.
pub fn admin_session_passkey() -> [u8; 8] {
    let now = now_ms();
    critical_section::with(|cs| {
        let mut session = ADMIN_SESSION.borrow(cs).borrow_mut();
        if !session.valid || now.wrapping_sub(session.issued_ms) >= 150_000 {
            random_bytes(&mut session.key);
            session.issued_ms = now;
            session.valid = true;
        }
        session.key
    })
}

/// True when `passkey` matches a session issued in the last 300 s.
pub fn admin_session_check(passkey: &[u8]) -> bool {
    if passkey.len() != 8 {
        return false;
    }
    let now = now_ms();
    critical_section::with(|cs| {
        let session = ADMIN_SESSION.borrow(cs).borrow();
        session.valid && now.wrapping_sub(session.issued_ms) < 300_000 && passkey == session.key
    })
}

/// True once an admin reboot request is pending.
static RESET_PENDING: AtomicBool = AtomicBool::new(false);
/// Wrapping deadline for the pending reboot.
static RESET_AT_MS: AtomicU32 = AtomicU32::new(0);

/// Epoch seconds corresponding to boot time (`now_ms() == 0`).
static EPOCH_BASE: AtomicU32 = AtomicU32::new(0);
static NOW_MS_LAST: AtomicU32 = AtomicU32::new(0);
static NOW_MS_HIGH: AtomicU32 = AtomicU32::new(0);

/// Last known WiFi state for the status screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiStatus {
    /// Associated and configured.
    pub connected: bool,
    /// Configured SSID.
    pub ssid: String<33>,
    /// IPv4 address bytes.
    pub ip: [u8; 4],
    /// Address and port of the app connected over TCP, if one is.
    pub app: Option<([u8; 4], u16)>,
    /// Signal of the access point in dBm, refreshed while connected.
    pub rssi: Option<i8>,
    /// BSSID of the access point we are associated with.
    pub bssid: Option<[u8; 6]>,
}

static WIFI_STATUS: Mutex<RefCell<WifiStatus>> = Mutex::new(RefCell::new(WifiStatus {
    connected: false,
    ssid: String::new(),
    ip: [0; 4],
    app: None,
    rssi: None,
    bssid: None,
}));

/// True when the in-memory NodeDB has changes worth writing to flash.
static NODES_DIRTY: AtomicBool = AtomicBool::new(false);

/// Last text message, for the status screen.
pub static LAST_MESSAGE: Mutex<RefCell<String<48>>> = Mutex::new(RefCell::new(String::new()));

/// Metadata from the last decoded packet, for `RSSI` and SIGINT commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastRx {
    /// Sender node number.
    pub from: u32,
    /// Meshtastic port number.
    pub portnum: u32,
    /// RSSI in dBm.
    pub rssi_dbm: i16,
    /// SNR in quarter-decibels.
    pub snr_q4: Option<i16>,
    /// Carrier frequency error in hertz.
    pub frequency_error_hz: Option<i32>,
    /// Received LoRa coding rate.
    pub coding_rate: Option<u8>,
    /// Remaining hop limit.
    pub hop_limit: u8,
    /// Hop limit at origin.
    pub hop_start: u8,
    /// Last relay's low byte, or 0 for direct.
    pub relay_node: u8,
    /// True when the packet was PKI-encrypted.
    pub pki: bool,
    /// True when the packet arrived through MQTT.
    pub via_mqtt: bool,
    /// True when the sender set the OK-to-MQTT bit.
    pub ok_to_mqtt: bool,
    /// XEdDSA signature state: `None` absent, `Some(true)` verified,
    /// `Some(false)` present but unverified.
    pub signature: Option<bool>,
}

static LAST_RX: Mutex<RefCell<Option<LastRx>>> = Mutex::new(RefCell::new(None));

/// Stores the metadata of the latest decoded packet.
pub fn set_last_rx(rx: LastRx) {
    critical_section::with(|cs| {
        *LAST_RX.borrow(cs).borrow_mut() = Some(rx);
    });
}

/// Copies the metadata of the latest decoded packet.
pub fn last_rx() -> Option<LastRx> {
    critical_section::with(|cs| *LAST_RX.borrow(cs).borrow())
}

/// Last position supplied by the phone, rebroadcast on the config interval.
static LAST_POSITION: Mutex<RefCell<Option<Position>>> = Mutex::new(RefCell::new(None));

/// Heap and allocator usage reported by the platform.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryStats {
    /// Bytes currently allocated.
    pub used: usize,
    /// Total heap size.
    pub total: usize,
    /// Bytes currently free.
    pub free: usize,
    /// Largest heap usage observed since boot.
    pub high_water: usize,
}

static MEMORY: Mutex<RefCell<MemoryStats>> = Mutex::new(RefCell::new(MemoryStats {
    used: 0,
    total: 0,
    free: 0,
    high_water: 0,
}));

/// External PSRAM the board brought up: start address, size and the bytes
/// OxiMesh has placed there. Atomics do not work on ESP32-S3 PSRAM, so only
/// plain data goes there: placed explicitly, plus the heap's spill region
/// (used only when internal RAM cannot give a block; see the ESP firmware's
/// `heap` module).
static PSRAM: Mutex<core::cell::Cell<(usize, usize, usize)>> =
    Mutex::new(core::cell::Cell::new((0, 0, 0)));

/// Records the board's PSRAM (`start`, `size` in bytes).
pub fn set_psram(start: usize, size: usize) {
    critical_section::with(|cs| PSRAM.borrow(cs).set((start, size, 0)));
}

/// Takes `bytes` of PSRAM, aligned to `align`, for good: the node table and
/// the like, placed once. `None` without PSRAM or room.
pub fn psram_take(bytes: usize, align: usize) -> Option<*mut u8> {
    critical_section::with(|cs| {
        let cell = PSRAM.borrow(cs);
        let (start, size, used) = cell.get();
        let offset = (start + used).next_multiple_of(align) - start;
        if size == 0 || offset + bytes > size {
            return None;
        }
        cell.set((start, size, offset + bytes));
        Some((start + offset) as *mut u8)
    })
}

/// `count` zeroed `T`s in PSRAM, for good; `None` without PSRAM or room.
/// Nothing passes through the stack, unlike [`place_for_good`].
///
/// # Safety
///
/// All-zero bytes must be a valid `T`.
pub unsafe fn psram_zeroed<T>(count: usize) -> Option<&'static mut [T]> {
    let bytes = core::mem::size_of::<T>() * count;
    let start = psram_take(bytes, core::mem::align_of::<T>())?;
    // SAFETY: psram_take handed out this aligned area once, for good; the
    // caller says zeros are a valid `T`.
    unsafe {
        core::ptr::write_bytes(start, 0, bytes);
        Some(core::slice::from_raw_parts_mut(start.cast::<T>(), count))
    }
}

/// Places `value` for the rest of the program: in PSRAM when the board has
/// room, else on the heap. Only for plain data that is never freed; no
/// atomics (they do not work in ESP32-S3 PSRAM).
pub fn place_for_good<T>(value: T) -> &'static mut T {
    match psram_take(core::mem::size_of::<T>(), core::mem::align_of::<T>()) {
        Some(start) => {
            let slot = start.cast::<T>();
            // SAFETY: psram_take handed out this aligned area once, for good.
            unsafe {
                slot.write(value);
                &mut *slot
            }
        }
        None => alloc::boxed::Box::leak(alloc::boxed::Box::new(value)),
    }
}

/// PSRAM size and the bytes in use (0, 0 without PSRAM). The heap's PSRAM
/// spill region counts only as far as the heap has handed it out.
pub fn psram_usage() -> (usize, usize) {
    critical_section::with(|cs| {
        let (_, size, used) = PSRAM.borrow(cs).get();
        let (spill_used, spill_size) = PSRAM_HEAP.borrow(cs).get();
        (
            size,
            used.saturating_sub(spill_size.saturating_sub(spill_used)),
        )
    })
}

/// The heap's PSRAM spill region: bytes in use and its size (ESP32-S3
/// boards with PSRAM; 0, 0 elsewhere).
static PSRAM_HEAP: Mutex<core::cell::Cell<(usize, usize)>> =
    Mutex::new(core::cell::Cell::new((0, 0)));

/// Updates the heap's PSRAM spill-region use.
pub fn set_psram_heap(used: usize, size: usize) {
    critical_section::with(|cs| PSRAM_HEAP.borrow(cs).set((used, size)));
}

/// The heap's PSRAM spill region: bytes in use and its size.
pub fn psram_heap() -> (usize, usize) {
    critical_section::with(|cs| PSRAM_HEAP.borrow(cs).get())
}

/// Measures the largest block the internal heap can hand out now.
type BlockProbe = fn() -> usize;

/// The platform's [`BlockProbe`] for `RAM`'s `MB` (set by platforms that
/// can measure it).
static LARGEST_BLOCK_PROBE: Mutex<core::cell::Cell<Option<BlockProbe>>> =
    Mutex::new(core::cell::Cell::new(None));

/// Smallest `MB` measured since boot (`usize::MAX`: never measured).
static LARGEST_BLOCK_LOW: Mutex<core::cell::Cell<usize>> =
    Mutex::new(core::cell::Cell::new(usize::MAX));

/// Sets the platform's largest-free-block probe.
pub fn set_largest_block_probe(probe: BlockProbe) {
    critical_section::with(|cs| LARGEST_BLOCK_PROBE.borrow(cs).set(Some(probe)));
}

/// The largest block the internal heap can hand out now and the smallest
/// such value measured since boot; `None` where it cannot be measured.
pub fn largest_heap_block() -> Option<(usize, usize)> {
    let probe = critical_section::with(|cs| LARGEST_BLOCK_PROBE.borrow(cs).get())?;
    let now = probe();
    let low = critical_section::with(|cs| {
        let cell = LARGEST_BLOCK_LOW.borrow(cs);
        cell.set(cell.get().min(now));
        cell.get()
    });
    Some((now, low))
}

/// RAM partition information for the RAM screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RamStats {
    /// Non-heap static/.data/.bss bytes.
    pub static_used: usize,
    /// Stack bytes observed by the high-water mark.
    pub stack_used: usize,
    /// Maximum stack bytes available in the linker gap.
    pub stack_total: usize,
    /// RAM reserved below the app for S140/MBR.
    pub s140_reserved: usize,
    /// Total application RAM region.
    pub app_total: usize,
}

static RAM_STATS: Mutex<RefCell<RamStats>> = Mutex::new(RefCell::new(RamStats {
    static_used: 0,
    stack_used: 0,
    stack_total: 0,
    s140_reserved: 0,
    app_total: 0,
}));

const CPU_TEMP_UNKNOWN: i32 = i32::MIN;
static CPU_TEMP_TENTHS: AtomicI32 = AtomicI32::new(CPU_TEMP_UNKNOWN);
static BOOT_REASON: Mutex<RefCell<Option<&'static str>>> = Mutex::new(RefCell::new(None));
static BOARD_INFO: Mutex<RefCell<BoardInfo>> = Mutex::new(RefCell::new(BoardInfo::UNKNOWN));
static TRACE_SINK: Hook<fn(&'static str)> = Mutex::new(core::cell::Cell::new(None));

/// Optional platform telemetry values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeviceTelemetry {
    /// Battery percentage, 0-100.
    pub battery_level: Option<u8>,
    /// Battery voltage in millivolts.
    pub voltage_mv: Option<u32>,
    /// Channel utilization percentage.
    pub channel_utilization: Option<f32>,
    /// Transmit airtime percentage.
    pub air_util_tx: Option<f32>,
}

static DEVICE_TELEMETRY: Mutex<RefCell<DeviceTelemetry>> =
    Mutex::new(RefCell::new(DeviceTelemetry {
        battery_level: None,
        voltage_mv: None,
        channel_utilization: None,
        air_util_tx: None,
    }));

/// Latest environment metrics, when a sensor has provided them.
static ENVIRONMENT: Mutex<RefCell<Option<EnvironmentMetrics>>> = Mutex::new(RefCell::new(None));

/// Latest power telemetry from an INA-style sensor.
static POWER_METRICS: Mutex<RefCell<Option<PowerMetrics>>> = Mutex::new(RefCell::new(None));

/// Latest GNSS receiver status.
static GPS_STATUS: Mutex<RefCell<GpsStatus>> = Mutex::new(RefCell::new(GpsStatus {
    fix_type: 0,
    fix_quality: 0,
    hdop_centi: 0,
    gps: crate::gps::ConstellationCounts {
        used: 0,
        visible: 0,
    },
    galileo: crate::gps::ConstellationCounts {
        used: 0,
        visible: 0,
    },
    glonass: crate::gps::ConstellationCounts {
        used: 0,
        visible: 0,
    },
    beidou: crate::gps::ConstellationCounts {
        used: 0,
        visible: 0,
    },
    total_used: 0,
    total_visible: 0,
}));

/// Number of received messages kept for each status screen.
pub const CHAT_HISTORY: usize = 8;

/// One received text message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatEntry {
    /// Short sender name or id.
    pub from: String<8>,
    /// Message text.
    pub text: String<40>,
    /// Channel index the message arrived on.
    pub channel: u8,
}

static CHANNEL_CHAT: Mutex<RefCell<Deque<ChatEntry, CHAT_HISTORY>>> =
    Mutex::new(RefCell::new(Deque::new()));
static DIRECT_CHAT: Mutex<RefCell<Deque<ChatEntry, CHAT_HISTORY>>> =
    Mutex::new(RefCell::new(Deque::new()));

/// Peers the table holds. C++ `MAX_NUM_NODES` counts our own node too, which
/// lives outside this table.
pub const MAX_PEERS: usize = MAX_NODES - 1;

/// Internal-RAM node slots: the table's storage unless the board gave it
/// PSRAM; with `nodes-in-psram` only a 16-peer fallback for a failed PSRAM.
#[cfg(not(feature = "nodes-in-psram"))]
const INTERNAL_NODE_SLOTS: usize = MAX_PEERS;
#[cfg(feature = "nodes-in-psram")]
const INTERNAL_NODE_SLOTS: usize = 16;

/// All zero, so all `Empty`, in `.bss`.
static mut INTERNAL_SLOTS: [oximesh_mesh::NodeSlot; INTERNAL_NODE_SLOTS] =
    [oximesh_mesh::EMPTY_SLOT; INTERNAL_NODE_SLOTS];

/// Peer table shared by the router, phone API and UI. It starts with no
/// storage, all zeros, so it lives in `.bss` (holding the slots' address
/// from the start put its ~9 KB in flash). Boards with PSRAM give it slots
/// there before [`init`] ([`attach_node_storage`]); [`init`] gives every
/// other board [`INTERNAL_SLOTS`].
pub static NODES: Mutex<RefCell<NodeTable>> = Mutex::new(RefCell::new(NodeTable::new()));

/// Tests that change the global node table run one at a time.
#[cfg(test)]
pub(crate) fn node_test_lock() -> std::sync::MutexGuard<'static, ()> {
    extern crate std;
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Gives the node table [`INTERNAL_SLOTS`] unless it already has storage.
pub(crate) fn attach_internal_slots() {
    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        if nodes.capacity() == 0 {
            // SAFETY: only this (once, while the table has no storage)
            // hands INTERNAL_SLOTS out, and only to the table.
            let slots = unsafe { &mut *core::ptr::addr_of_mut!(INTERNAL_SLOTS) };
            nodes.attach(slots);
        }
    });
}

/// Moves the node table into PSRAM with room for `max_nodes` (C++
/// `MAX_NUM_NODES`, ourselves included), before [`init`] loads the saved
/// nodes. `None` (the internal slots stay) without PSRAM or room.
pub fn move_nodes_to_psram(max_nodes: usize) -> Option<usize> {
    let peers = max_nodes.checked_sub(1)?;
    let bytes = peers * core::mem::size_of::<oximesh_mesh::NodeSlot>();
    let start = psram_take(bytes, core::mem::align_of::<oximesh_mesh::NodeSlot>())?;
    // SAFETY: psram_take hands out each byte once, for good.
    let slots = unsafe { oximesh_mesh::slots_in(start, bytes) };
    Some(attach_node_storage(slots))
}

/// Gives the node table its storage (PSRAM), before [`init`]; returns the
/// peers it holds.
pub fn attach_node_storage(slots: &'static mut [oximesh_mesh::NodeSlot]) -> usize {
    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        nodes.attach(slots);
        nodes.capacity()
    })
}

/// Gives the satellite lists (C++ `nodePositions`, `nodeTelemetry`,
/// `nodeEnvironment`) their storage, before [`init`] loads the saved NodeDB.
/// Each slice's length is the board's C++ cap (`MAX_SATELLITE_NODES`); an
/// empty one keeps that list switched off (`MESHTASTIC_EXCLUDE_*DB`).
pub fn attach_satellites(
    positions: &'static mut [oximesh_mesh::SatelliteSlot<
        oximesh_proto::meshtastic::PositionLite,
    >],
    telemetry: &'static mut [oximesh_mesh::SatelliteSlot<
        oximesh_proto::meshtastic::DeviceMetrics,
    >],
    environment: &'static mut [oximesh_mesh::SatelliteSlot<
        oximesh_proto::meshtastic::EnvironmentMetrics,
    >],
) {
    critical_section::with(|cs| {
        NODES
            .borrow(cs)
            .borrow_mut()
            .attach_satellites(positions, telemetry, environment)
    });
}

/// Places the node buffers kept in PSRAM (`psram-buffers`: traffic stats,
/// MQTT queue, text backlog, packet history, deferred Nexus replies, IP
/// modem receive buffer) right
/// after the board brought PSRAM up. A no-op without the feature.
pub fn place_psram_buffers() {
    TRAFFIC.place();
    TEXT_BACKLOG.place();
    HISTORY.place();
    crate::mqtt::place_queue();
    crate::nexus::deferred::place_ready();
    #[cfg(feature = "ip-modem")]
    crate::ip_modem::place_buffers();
    #[cfg(feature = "module-traffic-management")]
    crate::traffic_management::place();
    #[cfg(feature = "module-status-message-rx")]
    place_statuses();
    #[cfg(feature = "module-waypoint")]
    crate::waypoints::place();
    #[cfg(feature = "module-message-history")]
    crate::message_history::place();
    #[cfg(feature = "jenwan")]
    crate::jenwan::place();
}

/// Puts the satellite lists in PSRAM with the board's caps (0 keeps a list
/// off); false when PSRAM has no room, leaving them all off.
pub fn move_satellites_to_psram(positions: usize, telemetry: usize, environment: usize) -> bool {
    fn take<T>(count: usize) -> Option<&'static mut [oximesh_mesh::SatelliteSlot<T>]> {
        if count == 0 {
            return Some(&mut []);
        }
        let bytes = count * core::mem::size_of::<oximesh_mesh::SatelliteSlot<T>>();
        let start = psram_take(
            bytes,
            core::mem::align_of::<oximesh_mesh::SatelliteSlot<T>>(),
        )?;
        // SAFETY: psram_take hands out each byte once, for good.
        Some(unsafe { oximesh_mesh::satellite_slots_in(start, bytes) })
    }
    match (take(positions), take(telemetry), take(environment)) {
        (Some(positions), Some(telemetry), Some(environment)) => {
            attach_satellites(positions, telemetry, environment);
            true
        }
        _ => false,
    }
}

/// Puts the status list in PSRAM (C++ `MAX_SATELLITE_NODES` entries).
#[cfg(feature = "module-status-message-rx")]
fn place_statuses() {
    const STATUSES: usize = 250;
    let bytes = STATUSES
        * core::mem::size_of::<oximesh_mesh::SatelliteSlot<oximesh_proto::meshtastic::StatusMessage>>(
        );
    let align = core::mem::align_of::<
        oximesh_mesh::SatelliteSlot<oximesh_proto::meshtastic::StatusMessage>,
    >();
    if let Some(start) = psram_take(bytes, align) {
        // SAFETY: psram_take hands out each byte once, for good.
        let slots = unsafe { oximesh_mesh::satellite_slots_in(start, bytes) };
        critical_section::with(|cs| NODES.borrow(cs).borrow_mut().attach_statuses(slots));
    }
}

/// Packets remembered for duplicate detection (`PACKETHISTORY_MAX`).
const HISTORY_SLOTS: usize = if 2 * MAX_NODES > 100 {
    2 * MAX_NODES
} else {
    100
};

crate::psram_cell::psram_static! {
    /// C++ `PacketHistory`: duplicates and who relayed what.
    static HISTORY: oximesh_mesh::relay::PacketHistory<HISTORY_SLOTS> =
        oximesh_mesh::relay::PacketHistory::new();
}

/// Our `relay_node` / `next_hop` byte.
pub fn our_byte() -> u8 {
    oximesh_mesh::relay::node_byte(our_num())
}

/// Records a copy of a packet (ours when `relay_node` is our byte) and says
/// whether it is a duplicate, an upgrade or a fallback.
pub fn history_sighting(header: &oximesh_mesh::PacketHeader) -> oximesh_mesh::relay::Sighting {
    let now = oximesh_time::Millis::from_millis(now_ms());
    let our_byte = our_byte();
    critical_section::with(|cs| {
        HISTORY
            .borrow(cs)
            .borrow_mut()
            .sighting(header, our_byte, now)
    })
}

/// Nodes heard in the last two hours and all known nodes, ourselves
/// included in both (C++ `getNumOnlineMeshNodes` / `getNumMeshNodes`).
pub fn node_counts() -> (u16, u16) {
    const ONLINE_MS: u32 = 2 * 60 * 60 * 1000;
    let now = oximesh_time::Millis::from_millis(now_ms());
    critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        let online = nodes
            .iter()
            .filter(|record| {
                record
                    .last_heard
                    .is_some_and(|heard| now.elapsed_since(heard) < ONLINE_MS)
            })
            .count();
        ((online + 1) as u16, (nodes.len() + 1) as u16)
    })
}

/// What routing needs to know about one NodeDB entry.
#[derive(Clone, Copy, Debug)]
pub struct NodeBrief {
    /// Operator favourite.
    pub favorite: bool,
    /// A NodeInfo was received (`nodeInfoLiteHasUser`).
    pub has_user: bool,
    /// Its advertised role.
    pub role: oximesh_proto::meshtastic::Config_::DeviceConfig_::Role,
}

/// C++ `FIXMYINFO`: copies the owner's long/short name, hardware model and
/// role into our own NodeDB record. Returns the C++ tags of what changed
/// (empty when in sync).
pub fn fix_own_record() -> Option<heapless::String<32>> {
    let owner = our_user();
    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        // OxiMesh builds its own entry from the owner whenever it is shown
        // or saved, so without a record there is nothing to fix.
        let Some(record) = nodes.get_mut(oximesh_mesh::NodeNum::from_u32(our_num())) else {
            return Some(heapless::String::new());
        };
        let mut fixed = heapless::String::<32>::new();
        if record.user.long_name != owner.long_name {
            record.user.long_name = owner.long_name.clone();
            let _ = fixed.push_str("LN ");
        }
        if record.user.short_name != owner.short_name {
            record.user.short_name = owner.short_name.clone();
            let _ = fixed.push_str("SN ");
        }
        if record.user.hw_model != owner.hw_model {
            record.user.hw_model = owner.hw_model;
            let _ = fixed.push_str("HW ");
        }
        if record.user.role != owner.role {
            record.user.role = owner.role;
            let _ = fixed.push_str("ROLE ");
        }
        Some(fixed)
    })
}

/// Battery voltage and channel utilisation of a NodeDB node: `None` when
/// it is not in the NodeDB, `Some(None)` without device metrics.
pub fn node_device_metrics(num: u32) -> Option<Option<(f32, f32)>> {
    // Our own node has no NodeDB record in OxiMesh: answer from the live
    // device telemetry, as C++ reads its own record.
    if num == our_num() {
        let telemetry = device_telemetry();
        return Some(telemetry.voltage_mv.map(|mv| {
            (
                mv as f32 / 1000.0,
                telemetry.channel_utilization.unwrap_or(0.0),
            )
        }));
    }
    critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        let num = oximesh_mesh::NodeNum::from_u32(num);
        nodes.get(num)?;
        Some(
            nodes
                .device_metrics(num)
                .map(|metrics| (metrics.voltage, metrics.channel_utilization)),
        )
    })
}

/// Routing facts about `num`, when it is in the NodeDB.
pub fn node_brief(num: u32) -> Option<NodeBrief> {
    critical_section::with(|cs| {
        NODES
            .borrow(cs)
            .borrow()
            .get(oximesh_mesh::NodeNum::from_u32(num))
            .map(|record| NodeBrief {
                favorite: record.is_favorite,
                has_user: !record.user.long_name.is_empty(),
                role: record.user.role,
            })
    })
}

/// C++ `resolveLastByte(byte, requireDirectNeighbor = false)`: the one node
/// whose low byte is `byte` among direct neighbours, favourites and
/// infrastructure nodes (ROUTER, ROUTER_LATE, CLIENT_BASE). `None` when no
/// node or more than one matches.
pub fn resolve_relay_byte(byte: u8) -> Option<u32> {
    match resolve_byte(byte, &|record| {
        record.hops_away == Some(0)
            || record.is_favorite
            || oximesh_mesh::relay::is_infrastructure(record.user.role)
    }) {
        ByteMatch::One(num) => Some(num),
        ByteMatch::None | ByteMatch::Several => None,
    }
}

/// The node that relayed a packet we heard: a direct neighbour heard lately
/// is the likeliest, so a distant node with the same byte only counts when
/// there is none (C++ `shouldDecrementHopLimit`, Meshtastic 2.8.3).
pub fn resolve_heard_relayer(byte: u8) -> Option<u32> {
    let (now, epoch) = (oximesh_time::Millis::from_millis(now_ms()), epoch_now());
    match resolve_byte(byte, &|record| record.is_fresh_neighbour(now, epoch)) {
        ByteMatch::One(num) => Some(num),
        ByteMatch::None => resolve_relay_byte(byte),
        ByteMatch::Several => None,
    }
}

/// The direct neighbour heard lately whose low byte is `byte`, if only one
/// has it (C++ `resolveLastByte` with `requireDirectNeighbor`).
#[cfg(feature = "module-neighbor-info-rx")]
pub fn resolve_neighbour(byte: u8) -> Option<u32> {
    let (now, epoch) = (oximesh_time::Millis::from_millis(now_ms()), epoch_now());
    match resolve_byte(byte, &|record| record.is_fresh_neighbour(now, epoch)) {
        ByteMatch::One(num) => Some(num),
        ByteMatch::None | ByteMatch::Several => None,
    }
}

/// The primary channel is the default one (C++ `isDefaultChannel`) in the
/// slot its name gives (`uses_default_frequency_slot`).
#[cfg(feature = "module-neighbor-info-rx")]
pub fn on_default_channel_and_slot() -> bool {
    let name = channel_name();
    let lora = lora_config();
    let mut unpinned = lora.clone();
    unpinned.channel_num = 0;
    let default_slot = lora.override_frequency == 0.0
        && (lora.channel_num == 0
            || u32::from(lora.channel_num)
                == oximesh_mesh::region::resolve_frequency_slot(&unpinned, &name));
    primary_is_default_channel() && default_slot
}

/// The channel has the default key and is named after the preset (C++
/// `isDefaultChannel`).
#[cfg(any(
    feature = "module-neighbor-info-rx",
    feature = "module-detection-sensor",
    feature = "module-store-forward"
))]
pub fn is_default_channel(index: usize) -> bool {
    let lora = lora_config();
    channel_entry_for_index(index).is_some_and(|entry| {
        entry.settings.psk.as_slice() == [1]
            && channel_name_for(index)
                == oximesh_mesh::region::modem_preset_name(lora.modem_preset, lora.use_preset)
    })
}

/// [`is_default_channel`] of the primary channel.
#[cfg(any(
    feature = "module-neighbor-info-rx",
    feature = "module-detection-sensor"
))]
pub fn primary_is_default_channel() -> bool {
    is_default_channel(channel_entry().index)
}

/// The Store & Forward config while the module is on.
#[cfg(feature = "module-store-forward")]
pub fn store_forward_config() -> Option<oximesh_proto::meshtastic::ModuleConfig_::StoreForwardConfig>
{
    with_state(|state| {
        state
            .module_config
            .store_forward()
            .filter(|config| config.enabled)
            .cloned()
    })
}

/// The detection sensor's config while it is on and has a pin, with the
/// role's default for its shortest gap (C++ `default_broadcast_interval_secs`).
#[cfg(feature = "module-detection-sensor")]
pub fn detection_sensor_config() -> Option<(
    oximesh_proto::meshtastic::ModuleConfig_::DetectionSensorConfig,
    u32,
)> {
    use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;
    with_state(|state| {
        let config = state.module_config.detection_sensor()?;
        let router = matches!(state.config.device.role, Role::Router | Role::RouterLate);
        let default_secs = if router { 12 * 60 * 60 } else { 60 * 60 };
        (config.enabled && config.monitor_pin > 0).then(|| (config.clone(), default_secs))
    })
}

/// The remote hardware module's config, once the app has set it.
#[cfg(feature = "module-remote-hardware")]
pub fn remote_hardware_config(
) -> Option<oximesh_proto::meshtastic::ModuleConfig_::RemoteHardwareConfig> {
    with_state(|state| state.module_config.remote_hardware().cloned())
}

/// What [`resolve_byte`] found.
enum ByteMatch {
    None,
    One(u32),
    Several,
}

/// The nodes whose low byte is `byte`, among the `candidate`s; never us or
/// an ignored node.
fn resolve_byte(byte: u8, candidate: &dyn Fn(&oximesh_mesh::NodeRecord) -> bool) -> ByteMatch {
    if byte == 0 {
        return ByteMatch::None;
    }
    let our_num = our_num();
    critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        let mut found = ByteMatch::None;
        for record in nodes.iter() {
            let num = record.num.as_u32();
            if oximesh_mesh::relay::node_byte(num) != byte
                || num == our_num
                || num == u32::MAX
                || record.is_ignored
                || !candidate(record)
            {
                continue;
            }
            if matches!(found, ByteMatch::One(_)) {
                return ByteMatch::Several;
            }
            found = ByteMatch::One(num);
        }
        found
    })
}

/// A favourite direct neighbour, heard lately, that has not been heard
/// relaying a broadcast itself (C++ `favoriteMayHaveMissedBroadcast`);
/// `relayer` is the relay byte of the copy just heard. A byte that several
/// nodes share proves nothing.
pub fn favourite_may_have_missed(relayer: u8) -> bool {
    let (now, epoch) = (oximesh_time::Millis::from_millis(now_ms()), epoch_now());
    let relayed_by = resolve_relay_byte(relayer);
    let our_num = our_num();
    critical_section::with(|cs| {
        NODES.borrow(cs).borrow().iter().any(|record| {
            let num = record.num.as_u32();
            record.is_favorite
                && num != our_num
                && record.is_fresh_neighbour(now, epoch)
                && relayed_by != Some(num)
        })
    })
}

/// A copy of `(from, id)` came straight from its sender.
pub fn history_heard_from_sender(from: u32, id: u32) -> bool {
    critical_section::with(|cs| HISTORY.borrow(cs).borrow().heard_from_sender(from, id))
}

/// The fingerprint of our LoRa settings (C++ `currentLoraSlot`).
pub fn lora_slot() -> u16 {
    let name = channel_name();
    with_state(|state| oximesh_mesh::region::slot_fingerprint(&state.config.lora, &name))
}

/// A known node was heard over our radio, in a packet that otherwise
/// changes nothing about it (C++ `noteRfHear`).
pub fn note_rf_hear(num: u32) {
    let slot = lora_slot();
    let changed = critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        let Some(record) = nodes.get_mut(oximesh_mesh::NodeNum::from_u32(num)) else {
            return false;
        };
        record.heard_slot.replace(slot) != Some(slot)
    });
    if changed {
        mark_nodes_dirty();
    }
}

/// The packet was received intact before (C++ `wasSeenRecently(p,
/// false)`): a read-only lookup, so opaque traffic never enters the history.
pub fn history_contains(from: u32, id: u32) -> bool {
    critical_section::with(|cs| HISTORY.borrow(cs).borrow().contains(from, id))
}

/// Our queued relay was cancelled.
pub fn history_forget_our_relay(from: u32, id: u32) {
    let our_byte = our_byte();
    critical_section::with(|cs| {
        HISTORY
            .borrow(cs)
            .borrow_mut()
            .forget_relayer(from, id, our_byte)
    });
}

/// `checkRelayers` for the original `(from, id)` of an ACK relayed by `relayer`.
pub fn history_relayers(from: u32, id: u32, relayer: u8) -> oximesh_mesh::relay::RelayerCheck {
    let our_byte = our_byte();
    critical_section::with(|cs| {
        HISTORY
            .borrow(cs)
            .borrow()
            .relayers(from, id, relayer, our_byte)
    })
}

/// RAM-only health of learned next hops.
static ROUTE_HEALTH: Mutex<RefCell<RouteHealth<32>>> = Mutex::new(RefCell::new(RouteHealth::new()));

/// Path queued for a `DeleteFile` request.
static DELETE_FILE: Mutex<RefCell<String<201>>> = Mutex::new(RefCell::new(String::new()));

/// Queues one file path for deletion by the storage task.
pub fn set_pending_delete_file(path: &str) {
    let mut stored = String::new();
    for character in path.chars().take(200) {
        let _ = stored.push(character);
    }
    critical_section::with(|cs| *DELETE_FILE.borrow(cs).borrow_mut() = stored);
}

/// Takes the queued delete path.
pub fn take_pending_delete_file() -> String<201> {
    critical_section::with(|cs| core::mem::take(&mut *DELETE_FILE.borrow(cs).borrow_mut()))
}

/// Current phone-visible UI configuration.
pub fn device_ui_config() -> DeviceUIConfig {
    with_state(|state| state.ui_config.clone())
}

/// Replaces the phone-visible UI configuration.
pub fn set_device_ui_config(config: DeviceUIConfig) {
    with_state_mut(|state| state.ui_config = config);
}

/// The screen brightness, `DeviceUIConfig.screen_brightness` (1..=255; 0,
/// unset, is C++'s OLED default of 255).
pub fn screen_brightness() -> u8 {
    with_state(|state| match state.ui_config.screen_brightness {
        0 => 255,
        level => level,
    })
}

/// Sets and saves the screen brightness; the display applies it at once.
pub fn set_screen_brightness(level: u8) {
    with_state_mut(|state| state.ui_config.screen_brightness = level);
    request_save(SaveRequest::UiConfig);
}

/// Canned-message module text.
pub fn canned_messages() -> String<201> {
    with_state(|state| state.canned_messages.clone())
}

/// Whether a canned message rings the bell of who gets it.
#[cfg(feature = "module-canned-message")]
pub fn canned_message_bell() -> bool {
    with_state(|state| {
        let config = state.module_config.canned_message();
        config.is_some_and(|config| config.send_bell)
    })
}

/// Replaces the canned-message module text.
pub fn set_canned_messages(text: String<201>) {
    with_state_mut(|state| state.canned_messages = text);
}

/// External-notification RTTTL ringtone.
pub fn ringtone() -> String<231> {
    with_state(|state| state.ringtone.clone())
}

/// Replaces the external-notification ringtone.
pub fn set_ringtone(text: String<231>) {
    with_state_mut(|state| state.ringtone = text);
    sync_buzzer();
}

/// C++ `isMutedForPacket`: a DM to us is muted when its sender is; anything
/// else when its channel is.
pub fn muted_for_packet(from: u32, to_us: bool, channel: usize) -> bool {
    if to_us {
        return critical_section::with(|cs| {
            NODES
                .borrow(cs)
                .borrow()
                .get(oximesh_mesh::NodeNum::from_u32(from))
                .is_some_and(|record| record.is_muted)
        });
    }
    with_state(|state| {
        state
            .channels
            .channels
            .get(channel)
            .and_then(|channel| channel.settings())
            .and_then(|settings| settings.module_settings())
            .is_some_and(|module| module.is_muted)
    })
}

/// Hands the buzzer mode and ringtone to the notification module (boot,
/// and whenever either changes).
fn sync_buzzer() {
    let (mode, ringtone) = with_state(|state| {
        (
            state
                .config
                .device()
                .map(|device| device.buzzer_mode)
                .unwrap_or_default(),
            state.ringtone.clone(),
        )
    });
    oximesh_module::configure_buzzer(mode, ringtone.as_str());
}

/// The settings filesystem's bytes in use and in total, as the storage task
/// last measured them (0, 0 before it has).
static STORAGE_USED: AtomicU32 = AtomicU32::new(0);
static STORAGE_TOTAL: AtomicU32 = AtomicU32::new(0);

/// The file list the handshake sends (C++ `getFiles("/", 3, 64)`): path and
/// size, as the storage task last saw them. Up to 32 files with paths of up
/// to 63 bytes (longer ones are left out rather than cut).
#[cfg(feature = "xmodem")]
static MANIFEST: Mutex<RefCell<heapless::Vec<(String<63>, u32), 32>>> =
    Mutex::new(RefCell::new(heapless::Vec::new()));

/// The `index`th file of the handshake's list.
#[cfg(feature = "xmodem")]
pub fn manifest_entry(index: usize) -> Option<(String<63>, u32)> {
    critical_section::with(|cs| MANIFEST.borrow(cs).borrow().get(index).cloned())
}

/// The storage task measures the filesystem (boot, after each save), and
/// with XModem lists its files for the handshake.
pub fn note_storage_usage(files: &mut dyn oximesh_store::lfs::Files) {
    let (used, total) = files.usage();
    STORAGE_USED.store(used, Ordering::Relaxed);
    STORAGE_TOTAL.store(total, Ordering::Relaxed);
    #[cfg(feature = "xmodem")]
    {
        let mut list = heapless::Vec::<(String<63>, u32), 32>::new();
        files.visit(&mut |path, size| {
            if let Ok(path) = String::try_from(path) {
                let _ = list.push((path, size));
            }
        });
        critical_section::with(|cs| *MANIFEST.borrow(cs).borrow_mut() = list);
    }
}

/// Bytes in use and in total on the settings filesystem.
pub fn storage_usage() -> (u32, u32) {
    (
        STORAGE_USED.load(Ordering::Relaxed),
        STORAGE_TOTAL.load(Ordering::Relaxed),
    )
}

/// Toggles the muted flag on one node.
pub fn toggle_node_muted(num: u32) -> bool {
    let mut muted = false;
    let changed = critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        if let Some(record) = nodes.get_mut(oximesh_mesh::NodeNum::from_u32(num)) {
            record.is_muted = !record.is_muted;
            muted = record.is_muted;
            true
        } else {
            false
        }
    });
    if changed {
        mark_nodes_dirty();
    }
    changed
}

/// Commands for the radio owner.
pub static RADIO_COMMANDS: Channel<CriticalSectionRawMutex, RadioCommand, 4> = Channel::new();

/// Save requests for the storage owner: room for one of each kind, and a
/// kind already waiting is not queued again (see [`request_save`]), so a
/// request is never dropped. Take them with [`next_save`].
static SAVE_REQUESTS: Channel<CriticalSectionRawMutex, SaveRequest, 32> = Channel::new();

/// One bit per [`SaveRequest`] kind waiting in [`SAVE_REQUESTS`].
static SAVES_QUEUED: AtomicU32 = AtomicU32::new(0);

// Every kind needs its own bit.
const _: () = assert!((SaveRequest::OxiBackup as u32) < 32);

fn save_bit(request: SaveRequest) -> u32 {
    1 << (request as u32)
}

/// The next save request, for the storage task. Its kind can be queued again
/// from here on: a change made from now on is saved by another request.
pub async fn next_save() -> SaveRequest {
    let request = SAVE_REQUESTS.receive().await;
    SAVES_QUEUED.fetch_and(!save_bit(request), Ordering::Relaxed);
    request
}

/// Queues `request` unless the same kind is already waiting (the waiting one
/// saves the newest state when it runs). False only if the queue was full,
/// which its size rules out.
fn queue_save(request: SaveRequest) -> bool {
    let bit = save_bit(request);
    if SAVES_QUEUED.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
        return true;
    }
    SAVES_PENDING.fetch_add(1, Ordering::Relaxed);
    if SAVE_REQUESTS.try_send(request).is_err() {
        SAVES_QUEUED.fetch_and(!bit, Ordering::Relaxed);
        save_done();
        log(core::format_args!(
            "storage: save queue full, {request:?} lost"
        ));
        return false;
    }
    true
}

/// Packets and logs to deliver to the serial phone task.
pub static PHONE_EVENTS: Channel<CriticalSectionRawMutex, PhoneEvent, 8> = Channel::new();

/// Packets and logs to deliver to the BLE phone task.
#[cfg(feature = "ble")]
pub static BLE_EVENTS: Channel<CriticalSectionRawMutex, PhoneEvent, 8> = Channel::new();

/// Packets and logs to deliver to the WiFi phone task.
#[cfg(feature = "wifi")]
pub static WIFI_EVENTS: Channel<CriticalSectionRawMutex, PhoneEvent, 8> = Channel::new();

/// WiFi link/configuration status, consumed by the boot sequence before BLE.
#[cfg(feature = "wifi")]
pub static WIFI_READY: Channel<CriticalSectionRawMutex, bool, 1> = Channel::new();

struct RuntimeState {
    node_num: u32,
    owner: User,
    config: LocalConfig,
    channels: ChannelFile,
    channel_table: ChannelTable,
    device: DeviceState,
    module_config: LocalModuleConfig,
    ui_config: DeviceUIConfig,
    canned_messages: String<201>,
    ringtone: String<231>,
}

/// One runtime-state slot.
///
/// `Empty` is discriminant zero so the static starts in `.bss`; the fallback
/// state is materialised on first access or by [`init`].
#[allow(clippy::large_enum_variant)]
#[repr(u8)]
enum RuntimeSlot {
    Empty,
    Occupied(RuntimeState),
}

static STATE: Mutex<RefCell<RuntimeSlot>> = Mutex::new(RefCell::new(RuntimeSlot::Empty));

/// The slot holding the state built from `loaded`, as one value: wrapping a
/// returned `RuntimeState` made a second 6 KB copy on the boot stack
/// (`state::init` had a 12 KB frame, the deepest point of an ESP32's boot,
/// 2026-12-03).
#[inline(never)]
fn occupied_slot(loaded: &Loaded, identity: Option<PkiIdentity>) -> RuntimeSlot {
    RuntimeSlot::Occupied(RuntimeState::from_loaded(loaded, identity))
}

impl RuntimeState {
    fn from_loaded(loaded: &Loaded, identity: Option<PkiIdentity>) -> Self {
        let mut owner = loaded
            .device
            .owner()
            .cloned()
            .unwrap_or_else(|| default_user(HardwareModel::HeltecV3));
        let node_num = identity
            .as_ref()
            .map(PkiIdentity::node_num)
            .or_else(|| {
                loaded
                    .device
                    .my_node()
                    .map(|info| info.my_node_num)
                    .filter(|num| *num != 0)
            })
            .unwrap_or(DEFAULT_NODE_NUM);
        if let Some(identity) = &identity {
            let _ = owner.set_public_key(
                heapless::Vec::from_slice(identity.public_key()).expect("key fits"),
            );
        }
        let unnamed = unnamed_channel_name(&loaded.config.lora);
        let mut channels = loaded.channels.clone();
        oximesh_mesh::normalize_channels(&mut channels);
        let channel_table = ChannelTable::from_file(&channels, unnamed).unwrap_or_else(|_| {
            ChannelTable::from_file(&default_channels(), unnamed)
                .expect("default channel table is valid")
        });

        Self {
            node_num,
            owner,
            config: loaded.config.clone(),
            channels,
            channel_table,
            device: loaded.device.clone(),
            module_config: loaded.module_config.clone(),
            ui_config: loaded.ui_config.clone(),
            canned_messages: loaded.canned_messages.clone(),
            ringtone: loaded.ringtone.clone(),
        }
    }

    fn fallback() -> Self {
        let loaded = Loaded {
            config: default_config(false),
            config_invalid: false,
            channels: default_channels(),
            device: default_device_state(HardwareModel::HeltecV3, DEFAULT_NODE_NUM),
            module_config: default_module_config(),
            ui_config: crate::defaults::default_ui_config(),
            canned_messages: String::new(),
            ringtone: String::new(),
        };
        let identity = identity_from_config(&loaded.config);
        Self::from_loaded(&loaded, identity)
    }

    fn channel(&self) -> ChannelEntry {
        self.channel_table
            .primary()
            .cloned()
            .unwrap_or_else(default_channel_entry)
    }
}

fn default_channel_entry() -> ChannelEntry {
    ChannelEntry {
        index: 0,
        role: oximesh_proto::meshtastic::Channel_::Role::Primary,
        settings: {
            let mut settings = oximesh_proto::meshtastic::ChannelSettings::default();
            // C++ initDefaultChannel: no name, the default key.
            let _ =
                settings.set_psk(heapless::Vec::from_slice(DEFAULT_CHANNEL_PSK).expect("PSK fits"));
            settings
        },
        hash: channel_hash(DEFAULT_CHANNEL_NAME, DEFAULT_CHANNEL_PSK, false)
            .expect("default channel hash"),
        key: expand_psk(DEFAULT_CHANNEL_PSK).expect("default PSK"),
    }
}

/// Fills an empty state slot with the fallback state.
///
/// Kept out of line on purpose. `with_state*` are generic and inlined into
/// every getter; when the fallback was built inline, each caller's stack frame
/// reserved room for a whole `RuntimeState` temporary plus the slot it moves
/// into (~12 KB on ESP32-S3), even though the branch never runs after `init`.
/// Those frames nested (phone → admin → setter → getter) and overflowed the
/// 52 KB ESP32-S3 main stack when the Android app sent admin requests. Here
/// the big temporary lives only in this function's frame, which runs at most
/// once.
#[cold]
#[inline(never)]
fn fill_empty_slot(slot: &mut RuntimeSlot) {
    if matches!(slot, RuntimeSlot::Empty) {
        *slot = RuntimeSlot::Occupied(RuntimeState::fallback());
    }
}

fn with_state<R>(f: impl FnOnce(&RuntimeState) -> R) -> R {
    critical_section::with(|cs| {
        let mut slot = STATE.borrow(cs).borrow_mut();
        if matches!(&*slot, RuntimeSlot::Empty) {
            fill_empty_slot(&mut slot);
        }
        match &*slot {
            RuntimeSlot::Occupied(state) => f(state),
            RuntimeSlot::Empty => unreachable!("state was just initialised"),
        }
    })
}

fn with_state_mut<R>(f: impl FnOnce(&mut RuntimeState) -> R) -> R {
    critical_section::with(|cs| {
        let mut slot = STATE.borrow(cs).borrow_mut();
        if matches!(&*slot, RuntimeSlot::Empty) {
            fill_empty_slot(&mut slot);
        }
        match &mut *slot {
            RuntimeSlot::Occupied(state) => f(state),
            RuntimeSlot::Empty => unreachable!("state was just initialised"),
        }
    })
}

/// Installs the state loaded from `/prefs`.
pub fn init(loaded: &Loaded) {
    init_with_identity(loaded, identity_for(&loaded.config));
}

/// The PKI identity `config` holds (its key derived; elliptic-curve work
/// that needs a deep stack). Boot calls it before [`init_with_identity`]
/// so that the derivation does not run under the state's frames (an ESP32's
/// boot was deepest there, 2026-12-03).
#[inline(never)]
pub fn identity_for(config: &LocalConfig) -> Option<PkiIdentity> {
    identity_from_config(config)
}

/// [`init`] with the identity already derived from `loaded.config`. Out of
/// line, so that its locals do not sit in the boot frame that calls it.
#[inline(never)]
pub fn init_with_identity(loaded: &Loaded, identity: Option<PkiIdentity>) {
    attach_internal_slots();
    // Stored straight into the slot: a named local first made a second 6 KiB
    // copy of the state on the stack.
    critical_section::with(|cs| {
        *STATE.borrow(cs).borrow_mut() = occupied_slot(loaded, identity);
    });
    // The GPS starts in the saved gps_mode (C++ GPS::runOnce at boot).
    let on = with_state_mut(|state| gps_mode_on(&mut state.config));
    with_state(|state| sync_lna(&state.config.lora));
    GPS_ON.store(on, Ordering::Relaxed);
    GPS_POWER_CHANGED.signal(());
}

/// Loads `/prefs/nodes.proto` bit by bit into the node table (after
/// [`init`], which knows our number): one record decoded on the stack at a
/// time, never the whole file or a full `NodeDatabase`. A file that does not
/// decode leaves the table empty, as the defaults would. The records loaded.
pub fn load_nodes<R: micropb::PbRead>(
    decoder: &mut micropb::PbDecoder<R>,
    len: usize,
) -> Result<usize, micropb::DecodeError<R::Error>> {
    let result = load_node_records(decoder, len);
    match result {
        Err(_) => critical_section::with(|cs| NODES.borrow(cs).borrow_mut().clear()),
        // C++ NodeDB::cleanupMeshDB right after loadFromDisk: nodes that never
        // sent their user info go (favourites and ignored ones stay).
        Ok(loaded) => {
            let purged =
                critical_section::with(|cs| NODES.borrow(cs).borrow_mut().purge_nameless());
            if purged > 0 {
                log(format_args!("nodedb: purged {purged} nameless nodes"));
                return Ok(loaded - purged);
            }
        }
    }
    result
}

fn load_node_records<R: micropb::PbRead>(
    decoder: &mut micropb::PbDecoder<R>,
    len: usize,
) -> Result<usize, micropb::DecodeError<R::Error>> {
    use micropb::MessageDecode as _;
    let now = oximesh_time::Millis::from_millis(now_ms());
    let ours = our_num();
    let mut loaded = 0;
    while decoder.bytes_read() < len {
        let tag = decoder.decode_tag()?;
        match tag.field_num() {
            2 => {
                let mut lite = oximesh_proto::meshtastic::NodeInfoLite::default();
                lite.decode_len_delimited(decoder)?;
                if lite.num != 0 && lite.num != ours {
                    critical_section::with(|cs| {
                        NODES
                            .borrow(cs)
                            .borrow_mut()
                            .upsert(oximesh_mesh::NodeRecord::from_lite(&lite), now)
                    });
                    loaded += 1;
                }
            }
            3 => {
                let mut entry = NodePositionEntry::default();
                entry.decode_len_delimited(decoder)?;
                if entry.num == ours {
                    if state_is_fixed_position() {
                        set_last_position(position_from_lite(&entry.position));
                    }
                } else {
                    load_satellite(entry.num, |nodes, num, now| {
                        nodes.set_position(num, entry.position, now)
                    });
                }
            }
            #[cfg(not(feature = "no-metric-satellites"))]
            4 => {
                let mut entry = NodeTelemetryEntry::default();
                entry.decode_len_delimited(decoder)?;
                load_satellite(entry.num, |nodes, num, now| {
                    nodes.set_device_metrics(num, entry.device_metrics, now)
                });
            }
            #[cfg(not(feature = "no-metric-satellites"))]
            6 => {
                let mut entry = NodeEnvironmentEntry::default();
                entry.decode_len_delimited(decoder)?;
                load_satellite(entry.num, |nodes, num, now| {
                    nodes.set_environment(num, entry.environment_metrics, now)
                });
            }
            #[cfg(feature = "module-status-message-rx")]
            5 => {
                let mut entry = NodeStatusEntry::default();
                entry.decode_len_delimited(decoder)?;
                load_satellite(entry.num, |nodes, num, now| {
                    nodes.set_status(num, entry.status, now)
                });
            }
            // The version (1), and the lists this build does not keep.
            _ => decoder.skip_wire_value(tag.wire_type())?,
        }
    }
    Ok(loaded)
}

/// Stores a satellite entry read from `nodes.proto` for a node already
/// loaded; entries of other nodes, and lists the board keeps off, are dropped
/// (C++ trims orphans and over-cap entries the same way).
fn load_satellite(
    num: u32,
    store: impl FnOnce(&mut NodeTable, oximesh_mesh::NodeNum, oximesh_time::Millis),
) {
    let num = oximesh_mesh::NodeNum::from_u32(num);
    let now = oximesh_time::Millis::from_millis(now_ms());
    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        if nodes.get(num).is_some() {
            store(&mut nodes, num, now);
        }
    });
}

/// Marks the NodeDB dirty so the periodic saver writes `nodes.proto`.
pub fn mark_nodes_dirty() {
    NODES_DIRTY.store(true, Ordering::Relaxed);
}

fn update_node(num: u32, update: impl FnOnce(&mut oximesh_mesh::NodeRecord)) -> bool {
    let changed = critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        if let Some(record) = nodes.get_mut(oximesh_mesh::NodeNum::from_u32(num)) {
            update(record);
            true
        } else {
            false
        }
    });
    if changed {
        mark_nodes_dirty();
    }
    changed
}

/// Marks a node as an operator favorite.
pub fn set_node_favorite(num: u32, favorite: bool) -> bool {
    update_node(num, |record| record.is_favorite = favorite)
}

/// Marks a node as ignored.
pub fn set_node_ignored(num: u32, ignored: bool) -> bool {
    update_node(num, |record| record.is_ignored = ignored)
}

/// Toggles the muted state for a node.
pub fn set_node_muted(num: u32, muted: bool) -> bool {
    update_node(num, |record| record.is_muted = muted)
}

/// Sets or clears a favourite, ignored or verified flag for the phone API.
/// Like C++ `setProtectedFlag`, a newly protected node is refused once
/// `MAX_PROTECTED` are; the refusal is logged. The Nexus console sets flags
/// without this limit, as C++ does.
pub fn protect_node(num: u32, protection: oximesh_mesh::Protection, on: bool) -> bool {
    let applied = critical_section::with(|cs| {
        NODES.borrow(cs).borrow_mut().set_protection(
            oximesh_mesh::NodeNum::from_u32(num),
            protection,
            on,
        )
    });
    match applied {
        Some(true) => mark_nodes_dirty(),
        Some(false) => log_protected_limit(num, protection),
        None => {}
    }
    applied == Some(true)
}

/// The owner accepted `num`'s key in a key verification; `key` is the one
/// it brought when we had none.
#[cfg(feature = "module-key-verification")]
pub fn commit_verified_key(num: u32, key: Option<[u8; 32]>) -> bool {
    if let Some(key) = key {
        ensure_node(num);
        critical_section::with(|cs| {
            let mut nodes = NODES.borrow(cs).borrow_mut();
            if let Some(record) = nodes.get_mut(oximesh_mesh::NodeNum::from_u32(num)) {
                if record.user.public_key.len() != 32 {
                    record.user.public_key = heapless::Vec::from_slice(&key).unwrap_or_default();
                }
            }
        });
        mark_nodes_dirty();
    }
    protect_node(num, oximesh_mesh::Protection::Verified, true)
}

/// The serial module's config.
#[cfg(feature = "module-serial")]
pub fn serial_config() -> Option<oximesh_proto::meshtastic::ModuleConfig_::SerialConfig> {
    with_state(|state| state.module_config.serial().cloned())
}

/// The short name of a node, when it has told us.
#[cfg(feature = "module-serial")]
pub fn node_short_name(num: u32) -> Option<String<8>> {
    critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        let name = &nodes
            .get(oximesh_mesh::NodeNum::from_u32(num))?
            .user
            .short_name;
        if name.is_empty() {
            return None;
        }
        String::try_from(name.as_str()).ok()
    })
}

/// The name and place of the node with position number `index`; an empty
/// name when it has not told us.
#[cfg(feature = "module-serial")]
pub fn located_node(index: usize) -> Option<(String<40>, i32, i32)> {
    let (num, latitude, longitude) = critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        let place = nodes.positions().iter().nth(index);
        place.map(|(num, position)| (num.as_u32(), position.latitude_i, position.longitude_i))
    })?;
    Some((node_long_name(num).unwrap_or_default(), latitude, longitude))
}

/// The name of a node, when it has told us.
#[cfg(any(feature = "module-key-verification", feature = "module-serial"))]
pub fn node_long_name(num: u32) -> Option<String<40>> {
    critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        let name = &nodes
            .get(oximesh_mesh::NodeNum::from_u32(num))?
            .user
            .long_name;
        if name.is_empty() {
            return None;
        }
        String::try_from(name.as_str()).ok()
    })
}

fn log_protected_limit(num: u32, protection: oximesh_mesh::Protection) {
    let mut line = String::<64>::new();
    let _ = write!(
        line,
        "Can't {} 0x{num:08x}: protected-node limit ({}) reached",
        protection.verb(),
        critical_section::with(|cs| NODES.borrow(cs).borrow().max_protected())
    );
    queue_log(&line);
}

/// Adds an empty NodeDB entry for `num` unless it has one (C++
/// `getOrCreateMeshNode`).
pub fn ensure_node(num: u32) {
    let now = oximesh_time::Millis::from_millis(now_ms());
    let node = oximesh_mesh::NodeNum::from_u32(num);
    critical_section::with(|cs| {
        NODES.borrow(cs).borrow_mut().ensure(node, now);
    });
}

/// True when packets from `node` are dropped before routing, as the C++
/// router does: ignored in the NodeDB, or listed in `lora.ignore_incoming`.
pub fn is_vanilla_ignored(node: u32) -> bool {
    let listed = with_state(|state| state.config.lora.ignore_incoming.contains(&node));
    listed
        || critical_section::with(|cs| {
            NODES
                .borrow(cs)
                .borrow()
                .get(oximesh_mesh::NodeNum::from_u32(node))
                .is_some_and(|record| record.is_ignored)
        })
}

/// Removes one peer from the NodeDB.
pub fn remove_node(num: u32) -> bool {
    let removed = critical_section::with(|cs| {
        NODES
            .borrow(cs)
            .borrow_mut()
            .remove(oximesh_mesh::NodeNum::from_u32(num))
            .is_some()
    });
    if removed {
        mark_nodes_dirty();
    }
    removed
}

/// Clears every peer, keeping our own identity outside the table.
pub fn clear_node_db() {
    critical_section::with(|cs| {
        // In place: assigning `NodeTable::new()` put a ~45 KB temporary on
        // the stack, and that frame was inlined into `admin::handle`.
        NODES.borrow(cs).borrow_mut().clear();
    });
    mark_nodes_dirty();
}

/// Adds or updates a contact supplied by the admin API (C++
/// `NodeDB::addFromContact`).
///
/// A contact never erases a key we already hold. An ignored contact loses its
/// favourite flag and satellite data. Any other contact becomes a favourite so
/// it is not evicted first; on `CLIENT_BASE`, or when the protected limit
/// refuses that, it is stamped as heard now instead.
pub fn upsert_contact(num: u32, user: User, ignored: bool, verified: bool) {
    use oximesh_mesh::Protection;

    let now = oximesh_time::Millis::from_millis(now_ms());
    let client_base =
        our_user().role == oximesh_proto::meshtastic::Config_::DeviceConfig_::Role::ClientBase;
    let node = oximesh_mesh::NodeNum::from_u32(num);
    let mut refused = heapless::Vec::<Protection, 2>::new();
    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        let record = nodes.ensure(node, now);
        let stored_key = record.user.public_key.clone();
        record.user = user;
        if stored_key.len() == 32 && record.user.public_key.len() != 32 {
            record.user.public_key = stored_key;
        }

        let mut protect = |nodes: &mut oximesh_mesh::NodeTable, protection| {
            let applied = nodes.set_protection(node, protection, true) == Some(true);
            if !applied {
                let _ = refused.push(protection);
            }
            applied
        };
        if ignored {
            protect(&mut nodes, Protection::Ignored);
            nodes.set_protection(node, Protection::Favorite, false);
            nodes.erase_satellites(node);
            return;
        }
        if client_base || !protect(&mut nodes, Protection::Favorite) {
            if let Some(record) = nodes.get_mut(node) {
                record.last_heard = Some(now);
                record.last_heard_epoch = epoch_now().or(record.last_heard_epoch);
            }
        }
        if verified {
            protect(&mut nodes, Protection::Verified);
        }
    });
    for protection in refused {
        log_protected_limit(num, protection);
    }
    mark_nodes_dirty();
}

/// Stores a fixed position and enables `position.fixed_position`.
pub fn set_fixed_position(position: Position) {
    set_last_position(position);
    let mut config = config();
    if config.position().is_none() {
        config.set_position(Default::default());
    }
    if let Some(entry) = config.mut_position() {
        entry.set_fixed_position(true);
    }
    set_config(config);
    request_save(SaveRequest::Config);
    mark_nodes_dirty();
}

/// Clears the fixed-position flag and the stored local fix.
pub fn clear_fixed_position() {
    let mut config = config();
    if config.position().is_none() {
        config.set_position(Default::default());
    }
    if let Some(entry) = config.mut_position() {
        entry.set_fixed_position(false);
    }
    set_config(config);
    critical_section::with(|cs| {
        *LAST_POSITION.borrow(cs).borrow_mut() = None;
    });
    request_save(SaveRequest::Config);
    mark_nodes_dirty();
}

pub(crate) fn state_is_fixed_position() -> bool {
    config()
        .position()
        .is_some_and(|position| position.fixed_position)
}

fn position_to_lite(position: &Position) -> oximesh_proto::meshtastic::PositionLite {
    let mut lite = oximesh_proto::meshtastic::PositionLite::default();
    lite.set_latitude_i(position.latitude_i)
        .set_longitude_i(position.longitude_i)
        .set_altitude(crate::position::lite_altitude(position))
        .set_time(position.time)
        .set_location_source(*position.location_source())
        .set_precision_bits(*position.precision_bits());
    lite
}

fn position_from_lite(lite: &oximesh_proto::meshtastic::PositionLite) -> Position {
    let mut position = Position::default();
    position
        .set_latitude_i(lite.latitude_i)
        .set_longitude_i(lite.longitude_i)
        .set_time(lite.time)
        .set_location_source(lite.location_source)
        .set_precision_bits(lite.precision_bits);
    if lite.altitude != 0 {
        position.set_altitude(lite.altitude);
    }
    position
}

/// Stores a peer position from a received packet.
pub fn set_node_position(num: u32, position: oximesh_proto::meshtastic::PositionLite) -> bool {
    update_satellite(num, |nodes, num, now| {
        nodes.set_position(num, position, now)
    })
}

/// Stores peer device metrics from a received packet.
pub fn set_node_metrics(num: u32, metrics: oximesh_proto::meshtastic::DeviceMetrics) -> bool {
    update_satellite(num, |nodes, num, now| {
        nodes.set_device_metrics(num, metrics, now)
    })
}

/// Stores peer environment metrics from a received packet.
pub fn set_node_environment(
    num: u32,
    metrics: oximesh_proto::meshtastic::EnvironmentMetrics,
) -> bool {
    update_satellite(num, |nodes, num, now| {
        nodes.set_environment(num, metrics, now)
    })
}

/// Stores a satellite entry (position, device or environment metrics) for a
/// known node and marks the NodeDB dirty; false for an unknown node. A list
/// the board keeps switched off stores nothing.
fn update_satellite(
    num: u32,
    store: impl FnOnce(&mut NodeTable, oximesh_mesh::NodeNum, oximesh_time::Millis),
) -> bool {
    let num = oximesh_mesh::NodeNum::from_u32(num);
    let now = oximesh_time::Millis::from_millis(now_ms());
    let known = critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        let known = nodes.get(num).is_some();
        if known {
            store(&mut nodes, num, now);
        }
        known
    });
    if known {
        mark_nodes_dirty();
    }
    known
}

/// Records whether a peer packet carried a valid XEdDSA signature.
pub fn set_node_signed(num: u32, signed: bool) -> bool {
    update_node(num, |record| record.has_xeddsa_signed = signed)
}

/// The NodeDB encoded straight from the live table, one record copied out at
/// a time, without a snapshot of the whole file (a 29 KB one no longer found
/// a free block on the V3 with Wi-Fi and OxiCore on). Every node and every
/// satellite entry the table holds is written: the lists' sizes are the
/// board's C++ caps.
pub struct LiveNodes;

/// No cap of its own: the table and its satellite lists bound the file.
const LIVE_ALL: usize = usize::MAX;

impl LiveNodes {
    fn nth<T>(index: usize, f: impl FnOnce(&NodeTable, usize) -> Option<T>) -> Option<T> {
        critical_section::with(|cs| f(&NODES.borrow(cs).borrow(), index))
    }

    /// Item `index` of a repeated field: `None` past the end, `Some(None)`
    /// for a node without one.
    fn position(index: usize) -> Option<Option<NodePositionEntry>> {
        let (entry, held) = Self::nth(index, |nodes, index| {
            let entry = nodes.positions().iter().nth(index).map(|(num, position)| {
                let mut entry = NodePositionEntry::default();
                entry.set_num(num.as_u32()).set_position(*position);
                entry
            });
            Some((entry, nodes.positions().len()))
        })?;
        if entry.is_some() {
            return Some(entry);
        }
        // Our own fixed position follows the peers' (kept apart from the
        // list, so it survives on boards that keep no peer positions).
        if index == held && state_is_fixed_position() {
            return Some(last_position().map(|position| {
                let mut entry = NodePositionEntry::default();
                entry
                    .set_num(our_num())
                    .set_position(position_to_lite(&position));
                entry
            }));
        }
        None
    }

    #[cfg(not(feature = "no-metric-satellites"))]
    fn telemetry(index: usize) -> Option<Option<NodeTelemetryEntry>> {
        Self::nth(index, |nodes, index| {
            nodes.telemetry().iter().nth(index).map(|(num, metrics)| {
                let mut entry = NodeTelemetryEntry::default();
                entry.set_num(num.as_u32()).set_device_metrics(*metrics);
                Some(entry)
            })
        })
    }

    #[cfg(not(feature = "no-metric-satellites"))]
    fn environment(index: usize) -> Option<Option<NodeEnvironmentEntry>> {
        Self::nth(index, |nodes, index| {
            nodes.environment().nth(index).map(|(num, metrics)| {
                let mut entry = NodeEnvironmentEntry::default();
                entry
                    .set_num(num.as_u32())
                    .set_environment_metrics(metrics.clone());
                Some(entry)
            })
        })
    }

    #[cfg(feature = "module-status-message-rx")]
    fn status(index: usize) -> Option<Option<NodeStatusEntry>> {
        Self::nth(index, |nodes, index| {
            nodes.statuses().iter().nth(index).map(|(num, status)| {
                let mut entry = NodeStatusEntry::default();
                entry.set_num(num.as_u32()).set_status(status.clone());
                Some(entry)
            })
        })
    }

    fn lite(index: usize) -> Option<Option<oximesh_proto::meshtastic::NodeInfoLite>> {
        Self::nth(index, |nodes, index| {
            nodes.iter().nth(index).map(|record| Some(record.to_lite()))
        })
    }
}

/// Item `index` of a repeated field: `None` past the end, `Some(None)` to
/// skip (a node without that entry).
type Get<T> = fn(usize) -> Option<Option<T>>;

fn live_items<T>(limit: usize, get: Get<T>, mut each: impl FnMut(T) -> bool) {
    let (mut index, mut taken) = (0, 0);
    while taken < limit {
        match get(index) {
            None => break,
            Some(None) => {}
            Some(Some(item)) => {
                if !each(item) {
                    break;
                }
                taken += 1;
            }
        }
        index += 1;
    }
}

fn encode_live<W: micropb::PbWrite, T: micropb::MessageEncode>(
    encoder: &mut micropb::PbEncoder<W>,
    tag: u32,
    limit: usize,
    get: Get<T>,
) -> Result<(), W::Error> {
    let mut result = Ok(());
    live_items(limit, get, |item| {
        result = encoder
            .encode_varint32(tag)
            .and_then(|()| item.encode_len_delimited(encoder));
        result.is_ok()
    });
    result
}

fn size_live<T: micropb::MessageEncode>(limit: usize, get: Get<T>) -> usize {
    let mut size = 0;
    live_items(limit, get, |item| {
        size += 1 + micropb::size::sizeof_len_record(item.compute_size());
        true
    });
    size
}

impl micropb::MessageEncode for LiveNodes {
    const MAX_SIZE: Result<usize, &'static str> = Err("live node table");

    fn encode<W: micropb::PbWrite>(
        &self,
        encoder: &mut micropb::PbEncoder<W>,
    ) -> Result<(), W::Error> {
        let version = default_node_version();
        if version != 0 {
            encoder.encode_varint32(8)?;
            encoder.encode_varint32(version)?;
        }
        encode_live(encoder, 18, LIVE_ALL, LiveNodes::lite)?;
        encode_live(encoder, 26, LIVE_ALL, LiveNodes::position)?;
        #[cfg(not(feature = "no-metric-satellites"))]
        {
            encode_live(encoder, 34, LIVE_ALL, LiveNodes::telemetry)?;
            encode_live(encoder, 50, LIVE_ALL, LiveNodes::environment)?;
        }
        #[cfg(feature = "module-status-message-rx")]
        encode_live(encoder, 42, LIVE_ALL, LiveNodes::status)?;
        Ok(())
    }

    fn compute_size(&self) -> usize {
        let version = default_node_version();
        let head = if version == 0 {
            0
        } else {
            1 + micropb::size::sizeof_varint32(version)
        };
        let size =
            head + size_live(LIVE_ALL, LiveNodes::lite) + size_live(LIVE_ALL, LiveNodes::position);
        #[cfg(not(feature = "no-metric-satellites"))]
        let size = size
            + size_live(LIVE_ALL, LiveNodes::telemetry)
            + size_live(LIVE_ALL, LiveNodes::environment);
        #[cfg(feature = "module-status-message-rx")]
        let size = size + size_live(LIVE_ALL, LiveNodes::status);
        size
    }
}

fn default_node_version() -> u32 {
    crate::defaults::NODE_DATABASE_VERSION
}

/// How often a changed NodeDB is written to flash (Jenny, 2026-11-30: at
/// most once an hour). Changes only mark it dirty: every write rewrites the
/// whole file on battery-powered nodes whose flash erases 4 KiB pages.
pub const NODES_SAVE_INTERVAL_SECS: u64 = 3_600;

/// Writes the NodeDB at most once an hour, and only when it changed.
#[embassy_executor::task]
pub async fn nodes_save_task() {
    loop {
        embassy_time::Timer::after(embassy_time::Duration::from_secs(NODES_SAVE_INTERVAL_SECS))
            .await;
        flush_nodes_if_dirty();
        #[cfg(feature = "module-waypoint")]
        crate::waypoints::flush_if_dirty();
        #[cfg(feature = "module-message-history")]
        crate::message_history::flush_if_dirty();
    }
}

/// Asks for a NodeDB write if it changed since the last one; true when one
/// was asked for (the hourly save, and before a graceful reboot as C++
/// `onReboot`).
#[inline(never)]
pub fn flush_nodes_if_dirty() -> bool {
    if NODES_DIRTY.swap(false, Ordering::Relaxed) {
        request_save(SaveRequest::Nodes);
        true
    } else {
        false
    }
}

/// Saves asked for and not yet finished by the storage task.
static SAVES_PENDING: AtomicU32 = AtomicU32::new(0);

/// The storage task finished one request.
pub fn save_done() {
    let _ = SAVES_PENDING.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
}

/// True while a save is queued or running.
pub fn saves_pending() -> bool {
    SAVES_PENDING.load(Ordering::Relaxed) > 0
}

/// Our current node number.
pub fn our_num() -> u32 {
    with_state(|state| state.node_num)
}

/// True when `public_key` is this node's own (32 bytes).
pub fn is_our_public_key(public_key: &[u8]) -> bool {
    public_key.len() == 32 && with_state(|state| state.owner.public_key.as_slice() == public_key)
}

/// Set once a remote node was seen advertising our public key (C++
/// `duplicateWarned`): the app is warned only the first time.
static DUPLICATE_KEY_WARNED: AtomicBool = AtomicBool::new(false);

/// C++ `updateUser`: a remote node advertising our own public key. Warns the
/// app once (`DuplicatedPublicKey`); the caller drops the NodeInfo.
pub fn warn_duplicate_public_key(long_name: &str) {
    if DUPLICATE_KEY_WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let mut text = heapless::String::<160>::new();
    let _ = write!(
        text,
        "Remote device {long_name} has advertised your public key. This may indicate a compromised key. You may need to regenerate your public keys."
    );
    notify_phone(
        oximesh_proto::meshtastic::LogRecord_::Level::Warning,
        oximesh_phone::NotificationKind::DuplicatedPublicKey,
        0,
        &text,
    );
}

/// Our current owner record, normalised for the wire.
pub fn our_user() -> User {
    let mut user = with_state(|state| state.owner.clone());
    if user.id.is_empty() {
        let mut id = String::<16>::new();
        let _ = write!(&mut id, "!{:08x}", our_num());
        user.set_id(id);
    }
    if user.short_name.is_empty() {
        user.set_short_name(String::try_from("oxi").expect("short name fits"));
    }
    if user.long_name.is_empty() {
        user.set_long_name(String::try_from("OxiMesh").expect("name fits"));
    }
    if user.hw_model.0 == 0 {
        user.set_hw_model(oximesh_proto::meshtastic::HardwareModel::HeltecV3);
    }
    user
}

/// The active primary channel.
pub fn channel_entry() -> ChannelEntry {
    with_state(RuntimeState::channel)
}

/// Returns the channel currently selected in the UI.
pub fn selected_channel() -> u8 {
    SELECTED_CHANNEL.load(Ordering::Relaxed)
}

/// Selects the next enabled channel.
pub fn select_next_channel() -> u8 {
    let current = selected_channel();
    for offset in 1..=oximesh_mesh::MAX_CHANNELS {
        let index = (usize::from(current) + offset) % oximesh_mesh::MAX_CHANNELS;
        if channel_entry_for_index(index).is_some() {
            SELECTED_CHANNEL.store(index as u8, Ordering::Relaxed);
            return index as u8;
        }
    }
    0
}

/// Selects the previous enabled channel.
pub fn select_previous_channel() -> u8 {
    let current = selected_channel();
    for offset in 1..=oximesh_mesh::MAX_CHANNELS {
        let index = (usize::from(current) + oximesh_mesh::MAX_CHANNELS - offset)
            % oximesh_mesh::MAX_CHANNELS;
        if channel_entry_for_index(index).is_some() {
            SELECTED_CHANNEL.store(index as u8, Ordering::Relaxed);
            return index as u8;
        }
    }
    0
}

/// Set when a waypoint arrived.
#[cfg(feature = "module-waypoint")]
static WAYPOINT_SCREEN_REQUEST: AtomicBool = AtomicBool::new(false);

/// Requests that the display switch to the waypoints tab.
#[cfg(feature = "module-waypoint")]
pub fn request_waypoint_screen() {
    WAYPOINT_SCREEN_REQUEST.store(true, Ordering::Relaxed);
    SCREEN_WAKE.signal(());
}

/// Takes the pending waypoints-tab request.
#[cfg(feature = "module-waypoint")]
pub fn take_waypoint_screen_request() -> bool {
    WAYPOINT_SCREEN_REQUEST.swap(false, Ordering::Relaxed)
}

/// Requests that the display switch to the CHAN tab.
pub fn request_chat_screen() {
    CHAT_SCREEN_REQUEST.store(true, Ordering::Relaxed);
    SCREEN_WAKE.signal(());
}

/// Takes the pending CHAN-tab request.
pub fn take_chat_screen_request() -> bool {
    CHAT_SCREEN_REQUEST.swap(false, Ordering::Relaxed)
}

/// The active primary channel name.
pub fn channel_name() -> String<16> {
    channel_name_for(channel_entry().index)
}

/// C++ `isWellKnownChannel`: no key or a one-byte key, and named after a
/// modem preset.
#[cfg(feature = "module-traffic-management")]
pub fn is_preset_channel(index: usize) -> bool {
    use oximesh_proto::meshtastic::Config_::LoRaConfig_::ModemPreset;
    let Some(entry) = channel_entry_for_index(index) else {
        return false;
    };
    let name = channel_name_for(index);
    entry.settings.psk.len() <= 1
        && name != "Invalid"
        && (0..32).any(|preset| {
            oximesh_mesh::region::modem_preset_name(ModemPreset(preset), true) == name
        })
}

/// Returns the name of one enabled channel slot.
pub fn channel_name_for(index: usize) -> String<16> {
    let entry = channel_entry_for_index(index).unwrap_or_else(channel_entry);
    let mut name = String::new();
    for character in entry.settings.name.chars().take(15) {
        let _ = name.push(character);
    }
    if name.is_empty() {
        // C++ Channels::getName: the modem preset's display name.
        let _ = name.push_str(with_state(|state| unnamed_channel_name(&state.config.lora)));
    }
    name
}

/// The channels C++ never uses PKI on unless asked: `serial` and `gpio`.
pub fn is_plain_channel(index: usize) -> bool {
    let entry = channel_entry_for_index(index).unwrap_or_else(channel_entry);
    let name = entry.settings.name.as_str();
    name.eq_ignore_ascii_case("serial") || name.eq_ignore_ascii_case("gpio")
}

/// The active primary channel key.
pub fn channel_key() -> ChannelKey {
    channel_entry().key
}

/// The active primary channel hash.
pub fn channel_hash_value() -> ChannelHash {
    channel_entry().hash
}

/// Returns an enabled channel by slot index.
pub fn channel_entry_for_index(index: usize) -> Option<ChannelEntry> {
    with_state(|state| state.channel_table.get(index).cloned())
}

/// Returns an enabled channel by its on-air header hash.
pub fn channel_entry_for_hash(hash: ChannelHash) -> Option<ChannelEntry> {
    with_state(|state| state.channel_table.by_hash(hash).cloned())
}

/// Every configured channel whose header hash is `hash`, in slot order (C++
/// `perhapsDecode` tries them all; two channels can share a 1-byte hash).
pub fn channel_entries_for_hash(
    hash: ChannelHash,
) -> heapless::Vec<ChannelEntry, { oximesh_mesh::MAX_CHANNELS }> {
    with_state(|state| {
        let mut found = heapless::Vec::new();
        for index in 0..oximesh_mesh::MAX_CHANNELS {
            if let Some(entry) = state.channel_table.get(index) {
                if entry.hash == hash {
                    let _ = found.push(entry.clone());
                }
            }
        }
        found
    })
}

/// Returns the slot index for an on-air header hash.
pub fn channel_index_for_hash(hash: ChannelHash) -> Option<usize> {
    with_state(|state| state.channel_table.by_hash(hash).map(|entry| entry.index))
}

/// The slot with this header hash and this key: two channels may share a
/// one-byte hash, but not also the key (review M-08).
pub fn channel_index_for(hash: ChannelHash, key: &oximesh_crypto::ChannelKey) -> Option<usize> {
    with_state(|state| {
        (0..oximesh_mesh::MAX_CHANNELS)
            .filter_map(|index| state.channel_table.get(index))
            .find(|entry| entry.hash == hash && entry.key.as_bytes() == key.as_bytes())
            .map(|entry| entry.index)
    })
}

/// Default compile-time Nexus management channel names.
pub const DEFAULT_NEXUS_CHANNEL_1: &str = "Nexus";
/// Second default compile-time Nexus management channel name.
pub const DEFAULT_NEXUS_CHANNEL_2: &str = "Nexus2";

/// Compile-time Nexus channel names.
///
/// `OXIMESH_NEXUS_CHANNEL_1` and `OXIMESH_NEXUS_CHANNEL_2` override the oracle
/// defaults, mirroring `-DNEXUS_TRUSTED_CHANNEL_1/2` in the C++ build. An empty
/// value disables that slot.
pub fn nexus_channel_names() -> [&'static str; 2] {
    [
        option_env!("OXIMESH_NEXUS_CHANNEL_1").unwrap_or(DEFAULT_NEXUS_CHANNEL_1),
        option_env!("OXIMESH_NEXUS_CHANNEL_2").unwrap_or(DEFAULT_NEXUS_CHANNEL_2),
    ]
}

/// True when a channel name matches one of the configured Nexus channels.
pub fn is_nexus_channel_name(name: &str) -> bool {
    matches_channel_name(name, nexus_channel_names())
}

/// True when a channel slot is a Nexus management channel (C++
/// `isNexusChannel`): an enabled slot named as one of the build-time
/// channels or one of the two vault `TRUSTED` slots.
pub fn is_nexus_channel(index: usize) -> bool {
    let Some(entry) = channel_entry_for_index(index) else {
        return false;
    };
    if entry.role == oximesh_proto::meshtastic::Channel_::Role::Disabled {
        return false;
    }
    let name = entry.settings.name.as_str();
    is_nexus_channel_name(name)
        || with_nexus_vault(|vault| {
            (0..2).any(|slot| {
                let (on, trusted) = oximesh_nexus::commands::security::trusted_slot(vault, slot);
                on && name.eq_ignore_ascii_case(&trusted)
            })
        })
}

/// The primary channel's slot.
pub fn primary_channel_index() -> usize {
    with_state(|state| state.channel_table.primary().map_or(0, |entry| entry.index))
}

fn matches_channel_name(name: &str, configured: [&str; 2]) -> bool {
    configured
        .iter()
        .any(|candidate| !candidate.is_empty() && name.eq_ignore_ascii_case(candidate))
}

/// The Nexus vault: loaded from `/nexus.bin` at boot, otherwise the C++
/// defaults. Settings such as the freeze flags live here in RAM; SAVE writes
/// it to `/nexus.bin`.
static NEXUS_VAULT: Mutex<RefCell<Option<NexusVault>>> = Mutex::new(RefCell::new(None));

/// Runs `f` on the vault, creating the C++ defaults on first use.
pub fn with_nexus_vault<R>(f: impl FnOnce(&mut NexusVault) -> R) -> R {
    critical_section::with(|cs| {
        let mut slot = NEXUS_VAULT.borrow(cs).borrow_mut();
        if slot.is_none() {
            fill_empty_nexus_vault(&mut slot);
        }
        match &mut *slot {
            Some(vault) => f(vault),
            None => unreachable!("the vault was just filled"),
        }
    })
}

/// The first-use default of [`with_nexus_vault`], out of line like
/// [`fill_empty_slot`]: built inline (`get_or_insert_with`), every copy of
/// the generic function reserved a 2.7 KB default vault (5.5 KB frames on
/// ESP32-S3) on the stack of every Nexus command, though it runs once.
#[cold]
#[inline(never)]
fn fill_empty_nexus_vault(slot: &mut Option<NexusVault>) {
    if slot.is_none() {
        // Zeroed into the slot, then the defaults set there: no second
        // 2.7 KB vault in this frame either.
        slot.insert(NexusVault::ZEROED).set_defaults();
    }
}

/// The per-SF relay role and mode (`SETROLESF` / `SETREBROADCASTSF`): RAM
/// only. A vault load fills them, `nexus_vault_file` (SAVE) writes them.
static SF_RELAY_RAM: Mutex<core::cell::Cell<oximesh_nexus::sf_relay::RamOverrides>> = Mutex::new(
    core::cell::Cell::new(oximesh_nexus::sf_relay::RamOverrides::NONE),
);

/// The per-SF relay values.
pub fn sf_relay_ram() -> oximesh_nexus::sf_relay::RamOverrides {
    critical_section::with(|cs| SF_RELAY_RAM.borrow(cs).get())
}

/// Replaces the per-SF relay values.
pub fn set_sf_relay_ram(overrides: oximesh_nexus::sf_relay::RamOverrides) {
    critical_section::with(|cs| SF_RELAY_RAM.borrow(cs).set(overrides));
}

/// Loads the `/nexus.bin` read at boot.
///
/// An empty slice means there is no vault yet. A vault C++ would reject is
/// logged with the C++ reason; like C++, the defaults are used and the next
/// SAVE replaces it.
pub fn apply_nexus_vault(file: &[u8]) {
    if file.is_empty() {
        return;
    }
    let (spread_factor, bandwidth) = with_state(|state| {
        let lora = &state.config.lora;
        (lora.spread_factor, u32::from(lora.bandwidth))
    });
    // Decoded straight into the node's vault (no 2.7 KB copy on the stack);
    // a file that does not decode leaves it as it was.
    let loaded = with_nexus_vault(
        |vault| -> Result<_, oximesh_store::nexus_vault::VaultError> {
            vault.load(file)?;
            let version = vault.version();
            oximesh_nexus::on_vault_loaded(vault, spread_factor, bandwidth);
            Ok((
                version,
                vault.u64(oximesh_store::nexus_vault::fields::GPIO_WATCH_MASK),
                oximesh_nexus::sf_relay::RamOverrides::from_vault(vault),
            ))
        },
    );
    match loaded {
        Ok((version, watch, sf_relay)) => {
            // The per-SF relay values live in RAM: a load replaces them.
            set_sf_relay_ram(sf_relay);
            log(core::format_args!("nexus: vault v{version} loaded"));
            crate::nexus::automation::cron_reset();
            if watch != 0 {
                gpio_watch_loaded();
            }
            // How many build-time master keys this image trusts (never
            // the keys themselves).
            log(core::format_args!(
                "nexus: {} master keys",
                crate::nexus::security::master_keys().len()
            ));
        }
        Err(error) => {
            log(core::format_args!(
                "nexus: vault not loaded: {}",
                error.reason()
            ));
            report_vault_ignored("Nexus", error_version(error), error.reason());
        }
    }
}

fn error_version(error: oximesh_store::nexus_vault::VaultError) -> Option<u32> {
    match error {
        oximesh_store::nexus_vault::VaultError::NewerVersion(version) => Some(version),
        _ => None,
    }
}

/// A vault that was not loaded is a fault, never silent: the node runs on
/// that vault's defaults.
fn report_vault_ignored(name: &str, newer: Option<u32>, reason: &str) {
    match newer {
        Some(version) => crate::faults::report(
            crate::faults::Subsystem::Storage,
            crate::faults::Health::Degraded,
            format_args!("{name} vault v{version} newer than this firmware; ignored"),
        ),
        None => crate::faults::report(
            crate::faults::Subsystem::Storage,
            crate::faults::Health::Degraded,
            format_args!("{name} vault not loaded ({reason}); defaults"),
        ),
    }
}

/// [`apply_nexus_vault`] for the file as storage read it: a file longer than
/// any known version (the error carries its size) is a newer vault, ignored.
pub fn apply_nexus_vault_file(read: Result<&[u8], u32>) {
    match read {
        Ok(file) => apply_nexus_vault(file),
        Err(size) => crate::faults::report(
            crate::faults::Subsystem::Storage,
            crate::faults::Health::Degraded,
            format_args!("Nexus vault {size} B, longer than v78: newer, ignored"),
        ),
    }
}

/// [`apply_oxi_vault`] for the file as storage read it (see
/// [`apply_nexus_vault_file`]).
pub fn apply_oxi_vault_file(read: Result<&[u8], u32>) {
    match read {
        Ok(file) => apply_oxi_vault(file),
        Err(size) => crate::faults::report(
            crate::faults::Subsystem::Storage,
            crate::faults::Health::Degraded,
            format_args!("Oxi vault {size} B, longer than v1: newer, ignored"),
        ),
    }
}

crate::psram_cell::psram_static! {
    /// Traffic counters (C++ `updateStats`), RAM only. About 4.8 KiB.
    static TRAFFIC: oximesh_nexus::traffic::TrafficStats =
        oximesh_nexus::traffic::TrafficStats::new();
}

/// The Nexus `WATCH` list (RAM only, as C++).
#[cfg(not(feature = "no-cmd-watch"))]
static WATCHLIST: Mutex<RefCell<oximesh_nexus::commands::watch::Watchlist>> = Mutex::new(
    RefCell::new(oximesh_nexus::commands::watch::Watchlist::new()),
);

/// Runs `f` on the `WATCH` list, in place.
#[cfg(not(feature = "no-cmd-watch"))]
pub fn with_watchlist<R>(f: impl FnOnce(&mut oximesh_nexus::commands::watch::Watchlist) -> R) -> R {
    critical_section::with(|cs| f(&mut WATCHLIST.borrow(cs).borrow_mut()))
}

/// Runs `f` on the traffic counters, in place.
pub fn with_traffic<R>(f: impl FnOnce(&mut oximesh_nexus::traffic::TrafficStats) -> R) -> R {
    critical_section::with(|cs| f(&mut TRAFFIC.borrow(cs).borrow_mut()))
}

/// Zero-Hop auto masks: RAM-only, as C++ (`zero_hop_auto_*_mask`).
static ZERO_HOP_AUTO: Mutex<RefCell<oximesh_nexus::zero_hop::AutoMasks>> =
    Mutex::new(RefCell::new(oximesh_nexus::zero_hop::AutoMasks {
        router: [0; 32],
        client: [0; 32],
    }));

/// Runs `f` on the Zero-Hop auto masks.
pub fn with_zero_hop_auto<R>(f: impl FnOnce(&mut oximesh_nexus::zero_hop::AutoMasks) -> R) -> R {
    critical_section::with(|cs| f(&mut ZERO_HOP_AUTO.borrow(cs).borrow_mut()))
}

/// OxiMesh's own settings (`/oximesh.bin`).
static OXI_VAULT: Mutex<RefCell<Option<oximesh_store::oxi_vault::OxiVault>>> =
    Mutex::new(RefCell::new(None));

/// Runs `f` on the OxiMesh vault (defaults until a file is loaded).
pub fn with_oxi_vault<R>(f: impl FnOnce(&mut oximesh_store::oxi_vault::OxiVault) -> R) -> R {
    critical_section::with(|cs| {
        f(OXI_VAULT
            .borrow(cs)
            .borrow_mut()
            .get_or_insert_with(Default::default))
    })
}

/// Loads `/oximesh.bin`; an empty or foreign file keeps the defaults.
pub fn apply_oxi_vault(file: &[u8]) {
    if file.is_empty() {
        return;
    }
    match oximesh_store::oxi_vault::OxiVault::decode(file) {
        Ok(vault) => with_oxi_vault(|current| *current = vault),
        Err(error) => {
            log(core::format_args!("oximesh: vault not loaded: {error:?}"));
            let newer = match error {
                oximesh_store::oxi_vault::Error::NewerVersion(version) => Some(u32::from(version)),
                _ => None,
            };
            report_vault_ignored("Oxi", newer, "unreadable");
        }
    }
}

/// The CPU clock in MHz kept with `CPU` and SAVE, or 0 for the boot clock.
pub fn saved_cpu_mhz() -> u8 {
    with_oxi_vault(|vault| vault.u8(oximesh_store::oxi_vault::fields::CPU_MHZ))
}

/// `/oximesh.bin` for SAVE.
pub fn oxi_vault_file() -> [u8; oximesh_store::oxi_vault::LEN] {
    with_oxi_vault(|vault| vault.encode())
}

/// The vault as a file for SAVE (and the Oxi Backup). The per-SF relay
/// values live in RAM; this is where they go into the vault.
pub fn nexus_vault_file() -> heapless::Vec<u8, { oximesh_store::nexus_vault::FILE_LEN }> {
    let sf_relay = sf_relay_ram();
    with_nexus_vault(|vault| {
        sf_relay.to_vault(vault);
        vault.encode()
    })
}

/// The firewall's ingress drop mask (vault `drop_mask`).
pub fn drop_mask() -> u64 {
    with_nexus_vault(|vault| vault.u64(fields::DROP_MASK))
}

/// C++ `broadcastReplyJitterMs`: 100 ms up to the vault's broadcast-delay
/// maximum, so several nodes answering one broadcast do not collide.
pub fn broadcast_reply_jitter_ms() -> u32 {
    let max_ms = u32::from(broadcast_delay_max_s()) * 1_000;
    100 + random_u32() % (max_ms.max(100) - 99)
}

/// The longest delay for replies to broadcast commands, in seconds (C++
/// `broadcast_delay_max_s`, set with `BD`; 5 outside 1..=300 as C++ loads it).
pub fn broadcast_delay_max_s() -> u16 {
    let seconds = with_nexus_vault(|vault| vault.u16(fields::BROADCAST_DELAY_MAX_S));
    if (1..=300).contains(&seconds) {
        seconds
    } else {
        5
    }
}

/// Sets the ingress drop mask in RAM; SAVE persists it.
pub fn set_drop_mask(mask: u64) {
    with_nexus_vault(|vault| vault.set_u64(fields::DROP_MASK, mask));
}

/// The firewall's egress drop mask (vault `out_drop_mask`).
pub fn out_drop_mask() -> u64 {
    with_nexus_vault(|vault| vault.u64(fields::OUT_DROP_MASK))
}

/// Sets the egress drop mask in RAM; SAVE persists it.
pub fn set_out_drop_mask(mask: u64) {
    with_nexus_vault(|vault| vault.set_u64(fields::OUT_DROP_MASK, mask));
}

/// The INVALID filter mask (vault `invalid_mask`).
pub fn invalid_mask() -> u32 {
    with_nexus_vault(|vault| vault.u32(fields::INVALID_MASK))
}

/// The PRIVATE allow and block lists (vault `ch_whitelist`, `ch_blacklist`).
pub fn private_lists() -> ([u32; 16], [u32; 16]) {
    let read = |bytes: &[u8]| {
        let mut list = [0u32; 16];
        for (slot, entry) in list.iter_mut().zip(bytes.chunks_exact(4)) {
            *slot = u32::from_le_bytes(entry.try_into().expect("4 bytes"));
        }
        list
    };
    with_nexus_vault(|vault| {
        (
            read(vault.bytes(fields::CH_WHITELIST)),
            read(vault.bytes(fields::CH_BLACKLIST)),
        )
    })
}

/// True when `node` is on the Nexus ignore list (vault `nexus_ignore_list`).
pub fn is_nexus_ignored(node: u32) -> bool {
    if node == 0 {
        return false;
    }
    with_nexus_vault(|vault| {
        let count = usize::from(vault.u16(fields::NEXUS_IGNORE_COUNT)).min(64);
        vault.bytes(fields::NEXUS_IGNORE_LIST)[..count * 4]
            .chunks_exact(4)
            .any(|entry| u32::from_le_bytes(entry.try_into().expect("4 bytes")) == node)
    })
}

/// True when the relay byte is in the relay drop mask (vault `relay_drop_mask`).
pub fn is_relay_dropped(relay: u8) -> bool {
    with_nexus_vault(|vault| {
        vault.bytes(fields::RELAY_DROP_MASK)[usize::from(relay / 8)] & (1 << (relay % 8)) != 0
    })
}

/// True when the NodeDB has a user for `node` (C++ `nodeInfoLiteHasUser`).
pub fn is_known_node(node: u32) -> bool {
    critical_section::with(|cs| {
        NODES
            .borrow(cs)
            .borrow()
            .get(oximesh_mesh::NodeNum::from_u32(node))
            .is_some_and(|record| !record.user.id.is_empty())
    })
}

/// True when `node` is a favourite in the NodeDB.
pub fn is_favorite(node: u32) -> bool {
    critical_section::with(|cs| {
        NODES
            .borrow(cs)
            .borrow()
            .get(oximesh_mesh::NodeNum::from_u32(node))
            .is_some_and(|record| record.is_favorite)
    })
}

/// Freeze flags (C++ `freeze_flags`): which `/prefs` files are not written.
pub mod freeze {
    /// `nodes.proto`.
    pub const NODEDB: u8 = 0x01;
    /// The C++ warm-node-store; OxiMesh has none, the flag is only kept.
    pub const WARM: u8 = 0x02;
    /// `device.proto`.
    pub const DEVICE: u8 = 0x04;
    /// `config.proto`, `module.proto`, `channels.proto` and `uiconfig.proto`.
    pub const CONFIG: u8 = 0x08;
    /// OxiMesh `FREEZE MC`: JenCore's policy, identity and contacts.
    pub const MC: u8 = 0x10;
    /// OxiMesh `FREEZE HS`: the hourly HopScaling state.
    pub const HS: u8 = 0x20;
}

/// The current freeze flags.
pub fn freeze_flags() -> u8 {
    with_nexus_vault(|vault| vault.u8(fields::FREEZE_FLAGS))
}

/// Sets the freeze flags in RAM; SAVE persists them.
pub fn set_freeze_flags(flags: u8) {
    with_nexus_vault(|vault| vault.set_u8(fields::FREEZE_FLAGS, flags));
}

/// The freeze flag that blocks `request`, if any (C++ `NodeDB::saveToDisk`).
fn freeze_flag_for(request: &SaveRequest) -> Option<u8> {
    match request {
        SaveRequest::Nodes => Some(freeze::NODEDB),
        SaveRequest::Device => Some(freeze::DEVICE),
        SaveRequest::Config
        | SaveRequest::ModuleConfig
        | SaveRequest::Channels
        | SaveRequest::UiConfig => Some(freeze::CONFIG),
        SaveRequest::JenCorePolicy
        | SaveRequest::JenCoreIdentity
        | SaveRequest::JenCoreContacts
        | SaveRequest::MeshCoreAppChannels => Some(freeze::MC),
        #[cfg(feature = "oxicore-repeater-admin")]
        SaveRequest::JenCoreAdmin => Some(freeze::MC),
        #[cfg(feature = "oxicore-room-server")]
        SaveRequest::OxiCoreRoom | SaveRequest::OxiCoreRoomData => Some(freeze::MC),
        SaveRequest::HopScaling => Some(freeze::HS),
        _ => None,
    }
}

/// The current LoRa link derived from `/prefs/config.proto`.
pub fn link_config() -> LinkConfig {
    let (lora, primary) = with_state(|state| {
        let primary = state
            .channel_table
            .primary()
            .map(|entry| entry.settings.name.clone())
            .unwrap_or_default();
        (state.config.lora.clone(), primary)
    });
    let lora = lora_link(&lora, primary.as_str());
    // Nexus SETFSK/SETFLRC: the same frequency on that modem, the LoRa config parked.
    match crate::alt_modem::setting() {
        Some(setting) => crate::alt_modem::link(&lora, &setting),
        None => lora,
    }
}

/// The LoRa link for `lora` with this primary channel name, with the Nexus
/// sync word and preamble overrides (no FSK or FLRC).
pub fn lora_link(
    lora: &oximesh_proto::meshtastic::Config_::LoRaConfig,
    primary_name: &str,
) -> LinkConfig {
    let (frequency_hz, bandwidth_hz, spreading_factor, coding_rate) =
        radio_params(lora, primary_name);

    // Nexus SETSYNCWORD / SETPREAMBLE overrides (vault), as C++
    // RadioInterface/RadioLibInterface apply them; 0 keeps the default.
    let (sync_override, preamble_override) = with_nexus_vault(|vault| {
        (
            vault.u8(oximesh_store::nexus_vault::fields::SYNCWORD_OVERRIDE),
            vault.u16(oximesh_store::nexus_vault::fields::PREAMBLE_OVERRIDE),
        )
    });
    // Without Meshtastic on the air the radio's own word is 0x12, the one
    // OxiCore and OxiRNode use.
    let sync_word = if sync_override == 0 && crate::MESHTASTIC {
        MESHTASTIC_LORA_SYNCWORD
    } else if sync_override == 0 {
        sx126x_sync_word(0x12)
    } else {
        sx126x_sync_word(sync_override)
    };
    let preamble = if preamble_override == 0 {
        16
    } else {
        preamble_override
    };

    let link = LinkConfig::lora(
        frequency_hz,
        LoRaParams {
            spreading_factor,
            bandwidth_hz,
            coding_rate,
        },
        sync_word,
        preamble,
    );
    link.with_coding_number(coding_rate)
}

/// Frequency (Hz), bandwidth (Hz), SF and CR for `lora` with this primary
/// channel name: C++ `RadioInterface::applyModemConfig`, the region's
/// frequency plan with the modem preset or the custom settings
/// (`oximesh_mesh::region`). C++ hands custom SF/CR to the chip unchecked
/// and the reconfigure fails on a bad one; a bad value falls back to the
/// region's default preset here, so the radio keeps working.
fn radio_params(
    lora: &oximesh_proto::meshtastic::Config_::LoRaConfig,
    primary_name: &str,
) -> (u32, u32, u8, u8) {
    let plan = oximesh_mesh::region::plan(lora, primary_name);
    let fallback = oximesh_mesh::region::modem_preset_params(plan.region.default_preset, false);
    let spreading_factor = if (5..=12).contains(&plan.spreading_factor) {
        plan.spreading_factor
    } else {
        fallback.spreading_factor
    };
    // 13: the convolutional 4/6 of the Maxi presets, as `TIER CR` counts.
    let coding_rate = if oximesh_radio::TxCoding::new(plan.coding_rate).is_some() {
        plan.coding_rate
    } else {
        fallback.coding_rate
    };
    (
        plan.frequency_hz,
        plan.bandwidth_hz,
        spreading_factor,
        coding_rate,
    )
}

/// RadioLib `SX126x::setSyncWord(byte)`: the two-byte register for a
/// Meshtastic-style sync byte (0x2B gives 0x24B4).
pub fn sx126x_sync_word(byte: u8) -> u16 {
    (u16::from((byte & 0xF0) | 0x04) << 8) | u16::from(((byte & 0x0F) << 4) | 0x04)
}

/// The sync byte a register value came from (0x24B4 gives 0x2B).
pub fn sync_byte(register: u16) -> u8 {
    (((register >> 8) as u8) & 0xF0) | ((register as u8) >> 4)
}

/// A LoRa config staged by a Nexus command, with the uptime it applies at.
static STAGED_LORA: Mutex<RefCell<Option<(u32, oximesh_proto::meshtastic::Config_::LoRaConfig)>>> =
    Mutex::new(RefCell::new(None));

/// The LoRa config a new change starts from: the staged one while it waits,
/// else the running one. Two changes within 5 s add up.
pub fn staged_lora() -> oximesh_proto::meshtastic::Config_::LoRaConfig {
    critical_section::with(|cs| {
        let staged = STAGED_LORA.borrow(cs).borrow();
        staged.as_ref().map(|(_, lora)| lora.clone())
    })
    .unwrap_or_else(|| config().lora)
}

/// Stages `lora` to replace the LoRa config 5 s from now (C++
/// `pendingLoRaConfig`); a later stage replaces an earlier one.
pub fn stage_lora(lora: oximesh_proto::meshtastic::Config_::LoRaConfig) {
    let due = now_ms().wrapping_add(5_000).max(1);
    critical_section::with(|cs| *STAGED_LORA.borrow(cs).borrow_mut() = Some((due, lora)));
}

/// Changes one LoRa setting now, and in a staged config too: that one would
/// put the old value back (`TX OFF` right after `SETLORA`). Saved.
pub fn edit_lora(change: &dyn Fn(&mut oximesh_proto::meshtastic::Config_::LoRaConfig)) {
    critical_section::with(|cs| {
        if let Some((_, lora)) = STAGED_LORA.borrow(cs).borrow_mut().as_mut() {
            change(lora);
        }
    });
    edit_config(&mut |config| change(&mut config.lora));
}

/// Changes the config in place, applies it and saves it.
pub fn edit_config(change: &mut dyn FnMut(&mut LocalConfig)) {
    let mut config = config();
    config
        ._has
        .set_device()
        .set_position()
        .set_power()
        .set_lora();
    change(&mut config);
    set_config(config);
    request_save(SaveRequest::Config);
}

/// The same for the telemetry module's config.
pub fn edit_telemetry(
    change: &mut dyn FnMut(&mut oximesh_proto::meshtastic::ModuleConfig_::TelemetryConfig),
) {
    let mut modules = module_config();
    modules._has.set_telemetry();
    change(&mut modules.telemetry);
    set_module_config(modules);
    request_save(SaveRequest::ModuleConfig);
}

/// Applies a staged LoRa config whose time has come: saves it and reloads
/// the radio link. Called from the radio loop's tick.
pub fn apply_staged_lora(now: u32) {
    let due = critical_section::with(|cs| {
        let mut staged = STAGED_LORA.borrow(cs).borrow_mut();
        match staged.as_ref() {
            Some((at, _)) if (now.wrapping_sub(*at) as i32) >= 0 => staged.take(),
            _ => None,
        }
    });
    let Some((_, lora)) = due else {
        return;
    };
    let mut config = config();
    config.set_lora(lora);
    set_config(config);
    request_save(SaveRequest::Config);
    let _ = RADIO_COMMANDS.try_send(RadioCommand::ReloadLink);
}

/// The region's power limit in dBm (C++ `powerLimit`), 0 when it has none.
pub fn region_tx_limit_dbm() -> i8 {
    with_state(|state| oximesh_mesh::region::power_limit_dbm(&state.config.lora))
}

/// `power` held to the region's limit unless the owner is licensed, as
/// [`tx_power_dbm`] holds the configured power (SPLIT's alternate power,
/// review NX-09).
pub fn limit_tx_power(power: i8) -> i8 {
    with_state(|state| {
        let limit = oximesh_mesh::region::power_limit_dbm(&state.config.lora);
        if limit != 0 && power > limit && !state.owner.is_licensed {
            limit
        } else {
            power
        }
    })
}

/// `power` held to the configured TX power, for JenWAN, which picks its own
/// (Jenny, 2026-12-28).
pub fn within_tx_power(power: i8) -> i8 {
    with_state(|state| lower_power(power, state.config.lora.tx_power))
}

/// The lower of the two; a `configured` of 0 is unset and holds nothing back.
fn lower_power(power: i8, configured: i8) -> i8 {
    if configured == 0 {
        power
    } else {
        power.min(configured)
    }
}

/// Configured transmit power, or the safe default when unset.
pub fn tx_power_dbm() -> i8 {
    with_state(|state| tx_power_with(state, &state.config.lora))
}

/// The configured TX power as it runs on `lora`'s region and channel.
pub fn tx_power_dbm_on(lora: &oximesh_proto::meshtastic::Config_::LoRaConfig) -> i8 {
    with_state(|state| tx_power_with(state, lora))
}

fn tx_power_with(
    state: &RuntimeState,
    lora: &oximesh_proto::meshtastic::Config_::LoRaConfig,
) -> i8 {
    // C++ RadioInterface: 0 means the region's limit, and an unlicensed
    // owner never goes above it.
    let limit = oximesh_mesh::region::power_limit_dbm(lora);
    let mut power = state.config.lora.tx_power;
    if power == 0 || (power > limit && !state.owner.is_licensed) {
        power = limit;
    }
    if power == 0 {
        17
    } else {
        power
    }
}

/// The board's PA gain (C++ `TX_GAIN_LORA`: one value, or a curve per
/// SX1262 output level from 0 dBm) and the chip's ceiling (C++
/// `SX126X_MAX_POWER`, 22 without a PA that needs less).
static TX_GAIN: Mutex<core::cell::Cell<(&'static [u8], i8)>> =
    Mutex::new(core::cell::Cell::new((&[], 22)));

/// Sets the board's PA gain and chip ceiling (from its manifest, or the
/// curve of a front end detected at boot).
pub fn set_tx_gain(gain: &'static [u8], max_chip_dbm: i8) {
    critical_section::with(|cs| TX_GAIN.borrow(cs).set((gain, max_chip_dbm)));
}

/// The owner is a licensed ham (`owner.is_licensed`): no encryption, so
/// C++ accepts channel-key DMs for them.
pub fn owner_is_licensed() -> bool {
    with_state(|state| state.owner.is_licensed)
}

/// The SX1262 output for `wanted` dBm at the antenna, as C++ `limitPower`:
/// an unlicensed owner's request loses the PA's gain (one value subtracted,
/// or the curve's first level whose output exceeds `wanted`, else its
/// last); the chip ceiling always applies. The radio calls this for every
/// transmission.
pub fn chip_power(wanted: i8) -> i8 {
    let (gain, max_chip) = critical_section::with(|cs| TX_GAIN.borrow(cs).get());
    let licensed = with_state(|state| state.owner.is_licensed);
    let mut power = i16::from(wanted);
    if !licensed {
        match gain {
            [] => {}
            [single] => power -= i16::from(*single),
            curve => {
                for (chip_dbm, &step) in curve.iter().enumerate() {
                    if chip_dbm as i16 + i16::from(step) > power || chip_dbm == curve.len() - 1 {
                        power -= i16::from(step);
                        break;
                    }
                }
            }
        }
    }
    power.clamp(-9, i16::from(max_chip)) as i8
}

/// A snapshot of the current `config.proto`.
pub fn config() -> LocalConfig {
    with_state(|state| state.config.clone())
}

/// The app's battery divider, `power.adc_multiplier_override`, when it is
/// set (above 0). C++ `Power.cpp` then uses it instead of `ADC_MULTIPLIER`,
/// from the next reading on.
pub fn adc_multiplier_override() -> Option<f32> {
    with_state(|state| adc_multiplier_override_in(&state.config))
}

fn adc_multiplier_override_in(config: &LocalConfig) -> Option<f32> {
    config
        .power()
        .map(|power| power.adc_multiplier_override)
        .filter(|multiplier| *multiplier > 0.0)
}

/// Hop budget for locally originated packets.
pub fn hop_limit() -> u8 {
    config()
        .lora()
        .map(|lora| {
            if lora.hop_limit == 0 {
                DEFAULT_HOP_LIMIT
            } else {
                lora.hop_limit.min(7) as u8
            }
        })
        .unwrap_or(DEFAULT_HOP_LIMIT)
}

/// True when BLE should start at boot.
pub fn bluetooth_enabled() -> bool {
    config()
        .bluetooth()
        .map(|bluetooth| bluetooth.enabled)
        .unwrap_or(true)
}

/// The BLE pairing mode in use: the configured one, but never a random PIN
/// without a screen, or where none was found at boot. Nobody could read it
/// there, so nobody could pair (Jenny, 2026-12-26; an older firmware's
/// settings may still ask for one).
pub fn bluetooth_mode() -> oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode {
    use oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode;
    let mode = config()
        .bluetooth()
        .map(|bluetooth| bluetooth.mode)
        .unwrap_or(PairingMode::FixedPin);
    if mode == PairingMode::RandomPin && !crate::defaults::screen_found() {
        return PairingMode::FixedPin;
    }
    mode
}

/// Configured fixed BLE pairing PIN.
///
/// A zero value is not a usable pair PIN; fall back to the platform default.
pub fn bluetooth_fixed_pin() -> u32 {
    let pin = config()
        .bluetooth()
        .map(|bluetooth| bluetooth.fixed_pin)
        .unwrap_or(crate::defaults::DEFAULT_BLE_FIXED_PIN);
    if pin == 0 {
        crate::defaults::DEFAULT_BLE_FIXED_PIN
    } else {
        pin
    }
}

/// The BLE name, as upstream `getDeviceName`: `<short name>_3de4`, or
/// `OxiMesh_3de4` (upstream `Meshtastic_…`) while the short name is unset or
/// still the default four hex digits. The suffix is the node number's low
/// 16 bits (upstream: the MAC's last two bytes, the same bytes).
pub fn ble_name() -> String<22> {
    ble_name_for(owner_short_name().as_str(), our_num())
}

/// Our owner's short name as set (empty until set or loaded).
pub fn owner_short_name() -> String<5> {
    with_state(|state| state.owner.short_name.clone())
}

fn ble_name_for(short_name: &str, node_num: u32) -> String<22> {
    let mut suffix = String::<4>::new();
    let _ = write!(&mut suffix, "{:04x}", node_num & 0xffff);
    let prefix = if short_name.is_empty() || short_name == suffix.as_str() {
        "OxiMesh"
    } else {
        short_name
    };
    let mut name = String::new();
    let _ = write!(&mut name, "{prefix}_{suffix}");
    name
}

/// True when LoRa transmission is enabled in the configuration, and the
/// radio is not away on a `PRESETSCAN`.
pub fn tx_enabled() -> bool {
    !crate::preset_scan::listening()
        && config().lora().map(|lora| lora.tx_enabled).unwrap_or(true)
        && !region_unset()
}

/// True when outgoing packets should carry the OK-to-MQTT bit.
/// `lora.ignore_mqtt`: drop packets that came through MQTT.
pub fn ignore_mqtt() -> bool {
    config().lora().is_some_and(|lora| lora.ignore_mqtt)
}

/// `lora.config_ok_to_mqtt`.
pub fn ok_to_mqtt() -> bool {
    config()
        .lora()
        .map(|lora| lora.config_ok_to_mqtt)
        .unwrap_or(false)
}

/// A snapshot of the current `channels.proto`.
pub fn channels() -> ChannelFile {
    with_state(|state| state.channels.clone())
}

/// A snapshot of the current `device.proto`.
pub fn device() -> DeviceState {
    with_state(|state| state.device.clone())
}

/// A snapshot of the current `module.proto`.
pub fn module_config() -> LocalModuleConfig {
    with_state(|state| state.module_config.clone())
}

/// Ensures this node has a PKI identity and that derived identity fields agree.
///
/// A valid private key in `config.security` is reused. Otherwise the supplied
/// seed generates a new key pair. Returns true when anything changed and the
/// caller should persist config and device state.
pub fn ensure_identity(seed: [u8; 32]) -> bool {
    let changed = with_state_mut(|state| {
        let mut security = state.config.security().cloned().unwrap_or_default();
        // C++ `generateCryptoKeyPair`: a stored public key on the weak list,
        // or a private key that derives one, is replaced by a new pair, and
        // the app is warned once a phone connects (`LOW_ENTROPY_WARNING`).
        let mut weak = oximesh_crypto::is_low_entropy_public_key(&security.public_key);
        let kept = (security.private_key.len() == 32 && !weak)
            .then(|| {
                let mut private = [0u8; 32];
                private.copy_from_slice(&security.private_key);
                PkiIdentity::from_private(private)
            })
            .filter(|identity| {
                let derived_weak = oximesh_crypto::is_low_entropy_public_key(identity.public_key());
                weak |= derived_weak;
                !derived_weak
            });
        if weak {
            LOW_ENTROPY_PENDING.store(true, Ordering::Relaxed);
            log(format_args!(
                "pki: a known low-entropy key; generating a new pair"
            ));
        }
        let identity = if let Some(identity) = kept {
            identity
        } else {
            let identity = PkiIdentity::generate(|private| *private = seed);
            security.set_private_key(
                heapless::Vec::from_slice(identity.private_key()).expect("key fits"),
            );
            state.config.set_security(security);
            identity
        };

        let node_num = identity.node_num();
        let mut changed = false;

        let mut security = state.config.security().cloned().unwrap_or_default();
        if security.public_key.as_slice() != identity.public_key() {
            security.set_public_key(
                heapless::Vec::from_slice(identity.public_key()).expect("key fits"),
            );
            if security.private_key.len() != 32 {
                security.set_private_key(
                    heapless::Vec::from_slice(identity.private_key()).expect("key fits"),
                );
            }
            state.config.set_security(security);
            changed = true;
        }

        if state.node_num != node_num {
            state.node_num = node_num;
            changed = true;
        }
        if state.owner.public_key.as_slice() != identity.public_key() {
            state.owner.set_public_key(
                heapless::Vec::from_slice(identity.public_key()).expect("key fits"),
            );
            state.device.set_owner(state.owner.clone());
            changed = true;
        }

        let mut id = String::<16>::new();
        let _ = write!(&mut id, "!{node_num:08x}");
        if state.owner.id != id {
            state.owner.set_id(id);
            state.device.set_owner(state.owner.clone());
            changed = true;
        }

        let mut my_node = state.device.my_node().cloned().unwrap_or_default();
        if my_node.my_node_num != node_num {
            my_node.set_my_node_num(node_num);
            state.device.set_my_node(my_node);
            changed = true;
        }

        changed
    });

    changed
}

/// The current PKI identity restored from `/prefs`, if a valid key is present.
///
/// Its public key is derived once and kept while the private key is the same.
/// It was derived for every DM, with the state locked: no interrupt ran for
/// more than 11 ms, and the V3 lost what an app sent over USB meanwhile.
pub fn pki_identity() -> Option<PkiIdentity> {
    static KEPT: Mutex<RefCell<Option<PkiIdentity>>> = Mutex::new(RefCell::new(None));
    let private = with_state(|state| private_key(&state.config))?;
    let kept = critical_section::with(|cs| KEPT.borrow(cs).borrow().clone());
    if let Some(identity) = kept.filter(|identity| *identity.private_key() == private) {
        return Some(identity);
    }
    let identity = PkiIdentity::from_private(private);
    critical_section::with(|cs| *KEPT.borrow(cs).borrow_mut() = Some(identity.clone()));
    Some(identity)
}

/// True when `public_key` is in the configured remote-admin allowlist.
pub fn is_admin_key(public_key: &[u8; 32]) -> bool {
    with_state(|state| {
        state.config.security().is_some_and(|security| {
            security
                .admin_key
                .iter()
                .any(|key| key.as_slice() == public_key)
        })
    })
}

/// Learns the low byte of the next hop toward `destination`.
///
/// Meshtastic uses a one-byte next-hop hint learned from a relay that carried
/// traffic from (or an ACK for) the destination. Zero means flood.
pub fn learn_next_hop(destination: u32, hop: u8) {
    if hop == 0 {
        return;
    }
    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        if let Some(record) = nodes.get_mut(oximesh_mesh::NodeNum::from_u32(destination)) {
            if record.next_hop != hop {
                record.next_hop = hop;
                NODES_DIRTY.store(true, Ordering::Relaxed);
            }
        }
    });
    let now = oximesh_time::Millis::from_millis(now_ms());
    critical_section::with(|cs| {
        ROUTE_HEALTH
            .borrow(cs)
            .borrow_mut()
            .learned(destination, hop, now);
    });
}

/// Marks a directed delivery to `destination` as successful.
pub fn record_route_success(destination: u32) {
    let hop = with_state_and_nodes(|_, nodes| {
        nodes
            .get(oximesh_mesh::NodeNum::from_u32(destination))
            .map(|record| record.next_hop)
            .unwrap_or(0)
    });
    if hop != 0 {
        let now = oximesh_time::Millis::from_millis(now_ms());
        critical_section::with(|cs| {
            ROUTE_HEALTH
                .borrow(cs)
                .borrow_mut()
                .succeeded(destination, now);
        });
    }
}

/// Marks a directed delivery to `destination` as failed.
pub fn record_route_failure(destination: u32) {
    critical_section::with(|cs| {
        ROUTE_HEALTH.borrow(cs).borrow_mut().failed(destination);
    });
}

/// How long a direct neighbour stays usable as a next hop
/// (`NEXTHOP_NEIGHBOR_FRESH_SECS`).
const NEXT_HOP_FRESH_MS: u32 = 2 * 60 * 60 * 1000;

/// C++ `getNextHop`: the stored next hop toward `destination`, if it is
/// still healthy and its byte names exactly one direct neighbour heard in
/// the last two hours. A stale route is cleared, so the packet floods.
pub fn next_hop_for(destination: u32) -> Option<u8> {
    if destination == u32::MAX || destination == 0 {
        return None;
    }
    let destination_num = oximesh_mesh::NodeNum::from_u32(destination);
    let hop = critical_section::with(|cs| {
        NODES
            .borrow(cs)
            .borrow()
            .get(destination_num)
            .map(|record| record.next_hop)
    })
    .filter(|&hop| hop != 0)?;

    let now = oximesh_time::Millis::from_millis(now_ms());
    let stale = critical_section::with(|cs| {
        ROUTE_HEALTH
            .borrow(cs)
            .borrow()
            .is_stale(destination, hop, now)
    });
    if stale {
        critical_section::with(|cs| {
            ROUTE_HEALTH.borrow(cs).borrow_mut().forget(destination);
            if let Some(record) = NODES.borrow(cs).borrow_mut().get_mut(destination_num) {
                record.next_hop = 0;
            }
        });
        NODES_DIRTY.store(true, Ordering::Relaxed);
        return None;
    }
    if hop == our_byte() {
        return None;
    }
    let our_num = our_num();
    let epoch = epoch_now();
    let neighbours = critical_section::with(|cs| {
        NODES
            .borrow(cs)
            .borrow()
            .iter()
            .filter(|record| {
                let num = record.num.as_u32();
                oximesh_mesh::relay::node_byte(num) == hop
                    && num != our_num
                    && !record.is_ignored
                    && record.hops_away == Some(0)
                    && match (record.last_heard, record.last_heard_epoch, epoch) {
                        (Some(heard), _, _) => now.elapsed_since(heard) < NEXT_HOP_FRESH_MS,
                        (None, Some(heard), Some(epoch)) => {
                            epoch.saturating_sub(heard) < NEXT_HOP_FRESH_MS / 1000
                        }
                        _ => false,
                    }
            })
            .count()
    });
    (neighbours == 1).then_some(hop)
}

/// Last try of a directed packet: forget the next hop toward `destination`
/// and count the failure, so the retry floods (`doRetransmissions`).
pub fn drop_next_hop(destination: u32) {
    critical_section::with(|cs| {
        ROUTE_HEALTH.borrow(cs).borrow_mut().failed(destination);
        if let Some(record) = NODES
            .borrow(cs)
            .borrow_mut()
            .get_mut(oximesh_mesh::NodeNum::from_u32(destination))
        {
            record.next_hop = 0;
        }
    });
    NODES_DIRTY.store(true, Ordering::Relaxed);
}

fn with_state_and_nodes<R>(f: impl FnOnce(&RuntimeState, &NodeTable) -> R) -> R {
    critical_section::with(|cs| {
        let mut slot = STATE.borrow(cs).borrow_mut();
        if matches!(&*slot, RuntimeSlot::Empty) {
            fill_empty_slot(&mut slot);
        }
        let state = match &*slot {
            RuntimeSlot::Occupied(state) => state,
            RuntimeSlot::Empty => unreachable!("state was just initialised"),
        };
        let nodes = NODES.borrow(cs).borrow();
        f(state, &nodes)
    })
}

/// Looks up a peer's public key in the NodeDB.
pub fn peer_public_key(num: u32) -> Option<[u8; 32]> {
    critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        let record = nodes.get(oximesh_mesh::NodeNum::from_u32(num))?;
        if record.user.public_key.len() != 32 {
            return None;
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&record.user.public_key);
        Some(key)
    })
}

#[inline(never)]
fn identity_from_config(config: &LocalConfig) -> Option<PkiIdentity> {
    private_key(config).map(PkiIdentity::from_private)
}

fn private_key(config: &LocalConfig) -> Option<[u8; 32]> {
    config.security()?.private_key.as_slice().try_into().ok()
}

/// Replaces the owner and updates the device record.
pub fn set_owner(owner: User) {
    with_state_mut(|state| {
        state.owner = owner.clone();
        state.device.set_owner(owner);
    });
}

/// Sets the hardware model our NodeInfo names, in the owner and in our own
/// NodeDB record (Nexus `FAKEHW`).
pub fn set_owner_hw_model(model: HardwareModel) {
    with_state_mut(|state| {
        state.owner.hw_model = model;
        let owner = state.owner.clone();
        state.device.set_owner(owner);
    });
    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        if let Some(record) = nodes.get_mut(oximesh_mesh::NodeNum::from_u32(our_num())) {
            record.user.hw_model = model;
        }
    });
}

/// Replaces the LoRa/device/display configuration. A new modem preset
/// renames channels without a name, so their hashes are worked out again.
/// A `gps_mode` change (app, Nexus, button) switches the GPS at once; C++
/// reboots for it.
pub fn set_config(mut config: LocalConfig) {
    let on = gps_mode_on(&mut config);
    let fixed = state_is_fixed_position()
        || config
            .position()
            .is_some_and(|position| position.fixed_position);
    with_state_mut(|state| {
        let renamed =
            unnamed_channel_name(&state.config.lora) != unnamed_channel_name(&config.lora);
        state.config = config;
        if renamed {
            if let Ok(table) =
                ChannelTable::from_file(&state.channels, unnamed_channel_name(&state.config.lora))
            {
                state.channel_table = table;
            }
        }
    });
    switch_gps(on, fixed);
    sync_buzzer();
    with_state(|state| sync_lna(&state.config.lora));
}

/// What the board found at boot: 0 no front end, 1 fixed LNA, 2 switchable.
static LNA_CONTROL: AtomicU8 = AtomicU8::new(0);

/// Records a front-end module the board detected, and whether its LNA can
/// be bypassed (C++ `LoRaFEMInterface::init`, `isLnaCanControl`).
pub fn set_front_end(lna_switchable: bool) {
    LNA_CONTROL.store(if lna_switchable { 2 } else { 1 }, Ordering::Relaxed);
}

/// The front end's LNA control, with the saved mode on a switchable one.
pub fn lna_control() -> oximesh_nexus::context::LnaControl {
    use oximesh_nexus::context::LnaControl;
    use oximesh_proto::meshtastic::Config_::LoRaConfig_::FEM_LNA_Mode;
    match LNA_CONTROL.load(Ordering::Relaxed) {
        1 => LnaControl::Fixed,
        2 => LnaControl::Switchable {
            enabled: with_state(|state| state.config.lora.fem_lna_mode == FEM_LNA_Mode::Enabled),
        },
        _ => LnaControl::NoFem,
    }
}

/// C++ AdminModule: a front end without LNA control stores NOT_PRESENT
/// whatever the app sends.
pub fn normalize_fem_lna(lora: &mut oximesh_proto::meshtastic::Config_::LoRaConfig) {
    use oximesh_proto::meshtastic::Config_::LoRaConfig_::FEM_LNA_Mode;
    if LNA_CONTROL.load(Ordering::Relaxed) == 1 {
        lora.fem_lna_mode = FEM_LNA_Mode::NotPresent;
    }
}

/// The LNA follows `fem_lna_mode` (C++: on unless DISABLED).
fn sync_lna(lora: &oximesh_proto::meshtastic::Config_::LoRaConfig) {
    use oximesh_proto::meshtastic::Config_::LoRaConfig_::FEM_LNA_Mode;
    oximesh_radio::FEM_LNA_BYPASS.store(
        lora.fem_lna_mode == FEM_LNA_Mode::Disabled,
        Ordering::Relaxed,
    );
}

/// The name a channel without one goes by (C++ `Channels::getName`): the
/// modem preset's display name, "Custom" without a preset.
pub fn unnamed_channel_name(lora: &oximesh_proto::meshtastic::Config_::LoRaConfig) -> &'static str {
    oximesh_mesh::region::modem_preset_name(lora.modem_preset, lora.use_preset)
}

/// The region is UNSET: C++ neither sends ("send - lora tx disabled: Region
/// unset") nor receives until one is set.
pub fn region_unset() -> bool {
    with_state(|state| {
        state.config.lora.region
            == oximesh_proto::meshtastic::Config_::LoRaConfig_::RegionCode::Unset
    })
}

/// Replaces the channel file and rebuilds the resolved table.
pub fn set_channels(mut channels: ChannelFile) -> bool {
    oximesh_mesh::normalize_channels(&mut channels);
    let unnamed = with_state(|state| unnamed_channel_name(&state.config.lora));
    match ChannelTable::from_file(&channels, unnamed) {
        Ok(table) => {
            with_state_mut(|state| {
                state.channels = channels;
                state.channel_table = table;
            });
            true
        }
        Err(_) => false,
    }
}

/// Replaces the device state and refreshes the active identity.
pub fn set_device(device: DeviceState) {
    with_state_mut(|state| {
        if let Some(owner) = device.owner().cloned() {
            state.owner = owner;
        }
        if let Some(info) = device.my_node() {
            if info.my_node_num != 0 {
                state.node_num = info.my_node_num;
            }
        }
        state.device = device;
    });
}

/// Replaces the module configuration.
pub fn set_module_config(config: LocalModuleConfig) {
    // The notification module follows its config live (no reboot).
    oximesh_module::configure_notification(
        &config.external_notification().copied().unwrap_or_default(),
    );
    with_state_mut(|state| state.module_config = config);
    sync_buzzer();
}

/// Queues a save request for the storage task.
pub fn request_save(request: SaveRequest) {
    if let Some(flag) = freeze_flag_for(&request) {
        if freeze_flags() & flag != 0 {
            log(core::format_args!(
                "storage: frozen, not saving {request:?}"
            ));
            return;
        }
    }
    queue_save(request);
}

/// Saves the node database even while it is frozen (C++ `DBFLUSH`).
/// Returns false when the save queue is full.
pub fn force_save_nodes() -> bool {
    let sent = queue_save(SaveRequest::Nodes);
    if sent {
        NODES_DIRTY.store(false, Ordering::Relaxed);
    }
    sent
}

/// Where a wall-clock time came from, worst to best (C++ `RTCQuality`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClockQuality {
    /// Not set this boot.
    None = 0,
    /// Our own hardware clock (kept across deep sleep).
    Device = 1,
    /// Another node.
    FromNet = 2,
    /// NTP, or the phone (C++ counts the phone as NTP).
    Ntp = 3,
    /// Our own GPS.
    Gps = 4,
}

/// The quality of the time the clock was last set from.
static CLOCK_QUALITY: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// `now_ms()` when the clock was last set.
static CLOCK_SET_AT_MS: AtomicU32 = AtomicU32::new(0);

/// No real time is older than this (2026-01-01): C++ refuses times before
/// its build epoch.
const MIN_EPOCH: u32 = 1_767_225_600;
/// Nor more than 40 years later (C++ `FORTY_YEARS` past the build epoch).
const MAX_EPOCH: u32 = MIN_EPOCH + 40 * 365 * 24 * 3600;
/// NTP and phone times are taken again after this long, to correct drift.
const CLOCK_REAPPLY_MS: u32 = 30 * 60 * 1000;

/// C++ `perhapsSetRTC`: sets the wall clock from `epoch` when the time is
/// plausible and `quality` is better than the clock's, or it is GPS time,
/// or NTP/phone time 30 minutes after the last set, or `force`. A worse or
/// equal time is ignored, so the clock only goes back for a better source.
/// True when the clock was set.
pub fn set_wall_clock(quality: ClockQuality, epoch: u32, force: bool) -> bool {
    if !(MIN_EPOCH..=MAX_EPOCH).contains(&epoch) {
        log(core::format_args!(
            "clock: ignoring implausible time {epoch}"
        ));
        return false;
    }
    let current = CLOCK_QUALITY.load(Ordering::Relaxed);
    let now = oximesh_time::Millis::from_millis(now_ms());
    let set_at = oximesh_time::Millis::from_millis(CLOCK_SET_AT_MS.load(Ordering::Relaxed));
    if !force && !clock_takes(quality, current, now.elapsed_since(set_at)) {
        return false;
    }
    CLOCK_QUALITY.store(quality as u8, Ordering::Relaxed);
    CLOCK_SET_AT_MS.store(now.as_millis(), Ordering::Relaxed);
    install_epoch(epoch);
    true
}

/// C++ `perhapsSetRTC`'s choice without `forceUpdate`: a time of `quality`
/// replaces one of `current` (a [`ClockQuality`] as `u8`) set `since_ms` ago.
fn clock_takes(quality: ClockQuality, current: u8, since_ms: u32) -> bool {
    quality as u8 > current
        || quality == ClockQuality::Gps
        || (quality == ClockQuality::Ntp && since_ms >= CLOCK_REAPPLY_MS)
}

/// Puts `epoch` on the clock. We store an offset instead of a snapshot so
/// the clock keeps advancing between updates. The NodeDB backfill below
/// runs on the first set and when the clock moves forward.
fn install_epoch(epoch: u32) {
    let base = epoch.saturating_sub((now_ms64() / 1000) as u32);
    let previous = EPOCH_BASE.swap(base, Ordering::Relaxed);
    let first_set = !CLOCK_SET.swap(true, Ordering::Relaxed);
    if !first_set && base < previous {
        return;
    }

    critical_section::with(|cs| {
        let mut nodes = NODES.borrow(cs).borrow_mut();
        let mut changed = false;
        for record in nodes.iter_mut() {
            if record.last_heard_epoch.is_none() {
                if let Some(last_heard) = record.last_heard {
                    record.last_heard_epoch = Some(base + last_heard.as_millis() / 1000);
                    changed = true;
                }
            }
        }
        if changed {
            NODES_DIRTY.store(true, Ordering::Relaxed);
        }
    });
}

/// The current wall-clock time in epoch seconds, when one is known.
pub fn epoch_now() -> Option<u32> {
    if !CLOCK_SET.load(Ordering::Relaxed) {
        return None;
    }
    Some(EPOCH_BASE.load(Ordering::Relaxed) + (now_ms64() / 1000) as u32)
}

/// Converts a boot-relative timestamp to epoch seconds when a clock is set.
pub fn epoch_from_millis(millis: oximesh_time::Millis) -> Option<u32> {
    if !CLOCK_SET.load(Ordering::Relaxed) {
        return None;
    }
    Some(EPOCH_BASE.load(Ordering::Relaxed) + millis.as_millis() / 1000)
}

/// Milliseconds since boot.
/// Installs the platform random-byte callback.
pub fn set_random(random: fn(&mut [u8])) {
    install(&RANDOM, random);
}

/// Fills `bytes` from the platform random source, or zeroes on failure.
pub fn random_bytes(bytes: &mut [u8]) {
    match hook(&RANDOM) {
        Some(random) => random(bytes),
        None => bytes.fill(0),
    }
}

/// Returns a platform random `u32`.
pub fn random_u32() -> u32 {
    let mut bytes = [0u8; 4];
    random_bytes(&mut bytes);
    u32::from_le_bytes(bytes)
}

/// One queued platform power action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PowerAction {
    /// Reboot the MCU.
    Reset = 1,
    /// Power the MCU off.
    Shutdown = 2,
    /// Enter the bootloader/DFU path.
    Dfu = 3,
    /// Enter the bootloader's Bluetooth update mode.
    BleDfu = 4,
}

/// Installs the platform reset callback.
pub fn set_reset(reset: fn() -> !) {
    install(&RESET, reset);
}

pub use oximesh_nexus::{CpuInfo, CpuSetError};

/// Platform CPU clock control, installed by firmware whose clock can change
/// at run time. Nexus `CPU` reads and drives it.
#[derive(Clone, Copy)]
pub struct CpuClockHooks {
    /// Current clock and core state.
    pub read: fn() -> CpuInfo,
    /// Switches the clock; returns the clock the hardware reports afterwards.
    pub set: fn(u16) -> Result<u16, CpuSetError>,
}

static CPU_CLOCK: Mutex<core::cell::Cell<Option<CpuClockHooks>>> =
    Mutex::new(core::cell::Cell::new(None));

/// Installs the platform CPU clock hooks.
pub fn set_cpu_clock_hooks(hooks: CpuClockHooks) {
    critical_section::with(|cs| CPU_CLOCK.borrow(cs).set(Some(hooks)));
}

/// The platform CPU clock hooks, when the board has them.
pub fn cpu_clock_hooks() -> Option<CpuClockHooks> {
    critical_section::with(|cs| CPU_CLOCK.borrow(cs).get())
}

/// Installs the platform shutdown callback.
pub fn set_shutdown(shutdown: fn() -> !) {
    install(&SHUTDOWN, shutdown);
}

/// Installs the platform DFU callback.
pub fn set_dfu(dfu: fn() -> !) {
    install(&DFU, dfu);
}

/// Installs the callback into the bootloader's Bluetooth update mode.
pub fn set_ble_dfu(dfu: fn() -> !) {
    install(&BLE_DFU, dfu);
}

pub use oximesh_nexus::context::{AppDescriptor, AppSlot, OtaMode, OtaStatus};

/// What an admin OTA request led to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtaStart {
    /// The OTA loader is set up: reboot into it.
    Reboot,
    /// A/B mode: this firmware now waits for the upload on TCP 3232.
    Listen,
    /// Refused, with the warning the app gets (C++'s texts).
    Refused(&'static str),
}

/// C++ `OTA_PARTITION_SWITCH_FAILED`.
pub const OTA_SWITCH_FAILED: &str = "Unable to switch to the OTA partition.";
/// C++ `OTA_LOADER_INVALID` (its text, as C++ words it).
pub const OTA_LOADER_INVALID: &str = "Cannot start OTA: Device does have a valid OTA Loader.";

/// The Station G3 front-end pins, as the board drives them.
#[derive(Clone, Copy)]
pub struct G3Hooks {
    /// Reads the jumpers (pulls off) and applies `nexus_variant_bits`.
    pub detect: fn(u64) -> oximesh_nexus::context::G3Frontend,
    /// Drives one pin ON or OFF.
    pub set: fn(oximesh_nexus::context::G3Part, bool),
}

static G3: Mutex<core::cell::Cell<Option<(G3Hooks, oximesh_nexus::context::G3Frontend)>>> =
    Mutex::new(core::cell::Cell::new(None));

/// Registers a Station G3 front end and runs the boot detection with the
/// loaded vault's bits (C++ `initOnce`, after `loadVault`).
pub fn install_g3(hooks: G3Hooks) {
    let state = (hooks.detect)(nexus_variant_bits());
    log(format_args!(
        "nexus: G3 PA {:?}, LNA {:?}",
        state.pa, state.lna
    ));
    critical_section::with(|cs| G3.borrow(cs).set(Some((hooks, state))));
}

fn nexus_variant_bits() -> u64 {
    with_nexus_vault(|vault| vault.u64(oximesh_store::nexus_vault::fields::NEXUS_VARIANT_BITS))
}

/// The G3 front-end states; `None` on other boards.
pub fn g3_frontend() -> Option<oximesh_nexus::context::G3Frontend> {
    critical_section::with(|cs| G3.borrow(cs).get()).map(|(_, state)| state)
}

/// Drives a G3 front-end pin and records its state.
pub fn g3_set(part: oximesh_nexus::context::G3Part, on: bool) {
    use oximesh_nexus::context::{G3Part, G3Pin};
    let Some((hooks, mut state)) = critical_section::with(|cs| G3.borrow(cs).get()) else {
        return;
    };
    (hooks.set)(part, on);
    let pin = if on { G3Pin::On } else { G3Pin::Off };
    match part {
        G3Part::Pa => state.pa = pin,
        G3Part::Lna => state.lna = pin,
    }
    critical_section::with(|cs| G3.borrow(cs).set(Some((hooks, state))));
}

/// Re-runs the G3 boot detection (`G3 REINIT`).
pub fn g3_reinit() -> Option<oximesh_nexus::context::G3Frontend> {
    let (hooks, _) = critical_section::with(|cs| G3.borrow(cs).get())?;
    let state = (hooks.detect)(nexus_variant_bits());
    critical_section::with(|cs| G3.borrow(cs).set(Some((hooks, state))));
    Some(state)
}

/// ESP32 firmware-update hooks.
#[derive(Clone, Copy)]
pub struct OtaHooks {
    /// Starts an update for the image with this SHA-256; `method` is the
    /// Meshtastic `OTAMode` number (1 BLE, 2 Wi-Fi).
    pub start: fn(&[u8; 32], u8) -> OtaStart,
    /// App slots and mode.
    pub status: fn() -> OtaStatus,
    /// Switches the update mode.
    pub set_mode: fn(OtaMode) -> Result<(), &'static str>,
    /// Makes the other slot boot next.
    pub rollback: fn() -> Result<(), &'static str>,
    /// Confirms this firmware works, so the bootloader keeps it.
    pub confirm_boot: fn(),
}

static OTA_HOOKS: Mutex<core::cell::Cell<Option<OtaHooks>>> =
    Mutex::new(core::cell::Cell::new(None));

/// Installs the platform OTA hooks.
pub fn set_ota_hooks(hooks: OtaHooks) {
    critical_section::with(|cs| OTA_HOOKS.borrow(cs).set(Some(hooks)));
}

/// The platform OTA hooks, on boards that have them.
pub fn ota_hooks() -> Option<OtaHooks> {
    critical_section::with(|cs| OTA_HOOKS.borrow(cs).get())
}

/// True when a shutdown hook exists on this board.
pub fn can_shutdown() -> bool {
    hook(&SHUTDOWN).is_some()
}

/// True when a DFU hook exists on this board.
pub fn can_dfu() -> bool {
    hook(&DFU).is_some()
}

/// The longest reboot/shutdown delay, 24 days: the millisecond deadline
/// must stay under 2^31 ms (24.8 days) or it reads as already passed.
const MAX_POWER_DELAY_S: u32 = 24 * 24 * 3600;

fn schedule_power_action(action: PowerAction, seconds: i32) {
    // C++ multiplies the int32 seconds by 1000 and overflows; a long delay
    // here wrapped or fired at once.
    let delay = power_delay_ms(seconds);
    let at = now_ms().wrapping_add(delay.max(1));
    RESET_AT_MS.store(at, Ordering::Relaxed);
    POWER_ACTION.store(action as u8, Ordering::Relaxed);
    RESET_PENDING.store(true, Ordering::Relaxed);
}

fn power_delay_ms(seconds: i32) -> u32 {
    u32::try_from(seconds.max(0))
        .unwrap_or(0)
        .min(MAX_POWER_DELAY_S)
        * 1000
}

/// True when the preference storage could not be read and the node runs on
/// RAM defaults (set by the firmware at boot).
static STORAGE_UNREADABLE: AtomicBool = AtomicBool::new(false);

/// The firmware's "erase and format the preference partition on the next
/// boot" (it marks the request and resets). Installed by boards that can.
static FORMAT_HOOK: Hook<fn()> = Mutex::new(core::cell::Cell::new(None));

/// Records that storage could not be read, and how to format it.
pub fn set_storage_unreadable(format: fn()) {
    STORAGE_UNREADABLE.store(true, Ordering::Relaxed);
    install(&FORMAT_HOOK, format);
}

/// True while the node runs on RAM defaults because storage is unreadable.
pub fn storage_unreadable() -> bool {
    STORAGE_UNREADABLE.load(Ordering::Relaxed)
}

/// Why a format was not started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatRefused {
    /// Storage reads fine: formatting it would only destroy data.
    StorageHealthy,
    /// This board has no way to format from the firmware.
    Unsupported,
    /// `/nexus FREEZE` is on: only `/nexus SAVE` and `DBFLUSH` write then.
    Frozen,
}

/// Erases and formats an unreadable preference partition on the next boot
/// (Nexus `FSFORMAT CONFIRM`, or a factory reset while storage is
/// unreadable). Refused while storage is healthy.
pub fn request_storage_format() -> Result<(), FormatRefused> {
    if !storage_unreadable() {
        return Err(FormatRefused::StorageHealthy);
    }
    if freeze_flags() != 0 {
        return Err(FormatRefused::Frozen);
    }
    let Some(format) = hook(&FORMAT_HOOK) else {
        return Err(FormatRefused::Unsupported);
    };
    log(format_args!("storage: format requested, rebooting"));
    format();
    Ok(())
}

/// Schedules a platform reset after `seconds` (0 = as soon as possible).
pub fn request_reset(seconds: i32) {
    schedule_power_action(PowerAction::Reset, seconds);
}

/// Schedules a power-off, when the board has a shutdown hook.
pub fn request_shutdown(seconds: i32) -> bool {
    if !can_shutdown() {
        return false;
    }
    schedule_power_action(PowerAction::Shutdown, seconds);
    true
}

/// Schedules DFU, when the board has a DFU hook.
pub fn request_dfu(seconds: i32) -> bool {
    if !can_dfu() {
        return false;
    }
    schedule_power_action(PowerAction::Dfu, seconds);
    true
}

/// Schedules the bootloader's Bluetooth update mode, on boards that have it.
pub fn request_ble_dfu(seconds: i32) -> bool {
    if hook(&BLE_DFU).is_none() {
        return false;
    }
    schedule_power_action(PowerAction::BleDfu, seconds);
    true
}

/// Returns the queued power action once its deadline has passed.
pub fn power_action_due() -> Option<PowerAction> {
    if !RESET_PENDING.load(Ordering::Relaxed)
        || !oximesh_time::Millis::from_millis(now_ms()).deadline_passed(
            oximesh_time::Millis::from_millis(RESET_AT_MS.load(Ordering::Relaxed)),
        )
    {
        return None;
    }
    match POWER_ACTION.load(Ordering::Relaxed) {
        1 => Some(PowerAction::Reset),
        2 => Some(PowerAction::Shutdown),
        3 => Some(PowerAction::Dfu),
        4 => Some(PowerAction::BleDfu),
        _ => None,
    }
}

/// True when an admin-requested reset deadline has passed.
pub fn reset_due() -> bool {
    power_action_due() == Some(PowerAction::Reset)
}

fn run_power_hook(slot: &Hook<fn() -> !>) -> ! {
    if let Some(action) = hook(slot) {
        action();
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Resets the MCU through the platform hook. Does not return.
pub fn platform_reset() -> ! {
    run_power_hook(&RESET)
}

/// Powers the MCU off through the platform hook. Does not return.
pub fn platform_shutdown() -> ! {
    run_power_hook(&SHUTDOWN)
}

/// Enters the platform DFU path. Does not return.
pub fn platform_dfu() -> ! {
    run_power_hook(&DFU)
}

/// Enters the bootloader's Bluetooth update mode. Does not return.
pub fn platform_ble_dfu() -> ! {
    run_power_hook(&BLE_DFU)
}

/// Installs the platform clock callback. Must be called before using state.
pub fn set_clock(clock: fn() -> u32) {
    install(&CLOCK, clock);
}

/// Installs the platform logger callback.
pub fn set_logger(logger: fn(core::fmt::Arguments<'_>)) {
    install(&LOGGER, logger);
}

/// Milliseconds since boot, extended across the 32-bit wrap.
///
/// The platform clock is a 32-bit millisecond counter. Uptime and wall-clock
/// time must not jump backwards every 49.7 days, so this tracks wraps.
pub fn now_ms64() -> u64 {
    critical_section::with(|_| {
        let low = now_ms();
        let last = NOW_MS_LAST.load(Ordering::Relaxed);
        let mut high = NOW_MS_HIGH.load(Ordering::Relaxed);
        if low < last {
            high = high.wrapping_add(1);
            NOW_MS_HIGH.store(high, Ordering::Relaxed);
        }
        NOW_MS_LAST.store(low, Ordering::Relaxed);
        (u64::from(high) << 32) | u64::from(low)
    })
}

/// Milliseconds since boot.
pub fn now_ms() -> u32 {
    hook(&CLOCK).map_or(0, |clock| clock())
}

/// Whether this build carries its log lines (feature `log`: ESP32 always,
/// nRF only in TRACE builds). Without it every `logln!` and `state::log`
/// compiles to nothing, texts included: on a normal nRF image they only
/// reached defmt/RTT, which needs a debug probe, and cost 28 KB of flash
/// (the Wio, 2026-11-30). Faults and crash reports reach the phone through
/// `queue_log`, which this does not touch.
pub const LOG_ENABLED: bool = cfg!(feature = "log");

/// Logs only while no phone client owns the serial line; nothing at all,
/// arguments included, without the `log` feature.
#[inline(always)]
pub fn log(args: core::fmt::Arguments<'_>) {
    if LOG_ENABLED {
        log_out(args);
    }
}

#[inline(never)]
fn log_out(args: core::fmt::Arguments<'_>) {
    if PHONE_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if let Some(logger) = hook(&LOGGER) {
        logger(args);
    }
}

/// Marks the serial line as owned by the phone protocol.
pub fn set_phone_active(active: bool) {
    PHONE_ACTIVE.store(active, Ordering::Relaxed);
}

/// Updates the count of phone sessions that can receive live packets.
///
/// `PhoneSession` calls this only when its own streaming state changes, so a
/// session cannot inflate the count by polling.
pub fn set_phone_streaming(streaming: bool) {
    if streaming {
        // A phone that just connected gets the current faults, like a crash
        // report, and the warning of a key replaced at boot.
        crate::faults::request_replay();
        if LOW_ENTROPY_PENDING.swap(false, Ordering::Relaxed) {
            notify_phone(
                oximesh_proto::meshtastic::LogRecord_::Level::Warning,
                oximesh_phone::NotificationKind::LowEntropyKey,
                0,
                LOW_ENTROPY_WARNING,
            );
        }
        let _ = PHONE_STREAMING.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        });
    } else {
        let _ = PHONE_STREAMING.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            Some(value.saturating_sub(1))
        });
    }
}

/// Set when boot replaced a known low-entropy key: the next phone to connect
/// is told (C++ `keyIsLowEntropy` and `hasWarned`).
static LOW_ENTROPY_PENDING: AtomicBool = AtomicBool::new(false);

/// C++ `LOW_ENTROPY_WARNING`.
pub const LOW_ENTROPY_WARNING: &str = "Compromised keys were detected and regenerated.";

/// True when at least one phone session has completed the config handshake.
pub fn phone_streaming() -> bool {
    PHONE_STREAMING.load(Ordering::Relaxed) != 0
}

/// The next stored environment reading or status, from item `next` on, as
/// the packet a newly connected phone gets (C++ `popReplayPacket`; the
/// positions and device metrics are in the NodeInfo already).
#[cfg(feature = "module-status-message-rx")]
pub fn replay_packet(next: &mut usize) -> Option<MeshPacket> {
    use oximesh_mesh::payload::{encode_status_message, encode_telemetry};
    use oximesh_proto::meshtastic::{Telemetry, Telemetry_};
    let hop_limit = lora_config().hop_limit.min(7) as u8;
    critical_section::with(|cs| {
        let nodes = NODES.borrow(cs).borrow();
        loop {
            let index = *next;
            *next += 1;
            let environments = nodes.environments().len();
            let mut data = oximesh_proto::meshtastic::Data::default();
            let num = if index < environments {
                let (num, metrics) = nodes.environment().nth(index)?;
                let mut telemetry = Telemetry::default();
                if let Some(heard) = nodes.get(num).and_then(|node| node.last_heard_epoch) {
                    telemetry.time = heard;
                }
                telemetry.r#variant =
                    Some(Telemetry_::Variant::EnvironmentMetrics(metrics.clone()));
                if encode_telemetry(&telemetry, &mut data).is_err() {
                    continue;
                }
                num
            } else {
                let (num, status) = nodes.statuses().iter().nth(index - environments)?;
                if status.status.is_empty() || encode_status_message(status, &mut data).is_err() {
                    continue;
                }
                num
            };
            let Some(node) = nodes.get(num) else {
                continue;
            };
            return Some(replayed(node, data, hop_limit));
        }
    })
}

/// A stored value of `node` as if it had just been heard.
#[cfg(feature = "module-status-message-rx")]
fn replayed(
    node: &oximesh_mesh::NodeRecord,
    data: oximesh_proto::meshtastic::Data,
    hop_limit: u8,
) -> MeshPacket {
    let num = node.num.as_u32();
    let heard = node.last_heard_epoch.unwrap_or(0);
    // C++ `makeReplayPacketId`: the same value keeps its packet id.
    let mix = |hash: u32, value: u32| hash.wrapping_mul(2_654_435_761).wrapping_add(value);
    let id = mix(mix(num, heard), data.portnum.0 as u32).max(1);
    let (hop_start, hop_limit) = match node.hops_away {
        Some(hops) => (hop_limit, hop_limit.saturating_sub(hops)),
        None => (0, 0),
    };
    let mut packet = MeshPacket {
        r#from: num,
        r#to: u32::MAX,
        r#channel: node.channel,
        id,
        r#rx_snr: f32::from(node.snr_q4) / 4.0,
        hop_start,
        hop_limit,
        r#via_mqtt: node.via_mqtt,
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    if heard != 0 {
        packet.set_rx_time(heard);
    }
    packet
}

/// Removes the oldest backlogged text packet.
pub fn pop_text_backlog() -> Option<MeshPacket> {
    critical_section::with(|cs| TEXT_BACKLOG.borrow(cs).borrow_mut().pop_front())
}

/// Returns a text packet to the front of the backlog after a failed delivery.
pub fn push_text_backlog_front(packet: MeshPacket) {
    critical_section::with(|cs| {
        let mut backlog = TEXT_BACKLOG.borrow(cs).borrow_mut();
        // Full: make room at the back first, then the packet goes in front.
        // (Pushing first lost both this packet and the newest one, review
        // ND-14.) Inside the critical section nothing can refill the slot.
        if backlog.is_full() {
            let _ = backlog.pop_back();
        }
        let _ = backlog.push_front(packet);
    });
}

fn queue_text_backlog(packet: &MeshPacket) {
    critical_section::with(|cs| {
        let mut backlog = TEXT_BACKLOG.borrow(cs).borrow_mut();
        if backlog.push_back(packet.clone()).is_err() {
            let _ = backlog.pop_front();
            let _ = backlog.push_back(packet.clone());
        }
    });
}

/// Stores the stable device identifier used by the phone API.
pub fn set_device_id(id: &[u8]) {
    critical_section::with(|cs| {
        let mut stored = DEVICE_ID.borrow(cs).borrow_mut();
        stored.clear();
        let _ = stored.extend_from_slice(&id[..id.len().min(16)]);
    });
}

/// The last two bytes of the MAC address, as C++ `getMacAddr` gives them
/// (`dmac[4] << 8 | dmac[5]`), for `/nexus-mac` targets. `u32::MAX` until the
/// firmware sets it.
static MAC_SUFFIX: AtomicU32 = AtomicU32::new(u32::MAX);

/// Stores the MAC suffix (bytes 4 and 5 of the 6-byte MAC).
pub fn set_mac_suffix(suffix: u16) {
    MAC_SUFFIX.store(u32::from(suffix), Ordering::Relaxed);
}

/// The MAC suffix, or `None` on a firmware that never set it.
pub fn mac_suffix() -> Option<u16> {
    u16::try_from(MAC_SUFFIX.load(Ordering::Relaxed)).ok()
}

/// Copies the stable device identifier.
pub fn device_id() -> Vec<u8, 16> {
    critical_section::with(|cs| DEVICE_ID.borrow(cs).borrow().clone())
}

/// Publishes the BLE pairing PIN currently displayed by the host.
pub fn set_ble_pin(pin: Option<u32>) {
    critical_section::with(|cs| {
        *BLE_PIN.borrow(cs).borrow_mut() = pin;
    });
    SCREEN_WAKE.signal(());
}

/// Copies the BLE pairing PIN, if the host is waiting for one.
pub fn ble_pin() -> Option<u32> {
    critical_section::with(|cs| *BLE_PIN.borrow(cs).borrow())
}

/// Publishes whether a BLE pairing prompt is active.
pub fn set_ble_pairing(active: bool) {
    BLE_PAIRING.store(active, Ordering::Relaxed);
    if active {
        // A PIN nobody can read is useless, so a pairing prompt lights a
        // dark screen.
        request_screen_wake();
    } else {
        SCREEN_WAKE.signal(());
    }
}

/// True while the display should stay on the RADIO/PIN tab.
pub fn ble_pairing() -> bool {
    BLE_PAIRING.load(Ordering::Relaxed)
}

/// Replaces the in-memory BLE bond cache without writing flash.
#[cfg(feature = "ble")]
pub fn set_ble_bonds(bytes: &[u8]) {
    critical_section::with(|cs| {
        let mut stored = BLE_BONDS.borrow(cs).borrow_mut();
        stored.clear();
        let _ = stored.extend_from_slice(&bytes[..bytes.len().min(512)]);
    });
}

/// Replaces the BLE bond cache and asks the storage task to persist it.
#[cfg(feature = "ble")]
pub fn stage_ble_bonds(bytes: &[u8]) {
    set_ble_bonds(bytes);
    request_save(SaveRequest::BleBonds);
}

/// Copies the encoded BLE bond cache.
#[cfg(feature = "ble")]
pub fn ble_bonds() -> Vec<u8, 512> {
    critical_section::with(|cs| BLE_BONDS.borrow(cs).borrow().clone())
}

/// Requests a manual tab change from the user button.
pub fn request_next_screen() {
    NEXT_SCREEN_REQUEST.store(true, Ordering::Relaxed);
    SCREEN_WAKE.signal(());
}

/// Requests the previous status tab from the D-pad.
pub fn request_previous_screen() {
    PREVIOUS_SCREEN_REQUEST.store(true, Ordering::Relaxed);
    SCREEN_WAKE.signal(());
}

/// Takes a pending manual tab request.
pub fn take_screen_request() -> bool {
    NEXT_SCREEN_REQUEST.swap(false, Ordering::Relaxed)
}

/// Takes a pending previous-tab request.
pub fn take_previous_screen_request() -> bool {
    PREVIOUS_SCREEN_REQUEST.swap(false, Ordering::Relaxed)
}

/// Sleeps the display task until a screen request arrives or `max_ms`
/// passes, whichever is first.
pub async fn wait_for_screen_event(max_ms: u32) {
    embassy_futures::select::select(
        SCREEN_WAKE.wait(),
        embassy_time::Timer::after(embassy_time::Duration::from_millis(u64::from(max_ms))),
    )
    .await;
}

/// Milliseconds the display may sleep before its next periodic redraw.
/// Clamped to at least 10 ms so a late wakeup cannot spin the loop.
pub fn display_sleep_ms(now: u32, last_refresh: u32, refresh_ms: u32) -> u32 {
    refresh_ms
        .saturating_sub(now.wrapping_sub(last_refresh))
        .max(10)
}

/// Publishes WiFi state for the status screen.
pub fn set_wifi_status(connected: bool, ssid: &str, ip: [u8; 4]) {
    critical_section::with(|cs| {
        let mut status = WIFI_STATUS.borrow(cs).borrow_mut();
        status.connected = connected;
        status.ssid.clear();
        for character in ssid.chars().take(32) {
            let _ = status.ssid.push(character);
        }
        status.ip = ip;
        if !connected {
            status.rssi = None;
            status.bssid = None;
        }
    });
}

/// Records the access point we are associated with (`None` when it leaves).
pub fn set_wifi_bssid(bssid: Option<[u8; 6]>) {
    critical_section::with(|cs| WIFI_STATUS.borrow(cs).borrow_mut().bssid = bssid);
}

/// Records the last signal reading of the access point, in dBm.
pub fn set_wifi_rssi(rssi: Option<i8>) {
    critical_section::with(|cs| WIFI_STATUS.borrow(cs).borrow_mut().rssi = rssi);
}

/// Records the app connected to the TCP phone API, or `None` when it leaves.
pub fn set_wifi_app(app: Option<([u8; 4], u16)>) {
    critical_section::with(|cs| WIFI_STATUS.borrow(cs).borrow_mut().app = app);
}

/// Copies the last WiFi state for the status screen.
pub fn wifi_status() -> WifiStatus {
    critical_section::with(|cs| WIFI_STATUS.borrow(cs).borrow().clone())
}

/// Stores the last text message, truncated to the screen buffer.
pub fn set_last_message(text: &str) {
    critical_section::with(|cs| {
        let mut message = LAST_MESSAGE.borrow(cs).borrow_mut();
        message.clear();
        for character in text.chars().take(47) {
            let _ = message.push(character);
        }
    });
}

/// Copies the last text message for the UI.
pub fn last_message() -> String<48> {
    critical_section::with(|cs| LAST_MESSAGE.borrow(cs).borrow().clone())
}

/// The short name or id used for a peer on the status screens.
pub fn node_display_name(num: u32) -> String<8> {
    let mut name = String::<8>::new();
    critical_section::with(|cs| {
        if let Some(record) = NODES
            .borrow(cs)
            .borrow()
            .get(oximesh_mesh::NodeNum::from_u32(num))
        {
            let source = if record.user.short_name.is_empty() {
                record.user.long_name.as_str()
            } else {
                record.user.short_name.as_str()
            };
            for character in source.chars() {
                if name.push(character).is_err() {
                    break;
                }
            }
        }
    });
    if name.is_empty() {
        let _ = write!(name, "!{:04x}", num & 0xffff);
    }
    name
}

/// Records a received broadcast text message.
pub fn push_channel_message(from: u32, text: &str, channel: u8) {
    push_chat(&CHANNEL_CHAT, from, text, channel);
    // Mirrors PowerFSM EVENT_RECEIVED_MSG: a new text lights the screen.
    request_screen_wake();
}

/// Records a received direct text message.
pub fn push_direct_message(from: u32, text: &str) {
    push_chat(&DIRECT_CHAT, from, text, 0);
    request_screen_wake();
}

/// A broadcast text of before the reboot.
#[cfg(feature = "module-message-history")]
pub fn restore_channel_message(from: u32, text: &str, channel: u8) {
    push_chat(&CHANNEL_CHAT, from, text, channel);
}

/// A direct text of before the reboot.
#[cfg(feature = "module-message-history")]
pub fn restore_direct_message(from: u32, text: &str) {
    push_chat(&DIRECT_CHAT, from, text, 0);
}

/// Copies the received channel messages, newest first.
pub fn channel_messages() -> Vec<ChatEntry, CHAT_HISTORY> {
    snapshot_chat(&CHANNEL_CHAT)
}

/// Copies the received channel messages for one channel, newest first.
pub fn channel_messages_for(channel: u8) -> Vec<ChatEntry, CHAT_HISTORY> {
    let mut out = Vec::new();
    critical_section::with(|cs| {
        for entry in CHANNEL_CHAT.borrow(cs).borrow().iter().rev() {
            if entry.channel == channel && out.push(entry.clone()).is_err() {
                break;
            }
        }
    });
    out
}

/// Copies the received direct messages, newest first.
pub fn direct_messages() -> Vec<ChatEntry, CHAT_HISTORY> {
    snapshot_chat(&DIRECT_CHAT)
}

fn push_chat(
    history: &Mutex<RefCell<Deque<ChatEntry, CHAT_HISTORY>>>,
    from: u32,
    text: &str,
    channel: u8,
) {
    let mut entry = ChatEntry {
        from: node_display_name(from),
        text: String::new(),
        channel,
    };
    for character in text.chars() {
        if entry.text.push(character).is_err() {
            break;
        }
    }
    critical_section::with(|cs| {
        let mut history = history.borrow(cs).borrow_mut();
        if history.len() == CHAT_HISTORY {
            let _ = history.pop_front();
        }
        let _ = history.push_back(entry);
    });
}

fn snapshot_chat(
    history: &Mutex<RefCell<Deque<ChatEntry, CHAT_HISTORY>>>,
) -> Vec<ChatEntry, CHAT_HISTORY> {
    let mut out = Vec::new();
    critical_section::with(|cs| {
        for entry in history.borrow(cs).borrow().iter().rev() {
            if out.push(entry.clone()).is_err() {
                break;
            }
        }
    });
    out
}

/// Stores our position. The clock is set by the caller, from the sources
/// C++ takes time from (our GPS, the phone without a fixed position), never
/// from a stored or fixed position.
pub fn set_last_position(position: Position) {
    critical_section::with(|cs| {
        *LAST_POSITION.borrow(cs).borrow_mut() = Some(position);
    });
}

/// Installs an optional boot-trace sink.
pub fn set_trace_sink(sink: fn(&'static str)) {
    install(&TRACE_SINK, sink);
}

/// Emits a boot-trace stage when a sink is installed.
pub fn trace(message: &'static str) {
    if let Some(sink) = hook(&TRACE_SINK) {
        sink(message);
    }
}

/// Records the board and build facts for `HW` and `COMPILATION`.
pub fn set_board_info(info: BoardInfo) {
    critical_section::with(|cs| *BOARD_INFO.borrow(cs).borrow_mut() = info);
}

/// The board and build facts reported at boot.
pub fn board_info() -> BoardInfo {
    critical_section::with(|cs| *BOARD_INFO.borrow(cs).borrow())
}

/// Records the platform reset/boot cause for `SYS`.
pub fn set_boot_reason(reason: &'static str) {
    critical_section::with(|cs| {
        *BOOT_REASON.borrow(cs).borrow_mut() = Some(reason);
    });
}

/// Copies the platform reset/boot cause.
pub fn boot_reason() -> Option<&'static str> {
    critical_section::with(|cs| *BOOT_REASON.borrow(cs).borrow())
}

/// Updates heap usage from the platform allocator.
pub fn set_memory_stats(used: usize, total: usize, free: usize) {
    critical_section::with(|cs| {
        let mut stats = MEMORY.borrow(cs).borrow_mut();
        stats.used = used;
        stats.total = total;
        stats.free = free;
        stats.high_water = stats.high_water.max(used);
    });
}

/// Copies the latest heap statistics.
pub fn memory_stats() -> MemoryStats {
    critical_section::with(|cs| *MEMORY.borrow(cs).borrow())
}

static MCU_FACTS: Mutex<core::cell::Cell<Option<oximesh_nexus::McuFacts>>> =
    Mutex::new(core::cell::Cell::new(None));

/// Records the chip facts the board read at boot (`MCUINFO`).
pub fn set_mcu_facts(facts: oximesh_nexus::McuFacts) {
    critical_section::with(|cs| MCU_FACTS.borrow(cs).set(Some(facts)));
}

/// The chip facts, once the board reported them.
pub fn mcu_facts() -> Option<oximesh_nexus::McuFacts> {
    critical_section::with(|cs| MCU_FACTS.borrow(cs).get())
}

/// Sets the fixed RAM layout measured at boot.
pub fn set_ram_layout(
    static_used: usize,
    stack_total: usize,
    s140_reserved: usize,
    app_total: usize,
) {
    critical_section::with(|cs| {
        let mut stats = RAM_STATS.borrow(cs).borrow_mut();
        stats.static_used = static_used;
        stats.stack_total = stack_total;
        stats.s140_reserved = s140_reserved;
        stats.app_total = app_total;
    });
}

/// Updates the stack high-water measurement.
pub fn set_stack_stats(used: usize, total: usize) {
    critical_section::with(|cs| {
        let mut stats = RAM_STATS.borrow(cs).borrow_mut();
        stats.stack_used = used;
        stats.stack_total = total;
    });
}

/// Copies the RAM partition/high-water statistics.
pub fn ram_stats() -> RamStats {
    critical_section::with(|cs| *RAM_STATS.borrow(cs).borrow())
}

/// Updates the chip temperature in tenths of a degree Celsius.
pub fn set_cpu_temp_celsius(tenths: i16) {
    CPU_TEMP_TENTHS.store(i32::from(tenths), Ordering::Relaxed);
}

/// Latest chip temperature in tenths of a degree Celsius.
pub fn cpu_temp_tenths() -> Option<i16> {
    let value = CPU_TEMP_TENTHS.load(Ordering::Relaxed);
    (value != CPU_TEMP_UNKNOWN).then_some(value as i16)
}

/// Updates battery telemetry from a platform sensor.
pub fn set_battery(level: u8, voltage_mv: u32) {
    critical_section::with(|cs| {
        let mut telemetry = DEVICE_TELEMETRY.borrow(cs).borrow_mut();
        telemetry.battery_level = Some(level.min(100));
        telemetry.voltage_mv = Some(voltage_mv);
    });
}

/// Updates channel/airtime telemetry.
pub fn set_airtime(channel_utilization: f32, air_util_tx: f32) {
    critical_section::with(|cs| {
        let mut telemetry = DEVICE_TELEMETRY.borrow(cs).borrow_mut();
        telemetry.channel_utilization = Some(channel_utilization);
        telemetry.air_util_tx = Some(air_util_tx);
    });
}

/// Copies the current device telemetry.
pub fn device_telemetry() -> DeviceTelemetry {
    critical_section::with(|cs| *DEVICE_TELEMETRY.borrow(cs).borrow())
}

/// Sets or clears environment telemetry.
pub fn set_environment(metrics: Option<EnvironmentMetrics>) {
    critical_section::with(|cs| {
        *ENVIRONMENT.borrow(cs).borrow_mut() = metrics;
    });
}

/// Updates the current environment telemetry in place.
///
/// Independent sensor loops use this so one sensor does not erase values from
/// another.
pub fn update_environment(update: impl FnOnce(&mut EnvironmentMetrics)) {
    critical_section::with(|cs| {
        let mut slot = ENVIRONMENT.borrow(cs).borrow_mut();
        let metrics = slot.get_or_insert_with(EnvironmentMetrics::default);
        update(metrics);
    });
}

/// Copies the latest environment telemetry.
pub fn environment() -> Option<EnvironmentMetrics> {
    critical_section::with(|cs| ENVIRONMENT.borrow(cs).borrow().clone())
}

/// Sets or clears power telemetry.
pub fn set_power_metrics(metrics: Option<PowerMetrics>) {
    critical_section::with(|cs| {
        *POWER_METRICS.borrow(cs).borrow_mut() = metrics;
    });
}

/// Updates the current power telemetry in place.
///
/// Multiple power channels can share the same snapshot without one sensor
/// erasing another channel's readings.
pub fn update_power_metrics(update: impl FnOnce(&mut PowerMetrics)) {
    critical_section::with(|cs| {
        let mut slot = POWER_METRICS.borrow(cs).borrow_mut();
        let metrics = slot.get_or_insert_with(PowerMetrics::default);
        update(metrics);
    });
}

/// Copies the latest power telemetry.
pub fn power_metrics() -> Option<PowerMetrics> {
    critical_section::with(|cs| *POWER_METRICS.borrow(cs).borrow())
}

/// Raw pin access for Nexus `GPIO`, given by the platform. Pins the board
/// uses are refused with [`GpioError::Reserved`].
pub trait GpioDriver: Sync {
    /// Makes `pin` an input with pull-up and reads it.
    fn read(&self, pin: u8) -> Result<bool, oximesh_nexus::context::GpioError>;
    /// Reads `pin` without changing its mode (the watch; C++ `digitalRead`).
    fn level(&self, pin: u8) -> Result<bool, oximesh_nexus::context::GpioError>;
    /// Makes `pin` an output at `high`.
    fn write(&self, pin: u8, high: bool) -> Result<(), oximesh_nexus::context::GpioError>;
    /// Sets `pin`'s mode.
    fn mode(
        &self,
        pin: u8,
        mode: oximesh_nexus::context::GpioMode,
    ) -> Result<(), oximesh_nexus::context::GpioError>;
}

static GPIO_DRIVER: Mutex<core::cell::Cell<Option<&'static dyn GpioDriver>>> =
    Mutex::new(core::cell::Cell::new(None));
/// Last levels of the watched pins (C++ `gpio_watch_prev`).
static GPIO_WATCH_PREV: Mutex<core::cell::Cell<u64>> = Mutex::new(core::cell::Cell::new(0));

/// Registers the platform's pin access.
pub fn set_gpio_driver(driver: &'static dyn GpioDriver) {
    critical_section::with(|cs| GPIO_DRIVER.borrow(cs).set(Some(driver)));
}

/// The platform's pin access, if it has one.
pub fn gpio_driver() -> Option<&'static dyn GpioDriver> {
    critical_section::with(|cs| GPIO_DRIVER.borrow(cs).get())
}

/// Runs `f` on the watched pins' last levels.
pub fn with_gpio_watch_prev<R>(f: impl FnOnce(&mut u64) -> R) -> R {
    critical_section::with(|cs| {
        let cell = GPIO_WATCH_PREV.borrow(cs);
        let mut value = cell.get();
        let result = f(&mut value);
        cell.set(value);
        result
    })
}

/// The board has external flash for Nexus `EXT` (its task is running).
static EXT_STORAGE: AtomicBool = AtomicBool::new(false);

/// Called by the board's external-flash task when it starts.
pub fn set_ext_storage_present() {
    EXT_STORAGE.store(true, Ordering::Relaxed);
}

/// True when the board runs an external-flash task.
pub fn ext_storage_present() -> bool {
    EXT_STORAGE.load(Ordering::Relaxed)
}

/// Hibernating after a `VOLT` HIB rule (C++ `is_hibernating`).
static HIBERNATING: AtomicBool = AtomicBool::new(false);
/// The platform can deep sleep with a timer wake (ESP32).
static DEEP_SLEEP_SUPPORTED: AtomicBool = AtomicBool::new(false);
/// A deep sleep the platform should enter, in milliseconds (0: none).
static DEEP_SLEEP_MS: AtomicU32 = AtomicU32::new(0);
/// `VOLT` debounce and trigger state.
static VOLT_RUNTIME: Mutex<core::cell::Cell<oximesh_nexus::commands::volt::Runtime>> = Mutex::new(
    core::cell::Cell::new(oximesh_nexus::commands::volt::Runtime::new()),
);

/// Hibernating after a `VOLT` HIB rule.
pub fn hibernating() -> bool {
    HIBERNATING.load(Ordering::Relaxed)
}

/// Starts or ends hibernation (the platform keeps it through deep sleep).
pub fn set_hibernating(on: bool) {
    HIBERNATING.store(on, Ordering::Relaxed);
}

/// Called by a platform that can deep sleep with a timer wake.
pub fn set_deep_sleep_supported() {
    DEEP_SLEEP_SUPPORTED.store(true, Ordering::Relaxed);
}

/// True when the platform can deep sleep with a timer wake.
pub fn deep_sleep_supported() -> bool {
    DEEP_SLEEP_SUPPORTED.load(Ordering::Relaxed)
}

/// Asks the platform to deep sleep for `ms` (it wakes by resetting).
pub fn request_deep_sleep(ms: u32) {
    DEEP_SLEEP_MS.store(ms.max(1), Ordering::Relaxed);
}

/// The deep sleep asked for, if any (the platform's sleep task).
pub fn take_deep_sleep_request() -> Option<u32> {
    match DEEP_SLEEP_MS.swap(0, Ordering::Relaxed) {
        0 => None,
        ms => Some(ms),
    }
}

/// Runs `f` on the `VOLT` debounce state.
pub fn with_volt_runtime<R>(f: impl FnOnce(&mut oximesh_nexus::commands::volt::Runtime) -> R) -> R {
    critical_section::with(|cs| {
        let cell = VOLT_RUNTIME.borrow(cs);
        let mut runtime = cell.get();
        let result = f(&mut runtime);
        cell.set(runtime);
        result
    })
}

/// Devices the boot-time I2C scan found (`SENSORS`).
static I2C_DEVICES: Mutex<RefCell<heapless::Vec<oximesh_nexus::context::I2cDevice, 16>>> =
    Mutex::new(RefCell::new(heapless::Vec::new()));

/// Records a device the boot-time I2C scan found.
pub fn add_i2c_device(address: u8, name: &'static str) {
    critical_section::with(|cs| {
        let _ = I2C_DEVICES
            .borrow(cs)
            .borrow_mut()
            .push(oximesh_nexus::context::I2cDevice { address, name });
    });
}

/// The devices the boot-time I2C scan found.
pub fn i2c_devices() -> heapless::Vec<oximesh_nexus::context::I2cDevice, 16> {
    critical_section::with(|cs| I2C_DEVICES.borrow(cs).borrow().clone())
}

/// Stores the latest GNSS receiver status.
pub fn set_gps_status(status: GpsStatus) {
    critical_section::with(|cs| {
        *GPS_STATUS.borrow(cs).borrow_mut() = status;
    });
}

/// Copies the latest GNSS receiver status.
pub fn gps_status() -> GpsStatus {
    critical_section::with(|cs| *GPS_STATUS.borrow(cs).borrow())
}

/// Whether the GPS is powered and its fixes used: C++ `gps_mode` ENABLED
/// (DISABLED and NOT_PRESENT keep it off). Set from the config at boot and
/// on every config change; the triple press flips the mode.
static GPS_ON: AtomicBool = AtomicBool::new(true);

/// `gps_mode` is ENABLED, with C++ NodeDB's conversion of the deprecated
/// `gps_enabled` (true becomes ENABLED). No position config: DISABLED.
fn gps_mode_on(config: &mut LocalConfig) -> bool {
    use oximesh_proto::meshtastic::Config_::PositionConfig_::GpsMode;
    let Some(position) = config.mut_position() else {
        return false;
    };
    if position.gps_enabled {
        position.set_gps_mode(GpsMode::Enabled);
        position.gps_enabled = false;
    }
    *position.gps_mode() == GpsMode::Enabled
}

/// Powers the GPS up or down; switching it off clears our position unless
/// it is fixed (C++ AdminModule on a position config change).
fn switch_gps(on: bool, fixed: bool) {
    let was_on = GPS_ON.swap(on, Ordering::Relaxed);
    if was_on == on {
        return;
    }
    if was_on && !fixed {
        critical_section::with(|cs| {
            *LAST_POSITION.borrow(cs).borrow_mut() = None;
        });
        mark_nodes_dirty();
    }
    GPS_POWER_CHANGED.signal(());
}

/// Tells the board's GPS power lines that [`gps_on`] changed.
pub static GPS_POWER_CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

static GPS_FITTED: AtomicBool = AtomicBool::new(false);

/// The board has a GPS whose power the firmware drives (C++ `gps` exists).
pub fn set_gps_fitted() {
    GPS_FITTED.store(true, Ordering::Relaxed);
}

/// See [`set_gps_fitted`].
pub fn gps_fitted() -> bool {
    GPS_FITTED.load(Ordering::Relaxed)
}

/// True while the GPS runs (see [`toggle_gps`]).
pub fn gps_on() -> bool {
    GPS_ON.load(Ordering::Relaxed)
}

/// The button's GPS toggle (C++ `INPUT_BROKER_GPS_TOGGLE`,
/// `GPS::toggleGpsMode`): switching off clears the local position unless it
/// is fixed, then flips `gps_mode` between ENABLED and DISABLED and powers the
/// receiver down or up. As C++, the mode is not saved.
pub fn toggle_gps() {
    use oximesh_proto::meshtastic::Config_::PositionConfig_::GpsMode;
    // C++ `if (gps)`: nothing to toggle on a board without one.
    if !GPS_FITTED.load(Ordering::Relaxed) {
        return;
    }
    let mut config = config();
    if config.position().is_none() {
        config.set_position(Default::default());
    }
    // C++ toggleGpsMode: ENABLED and DISABLED swap; NOT_PRESENT stays.
    let was_on = match config.position().map(|position| *position.gps_mode()) {
        Some(GpsMode::Enabled) => true,
        Some(GpsMode::Disabled) | None => false,
        Some(_) => return,
    };
    if let Some(position) = config.mut_position() {
        position.set_gps_mode(if was_on {
            GpsMode::Disabled
        } else {
            GpsMode::Enabled
        });
    }
    // Switches the GPS (and clears a non-fixed position when off).
    set_config(config);
    // C++ `playGPSDisableBeep` / `playGPSEnableBeep`.
    crate::system_sound::play(if was_on {
        crate::system_sound::Sound::GpsOff
    } else {
        crate::system_sound::Sound::GpsOn
    });
}

/// The button's ping (C++ `INPUT_BROKER_SEND_PING`,
/// `MeshService::trySendPosition`): our position to everyone, or our NodeInfo
/// when we have no position. Unlike C++ it does not ask for replies (Jenny,
/// 2026-12-17).
pub fn send_ping() {
    // C++ `trySendPosition`: the primary channel when it shares positions,
    // else the first that does, cut to its precision.
    let channels = channels().channels;
    let channel = if crate::position::precision_for_channel(&channels, 0) != 0 {
        Some(0)
    } else {
        crate::position::position_channel(&channels)
    };
    if let (Some(position), Some(channel)) = (last_position(), channel) {
        let mut data = oximesh_proto::meshtastic::Data::default();
        let precision = crate::position::precision_for_channel(&channels, channel);
        if oximesh_mesh::payload::encode_position(&position, &mut data).is_ok()
            && crate::position::cut_data(&mut data, precision)
        {
            let _ = RADIO_COMMANDS.try_send(RadioCommand::SendOnChannel(data, channel as u8));
            return;
        }
    }
    let _ = RADIO_COMMANDS.try_send(RadioCommand::SendNodeInfo);
}

/// Copies the last phone-supplied position.
pub fn last_position() -> Option<Position> {
    critical_section::with(|cs| *LAST_POSITION.borrow(cs).borrow())
}

/// The position settings for `crate::position::Scheduler`, with C++'s
/// defaults (`default_broadcast_interval_secs`: 12 h for routers, else 1 h).
pub fn position_settings(
    role: oximesh_proto::meshtastic::Config_::DeviceConfig_::Role,
    precision: u32,
    configured_precision: u32,
) -> crate::position::Settings {
    use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;
    let config = with_state(|state| state.config.position().cloned().unwrap_or_default());
    let default_secs = if matches!(role, Role::Router | Role::RouterLate) {
        12 * 60 * 60
    } else {
        60 * 60
    };
    let secs = if config.position_broadcast_secs == 0 {
        default_secs
    } else {
        config.position_broadcast_secs
    };
    crate::position::Settings {
        interval_ms: secs.saturating_mul(1000),
        fixed: config.fixed_position,
        role,
        smart: config.position_broadcast_smart_enabled,
        smart_distance_m: config.broadcast_smart_minimum_distance,
        smart_interval_secs: config.broadcast_smart_minimum_interval_secs,
        precision,
        configured_precision,
    }
}

/// Configured position broadcast interval, in seconds.
pub fn position_interval_secs() -> u32 {
    with_state(|state| {
        state
            .config
            .position()
            .map(|position| position.position_broadcast_secs)
            .unwrap_or(0)
    })
}

/// Human-readable LoRa region for the status screen.
pub fn region_name() -> &'static str {
    use oximesh_proto::meshtastic::Config_::LoRaConfig_::RegionCode;
    with_state(|state| {
        match state
            .config
            .lora()
            .map(|lora| lora.region)
            .unwrap_or(RegionCode::Unset)
        {
            RegionCode::Eu868 => "EU868",
            RegionCode::Us => "US",
            RegionCode::Eu433 => "EU433",
            RegionCode::Cn => "CN",
            RegionCode::Jp => "JP",
            RegionCode::Anz => "ANZ",
            RegionCode::Kr => "KR",
            RegionCode::Tw => "TW",
            RegionCode::Ru => "RU",
            RegionCode::In => "IN",
            RegionCode::Nz865 => "NZ865",
            RegionCode::Th => "TH",
            RegionCode::Lora24 => "2.4G",
            _ => "OTHER",
        }
    })
}

/// True when channel slot `index` is an AEAD channel (C++
/// `Channels::isAEADEnabled`).
pub fn channel_is_aead(index: usize) -> bool {
    with_state(|state| {
        state
            .channel_table
            .key_for(index)
            .is_some_and(|key| key.is_aead())
    })
}

/// Received packet signature policy (0 compatible, 1 balanced, 2 strict).
pub fn signature_policy() -> i32 {
    with_state(|state| {
        state
            .config
            .security()
            .map(|security| security.packet_signature_policy.0)
            .unwrap_or(0)
    })
}

/// Configured NodeInfo broadcast interval, in seconds.
pub fn node_info_interval_secs() -> u32 {
    with_state(|state| node_info_interval_in(&state.config))
}

/// C++ `default_node_info_broadcast_secs`: 3 hours, for a 0 (unset)
/// `node_info_broadcast_secs`. (It was 60 s here: an old config with 0
/// broadcast our NodeInfo every minute, V4 2026-12-03.)
const DEFAULT_NODE_INFO_SECS: u32 = 3 * 60 * 60;

/// C++ `Default::getConfiguredOrDefaultMs(node_info_broadcast_secs,
/// default_node_info_broadcast_secs)`.
fn node_info_interval_in(config: &LocalConfig) -> u32 {
    match config
        .device()
        .map(|device| device.node_info_broadcast_secs)
    {
        Some(secs) if secs > 0 => secs,
        _ => DEFAULT_NODE_INFO_SECS,
    }
}

/// Configured screen carousel interval.
///
/// A missing display config means the firmware default of ten seconds. An
/// explicit zero disables automatic rotation.
pub fn auto_screen_carousel_secs() -> u32 {
    with_state(|state| {
        state
            .config
            .display()
            .map(|display| display.auto_screen_carousel_secs)
            .unwrap_or(10)
    })
}

/// Screen-on time with power saving on when `display.screen_on_secs` is 0.
/// Mirrors `default_screen_on_secs` (non-router) in Nexus v2.8.202 `Default.h`.
pub const DEFAULT_SCREEN_ON_SECS: u32 = 10 * 60;

/// The longest the screen stays lit without activity, whatever is set: an
/// OLED that is never switched off burns in. It is also the time without
/// power saving when `display.screen_on_secs` is 0. The apps' "Always on"
/// is a very large `screen_on_secs`; it ends here too.
pub const MAX_SCREEN_ON_SECS: u32 = 60 * 60;

/// True when the user enabled `power.is_power_saving`. Off by default.
pub fn power_saving() -> bool {
    with_state(|state| {
        state
            .config
            .power()
            .map(|power| power.is_power_saving)
            .unwrap_or(false)
    })
}

/// How long the screen stays lit after the last activity. It always goes
/// dark in the end, with or without power saving: `display.screen_on_secs`
/// as upstream applies it.
pub fn screen_timeout_ms() -> u32 {
    let configured = with_state(|state| {
        state
            .config
            .display()
            .map(|display| display.screen_on_secs)
            .unwrap_or(0)
    });
    screen_on_ms(configured, power_saving())
}

/// Converts `display.screen_on_secs` to milliseconds. A set time is
/// followed, up to one hour. 0 (not set) is the upstream default with power
/// saving on, like `Default::getConfiguredOrDefaultMs()`, and one hour
/// without.
pub fn screen_on_ms(configured_secs: u32, power_saving: bool) -> u32 {
    let secs = match configured_secs {
        0 if power_saving => DEFAULT_SCREEN_ON_SECS,
        0 => MAX_SCREEN_ON_SECS,
        secs => secs.min(MAX_SCREEN_ON_SECS),
    };
    secs * 1_000
}

/// Asks the display to light up without changing the tab.
pub fn request_screen_wake() {
    SCREEN_WAKE_REQUEST.store(true, Ordering::Relaxed);
    SCREEN_WAKE.signal(());
}

/// Takes a pending wake-only request.
pub fn take_screen_wake_request() -> bool {
    SCREEN_WAKE_REQUEST.swap(false, Ordering::Relaxed)
}

/// Publishes whether the panel is currently switched off.
pub fn set_screen_dark(dark: bool) {
    SCREEN_DARK.store(dark, Ordering::Relaxed);
}

/// True while the panel is switched off by the screen timeout.
pub fn screen_dark() -> bool {
    SCREEN_DARK.load(Ordering::Relaxed)
}

/// Screen-timeout state for the display task, kept free of hardware so the
/// rules can be tested on the host.
#[derive(Clone, Copy, Debug)]
pub struct ScreenPower {
    lit: bool,
    last_activity: u32,
}

impl ScreenPower {
    /// Starts lit, as at boot.
    pub const fn new(now: u32) -> Self {
        Self {
            lit: true,
            last_activity: now,
        }
    }

    /// True while the panel should be on.
    pub fn is_lit(&self) -> bool {
        self.lit
    }

    /// Records user or message activity. Returns `true` when this activity
    /// woke a dark screen, so the caller can swallow the action that woke it.
    pub fn activity(&mut self, now: u32) -> bool {
        let woke = !self.lit;
        self.lit = true;
        self.last_activity = now;
        woke
    }

    /// Applies the timeout and returns whether the panel should be on.
    pub fn update(&mut self, now: u32, timeout_ms: u32) -> bool {
        if self.lit && now.wrapping_sub(self.last_activity) >= timeout_ms {
            self.lit = false;
        }
        self.lit
    }
}

/// Configured node status string, when the optional module has one.
#[cfg(feature = "module-status-message")]
pub fn status_message() -> Option<String<80>> {
    with_state(|state| {
        let config = state.module_config.statusmessage()?;
        (!config.node_status.is_empty()).then(|| config.node_status.clone())
    })
}

/// What a MeshBeacon needs from the node: its config, the running LoRa
/// config, the primary channel and `owner.is_licensed`; `None` while
/// broadcasting is off or the node is CLIENT_HIDDEN (as C++).
#[cfg(feature = "module-mesh-beacon")]
pub fn mesh_beacon_setup() -> Option<(
    oximesh_proto::meshtastic::ModuleConfig_::MeshBeaconConfig,
    oximesh_proto::meshtastic::Config_::LoRaConfig,
    u8,
    bool,
)> {
    with_state(|state| {
        let config = state.module_config.mesh_beacon()?;
        let hidden = state.config.device.role
            == oximesh_proto::meshtastic::Config_::DeviceConfig_::Role::ClientHidden;
        if config.flags & crate::mesh_beacon::FLAG_BROADCAST == 0 || hidden {
            return None;
        }
        let primary = state
            .channel_table
            .primary()
            .map_or(0, |entry| entry.index as u8);
        Some((
            config.clone(),
            state.config.lora.clone(),
            primary,
            state.owner.is_licensed,
        ))
    })
}

/// Tests: the LoRa config, at once.
#[cfg(test)]
pub fn test_set_lora(lora: oximesh_proto::meshtastic::Config_::LoRaConfig) {
    with_state_mut(|state| state.config.lora = lora);
}

/// The running LoRa config (for checking a MeshBeacon config the app sets).
pub fn lora_config() -> oximesh_proto::meshtastic::Config_::LoRaConfig {
    with_state(|state| state.config.lora.clone())
}

/// The running traffic management config.
#[cfg(feature = "module-traffic-management")]
pub fn traffic_management_config(
) -> oximesh_proto::meshtastic::ModuleConfig_::TrafficManagementConfig {
    with_state(|state| crate::modules::traffic_management_config(&state.module_config))
}

/// Neighbour-info settings when the module is enabled.
///
/// The C++ module enforces a four-hour minimum interval.
pub fn neighbor_info_settings() -> Option<(u32, bool)> {
    with_state(|state| {
        let config = state.module_config.neighbor_info()?;
        if !config.enabled {
            return None;
        }
        Some((
            config.update_interval.max(14_400),
            config.transmit_over_lora,
        ))
    })
}

/// Whether environment measurement collection is enabled.
pub fn environment_measurement_enabled() -> bool {
    with_state(|state| {
        state
            .module_config
            .telemetry()
            .is_some_and(|telemetry| telemetry.environment_measurement_enabled)
    })
}

/// Whether power measurement collection is enabled.
pub fn power_measurement_enabled() -> bool {
    with_state(|state| {
        state
            .module_config
            .telemetry()
            .is_some_and(|telemetry| telemetry.power_measurement_enabled)
    })
}

/// A sensor telemetry interval in seconds; 0 is C++'s
/// `default_telemetry_broadcast_interval_secs` (`getConfiguredOrDefaultMs`):
/// an hour, 12 hours on a router.
fn sensor_interval_secs(
    of: fn(&oximesh_proto::meshtastic::ModuleConfig_::TelemetryConfig) -> u32,
) -> u32 {
    with_state(|state| {
        let configured = state.module_config.telemetry().map(of).unwrap_or(0);
        if configured != 0 {
            return configured;
        }
        let role = state.config.device().map(|device| device.role);
        crate::role_defaults::if_router(role.unwrap_or_default(), 12 * 3600, 3600)
    })
}

/// Environment telemetry interval, in seconds.
pub fn environment_interval_secs() -> u32 {
    sensor_interval_secs(|telemetry| telemetry.environment_update_interval)
}

/// Power telemetry interval, in seconds.
pub fn power_interval_secs() -> u32 {
    sensor_interval_secs(|telemetry| telemetry.power_update_interval)
}

/// Configured device telemetry interval, in seconds.
pub fn telemetry_interval_secs() -> u32 {
    with_state(|state| {
        state
            .module_config
            .telemetry()
            .map(|telemetry| telemetry.device_update_interval)
            .unwrap_or(0)
    })
}

/// Queues a short diagnostic line for the phone transports.
pub fn queue_log(text: &str) {
    let mut message = String::new();
    for character in text.chars().take(63) {
        let _ = message.push(character);
    }
    let _ = PHONE_EVENTS.try_send(PhoneEvent::Log(message.clone()));
    #[cfg(feature = "ble")]
    {
        let _ = BLE_EVENTS.try_send(PhoneEvent::Log(message.clone()));
    }
    #[cfg(feature = "wifi")]
    {
        let _ = WIFI_EVENTS.try_send(PhoneEvent::Log(message));
    }
}

/// Sends a warning to every phone app (C++ `sendClientNotification`), and
/// logs it. Live only: an app that connects later does not get it.
pub fn notify_phone(
    level: oximesh_proto::meshtastic::LogRecord_::Level,
    kind: oximesh_phone::NotificationKind,
    reply_id: u32,
    text: &str,
) {
    let mut message = heapless::String::new();
    for character in text.chars() {
        if message.push(character).is_err() {
            break;
        }
    }
    log(format_args!("notify: {text}"));
    let notice = oximesh_phone::Notification {
        reply_id,
        time: epoch_now().unwrap_or(0),
        level,
        text: message,
        kind,
    };
    let _ = PHONE_EVENTS.try_send(PhoneEvent::Notice(notice.clone()));
    #[cfg(feature = "ble")]
    {
        let _ = BLE_EVENTS.try_send(PhoneEvent::Notice(notice.clone()));
    }
    #[cfg(feature = "wifi")]
    {
        let _ = WIFI_EVENTS.try_send(PhoneEvent::Notice(notice));
    }
}

/// XModem packets from the app, for the storage task.
#[cfg(feature = "xmodem")]
static XMODEM_IN: embassy_sync::channel::Channel<
    CriticalSectionRawMutex,
    oximesh_proto::meshtastic::XModem,
    2,
> = embassy_sync::channel::Channel::new();

/// An XModem packet from the app: the storage task answers it.
#[cfg(feature = "xmodem")]
pub fn queue_xmodem(packet: oximesh_proto::meshtastic::XModem) {
    if XMODEM_IN.try_send(packet).is_ok() {
        request_save(SaveRequest::Xmodem);
    }
}

/// Storage task: answers the waiting XModem packets.
#[cfg(feature = "xmodem")]
pub fn run_xmodem(files: &mut dyn oximesh_store::lfs::Files) {
    while let Ok(packet) = XMODEM_IN.try_receive() {
        if let Some(answer) = crate::xmodem::handle(&packet, files) {
            let _ = PHONE_EVENTS.try_send(PhoneEvent::Xmodem(answer.clone()));
            #[cfg(feature = "ble")]
            {
                let _ = BLE_EVENTS.try_send(PhoneEvent::Xmodem(answer.clone()));
            }
            #[cfg(feature = "wifi")]
            {
                let _ = WIFI_EVENTS.try_send(PhoneEvent::Xmodem(answer));
            }
        }
    }
}

/// Wakes every phone session so it sends queued output (an empty log line
/// carries no record).
pub fn wake_phones() {
    queue_log("");
}

/// C++ `stampRxTime`: a packet for the phone carries the wall-clock time it
/// was received or made, when the clock is set; one stamped already (MQTT,
/// the raw tunnel) keeps its own.
fn stamp_rx_time(packet: &mut MeshPacket, now: Option<u32>) {
    if packet.rx_time().is_none() {
        if let Some(epoch) = now {
            packet.set_rx_time(epoch);
        }
    }
}

/// Tells the phone that its packet `request_id` never went out: a Routing
/// NAK with `reason` (C++ `abortSendAndNak`).
pub fn queue_phone_nak(
    request_id: u32,
    channel: u8,
    reason: oximesh_proto::meshtastic::Routing_::Error,
) {
    queue_phone_packet(MeshPacket {
        from: our_num(),
        to: our_num(),
        channel,
        id: next_packet_id(),
        payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(
            oximesh_mesh::payload::nak_data(request_id, reason),
        )),
        ..MeshPacket::default()
    });
}

/// Sends a received packet to every active phone transport.
///
/// Text packets are also retained when no phone is streaming, mirroring the
/// C++ `toPhoneQueue`. Other ports keep the original live-only delivery until
/// their modules move onto the shared queue.
pub fn queue_phone_packet(mut packet: MeshPacket) {
    stamp_rx_time(&mut packet, epoch_now());
    let is_text = matches!(
        packet.payload_variant.as_ref(),
        Some(MeshPacket_::PayloadVariant::Decoded(data)) if data.portnum == PortNum::TextMessageApp
    );
    if is_text && !phone_streaming() {
        queue_text_backlog(&packet);
    }
    let _ = PHONE_EVENTS.try_send(PhoneEvent::Packet(packet.clone()));
    #[cfg(feature = "ble")]
    {
        let _ = BLE_EVENTS.try_send(PhoneEvent::Packet(packet.clone()));
    }
    #[cfg(feature = "wifi")]
    {
        let _ = WIFI_EVENTS.try_send(PhoneEvent::Packet(packet));
    }
}

#[cfg(test)]
mod tests {

    /// C++ `getConfiguredOrDefaultMs`: a fresh config holds 0, and a sensor
    /// that was only switched on is still read and sent.
    #[test]
    fn a_sensor_interval_of_zero_is_the_role_default() {
        use oximesh_proto::meshtastic::Config_::DeviceConfig_::Role;
        let (config, modules) = (super::config(), super::module_config());
        let set = |role, seconds| {
            let mut device = config.device().cloned().unwrap_or_default();
            device.role = role;
            let mut changed = config.clone();
            changed.set_device(device);
            super::set_config(changed);
            let mut telemetry = modules.telemetry().cloned().unwrap_or_default();
            telemetry.power_update_interval = seconds;
            telemetry.environment_update_interval = seconds;
            let mut changed = modules.clone();
            changed.set_telemetry(telemetry);
            super::set_module_config(changed);
            (
                super::power_interval_secs(),
                super::environment_interval_secs(),
            )
        };
        assert_eq!(set(Role::Client, 0), (3600, 3600));
        assert_eq!(set(Role::Router, 0), (43_200, 43_200));
        assert_eq!(set(Role::Router, 900), (900, 900));
        super::set_config(config);
        super::set_module_config(modules);
    }

    #[test]
    fn long_power_delays_are_capped_not_wrapped() {
        use super::{power_delay_ms, MAX_POWER_DELAY_S};
        assert_eq!(power_delay_ms(-5), 0);
        assert_eq!(power_delay_ms(10), 10_000);
        // 30 days and i32::MAX: 24 days, still a future deadline.
        assert_eq!(power_delay_ms(30 * 86_400), MAX_POWER_DELAY_S * 1000);
        assert_eq!(power_delay_ms(i32::MAX), MAX_POWER_DELAY_S * 1000);
        assert!(power_delay_ms(i32::MAX) < 0x8000_0000);
    }

    #[test]
    fn the_clock_takes_better_sources_like_cpp() {
        use super::{clock_takes, ClockQuality as Q};
        let minute = 60_000;
        // Anything beats an unset clock; an equal or worse source does not
        // move a set one (the old code moved it back and called it refused).
        assert!(clock_takes(Q::Device, Q::None as u8, 0));
        assert!(!clock_takes(Q::FromNet, Q::Ntp as u8, 60 * minute));
        assert!(!clock_takes(Q::Device, Q::Device as u8, 60 * minute));
        // Our GPS always; phone/NTP again after 30 minutes for drift.
        assert!(clock_takes(Q::Gps, Q::Gps as u8, 0));
        assert!(!clock_takes(Q::Ntp, Q::Ntp as u8, 29 * minute));
        assert!(clock_takes(Q::Ntp, Q::Ntp as u8, 30 * minute));
        assert!(clock_takes(Q::Ntp, Q::Gps as u8, 30 * minute));
        // Times C++ rejects before looking at the quality.
        assert!(!super::set_wall_clock(Q::Gps, 0, true));
        assert!(!super::set_wall_clock(Q::Gps, super::MAX_EPOCH + 1, true));
    }

    #[test]
    fn save_requests_are_never_dropped() {
        use super::{request_save, SaveRequest, SAVES_QUEUED, SAVE_REQUESTS};
        use core::sync::atomic::Ordering;
        // A config session: many saves of a few kinds, more than the old
        // four-slot queue held, then a NodeDB flush before a reboot.
        let kinds = [
            SaveRequest::Config,
            SaveRequest::Channels,
            SaveRequest::Device,
            SaveRequest::ModuleConfig,
            SaveRequest::UiConfig,
            SaveRequest::AdminStrings,
        ];
        for _ in 0..10 {
            for kind in kinds {
                request_save(kind);
            }
        }
        request_save(SaveRequest::Nodes);
        let mut taken = std::vec::Vec::new();
        while let Ok(request) = SAVE_REQUESTS.try_receive() {
            SAVES_QUEUED.fetch_and(!super::save_bit(request), Ordering::Relaxed);
            taken.push(request);
        }
        for kind in kinds.into_iter().chain([SaveRequest::Nodes]) {
            assert!(taken.contains(&kind), "{kind:?} lost");
        }
        // Each kind waited once, not ten times.
        assert!(taken.len() <= 32);
    }

    #[test]
    fn phone_packets_get_rx_time_only_from_a_set_clock() {
        use super::{stamp_rx_time, MeshPacket};
        let mut packet = MeshPacket::default();
        stamp_rx_time(&mut packet, None);
        assert_eq!(packet.rx_time(), None);
        stamp_rx_time(&mut packet, Some(1_765_000_000));
        assert_eq!(packet.rx_time(), Some(&1_765_000_000));
        // One stamped already (MQTT) keeps its time.
        stamp_rx_time(&mut packet, Some(1_765_000_999));
        assert_eq!(packet.rx_time(), Some(&1_765_000_000));
    }
    #[test]
    fn the_radio_follows_the_region_plan() {
        use oximesh_proto::meshtastic::Config_::LoRaConfig;
        use oximesh_proto::meshtastic::Config_::LoRaConfig_::{ModemPreset, RegionCode};
        // Jenny's nodes: custom settings on 869.618 MHz. C++ (the f32 the
        // radio gets) programs 869,617,981 Hz; OxiMesh used 869,618,000.
        let mut custom = LoRaConfig::default();
        custom
            .set_region(RegionCode::Eu868)
            .set_use_preset(false)
            .set_override_frequency(869.618)
            .set_bandwidth(62)
            .set_spread_factor(7)
            .set_coding_rate(5);
        assert_eq!(
            super::radio_params(&custom, "SFNarrow"),
            (869_617_981, 62_500, 7, 5)
        );
        // A fresh node told EU868, on the nameless default channel:
        // LongFast at 869.525 MHz, as every upstream node.
        let mut long_fast = LoRaConfig::default();
        long_fast
            .set_region(RegionCode::Eu868)
            .set_use_preset(true)
            .set_modem_preset(ModemPreset::LongFast);
        assert_eq!(
            super::radio_params(&long_fast, ""),
            (869_525_024, 250_000, 11, 5)
        );
        // MAXIFAST: 1000 kHz, the convolutional 4/6 on the air, 25 mW.
        let mut maxi = custom.clone();
        maxi.set_region(RegionCode::Eu866)
            .set_override_frequency(863.5)
            .set_bandwidth(1000)
            .set_coding_rate(13);
        let link = super::lora_link(&maxi, "Maxi");
        assert_eq!(
            (link.frequency_hz, link.bandwidth_hz(), link.coding_rate()),
            (863_500_000, Some(1_000_000), Some(6))
        );
        assert_eq!(link.packet.tx_coding.map(|cr| cr.chip_value()), Some(8));
        assert_eq!(super::lora_link(&custom, "SFNarrow").packet.tx_coding, None);
        assert_eq!(super::tx_power_dbm_on(&maxi), 14);
        // A bad custom SF does not reach the chip: the region's default.
        custom.set_spread_factor(0);
        assert_eq!(super::radio_params(&custom, "SFNarrow").2, 11);
    }

    #[test]
    fn a_board_without_a_screen_never_uses_a_random_pin() {
        use oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode;
        let _nodes = super::node_test_lock();
        let had_screen = crate::defaults::screen_found();
        let before = super::config().bluetooth().copied().unwrap_or_default();
        let set = |mode| {
            super::with_state_mut(|state| {
                let mut bluetooth = before;
                bluetooth.set_mode(mode);
                state.config.set_bluetooth(bluetooth);
            });
        };
        for (screen, configured, used) in [
            (false, PairingMode::RandomPin, PairingMode::FixedPin),
            (true, PairingMode::RandomPin, PairingMode::RandomPin),
            (false, PairingMode::FixedPin, PairingMode::FixedPin),
            (false, PairingMode::NoPin, PairingMode::NoPin),
        ] {
            crate::defaults::set_screen_found(screen);
            set(configured);
            assert_eq!(super::bluetooth_mode(), used);
        }
        crate::defaults::set_screen_found(had_screen);
        set(before.mode);
    }

    /// Nexus `FAKEHW`: the model is set in the owner and in the device
    /// state that gets saved, and a stored one is kept at boot.
    #[test]
    fn a_set_hardware_model_is_kept() {
        use super::HardwareModel;
        let _nodes = super::node_test_lock();
        let before = super::our_user().hw_model;
        let reply = crate::nexus::run_cli("FAKEHW 110").expect("answered");
        assert!(
            reply
                .reply()
                .ends_with("-> 110 (persisted in device state)"),
            "{}",
            reply.reply()
        );
        assert_eq!(super::our_user().hw_model.0, 110);
        let saved = super::with_state(|state| state.device.owner().map(|owner| owner.hw_model.0));
        assert_eq!(saved, Some(110));
        super::set_owner_hw_model(before);
        assert_eq!(super::our_user().hw_model, before);

        let mut loaded =
            crate::defaults::default_loaded(HardwareModel::TrackerT1000E, 0x1234, false);
        let mut owner = loaded.device.owner().cloned().expect("an owner");
        owner.hw_model = HardwareModel(110);
        loaded.device.set_owner(owner);
        let booted = super::RuntimeState::from_loaded(&loaded, None);
        assert_eq!(booted.owner.hw_model.0, 110);
    }

    #[test]
    fn each_freeze_flag_gates_its_saves() {
        use super::{freeze, freeze_flag_for, SaveRequest};
        assert_eq!(
            freeze_flag_for(&SaveRequest::JenCorePolicy),
            Some(freeze::MC)
        );
        assert_eq!(
            freeze_flag_for(&SaveRequest::JenCoreIdentity),
            Some(freeze::MC)
        );
        assert_eq!(
            freeze_flag_for(&SaveRequest::JenCoreContacts),
            Some(freeze::MC)
        );
        assert_eq!(freeze_flag_for(&SaveRequest::HopScaling), Some(freeze::HS));
        assert_eq!(freeze_flag_for(&SaveRequest::Config), Some(freeze::CONFIG));
        assert_eq!(freeze_flag_for(&SaveRequest::Nodes), Some(freeze::NODEDB));
        // The vault is written only by /nexus SAVE, which bypasses FREEZE.
        assert_eq!(freeze_flag_for(&SaveRequest::Nexus), None);
    }

    #[test]
    fn jenwan_stays_within_the_configured_power() {
        use super::lower_power;
        assert_eq!(lower_power(7, 3), 3);
        assert_eq!(lower_power(13, -8), -8);
        assert_eq!(lower_power(3, 22), 3);
        assert_eq!(lower_power(13, 0), 13);
    }

    #[test]
    fn chip_power_follows_cpp_limit_power() {
        use super::{chip_power, set_tx_gain};
        // No PA: unchanged, held to the SX1262's -9..=22 dBm.
        set_tx_gain(&[], 22);
        assert_eq!(chip_power(20), 20);
        assert_eq!(chip_power(27), 22);
        // One value (an E22-900M30S: 7 dB).
        set_tx_gain(&[7], 22);
        assert_eq!(chip_power(27), 20);
        // An E22-900M33S: 25 dB of gain, and only 8 dBm into it.
        set_tx_gain(&[25], 8);
        assert_eq!(chip_power(27), 2);
        assert_eq!(chip_power(40), 8);
        // A curve (the V4's GC1109): the first level whose output exceeds
        // the request; 27 dBm -> index 19 (19 + 9 = 28) -> 27 - 9.
        const GC1109: [u8; 22] = [
            11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 10, 10, 9, 9, 8, 7,
        ];
        set_tx_gain(&GC1109, 22);
        assert_eq!(chip_power(27), 18);
        assert_eq!(chip_power(22), 11);
        // Past the curve's top the last gain applies, then the ceiling.
        assert_eq!(chip_power(40), 22);
        set_tx_gain(&[], 22);
    }

    #[test]
    fn ble_name_uses_the_short_name_like_upstream() {
        assert_eq!(
            super::ble_name_for("Phan", 0x1234_3de4).as_str(),
            "Phan_3de4"
        );
        assert_eq!(super::ble_name_for("🦊", 0x3de4).as_str(), "🦊_3de4");
        assert_eq!(super::ble_name_for("", 0x3de4).as_str(), "OxiMesh_3de4");
        assert_eq!(super::ble_name_for("3de4", 0x3de4).as_str(), "OxiMesh_3de4");
    }

    use super::{display_sleep_ms, matches_channel_name, screen_on_ms, ScreenPower};

    #[cfg(not(feature = "no-metric-satellites"))]
    #[test]
    fn the_saved_nodedb_holds_every_node_and_satellite_entry() {
        let _nodes = super::node_test_lock();
        extern crate std;
        use micropb::MessageEncode as _;
        use oximesh_mesh::{NodeNum, SatelliteSlot};
        use oximesh_time::Millis;
        struct Bytes(std::vec::Vec<u8>);
        impl micropb::PbWrite for Bytes {
            type Error = ();
            fn pb_write(&mut self, data: &[u8]) -> Result<(), ()> {
                self.0.extend_from_slice(data);
                Ok(())
            }
        }
        fn leak<T: Clone>(slot: T, len: usize) -> &'static mut [T] {
            std::boxed::Box::leak(std::vec![slot; len].into_boxed_slice())
        }
        // A PSRAM board's table (C++ 200 nodes on an 8 MB ESP32-S3), with
        // a ProMicro-style 5-entry position list, device metrics switched
        // off and 250 environment entries.
        super::attach_node_storage(leak(oximesh_mesh::EMPTY_SLOT, 199));
        super::attach_satellites(
            leak(SatelliteSlot::Empty, 5),
            leak(SatelliteSlot::Empty, 0),
            leak(SatelliteSlot::Empty, 250),
        );
        critical_section::with(|cs| {
            let mut nodes = super::NODES.borrow(cs).borrow_mut();
            for i in 0..199u32 {
                let num = NodeNum::from_u32(0x2000_0000 + i);
                let now = Millis::from_millis(i);
                let record = nodes.ensure(num, now);
                record.snr_q4 = i as i16;
                // Named: a nameless node is purged at load (cleanupMeshDB).
                record.user.short_name = heapless::String::try_from("n").unwrap();
                let mut position = oximesh_proto::meshtastic::PositionLite::default();
                position.set_latitude_i(400_000_000 + i as i32);
                nodes.set_position(num, position, now);
                let mut metrics = oximesh_proto::meshtastic::DeviceMetrics::default();
                metrics.set_battery_level(i);
                nodes.set_device_metrics(num, metrics, now);
                let mut metrics = oximesh_proto::meshtastic::EnvironmentMetrics::default();
                metrics.set_temperature(i as f32);
                nodes.set_environment(num, metrics, now);
            }
            #[cfg(feature = "module-status-message-rx")]
            {
                nodes.attach_statuses(leak(SatelliteSlot::Empty, 2));
                let mut status = oximesh_proto::meshtastic::StatusMessage::default();
                status.set_status(heapless::String::try_from("en casa").unwrap());
                nodes.set_status(
                    NodeNum::from_u32(0x2000_0007),
                    status,
                    Millis::from_millis(9),
                );
            }
            // The lists hold what their caps allow: the 5 freshest positions.
            assert_eq!(nodes.positions().len(), 5);
            assert_eq!(nodes.telemetry().len(), 0);
            assert_eq!(nodes.environment().count(), 199);
        });
        let mut live = Bytes(std::vec::Vec::new());
        super::LiveNodes
            .encode(&mut micropb::PbEncoder::new(&mut live))
            .unwrap();
        assert_eq!(super::LiveNodes.compute_size(), live.0.len());

        // Streamed back in: every node (no 120 cap) and every entry.
        let contents = || {
            critical_section::with(|cs| {
                let table = super::NODES.borrow(cs).borrow();
                let mut nums = table
                    .iter()
                    .map(|r| (r.num, r.snr_q4, table.position(r.num).copied()))
                    .collect::<std::vec::Vec<_>>();
                nums.sort_by_key(|entry| entry.0);
                (nums, table.environment().count())
            })
        };
        let before = contents();
        critical_section::with(|cs| super::NODES.borrow(cs).borrow_mut().clear());
        let mut decoder = micropb::PbDecoder::new(live.0.as_slice());
        assert_eq!(super::load_nodes(&mut decoder, live.0.len()), Ok(199));
        assert_eq!(contents(), before);
        assert_eq!(before.0.iter().filter(|entry| entry.2.is_some()).count(), 5);
        // A phone that connects gets every reading, then the status.
        #[cfg(feature = "module-status-message-rx")]
        {
            let mut next = 0;
            let packets: std::vec::Vec<_> =
                core::iter::from_fn(|| super::replay_packet(&mut next)).collect();
            assert_eq!(packets.len(), 200);
            assert!(super::replay_packet(&mut next).is_none());
            let last = packets.last().unwrap();
            assert_eq!((last.from, last.to), (0x2000_0007, u32::MAX));
            let Some(super::MeshPacket_::PayloadVariant::Decoded(data)) = &last.payload_variant
            else {
                panic!("not decoded");
            };
            let status = oximesh_mesh::payload::decode_status_message(data).unwrap();
            assert_eq!(status.status, "en casa");
        }
        // A damaged file leaves the table empty.
        let mut decoder = micropb::PbDecoder::new(&live.0[..live.0.len() / 2]);
        assert!(super::load_nodes(&mut decoder, live.0.len()).is_err());
        assert_eq!(
            critical_section::with(|cs| super::NODES.borrow(cs).borrow().len()),
            0
        );
        // Back to the default storage for the other tests.
        super::attach_node_storage(leak(oximesh_mesh::EMPTY_SLOT, super::MAX_PEERS));
        super::attach_satellites(&mut [], &mut [], &mut []);

        // Relay bytes (Meshtastic 2.8.3), in the now empty table.
        let add = |num: u32, hops: u8, favourite: bool| {
            critical_section::with(|cs| {
                let mut nodes = super::NODES.borrow(cs).borrow_mut();
                let now = Millis::from_millis(super::now_ms());
                let record = nodes.touch(NodeNum::from_u32(num), now, 0, Some(hops), 0, false);
                record.is_favorite = favourite;
            });
        };
        add(0x3000_0077, 0, true);
        assert_eq!(super::resolve_heard_relayer(0x77), Some(0x3000_0077));
        // A distant favourite shares the byte: ambiguous over all nodes, but
        // the neighbour is the one we heard.
        add(0x3100_0077, 3, true);
        assert_eq!(super::resolve_relay_byte(0x77), None);
        assert_eq!(super::resolve_heard_relayer(0x77), Some(0x3000_0077));
        // BASEFILL: the shared byte cannot prove the favourite relayed it.
        assert!(super::favourite_may_have_missed(0x77));
        critical_section::with(|cs| {
            let mut nodes = super::NODES.borrow(cs).borrow_mut();
            nodes.remove(NodeNum::from_u32(0x3100_0077));
        });
        assert!(!super::favourite_may_have_missed(0x77));
        assert!(super::favourite_may_have_missed(0x78));
        // One favourite's relay says nothing about another's.
        add(0x3200_0078, 0, true);
        assert!(super::favourite_may_have_missed(0x77));
        // Two neighbours with the byte: nobody in particular.
        add(0x3300_0077, 0, false);
        assert_eq!(super::resolve_heard_relayer(0x77), None);
        critical_section::with(|cs| super::NODES.borrow(cs).borrow_mut().clear());
    }

    #[test]
    fn a_board_without_the_metric_lists_skips_their_entries_in_a_file() {
        let _nodes = super::node_test_lock();
        extern crate std;
        use micropb::MessageEncode as _;
        use oximesh_mesh::{NodeNum, SatelliteSlot};
        use oximesh_proto::meshtastic::{NodeEnvironmentEntry, NodeTelemetryEntry};
        use oximesh_time::Millis;
        struct Bytes(std::vec::Vec<u8>);
        impl micropb::PbWrite for Bytes {
            type Error = ();
            fn pb_write(&mut self, data: &[u8]) -> Result<(), ()> {
                self.0.extend_from_slice(data);
                Ok(())
            }
        }
        fn leak<T: Clone>(slot: T, len: usize) -> &'static mut [T] {
            std::boxed::Box::leak(std::vec![slot; len].into_boxed_slice())
        }
        // An nRF52 board: a position list, no telemetry or environment list
        // (and, with `no-metric-satellites`, no code for their entries).
        super::attach_node_storage(leak(oximesh_mesh::EMPTY_SLOT, 10));
        super::attach_satellites(leak(SatelliteSlot::Empty, 5), &mut [], &mut []);
        let nums = [0x3000_0001u32, 0x3000_0002, 0x3000_0003];
        critical_section::with(|cs| {
            let mut nodes = super::NODES.borrow(cs).borrow_mut();
            for (i, num) in nums.into_iter().enumerate() {
                let now = Millis::from_millis(i as u32);
                let num = NodeNum::from_u32(num);
                nodes.ensure(num, now).user.short_name = heapless::String::try_from("n").unwrap();
                let mut position = oximesh_proto::meshtastic::PositionLite::default();
                position.set_latitude_i(400_000_000 + i as i32);
                nodes.set_position(num, position, now);
            }
        });
        // The file as a node with both lists (an ESP32, C++) writes it: our
        // nodes and positions, then a telemetry and an environment entry each.
        let mut file = Bytes(std::vec::Vec::new());
        let mut encoder = micropb::PbEncoder::new(&mut file);
        super::LiveNodes.encode(&mut encoder).unwrap();
        for num in nums {
            let mut metrics = oximesh_proto::meshtastic::DeviceMetrics::default();
            metrics.set_battery_level(50);
            let mut entry = NodeTelemetryEntry::default();
            entry.set_num(num).set_device_metrics(metrics);
            encoder.encode_varint32(34).unwrap();
            entry.encode_len_delimited(&mut encoder).unwrap();
            let mut metrics = oximesh_proto::meshtastic::EnvironmentMetrics::default();
            metrics.set_temperature(21.5);
            let mut entry = NodeEnvironmentEntry::default();
            entry.set_num(num).set_environment_metrics(metrics);
            encoder.encode_varint32(50).unwrap();
            entry.encode_len_delimited(&mut encoder).unwrap();
        }
        critical_section::with(|cs| super::NODES.borrow(cs).borrow_mut().clear());
        let mut decoder = micropb::PbDecoder::new(file.0.as_slice());
        assert_eq!(super::load_nodes(&mut decoder, file.0.len()), Ok(3));
        critical_section::with(|cs| {
            let nodes = super::NODES.borrow(cs).borrow();
            assert_eq!(nodes.len(), 3);
            assert_eq!(nodes.positions().len(), 3);
            assert_eq!(nodes.telemetry().len(), 0);
            assert_eq!(nodes.environment().count(), 0);
        });
        super::attach_node_storage(leak(oximesh_mesh::EMPTY_SLOT, super::MAX_PEERS));
        super::attach_satellites(&mut [], &mut [], &mut []);
    }

    #[test]
    fn the_gps_follows_gps_mode_and_the_old_field_converts() {
        use oximesh_proto::meshtastic::Config_::PositionConfig;
        use oximesh_proto::meshtastic::Config_::PositionConfig_::GpsMode;
        use oximesh_proto::meshtastic::LocalConfig;
        let with = |mode: GpsMode, old_field: bool| {
            let mut config = LocalConfig::default();
            let mut position = PositionConfig::default();
            position.set_gps_mode(mode);
            position.gps_enabled = old_field;
            config.set_position(position);
            config
        };
        let mut config = with(GpsMode::Enabled, false);
        assert!(super::gps_mode_on(&mut config));
        for mode in [GpsMode::Disabled, GpsMode::NotPresent] {
            assert!(!super::gps_mode_on(&mut with(mode, false)), "{mode:?}");
        }
        // No position config at all: the proto default, DISABLED.
        assert!(!super::gps_mode_on(&mut LocalConfig::default()));
        // C++ NodeDB: the deprecated gps_enabled becomes ENABLED, cleared.
        let mut old = with(GpsMode::Disabled, true);
        assert!(super::gps_mode_on(&mut old));
        let position = old.position().unwrap();
        assert_eq!(*position.gps_mode(), GpsMode::Enabled);
        assert!(!position.gps_enabled);
    }

    #[test]
    fn an_unset_node_info_interval_is_three_hours_as_cpp() {
        use oximesh_proto::meshtastic::Config_::DeviceConfig;
        use oximesh_proto::meshtastic::LocalConfig;
        let with = |secs: u32| {
            let mut config = LocalConfig::default();
            config.set_device(DeviceConfig {
                node_info_broadcast_secs: secs,
                ..Default::default()
            });
            super::node_info_interval_in(&config)
        };
        assert_eq!(with(0), 3 * 3600);
        assert_eq!(with(7200), 7200);
        assert_eq!(
            super::node_info_interval_in(&LocalConfig::default()),
            3 * 3600
        );
    }

    #[test]
    fn the_adc_multiplier_override_applies_only_above_zero() {
        use oximesh_proto::meshtastic::Config_::PowerConfig;
        use oximesh_proto::meshtastic::LocalConfig;
        let with = |multiplier: f32| {
            let mut config = LocalConfig::default();
            config.set_power(PowerConfig {
                adc_multiplier_override: multiplier,
                ..Default::default()
            });
            super::adc_multiplier_override_in(&config)
        };
        assert_eq!(with(2.11), Some(2.11));
        for unset in [0.0, -1.0, f32::NAN] {
            assert_eq!(with(unset), None, "{unset}");
        }
        assert_eq!(
            super::adc_multiplier_override_in(&LocalConfig::default()),
            None
        );
    }

    #[test]
    fn the_default_gps_mode_comes_from_the_board() {
        use oximesh_proto::meshtastic::Config_::PositionConfig_::GpsMode;
        let mode = |has_gps| {
            crate::defaults::set_board_has_gps(has_gps);
            *crate::defaults::default_config(false)
                .position()
                .unwrap()
                .gps_mode()
        };
        assert_eq!(mode(true), GpsMode::Enabled);
        assert_eq!(mode(false), GpsMode::NotPresent);
    }

    #[test]
    fn a_scheduled_power_action_comes_due_as_itself() {
        for action in [
            super::PowerAction::Reset,
            super::PowerAction::Shutdown,
            super::PowerAction::Dfu,
            super::PowerAction::BleDfu,
        ] {
            super::schedule_power_action(action, 0);
            // The test build has no clock, so "now" is 0 and 1 ms is ahead;
            // force the deadline into the past.
            super::RESET_AT_MS.store(0, core::sync::atomic::Ordering::Relaxed);
            assert_eq!(super::power_action_due(), Some(action));
        }
        super::RESET_PENDING.store(false, core::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn a_set_screen_time_is_followed_with_or_without_power_saving() {
        for power_saving in [false, true] {
            assert_eq!(screen_on_ms(30, power_saving), 30_000);
            assert_eq!(screen_on_ms(60, power_saving), 60_000);
            assert_eq!(screen_on_ms(3_599, power_saving), 3_599_000);
        }
    }

    #[test]
    fn no_set_screen_time_is_longer_than_an_hour() {
        for power_saving in [false, true] {
            assert_eq!(screen_on_ms(3_600, power_saving), 3_600_000);
            assert_eq!(screen_on_ms(7_200, power_saving), 3_600_000);
            // The apps' "Always on".
            assert_eq!(screen_on_ms(i32::MAX as u32, power_saving), 3_600_000);
            assert_eq!(screen_on_ms(u32::MAX, power_saving), 3_600_000);
        }
    }

    #[test]
    fn an_unset_screen_time_is_an_hour_or_the_upstream_default() {
        assert_eq!(screen_on_ms(0, false), 3_600_000);
        assert_eq!(screen_on_ms(0, true), 600_000);
    }

    #[test]
    fn screen_goes_dark_without_power_saving_too() {
        let mut screen = ScreenPower::new(0);
        let timeout = screen_on_ms(0, false);
        assert!(screen.update(3_599_999, timeout));
        assert!(!screen.update(3_600_000, timeout));
        assert!(!screen.update(10_000_000, timeout), "it stays dark");
    }

    #[test]
    fn screen_goes_dark_after_the_timeout_and_wakes_on_activity() {
        let mut screen = ScreenPower::new(1_000);
        assert!(screen.update(30_999, 30_000));
        assert!(!screen.update(31_000, 30_000));
        assert!(screen.activity(40_000), "first activity reports the wake");
        assert!(screen.is_lit());
        assert!(!screen.activity(41_000), "a lit screen is not woken again");
        assert!(screen.update(70_999, 30_000));
        assert!(!screen.update(71_000, 30_000));
    }

    #[test]
    fn screen_timeout_survives_clock_wrap() {
        let mut screen = ScreenPower::new(u32::MAX - 999);
        assert!(screen.update(28_999, 30_000));
        assert!(!screen.update(29_000, 30_000));
    }

    #[test]
    fn display_sleeps_until_the_next_redraw() {
        assert_eq!(display_sleep_ms(1_000, 1_000, 1_000), 1_000);
        assert_eq!(display_sleep_ms(1_400, 1_000, 1_000), 600);
        // Late or wrapped clocks never yield a zero-length spin.
        assert_eq!(display_sleep_ms(5_000, 1_000, 1_000), 10);
        assert_eq!(display_sleep_ms(200, u32::MAX - 99, 1_000), 700);
    }

    #[test]
    fn nexus_channel_matching_is_case_insensitive_and_overridable() {
        assert!(matches_channel_name("Jenny", ["Jenny", "Nexus2"]));
        assert!(matches_channel_name("jenny", ["Jenny", "Nexus2"]));
        assert!(matches_channel_name("NEXUS2", ["Jenny", "Nexus2"]));
        assert!(!matches_channel_name("Nexus", ["Jenny", "Nexus2"]));
    }

    #[test]
    fn empty_configured_names_are_disabled() {
        assert!(!matches_channel_name("", ["", "Nexus2"]));
        assert!(!matches_channel_name("Nexus", ["", ""]));
    }
}
