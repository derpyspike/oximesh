// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Generate the Meshtastic Rust types from the pinned oracle checkout.
//!
//! The generated file is committed so firmware builds do not need `protoc`.
//! Run this task whenever the oracle tag changes or a generation config
//! changes:
//!
//! ```sh
//! nix shell nixpkgs#protobuf -c cargo xtask proto
//! ```
//!
//! The input is the oracle's `protobufs/` submodule. The `.options` files are
//! nanopb sizing hints; the parser below turns the subset used by the firmware
//! into `micropb-gen` configurations. Fields without an explicit hint get the
//! conservative defaults at the top of this file.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use micropb_gen::config::IntSize;
use micropb_gen::{Config, Generator};

/// Default byte capacity for strings and byte fields.
///
/// The oracle's `.options` files override every field that needs more. Keeping
/// a small default makes an omitted hint visibly wrong instead of silently
/// allocating a large buffer on nRF52.
const DEFAULT_MAX_BYTES: u32 = 32;

/// Default element capacity for repeated fields.
const DEFAULT_MAX_LEN: u32 = 16;

/// Generates `crates/oximesh-proto/src/generated/meshtastic.rs`.
pub fn generate() -> Result<(), Box<dyn Error>> {
    let protobufs = with_nexus_fields(&oracle_protobufs_dir()?)?;
    let proto_dir = protobufs.join("meshtastic");
    let output = PathBuf::from("crates/oximesh-proto/src/generated/meshtastic.rs");

    let mut protos = proto_files(&proto_dir)?;
    protos.sort();

    if protos.is_empty() {
        return Err(format!(
            "no .proto files found under {}; initialise the oracle protobufs submodule",
            proto_dir.display()
        )
        .into());
    }

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut generator = Generator::new();
    generator.suffixed_package_names(false);
    generator.use_container_heapless();
    generator.add_protoc_arg(format!("-I{}", protobufs.display()));

    // Conservative defaults first; explicit options below override them.
    generator.configure(
        ".",
        Config::new()
            .max_bytes(DEFAULT_MAX_BYTES)
            .max_len(DEFAULT_MAX_LEN),
    );

    apply_capacity_overrides(&mut generator);
    apply_nanopb_options(&mut generator, &proto_dir)?;
    skip_unused(&mut generator);

    // DeviceMetadata.firmware_version keeps the oracle's max_size 18: C++
    // decodes it with nanopb (remote get_device_metadata), and a longer string
    // fails there. `FIRMWARE_VERSION` is sized for it (2.8.3-Oxi_<hash>).

    generator.compile_protos(&protos, &output)?;

    outline_codecs(&output)?;
    gate_key_verification(&output)?;
    prepend_generated_header(&output)?;

    println!(
        "generated {} from {} protobuf files",
        output.display(),
        protos.len()
    );

    Ok(())
}

/// The Nexus `MeshPacket` fields its generated C header has but the
/// pinned `.proto` files do not: JenCore metadata for the phone (C++
/// `jen_core_meta`, never on air). The oracle tree is copied and patched,
/// never changed.
const NEXUS_MESH_PACKET_FIELDS: &str = "
  // Nexus (since 2.8.0, which dropped them upstream): the receiver's
  // frequency error in Hz and the raw LoRa header coding rate (1-7; 4/5 is
  // 1), phone only.
  float rx_frequency_error = 63;
  uint32 rx_coding_rate = 64;
  // Nexus: JenCore metadata for packets bridged from MeshCore (phone only).
  uint32 jc_flags = 65;
  uint32 jc_relay_node = 66;
  bytes jc_path = 67;
  // Nexus 2.8.301: SF (low nibble) and TIER (high nibble) a LoRa packet was
  // received on, phone only; 0 = not received over LoRa.
  uint32 rx_sf_tier = 68;
";

