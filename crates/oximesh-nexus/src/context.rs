// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! What commands may ask of the firmware.
//!
//! The command engine is platform-neutral. Firmware implements this trait with
//! snapshots and explicit mutations; host tests use a small mock. Keep methods
//! grouped by domain and document side effects.

use heapless::{String, Vec};
#[cfg(test)]
extern crate std;
#[cfg(test)]
use oximesh_firewall::meshtastic::RateLimiter;
use oximesh_firewall::meshtastic::{Bucket, Stats};
use oximesh_firewall::rate_limit::Counters;
#[cfg(test)]
use oximesh_store::nexus_vault::fields;
use oximesh_store::nexus_vault::NexusVault;

/// Maximum channel slots shown by `CH`/`CHASH`.
pub const MAX_CHANNEL_VIEW: usize = 8;

/// Maximum node entries copied for one command.
pub const MAX_NODE_VIEW: usize = 32;

/// Identity and health values used by `INFO`, `SYS`, `HEAP` and friends.
#[derive(Clone, Debug)]
pub struct SystemInfo {
    /// Our node number.
    pub node_num: u32,
    /// Owner long name.
    pub long_name: String<40>,
    /// Owner short name.
    pub short_name: String<8>,
    /// Firmware version string.
    pub firmware_version: &'static str,
    /// The commit the firmware was built from.
    pub commit: &'static str,
    /// Hardware model name.
    pub hardware: &'static str,
    /// Fixed board and build facts.
    pub board: BoardInfo,
    /// Device role number from the protobuf enum.
    pub role_id: u8,
    /// Boot/reset reason, when the platform reports one.
    pub boot_reason: Option<&'static str>,
    /// Seconds since boot.
    pub uptime_secs: u32,
    /// Heap bytes currently allocated.
    pub heap_used: usize,
    /// Total heap bytes.
    pub heap_total: usize,
    /// Free heap bytes.
    pub heap_free: usize,
    /// Largest heap use since boot (C++ "min-ever" free is total minus this).
    pub heap_high_water: usize,
    /// Chip temperature in tenths of a degree Celsius.
    pub cpu_temp_tenths: Option<i16>,
}

/// The LoRa front end's LNA, as the board found it at boot (C++
/// `HAS_LORA_FEM` and `LoRaFEMInterface::isLnaCanControl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LnaControl {
    /// No front-end module (C++ `HAS_LORA_FEM` off).
    NoFem,
    /// A front end whose LNA cannot be switched (Heltec V4 GC1109).
    Fixed,
    /// A switchable LNA (Heltec V4.3 KCT8103L).
    Switchable {
        /// `lora.fem_lna_mode == ENABLED`.
        enabled: bool,
    },
}

/// Chip facts for `MCUINFO`, read once at boot by the board crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McuFacts {
    /// ESP32 family (C++ `esp_chip_info`).
    Esp32 {
        /// `ESP32-S3`, ...
        model: &'static str,
        /// CPU cores.
        cores: u8,
        /// Radio/flash features, comma separated as C++ prints them.
        features: &'static str,
        /// Flash size in bytes.
        flash_bytes: u32,
        /// What builds the firmware; C++ prints its ESP-IDF version here.
        sdk: &'static str,
        /// Base MAC.
        mac: [u8; 6],
    },
    /// nRF52 family (C++ reads FICR and UICR).
    Nrf52 {
        /// `FICR.INFO.PART`.
        part: u32,
        /// `FICR.INFO.VARIANT`, four ASCII bytes.
        variant: u32,
        /// `FICR.INFO.PACKAGE`, four ASCII bytes.
        package: u32,
        /// `FICR.INFO.RAM` in KiB.
        ram_kb: u32,
        /// `FICR.INFO.FLASH` in KiB.
        flash_kb: u32,
        /// `FICR.DEVICEID[0..2]`.
        device_id: [u32; 2],
        /// `UICR.NRFFW[0]`, the bootloader address.
        uicr_bl: u32,
        /// `UICR.NRFFW[1]`, the MBR parameter page.
        uicr_mbr: u32,
    },
}

/// Board and build facts the firmware reports once at boot, named the way
/// C++ `HW` and `COMPILATION` print them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardInfo {
    /// The board's C++ PlatformIO env (`heltec-v3`, `seeed_wio_tracker_L1`).
    pub env: &'static str,
    /// Arduino architecture name (`esp32`, `nrf52`).
    pub arch: &'static str,
    /// MCU family (`ESP32`, `nRF52840`).
    pub mcu: &'static str,
    /// LoRa chip (`SX1262`).
    pub radio: &'static str,
    /// True when the radio runs from a TCXO rather than a crystal.
    pub radio_tcxo: bool,
    /// Build date, `YYYY-MM-DD`.
    pub build_date: &'static str,
    /// The board's own `HardwareModel` number.
    pub hw_model: i32,
    /// Optional build features and whether this image has them, for
    /// `COMPILATION`'s `Flags:` (C++ lists its optional Nexus features).
    pub flags: &'static [(bool, &'static str)],
}

impl BoardInfo {
    /// Placeholder until the firmware reports its board.
    pub const UNKNOWN: Self = Self {
        env: "unknown",
        arch: "unknown",
        mcu: "Unknown",
        radio: "Unknown",
        radio_tcxo: false,
        build_date: "unknown",
        hw_model: 0,
        flags: &[],
    };
}

/// The stored LoRa config that `LORA` prints. Like C++, these are the
/// config fields as saved, not the live link (with a preset active the
/// custom SF/BW/CR fields are whatever was last stored).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoRaInfo {
    /// `lora.spread_factor`.
    pub spread_factor: u32,
    /// `lora.bandwidth`, as stored (62 for 62.5 kHz).
    pub bandwidth: u32,
    /// `lora.coding_rate`.
    pub coding_rate: u32,
    /// `lora.modem_preset` number.
    pub modem_preset: u32,
    /// `lora.use_preset`.
    pub use_preset: bool,
    /// `lora.override_frequency` in MHz, 0 when unset.
    pub override_frequency_mhz: f32,
    /// `lora.tx_power` in dBm.
    pub tx_power_dbm: i32,
    /// `lora.ignore_mqtt`.
    pub ignore_mqtt: bool,
    /// `lora.config_ok_to_mqtt`.
    pub ok_to_mqtt: bool,
    /// `device.rebroadcast_mode` number.
    pub rebroadcast_mode: u32,
    /// `lora.region` code.
    pub region: u32,
}

/// The radio side of `TIER` (C++ `LR2021Interface` and the staged LoRa
/// config).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TierRadio {
    /// A preset's main link, applied 5 s later as C++ `pendingLoRaConfig`
    /// (`use_preset` off, CR 5). `bridges`: also turn the RNode bridge and
    /// JenCore on.
    StageLora {
        /// Main SF.
        sf: u8,
        /// Bandwidth in kHz.
        bw_khz: f32,
        /// Carrier in MHz.
        freq_mhz: f32,
        /// Turn the RNode bridge and JenCore on.
        bridges: bool,
    },
    /// `TIER APPLY`: reconfigure the radio with the table.
    Apply,
    /// `TIER CLEAR`/`OFF`: drop the side detectors.
    Clear,
}

/// One channel slot as stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelSlot {
    /// Slot index 0..8.
    pub index: u8,
    /// 0 disabled, 1 primary, 2 secondary.
    pub role: u8,
    /// Name (11 bytes at most).
    pub name: String<12>,
    /// PSK bytes as stored (0, 1, 16 or 32 bytes).
    pub psk: Vec<u8, 32>,
}

/// A decoded `SharedContact` (C++ `DU`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContactView {
    /// `node_num`.
    pub num: u32,
    /// `user.long_name`.
    pub long_name: String<40>,
    /// `user.short_name`.
    pub short_name: String<8>,
    /// `user.hw_model`.
    pub hw_model: i32,
    /// `user.role`.
    pub role: u8,
    /// `user.public_key` (zeros when absent, as C++ prints it).
    pub public_key: [u8; 32],
}

/// One `SETCONFIG` change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConfigValue {
    /// `device.node_info_broadcast_secs`.
    NodeInfo(u32),
    /// `telemetry.device_update_interval`.
    DeviceTelemetry(u32),
    /// `telemetry.environment_update_interval`.
    EnvironmentTelemetry(u32),
    /// `telemetry.power_update_interval`.
    PowerTelemetry(u32),
    /// `position.position_broadcast_secs`.
    Position(u32),
    /// `position.position_broadcast_smart_enabled`.
    SmartPosition(bool),
    /// `position.fixed_position`.
    FixedPosition(bool),
    /// `position.gps_enabled`.
    Gps(bool),
    /// A fixed position (latitude_i, longitude_i), as the admin
    /// `set_fixed_position`.
    Location(i32, i32),
}

/// A staged LoRa change (C++ `pendingConfig`, applied 5 s later).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LoraStage {
    /// Apply the current config again (after a preamble or syncword
    /// override changed).
    Reapply,
    /// Manual modem: `use_preset` off, SF, BW code, CR and frequency;
    /// `region` too when set.
    Manual {
        /// Spreading factor.
        sf: u8,
        /// Bandwidth code (62 for 62.5 kHz).
        bw: u16,
        /// Coding rate denominator.
        cr: u8,
        /// `override_frequency` in MHz.
        freq_mhz: f32,
        /// A new region code, or `None` to keep it.
        region: Option<u32>,
    },
}

/// Nexus `SETFLRC <br> <cr> [bt] [pre]` (C++ `NexusAltModem` mode 2): the
/// mesh link on the LR2021's FLRC modem. RAM only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlrcSetting {
    /// Bit rate in kbps, one of [`FlrcSetting::BITRATES_KBPS`].
    pub bitrate_kbps: u16,
    /// 2 = 1/2, 3 = 3/4, 4 = uncoded.
    pub cr: u8,
    /// 0 = no filter, 1 = BT 0.3, 2 = BT 0.5.
    pub bt: u8,
    /// Preamble bits as given (4..=32, steps of 4).
    pub preamble_bits: u16,
}

impl FlrcSetting {
    /// The LR2021's FLRC bit rates in kbps (C++ `kLr2021FlrcRates`).
    pub const BITRATES_KBPS: [u16; 8] = [260, 325, 520, 650, 1040, 1300, 2080, 2600];

    /// Whether an LR2021 takes it (C++ `SETFLRC`'s LR2021 checks).
    pub fn valid(&self) -> bool {
        Self::BITRATES_KBPS.contains(&self.bitrate_kbps)
            && (2..=4).contains(&self.cr)
            && self.bt <= 2
            && (4..=32).contains(&self.preamble_bits)
            && self.preamble_bits.is_multiple_of(4)
    }

    /// The coding rate as C++ prints it.
    pub fn cr_name(&self) -> &'static str {
        match self.cr {
            2 => "1/2",
            3 => "3/4",
            _ => "1/1",
        }
    }
}

/// Nexus `SETFSK <br> [dev] [rxbw] [pre]` (C++ `NexusAltModem` mode 1): the
/// mesh link on FSK. RAM only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FskSetting {
    /// Bit rate in bit/s.
    pub bitrate_bps: u32,
    /// Frequency deviation in Hz.
    pub deviation_hz: u32,
    /// Receive bandwidth in Hz.
    pub rx_bandwidth_hz: u32,
    /// Preamble bits as given.
    pub preamble_bits: u16,
}

/// What `SETFSK` or `SETFLRC` put the mesh link on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AltModem {
    /// `SETFSK`.
    #[cfg(feature = "gfsk")]
    Fsk(FskSetting),
    /// `SETFLRC`.
    Flrc(FlrcSetting),
}

/// What a `CONVOLUTIONAL` change came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvolutionalChange {
    /// Taken; the radio sends with it from now on.
    Done,
    /// The radio has no convolutional rates (not an LR2021).
    Unsupported,
    /// `SETFSK` or `SETFLRC` is on: LoRa only.
    AltModem,
}

/// `SETADSB`: the LR2021 as an ADS-B receiver (OxiMesh).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdsbStatus {
    /// This node can receive ADS-B (an LR2021, built with it).
    pub supported: bool,
    /// On, or staged to go on.
    pub on: bool,
    /// Frames heard since it went on.
    pub frames: u32,
    /// Frames whose parity check failed since it went on.
    pub bad: u32,
    /// The raw tunnel (`RAW_TUNNEL_TO_PHONE`) is on, so frames reach the
    /// phone.
    pub jraw: bool,
}

