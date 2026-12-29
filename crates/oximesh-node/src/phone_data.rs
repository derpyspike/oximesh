// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Platform-neutral phone API data source.

use heapless::{String, Vec};
use oximesh_phone::PhoneDataSource;
use oximesh_proto::meshtastic::{
    Channel, Channel_, Config, Config_, DeviceMetadata, DeviceMetrics, DeviceUIConfig,
    LoRaRegionPresetMap, ModuleConfig, ModuleConfig_, MyNodeInfo, NodeInfo, Position, PositionLite,
};

use crate::state;

/// Data source backed by the firmware's current state.
pub struct FirmwareData {
    device_id: Vec<u8, 16>,
}

impl FirmwareData {
    /// Creates the data source used by the phone sessions.
    pub fn new() -> Self {
        Self {
            device_id: crate::state::device_id(),
        }
    }
}

impl Default for FirmwareData {
    fn default() -> Self {
        Self::new()
    }
}

/// Builds the `DeviceMetadata` advertised during the phone handshake.
///
/// The `excluded_modules` bitmask is part of the phone contract: the Android app
/// uses it to hide module settings pages whose module is not compiled into this
/// firmware. Keep it in sync with the modules implemented under
/// `oximesh-node`.
pub fn device_metadata() -> DeviceMetadata {
    let user = crate::state::our_user();
    let position_flags = crate::state::config()
        .position()
        .map(|position| position.position_flags)
        .unwrap_or(0);
    let mut metadata = DeviceMetadata::default();
    metadata
        .set_firmware_version(String::try_from(crate::FIRMWARE_VERSION).expect("version fits"))
        .set_device_state_version(25)
        .set_hw_model(user.hw_model)
        .set_role(user.role)
        .set_hasPKC(true)
        .set_has_xeddsa(true)
        .set_hasBluetooth(cfg!(feature = "ble"))
        .set_hasWifi(cfg!(feature = "wifi"))
        .set_hasEthernet(false)
        .set_canShutdown(crate::state::can_shutdown())
        .set_position_flags(position_flags)
        .set_hasRemoteHardware(false)
        .set_excluded_modules(excluded_module_bits());
    metadata
}

fn excluded_module_bits() -> u32 {
    crate::modules::excluded_module_bits()
}

impl PhoneDataSource for FirmwareData {
    fn node_count(&self) -> usize {
        critical_section::with(|cs| 1 + state::NODES.borrow(cs).borrow().len())
    }

    fn fill_my_info(&mut self, info: &mut MyNodeInfo) {
        info.set_my_node_num(state::our_num())
            .set_reboot_count(0)
            .set_min_app_version(0)
            .set_device_id(self.device_id.clone())
            .set_pio_env(String::try_from("oximesh").expect("pio env fits"));
    }

    fn own_node_info(&mut self, info: &mut NodeInfo) -> bool {
        info.set_num(state::our_num())
            .set_user(state::our_user())
            .set_snr(0.0)
            .set_is_favorite(true)
            .set_has_xeddsa_signed(true)
            .set_heard_on_current_lora(true);
        if let Some(position) = state::last_position() {
            info.set_position(position);
        }
        info.set_device_metrics(own_metrics());
        true
    }

    fn channel(&mut self, index: usize, out: &mut Channel) -> bool {
        let channels = state::channels();
        if let Some(channel) = channels
            .channels
            .iter()
            .find(|channel| channel.index == index as i8)
        {
            *out = channel.clone();
            return true;
        }

        if index == 0 {
            let entry = state::channel_entry();
            out.set_index(0)
                .set_settings(entry.settings)
                .set_role(Channel_::Role::Primary);
            return true;
        }

        out.set_index(index as i8);
        out.set_role(Channel_::Role::Disabled);
        true
    }

