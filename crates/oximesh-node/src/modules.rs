//! Meshtastic module capability registry.
//!
//! This is the single place that decides whether a Meshtastic module is built
//! into this firmware and whether its phone settings page must be hidden. The
//! per-module behaviour lives in `radio_task` today and will move behind the
//! `oximesh-module` bus one module at a time.
//!
//! Optional modules are compile-time features. Core modules are always built;
//! hardware-dependent modules are still registered here so the phone gets a
//! stable exclusion mask and a clear "not supported" path.

use oximesh_proto::meshtastic::{ExcludedModules, LocalConfig, LocalModuleConfig};

/// A Meshtastic module known to the target matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleKind {
    /// Phone admin and configuration protocol.
    Admin,
    /// NodeInfo broadcast and reception.
    NodeInfo,
    /// Text messages and phone text ingestion.
    TextMessage,
    /// Routing ACKs and duplicate suppression.
    Routing,
    /// Traceroute request/reply.
    Traceroute,
    /// Position and GPS.
    Position,
    /// Device metrics telemetry.
    DeviceTelemetry,
    /// Environment sensor telemetry.
    EnvironmentTelemetry,
    /// Power sensor telemetry.
    PowerTelemetry,
    /// Neighbour information.
    NeighborInfo,
    /// Detection sensor input.
    DetectionSensor,
    /// Canned-message UI.
    CannedMessage,
    /// Buzzer/LED notifications.
    ExternalNotification,
    /// External serial passthrough.
    Serial,
    /// Remote GPIO access.
    RemoteHardware,
    /// Node status message.
    StatusMessage,
    /// Mesh beacon broadcast/listen.
    MeshBeacon,
    /// Key verification protocol.
    KeyVerification,
    /// TAK/ATAK plugin.
    Tak,
    /// Store and forward.
    StoreForward,
    /// Traffic management and rate limits.
    TrafficManagement,
    /// Variable hop scaling.
    HopScaling,
    /// MQTT bridge.
    Mqtt,
    /// Range test.
    RangeTest,
    /// Audio module.
    Audio,
    /// Paxcounter.
    Paxcounter,
    /// Ambient lighting.
    AmbientLighting,
}