fn with_nexus_fields(oracle: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let copy = std::env::temp_dir().join("oximesh-protobufs");
    let _ = fs::remove_dir_all(&copy);
    fs::create_dir_all(copy.join("meshtastic"))?;
    for dir in ["", "meshtastic"] {
        for entry in fs::read_dir(oracle.join(dir))? {
            let path = entry?.path();
            if path.is_file() {
                fs::copy(
                    &path,
                    copy.join(dir).join(path.file_name().unwrap_or_default()),
                )?;
            }
        }
    }
    let mesh = copy.join("meshtastic/mesh.proto");
    let text = fs::read_to_string(&mesh)?;
    let start = text
        .find("\nmessage MeshPacket {")
        .ok_or("mesh.proto has no MeshPacket")?;
    // The message's closing brace: the first line that is just "}".
    let end = start
        + text[start..]
            .find("\n}\n")
            .ok_or("MeshPacket is not closed")?;
    let patched = [&text[..end], NEXUS_MESH_PACKET_FIELDS, &text[end..]].concat();
    fs::write(&mesh, patched)?;
    Ok(copy)
}

fn oracle_protobufs_dir() -> Result<PathBuf, Box<dyn Error>> {
    let path = match std::env::var_os("OT_PROTOBUFS") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from("../nexus-firmware-v2.8.202/protobufs"),
    };

    if !path.is_dir() {
        return Err(format!(
            "protobuf directory not found at {}; set OT_PROTOBUFS or create the oracle checkout",
            path.display()
        )
        .into());
    }

    Ok(path)
}

fn proto_files(dir: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut files = Vec::new();

    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "proto")
        {
            files.push(path);
        }
    }

    Ok(files)
}

/// Oneof variants no OxiMesh code builds or reads, and that are never stored
/// and sent back, so nothing round-trips through them. Skipped, a received
/// one decodes as "no variant", which every handler already treats like an
/// unhandled one (admin: the same `BadRequest` NAK; telemetry: ignored), so
/// replies and stored state stay the same; the flash for their code goes.
/// Before adding one: grep that the variant is unused, and check the `None`
/// path of each handler.
const SKIPPED_UNUSED: &[&str] = &[
    // Admin requests OxiMesh does not implement (NAKed as BadRequest).
    ".meshtastic.AdminMessage.reboot_ota_seconds",
    ".meshtastic.AdminMessage.send_input_event",
    ".meshtastic.AdminMessage.set_scale",
    ".meshtastic.AdminMessage.sensor_config",
    ".meshtastic.AdminMessage.lockdown_auth",
    // Telemetry kinds OxiMesh neither sends nor stores (only device,
    // environment, power and local stats are).
    ".meshtastic.Telemetry.air_quality_metrics",
    ".meshtastic.Telemetry.health_metrics",
    ".meshtastic.Telemetry.host_metrics",
    ".meshtastic.Telemetry.traffic_management_stats",
    ".meshtastic.Telemetry.soil_water_metrics",
    // Phone messages OxiMesh never sends (`fileInfo` goes out in images with
    // XModem).
    ".meshtastic.FromRadio.rebooted",
    ".meshtastic.FromRadio.lockdown_status",
];

fn skip_unused(generator: &mut Generator) {
    for path in SKIPPED_UNUSED {
        generator.configure(path, Config::new().skip(true));
    }
}