    fn config(&mut self, index: usize, out: &mut Config) -> bool {
        let config = state::config();
        let variant = match index {
            0 => Config_::PayloadVariant::Device(config.device().cloned().unwrap_or_default()),
            1 => Config_::PayloadVariant::Position(config.position().cloned().unwrap_or_default()),
            2 => Config_::PayloadVariant::Power(config.power().cloned().unwrap_or_default()),
            3 => Config_::PayloadVariant::Network(config.network().cloned().unwrap_or_default()),
            4 => Config_::PayloadVariant::Display(config.display().cloned().unwrap_or_default()),
            5 => Config_::PayloadVariant::Lora(config.lora().cloned().unwrap_or_default()),
            6 => {
                Config_::PayloadVariant::Bluetooth(config.bluetooth().cloned().unwrap_or_default())
            }
            7 => Config_::PayloadVariant::Security(config.security().cloned().unwrap_or_default()),
            8 => Config_::PayloadVariant::Sessionkey(Default::default()),
            9 => Config_::PayloadVariant::DeviceUi(Default::default()),
            _ => return false,
        };

        out.r#payload_variant = Some(variant);
        true
    }

    fn module_config(&mut self, index: usize, out: &mut ModuleConfig) -> bool {
        let config = state::module_config();
        let variant = match index {
            0 => ModuleConfig_::PayloadVariant::Mqtt(config.mqtt().cloned().unwrap_or_default()),
            1 => {
                ModuleConfig_::PayloadVariant::Serial(config.serial().cloned().unwrap_or_default())
            }
            2 => ModuleConfig_::PayloadVariant::ExternalNotification(
                config.external_notification().cloned().unwrap_or_default(),
            ),
            3 => ModuleConfig_::PayloadVariant::StoreForward(
                config.store_forward().cloned().unwrap_or_default(),
            ),
            4 => ModuleConfig_::PayloadVariant::RangeTest(
                config.range_test().cloned().unwrap_or_default(),
            ),
            5 => ModuleConfig_::PayloadVariant::Telemetry(
                config.telemetry().cloned().unwrap_or_default(),
            ),
            6 => ModuleConfig_::PayloadVariant::CannedMessage(
                config.canned_message().cloned().unwrap_or_default(),
            ),
            7 => ModuleConfig_::PayloadVariant::Audio(config.audio().cloned().unwrap_or_default()),
            8 => ModuleConfig_::PayloadVariant::RemoteHardware(
                config.remote_hardware().cloned().unwrap_or_default(),
            ),
            9 => ModuleConfig_::PayloadVariant::NeighborInfo(
                config.neighbor_info().cloned().unwrap_or_default(),
            ),
            10 => ModuleConfig_::PayloadVariant::AmbientLighting(
                config.ambient_lighting().cloned().unwrap_or_default(),
            ),
            11 => ModuleConfig_::PayloadVariant::DetectionSensor(
                config.detection_sensor().cloned().unwrap_or_default(),
            ),
            12 => ModuleConfig_::PayloadVariant::Paxcounter(
                config.paxcounter().cloned().unwrap_or_default(),
            ),
            13 => ModuleConfig_::PayloadVariant::Statusmessage(
                config.statusmessage().cloned().unwrap_or_default(),
            ),
            14 => ModuleConfig_::PayloadVariant::TrafficManagement(
                crate::modules::traffic_management_config(&config),
            ),
            15 => ModuleConfig_::PayloadVariant::Tak(config.tak().cloned().unwrap_or_default()),
            16 => ModuleConfig_::PayloadVariant::MeshBeacon(
                config.mesh_beacon().cloned().unwrap_or_default(),
            ),
            _ => return false,
        };

        out.r#payload_variant = Some(variant);
        true
    }