/// The radio as configured, for `LORA-STATUS`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RadioStatus {
    /// Carrier in MHz.
    pub freq_mhz: f32,
    /// Bandwidth in kHz.
    pub bw_khz: f32,
    /// Spreading factor.
    pub sf: u8,
    /// Coding rate denominator (5..8).
    pub cr: u8,
    /// Preamble symbols.
    pub preamble: u16,
    /// Contention slot in ms.
    pub slot_ms: u32,
    /// The sync byte on air (0x2B by default).
    pub sync_byte: u8,
    /// Transmit power at the chip in dBm.
    pub chip_power_dbm: i32,
    /// The radio can listen on the SX126x hybrid word (0x14B4), and does.
    pub hybrid: Option<bool>,
    /// The JenCore persona is built in (C++ `MultiP`), and switched on.
    pub jencore: Option<bool>,
    /// The RNode persona is on.
    pub rnode: bool,
}

/// What `CONFIG` shows: intervals in seconds as configured (0 = default).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ConfigView {
    /// `device.role`.
    pub role: u8,
    /// `device.node_info_broadcast_secs`.
    pub node_info_secs: u32,
    /// `telemetry.device_update_interval`.
    pub device_telemetry_secs: u32,
    /// `telemetry.environment_update_interval`.
    pub environment_secs: u32,
    /// `telemetry.power_update_interval`.
    pub power_secs: u32,
    /// `position.position_broadcast_secs`.
    pub position_secs: u32,
    /// `position.position_flags`.
    pub position_flags: u32,
    /// `position.position_broadcast_smart_enabled`.
    pub smart_position: bool,
    /// `position.gps_enabled` (deprecated field, still printed by C++).
    pub gps_enabled: bool,
    /// `position.fixed_position`.
    pub fixed_position: bool,
    /// Our own position (latitude_i, longitude_i), when known.
    pub position: Option<(i32, i32)>,
}

/// One channel slot for `CH`/`CHASH`.
#[derive(Clone, Debug)]
pub struct ChannelSummary {
    /// Slot index.
    pub index: u8,
    /// Channel name.
    pub name: String<12>,
    /// Primary, secondary or disabled.
    pub role: &'static str,
    /// Channel role number from the protobuf enum.
    pub role_id: u8,
    /// One-byte on-air hash.
    pub hash: u8,
}

/// One peer for `NODES`/`NODEDB`.
#[derive(Clone, Debug)]
pub struct NodeSummary {
    /// Node number.
    pub num: u32,
    /// Short name.
    pub short_name: String<8>,
    /// Long name.
    pub long_name: String<40>,
    /// Device role.
    pub role: &'static str,
    /// Last SNR in quarter-decibels.
    pub snr_q4: i16,
    /// Hops away, when known.
    pub hops_away: Option<u8>,
    /// Last heard wall-clock time, when known.
    pub last_heard_epoch: Option<u32>,
    /// Channel index last heard on.
    pub channel: u8,
    /// True when the last observation arrived over MQTT.
    pub via_mqtt: bool,
    /// Marked as a favourite.
    pub favorite: bool,
    /// Marked as ignored.
    pub ignored: bool,
    /// A NodeInfo (user) has been received from it.
    pub has_user: bool,
    /// Its 32-byte public key, when known.
    pub public_key: Option<[u8; 32]>,
    /// A valid XEdDSA signature from it was seen (NodeInfo bitfield bit 9).
    pub xeddsa_signed: bool,
    /// The key was verified by hand (NodeInfoLite bitfield bit 0).
    pub key_verified: bool,
}

/// One node's full record, for `FNODE`.
#[derive(Clone, Debug)]
pub struct NodeDetail {
    /// The fields `NODES` shows.
    pub summary: NodeSummary,
    /// `User.hw_model` as its number.
    pub hw_model: i32,
    /// `User.is_licensed`.
    pub licensed: bool,
    /// The key was verified by hand (NodeInfoLite bitfield bit 0).
    pub key_verified: bool,
    /// Latitude/longitude (1e-7 degrees) and altitude (m), when known.
    pub position: Option<(i32, i32, i32)>,
    /// Last byte of the next hop toward it (0 when none).
    pub next_hop: u8,
    /// Voltage, battery percent and uptime seconds, when reported.
    pub metrics: Option<(f32, u32, u32)>,
}

/// Static RAM and main-stack use, for `RAM`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RamInfo {
    /// Bytes of `.data` and `.bss`.
    pub static_used: usize,
    /// Deepest main-stack use seen since boot (high-water mark), in bytes.
    pub stack_used: usize,
    /// Size of the main stack in bytes.
    pub stack_total: usize,
    /// External PSRAM in bytes (0: none), and how much OxiMesh has placed
    /// in it.
    pub psram_total: usize,
    /// PSRAM bytes in use.
    pub psram_used: usize,
    /// Largest block the heap can hand out now and the smallest such value
    /// since boot, in bytes; `None` where the platform cannot measure it.
    pub heap_largest: Option<(usize, usize)>,
}

/// A Station G3 front-end control pin (C++ `G3_DISABLED/OFF/ON`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum G3Pin {
    /// A jumper held the pin high at boot: firmware leaves it alone.
    Disabled,
    /// PA: input (Hi-Z); LNA: output high (bypassed).
    Off,
    /// PA: output high; LNA: output low.
    On,
}

/// Which Station G3 front-end part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum G3Part {
    /// The PA (GPIO9, active high).
    Pa,
    /// The LNA (GPIO10, active low).
    Lna,
}

/// One subsystem that is not working fully, for `FAULTS`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultLine {
    /// The subsystem's name (Storage, Radio, BLE...).
    pub subsystem: &'static str,
    /// DEGRADED or FAILED.
    pub health: &'static str,
    /// Why, in a few words.
    pub note: heapless::String<64>,
}

/// The Oxi Backup in flash, for `OXIBACKUP`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupInfo {
    /// Write counter.
    pub sequence: u32,
    /// Bytes used of the 4 KiB page.
    pub bytes: usize,
    /// Backed-up node number.
    pub node_num: u32,
    /// Whether it is the CRC-32 of the backed-up public key.
    pub node_matches_key: bool,
    /// Backed-up short name.
    pub short_name: heapless::String<5>,
    /// Channels in it.
    pub channels: usize,
    /// BLE bonds in it.
    pub bonds: usize,
    /// Nexus vault bytes in it.
    pub nexus_bytes: usize,
    /// Oxi vault bytes in it.
    pub oxi_bytes: usize,
    /// The Nexus vault did not fit and is not in it.
    pub nexus_left_out: bool,
    /// The Oxi vault did not fit and is not in it.
    pub oxi_left_out: bool,
    /// The Nexus vault in it is this newer version: a restore ignores it.
    pub nexus_newer: Option<u32>,
    /// The Oxi vault in it is this newer version: a restore ignores it.
    pub oxi_newer: Option<u32>,
    /// More BLE bonds than it keeps: none are in it.
    pub bonds_left_out: bool,
    /// A setting did not fit and restores as its default.
    pub fields_defaulted: bool,
}

/// Why `OXIBACKUP` could not act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupProblem {
    /// The board keeps no backup page.
    Unsupported,
    /// The page holds no valid backup; the reason in a few words.
    NoBackup(&'static str),
    /// `/nexus FREEZE` is on: only `SAVE` and `DBFLUSH` write then.
    Frozen,
}

/// The Station G3 PA and LNA states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct G3Frontend {
    /// The PA.
    pub pa: G3Pin,
    /// The LNA.
    pub lna: G3Pin,
}

/// How an ESP32 node takes firmware updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtaMode {
    /// Meshtastic style: reboot into the OTA loader in `app1`, which writes
    /// the new firmware into `app0`.
    Loader,
    /// A/B: the running firmware writes the other app slot itself, then boots
    /// it; the previous firmware stays there for a rollback.
    AB,
}

/// The app descriptor (`esp_app_desc_t`) of an ESP32 app image.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppDescriptor {
    /// `project_name`, e.g. `MeshtasticOTA` for the OTA loader.
    pub project: String<32>,
    /// `version`.
    pub version: String<32>,
    /// `time` of the build.
    pub time: String<16>,
    /// `idf_ver`.
    pub idf: String<32>,
    /// `app_elf_sha256`.
    pub elf_sha256: [u8; 32],
}

impl AppDescriptor {
    /// True for the Meshtastic OTA loader (any variant).
    pub fn is_ota_loader(&self) -> bool {
        self.project.starts_with("MeshtasticOTA")
    }
}

/// One ESP32 app partition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppSlot {
    /// Flash offset.
    pub address: u32,
    /// Size in bytes.
    pub size: u32,
    /// True for the slot this firmware runs from.
    pub booted: bool,
    /// The image's descriptor; `None` when the slot holds no valid image.
    pub app: Option<AppDescriptor>,
}

/// OTA state of an ESP32 node, for `WIFIOTA`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtaStatus {
    /// How the next update is taken.
    pub mode: OtaMode,
    /// `app0` (`ota_0`).
    pub app0: AppSlot,
    /// `app1` (`ota_1`), where C++ keeps the OTA loader.
    pub app1: AppSlot,
}

/// MQTT state for the `MQTT` command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MqttStatus {
    /// `moduleConfig.mqtt.enabled`.
    pub enabled: bool,
    /// The direct broker connection is up.
    pub connected: bool,
    /// The phone app is the broker client (`proxy_to_client_enabled`).
    pub proxy: bool,
    /// Configured broker address (empty means the default server).
    pub address: String<64>,
    /// Map reports on.
    pub map_reports: bool,
}

/// A per-node flag in the NodeDB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeFlag {
    /// Favourite (`FAV`).
    Favorite,
    /// Ignored (`IGNORE`): its packets are dropped.
    Ignored,
}

/// Last known position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionInfo {
    /// Latitude in 1e-7 degrees.
    pub latitude_i: i32,
    /// Longitude in 1e-7 degrees.
    pub longitude_i: i32,
    /// Altitude in metres.
    pub altitude: i32,
    /// Wall-clock time attached to the position.
    pub time: u32,
}

/// Device telemetry snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TelemetryInfo {
    /// Battery percentage, 0-100.
    pub battery_level: Option<u8>,
    /// Battery voltage in millivolts.
    pub voltage_mv: Option<u32>,
    /// Channel utilization percentage.
    pub channel_utilization: Option<f32>,
    /// Transmit airtime percentage.
    pub air_util_tx: Option<f32>,
    /// Seconds since boot.
    pub uptime_secs: u32,
}

/// Phone/BLE/WiFi state for `PHONE` and `WIFI`.
#[derive(Clone, Debug)]
pub struct TransportInfo {
    /// True while a phone session is active on the USB serial port.
    pub serial_active: bool,
    /// True when BLE is compiled in and enabled by configuration.
    pub ble_enabled: bool,
    /// True while a BLE client is connected.
    pub ble_connected: bool,
    /// Current BLE pairing PIN, when pairing.
    pub ble_pin: Option<u32>,
    /// True when the firmware has WiFi at all.
    pub wifi_present: bool,
    /// True while WiFi is associated and configured.
    pub wifi_connected: bool,
    /// WiFi SSID.
    pub wifi_ssid: String<32>,
    /// IPv4 address bytes.
    pub wifi_ip: [u8; 4],
    /// Received signal strength of the access point, when known.
    pub wifi_rssi: Option<i8>,
    /// Access point MAC address, when known.
    pub wifi_bssid: Option<[u8; 6]>,
    /// Address and port of the app connected over TCP, if one is.
    pub wifi_app: Option<([u8; 4], u16)>,
}

/// Packet counters for `STATS`, named after the C++ counters they mirror.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PacketStats {
    /// Frames received intact (`rxGood`).
    pub rx_good: u32,
    /// Frames received with a CRC or header error (`rxBad`).
    pub rx_bad: u32,
    /// Packets dropped as duplicates (`Router::rxDupe`).
    pub rx_dupe: u32,
    /// Frames transmitted (`txGood`).
    pub tx: u32,
    /// Relayed frames transmitted (`txRelay`).
    pub tx_relay: u32,
    /// Relays cancelled because another node relayed first
    /// (`txRelayCanceled`).
    pub tx_relay_canceled: u32,
    /// Frames dropped before transmission, e.g. on a full queue (`txDrop`).
    pub tx_drop: u32,
    /// Average noise floor in dBm, when measured.
    pub noise_dbm: Option<i32>,
}

