// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Inspect a directory of `/prefs` files captured from a device.
//!
//! This is the migration smoke test: point it at a directory containing the
//! C++ firmware's `config.proto`, `channels.proto`, `module.proto`,
//! `device.proto`, `nodes.proto` and `uiconfig.proto`. Every present file is
//! decoded with the same code the firmware will use on first boot.
//!
//! ```sh
//! cargo xtask prefs ../captures/heltec-v3/prefs
//! ```

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use oximesh_proto::meshtastic::{
    ChannelFile, DeviceState, DeviceUIConfig, LocalConfig, LocalModuleConfig, NodeDatabase,
};
use oximesh_store::prefs;

/// Inspects every known `/prefs` file in `dir`.
pub fn inspect(dir: &Path) -> Result<(), Box<dyn Error>> {
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()).into());
    }

    println!("prefs: {}", dir.display());

    inspect_config(dir)?;
    inspect_channels(dir)?;
    inspect_module_config(dir)?;
    inspect_device_state(dir)?;
    inspect_nodes(dir)?;
    inspect_ui_config(dir)?;

    Ok(())
}

fn inspect_config(dir: &Path) -> Result<(), Box<dyn Error>> {
    let Some(bytes) = read_if_present(dir, "config.proto")? else {
        return Ok(());
    };

    let mut config = LocalConfig::default();
    prefs::decode_config(&bytes, &mut config)
        .map_err(|error| format!("config.proto: {error:?}"))?;

    println!(
        "  config.proto       version={} region={:?}",
        config.version, config.lora.region
    );
    Ok(())
}

fn inspect_channels(dir: &Path) -> Result<(), Box<dyn Error>> {
    let Some(bytes) = read_if_present(dir, "channels.proto")? else {
        return Ok(());
    };

    let mut channels = ChannelFile::default();
    prefs::decode_channels(&bytes, &mut channels)
        .map_err(|error| format!("channels.proto: {error:?}"))?;

    println!(
        "  channels.proto     version={} channels={}",
        channels.version,
        channels.channels.len()
    );
    Ok(())
}

fn inspect_module_config(dir: &Path) -> Result<(), Box<dyn Error>> {
    let Some(bytes) = read_if_present(dir, "module.proto")? else {
        return Ok(());
    };

    let mut module_config = LocalModuleConfig::default();
    prefs::decode_module_config(&bytes, &mut module_config)
        .map_err(|error| format!("module.proto: {error:?}"))?;

    println!("  module.proto       decoded");
    Ok(())
}

fn inspect_device_state(dir: &Path) -> Result<(), Box<dyn Error>> {
    let Some(bytes) = read_if_present(dir, "device.proto")? else {
        return Ok(());
    };

    // DeviceState embeds a packet queue and several sub-messages. Box it so a
    // capture with unusually large fields cannot overflow the host stack.
    let mut state = Box::new(DeviceState::default());
    prefs::decode_device_state(&bytes, &mut state)
        .map_err(|error| format!("device.proto: {error:?}"))?;

    println!(
        "  device.proto       version={} node=0x{:08X} name={:?}/{:?}",
        state.version,
        state.my_node.my_node_num,
        state.owner.long_name.as_str(),
        state.owner.short_name.as_str()
    );
    Ok(())
}

fn inspect_nodes(dir: &Path) -> Result<(), Box<dyn Error>> {
    let Some(bytes) = read_if_present(dir, "nodes.proto")? else {
        return Ok(());
    };

    let mut nodes = Box::new(NodeDatabase::default());
    prefs::decode_nodes(&bytes, &mut nodes).map_err(|error| format!("nodes.proto: {error:?}"))?;

    println!(
        "  nodes.proto        version={} nodes={} positions={} telemetry={} status={} environment={}",
        nodes.version,
        nodes.nodes.len(),
        nodes.positions.len(),
        nodes.telemetry.len(),
        nodes.status.len(),
        nodes.environment.len()
    );
    Ok(())
}

fn inspect_ui_config(dir: &Path) -> Result<(), Box<dyn Error>> {
    let Some(bytes) = read_if_present(dir, "uiconfig.proto")? else {
        return Ok(());
    };

    let mut config = DeviceUIConfig::default();
    prefs::decode_ui_config(&bytes, &mut config)
        .map_err(|error| format!("uiconfig.proto: {error:?}"))?;

    println!("  uiconfig.proto     decoded");
    Ok(())
}

fn read_if_present(dir: &Path, name: &str) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
    let path: PathBuf = dir.join(name);

    if !path.exists() {
        println!("  {name:<18} missing (skipped)");
        return Ok(None);
    }

    Ok(Some(fs::read(&path)?))
}
