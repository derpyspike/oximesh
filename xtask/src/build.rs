// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `xtask build` and `xtask flash`.
//!
//! This is the first step toward the full PlatformIO replacement: one board
//! manifest in, one target-specific Cargo invocation out. Profiles and
//! artifact packaging come next; the command shape is already stable.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;

use crate::board::{self, BoardManifest};

/// A build request from the CLI.
pub struct BuildRequest {
    /// Board manifest name.
    pub board: String,
    /// Extra capability/feature flags from the command line.
    pub features: Vec<String>,
    /// Build the release profile.
    pub release: bool,
    /// Compile-time Nexus management channel 1.
    pub nexus_channel_1: Option<String>,
    /// Compile-time Nexus management channel 2.
    pub nexus_channel_2: Option<String>,
    /// Hardcoded defaults: a TOML file, or a name in `defaults/`.
    pub defaults: Option<String>,
    /// Print the command without running it.
    pub dry_run: bool,
}

/// The hardcoded-defaults file for `--defaults`: a path, or `<name>` for
/// `defaults/<name>.toml`.
pub fn defaults_file(value: &str) -> Result<PathBuf, String> {
    let direct = PathBuf::from(value);
    let root = board::boards_dir()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_default();
    let named = root.join("defaults").join(format!("{value}.toml"));
    let path = if direct.is_file() { direct } else { named };
    path.canonicalize()
        .map_err(|_| format!("--defaults {value}: no such file (nor defaults/{value}.toml)"))
}

/// An image-generation request from the CLI.
pub struct ImageRequest {
    /// Board manifest name.
    pub board: String,
    /// Build the release artifact path.
    pub release: bool,
    /// Print the commands without running them.
    pub dry_run: bool,
}

/// A flash request from the CLI.
pub struct FlashRequest {
    /// Board manifest name.
    pub board: String,
    /// Serial port or DFU target.
    pub port: Option<String>,
    /// Explicit firmware artifact. Defaults to the Cargo target output.
    pub artifact: Option<PathBuf>,
    /// Look in the release artifact directory.
    pub release: bool,
    /// Print the command without running it.
    pub dry_run: bool,
}

/// Builds one board.
pub fn build(request: BuildRequest) -> Result<(), String> {
    let board = board::by_name(&request.board)?;
    let mut features = merged_features(&board, &request.features);
    if !features.iter().any(|feature| feature == "firmware") {
        features.push("firmware".to_owned());
    }
    let mut command = build_command(&board, &features, request.release);
    if let Some(name) = &request.nexus_channel_1 {
        command.env("OXIMESH_NEXUS_CHANNEL_1", name);
    }
    if let Some(name) = &request.nexus_channel_2 {
        command.env("OXIMESH_NEXUS_CHANNEL_2", name);
    }
    // Always set, so a value left in the shell never slips into a build.
    let defaults = match &request.defaults {
        Some(value) => defaults_file(value)?.display().to_string(),
        None => String::new(),
    };
    command.env("OXIMESH_DEFAULTS", &defaults);

    let target_artifact = target_artifact(&board, request.release);
    run(command, request.dry_run)?;

    if request.dry_run {
        return Ok(());
    }

    let artifact = artifact_path(&board, request.release);
    if let Some(parent) = artifact.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    std::fs::copy(&target_artifact, &artifact).map_err(|error| {
        format!(
            "copy {} to {}: {error}",
            target_artifact.display(),
            artifact.display()
        )
    })?;

    println!("artifact: {}", artifact.display());
    if board.mcu == "nrf52840" {
        crate::package::package(&board, request.release)?;
    }
    Ok(())
}

/// Generates ESP32 application and factory images for one board.
pub fn image(request: ImageRequest) -> Result<(), String> {
    let board = board::by_name(&request.board)?;
    let elf = artifact_path(&board, request.release);

    if !elf.exists() {
        return Err(format!(
            "{} does not exist; run `cargo xtask build --board {}` first",
            elf.display(),
            request.board
        ));
    }

    if board.mcu != "esp32s3" {
        return Err(format!(
            "image generation is only implemented for ESP32-S3, not {}",
            board.mcu
        ));
    }

    let flash_size = board
        .flash_size
        .as_deref()
        .ok_or_else(|| "board manifest has no flash_size".to_owned())?;
    let app_image = artifact_dir(&board, request.release).join("firmware-app.bin");
    let factory_image = artifact_dir(&board, request.release).join("firmware-factory.bin");

    run(
        espflash_command(&board, flash_size, &elf, &app_image, false),
        request.dry_run,
    )?;
    run(
        espflash_command(&board, flash_size, &elf, &factory_image, true),
        request.dry_run,
    )?;

    if !request.dry_run {
        println!("app image:     {}", app_image.display());
        println!("factory image: {}", factory_image.display());
    }

    Ok(())
}

