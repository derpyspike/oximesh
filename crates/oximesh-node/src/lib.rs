// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Platform-neutral node state and shared runtime vocabulary.

#![no_std]

extern crate alloc;

#[cfg(test)]
extern crate std;

/// What names this build: a release's version number (`0.2.0`, from the
/// release workflow's `OXIMESH_VERSION`), else the commit.
pub const VERSION_ID: &str = env!("OT_VERSION_ID");

/// The build number an update has to beat (`ota_update`): the commit time
/// in Unix seconds, 0 when the build had no git.
pub const BUILD_NUMBER: u32 = {
    let text = env!("OT_BUILD_NUMBER").as_bytes();
    let mut number = 0u32;
    let mut at = 0;
    while at < text.len() {
        number = number * 10 + (text[at] - b'0') as u32;
        at += 1;
    }
    number
};

/// The commit this build was made from.
pub const GIT_HASH: &str = env!("OT_GIT_HASH");

/// Version string advertised to phones and shown by `INFO`/`VERSION`.
///
/// The Meshtastic version prefix keeps the Android app's capability parser
/// happy; the OxiMesh suffix identifies this firmware.
pub const FIRMWARE_VERSION: &str = concat!("2.8.3-Oxi_", env!("OT_VERSION_ID"));

/// The version the MeshCore app sees: no Meshtastic prefix there.
pub const MESHCORE_VERSION: &str = concat!("Oxi_", env!("OT_VERSION_ID"));

// Upstream `DeviceMetadata.firmware_version` is nanopb max_size 18: 17
// characters and the NUL. Longer fails to decode on C++ nodes.
const _: () = assert!(
    FIRMWARE_VERSION.len() <= 17,
    "firmware version longer than upstream allows"
);

pub mod admin;
pub mod admin_state;
pub mod adsb;
pub mod airtime;
pub mod alt_modem;
pub mod ble_power;
pub mod breadcrumb;
pub mod button;
#[cfg(feature = "module-canned-message")]
pub mod canned_message;
pub mod convolutional;
pub mod deep_sleep;
pub mod defaults;
#[cfg(feature = "module-detection-sensor")]
pub mod detection_sensor;
pub mod ext_contacts;
pub mod faults;
pub mod firewall;
pub mod gps;
pub mod hardcoded_defaults;
pub mod hop_scaling;
#[cfg(feature = "ip-modem")]
pub mod ip_modem;
#[cfg(feature = "oxicore-repeater-admin")]
pub mod jc_admin;
pub mod jc_companion;
#[cfg(feature = "oxicore-room-server")]
pub mod jc_room;
pub mod jencore;
#[cfg(feature = "jenwan")]
pub mod jenwan;
#[cfg(feature = "module-key-verification")]
pub mod key_verification;
pub mod light_sleep;
pub mod local_delivery;
pub mod mc_companion;
#[cfg(feature = "module-mesh-beacon")]
pub mod mesh_beacon;
#[cfg(feature = "module-message-history")]
pub mod message_history;
pub mod modules;
pub mod mqtt;
#[cfg(feature = "module-neighbor-info-rx")]
pub mod neighbor_info;
pub mod nexus;
pub mod ntp;
#[cfg(feature = "opaque-to-phone")]
pub mod opaque_phone;
pub mod opaque_relay;
#[cfg(feature = "radio-ota")]
pub mod ota_update;
pub mod oxi_backup;
pub mod psram_cell;

/// Meshtastic runs on the air (off in `no-meshtastic` builds, which keep
/// its config, storage and phone API).
pub const MESHTASTIC: bool = !cfg!(feature = "no-meshtastic");

#[cfg(feature = "module-external-notification")]
pub mod notification_pins;
pub mod phone_data;
pub mod phone_service;
pub mod position;
pub mod preset_scan;
pub mod radio_stats;
pub mod radio_task;
pub mod raw_tunnel;
#[cfg(feature = "module-remote-hardware")]
pub mod remote_hardware;
pub mod rnode;
pub mod role_defaults;
pub mod routing;
pub mod rx_meta;
pub mod sensors;
#[cfg(feature = "module-serial")]
pub mod serial_module;
pub mod slot;
pub mod split_tx;
pub mod state;
pub mod status_led;
#[cfg(feature = "module-store-forward")]
pub mod store_forward;
pub mod system_sound;
pub mod telemetry_schedule;
pub mod tier_radio;
#[cfg(feature = "module-traffic-management")]
pub mod traffic_management;
#[cfg(feature = "module-waypoint")]
pub mod waypoints;
#[cfg(feature = "xmodem")]
pub mod xmodem;

pub use defaults::Loaded;
