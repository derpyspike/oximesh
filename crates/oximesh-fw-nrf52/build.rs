// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Board code and linker setup for the nRF52840 firmware binary.
//!
//! The host workspace builds this crate as a library, so the script only emits
//! linker arguments when Cargo is actually targeting the nRF52.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[path = "../../boards/codegen.rs"]
mod codegen;

fn main() {
    println!("cargo:rerun-if-changed=memory.x");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=OT_BOARD");
    println!("cargo:rerun-if-env-changed=OT_BOARD_NAME");

    // Before the early return: host builds check the board cfgs too.
    let boards = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../boards");
    codegen::declare_cfgs(&boards, codegen::Family::Nrf);

    let target = env::var("TARGET").unwrap_or_default();
    if !target.starts_with("thumbv7em-none-eabihf") {
        return;
    }

    let board = env::var("OT_BOARD")
        .or_else(|_| env::var("OT_BOARD_NAME"))
        .unwrap_or_else(|_| "seeed-wio-tracker-l1".to_owned());
    println!("cargo:rustc-env=OT_BOARD_NAME={board}");

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    codegen::generate(&boards, codegen::Family::Nrf, &board, &out);
    // S140 6.1.1 ends 4 KB lower than 7.3.0, so the app starts at 0x26000.
    let mut memory = include_str!("memory.x").to_owned();
    if env::var_os("CARGO_FEATURE_S140_V6").is_some() {
        let v7 = "FLASH : ORIGIN = 0x00027000, LENGTH = 0x000EA000 - 0x00027000";
        assert!(memory.contains(v7), "memory.x FLASH line changed");
        memory = memory.replace(
            v7,
            "FLASH : ORIGIN = 0x00026000, LENGTH = 0x000EA000 - 0x00026000",
        );
    }
    fs::write(out.join("memory.x"), memory).expect("write memory.x into OUT_DIR");

    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rustc-link-arg-bins=-Tdefmt.x");
    println!("cargo:rustc-link-arg-bins=--nmagic");

    // Without these the banner keeps the commit/time of whenever build.rs last
    // ran, so two different images print the same header. Rerun on a new
    // commit (HEAD or the branch ref moves), on staging (index), and on any
    // source edit, so the time and `-dirty` flag stay truthful.
    println!("cargo:rerun-if-changed=src");
    for git_path in ["HEAD", "index"] {
        if let Some(path) = git_output(&["rev-parse", "--git-path", git_path]) {
            println!("cargo:rerun-if-changed={}", git_abs(&path).display());
        }
    }
    if let Some(path) = git_output(&["symbolic-ref", "-q", "HEAD"])
        .and_then(|head_ref| git_output(&["rev-parse", "--git-path", &head_ref]))
    {
        println!("cargo:rerun-if-changed={}", git_abs(&path).display());
    }

    let mut commit =
        git_output(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    if git_output(&["status", "--porcelain", "--untracked-files=no"]).is_some() {
        commit.push_str("-dirty");
    }
    let repo = git_output(&["config", "--get", "remote.origin.url"])
        .unwrap_or_else(|| "unknown".to_owned());
    let build_time = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=OT_GIT_COMMIT={commit}");
    println!("cargo:rustc-env=OT_GIT_REPO={repo}");
    println!("cargo:rustc-env=OT_BUILD_TIME={build_time}");
}

/// `git rev-parse --git-path` answers relative to the crate directory.
fn git_abs(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn git_output(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}