/// NodeDB totals for `DBINFO`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeCounts {
    /// Nodes in the database, including us.
    pub total: usize,
    /// Database capacity (C++ `MAX_NUM_NODES`).
    pub capacity: usize,
    /// Nodes heard in the last two hours, including us.
    pub online: usize,
    /// Nodes heard directly (0 hops away).
    pub direct: usize,
    /// Favourite nodes.
    pub favorites: usize,
}

/// Wall-clock time for `TIME`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeInfo {
    /// Seconds since the Unix epoch. Like C++ `getTime()`, this counts from
    /// boot when no clock source has set the time yet.
    pub utc: u32,
    /// Clock source as C++ `RtcName` spells it: None, Device, Net, NTP, GPS.
    pub quality: &'static str,
}

/// Metadata from the last decoded packet for `RSSI`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxSummary {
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
    /// Last relay low byte, or 0 for direct.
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

/// CPU clock and core state, for platforms that can report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuInfo {
    /// Current CPU clock in MHz, as the clock tree reports it.
    pub mhz: u16,
    /// CPU clock measured against an independent timer, when the platform
    /// can count cycles. Confirms the hardware followed the clock tree.
    pub measured_mhz: Option<u16>,
    /// Cores currently running (not clock-gated or stalled).
    pub cores_running: u8,
    /// Cores the chip has.
    pub cores_total: u8,
    /// Speeds `CPU <MHz>` accepts; empty when the clock is fixed.
    pub selectable_mhz: &'static [u16],
}

/// Super deep sleep settings and state (`SDS`, `BATSLEEP`, `WINTER`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SleepView {
    /// The board can deep sleep.
    pub supported: bool,
    /// The button can wake it (else only a timer does).
    pub button_wake: bool,
    /// `sds_secs` or its default; `u32::MAX` means until the button.
    pub sds_secs: u32,
    /// `BATSLEEP`.
    pub bat_sleep: bool,
    /// The `WINTER` window, minutes after midnight, when on.
    pub winter: Option<(u16, u16)>,
    /// `device.tzdef` is set: the window is local time, else UTC.
    pub local_time: bool,
    /// Minutes after (local or UTC) midnight now, with a valid clock.
    pub minute_now: Option<u16>,
}

/// Why a CPU clock change was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuSetError {
    /// The platform has no adjustable clock.
    Unsupported,
    /// The requested speed is not one of `selectable_mhz`.
    InvalidSpeed,
    /// Wi-Fi is enabled. Upstream keeps 240 MHz with Wi-Fi because the
    /// ESP32 Wi-Fi stack is unstable below it (`sleep.cpp` `setCPUFast`).
    WifiActive,
}

/// The latest environment reading (`ENV`, `SENSORS`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EnvironmentReading {
    /// °C.
    pub temperature: Option<f32>,
    /// % relative humidity.
    pub humidity: Option<f32>,
    /// hPa.
    pub pressure: Option<f32>,
    /// Lux.
    pub lux: Option<f32>,
    /// UV index.
    pub uv_lux: Option<f32>,
}

/// The latest power-sensor reading (`POWER`, `SENSORS`): per channel the
/// voltage (V) and current (mA) when known.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PowerReading {
    /// Channels 1-3.
    pub channels: [(Option<f32>, Option<f32>); 3],
}

/// `config.power` as `PMGT` shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PowerConfigView {
    /// `is_power_saving`.
    pub power_saving: bool,
    /// `on_battery_shutdown_after_secs`.
    pub shutdown_secs: u32,
    /// `wait_bluetooth_secs`.
    pub bluetooth_wait_secs: u32,
    /// `sds_secs`.
    pub sds_secs: u32,
    /// `ls_secs`.
    pub ls_secs: u32,
    /// `min_wake_secs`.
    pub min_wake_secs: u32,
}

/// One `PMGT` change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PowerChange {
    /// `is_power_saving`.
    Saving(bool),
    /// `on_battery_shutdown_after_secs`.
    Shutdown(u32),
    /// `wait_bluetooth_secs`.
    BluetoothWait(u32),
    /// `sds_secs`.
    Sds(u32),
    /// `ls_secs`.
    Ls(u32),
    /// `min_wake_secs`.
    MinWake(u32),
    /// `adc_multiplier_override`.
    AdcMultiplier(f32),
}

/// A device found on the I2C bus at boot (`SENSORS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct I2cDevice {
    /// 7-bit address.
    pub address: u8,
    /// C++ `nexusDeviceTypeName`.
    pub name: &'static str,
}

/// GPS state for `SENSORS`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpsStatus {
    /// Switched off: nothing else is filled in.
    pub off: bool,
    /// A fix.
    pub lock: bool,
    /// Satellites in use.
    pub satellites: u32,
    /// Position dilution of precision.
    pub pdop: f32,
    /// Latitude × 1e7.
    pub latitude_i: i32,
    /// Longitude × 1e7.
    pub longitude_i: i32,
    /// Altitude in metres.
    pub altitude: i32,
}

/// Why `GPIO` could not touch a pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpioError {
    /// The board uses it (radio, flash, display, buttons, USB).
    Reserved,
    /// No such pin, or no GPIO access on this platform.
    Unavailable,
}

/// A `GPIO M` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpioMode {
    /// Input without pull.
    Input,
    /// Push-pull output.
    Output,
    /// Input with pull-up.
    PullUp,
}

/// The command packet's signature, for `CHECKSIG`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestSignature {
    /// Signature bytes on the packet (64 when signed, 0 for local).
    pub size: u8,
    /// It verified against the sender's key.
    pub upstream_verified: bool,
    /// The trusted key it verified against: `A0`-`A2` admin, `S0`-`S3`
    /// SKEY, `M1`-`M4` master.
    pub trusted: Option<String<4>>,
}

/// What `TRACE` got from [`NexusContext::start_trace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceStart {
    /// Sent; the result follows.
    Started,
    /// Another trace is still running.
    Busy,
    /// Not sent: ourselves, broadcast, or within the 15 s cooldown.
    Failed,
}

/// Bluetooth TX power for `BLE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlePower {
    /// In effect, dBm.
    pub dbm: i8,
    /// The stack can change it while running.
    pub settable: bool,
    /// The values it takes, for the usage text.
    pub help: &'static str,
}

/// How a pinned packet goes out (`TRACESF`; C++ `NexusTxHook::setOverride`
/// with `pinned`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxPin {
    /// Spreading factor.
    pub sf: u8,
    /// LoRa sync byte, or `None` for the main one.
    pub sync_byte: Option<u8>,
    /// dBm, or `None` for the configured power.
    pub power_dbm: Option<i8>,
}

/// One packet in the `RSSILOG` ring (C++ `NexusSignalEntry`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SignalEntry {
    /// Sender.
    pub from: u32,
    /// RSSI, dBm.
    pub rssi: i8,
    /// SNR, dB.
    pub snr: f32,
    /// Hop start and the hop limit left.
    pub hop_start: u8,
    /// See `hop_start`.
    pub hop_limit: u8,
    /// Last relay's low byte.
    pub relay: u8,
    /// Seconds since it was heard.
    pub age_secs: u32,
}

/// A `PRESET` as `PRESETSCAN` and `PRESETSWEEP` listen on it, or a link
/// given by hand (`FREQSCAN`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanPreset {
    /// Its name; empty for `FREQSCAN`.
    pub name: &'static str,
    /// Spreading factor.
    pub sf: u8,
    /// Bandwidth, kHz code (62 is 62.5).
    pub bw: u16,
    /// Coding rate denominator.
    pub cr: u8,
    /// Frequency in MHz.
    pub freq_mhz: f32,
}

/// How a `PRESETSCAN` or `PRESETSWEEP` request went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetScanStart {
    /// The radio leaves once the reply is out; the result answers later.
    Started,
    /// One is running already.
    Busy,
    /// ADS-B or the RNode host has the radio.
    RadioTaken,
    /// Not on this node.
    Unsupported,
}

/// How a scan request went (`NETSCAN`, `CLIENTSCAN`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanStart {
    /// Collecting; the result answers later.
    Started,
    /// A scan is already running, with this many seconds left.
    Busy(u32),
    /// The packet could not be queued.
    Failed,
}

/// Meshtastic-side contention for `JC STATS` (C++ `ContentionStats`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeshtasticContention {
    /// Good receives.
    pub rx_good: u32,
    /// Damaged receives.
    pub rx_bad: u32,
    /// Our transmits.
    pub tx_good: u32,
    /// Sends that found the channel busy.
    pub cad_busy: u32,
    /// Meshtastic airtime sent, ms.
    pub tx_airtime_ms: u32,
    /// Meshtastic airtime heard, ms.
    pub rx_airtime_ms: u32,
    /// Channel utilization, percent.
    pub channel_util: f32,
    /// TX utilization, percent.
    pub tx_util: f32,
}

/// OxiRNode's runtime state for `JRNODE STATUS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RNodeView {
    /// The host link is TCP (ESP32); else BLE (nRF).
    pub tcp_link: bool,
    /// A host is connected.
    pub connected: bool,
    /// Packets (and bytes) from the air given to the host.
    pub rx_packets: u32,
    /// Received bytes.
    pub rx_bytes: u32,
    /// Packets (and bytes) from the host put on the air.
    pub tx_packets: u32,
    /// Sent bytes.
    pub tx_bytes: u32,
    /// Last received packet's RSSI in dBm.
    pub last_rssi: i16,
    /// Last received packet's SNR in quarter dB.
    pub last_snr_q4: i8,
}

/// OxiCore's runtime state for `JC`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JenCoreView {
    /// Relay counters.
    pub counters: oximesh_meshcore::repeater::Counters,
    /// Our public key, once loaded.
    pub identity: Option<[u8; 32]>,
    /// Node type our ADVERTs announce.
    pub node_type: u8,
    /// Companion contacts.
    pub contacts: u32,
    /// Listening on the hybrid word.
    pub hybrid: bool,
    /// The `/jencore.bin` policy.
    pub policy: oximesh_meshcore::policy::Policy,
    /// Meshtastic-side numbers for `STATS`.
    pub meshtastic: MeshtasticContention,
    /// Neighbours from the last `DISCOVER`.
    pub neighbors: heapless::Vec<oximesh_meshcore::repeater::Neighbor, 8>,
    /// A discovery is collecting replies.
    pub discovery_active: bool,
}

/// HopScaling's state for `HOPSCALE` / `HSC WANTS`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HopScaleView {
    /// Histogram entries (of 128) and fill percentage.
    pub entries: u8,
    /// Fill of the 128 slots, percent.
    pub fill_pct: u8,
    /// Sampling and filtering denominators (`1/n`).
    pub sampling: u8,
    /// See `sampling`.
    pub filtering: u8,
    /// Hops the last run suggested and settled on.
    pub suggested_hop: u8,
    /// See `suggested_hop`.
    pub required_hop: u8,
    /// 0.25 (strict) to 1.0 (generous).
    pub politeness: f32,
    /// Nodes per hop count, and their total.
    pub per_hop: [u16; 8],
    /// See `per_hop`.
    pub per_hop_total: u16,
    /// new, returning, lapsed, older than 4 h, aging out.
    pub trend: [u16; 5],
    /// Scaled nodes per hour, h0 = the hour just completed.
    pub per_hour: [u16; 13],
    /// The configured hop limit (3 when unset).
    pub user_hop: u8,
}

/// A traffic management setting `TM` can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrafficSetting {
    /// Seconds between identical positions of a node.
    PositionInterval,
    /// Seconds of the rate limit window.
    RateWindow,
    /// Packets of a node in that window.
    RateMax,
    /// Undecodable packets of a node in five minutes.
    UnknownMax,
}

/// The traffic management module: its config and what it dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrafficManagement {
    /// Seconds between identical positions of a node (0: off).
    pub position_interval: u32,
    /// Seconds of the rate limit window (0: off).
    pub rate_window: u32,
    /// Packets of a node in that window (0: off).
    pub rate_max: u32,
    /// Undecodable packets of a node in five minutes (0: off).
    pub unknown_max: u32,
    /// Positions dropped.
    pub positions: u32,
    /// Packets over the rate limit dropped.
    pub rate_limited: u32,
    /// Undecodable packets dropped.
    pub unknown: u32,
}

/// Read/write access commands need from the firmware.
///
/// Methods are intentionally cheap: handlers run on the phone task while the
/// radio task may be waiting for airtime. Snapshots clone small state; writes
/// go through the existing task channels.
pub trait NexusContext {
    /// Identity, uptime and memory snapshot.
    fn system(&self) -> SystemInfo;

    /// Static RAM and stack use. All zero where the platform does not measure it.
    fn ram(&self) -> RamInfo {
        RamInfo::default()
    }

