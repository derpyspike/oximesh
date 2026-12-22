// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Repository tasks.
//!
//! Run through the Cargo alias:
//!
//! ```sh
//! cargo xtask oracle
//! ```
//!
//! The first task verifies the pinned compatibility oracle. Code generation
//! and vector capture land here as the rewrite progresses.

use std::env;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

mod board;
mod build;
mod package;
mod prefs;
mod proto;
mod release;

const ORACLE_TAG: &str = "v2.8.202";
const ORACLE_COMMIT: &str = "8d66ce8c4f48aaf0943e8e112fa325adfc4ba776";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        None | Some("help") | Some("--help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("oracle") => check_oracle(),
        Some("proto") => generate_proto(),
        Some("prefs") => inspect_prefs(args.get(1)),
        Some("boards") => list_boards(),
        Some("build") => run_build(&args[1..]),
        Some("package") => run_package(&args[1..]),
        Some("image") => run_image(&args[1..]),
        Some("flash") => run_flash(&args[1..]),
        Some("release-plan") => run_release_plan(&args[1..]),
        Some("release") => run_release(&args[1..]),
        Some("stack") => run_stack(&args[1..]),
        Some(other) => {
            eprintln!("unknown xtask: {other}");
            print_help();
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!("oximesh xtask");
    println!();
    println!("usage: cargo xtask <task>");
    println!();
    println!("tasks:");
    println!("  oracle        verify the pinned Nexus v2.8.202 checkout");
    println!("  proto         regenerate crates/oximesh-proto/src/generated/meshtastic.rs");
    println!("  prefs <dir>   decode a captured /prefs directory");
    println!("  boards        validate and list boards/<family>/<name>/board.toml");
    println!("  build --board <name> [--features a,b] [--release] [--nexus-channel <name>] [--nexus-channel2 <name>] [--defaults <file|name>] [--dry-run]");
    println!("  package --board <name> [--release]");
    println!("  image --board <name> [--release] [--dry-run]");
    println!("  flash --board <name> [--port <port>] [--artifact <path>] [--release] [--dry-run]");
    println!("  release-plan [--boards a,b] [--matrix]  every release image and its features (--matrix: the boards as JSON)");
    println!("  release [--boards a,b] [--defaults spain] [--out dist] [--dry-run]");
    println!("  stack --board <name> [--debug] [--min-margin <bytes>]   worst-case stack chain vs the stack (ESP32-S3, nRF52840)");
    println!("  help          show this text");
    println!();
    println!("set OT_ORACLE to override the checkout path");
    println!("set OT_PROTOBUFS to override the protobuf input directory");
}

fn generate_proto() -> ExitCode {
    match proto::generate() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("protobuf generation failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn list_boards() -> ExitCode {
    match board::load_all() {
        Ok(boards) => {
            println!("boards: {}", board::boards_dir().display());
            for manifest in &boards {
                println!("  {}", manifest.summary());
            }
            println!();
            for manifest in &boards {
                println!("{}", board::describe(manifest));
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("board validation failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_build(args: &[String]) -> ExitCode {
    let Some(board) = flag_value(args, "--board") else {
        eprintln!(
            "usage: cargo xtask build --board <name> [--features a,b] [--release] [--nexus-channel <name>] [--nexus-channel2 <name>] [--defaults <file|name>] [--dry-run]"
        );
        return ExitCode::FAILURE;
    };

    let request = build::BuildRequest {
        board,
        features: feature_list(args),
        release: has_flag(args, "--release"),
        nexus_channel_1: flag_value(args, "--nexus-channel"),
        nexus_channel_2: flag_value(args, "--nexus-channel2"),
        defaults: flag_value(args, "--defaults"),
        dry_run: has_flag(args, "--dry-run"),
    };

    match build::build(request) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("build failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// A comma-separated `flag` value as a list.
fn list_value(args: &[String], flag: &str) -> Option<Vec<String>> {
    flag_value(args, flag).map(|value| {
        value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

fn run_release_plan(args: &[String]) -> ExitCode {
    if has_flag(args, "--matrix") {
        // The boards as JSON, for the release workflow's job matrix.
        return match release::matrix(list_value(args, "--boards").as_deref()) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("release plan failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match release::plan(list_value(args, "--boards").as_deref()) {
        Ok(images) => {
            // `<image name> <features>`, one per line (build-oximesh.sh reads it).
            for image in images {
                println!("{} {}", image.name(), image.features.join(","));
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("release plan failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_release(args: &[String]) -> ExitCode {
    let request = release::ReleaseRequest {
        boards: list_value(args, "--boards"),
        defaults: list_value(args, "--defaults").unwrap_or_default(),
        out: flag_value(args, "--out").map_or_else(|| PathBuf::from("dist"), PathBuf::from),
        dry_run: has_flag(args, "--dry-run"),
    };
    match release::release(request) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("release failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Static worst-case stack depth of the board's last build against its
/// stack (scripts/stack-depth.py; ESP32-S3 and nRF52840, the nRF one less
/// its MPU guard). Fails when the margin is under `--min-margin` (default
/// 4096 B: calls through trait objects, nested interrupts and register
/// values across branches are not in the analysis).
fn run_stack(args: &[String]) -> ExitCode {
    const DEFAULT_MIN_MARGIN: u32 = 4096;
    let Some(board) = flag_value(args, "--board") else {
        eprintln!("usage: cargo xtask stack --board <name> [--debug] [--min-margin <bytes>]");
        return ExitCode::FAILURE;
    };
    let board = match board::by_name(&board) {
        Ok(board) => board,
        Err(error) => {
            eprintln!("board lookup failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if board.mcu != "esp32s3" && board.mcu != "nrf52840" {
        eprintln!(
            "stack: only ESP32-S3 and nRF52840 builds are analysed, not {}",
            board.mcu
        );
        return ExitCode::FAILURE;
    }
    let min_margin = match flag_value(args, "--min-margin").map(|v| v.parse::<u32>()) {
        None => DEFAULT_MIN_MARGIN,
        Some(Ok(value)) => value,
        Some(Err(_)) => {
            eprintln!("stack: --min-margin takes a number of bytes");
            return ExitCode::FAILURE;
        }
    };
    let elf = build::artifact_path(&board, !has_flag(args, "--debug"));
    if !elf.exists() {
        eprintln!("stack: {} not found; build the board first", elf.display());
        return ExitCode::FAILURE;
    }
    // Xtensa: the esp toolchain's binutils. Cortex-M: LLVM's, from PATH
    // (`nix shell nixpkgs#llvm -c cargo xtask stack ...`).
    let (objdump, nm) = if board.mcu == "esp32s3" {
        let Some(bin) = build::find_esp_gcc_bin() else {
            eprintln!(
                "stack: the esp toolchain's binutils were not found under ~/.rustup/toolchains/esp"
            );
            return ExitCode::FAILURE;
        };
        (
            bin.join("xtensa-esp-elf-objdump"),
            bin.join("xtensa-esp-elf-nm"),
        )
    } else {
        (
            std::path::PathBuf::from("llvm-objdump"),
            std::path::PathBuf::from("llvm-nm"),
        )
    };
    let status = std::process::Command::new("python3")
        .arg("scripts/stack-depth.py")
        .arg("--objdump")
        .arg(objdump)
        .arg("--nm")
        .arg(nm)
        .arg("--min-margin")
        .arg(min_margin.to_string())
        .arg(&elf)
        .status();
    match status {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("stack: could not run python3: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_package(args: &[String]) -> ExitCode {
    let Some(board) = flag_value(args, "--board") else {
        eprintln!("usage: cargo xtask package --board <name> [--release]");
        return ExitCode::FAILURE;
    };
    let board = match board::by_name(&board) {
        Ok(board) => board,
        Err(error) => {
            eprintln!("board lookup failed: {error}");
            return ExitCode::FAILURE;
        }
    };

    match package::package(&board, has_flag(args, "--release")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("packaging failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_image(args: &[String]) -> ExitCode {
    let Some(board) = flag_value(args, "--board") else {
        eprintln!("usage: cargo xtask image --board <name> [--release] [--dry-run]");
        return ExitCode::FAILURE;
    };

    let request = build::ImageRequest {
        board,
        release: has_flag(args, "--release"),
        dry_run: has_flag(args, "--dry-run"),
    };

    match build::image(request) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("image generation failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_flash(args: &[String]) -> ExitCode {
    let Some(board) = flag_value(args, "--board") else {
        eprintln!(
            "usage: cargo xtask flash --board <name> [--port <port>] [--artifact <path>] [--release] [--dry-run]"
        );
        return ExitCode::FAILURE;
    };

    let request = build::FlashRequest {
        board,
        port: flag_value(args, "--port"),
        artifact: flag_value(args, "--artifact").map(PathBuf::from),
        release: has_flag(args, "--release"),
        dry_run: has_flag(args, "--dry-run"),
    };

    match build::flash(request) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("flash failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].clone())
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|argument| argument == flag)
}

fn feature_list(args: &[String]) -> Vec<String> {
    flag_value(args, "--features")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|feature| !feature.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn inspect_prefs(dir: Option<&String>) -> ExitCode {
    let Some(dir) = dir else {
        eprintln!("usage: cargo xtask prefs <directory>");
        return ExitCode::FAILURE;
    };

    match prefs::inspect(std::path::Path::new(dir)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("prefs inspection failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn oracle_path() -> PathBuf {
    env::var_os("OT_ORACLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../nexus-firmware-v2.8.202"))
}

fn check_oracle() -> ExitCode {
    let path = oracle_path();

    if !path.exists() {
        eprintln!("oracle checkout not found at {}", path.display());
        eprintln!("create it with: git worktree add --detach <path> v2.8.202");
        return ExitCode::FAILURE;
    }

    let tag = match git_output(&path, &["describe", "--tags", "--exact-match"]) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("cannot read oracle tag: {error}");
            return ExitCode::FAILURE;
        }
    };

    let commit = match git_output(&path, &["rev-parse", "HEAD"]) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("cannot read oracle commit: {error}");
            return ExitCode::FAILURE;
        }
    };

    println!("oracle: {}", path.display());
    println!("tag:    {tag}");
    println!("commit: {commit}");

    if tag != ORACLE_TAG || commit != ORACLE_COMMIT {
        eprintln!();
        eprintln!("oracle mismatch: expected {ORACLE_TAG} at {ORACLE_COMMIT}");
        return ExitCode::FAILURE;
    }

    println!("oracle OK");
    ExitCode::SUCCESS
}

fn git_output(path: &PathBuf, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
