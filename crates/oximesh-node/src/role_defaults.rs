// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! C++ `NodeDB::installRoleDefaults`: the settings a role brings with it,
//! applied when the role changes (C++ `handleSetConfig`, `SETROLE`).

use oximesh_proto::meshtastic::Config_::DeviceConfig_::{RebroadcastMode, Role};
use oximesh_proto::meshtastic::{LocalConfig, LocalModuleConfig, User};

const ONE_DAY: u32 = 24 * 60 * 60;
/// C++ `MAX_INTERVAL` (`INT32_MAX`).
const MAX_INTERVAL: u32 = i32::MAX as u32;
/// Position flags ALTITUDE | DOP | HEADING | SPEED (no altitude MSL).
const TAK_POSITION_FLAGS: u32 = 1 | 8 | 256 | 512;

/// C++ `IF_ROUTER(router, normal)` for the role being installed.
pub(crate) fn if_router(role: Role, router: u32, normal: u32) -> u32 {
    if matches!(role, Role::Router | Role::RouterLate) {
        router
    } else {
        normal
    }
}

/// `installRoleDefaults(role)`.
pub fn install(
    role: Role,
    config: &mut LocalConfig,
    modules: &mut LocalModuleConfig,
    owner: &mut User,
) {
    let mut device = config.device().cloned().unwrap_or_default();
    let mut position = config.position().cloned().unwrap_or_default();
    let mut telemetry = modules.telemetry().cloned().unwrap_or_default();
    let telemetry_default = if_router(role, ONE_DAY / 2, 60 * 60);

    match role {
        Role::Router => {
            // initConfigIntervals
            position.gps_update_interval = if_router(role, ONE_DAY, 2 * 60);
            position.position_broadcast_secs = if_router(role, ONE_DAY / 2, 60 * 60);
            let mut power = config.power().cloned().unwrap_or_default();
            power.ls_secs = if_router(role, ONE_DAY, 5 * 60);
            power.min_wake_secs = 10;
            power.sds_secs = if_router(role, ONE_DAY, u32::MAX);
            power.wait_bluetooth_secs = if_router(role, 1, 60);
            config.set_power(power);
            let mut display = config.display().cloned().unwrap_or_default();
            display.screen_on_secs = if_router(role, 1, 60 * 10);
            config.set_display(display);
            // initModuleConfigIntervals
            telemetry.environment_update_interval = 0;
            telemetry.air_quality_interval = 0;
            telemetry.power_update_interval = 0;
            telemetry.health_update_interval = 0;
            let mut neighbor = modules.neighbor_info().cloned().unwrap_or_default();
            neighbor.update_interval = 0;
            modules.set_neighbor_info(neighbor);
            let mut paxcounter = modules.paxcounter().cloned().unwrap_or_default();
            paxcounter.paxcounter_update_interval = 0;
            modules.set_paxcounter(paxcounter);

            telemetry.device_update_interval = telemetry_default;
            device.rebroadcast_mode = RebroadcastMode::CorePortnumsOnly;
            owner.set_is_unmessagable(true);
        }
        Role::RouterLate => {
            telemetry.device_update_interval = ONE_DAY;
            owner.set_is_unmessagable(true);
        }
        Role::Sensor => {
            owner.set_is_unmessagable(true);
            telemetry.device_update_interval = telemetry_default;
            telemetry.environment_measurement_enabled = true;
            telemetry.environment_update_interval = 300;
        }
        Role::LostAndFound => {
            position.position_broadcast_smart_enabled = false;
            position.position_broadcast_secs = 300;
        }
        Role::Tak => {
            device.node_info_broadcast_secs = ONE_DAY;
            position.position_broadcast_smart_enabled = false;
            position.position_broadcast_secs = ONE_DAY;
            position.position_flags = TAK_POSITION_FLAGS;
            telemetry.device_update_interval = ONE_DAY;
        }
        Role::Tracker => {
            owner.set_is_unmessagable(true);
            telemetry.device_update_interval = telemetry_default;
        }
        Role::TakTracker => {
            owner.set_is_unmessagable(true);
            device.node_info_broadcast_secs = ONE_DAY;
            position.position_broadcast_smart_enabled = true;
            position.position_broadcast_secs = 3 * 60;
            position.broadcast_smart_minimum_distance = 20;
            position.broadcast_smart_minimum_interval_secs = 15;
            position.position_flags = TAK_POSITION_FLAGS;
            telemetry.device_update_interval = ONE_DAY;
        }
        Role::ClientHidden => {
            device.rebroadcast_mode = RebroadcastMode::LocalOnly;
            device.node_info_broadcast_secs = MAX_INTERVAL;
            position.position_broadcast_smart_enabled = false;
            position.position_broadcast_secs = MAX_INTERVAL;
            let mut neighbor = modules.neighbor_info().cloned().unwrap_or_default();
            neighbor.update_interval = MAX_INTERVAL;
            modules.set_neighbor_info(neighbor);
            telemetry.device_update_interval = MAX_INTERVAL;
            telemetry.environment_update_interval = MAX_INTERVAL;
            telemetry.air_quality_interval = MAX_INTERVAL;
            telemetry.health_update_interval = MAX_INTERVAL;
        }
        _ => {}
    }

    config.set_device(device);
    config.set_position(position);
    modules.set_telemetry(telemetry);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_installs_its_intervals() {
        let mut config = LocalConfig::default();
        let mut modules = LocalModuleConfig::default();
        let mut owner = User::default();
        install(Role::Router, &mut config, &mut modules, &mut owner);
        let device = config.device().unwrap();
        assert_eq!(device.rebroadcast_mode, RebroadcastMode::CorePortnumsOnly);
        assert_eq!(config.position().unwrap().position_broadcast_secs, 43_200);
        assert_eq!(config.power().unwrap().sds_secs, ONE_DAY);
        assert_eq!(config.display().unwrap().screen_on_secs, 1);
        assert_eq!(modules.telemetry().unwrap().device_update_interval, 43_200);
        assert!(owner.is_unmessagable);
    }

    #[test]
    fn tak_tracker_and_client_keep_the_rest() {
        let mut config = LocalConfig::default();
        let mut modules = LocalModuleConfig::default();
        let mut owner = User::default();
        install(Role::TakTracker, &mut config, &mut modules, &mut owner);
        let position = config.position().unwrap();
        assert_eq!(position.position_flags, 777);
        assert_eq!(position.position_broadcast_secs, 180);
        let before = (config.clone(), modules.clone());
        install(Role::Client, &mut config, &mut modules, &mut owner);
        assert_eq!((config, modules), before);
    }
}