    /// MQTT configuration and link state.
    fn mqtt_status(&self) -> MqttStatus {
        MqttStatus::default()
    }

    /// OxiMesh vault: MQTT RAW uplink mode (0 off, 1 uncovered, 2 all).
    fn mqtt_raw_mode(&self) -> u8 {
        0
    }

    /// Sets the MQTT RAW uplink mode (RAM; SAVE writes `/oximesh.bin`).
    fn set_mqtt_raw_mode(&mut self, _mode: u8) {}

    /// OxiMesh vault: format an unreadable filesystem at boot (default on).
    fn autoformat(&self) -> bool {
        true
    }

    /// Sets AUTOFORMAT (RAM; SAVE writes `/oximesh.bin`).
    fn set_autoformat(&mut self, _on: bool) {}

    /// Writes C++ `FULLCONFIGDUMP`'s sections.
    #[cfg(feature = "cmd-full-config-dump")]
    fn write_config_dump(&self, _out: &mut dyn core::fmt::Write) {}

    /// Runs `JW <args>` and writes its reply.
    #[cfg(feature = "jenwan")]
    fn jenwan(&mut self, _args: &str, _out: &mut dyn core::fmt::Write) {}

    /// `OXIOTA <args>`: writes the answer; false for unknown arguments.
    #[cfg(feature = "radio-ota")]
    fn radio_ota(&mut self, _args: &str, _out: &mut dyn core::fmt::Write) -> bool {
        false
    }

    /// ESP32 app slots and OTA mode; `None` on boards without them.
    fn ota_status(&self) -> Option<OtaStatus> {
        None
    }