/// Applies sizing for nanopb options that use a field-name wildcard.
///
/// `micropb-gen` configures types and fields by path, not by field name, so
/// the few wildcard options in `mesh.options` are expanded here to the
/// messages that use them.
fn apply_capacity_overrides(generator: &mut Generator) {
    for path in [".meshtastic.User.macaddr", ".meshtastic.UserLite.macaddr"] {
        generator.configure(path, Config::new().max_bytes(6));
    }

    generator.configure(".meshtastic.User.id", Config::new().max_bytes(16));

    // C++ `jc_flags`/`jc_relay_node` are uint16, `jc_path` 20 bytes (24
    // before Nexus 2.8.301, which gave 4 to `rx_sf_tier`) and `rx_sf_tier`
    // uint8.
    generator.configure(
        ".meshtastic.MeshPacket.jc_flags",
        Config::new().int_size(IntSize::S16),
    );
    generator.configure(
        ".meshtastic.MeshPacket.jc_relay_node",
        Config::new().int_size(IntSize::S16),
    );
    generator.configure(
        ".meshtastic.MeshPacket.jc_path",
        Config::new().max_bytes(20),
    );
    generator.configure(
        ".meshtastic.MeshPacket.rx_sf_tier",
        Config::new().int_size(IntSize::S8),
    );
    // C++ `rx_coding_rate` is uint8.
    generator.configure(
        ".meshtastic.MeshPacket.rx_coding_rate",
        Config::new().int_size(IntSize::S8),
    );

    // The NodeDatabase repeated fields use nanopb callback vectors, so they
    // have no `max_count` entry in deviceonly.options. The C++ limits come
    // from mesh-pb-constants.h:
    //
    // - MAX_NUM_NODES = 120 on nRF52840 and generic ESP32 (small builds use
    //   50 or 10, but the on-flash file may come from a larger build);
    // - MAX_SATELLITE_NODES = 40 on nRF52840 and ESP32-S3 without PSRAM, 250
    //   on PSRAM boards.
    //
    // OxiMesh streams the file from the live table (`state::LiveNodes`), so
    // these generated Vec sizes no longer cap the save: each board's
    // `[satellites]` in board.toml sets its C++ caps.
    for path in [
        ".meshtastic.NodeDatabase.nodes",
        ".meshtastic.NodeDatabase_Legacy.nodes",
    ] {
        generator.configure(path, Config::new().max_len(120));
    }

    for path in [
        ".meshtastic.NodeDatabase.positions",
        ".meshtastic.NodeDatabase.telemetry",
        ".meshtastic.NodeDatabase.status",
        ".meshtastic.NodeDatabase.environment",
    ] {
        generator.configure(path, Config::new().max_len(40));
    }
}

/// Nanopb option names are relative to the message that owns the field.
///
/// `Config.DeviceConfig` is written as `DeviceConfig` in `config.options`, and
/// `ModuleConfig.MQTTConfig` as `MQTTConfig` in `module_config.options`.
/// `micropb-gen` needs the full nesting path, so the first segment is expanded
/// here.
fn expand_option_path(path: &str) -> Option<String> {
    // Children of Config, written without the `Config.` prefix by nanopb.
    const CONFIG_CHILDREN: &[&str] = &[
        "BluetoothConfig",
        "DeviceConfig",
        "DisplayConfig",
        "LoRaConfig",
        "NetworkConfig",
        "PositionConfig",
        "PowerConfig",
        "SecurityConfig",
    ];

    // Children of ModuleConfig, written without the `ModuleConfig.` prefix.
    const MODULE_CONFIG_CHILDREN: &[&str] = &[
        "AmbientLightingConfig",
        "AudioConfig",
        "CannedMessageConfig",
        "DetectionSensorConfig",
        "ExternalNotificationConfig",
        "MQTTConfig",
        "MeshBeaconConfig",
        "NeighborInfoConfig",
        "PaxcounterConfig",
        "RangeTestConfig",
        "RemoteHardwareConfig",
        "SerialConfig",
        "StatusMessageConfig",
        "StoreForwardConfig",
        "TAKConfig",
        "TelemetryConfig",
        "TrafficManagementConfig",
    ];

    // These options refer to fields of an embedded message type (for example
    // `ChannelSettings`), not to a nested message. The embedded type already
    // has its own sizing from channel.options, so applying the path again only
    // produces a generator warning.
    const FIELD_REFERENCES: &[&str] = &[
        "MeshBeacon.offer_channel.name",
        "MeshBeacon.offer_channel.psk",
        "MeshBeaconConfig.broadcast_offer_channel.name",
        "MeshBeaconConfig.broadcast_offer_channel.psk",
    ];

    // Options left over from older protobuf revisions. Keeping them out of the
    // generator keeps regeneration output clean.
    const OBSOLETE: &[&str] = &[
        "MyNodeInfo.air_period_rx",
        "MyNodeInfo.air_period_tx",
        "MyNodeInfo.firmware_version",
        "DetectionSensorConfig.detection_trigger_type",
    ];

    if FIELD_REFERENCES.contains(&path) || OBSOLETE.contains(&path) {
        return None;
    }

    let first = path.split('.').next()?;
    if CONFIG_CHILDREN.contains(&first) {
        Some(format!("Config.{path}"))
    } else if MODULE_CONFIG_CHILDREN.contains(&first) {
        Some(format!("ModuleConfig.{path}"))
    } else {
        Some(path.to_owned())
    }
}