impl ModuleKind {
    /// Every module in the target matrix.
    pub const ALL: &'static [Self] = &[
        Self::Admin,
        Self::NodeInfo,
        Self::TextMessage,
        Self::Routing,
        Self::Traceroute,
        Self::Position,
        Self::DeviceTelemetry,
        Self::EnvironmentTelemetry,
        Self::PowerTelemetry,
        Self::NeighborInfo,
        Self::DetectionSensor,
        Self::CannedMessage,
        Self::ExternalNotification,
        Self::Serial,
        Self::RemoteHardware,
        Self::StatusMessage,
        Self::MeshBeacon,
        Self::KeyVerification,
        Self::Tak,
        Self::StoreForward,
        Self::TrafficManagement,
        Self::HopScaling,
        Self::Mqtt,
        Self::RangeTest,
        Self::Audio,
        Self::Paxcounter,
        Self::AmbientLighting,
    ];

    /// Stable name used by docs, logs and tests.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::NodeInfo => "node-info",
            Self::TextMessage => "text-message",
            Self::Routing => "routing",
            Self::Traceroute => "traceroute",
            Self::Position => "position",
            Self::DeviceTelemetry => "device-telemetry",
            Self::EnvironmentTelemetry => "environment-telemetry",
            Self::PowerTelemetry => "power-telemetry",
            Self::NeighborInfo => "neighbor-info",
            Self::DetectionSensor => "detection-sensor",
            Self::CannedMessage => "canned-message",
            Self::ExternalNotification => "external-notification",
            Self::Serial => "serial",
            Self::RemoteHardware => "remote-hardware",
            Self::StatusMessage => "status-message",
            Self::MeshBeacon => "mesh-beacon",
            Self::KeyVerification => "key-verification",
            Self::Tak => "tak",
            Self::StoreForward => "store-forward",
            Self::TrafficManagement => "traffic-management",
            Self::HopScaling => "hop-scaling",
            Self::Mqtt => "mqtt",
            Self::RangeTest => "range-test",
            Self::Audio => "audio",
            Self::Paxcounter => "paxcounter",
            Self::AmbientLighting => "ambient-lighting",
        }
    }

    /// True when this module is compiled into the current node build.
    pub fn is_compiled(self) -> bool {
        match self {
            Self::Admin
            | Self::NodeInfo
            | Self::TextMessage
            | Self::Routing
            | Self::Traceroute
            | Self::Position
            | Self::DeviceTelemetry => true,
            Self::EnvironmentTelemetry => cfg!(feature = "module-environment-telemetry"),
            Self::PowerTelemetry => cfg!(feature = "module-power-telemetry"),
            Self::NeighborInfo => cfg!(feature = "module-neighbor-info"),
            Self::DetectionSensor => cfg!(feature = "module-detection-sensor"),
            Self::CannedMessage => cfg!(feature = "module-canned-message"),
            Self::ExternalNotification => cfg!(feature = "module-external-notification"),
            Self::Serial => cfg!(feature = "module-serial"),
            Self::RemoteHardware => cfg!(feature = "module-remote-hardware"),
            Self::StatusMessage => cfg!(feature = "module-status-message"),
            Self::MeshBeacon => cfg!(feature = "module-mesh-beacon"),
            Self::KeyVerification => cfg!(feature = "module-key-verification"),
            Self::Tak => cfg!(feature = "module-tak"),
            Self::StoreForward => cfg!(feature = "module-store-forward"),
            Self::TrafficManagement => cfg!(feature = "module-traffic-management"),
            Self::HopScaling => cfg!(feature = "module-hop-scaling"),
            // Every build has MQTT: over Wi-Fi where it exists, through the
            // phone app (client proxy) everywhere.
            Self::Mqtt => true,
            Self::RangeTest | Self::Audio | Self::Paxcounter | Self::AmbientLighting => false,
        }
    }

    /// Phone `ExcludedModules` bit for this module, when it has one.
    ///
    /// Telemetry submodules share the single TELEMETRY_CONFIG bit. Device
    /// telemetry is always compiled, so the shared bit is never set by this
    /// table.
    pub const fn excluded_bit(self) -> Option<u32> {
        let bit = match self {
            Self::Mqtt => ExcludedModules::MqttConfig.0,
            Self::Serial => ExcludedModules::SerialConfig.0,
            Self::ExternalNotification => ExcludedModules::ExtnotifConfig.0,
            Self::StoreForward => ExcludedModules::StoreforwardConfig.0,
            Self::RangeTest => ExcludedModules::RangetestConfig.0,
            Self::CannedMessage => ExcludedModules::CannedmsgConfig.0,
            Self::Audio => ExcludedModules::AudioConfig.0,
            Self::RemoteHardware => ExcludedModules::RemotehardwareConfig.0,
            Self::NeighborInfo => ExcludedModules::NeighborinfoConfig.0,
            Self::AmbientLighting => ExcludedModules::AmbientlightingConfig.0,
            Self::DetectionSensor => ExcludedModules::DetectionsensorConfig.0,
            Self::Paxcounter => ExcludedModules::PaxcounterConfig.0,
            Self::StatusMessage => ExcludedModules::StatusmessageConfig.0,
            Self::TrafficManagement => ExcludedModules::TrafficmanagementConfig.0,
            Self::Tak => ExcludedModules::TakConfig.0,
            Self::MeshBeacon => ExcludedModules::MeshbeaconConfig.0,
            Self::Admin
            | Self::NodeInfo
            | Self::TextMessage
            | Self::Routing
            | Self::Traceroute
            | Self::Position
            | Self::DeviceTelemetry
            | Self::EnvironmentTelemetry
            | Self::PowerTelemetry
            | Self::KeyVerification
            | Self::HopScaling => return None,
        };
        Some(bit as u32)
    }

    /// Whether the module is enabled by the persisted configuration.
    ///
    /// Core protocol modules are always active. Optional modules follow their
    /// own config flag and default to off when the config is absent.
    pub fn runtime_enabled(self, config: &LocalConfig, modules: &LocalModuleConfig) -> bool {
        match self {
            Self::Admin
            | Self::NodeInfo
            | Self::TextMessage
            | Self::Routing
            | Self::Traceroute
            | Self::Position
            | Self::DeviceTelemetry => true,
            Self::EnvironmentTelemetry => modules
                .telemetry()
                .is_some_and(|telemetry| telemetry.environment_update_interval != 0),
            Self::PowerTelemetry => modules
                .telemetry()
                .is_some_and(|telemetry| telemetry.device_update_interval != 0),
            Self::NeighborInfo => modules
                .neighbor_info()
                .is_some_and(|neighbor| neighbor.enabled),
            Self::DetectionSensor => modules
                .detection_sensor()
                .is_some_and(|sensor| sensor.enabled),
            Self::CannedMessage => modules
                .canned_message()
                .is_some_and(|canned| canned.enabled),
            Self::ExternalNotification => modules
                .external_notification()
                .is_some_and(|notification| notification.enabled),
            Self::Serial => modules.serial().is_some_and(|serial| serial.enabled),
            Self::RemoteHardware => modules
                .remote_hardware()
                .is_some_and(|hardware| hardware.enabled),
            Self::StatusMessage => modules
                .statusmessage()
                .is_some_and(|status| !status.node_status.is_empty()),
            Self::MeshBeacon => modules
                .mesh_beacon()
                .is_some_and(|beacon| beacon.flags != 0),
            Self::KeyVerification => true,
            Self::Tak => {
                modules.tak().is_some()
                    && matches!(
                        config
                            .device()
                            .map(|device| device.role)
                            .unwrap_or_default(),
                        oximesh_proto::meshtastic::Config_::DeviceConfig_::Role::Tak
                            | oximesh_proto::meshtastic::Config_::DeviceConfig_::Role::TakTracker
                    )
            }
            Self::StoreForward => modules.store_forward().is_some_and(|store| store.enabled),
            Self::TrafficManagement => modules.traffic_management().is_some_and(|traffic| {
                traffic.rate_limit_window_secs != 0
                    || traffic.rate_limit_max_packets != 0
                    || traffic.unknown_packet_threshold != 0
                    || traffic.position_min_interval_secs != 0
            }),
            Self::HopScaling => true,
            Self::Mqtt => crate::mqtt::enabled(),
            Self::RangeTest | Self::Audio | Self::Paxcounter | Self::AmbientLighting => false,
        }
    }
}

