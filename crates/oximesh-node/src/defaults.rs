// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Board-neutral default `/prefs` state for a fresh node (or a factory
//! reset): C++ `NodeDB::installDefaultConfig` and `Channels::initDefaults`,
//! with OxiMesh's own choices marked (Jenny, 2026-12-02). A build's
//! `hardcoded_defaults` file (see [`crate::hardcoded_defaults`]) overrides
//! them, as upstream `USERPREFS_*` defines do. Platforms pass their hardware
//! model and whether the board has a screen.

use heapless::Vec;
use oximesh_proto::meshtastic::{
    Channel, ChannelFile, ChannelSettings, Channel_, Config_, DeviceState, DeviceUIConfig,
    HardwareModel, LocalConfig, LocalModuleConfig, MyNodeInfo, NodeDatabase, User,
};

/// Loaded `/prefs` state.
#[derive(Default)]
pub struct Loaded {
    /// `config.proto`.
    pub config: LocalConfig,
    /// True when `config.proto` existed but could not be decoded.
    ///
    /// The node must not overwrite that file with a fresh identity while it is
    /// still there.
    pub config_invalid: bool,
    /// `channels.proto`.
    pub channels: ChannelFile,
    /// `device.proto`.
    pub device: DeviceState,
    /// `module.proto`.
    pub module_config: LocalModuleConfig,

    /// `uiconfig.proto`.
    pub ui_config: DeviceUIConfig,
    /// Rust-owned canned-message text.
    pub canned_messages: heapless::String<201>,
    /// Rust-owned RTTTL ringtone.
    pub ringtone: heapless::String<231>,
}

/// The fixed BLE PIN when none is configured (C++ `defaultBLEPin`).
pub const DEFAULT_BLE_FIXED_PIN: u32 = 123_456;

/// C++ `DEVICESTATE_CUR_VER`. C++ treats a config, module, channel or device
/// file below version 24 as broken and reinstalls its defaults, so a node
/// that started on OxiMesh keeps its settings when it goes to C++.
pub const DEVICESTATE_VERSION: u32 = 25;

/// NodeInfo and position broadcast interval: 72 hours (OxiMesh's default;
/// C++ uses 3 h and 1 h).
pub const BROADCAST_INTERVAL_SECS: u32 = 72 * 60 * 60;

/// Default owner/user for a fresh node.
pub fn default_user(hw_model: HardwareModel) -> User {
    let mut user = User::default();
    user.set_id(heapless::String::try_from("!0badc0de").expect("id fits"))
        .set_long_name(heapless::String::try_from("OxiMesh").expect("name fits"))
        .set_short_name(heapless::String::try_from("oxi").expect("short name fits"))
        .set_hw_model(hw_model)
        .set_role(Config_::DeviceConfig_::Role::Client);
    user
}