    /// Switches how the next update is taken. The error is shown to the user.
    fn set_ota_mode(&mut self, _mode: OtaMode) -> Result<(), &'static str> {
        Err("Only available on ESP32")
    }

    /// Boots the other app slot after a short delay. The error is shown to
    /// the user.
    fn rollback(&mut self) -> Result<(), &'static str> {
        Err("Only available on ESP32")
    }

    /// The Station G3 PA/LNA states; `None` on other boards.
    fn g3_frontend(&self) -> Option<G3Frontend> {
        None
    }

    /// Subsystems that are degraded or failed (`FAULTS`); empty when all
    /// is well.
    fn faults(&self) -> heapless::Vec<FaultLine, 7> {
        heapless::Vec::new()
    }

    /// Whether the preference storage is unreadable (the node runs on RAM
    /// defaults). `FSFORMAT` only works then.
    fn storage_unreadable(&self) -> bool {
        false
    }

    /// Starts `FSFORMAT CONFIRM`: erase and format on the next boot. Returns
    /// a reason when refused.
    fn format_storage(&mut self) -> Result<(), &'static str> {
        Err("not supported on this board")
    }

    /// The Oxi Backup in flash (`OXIBACKUP`).
    fn backup_status(&self) -> Result<BackupInfo, BackupProblem> {
        Err(BackupProblem::Unsupported)
    }

    /// Writes the Oxi Backup now (`OXIBACKUP NOW`).
    fn backup_now(&mut self) -> Result<(), BackupProblem> {
        Err(BackupProblem::Unsupported)
    }

    /// Restores the Oxi Backup at the next boot and reboots
    /// (`OXIBACKUP RESTORE CONFIRM`).
    fn backup_restore(&mut self) -> Result<(), BackupProblem> {
        Err(BackupProblem::Unsupported)
    }

    /// Drives a Station G3 front-end pin (not a DISABLED one).
    fn g3_set(&mut self, _part: G3Part, _on: bool) {}

    /// Re-reads the G3 jumpers and applies the vault bits, as at boot.
    fn g3_reinit(&mut self) -> Option<G3Frontend> {
        None
    }

    /// Current LoRa modem snapshot.
    fn lora(&self) -> LoRaInfo;

    /// Configured channel slots.
    fn channels(&self) -> Vec<ChannelSummary, MAX_CHANNEL_VIEW>;

    /// Calls `visit` for every peer node in NodeDB order, excluding ourselves.
    fn visit_nodes(&self, visit: &mut dyn FnMut(&NodeSummary));

    /// Chip facts for `MCUINFO`, when the board crate reported them.
    fn mcu_facts(&self) -> Option<McuFacts> {
        None
    }

    /// One hardware random number (`MCUINFO`'s RNG sample).
    fn random_sample(&self) -> u32 {
        0
    }

    /// The screen brightness (1..=255), when the board has a screen.
    fn screen_brightness(&self) -> Option<u8> {
        None
    }

    /// Sets and saves the screen brightness.
    fn set_screen_brightness(&mut self, _level: u8) {}

    /// The traffic management module (`TM`); `None` when it is not built in.
    fn traffic_management(&self) -> Option<TrafficManagement> {
        None
    }

    /// Changes and saves one traffic management setting.
    fn set_traffic_management(&mut self, _setting: TrafficSetting, _value: u32) {}

    /// Sets the traffic management counters back to zero.
    fn reset_traffic_management(&mut self) {}

    /// One peer node's full record (`FNODE`), when known.
    fn node_detail(&self, _num: u32) -> Option<NodeDetail> {
        None
    }

    /// Last phone-supplied or GPS position.
    fn position(&self) -> Option<PositionInfo>;

    /// Device telemetry snapshot.
    fn telemetry(&self) -> TelemetryInfo;

    /// Phone/BLE/WiFi state.
    fn transports(&self) -> TransportInfo;

    /// Packet counters.
    fn stats(&self) -> PacketStats;

    /// NodeDB totals for `DBINFO`.
    fn node_counts(&self) -> NodeCounts;

    /// Wall-clock time and its source for `TIME`.
    fn time(&self) -> TimeInfo;

    /// Metadata from the most recent decoded packet.
    fn last_rx(&self) -> Option<RxSummary>;

    /// Current wall-clock epoch seconds, when known.
    fn epoch_now(&self) -> Option<u32>;

    /// Sets the wall clock from epoch seconds.
    fn set_epoch_seconds(&mut self, epoch: u32);

    /// Stable device identifier bytes.
    fn device_id(&self) -> Vec<u8, 16>;

    /// The main detector's live SF and bandwidth in kHz (C++
    /// `lr2021->getSF()` / `getBW()`), for `TIER`.
    fn tier_link(&self) -> (u8, f32);

    /// Runs `f` on the traffic counters (C++ `updateStats`), in place: they
    /// are about 4.8 KiB.
    fn with_traffic(&self, f: &mut dyn FnMut(&crate::traffic::TrafficStats));

    /// The command packet's sender (C++ `mp.from`; 0 for the phone).
    fn requester(&self) -> u32 {
        0
    }

    /// The channel slot the command arrived on (C++ `mp.channel`).
    fn request_channel(&self) -> u8 {
        0
    }

    /// The command was a DM to us (C++ `mp.to == our node`), as nested
    /// commands under `R DM` see it.
    fn request_to_us(&self) -> bool {
        false
    }

    /// The command packet itself was a DM to us: `R DM` does not change
    /// it. Scope::Targeted goes by this (review C-02).
    fn request_dm(&self) -> bool {
        self.request_to_us()
    }

    /// The command came from this node (C++ `isFromUs`): our own phone's
    /// broadcast, which runs here too.
    fn request_from_us(&self) -> bool {
        false
    }

    /// Sends a text from us, as C++ `service->sendToMesh` (PKI for a DM when
    /// the key is known).
    fn send_text(&mut self, _to: u32, _channel: u8, _text: &str, _want_ack: bool) {}

    /// Broadcasts a `StatusMessage` (NODE_STATUS_APP) on a channel.
    fn send_status(&mut self, _text: &str, _channel: u8) {}

    /// Sends our position to `to` on a channel (C++ `sendOurPosition`).
    fn send_position(&mut self, _to: u32, _channel: u8) {}

    /// C++ `SENDNODE`: broadcasts a NodeInfo for `from` (a NodeDB node or
    /// ourselves) as if it came from that node, with the given hops.
    /// False when the node is unknown or has no long name.
    fn inject_nodeinfo(
        &mut self,
        _from: u32,
        _channel: u8,
        _hop_limit: u8,
        _hop_start: u8,
        _ok_to_mqtt: bool,
    ) -> bool {
        false
    }

    /// C++ macro sequences: runs `commands` (`;`-separated) one step every
    /// 10 s, answering the current requester. False while a sequence step
    /// is itself running (C++ refuses nested sequences).
    fn run_macro_sequence(&mut self, _commands: &str) -> bool {
        false
    }

    /// A cron job was added in `slot`: its PER timer starts now.
    fn cron_added(&mut self, _slot: usize) {}

    /// `R`/`REDIRECT`: the nested command sees this sender, channel and DM
    /// flag (C++ mock packet).
    fn redirect_request(&mut self, _from: u32, _channel: u8, _to_us: bool) {}

    /// True when a notification output (bell, buzzer) exists.
    fn notification_available(&self) -> bool {
        false
    }

    /// `TRACE`: starts a traceroute to `node`; its result (or a timeout)
    /// later answers the current request.
    fn start_trace(&mut self, _node: u32) -> TraceStart {
        TraceStart::Failed
    }

    /// Channel and TX use of one SF slot (`sf_airtime`): percent of the
    /// last 60 s, percent of the last hour.
    fn sf_airtime(&self, _slot: usize) -> (f32, f32) {
        (0.0, 0.0)
    }

    /// Bluetooth TX power; `None` on a build without Bluetooth.
    fn ble_power(&self) -> Option<BlePower> {
        None
    }

    /// Sets the Bluetooth TX power until reboot: the power now in effect,
    /// or `None` when the stack does not take `dbm`.
    fn set_ble_power(&mut self, _dbm: i32) -> Option<i8> {
        None
    }

    /// Like [`send_text`](Self::send_text), sent as `pin` says (`TEXTSF`);
    /// false when the radio queue was full.
    fn send_text_pinned(&mut self, _to: u32, _channel: u8, _text: &str, _pin: TxPin) -> bool {
        false
    }

    /// Like [`start_trace`](Self::start_trace), the request sent as `pin`
    /// says (`TRACESF`).
    fn start_trace_pinned(&mut self, _node: u32, _pin: TxPin) -> TraceStart {
        TraceStart::Failed
    }

    /// Whether a command that shows a reading answers once the sensors have
    /// been read again ([`crate::Deferred::Reading`]).
    fn wait_for_readings(&self) -> bool {
        false
    }

    /// The latest environment reading.
    fn environment(&self) -> Option<EnvironmentReading> {
        None
    }

    /// The latest power-sensor reading.
    fn power_reading(&self) -> Option<PowerReading> {
        None
    }

    /// `config.power`.
    fn power_config(&self) -> PowerConfigView {
        PowerConfigView::default()
    }

    /// Applies and saves one `config.power` change.
    fn set_power_config(&mut self, _change: PowerChange) {}

    /// Devices the boot-time I2C scan found.
    fn i2c_devices(&self) -> Vec<I2cDevice, 16> {
        Vec::new()
    }

    /// The GPS, when the board has one.
    fn gps_status(&self) -> Option<GpsStatus> {
        None
    }

    /// Command packet ids in the replay ring.
    fn replay_count(&self) -> usize {
        0
    }

    /// Reads a pin (as C++, after making it an input with pull-up).
    fn gpio_read(&mut self, _pin: u8) -> Result<bool, GpioError> {
        Err(GpioError::Unavailable)
    }

    /// Makes a pin an output at `high`.
    fn gpio_write(&mut self, _pin: u8, _high: bool) -> Result<(), GpioError> {
        Err(GpioError::Unavailable)
    }

    /// Sets a pin's mode.
    fn gpio_mode(&mut self, _pin: u8, _mode: GpioMode) -> Result<(), GpioError> {
        Err(GpioError::Unavailable)
    }

    /// A pin was added to the watch: remember its level.
    fn gpio_watch_started(&mut self, _pin: u8) {}

    /// The watched pins changed (watch, unwatch or `OFF`).
    fn gpio_watch_changed(&mut self) {}

    /// A vault was loaded (`LOAD`): its watched pins get their pull-ups
    /// and current levels back before the watch resumes.
    fn gpio_watch_loaded(&mut self) {}

    /// The last `newest` packets of the `RSSILOG` ring, newest first.
    fn signal_log(&self, _newest: usize, _visit: &mut dyn FnMut(&SignalEntry)) {}

    /// Packets in the `RSSILOG` ring (at most 32).
    fn signal_log_len(&self) -> usize {
        0
    }

    /// The average noise floor, dBm (C++ `getAverageNoiseFloor`, -120
    /// before any sample).
    fn noise_floor(&self) -> i32 {
        -120
    }

    /// `LCS` chip-state counts (TX, RX, STBY, FS, SLP, BUSY, ERR, UNK);
    /// `None` without a radio.
    fn chip_states(&self) -> Option<[u32; 8]> {
        None
    }

    /// `LCS RESET`.
    fn reset_chip_states(&mut self) {}

    /// `NETSCAN`: a zero-hop traceroute, then 60 s of collecting who answers.
    fn start_netscan(&mut self) -> ScanStart {
        ScanStart::Failed
    }

    /// `CLIENTSCAN`: sends `text` and collects its repeats for `secs`.
    fn start_clientscan(&mut self, _secs: u32, _text: &str) -> ScanStart {
        ScanStart::Failed
    }

    /// `NOISE`: samples the noise and answers later; false while sampling
    /// already.
    fn start_noise(&mut self) -> bool {
        false
    }

    /// `PRESETSCAN` (`total` `None`) or `PRESETSWEEP` (over `total`
    /// presets, `preset` the first): listens there for `minutes`, sending
    /// nothing, and answers later.
    fn start_preset_scan(
        &mut self,
        _preset: ScanPreset,
        _minutes: u8,
        _total: Option<u8>,
    ) -> PresetScanStart {
        PresetScanStart::Unsupported
    }

    /// `PRESETSCAN CANCEL`: false when none runs.
    fn cancel_preset_scan(&mut self) -> bool {
        false
    }

    /// HopScaling's live state (`HOPSCALE`), `None` without the module.
    fn hop_scale(&self) -> Option<HopScaleView> {
        None
    }

    /// OxiCore's state (`JC`), `None` without the persona.
    fn jencore(&self) -> Option<JenCoreView> {
        None
    }

    /// OxiRNode's state (`JRNODE`), `None` without it.
    fn rnode(&self) -> Option<RNodeView> {
        None
    }

    /// Changes the JenCore policy and saves `/jencore.bin`.
    fn update_jencore_policy(
        &mut self,
        _change: &mut dyn FnMut(&mut oximesh_meshcore::policy::Policy),
    ) {
    }

    /// `JC HYBRID ON/OFF`: false when the radio cannot.
    fn set_jencore_hybrid(&mut self, _on: bool) -> bool {
        false
    }

    /// `JC DISCOVER`: the request's tag, `None` when it was not queued.
    fn jencore_discover(&mut self) -> Option<u32> {
        None
    }

    /// `JC ADVERT [LOCAL]`: false without an identity, time or queue room.
    fn jencore_advert(&mut self, _flood: bool) -> bool {
        false
    }

    /// The ADVERT intervals changed: restart the schedule.
    fn jencore_advert_schedule_changed(&mut self) {}

    /// MeshCore remote admin of this node (`JC ADMIN`, `JC GUEST`): who
    /// may log in, and the clients logged in. `None` when it is not built.
    fn jencore_admin(&self) -> Option<(oximesh_meshcore::admin::Access, u8)> {
        None
    }

    /// Stores who may log in (saved at once) and logs every client out.
    fn set_jencore_admin(&mut self, _access: oximesh_meshcore::admin::Access) {}

    /// The OxiCore room server (`JC ROOM`): its settings, key and counts.
    /// `None` when it is not built.
    fn jencore_room(&self) -> Option<oximesh_meshcore::room::View> {
        None
    }

    /// Stores the room's settings (saved at once); switching it on makes
    /// its identity and takes its memory the first time.
    fn set_jencore_room(
        &mut self,
        _settings: oximesh_meshcore::room::Settings,
    ) -> Result<(), oximesh_meshcore::room::StartError> {
        Err(oximesh_meshcore::room::StartError::NoMemory)
    }

    /// A post by the room itself; false while the room is off.
    fn jencore_room_post(&mut self, _text: &str) -> bool {
        false
    }

    /// The room's ADVERT now; false when it was not queued.
    fn jencore_room_advert(&mut self, _flood: bool) -> bool {
        false
    }

    /// Every member out and every post gone.
    fn jencore_room_reset(&mut self) {}

    /// A `JC TRACE`/`PING` is waiting for its answer.
    fn jencore_trace_active(&self) -> bool {
        false
    }

    /// Queues a TRACE (`ping`: a one-entry PING) over `hops` hashes of
    /// `size` bytes; its tag, or `None` when it was not queued.
    fn jencore_start_trace(
        &mut self,
        _ping: bool,
        _hashes: &[u8],
        _size: u8,
        _hops: u8,
    ) -> Option<u32> {
        None
    }

    /// Visits the companion contacts (node, name, key) in table order.
    fn jencore_contacts(&self, _visit: &mut dyn FnMut(u32, &str, &[u8; 32])) {}

    /// A companion contact by exact name (case-insensitive): name and key.
    fn jencore_contact(&self, _name: &str) -> Option<(heapless::String<32>, [u8; 32])> {
        None
    }

    /// The board has external flash for `EXT`.
    fn ext_storage_present(&self) -> bool {
        false
    }

    /// Millivolts on a `VOLT` channel (0 battery, 1-2 power channels 2-3);
    /// 0 when unknown.
    fn voltage_mv(&self, _channel: u8) -> u16 {
        0
    }

    /// Hibernating after a `VOLT` HIB rule.
    fn hibernating(&self) -> bool {
        false
    }

    /// Starts or ends hibernation (RAM; kept through deep sleep).
    fn set_hibernating(&mut self, _on: bool) {}

    /// The `VOLT` debounce and trigger state.
    fn with_volt_runtime(&mut self, _f: &mut dyn FnMut(&mut crate::commands::volt::Runtime)) {}

    /// The signature of the command packet being answered.
    fn request_signature(&self) -> RequestSignature {
        RequestSignature::default()
    }

    /// The `WATCH` list (RAM only).
    fn with_watchlist(&mut self, _f: &mut dyn FnMut(&mut crate::commands::watch::Watchlist)) {}

    /// `BELL`: rings the notification output once.
    fn ring_bell(&mut self) {}

    /// `PLAY`/`STARWARS`: plays an RTTTL melody where a buzzer exists.
    /// `always` ignores the buzzer mode and alert settings (STARWARS).
    fn play_rtttl(&mut self, _melody: &str, _always: bool) {}

    /// One channel slot (0..8) as stored, disabled ones included.
    fn channel_slot(&self, _index: u8) -> Option<ChannelSlot> {
        None
    }

    /// Writes one channel slot and saves the channels (C++ `setChannel`,
    /// `onConfigChanged`, `saveToDisk(SEGMENT_CHANNELS)`).
    fn write_channel_slot(&mut self, _slot: &ChannelSlot) -> bool {
        false
    }

    /// True for the build's trusted Nexus channel names (C++
    /// `NEXUS_TRUSTED_CHANNEL_1/2`, default `Nexus`/`Nexus2`).
    fn is_trusted_channel_name(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case("Nexus") || name.eq_ignore_ascii_case("Nexus2")
    }

    /// Encodes a NodeDB node as a `SharedContact` protobuf into `out`.
    fn encode_shared_contact(&self, _num: u32, _out: &mut [u8]) -> Option<usize> {
        None
    }

    /// Decodes a `SharedContact` protobuf.
    fn decode_shared_contact(&self, _bytes: &[u8]) -> Option<ContactView> {
        None
    }

    /// Adds a `SharedContact` to the NodeDB (C++ `addFromContact`) and saves
    /// it; returns what was added.
    fn add_shared_contact(&mut self, _bytes: &[u8]) -> Option<ContactView> {
        None
    }

    /// One `SETCONFIG` change, saved through the admin rules.
    fn apply_config_value(&mut self, _change: ConfigValue) {}

    /// Sets the device role: saved through the admin rules, or with `ram`
    /// in RAM only (role defaults installed, NodeInfo sent soon).
    fn set_role(&mut self, _role: u8, _ram: bool) {}

    /// Sets `lora.tx_power` and saves the config.
    fn set_tx_power(&mut self, _dbm: i8) {}

    /// The chip power for a configured power (C++ `getChipPower`: minus
    /// the PA gain on boards with one).
    fn chip_power(&self) -> i32 {
        self.lora().tx_power_dbm
    }

    /// Sets `lora.ignore_mqtt` and saves the config.
    fn set_ignore_mqtt(&mut self, _ignore: bool) {}

    /// The front end's LNA control.
    fn lna_control(&self) -> LnaControl {
        LnaControl::NoFem
    }

    /// Sets `lora.fem_lna_mode` to ENABLED or DISABLED (bypass) and saves
    /// the config (C++ `SETLNA`, through `handleSetConfig`).
    fn set_lna(&mut self, _enabled: bool) {}

    /// Stages a LoRa config change; it is applied (saved, radio reloaded)
    /// 5 s later, after the reply has gone out (C++ `pendingLoRaConfig`).
    fn stage_lora(&mut self, _change: LoraStage) {}

    /// The `SETFSK`/`SETFLRC` setting as last given, `None` when off.
    fn alt_modem(&self) -> Option<AltModem> {
        None
    }

    /// Turns `SETFSK`/`SETFLRC` on or off; the radio follows 5 s later, after
    /// the reply has gone out. False when the radio lacks the modem.
    fn stage_alt_modem(&mut self, _setting: Option<AltModem>) -> bool {
        false
    }

    /// `CONVOLUTIONAL`: the raw coding rate every LoRa packet goes out with,
    /// 8 or 9; 0 when off or unsupported.
    fn convolutional(&self) -> u8 {
        0
    }

    /// Turns `CONVOLUTIONAL` on (8 or 9) or off (0), at once.
    fn set_convolutional(&mut self, _raw: u8) -> ConvolutionalChange {
        ConvolutionalChange::Unsupported
    }

    /// `SETADSB`'s state.
    fn adsb(&self) -> AdsbStatus {
        AdsbStatus::default()
    }

    /// Turns ADS-B receive on or off; the radio follows 5 s later, after the
    /// reply has gone out. False when the node has no ADS-B receiver.
    fn stage_adsb(&mut self, _on: bool) -> bool {
        false
    }

    /// The radio as configured right now, for `LORA-STATUS`.
    fn radio_status(&self) -> RadioStatus {
        RadioStatus::default()
    }

    /// Copies the config files to the flash backup (C++ `BSAVE`); the
    /// result arrives as a deferred reply.
    fn request_backup(&mut self) {}

    /// Restores the flash backup (C++ `BLOAD`); the result arrives as a
    /// deferred reply, and success reboots.
    fn request_restore(&mut self) {}

    /// Schedules a reboot in `seconds` (C++ `adminModule->reboot`).
    fn reboot(&mut self, _seconds: u32) {}

    /// Schedules a reboot into the bootloader's Bluetooth update mode;
    /// false on a board without one.
    fn ble_dfu(&mut self, _seconds: u32) -> bool {
        false
    }

    /// Sets `lora.tx_enabled` and saves the config.
    fn set_tx_enabled(&mut self, _enabled: bool) {}

    /// Why the mesh can't transmit now, or `None` when it can.
    fn tx_blocked(&self) -> Option<&'static str> {
        None
    }

    /// Sets the owner's names and saves them; `short` is kept when `None`.
    fn set_owner_names(&mut self, _short: Option<&str>, _long: &str) {}

    /// C++ `FIXMYINFO`: copies the owner's long and short name, hardware
    /// model and role into our own NodeDB record. Returns the C++ field
    /// tags that changed ("LN ", "SN ", "HW ", "ROLE "), or `None` when our
    /// record is missing.
    fn fix_own_record(&mut self) -> Option<heapless::String<32>> {
        None
    }

    /// `owner.hw_model`: the hardware model our NodeInfo names.
    fn owner_hw_model(&self) -> i32 {
        0
    }

    /// Sets `owner.hw_model` (in our own NodeDB record too) and saves the
    /// device state.
    fn set_owner_hw_model(&mut self, _model: i32) {}

    /// Battery voltage and channel utilisation of a node (our own
    /// included): `None` when the node is unknown, `Some(None)` without
    /// device metrics.
    fn node_device_metrics(&self, _num: u32) -> Option<Option<(f32, f32)>> {
        None
    }

    /// True when `key` is one of `security.admin_key`.
    fn is_admin_key(&self, _key: &[u8; 32]) -> bool {
        false
    }

    /// The values `CONFIG` shows.
    fn config_view(&self) -> ConfigView {
        ConfigView::default()
    }

    /// C++ `GOODPRACTICES`: NodeInfo and position every 72 h, smart
    /// position off, active telemetry under 12 h raised to 24 h; saves.
    /// Returns how many telemetry intervals were raised.
    fn apply_good_practices(&mut self) -> u32 {
        0
    }

    /// The C++ names of the Meshtastic modules this build runs, in C++
    /// registration order.
    fn loaded_modules(&self) -> heapless::Vec<&'static str, 32> {
        heapless::Vec::new()
    }

    /// PSRAM `(total, free)` bytes, `None` without PSRAM.
    fn psram(&self) -> Option<(u32, u32)> {
        None
    }

    /// Our own public key, when the node has one.
    fn own_public_key(&self) -> Option<[u8; 32]> {
        None
    }

    /// Uptime in milliseconds (C++ `Time::getMillis`).
    fn now_ms(&self) -> u32 {
        0
    }

    /// C++ `CLRSTATS`: the traffic and firewall counters.
    fn clear_stats(&mut self) {}

    /// The RAM-only Zero-Hop auto masks.
    fn zero_hop_auto(&self) -> crate::zero_hop::AutoMasks {
        crate::zero_hop::AutoMasks::default()
    }

    /// Empties one auto mask: the router one when `router`, else the
    /// client-base one (`ZH CLEAR ROUTER|CLIENT`).
    fn clear_zero_hop_auto(&mut self, _router: bool) {}

    /// Hands a `TIER` radio action to the radio; false when it could not be
    /// queued. The LR2021 side detectors follow the vault's table.
    fn tier_radio(&mut self, _action: TierRadio) -> bool {
        false
    }

    /// Set the LoRa `config_ok_to_mqtt` bit.
    fn set_ok_to_mqtt(&mut self, enabled: bool);

    /// Sets `device.rebroadcast_mode` (0..=5) and saves the config, as an
    /// admin `set_config` would.
    fn set_rebroadcast_mode(&mut self, _mode: u32) {}

    /// Runs `f` on the Nexus vault in RAM. Changes apply at once; SAVE
    /// writes them to `/nexus.bin`, as on C++.
    fn with_vault(&mut self, f: &mut dyn FnMut(&mut NexusVault));

    /// Runs `f` on the per-SF relay values (`SETROLESF` /
    /// `SETREBROADCASTSF`), which live in RAM only.
    fn with_sf_relay_ram(&mut self, _f: &mut dyn FnMut(&mut crate::sf_relay::RamOverrides)) {}

    /// The firewall's egress drop mask (vault `out_drop_mask`).
    fn out_drop_mask(&self) -> u64;

    /// Sets the egress drop mask in RAM; SAVE persists it.
    fn set_out_drop_mask(&mut self, mask: u64);

    /// The INVALID filter mask (vault `invalid_mask`).
    fn invalid_mask(&self) -> u32;

    /// The PRIVATE allow and block lists (vault `ch_whitelist`, `ch_blacklist`).
    fn private_lists(&self) -> ([u32; 16], [u32; 16]);

    /// A rate-limit bucket's tokens and counters since boot.
    fn rate_limit_bucket(&self, bucket: Bucket) -> (f32, Counters);

    /// Fills a rate-limit bucket to `limit` tokens (RL sets a new limit).
    fn fill_rate_limit_bucket(&mut self, bucket: Bucket, limit: u16);

    /// Firewall counters since boot.
    fn firewall_stats(&self) -> Stats;

    /// Packets we could not decrypt that went to the phone since boot: all,
    /// and the DMs between two other nodes.
    #[cfg(feature = "opaque-to-phone")]
    fn forwarded_to_phone(&self) -> (u32, u32) {
        (0, 0)
    }

    /// Queue a write of the Rust-owned Nexus state.
    fn request_nexus_save(&mut self);

    /// The firewall's ingress drop mask (vault `drop_mask`).
    fn drop_mask(&self) -> u64;

    /// Sets the ingress drop mask in RAM; SAVE persists it.
    fn set_drop_mask(&mut self, mask: u64);

    /// Freeze flags: bit 0 NodeDB, 1 warm store, 2 device, 3 config.
    fn freeze_flags(&self) -> u8;

    /// Sets the freeze flags in RAM; SAVE persists them.
    fn set_freeze_flags(&mut self, flags: u8);

    /// Saves the node database even while frozen. False if it could not be
    /// queued.
    fn force_save_nodes(&mut self) -> bool;

    /// Sets a node's flag. With `create`, an empty entry is added first when
    /// the node is unknown (C++ `getOrCreateMeshNode`). Returns the node's
    /// short name (empty when it has none), or `None` when there is no node.
    fn set_node_flag(
        &mut self,
        num: u32,
        flag: NodeFlag,
        on: bool,
        create: bool,
    ) -> Option<String<8>>;

    /// Removes a node from the NodeDB.
    fn delete_node(&mut self, num: u32);

    /// Super deep sleep settings and state.
    fn sleep_view(&self) -> SleepView {
        SleepView::default()
    }

    /// Enters super deep sleep for `secs` (`u32::MAX`: until the button),
    /// once the reply has gone out. False when the board cannot.
    fn enter_deep_sleep(&mut self, _secs: u32) -> bool {
        false
    }

    /// Sets `BATSLEEP` (RAM; SAVE writes `/oximesh.bin`).
    fn set_bat_sleep(&mut self, _on: bool) {}

    /// Sets the `WINTER` window, `None` for off (RAM; SAVE writes it).
    fn set_winter(&mut self, _window: Option<(u16, u16)>) {}

    /// CPU clock and core state, or `None` when the platform cannot tell.
    fn cpu(&self) -> Option<CpuInfo> {
        None
    }

    /// Switches the CPU clock now. Not persisted: a reboot restores the
    /// build default. Returns the clock the hardware reports afterwards.
    fn set_cpu_mhz(&mut self, _mhz: u16) -> Result<u16, CpuSetError> {
        Err(CpuSetError::Unsupported)
    }

    /// True when a channel name marks a Nexus management channel.
    ///
    /// The oracle defaults to `Nexus` and `Nexus2`; later this also sees the
    /// two vault-managed trusted slots.
    fn is_nexus_channel(&self, _index: u8) -> bool {
        false
    }
}