/// Reads every `*.options` file and applies the sizes it declares.
fn apply_nanopb_options(generator: &mut Generator, proto_dir: &Path) -> Result<(), Box<dyn Error>> {
    let mut option_files: Vec<PathBuf> = fs::read_dir(proto_dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "options")
        })
        .collect();
    option_files.sort();

    for file in option_files {
        let text = fs::read_to_string(&file)?;

        for (line_number, raw_line) in text.lines().enumerate() {
            // Nanopb options use `#` for comments; none of the values in this
            // repository contain a literal `#`.
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }

            let mut tokens = line.split_whitespace();
            let Some(pattern) = tokens.next() else {
                continue;
            };
            let Some(path) = pattern.strip_prefix('*') else {
                return Err(format!(
                    "{}:{}: unsupported option pattern {pattern}",
                    file.display(),
                    line_number + 1
                )
                .into());
            };

            // Wildcard field names are handled by `apply_wildcard_defaults`.
            if !path.contains('.') {
                continue;
            }

            let Some(path) = expand_option_path(path) else {
                continue;
            };

            let mut config = Config::new();
            let mut configured = false;

            for token in tokens {
                let Some((key, value)) = token.split_once(':') else {
                    continue;
                };

                match key {
                    "max_size" => {
                        config = config.max_bytes(parse_u32(value, &file, line_number)?);
                        configured = true;
                    }
                    "max_count" => {
                        config = config.max_len(parse_u32(value, &file, line_number)?);
                        configured = true;
                    }
                    "int_size" => {
                        config = config.int_size(parse_int_size(value, &file, line_number)?);
                        configured = true;
                    }
                    // `fixed_length`, `fixed_count`, `anonymous_oneof` and
                    // `max_length` are nanopb representation hints. The wire
                    // format does not change, so they are handled later when
                    // the corresponding feature is implemented.
                    _ => {}
                }
            }

            if configured {
                generator.configure(&format!(".meshtastic.{path}"), config);
            }
        }
    }

    Ok(())
}

fn parse_u32(value: &str, file: &Path, line: usize) -> Result<u32, Box<dyn Error>> {
    value.parse::<u32>().map_err(|error| {
        format!(
            "{}:{}: invalid size {value:?}: {error}",
            file.display(),
            line + 1
        )
        .into()
    })
}

fn parse_int_size(value: &str, file: &Path, line: usize) -> Result<IntSize, Box<dyn Error>> {
    match value {
        "8" => Ok(IntSize::S8),
        "16" => Ok(IntSize::S16),
        "32" => Ok(IntSize::S32),
        "64" => Ok(IntSize::S64),
        _ => Err(format!(
            "{}:{}: unsupported int_size {value:?}",
            file.display(),
            line + 1
        )
        .into()),
    }
}

/// Marks every message's `encode` and `decode` `#[inline(never)]`.
///
/// Without it LLVM inlines a sub-message's codec into every parent that
/// holds it: LoRaConfig's decoder sat in both `Config` (admin) and
/// `LocalConfig` (storage), every module config's in both `ModuleConfig`
/// and `LocalModuleConfig`. One copy each: 10.7 KB on the X1 (2026-12-11);
/// the extra call per message costs nothing measurable.
fn outline_codecs(path: &Path) -> Result<(), Box<dyn Error>> {
    let body = fs::read_to_string(path)?;
    let mut out = String::with_capacity(body.len() + 64 * 1024);
    // After an `impl` header, the next `fn decode<` / `fn encode<` line.
    let mut pending: Option<&str> = None;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(name) = trimmed
            .strip_prefix("impl ::micropb::MessageDecode for ")
            .and_then(|rest| rest.strip_suffix(" {\n"))
        {
            let indent = &line[..line.len() - trimmed.len()];
            out.push_str(&codec_impl(indent, name));
            pending = Some("fn decode<");
        } else if trimmed.starts_with("impl ::micropb::MessageEncode for ") {
            pending = Some("fn encode<");
        } else if let Some(function) = pending {
            if trimmed.starts_with(function) {
                let indent = &line[..line.len() - trimmed.len()];
                out.push_str(indent);
                out.push_str("#[inline(never)]\n");
                pending = None;
            }
        }
        out.push_str(line);
    }
    fs::write(path, out)?;
    Ok(())
}

