// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `cargo xtask release-plan` and `cargo xtask release`: every board's
//! release images from its manifest (`[release]` and its
//! `[[release.variant]]`s), each built generic and with each defaults file
//! asked for (`-spain`), collected under one folder with SHA256SUMS. The
//! same command runs on a laptop and in CI (inside `nix develop`).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::board::{self, BoardManifest};
use crate::build::{self, BuildRequest, ImageRequest};

/// One image of the plan: a board, maybe a variant, and its features.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedImage {
    /// Board manifest name.
    pub board: String,
    /// Variant suffix, `None` for the main image.
    pub variant: Option<String>,
    /// Cargo features of this image.
    pub features: Vec<String>,
    /// The board's aliases: the image is copied under each one too.
    pub aliases: Vec<String>,
}

impl PlannedImage {
    /// `<board>` or `<board>-<variant>`.
    pub fn name(&self) -> String {
        self.name_for(&self.board)
    }

    /// The image's names: [`Self::name`], then the same under each alias
    /// (`<alias>[-<variant>]`).
    pub fn names(&self) -> Vec<String> {
        core::iter::once(&self.board)
            .chain(&self.aliases)
            .map(|board| self.name_for(board))
            .collect()
    }

    fn name_for(&self, board: &str) -> String {
        match &self.variant {
            Some(suffix) => format!("{board}-{suffix}"),
            None => board.to_owned(),
        }
    }
}

/// The images of `boards` (all with a `[release]` when `None`).
pub fn plan(boards: Option<&[String]>) -> Result<Vec<PlannedImage>, String> {
    let manifests = match boards {
        Some(names) => names
            .iter()
            .map(|name| board::by_name(name))
            .collect::<Result<Vec<_>, _>>()?,
        None => board::load_all()?
            .into_iter()
            .filter(|board| !board.release.skip)
            .collect(),
    };
    Ok(manifests.iter().flat_map(images_of).collect())
}