/// Phone `excluded_modules` mask generated from compiled features.
pub fn excluded_module_bits() -> u32 {
    let mut bits = 0u32;
    for module in ModuleKind::ALL {
        if !module.is_compiled() {
            if let Some(bit) = module.excluded_bit() {
                bits |= bit;
            }
        }
    }
    if !cfg!(feature = "ble") {
        bits |= ExcludedModules::BluetoothConfig.0 as u32;
    }
    if !cfg!(feature = "wifi") {
        bits |= ExcludedModules::NetworkConfig.0 as u32;
    }
    bits
}

/// Names of the modules compiled into this build, for diagnostics and tests.
pub fn compiled_modules() -> impl Iterator<Item = ModuleKind> {
    ModuleKind::ALL
        .iter()
        .copied()
        .filter(|module| module.is_compiled())
}

/// The modules this build runs, by C++ `MeshModule` name and in the order
/// C++ `setupModules` creates them (what `/nexus MODULES` lists). The Nexus
/// console counts as the C++ `Nexus` module; MQTT and HopScaling are not
/// MeshModules in C++.
pub fn cpp_module_names() -> heapless::Vec<&'static str, 32> {
    use ModuleKind::*;
    const ORDER: [(Option<ModuleKind>, &str); 26] = [
        (Some(TrafficManagement), "TrafficManagement"),
        (Some(Admin), "Admin"),
        (None, "Nexus"),
        (Some(NodeInfo), "nodeinfo"),
        (Some(MeshBeacon), "beacon_tx"),
        (Some(MeshBeacon), "beacon_listen"),
        (Some(Position), "position"),
        (Some(TextMessage), "text"),
        (Some(Traceroute), "traceroute"),
        (Some(NeighborInfo), "neighborinfo"),
        (Some(DetectionSensor), "detection"),
        (Some(Tak), "atak"),
        (Some(KeyVerification), "KeyVerification"),
        (Some(StatusMessage), "statusMessage"),
        (Some(RemoteHardware), "remotehardware"),
        (Some(CannedMessage), "canned"),
        (Some(DeviceTelemetry), "DeviceTelemetry"),
        (Some(EnvironmentTelemetry), "EnvironmentTelemetry"),
        (Some(PowerTelemetry), "PowerTelemetry"),
        (Some(Serial), "SerialModuleRadio"),
        (Some(Audio), "Audio"),
        (Some(Paxcounter), "paxcounter"),
        (Some(StoreForward), "StoreForward"),
        (Some(ExternalNotification), "ExternalNotificationModule"),
        (Some(RangeTest), "RangeTestModuleRadio"),
        (Some(Routing), "routing"),
    ];
    ORDER
        .iter()
        .filter(|(kind, _)| kind.is_none_or(|kind| kind.is_compiled()))
        .map(|(_, name)| *name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{excluded_module_bits, ModuleKind};
    use oximesh_proto::meshtastic::ExcludedModules;

    #[test]
    fn core_modules_are_always_compiled() {
        for module in [
            ModuleKind::Admin,
            ModuleKind::NodeInfo,
            ModuleKind::TextMessage,
            ModuleKind::Routing,
            ModuleKind::Traceroute,
            ModuleKind::Position,
            ModuleKind::DeviceTelemetry,
        ] {
            assert!(module.is_compiled(), "{} must be compiled", module.name());
            assert_eq!(module.excluded_bit(), None);
        }
    }

    #[test]
    fn unimplemented_modules_are_excluded_by_default() {
        let excluded = excluded_module_bits();
        assert_eq!(
            excluded & ExcludedModules::MqttConfig.0 as u32,
            0,
            "MQTT is built in"
        );
        for module in [
            ExcludedModules::RangetestConfig,
            ExcludedModules::AudioConfig,
            ExcludedModules::PaxcounterConfig,
            ExcludedModules::AmbientlightingConfig,
        ] {
            assert_ne!(excluded & module.0 as u32, 0, "{module:?} bit");
        }
    }

    #[test]
    fn capability_modules_track_node_features() {
        let excluded = excluded_module_bits();
        assert_eq!(
            excluded & ExcludedModules::TelemetryConfig.0 as u32,
            0,
            "device telemetry is always compiled"
        );
        assert_eq!(
            excluded & ExcludedModules::BluetoothConfig.0 as u32 != 0,
            !cfg!(feature = "ble")
        );
        assert_eq!(
            excluded & ExcludedModules::NetworkConfig.0 as u32 != 0,
            !cfg!(feature = "wifi")
        );
    }

    #[test]
    fn optional_module_bits_follow_compile_features() {
        assert_eq!(
            excluded_module_bits() & ExcludedModules::NeighborinfoConfig.0 as u32 != 0,
            !cfg!(feature = "module-neighbor-info")
        );
        assert_eq!(
            excluded_module_bits() & ExcludedModules::StatusmessageConfig.0 as u32 != 0,
            !cfg!(feature = "module-status-message")
        );
    }
}