/// Puts the key verification notices of `ClientNotification` behind the
/// `key-verification` feature: only some images have the module, and the
/// codec costs flash in all.
fn gate_key_verification(path: &Path) -> Result<(), Box<dyn Error>> {
    const VARIANT: &str = "ClientNotification_::PayloadVariant::KeyVerification";
    let body = fs::read_to_string(path)?;
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut out = String::with_capacity(body.len() + 1024);
    let mut gates = 0;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let next = |from: usize, to: usize| lines[index..].iter().skip(from).take(to);
        let variant = ["KeyVerificationNumber", "KeyVerificationFinal"]
            .iter()
            .any(|name| trimmed.starts_with(name))
            && trimmed.contains("(super::");
        let encode_arm =
            trimmed.starts_with(VARIANT) && next(1, 1).any(|line| line.trim() == "val_ref,");
        let decode_arm =
            trimmed.ends_with("u32 => {\n") && next(1, 6).any(|line| line.contains(VARIANT));
        if variant || encode_arm || decode_arm {
            out.push_str(&line[..line.len() - trimmed.len()]);
            out.push_str("#[cfg(feature = \"key-verification\")]\n");
            gates += 1;
        }
        out.push_str(line);
    }
    // Three notices: a variant, a decoder, an encoder and a size each.
    if gates != 12 {
        return Err(format!("{gates} key verification gates, not 12").into());
    }
    fs::write(path, out)?;
    Ok(())
}

/// `oximesh_proto::Codec` for one message: its codec compiled once, in
/// oximesh-proto, whichever crate calls it.
fn codec_impl(indent: &str, name: &str) -> String {
    [
        format!("impl crate::Codec for {name} {{"),
        "    #[inline(never)]".to_owned(),
        "    fn decode_slice(".to_owned(),
        "        &mut self,".to_owned(),
        "        bytes: &[u8],".to_owned(),
        "    ) -> Result<(), ::micropb::DecodeError<::core::convert::Infallible>> {".to_owned(),
        "        ::micropb::MessageDecode::decode_from_bytes(self, bytes)".to_owned(),
        "    }".to_owned(),
        "    #[inline(never)]".to_owned(),
        "    fn encode_buf(".to_owned(),
        "        &self,".to_owned(),
        "        encoder: &mut ::micropb::PbEncoder<crate::BufWriter<'_>>,".to_owned(),
        "    ) -> Result<(), ()> {".to_owned(),
        "        ::micropb::MessageEncode::encode(self, encoder)".to_owned(),
        "    }".to_owned(),
        "}".to_owned(),
    ]
    .iter()
    .map(|line| format!("{indent}{line}\n"))
    .collect()
}

fn prepend_generated_header(path: &Path) -> Result<(), Box<dyn Error>> {
    let body = fs::read_to_string(path)?;
    // The output carries the Meshtastic protobufs' text (GPL-3.0, no "or
    // later" notice), so it is licensed as they are, not as OxiMesh.
    let header = concat!(
        "// SPDX-License-Identifier: GPL-3.0-only\n",
        "// Generated from the Meshtastic protobufs (GPL-3.0, as the pinned Nexus\n",
        "// v2.8.202 oracle carries them), so their licence, not OxiMesh's, applies.\n",
        "// @generated by `cargo xtask proto` from the pinned Nexus v2.8.202 oracle.\n",
        "// Do not edit by hand. Change the .proto input or xtask/src/proto.rs.\n\n"
    );

    fs::write(path, format!("{header}{body}"))?;
    Ok(())
}