/// The board has a serial GPS (its manifest's `HAS_GPS`); set by the
/// firmware first thing at boot, before any default config is made.
static BOARD_HAS_GPS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Boot: whether the board has a GPS (C++ `HAS_GPS`, for the default
/// `gps_mode`).
pub fn set_board_has_gps(has_gps: bool) {
    BOARD_HAS_GPS.store(has_gps, core::sync::atomic::Ordering::Relaxed);
}

/// The board has a screen (its manifest's `HAS_SCREEN`), for defaults
/// needed after boot (the MeshCore app's "PIN 0").
static BOARD_HAS_SCREEN: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Boot: whether the board has a screen.
pub fn set_board_has_screen(has_screen: bool) {
    BOARD_HAS_SCREEN.store(has_screen, core::sync::atomic::Ordering::Relaxed);
}

/// Whether the board has a screen, as set at boot.
pub fn board_has_screen() -> bool {
    BOARD_HAS_SCREEN.load(core::sync::atomic::Ordering::Relaxed)
}

/// A screen can show a pairing PIN. Not the manifest's `HAS_SCREEN`: some
/// boards have pads for a screen that may or may not be there.
static SCREEN_FOUND: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Boot: whether the image drives a screen; the display task takes it back
/// when none answers.
pub fn set_screen_found(found: bool) {
    SCREEN_FOUND.store(found, core::sync::atomic::Ordering::Relaxed);
}

/// Whether there is a screen, as far as known.
pub fn screen_found() -> bool {
    SCREEN_FOUND.load(core::sync::atomic::Ordering::Relaxed)
}

/// Default `config.proto` (C++ `installDefaultConfig`): region UNSET (the
/// node neither sends nor listens until a region is set), LONG_FAST, hop
/// limit 3, client.
pub fn default_config(has_screen: bool) -> LocalConfig {
    use Config_::DeviceConfig_::{RebroadcastMode, Role};
    use Config_::LoRaConfig_::{FEM_LNA_Mode as FemLnaMode, ModemPreset, RegionCode};
    use Config_::PositionConfig_::PositionFlags;

    let mut config = LocalConfig::default();

    let mut device = Config_::DeviceConfig::default();
    device
        .set_role(Role::Client)
        .set_rebroadcast_mode(RebroadcastMode::All)
        .set_node_info_broadcast_secs(BROADCAST_INTERVAL_SECS);
    config.set_device(device);

    let mut lora = Config_::LoRaConfig::default();
    lora.set_region(RegionCode::Unset)
        .set_use_preset(true)
        .set_modem_preset(ModemPreset::LongFast)
        .set_hop_limit(3)
        .set_tx_enabled(true)
        .set_sx126x_rx_boosted_gain(true)
        .set_override_duty_cycle(false)
        .set_config_ok_to_mqtt(false)
        .set_ignore_mqtt(false)
        // C++ installDefaultConfig: ENABLED with a front-end module.
        .set_fem_lna_mode(if cfg!(feature = "lora-fem") {
            FemLnaMode::Enabled
        } else {
            FemLnaMode::NotPresent
        });
    config.set_lora(lora);

    let mut position = Config_::PositionConfig::default();
    // C++ installDefaultConfig: ENABLED with a GPS, else NOT_PRESENT.
    position.set_gps_mode(
        if BOARD_HAS_GPS.load(core::sync::atomic::Ordering::Relaxed) {
            Config_::PositionConfig_::GpsMode::Enabled
        } else {
            Config_::PositionConfig_::GpsMode::NotPresent
        },
    );
    position
        .set_position_broadcast_secs(BROADCAST_INTERVAL_SECS)
        .set_position_broadcast_smart_enabled(true)
        .set_broadcast_smart_minimum_distance(100)
        .set_broadcast_smart_minimum_interval_secs(5 * 60)
        .set_position_flags(
            [
                PositionFlags::Altitude,
                PositionFlags::AltitudeMsl,
                PositionFlags::Speed,
                PositionFlags::Heading,
                PositionFlags::Dop,
                PositionFlags::Satinview,
            ]
            .iter()
            .fold(0, |flags, flag| flags | flag.0 as u32),
        );
    config.set_position(position);

    config.set_power(Config_::PowerConfig::default());
    config.set_display(Config_::DisplayConfig::default());

    let mut network = Config_::NetworkConfig::default();
    network.set_ntp_server(
        heapless::String::try_from("meshtastic.pool.ntp.org").expect("NTP server fits"),
    );
    config.set_network(network);

    // C++: a random PIN where a screen can show it, else the fixed one.
    let mut bluetooth = Config_::BluetoothConfig::default();
    bluetooth
        .set_enabled(true)
        .set_mode(if has_screen {
            Config_::BluetoothConfig_::PairingMode::RandomPin
        } else {
            Config_::BluetoothConfig_::PairingMode::FixedPin
        })
        .set_fixed_pin(DEFAULT_BLE_FIXED_PIN);
    config.set_bluetooth(bluetooth);

    let mut security = Config_::SecurityConfig::default();
    security
        .set_serial_enabled(true)
        .set_admin_channel_enabled(false);
    config.set_security(security);

    config.set_version(DEVICESTATE_VERSION);
    crate::hardcoded_defaults::apply_config(&mut config);
    config
}

/// Default `channels.proto` (C++ `Channels::initDefaultChannel(0)`): the
/// primary channel with no name (shown as the preset's name) and the
/// default key, position not shared (precision 0).
pub fn default_channels() -> ChannelFile {
    let mut file = ChannelFile::default();
    let mut settings = ChannelSettings::default();
    settings.set_psk(Vec::from_slice(&[1]).expect("PSK fits"));
    let mut module_settings = oximesh_proto::meshtastic::ModuleSettings::default();
    module_settings.set_position_precision(0);
    settings.set_module_settings(module_settings);
    let mut channel = Channel::default();
    channel
        .set_index(0)
        .set_settings(settings)
        .set_role(Channel_::Role::Primary);
    file.channels.push(channel).expect("one channel fits");
    file.set_version(DEVICESTATE_VERSION);
    crate::hardcoded_defaults::apply_channels(&mut file);
    file
}

/// Default `device.proto` state.
pub fn default_device_state(hw_model: HardwareModel, node_num: u32) -> DeviceState {
    let mut state = DeviceState::default();
    let mut my_node = MyNodeInfo::default();
    my_node
        .set_my_node_num(node_num)
        .set_reboot_count(0)
        .set_min_app_version(0)
        .set_nodedb_count(1)
        .set_pio_env(heapless::String::try_from("OxiMesh").expect("pio env fits"));
    let mut owner = default_user(hw_model);
    crate::hardcoded_defaults::apply_owner(&mut owner);
    state.set_my_node(my_node).set_owner(owner);
    state.set_version(DEVICESTATE_VERSION);
    state
}

/// Default module configuration.
pub fn default_module_config() -> LocalModuleConfig {
    let mut config = LocalModuleConfig::default();
    config.set_version(DEVICESTATE_VERSION);
    crate::hardcoded_defaults::apply_module_config(&mut config);
    config
}

/// An empty `NodeDatabase`, built directly on the heap.
///
/// The struct is 31 KiB. `Box::new(NodeDatabase::default())` builds it on
/// the stack first and copies it, which used most of the ESP32-S3's stack
/// at boot and on every NodeDB save.
pub fn empty_node_database() -> alloc::boxed::Box<NodeDatabase> {
    let layout = core::alloc::Layout::new::<NodeDatabase>();
    // SAFETY: the layout is NodeDatabase's, and a null pointer is handled.
    // NodeDatabase is a `u32` and heapless `Vec`s; all-zero bytes are
    // version 0 and empty vectors (length 0), i.e. its `Default` (see test).
    unsafe {
        let pointer = alloc::alloc::alloc_zeroed(layout).cast::<NodeDatabase>();
        if pointer.is_null() {
            alloc::alloc::handle_alloc_error(layout);
        }
        alloc::boxed::Box::from_raw(pointer)
    }
}

/// The `NodeDatabase.version` we write (the C++ device-state version).
pub const NODE_DATABASE_VERSION: u32 = 25;

/// Default `/prefs/nodes.proto`: the C++ device-state version and no entries.
pub fn default_nodes() -> alloc::boxed::Box<NodeDatabase> {
    let mut nodes = empty_node_database();
    nodes.set_version(NODE_DATABASE_VERSION);
    nodes
}

/// Resets `nodes` to the default in place. `*nodes = NodeDatabase::default()`
/// would build 31 KiB on the stack first.
pub fn reset_node_database(nodes: &mut NodeDatabase) {
    nodes.set_version(NODE_DATABASE_VERSION);
    nodes.nodes.clear();
    nodes.positions.clear();
    nodes.telemetry.clear();
    nodes.status.clear();
    nodes.environment.clear();
}

/// Complete default state for a fresh node.
pub fn default_loaded(hw_model: HardwareModel, node_num: u32, has_screen: bool) -> Loaded {
    let mut loaded = Loaded::default();
    fill_defaults(&mut loaded, hw_model, node_num, has_screen);
    loaded
}

/// Writes the defaults into `loaded` field by field, so that only one
/// field's temporary is on the stack at a time. Building a whole `Loaded`
/// (5.5 KB) and returning it took 18 KB of an ESP32's boot stack
/// (2026-12-03), which boot needs for the rest.
#[inline(never)]
pub fn fill_defaults(
    loaded: &mut Loaded,
    hw_model: HardwareModel,
    node_num: u32,
    has_screen: bool,
) {
    loaded.config = default_config(has_screen);
    loaded.config_invalid = false;
    loaded.channels = default_channels();
    loaded.device = default_device_state(hw_model, node_num);
    loaded.module_config = default_module_config();
    loaded.ui_config = default_ui_config();
    loaded.canned_messages.clear();
    loaded.ringtone.clear();
}

/// Default `/prefs/uiconfig.proto`.
pub fn default_ui_config() -> DeviceUIConfig {
    let mut config = DeviceUIConfig::default();
    config.set_version(1).set_screen_brightness(255);
    config
}

#[cfg(test)]
mod tests {
    use oximesh_proto::meshtastic::Config_::LoRaConfig_::{ModemPreset, RegionCode};

    /// Without a defaults file: C++'s fresh node plus OxiMesh's 72 h
    /// intervals. With `defaults/spain.toml` (`OXIMESH_DEFAULTS`): SFNarrow.
    #[test]
    fn a_fresh_node_gets_the_built_in_defaults() {
        let config = super::default_config(false);
        let lora = config.lora().unwrap();
        let channels = super::default_channels();
        let primary = channels.channels[0].settings().unwrap();
        assert_eq!(config.version, 25);
        assert_eq!(config.device().unwrap().node_info_broadcast_secs, 72 * 3600);
        let position = config.position().unwrap();
        assert_eq!(position.position_broadcast_secs, 72 * 3600);
        assert_eq!(position.position_flags, 811);
        assert_eq!(primary.module_settings().unwrap().position_precision, 0);
        assert_eq!(primary.psk.as_slice(), &[1]);
        match crate::hardcoded_defaults::NAME {
            "none" => {
                assert_eq!(lora.region, RegionCode::Unset);
                assert!(lora.use_preset);
                assert_eq!(lora.modem_preset, ModemPreset::LongFast);
                assert_eq!(primary.name.as_str(), "");
            }
            "spain" => {
                assert_eq!(lora.region, RegionCode::Eu868);
                assert!(!lora.use_preset);
                assert_eq!(
                    (lora.bandwidth, lora.spread_factor, lora.coding_rate),
                    (62, 7, 5)
                );
                assert_eq!(lora.override_frequency, 869.618);
                assert_eq!(primary.name.as_str(), "SFNarrow");
            }
            _ => {}
        }
        assert_eq!(lora.hop_limit, 3);
        let bluetooth = config.bluetooth().unwrap();
        assert_eq!(bluetooth.fixed_pin, 123_456);
        assert_eq!(
            super::default_config(true).bluetooth().unwrap().mode,
            oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::RandomPin
        );
    }

    #[test]
    fn a_zeroed_node_database_is_the_default() {
        assert_eq!(
            *super::empty_node_database(),
            super::NodeDatabase::default()
        );
    }
}