/// The boards of the plan as a JSON list for a CI matrix, one job per
/// board: `[{"board":"heltec-v3","mcu":"esp32s3"},…]`.
pub fn matrix(boards: Option<&[String]>) -> Result<String, String> {
    let mut names: Vec<String> = plan(boards)?.into_iter().map(|image| image.board).collect();
    names.dedup();
    let entries = names
        .iter()
        .map(|name| {
            let mcu = board::by_name(name)?.mcu;
            Ok(format!(r#"{{"board":"{name}","mcu":"{mcu}"}}"#))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(format!("[{}]", entries.join(",")))
}

fn images_of(board: &BoardManifest) -> Vec<PlannedImage> {
    let main = PlannedImage {
        board: board.name.clone(),
        variant: None,
        features: board.release.features.clone(),
        aliases: board.aliases.clone(),
    };
    let variants = board.release.variants.iter().map(|variant| {
        let mut features = board.release.features.clone();
        features.retain(|feature| !variant.without.contains(feature));
        features.extend(variant.features.iter().cloned());
        PlannedImage {
            board: board.name.clone(),
            variant: Some(variant.suffix.clone()),
            features,
            aliases: board.aliases.clone(),
        }
    });
    core::iter::once(main).chain(variants).collect()
}

/// A release run.
pub struct ReleaseRequest {
    /// Boards to build; all release boards when `None`.
    pub boards: Option<Vec<String>>,
    /// Defaults files besides the generic build (`spain` gives `-spain`).
    pub defaults: Vec<String>,
    /// Folder for the images and SHA256SUMS.
    pub out: PathBuf,
    /// Print the plan only.
    pub dry_run: bool,
}

/// Builds the plan generic and with each defaults file; a failed image is
/// reported at the end and does not stop the others (as the Nexus draft
/// release). Refuses a dirty tree: images come from clean commits only.
pub fn release(request: ReleaseRequest) -> Result<(), String> {
    let version = version()?;
    let images = plan(request.boards.as_deref())?;
    let flavours: Vec<Option<&str>> = core::iter::once(None)
        .chain(request.defaults.iter().map(|name| Some(name.as_str())))
        .collect();
    for name in &request.defaults {
        build::defaults_file(name)?;
    }
    println!(
        "release {version}: {} images x {} flavours -> {}",
        images.len(),
        flavours.len(),
        request.out.display()
    );
    if request.dry_run {
        for image in &images {
            for flavour in &flavours {
                let mut stems = image_stems(image, *flavour, &version).into_iter();
                println!(
                    "  {}  [{}]",
                    stems.next().unwrap_or_default(),
                    image.features.join(",")
                );
                for alias in stems {
                    println!("    also as {alias}");
                }
            }
        }
        return Ok(());
    }
    if version.ends_with("-dirty") {
        return Err(
            "the tree has uncommitted changes; commit first (images come from clean commits)"
                .to_owned(),
        );
    }
    std::fs::create_dir_all(&request.out)
        .map_err(|error| format!("create {}: {error}", request.out.display()))?;

    let mut failed = Vec::new();
    for image in &images {
        for flavour in &flavours {
            let stems = image_stems(image, *flavour, &version);
            let stem = stems[0].clone();
            println!("\n=== {stem}");
            if let Err(error) = build_one(image, *flavour, &stems, &request.out) {
                eprintln!("!!! {stem}: {error}");
                failed.push(stem);
            }
        }
    }
    write_checksums(&request.out)?;
    if failed.is_empty() {
        println!("\nall images built: {}", request.out.display());
        Ok(())
    } else {
        Err(format!(
            "{} image(s) failed: {}",
            failed.len(),
            failed.join(", ")
        ))
    }
}

/// `oximesh-<board>[-<variant>][-<defaults>]-<version>`, first under the
/// board's name, then under each alias.
fn image_stems(image: &PlannedImage, flavour: Option<&str>, version: &str) -> Vec<String> {
    image
        .names()
        .iter()
        .map(|name| match flavour {
            Some(defaults) => format!("oximesh-{name}-{defaults}-{version}"),
            None => format!("oximesh-{name}-{version}"),
        })
        .collect()
}

/// Builds one image and copies it out under each of `stems`.
fn build_one(
    image: &PlannedImage,
    flavour: Option<&str>,
    stems: &[String],
    out: &Path,
) -> Result<(), String> {
    build::build(BuildRequest {
        board: image.board.clone(),
        features: image.features.clone(),
        release: true,
        nexus_channel_1: None,
        nexus_channel_2: None,
        defaults: flavour.map(str::to_owned),
        dry_run: false,
    })?;
    let board = board::by_name(&image.board)?;
    if board.mcu == "esp32s3" {
        build::image(ImageRequest {
            board: image.board.clone(),
            release: true,
            dry_run: false,
        })?;
    }
    let dir = build::artifact_dir(&board, true);
    let mut copied = 0;
    for (file, suffix) in [
        ("firmware-app.bin", "-app.bin"),
        ("firmware-factory.bin", "-factory.bin"),
        ("firmware.uf2", ".uf2"),
        ("firmware.zip", ".zip"),
    ] {
        let source = dir.join(file);
        if !source.is_file() {
            continue;
        }
        for stem in stems {
            let target = out.join(format!("{stem}{suffix}"));
            std::fs::copy(&source, &target)
                .map_err(|error| format!("copy {}: {error}", source.display()))?;
            println!("  {}", target.display());
        }
        copied += 1;
    }
    if copied == 0 {
        return Err(format!("no images in {}", dir.display()));
    }
    Ok(())
}

/// `git describe --always --dirty`, as `build-oximesh.sh` names images.
fn version() -> Result<String, String> {
    let output = Command::new("git")
        .args(["describe", "--always", "--dirty"])
        .output()
        .map_err(|error| format!("git describe: {error}"))?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || version.is_empty() {
        return Err("git describe failed".to_owned());
    }
    Ok(version)
}

/// `SHA256SUMS` of everything in `out` (`sha256sum` format).
fn write_checksums(out: &Path) -> Result<(), String> {
    let mut names: Vec<String> = std::fs::read_dir(out)
        .map_err(|error| format!("read {}: {error}", out.display()))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name != "SHA256SUMS")
        .collect();
    names.sort();
    if names.is_empty() {
        return Ok(());
    }
    let output = Command::new("sha256sum")
        .args(&names)
        .current_dir(out)
        .output()
        .map_err(|error| format!("sha256sum: {error}"))?;
    if !output.status.success() {
        return Err("sha256sum failed".to_owned());
    }
    std::fs::write(out.join("SHA256SUMS"), output.stdout)
        .map_err(|error| format!("write SHA256SUMS: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_release_board_plans_its_main_image_and_variants() {
        let images = plan(None).unwrap();
        let names: Vec<String> = images.iter().map(PlannedImage::name).collect();
        assert!(names.contains(&"heltec-v3".to_owned()));
        assert!(names.contains(&"seeed-mesh-tracker-x1-oxicore".to_owned()));
        let variant = images
            .iter()
            .find(|image| image.name() == "seeed-mesh-tracker-x1-oxicore-rnode-all")
            .unwrap();
        for feature in ["ble-s140", "meshcore-app", "mcapp-full", "persona-rnode"] {
            assert!(variant.features.contains(&feature.to_owned()), "{feature}");
        }
        let image = &images[0];
        assert_eq!(
            image_stems(image, Some("spain"), "abc1234")[0],
            format!("oximesh-{}-spain-abc1234", image.name())
        );
    }

    #[test]
    fn the_ci_matrix_has_one_entry_per_board() {
        let boards = ["seeed-mesh-tracker-x1".to_owned(), "heltec-v3".to_owned()];
        assert_eq!(
            matrix(Some(&boards)).unwrap(),
            r#"[{"board":"seeed-mesh-tracker-x1","mcu":"nrf52840"},{"board":"heltec-v3","mcu":"esp32s3"}]"#
        );
        let all = matrix(None).unwrap();
        assert_eq!(
            all.matches("\"board\"").count(),
            board::load_all().unwrap().len()
        );
    }

    #[test]
    fn an_alias_names_every_image_of_its_board_too() {
        let image = PlannedImage {
            board: "cutretech-esp32s3-lr2021".to_owned(),
            variant: Some("oxicore".to_owned()),
            features: Vec::new(),
            aliases: vec!["derpywatt-s3".to_owned()],
        };
        assert_eq!(
            image_stems(&image, None, "abc1234"),
            [
                "oximesh-cutretech-esp32s3-lr2021-oxicore-abc1234",
                "oximesh-derpywatt-s3-oxicore-abc1234",
            ]
        );
        assert_eq!(
            image_stems(&image, Some("spain"), "abc1234")[1],
            "oximesh-derpywatt-s3-oxicore-spain-abc1234"
        );
    }

    #[test]
    fn a_board_is_planned_by_its_alias() {
        let images = plan(Some(&["derpywatt-s3".to_owned()])).unwrap();
        assert_eq!(images[0].board, "cutretech-esp32s3-lr2021");
        assert_eq!(images[0].names()[1], "derpywatt-s3");
    }
}