#[cfg(test)]
pub(crate) struct TestContext {
    /// Nodes `visit_nodes` shows after its two named ones.
    pub crowd: u32,
    pub gps: Option<GpsStatus>,
    pub system: SystemInfo,
    pub ram: RamInfo,
    pub lora: LoRaInfo,
    pub lna: LnaControl,
    pub tier_actions: Vec<TierRadio, 4>,
    pub zero_hop_auto: crate::zero_hop::AutoMasks,
    pub traffic: crate::traffic::TrafficStats,
    pub now_ms: u32,
    pub radio_status: RadioStatus,
    pub written_slots: Vec<ChannelSlot, 16>,
    pub requester: u32,
    /// `request_to_us`: the command came as a DM.
    pub to_us: bool,
    pub redirected_to_us: Option<bool>,
    /// `request_from_us`: our own broadcast.
    pub from_us: bool,
    pub sent: Vec<std::string::String, 8>,
    pub tier_radio_ok: bool,
    pub alt_modem: Option<AltModem>,
    pub adsb: AdsbStatus,
    pub convolutional: u8,
    pub saves: usize,
    pub epoch: u32,
    pub cpu: Option<CpuInfo>,
    pub wifi_enabled: bool,
    pub sleep: SleepView,
    /// What `enter_deep_sleep` was asked.
    pub slept: Option<u32>,
    pub freeze: u8,
    pub node_flushes: usize,
    pub drop_mask: u64,
    pub out_drop_mask: u64,
    pub vault: NexusVault,
    pub sf_relay_ram: crate::sf_relay::RamOverrides,
    pub limiter: RateLimiter,
    pub stats: Stats,
    pub favorites: Vec<u32, 4>,
    pub ignored: Vec<u32, 4>,
    pub deleted: Vec<u32, 4>,
    pub ota: Option<OtaStatus>,
    /// Station G3 front end, when the test board has one.
    pub g3: Option<G3Frontend>,
    /// `faults()`.
    pub faults: heapless::Vec<FaultLine, 7>,
    /// `storage_unreadable()`.
    pub storage_unreadable: bool,
    /// Set when `format_storage()` ran.
    pub formatted: bool,
    /// `backup_status()`.
    pub backup: Result<BackupInfo, BackupProblem>,
    /// What `backup_now` / `backup_restore` were asked.
    pub backup_calls: heapless::Vec<&'static str, 4>,
    pub rolled_back: bool,
    pub mqtt_raw: u8,
    /// AUTOFORMAT.
    pub autoformat: bool,
    /// A `TRACE` is running.
    pub tracing: bool,
    pub trace_pin: Option<TxPin>,
    pub ble: Option<BlePower>,
    pub sf_air: [(f32, f32); crate::sf_airtime::SLOTS],
    /// The `WATCH` list.
    pub watchlist: crate::commands::watch::Watchlist,
    /// Hibernating (`VOLT`).
    pub hibernating: bool,
    /// Pin levels (`GPIO`); pin 8 is the radio's.
    pub gpio_levels: u128,
    /// The board has external flash (`EXT`).
    pub ext_storage: bool,
    /// HopScaling state (`HOPSCALE`).
    pub hop_scale: Option<HopScaleView>,
    /// OxiCore state (`JC`).
    pub jencore: Option<JenCoreView>,
    /// `JC ADMIN`'s access (`None`: not built).
    pub jencore_admin: Option<oximesh_meshcore::admin::Access>,
    /// `JC ROOM`'s view (`None`: not built).
    pub jencore_room: Option<oximesh_meshcore::room::View>,
    /// The board has no PSRAM for a room.
    pub jencore_room_no_memory: bool,
    pub owner_hw_model: i32,
    /// `RSSILOG` ring, newest first.
    pub signal_log: std::vec::Vec<SignalEntry>,
    /// `LCS` counts.
    pub chip_states: Option<[u32; 8]>,
    /// What `NETSCAN`/`CLIENTSCAN`/`NOISE` report.
    pub scan_result: ScanStart,
    /// `VOLT` debounce state.
    pub volt: crate::commands::volt::Runtime,
}

#[cfg(test)]
impl Default for TestContext {
    fn default() -> Self {
        Self {
            crowd: 0,
            gps: None,
            ram: RamInfo::default(),
            system: SystemInfo {
                node_num: 0x1b2c_3de4,
                long_name: String::try_from("OxiMesh").expect("name fits"),
                short_name: String::try_from("oxi").expect("name fits"),
                firmware_version: "2.8.3-Oxi_7bddacf",
                commit: "7bddacf",
                hardware: "HELTEC_V3",
                board: BoardInfo {
                    env: "heltec-v3",
                    arch: "esp32",
                    mcu: "ESP32",
                    radio: "SX1262",
                    radio_tcxo: true,
                    build_date: "2026-11-27",
                    hw_model: 43,
                    flags: &[(true, "WIFI"), (false, "GPS"), (true, "OXICORE")],
                },
                role_id: 0,
                boot_reason: None,
                uptime_secs: 3_700,
                heap_used: 12_000,
                heap_total: 64_000,
                heap_free: 52_000,
                heap_high_water: 20_000,
                cpu_temp_tenths: Some(425),
            },
            lna: LnaControl::NoFem,
            lora: LoRaInfo {
                spread_factor: 6,
                bandwidth: 62,
                coding_rate: 5,
                modem_preset: 0,
                use_preset: false,
                override_frequency_mhz: 869.618,
                tx_power_dbm: 21,
                ignore_mqtt: false,
                ok_to_mqtt: false,
                rebroadcast_mode: 0,
                region: 3,
            },
            tier_actions: Vec::new(),
            zero_hop_auto: crate::zero_hop::AutoMasks::default(),
            traffic: crate::traffic::TrafficStats::new(),
            now_ms: 0,
            radio_status: RadioStatus::default(),
            written_slots: Vec::new(),
            requester: 0,
            to_us: false,
            redirected_to_us: None,
            from_us: false,
            sent: Vec::new(),
            tracing: false,
            trace_pin: None,
            ble: None,
            sf_air: [(0.0, 0.0); crate::sf_airtime::SLOTS],
            watchlist: crate::commands::watch::Watchlist::new(),
            hibernating: false,
            gpio_levels: 0,
            ext_storage: false,
            hop_scale: None,
            jencore: None,
            jencore_admin: None,
            jencore_room: None,
            jencore_room_no_memory: false,
            owner_hw_model: 43,
            signal_log: std::vec::Vec::new(),
            chip_states: None,
            scan_result: ScanStart::Started,
            volt: Default::default(),
            tier_radio_ok: true,
            alt_modem: None,
            adsb: AdsbStatus::default(),
            convolutional: 0,
            saves: 0,
            epoch: 1_700_000_000,
            cpu: None,
            wifi_enabled: false,
            sleep: SleepView::default(),
            slept: None,
            freeze: 0,
            node_flushes: 0,
            drop_mask: 0,
            out_drop_mask: 0,
            vault: NexusVault::default(),
            sf_relay_ram: crate::sf_relay::RamOverrides::NONE,
            limiter: RateLimiter::new(),
            stats: Stats::new(),
            favorites: Vec::new(),
            ignored: Vec::new(),
            deleted: Vec::new(),
            ota: None,
            g3: None,
            faults: heapless::Vec::new(),
            storage_unreadable: false,
            formatted: false,
            backup: Err(BackupProblem::Unsupported),
            backup_calls: heapless::Vec::new(),
            rolled_back: false,
            mqtt_raw: 0,
            autoformat: true,
        }
    }
}

