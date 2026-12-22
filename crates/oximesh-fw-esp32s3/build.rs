// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Board code from the manifest (`boards/codegen.rs`) and the Git revision
//! for the About screen.

use std::path::PathBuf;
use std::process::Command;

#[path = "../../boards/codegen.rs"]
mod codegen;

fn main() {
    println!("cargo:rerun-if-env-changed=OT_BOARD");
    println!("cargo:rerun-if-env-changed=OT_BOARD_NAME");

    // Before the target check: host builds check the board cfgs too.
    let boards = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../boards");
    codegen::declare_cfgs(&boards, codegen::Family::Esp);

    let target = std::env::var("TARGET").unwrap_or_default();
    if target.starts_with("xtensa-esp32") {
        let board = std::env::var("OT_BOARD")
            .or_else(|_| std::env::var("OT_BOARD_NAME"))
            .unwrap_or_else(|_| "heltec-v3".to_owned());
        println!("cargo:rustc-env=OT_BOARD_NAME={board}");
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("set by Cargo"));
        codegen::generate(&boards, codegen::Family::Esp, &board, &out);
    }

    // Rerun on a new commit (HEAD or the branch ref moves), on staging
    // (index) and on any source edit, so the banner's commit, time and
    // `-dirty` flag describe the image that was actually built.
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
    let build_time = command_output("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .unwrap_or_else(|| "unknown".to_owned());

    println!("cargo:rustc-env=OT_GIT_COMMIT={commit}");
    println!("cargo:rustc-env=OT_GIT_REPO={repo}");
    println!("cargo:rustc-env=OT_BUILD_TIME={build_time}");
    // The app descriptor's date and time fields (`WIFIOTA` shows them).
    let (date, time) = build_time.split_once('T').unwrap_or(("unknown", "unknown"));
    println!("cargo:rustc-env=OT_APP_DATE={date}");
    println!("cargo:rustc-env=OT_APP_TIME={}", time.trim_end_matches('Z'));
}

/// `git rev-parse --git-path` answers relative to the crate directory.
fn git_abs(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn git_output(args: &[&str]) -> Option<String> {
    command_output("git", args)
}

/// Trimmed stdout of a successful command run in the crate directory.
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    Command::new(program)
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}