/// Flashes one board with its manifest's tool.
pub fn flash(request: FlashRequest) -> Result<(), String> {
    let board = board::by_name(&request.board)?;
    let artifact = match request.artifact {
        Some(artifact) => artifact,
        None if board.flash_tool == "nrfutil" => {
            artifact_dir(&board, request.release).join("firmware.zip")
        }
        None if board.flash_tool == "uf2" => {
            artifact_dir(&board, request.release).join("firmware.uf2")
        }
        None => artifact_path(&board, request.release),
    };

    let command = flash_command(&board, &artifact, request.port.as_deref())?;
    run(command, request.dry_run)
}

fn build_command(board: &BoardManifest, features: &[String], release: bool) -> Command {
    let mut command = Command::new("cargo");
    command
        .arg("build")
        .arg("-p")
        .arg(&board.firmware_crate)
        .arg("--target")
        .arg(&board.target)
        .env("OT_BOARD", &board.name)
        .env("OT_BOARD_NAME", &board.name);

    if release {
        command.arg("--release");
        // nRF52 flash is the tight target; the BLE stack only fits with `z`.
        if board.mcu == "nrf52840" {
            command.env("CARGO_PROFILE_RELEASE_OPT_LEVEL", "z");
            // Panic messages without file:line: about 40 KB on the Wio, which
            // is what lets OxiCore fit. A crash record still has PC and LR, and
            // addr2line on the ELF gives the line. The flag is unstable, hence
            // RUSTC_BOOTSTRAP (the Xtensa builds already rely on build-std).
            let mut flags =
                std::env::var("CARGO_TARGET_THUMBV7EM_NONE_EABIHF_RUSTFLAGS").unwrap_or_default();
            if !flags.contains("location-detail") {
                flags.push_str(" -Zlocation-detail=none");
            }
            // With the OxiCore companion: the compact AES rounds (1.7 KB) and
            // `{:?}` printing nothing (11 KB with the JC phone fields). Only
            // log lines use `{:?}` (their values come out empty on the nRF52);
            // no command reply, UI text or phone packet does.
            if !flags.contains("aes_compact") {
                flags.push_str(" --cfg aes_compact");
            }
            if !flags.contains("fmt-debug") {
                flags.push_str(" -Zfmt-debug=shallow");
            }
            // A panic is a trap (core rebuilt with immediate-abort): no
            // formatting machinery or message strings in flash. The trap is a
            // HardFault, which crash-capture records with PC and LR, so
            // addr2line on the ELF still names the function and line.
            if !flags.contains("panic=") {
                flags.push_str(" -Zunstable-options -Cpanic=immediate-abort");
            }
            // The linker folds functions whose code is byte for byte the
            // same (generic copies, closure shims, empty trait methods):
            // 5.6 KB on the X1. Only code is folded, and nothing of ours
            // compares function addresses. A crash PC in a folded function
            // names the copy that was kept.
            if !flags.contains("--icf") {
                flags.push_str(" -Clink-arg=--icf=all");
            }
            // Never `-machine-outliner-reruns` (0.7 KB): the later passes put
            // calls into outlined functions that end in a tail call without
            // saving LR, so they return to garbage. It boot-looped the
            // T1000-E (2026-12-23). `cargo xtask stack` refuses such an image.
            command.env("CARGO_UNSTABLE_BUILD_STD", "core,alloc");
            // core and alloc in their smaller forms (sorting, integer
            // printing, string search): about 6.7 KB on the X1, slower only
            // where nothing is hot (the radio crypto and memcpy are not
            // theirs).
            if std::env::var_os("CARGO_UNSTABLE_BUILD_STD_FEATURES").is_none() {
                command.env("CARGO_UNSTABLE_BUILD_STD_FEATURES", "optimize_for_size");
            }
            command
                .env("RUSTC_BOOTSTRAP", "1")
                .env("CARGO_TARGET_THUMBV7EM_NONE_EABIHF_RUSTFLAGS", flags.trim());
        }
    }

    if !features.is_empty() {
        command.arg("--features").arg(features.join(","));
    }

    configure_toolchain(&mut command, board);
    command
}

/// Selects the esp-rs toolchain and linker for Xtensa boards.
///
/// A rustup-proxied `cargo` honours `RUSTUP_TOOLCHAIN`; adding the espup GCC
/// directory to PATH makes the default Xtensa linker available without the
/// caller remembering to source `export-esp.sh` in the same shell.
fn configure_toolchain(command: &mut Command, board: &BoardManifest) {
    if !board.target.starts_with("xtensa-") {
        return;
    }

    command.env("RUSTUP_TOOLCHAIN", "esp");
    command.env("CARGO_UNSTABLE_BUILD_STD", "core,alloc");

    let Some(gcc_bin) = find_esp_gcc_bin() else {
        return;
    };

    let mut paths = vec![gcc_bin];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }

    if let Ok(joined) = std::env::join_paths(paths) {
        command.env("PATH", joined);
    }
}

pub(crate) fn find_esp_gcc_bin() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let base = PathBuf::from(home).join(".rustup/toolchains/esp/xtensa-esp-elf");
    let entries = std::fs::read_dir(base).ok()?;

    for entry in entries.flatten() {
        let bin = entry.path().join("xtensa-esp-elf/bin");
        if bin.join("xtensa-esp32s3-elf-gcc").exists() {
            return Some(bin);
        }
    }

    None
}