#[cfg(test)]
impl NexusContext for TestContext {
    fn request_to_us(&self) -> bool {
        self.redirected_to_us.unwrap_or(self.to_us)
    }

    fn request_dm(&self) -> bool {
        self.to_us
    }

    fn request_from_us(&self) -> bool {
        self.from_us
    }

    fn gps_status(&self) -> Option<GpsStatus> {
        self.gps
    }

    fn system(&self) -> SystemInfo {
        self.system.clone()
    }

    fn ram(&self) -> RamInfo {
        self.ram
    }

    fn ota_status(&self) -> Option<OtaStatus> {
        self.ota.clone()
    }

    fn g3_frontend(&self) -> Option<G3Frontend> {
        self.g3
    }

    fn faults(&self) -> heapless::Vec<FaultLine, 7> {
        self.faults.clone()
    }

    fn storage_unreadable(&self) -> bool {
        self.storage_unreadable
    }

    fn format_storage(&mut self) -> Result<(), &'static str> {
        if !self.storage_unreadable {
            return Err("storage is readable");
        }
        self.formatted = true;
        Ok(())
    }

    fn backup_status(&self) -> Result<BackupInfo, BackupProblem> {
        self.backup.clone()
    }

    fn backup_now(&mut self) -> Result<(), BackupProblem> {
        self.backup.as_ref().map_err(|problem| *problem)?;
        let _ = self.backup_calls.push("now");
        Ok(())
    }

    fn backup_restore(&mut self) -> Result<(), BackupProblem> {
        self.backup.as_ref().map_err(|problem| *problem)?;
        let _ = self.backup_calls.push("restore");
        Ok(())
    }

    fn g3_set(&mut self, part: G3Part, on: bool) {
        if let Some(state) = self.g3.as_mut() {
            let pin = if on { G3Pin::On } else { G3Pin::Off };
            match part {
                G3Part::Pa => state.pa = pin,
                G3Part::Lna => state.lna = pin,
            }
        }
    }

    fn mqtt_raw_mode(&self) -> u8 {
        self.mqtt_raw
    }

    fn autoformat(&self) -> bool {
        self.autoformat
    }

    fn set_autoformat(&mut self, on: bool) {
        self.autoformat = on;
    }

    fn set_mqtt_raw_mode(&mut self, mode: u8) {
        self.mqtt_raw = mode;
    }

    fn set_ota_mode(&mut self, mode: OtaMode) -> Result<(), &'static str> {
        let status = self.ota.as_mut().ok_or("Only available on ESP32")?;
        status.mode = mode;
        Ok(())
    }

    fn rollback(&mut self) -> Result<(), &'static str> {
        self.rolled_back = true;
        Ok(())
    }

    fn lora(&self) -> LoRaInfo {
        self.lora
    }

    fn channels(&self) -> Vec<ChannelSummary, MAX_CHANNEL_VIEW> {
        let mut channels = Vec::new();
        let _ = channels.push(ChannelSummary {
            index: 0,
            name: String::try_from("NarrowPlus").expect("name fits"),
            role: "PRIMARY",
            role_id: 1,
            hash: 0x0f,
        });
        let _ = channels.push(ChannelSummary {
            index: 1,
            name: String::try_from("Nexus").expect("name fits"),
            role: "SECONDARY",
            role_id: 2,
            hash: 0x7a,
        });
        channels
    }

    fn node_detail(&self, num: u32) -> Option<NodeDetail> {
        let mut found = None;
        self.visit_nodes(&mut |node| {
            if node.num == num && num == 0x0a1b_2c67 {
                let mut summary = node.clone();
                let mut key = [0u8; 32];
                for (index, byte) in key.iter_mut().enumerate() {
                    *byte = index as u8 + 1;
                }
                summary.public_key = Some(key);
                found = Some(NodeDetail {
                    summary,
                    hw_model: 43,
                    licensed: false,
                    key_verified: true,
                    position: Some((413_851_000, 21_734_000, 12)),
                    next_hop: 0x2d,
                    metrics: Some((4.1, 87, 3600)),
                });
            }
        });
        found
    }

    fn visit_nodes(&self, visit: &mut dyn FnMut(&NodeSummary)) {
        let mut nodes: Vec<NodeSummary, 2> = Vec::new();
        let _ = nodes.push(NodeSummary {
            num: 0x0a1b_2c67,
            short_name: String::try_from("Uxie").expect("name fits"),
            long_name: String::try_from("Uxie Heltec V4").expect("name fits"),
            role: "CLIENT",
            snr_q4: 36,
            hops_away: Some(0),
            last_heard_epoch: Some(1_699_999_900),
            channel: 0,
            via_mqtt: false,
            favorite: false,
            ignored: false,
            has_user: true,
            public_key: None,
            xeddsa_signed: false,
            key_verified: false,
        });
        let _ = nodes.push(NodeSummary {
            num: 0x2c3d_4ef0,
            short_name: String::try_from("Vulp").expect("name fits"),
            long_name: String::try_from("Vulpix").expect("name fits"),
            role: "CLIENT_MUTE",
            snr_q4: 16,
            hops_away: Some(2),
            last_heard_epoch: Some(1_699_999_500),
            channel: 0,
            via_mqtt: false,
            favorite: false,
            ignored: false,
            has_user: true,
            public_key: None,
            xeddsa_signed: false,
            key_verified: false,
        });
        for node in nodes.iter_mut() {
            node.favorite = self.favorites.contains(&node.num);
            node.ignored = self.ignored.contains(&node.num);
        }
        nodes
            .iter()
            .filter(|node| !self.deleted.contains(&node.num))
            .for_each(&mut *visit);
        let mut other = nodes[1].clone();
        for num in 0..self.crowd {
            other.num = 0x5000_0000 + num;
            visit(&other);
        }
    }

    fn position(&self) -> Option<PositionInfo> {
        Some(PositionInfo {
            latitude_i: 404_160_000,
            longitude_i: -37_030_000,
            altitude: 650,
            time: 1_700_000_000,
        })
    }

    fn telemetry(&self) -> TelemetryInfo {
        TelemetryInfo {
            battery_level: Some(88),
            voltage_mv: Some(4_010),
            channel_utilization: Some(3.5),
            air_util_tx: Some(0.8),
            uptime_secs: 3_700,
        }
    }

    fn transports(&self) -> TransportInfo {
        TransportInfo {
            serial_active: true,
            ble_enabled: true,
            ble_connected: true,
            ble_pin: Some(123_456),
            wifi_present: true,
            wifi_connected: true,
            wifi_ssid: String::try_from("TestNet").expect("ssid fits"),
            wifi_ip: [192, 168, 1, 50],
            wifi_rssi: Some(-61),
            wifi_bssid: Some([0x02, 0x00, 0x00, 0x00, 0x00, 0x01]),
            wifi_app: None,
        }
    }

    fn stats(&self) -> PacketStats {
        PacketStats {
            rx_good: 25,
            rx_bad: 0,
            rx_dupe: 16,
            tx: 4,
            tx_relay: 0,
            tx_relay_canceled: 0,
            tx_drop: 0,
            noise_dbm: Some(-108),
        }
    }

    fn node_counts(&self) -> NodeCounts {
        NodeCounts {
            total: 100,
            capacity: 100,
            online: 5,
            direct: 17,
            favorites: 15,
        }
    }

    fn time(&self) -> TimeInfo {
        TimeInfo {
            utc: self.epoch,
            quality: "NTP",
        }
    }

    fn last_rx(&self) -> Option<RxSummary> {
        Some(RxSummary {
            from: 0x0a1b_2c67,
            portnum: 1,
            rssi_dbm: -80,
            snr_q4: Some(36),
            frequency_error_hz: Some(54),
            coding_rate: Some(1),
            hop_limit: 1,
            hop_start: 3,
            relay_node: 0x3a,
            pki: false,
            via_mqtt: false,
            ok_to_mqtt: true,
            signature: Some(true),
        })
    }

    fn epoch_now(&self) -> Option<u32> {
        Some(self.epoch)
    }

    fn set_epoch_seconds(&mut self, epoch: u32) {
        self.epoch = epoch;
    }

    fn device_id(&self) -> Vec<u8, 16> {
        Vec::from_slice(&[0x3c, 0x0f, 0x02, 0xed, 0x51, 0xdc]).expect("id fits")
    }

    fn tier_link(&self) -> (u8, f32) {
        (
            self.lora.spread_factor as u8,
            oximesh_hybrid::multi_sf::bw_code_to_khz(self.lora.bandwidth as u16),
        )
    }

    fn tier_radio(&mut self, action: TierRadio) -> bool {
        let _ = self.tier_actions.push(action);
        self.tier_radio_ok
    }

    fn alt_modem(&self) -> Option<AltModem> {
        self.alt_modem
    }

    fn stage_alt_modem(&mut self, setting: Option<AltModem>) -> bool {
        if matches!(setting, Some(AltModem::Flrc(_))) && self.system.board.radio != "LR2021" {
            return false;
        }
        self.alt_modem = setting;
        true
    }

    fn convolutional(&self) -> u8 {
        self.convolutional
    }

    fn set_convolutional(&mut self, raw: u8) -> ConvolutionalChange {
        if self.system.board.radio != "LR2021" {
            return ConvolutionalChange::Unsupported;
        }
        if raw != 0 && self.alt_modem.is_some() {
            return ConvolutionalChange::AltModem;
        }
        self.convolutional = raw;
        ConvolutionalChange::Done
    }

    fn adsb(&self) -> AdsbStatus {
        self.adsb
    }

    fn stage_adsb(&mut self, on: bool) -> bool {
        if on && !self.adsb.supported {
            return false;
        }
        self.adsb.on = on;
        true
    }

    fn zero_hop_auto(&self) -> crate::zero_hop::AutoMasks {
        self.zero_hop_auto
    }

    fn with_traffic(&self, f: &mut dyn FnMut(&crate::traffic::TrafficStats)) {
        f(&self.traffic);
    }

    fn now_ms(&self) -> u32 {
        self.now_ms
    }

    fn radio_status(&self) -> RadioStatus {
        self.radio_status
    }

    fn channel_slot(&self, index: u8) -> Option<ChannelSlot> {
        if index >= 8 {
            return None;
        }
        if let Some(slot) = self
            .written_slots
            .iter()
            .rev()
            .find(|slot| slot.index == index)
        {
            return Some(slot.clone());
        }
        let slot = self
            .channels()
            .into_iter()
            .find(|channel| channel.index == index)
            .map(|channel| ChannelSlot {
                index,
                role: channel.role_id,
                name: channel.name,
                psk: Vec::from_slice(&[1]).expect("one byte"),
            });
        Some(slot.unwrap_or(ChannelSlot {
            index,
            ..ChannelSlot::default()
        }))
    }

    fn write_channel_slot(&mut self, slot: &ChannelSlot) -> bool {
        self.written_slots.push(slot.clone()).is_ok()
    }

    fn requester(&self) -> u32 {
        self.requester
    }

    fn send_text(&mut self, to: u32, channel: u8, text: &str, want_ack: bool) {
        let _ = self.sent.push(std::format!(
            "text to={to:08x} ch={channel} ack={want_ack} {text}"
        ));
    }

    fn send_status(&mut self, text: &str, channel: u8) {
        let _ = self.sent.push(std::format!("status ch={channel} {text}"));
    }

    fn redirect_request(&mut self, from: u32, _channel: u8, to_us: bool) {
        self.requester = from;
        self.redirected_to_us = Some(to_us);
    }

    fn notification_available(&self) -> bool {
        true
    }

    fn with_watchlist(&mut self, f: &mut dyn FnMut(&mut crate::commands::watch::Watchlist)) {
        f(&mut self.watchlist);
    }

    fn hibernating(&self) -> bool {
        self.hibernating
    }

    fn ext_storage_present(&self) -> bool {
        self.ext_storage
    }

    fn hop_scale(&self) -> Option<HopScaleView> {
        self.hop_scale.clone()
    }

    fn jencore(&self) -> Option<JenCoreView> {
        self.jencore.clone()
    }

    fn update_jencore_policy(
        &mut self,
        change: &mut dyn FnMut(&mut oximesh_meshcore::policy::Policy),
    ) {
        if let Some(view) = self.jencore.as_mut() {
            change(&mut view.policy);
        }
    }

    fn set_jencore_hybrid(&mut self, on: bool) -> bool {
        if let Some(view) = self.jencore.as_mut() {
            view.hybrid = on;
        }
        self.jencore.is_some()
    }

    fn jencore_discover(&mut self) -> Option<u32> {
        Some(0x1234_5678)
    }

    fn jencore_admin(&self) -> Option<(oximesh_meshcore::admin::Access, u8)> {
        self.jencore_admin.clone().map(|access| (access, 2))
    }

    fn set_jencore_admin(&mut self, access: oximesh_meshcore::admin::Access) {
        self.jencore_admin = Some(access);
    }

    fn jencore_room(&self) -> Option<oximesh_meshcore::room::View> {
        self.jencore_room.clone()
    }

    fn set_jencore_room(
        &mut self,
        settings: oximesh_meshcore::room::Settings,
    ) -> Result<(), oximesh_meshcore::room::StartError> {
        use oximesh_meshcore::room::StartError;
        if settings.on && !settings.can_switch_on() {
            return Err(StartError::NoPassword);
        }
        if settings.on && self.jencore_room_no_memory {
            return Err(StartError::NoMemory);
        }
        let view = self.jencore_room.get_or_insert_with(Default::default);
        if settings.on {
            view.key = Some([1, 2, 3, 4].repeat(8).try_into().unwrap());
        }
        view.settings = settings;
        Ok(())
    }

    fn jencore_room_post(&mut self, _text: &str) -> bool {
        match self.jencore_room.as_mut() {
            Some(view) if view.settings.on => {
                view.posts += 1;
                true
            }
            _ => false,
        }
    }

    fn jencore_room_advert(&mut self, _flood: bool) -> bool {
        self.jencore_room
            .as_ref()
            .is_some_and(|view| view.settings.on)
    }

    fn jencore_room_reset(&mut self) {
        if let Some(view) = self.jencore_room.as_mut() {
            view.members = 0;
            view.posts = 0;
        }
    }

    fn owner_hw_model(&self) -> i32 {
        self.owner_hw_model
    }

    fn set_owner_hw_model(&mut self, model: i32) {
        self.owner_hw_model = model;
    }

    fn jencore_advert(&mut self, _flood: bool) -> bool {
        true
    }

    fn jencore_start_trace(
        &mut self,
        _ping: bool,
        _hashes: &[u8],
        _size: u8,
        _hops: u8,
    ) -> Option<u32> {
        Some(0x0BAD_CAFE)
    }

    fn signal_log(&self, newest: usize, visit: &mut dyn FnMut(&SignalEntry)) {
        for entry in self.signal_log.iter().take(newest) {
            visit(entry);
        }
    }

    fn signal_log_len(&self) -> usize {
        self.signal_log.len()
    }

    fn noise_floor(&self) -> i32 {
        -97
    }

    fn chip_states(&self) -> Option<[u32; 8]> {
        self.chip_states
    }

    fn reset_chip_states(&mut self) {
        self.chip_states = Some([0; 8]);
    }

    fn start_netscan(&mut self) -> ScanStart {
        self.scan_result
    }

    fn start_clientscan(&mut self, secs: u32, text: &str) -> ScanStart {
        let _ = self.sent.push(std::format!("CLIENTSCAN {secs}: {text}"));
        self.scan_result
    }

    fn start_noise(&mut self) -> bool {
        self.scan_result == ScanStart::Started
    }

    fn start_preset_scan(
        &mut self,
        preset: ScanPreset,
        minutes: u8,
        total: Option<u8>,
    ) -> PresetScanStart {
        if self.scan_result != ScanStart::Started {
            return PresetScanStart::Busy;
        }
        let _ = self.sent.push(std::format!(
            "SCAN {} {} {} SF{} {minutes}m {total:?}",
            preset.name,
            preset.freq_mhz,
            preset.bw,
            preset.sf
        ));
        PresetScanStart::Started
    }

    fn gpio_read(&mut self, pin: u8) -> Result<bool, GpioError> {
        if pin == 8 {
            return Err(GpioError::Reserved);
        }
        Ok(self.gpio_levels & (1 << pin) != 0)
    }

    fn gpio_write(&mut self, pin: u8, high: bool) -> Result<(), GpioError> {
        if pin == 8 {
            return Err(GpioError::Reserved);
        }
        if high {
            self.gpio_levels |= 1 << pin;
        } else {
            self.gpio_levels &= !(1 << pin);
        }
        Ok(())
    }

    fn gpio_mode(&mut self, pin: u8, _mode: GpioMode) -> Result<(), GpioError> {
        if pin == 8 {
            Err(GpioError::Reserved)
        } else {
            Ok(())
        }
    }

    fn set_hibernating(&mut self, on: bool) {
        self.hibernating = on;
    }

    fn with_volt_runtime(&mut self, f: &mut dyn FnMut(&mut crate::commands::volt::Runtime)) {
        f(&mut self.volt);
    }

    fn start_trace(&mut self, node: u32) -> TraceStart {
        if self.tracing {
            TraceStart::Busy
        } else if node == self.system.node_num {
            TraceStart::Failed
        } else {
            self.tracing = true;
            TraceStart::Started
        }
    }

    fn ble_power(&self) -> Option<BlePower> {
        self.ble
    }

    fn sf_airtime(&self, slot: usize) -> (f32, f32) {
        self.sf_air[slot]
    }

    fn set_ble_power(&mut self, dbm: i32) -> Option<i8> {
        let ble = self.ble.as_mut().filter(|ble| ble.settable)?;
        let allowed = [-40, -20, -16, -12, -8, -4, 0, 2, 3, 4, 5, 6, 7, 8];
        allowed.contains(&dbm).then(|| {
            ble.dbm = dbm as i8;
            ble.dbm
        })
    }

    fn send_text_pinned(&mut self, to: u32, channel: u8, text: &str, pin: TxPin) -> bool {
        self.trace_pin = Some(pin);
        self.send_text(to, channel, text, false);
        true
    }

    fn start_trace_pinned(&mut self, node: u32, pin: TxPin) -> TraceStart {
        let started = self.start_trace(node);
        if started == TraceStart::Started {
            self.trace_pin = Some(pin);
        }
        started
    }

    fn ring_bell(&mut self) {
        let _ = self.sent.push("bell".into());
    }

    fn play_rtttl(&mut self, melody: &str, _always: bool) {
        let _ = self
            .sent
            .push(std::format!("rtttl {}", crate::args::capped(melody, 20)));
    }

    fn run_macro_sequence(&mut self, commands: &str) -> bool {
        let _ = self.sent.push(std::format!("macro {commands}"));
        true
    }

    fn inject_nodeinfo(
        &mut self,
        from: u32,
        channel: u8,
        hop_limit: u8,
        hop_start: u8,
        ok_to_mqtt: bool,
    ) -> bool {
        let known = from == 0x0a1b_2c67 || from == self.system.node_num;
        if known {
            let _ = self.sent.push(std::format!(
                "nodeinfo from={from:08x} ch={channel} hops={hop_limit}/{hop_start} mqtt={ok_to_mqtt}"
            ));
        }
        known
    }

    fn set_tx_power(&mut self, dbm: i8) {
        self.lora.tx_power_dbm = i32::from(dbm);
    }

    fn set_ignore_mqtt(&mut self, ignore: bool) {
        self.lora.ignore_mqtt = ignore;
    }

    fn lna_control(&self) -> LnaControl {
        self.lna
    }

    fn set_lna(&mut self, enabled: bool) {
        if let LnaControl::Switchable { enabled: current } = &mut self.lna {
            *current = enabled;
        }
    }

    fn clear_stats(&mut self) {
        self.traffic.clear(self.now_ms);
    }

    fn clear_zero_hop_auto(&mut self, router: bool) {
        if router {
            self.zero_hop_auto.router = [0; 32];
        } else {
            self.zero_hop_auto.client = [0; 32];
        }
    }

    fn set_rebroadcast_mode(&mut self, mode: u32) {
        self.lora.rebroadcast_mode = mode;
    }

    fn set_ok_to_mqtt(&mut self, enabled: bool) {
        self.lora.ok_to_mqtt = enabled;
        self.saves += 1;
    }

    fn with_sf_relay_ram(&mut self, f: &mut dyn FnMut(&mut crate::sf_relay::RamOverrides)) {
        f(&mut self.sf_relay_ram);
    }

    fn with_vault(&mut self, f: &mut dyn FnMut(&mut NexusVault)) {
        f(&mut self.vault);
    }

    fn out_drop_mask(&self) -> u64 {
        self.out_drop_mask
    }

    fn set_out_drop_mask(&mut self, mask: u64) {
        self.out_drop_mask = mask;
    }

    fn invalid_mask(&self) -> u32 {
        self.vault.u32(fields::INVALID_MASK)
    }

    fn private_lists(&self) -> ([u32; 16], [u32; 16]) {
        ([0; 16], [0; 16])
    }

    fn rate_limit_bucket(&self, bucket: Bucket) -> (f32, Counters) {
        (
            self.limiter.tokens(bucket.index()),
            self.limiter.counters(bucket.index()),
        )
    }

    fn fill_rate_limit_bucket(&mut self, bucket: Bucket, limit: u16) {
        self.limiter.fill(bucket.index(), limit);
    }

    fn firewall_stats(&self) -> Stats {
        self.stats
    }

    fn drop_mask(&self) -> u64 {
        self.drop_mask
    }

    fn set_drop_mask(&mut self, mask: u64) {
        self.drop_mask = mask;
    }

    fn freeze_flags(&self) -> u8 {
        self.freeze
    }

    fn set_freeze_flags(&mut self, flags: u8) {
        self.freeze = flags;
    }

    fn force_save_nodes(&mut self) -> bool {
        self.node_flushes += 1;
        true
    }

    fn set_node_flag(
        &mut self,
        num: u32,
        flag: NodeFlag,
        on: bool,
        create: bool,
    ) -> Option<String<8>> {
        let name = match num {
            0x0a1b_2c67 => "Uxie",
            0x2c3d_4ef0 => "Vulp",
            _ if create => "",
            _ => return None,
        };
        let list = match flag {
            NodeFlag::Favorite => &mut self.favorites,
            NodeFlag::Ignored => &mut self.ignored,
        };
        list.retain(|&entry| entry != num);
        if on {
            let _ = list.push(num);
        }
        String::try_from(name).ok()
    }

    fn delete_node(&mut self, num: u32) {
        let _ = self.deleted.push(num);
    }

    fn request_nexus_save(&mut self) {
        self.saves += 1;
    }

    fn sleep_view(&self) -> SleepView {
        self.sleep
    }

    fn enter_deep_sleep(&mut self, secs: u32) -> bool {
        if self.sleep.supported {
            self.slept = Some(secs);
        }
        self.sleep.supported
    }

    fn set_bat_sleep(&mut self, on: bool) {
        self.sleep.bat_sleep = on;
    }

    fn set_winter(&mut self, window: Option<(u16, u16)>) {
        self.sleep.winter = window;
    }

    fn cpu(&self) -> Option<CpuInfo> {
        self.cpu
    }

    fn set_cpu_mhz(&mut self, mhz: u16) -> Result<u16, CpuSetError> {
        let Some(cpu) = self.cpu.as_mut() else {
            return Err(CpuSetError::Unsupported);
        };
        if !cpu.selectable_mhz.contains(&mhz) {
            return Err(CpuSetError::InvalidSpeed);
        }
        if self.wifi_enabled && mhz < 240 {
            return Err(CpuSetError::WifiActive);
        }
        cpu.mhz = mhz;
        Ok(mhz)
    }
}