    fn node_info(&mut self, index: usize, out: &mut NodeInfo) -> bool {
        if index == 0 {
            return self.own_node_info(out);
        }

        let slot = state::lora_slot();
        critical_section::with(|cs| {
            let nodes = state::NODES.borrow(cs).borrow();
            let Some(record) = nodes.iter().nth(index - 1) else {
                return false;
            };

            // The id always from the number, as C++ ConvertToNodeInfo.
            let mut user = record.user.clone();
            user.id = crate::radio_task::node_id(record.num.as_u32());
            out.set_num(record.num.as_u32())
                .set_user(user)
                .set_snr(f32::from(record.snr_q4) / 4.0)
                .set_channel(record.channel)
                .set_via_mqtt(record.via_mqtt)
                .set_is_favorite(record.is_favorite)
                .set_is_ignored(record.is_ignored)
                .set_is_muted(record.is_muted)
                .set_is_key_manually_verified(record.is_key_manually_verified)
                .set_has_xeddsa_signed(record.has_xeddsa_signed)
                .set_heard_on_current_lora(record.heard_slot == Some(slot));
            if let Some(position) = nodes.position(record.num) {
                out.set_position(position_from_lite(position));
            }
            if let Some(metrics) = nodes.device_metrics(record.num) {
                out.set_device_metrics(*metrics);
            }

            if let Some(epoch) = record
                .last_heard_epoch
                .or_else(|| record.last_heard.and_then(state::epoch_from_millis))
            {
                out.set_last_heard(epoch);
            }
            if let Some(hops) = record.hops_away {
                out.set_hops_away(hops);
            }
            true
        })
    }

    fn fill_ui_config(&mut self, out: &mut DeviceUIConfig) {
        *out = state::device_ui_config();
    }

    fn fill_metadata(&mut self, out: &mut DeviceMetadata) {
        *out = device_metadata();
    }

    fn fill_region_presets(&mut self, _out: &mut LoRaRegionPresetMap) {}

    #[cfg(feature = "xmodem")]
    fn file_info(&mut self, index: usize, out: &mut oximesh_proto::meshtastic::FileInfo) -> bool {
        let Some((name, size)) = state::manifest_entry(index) else {
            return false;
        };
        out.file_name = heapless::String::try_from(name.as_str()).unwrap_or_default();
        out.size_bytes = size;
        true
    }

    fn mqtt_proxy_message(&mut self) -> Option<oximesh_proto::meshtastic::MqttClientProxyMessage> {
        crate::mqtt::take_proxy_message()
    }
}

pub(crate) fn own_metrics() -> DeviceMetrics {
    let telemetry = state::device_telemetry();
    let mut metrics = DeviceMetrics::default();
    metrics.set_uptime_seconds((state::now_ms64() / 1000) as u32);
    if let Some(level) = telemetry.battery_level {
        metrics.set_battery_level(u32::from(level));
    }
    if let Some(voltage_mv) = telemetry.voltage_mv {
        metrics.set_voltage(voltage_mv as f32 / 1000.0);
    }
    if let Some(utilization) = telemetry.channel_utilization {
        metrics.set_channel_utilization(utilization);
    }
    if let Some(airtime) = telemetry.air_util_tx {
        metrics.set_air_util_tx(airtime);
    }
    metrics
}

fn position_from_lite(lite: &PositionLite) -> Position {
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

#[cfg(test)]
mod tests {
    use oximesh_proto::meshtastic::ExcludedModules;

    use super::device_metadata;

    #[test]
    fn metadata_marks_unimplemented_modules_as_excluded() {
        let metadata = device_metadata();
        let excluded = metadata.excluded_modules;

        assert!(metadata.has_xeddsa);
        assert_eq!(excluded & ExcludedModules::MqttConfig.0 as u32, 0);
        assert_eq!(
            excluded & ExcludedModules::StoreforwardConfig.0 as u32 != 0,
            !cfg!(feature = "module-store-forward")
        );
        assert_eq!(
            excluded & ExcludedModules::TakConfig.0 as u32 != 0,
            !cfg!(feature = "module-tak")
        );
        assert_eq!(excluded & ExcludedModules::TelemetryConfig.0 as u32, 0);
        assert_eq!(
            excluded & ExcludedModules::BluetoothConfig.0 as u32 != 0,
            !cfg!(feature = "ble")
        );
        assert_eq!(
            excluded & ExcludedModules::NetworkConfig.0 as u32 != 0,
            !cfg!(feature = "wifi")
        );
    }
}