fn flash_command(
    board: &BoardManifest,
    artifact: &PathBuf,
    port: Option<&str>,
) -> Result<Command, String> {
    let command = match board.flash_tool.as_str() {
        "espflash" => {
            let mut command = Command::new("espflash");
            command.arg("flash");
            if let Some(port) = port {
                command.arg("--port").arg(port);
            }
            command.arg(artifact);
            command
        }
        "probe-rs" => {
            let mut command = Command::new("probe-rs");
            command
                .arg("run")
                .arg("--chip")
                .arg(chip_for(board))
                .arg(artifact);
            command
        }
        "nrfutil" => {
            let port = port.ok_or_else(|| {
                "nrfutil flashing requires --port (for example --port /dev/ttyACM0)".to_owned()
            })?;
            let mut command = Command::new("nrfutil");
            command
                .args(["dfu", "usb-serial", "-pkg"])
                .arg(artifact)
                .args(["-p", port]);
            command
        }
        "uf2" => {
            return Err(format!(
                "UF2 flashing is not implemented yet; copy {} to the mounted bootloader drive",
                artifact.display()
            ));
        }
        other => return Err(format!("unsupported flash_tool {other:?}")),
    };

    Ok(command)
}

fn merged_features(board: &BoardManifest, extra: &[String]) -> Vec<String> {
    let mut features = BTreeSet::new();

    for feature in board.features.iter().chain(extra) {
        let feature = feature.trim();
        if !feature.is_empty() {
            features.insert(feature.to_owned());
        }
    }
    // The app start and BLE API follow the bootloader's SoftDevice.
    if board.softdevice.as_deref() == Some("s140-v6") {
        features.insert("s140-v6".to_owned());
    }

    features.into_iter().collect()
}

fn profile(release: bool) -> &'static str {
    if release {
        "release"
    } else {
        "debug"
    }
}

fn target_artifact(board: &BoardManifest, release: bool) -> PathBuf {
    PathBuf::from("target")
        .join(&board.target)
        .join(profile(release))
        .join("firmware")
}

pub(crate) fn artifact_dir(board: &BoardManifest, release: bool) -> PathBuf {
    PathBuf::from("out")
        .join(&board.name)
        .join(profile(release))
}

pub(crate) fn artifact_path(board: &BoardManifest, release: bool) -> PathBuf {
    artifact_dir(board, release).join("firmware.elf")
}

fn espflash_command(
    board: &BoardManifest,
    flash_size: &str,
    elf: &PathBuf,
    output: &PathBuf,
    merge: bool,
) -> Command {
    let mut command = Command::new("espflash");
    command
        .arg("save-image")
        .arg("--chip")
        .arg(chip_for(board))
        .arg("--flash-size")
        .arg(flash_size)
        .arg("--flash-mode")
        .arg(board.flash_mode.as_deref().unwrap_or("qio"))
        .arg("--flash-freq")
        .arg(board.flash_freq.as_deref().unwrap_or("80mhz"));

    // The board's C++ partition table, so OTA slots and the LittleFS
    // partition sit where C++ (and our storage) expect them.
    let partitions = board::boards_dir()
        .join("esp")
        .join(&board.name)
        .join("partitions.csv");
    if partitions.is_file() {
        command.arg("--partition-table").arg(partitions);
    }

    if merge {
        command.arg("--merge").arg("--skip-padding");
    }

    command.arg(elf).arg(output);
    command
}

fn chip_for(board: &BoardManifest) -> &str {
    match board.mcu.as_str() {
        "nrf52840" => "nRF52840_xxAA",
        "esp32s3" => "esp32s3",
        other => other,
    }
}

fn run(command: Command, dry_run: bool) -> Result<(), String> {
    if dry_run {
        print_command(&command);
        return Ok(());
    }

    let mut command = command;
    let status = command
        .status()
        .map_err(|error| format!("failed to run {:?}: {error}", command.get_program()))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("command failed with {status}"))
    }
}

fn print_command(command: &Command) {
    let mut line = String::new();

    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            line.push_str(&format!("{}={} ", key.to_string_lossy(), quote(value)));
        }
    }

    line.push_str(&quote(command.get_program()));
    for arg in command.get_args() {
        line.push(' ');
        line.push_str(&quote(arg));
    }

    println!("{line}");
}

fn quote(value: &OsStr) -> String {
    let value = value.to_string_lossy();
    let safe = value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "-_./,:=".contains(character));

    if safe {
        value.into_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::{artifact_path, merged_features};
    use crate::board;

    #[test]
    fn artifact_path_is_per_board_and_profile() {
        let board = board::by_name("heltec-v3").unwrap();
        let path = artifact_path(&board, true);

        assert!(path.ends_with("out/heltec-v3/release/firmware.elf"));
    }

    #[test]
    fn merged_features_include_board_and_cli_values_once() {
        let board = board::by_name("heltec-v4").unwrap();
        let features = merged_features(&board, &["jencore".to_owned(), "nodes-50".to_owned()]);

        assert_eq!(
            features,
            vec![
                "jencore",
                "lora-fem",
                "nodes-50",
                "nodes-in-psram",
                "psram-buffers"
            ]
        );
    }
}
