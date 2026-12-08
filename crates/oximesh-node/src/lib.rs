//! Platform-neutral node state and shared runtime vocabulary.

#![no_std]

extern crate alloc;

#[cfg(test)]
extern crate std;

/// Version string advertised to phones and shown by `INFO`/`VERSION`.
///
/// The Meshtastic version prefix keeps the Android app's capability parser
/// happy; the OxiMesh suffix identifies this firmware.
pub const FIRMWARE_VERSION: &str = concat!("2.8.2-Oxi_", env!("OT_GIT_HASH"));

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
pub mod ble_power;
pub mod breadcrumb;
pub mod button;
pub mod convolutional;
pub mod deep_sleep;
pub mod defaults;
pub mod ext_contacts;
pub mod faults;
pub mod firewall;
pub mod flrc;
pub mod gps;
pub mod hardcoded_defaults;
pub mod hop_scaling;
pub mod jc_companion;
pub mod jencore;
pub mod light_sleep;
pub mod local_delivery;
pub mod mc_companion;
pub mod modules;
pub mod mqtt;
pub mod nexus;
pub mod opaque_relay;
pub mod oxi_backup;
pub mod psram_cell;

/// Meshtastic runs on the air (off in `no-meshtastic` builds, which keep
/// its config, storage and phone API).
pub const MESHTASTIC: bool = !cfg!(feature = "no-meshtastic");

pub mod phone_data;
pub mod phone_service;
pub mod radio_stats;
pub mod radio_task;
pub mod raw_tunnel;
pub mod rnode;
pub mod role_defaults;
pub mod routing;
pub mod rx_meta;
pub mod split_tx;
pub mod state;
pub mod status_led;
pub mod system_sound;
pub mod tier_radio;

pub use defaults::Loaded;
