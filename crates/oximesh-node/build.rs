// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The commit, and a release's version number, for the firmware version
//! (`FIRMWARE_VERSION`, `MESHCORE_VERSION`).

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // A new commit: HEAD or the branch it points at moves.
    if let Some(path) = git(&["rev-parse", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={}", abs(&path).display());
    }
    if let Some(path) = git(&["symbolic-ref", "-q", "HEAD"])
        .and_then(|head_ref| git(&["rev-parse", "--git-path", &head_ref]))
    {
        println!("cargo:rerun-if-changed={}", abs(&path).display());
    }
    // Seven characters, as C++ (`bin/readprops.py`): `2.8.3-Oxi_` plus the
    // hash is 17, the most `DeviceMetadata.firmware_version` (nanopb
    // max_size 18, with the NUL) holds. No `-dirty` there either, as C++.
    let hash: String = git(&["rev-parse", "--short=7", "HEAD"])
        .unwrap_or_else(|| "unknown".to_owned())
        .chars()
        .take(7)
        .collect();
    println!("cargo:rustc-env=OT_GIT_HASH={hash}");
    // The build number of `ota_update`: the commit time, so a later commit
    // is a higher build whoever builds it.
    // Without git (a source tarball) `SOURCE_DATE_EPOCH` stands in (review
    // M-07.4, Jenny 2026-12-22); 0 only when neither is there.
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let build = git(&["log", "-1", "--format=%ct"])
        .or_else(|| std::env::var("SOURCE_DATE_EPOCH").ok())
        .unwrap_or_default();
    let build: u32 = build.trim().parse().unwrap_or(0);
    println!("cargo:rustc-env=OT_BUILD_NUMBER={build}");
    // A release names itself by its version number instead: the release
    // workflow sets `OXIMESH_VERSION` to the tag (`v0.2.0` or `0.2.0`).
    master_keys_parse();
    println!("cargo:rerun-if-env-changed=OXIMESH_VERSION");
    let version = std::env::var("OXIMESH_VERSION").unwrap_or_default();
    let version = version.trim().trim_start_matches('v');
    let id = if version.is_empty() {
        hash.as_str()
    } else {
        version
    };
    // Seven characters at most, as the commit (see above).
    assert!(
        id.len() <= 7 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'),
        "OXIMESH_VERSION `{id}`: at most 7 characters after the `v`, digits, letters and dots"
    );
    println!("cargo:rustc-env=OT_VERSION_ID={id}");

    hardcoded_defaults::generate();
}

/// The build's hardcoded defaults (`OXIMESH_DEFAULTS`, a TOML file), the
/// counterpart of upstream's `userPrefs.jsonc` `USERPREFS_*` defines:
/// values written over the C++ defaults of a fresh node. Every section and
/// key is checked here, so a typo stops the build instead of being ignored.
mod hardcoded_defaults {
    use std::fmt::Write as _;
    use std::path::PathBuf;

    use toml::{Table, Value};

    /// Section -> its keys and their kinds.
    const SCHEMA: &[(&str, &[(&str, Kind)])] = &[
        (
            "device",
            &[
                ("role", Kind::Enum("DeviceConfig_::Role")),
                ("node_info_broadcast_secs", Kind::U32),
            ],
        ),
        (
            "lora",
            &[
                ("region", Kind::Enum("LoRaConfig_::RegionCode")),
                ("use_preset", Kind::Bool),
                ("modem_preset", Kind::Enum("LoRaConfig_::ModemPreset")),
                ("bandwidth", Kind::U32),
                ("spread_factor", Kind::U32),
                ("coding_rate", Kind::U32),
                ("override_frequency", Kind::F32),
                ("frequency_offset", Kind::F32),
                ("channel_num", Kind::U32),
                ("hop_limit", Kind::U32),
                ("tx_power", Kind::I32),
                ("ignore_mqtt", Kind::Bool),
                ("config_ok_to_mqtt", Kind::Bool),
            ],
        ),
        (
            "position",
            &[
                ("position_broadcast_secs", Kind::U32),
                ("position_broadcast_smart_enabled", Kind::Bool),
                ("fixed_position", Kind::Bool),
            ],
        ),
        ("bluetooth", &[("fixed_pin", Kind::U32)]),
        (
            "owner",
            &[("long_name", Kind::Str(39)), ("short_name", Kind::Str(4))],
        ),
        (
            "mqtt",
            &[
                ("enabled", Kind::Bool),
                ("address", Kind::Str(63)),
                ("root", Kind::Str(31)),
                ("map_reporting_enabled", Kind::Bool),
            ],
        ),
        (
            "telemetry",
            &[
                ("device_telemetry_enabled", Kind::Bool),
                ("device_update_interval", Kind::U32),
                ("environment_measurement_enabled", Kind::Bool),
                ("environment_update_interval", Kind::U32),
            ],
        ),
    ];

    /// Keys of each `[[channel]]` (0 first, up to 8).
    const CHANNEL_KEYS: &[(&str, Kind)] = &[
        ("name", Kind::Str(11)),
        ("psk", Kind::Base64),
        ("position_precision", Kind::U32),
        ("uplink_enabled", Kind::Bool),
        ("downlink_enabled", Kind::Bool),
        ("is_muted", Kind::Bool),
    ];

    #[derive(Clone, Copy)]
    enum Kind {
        Bool,
        U32,
        I32,
        F32,
        /// A string of at most this many bytes.
        Str(usize),
        /// A protobuf enum under `Config_::`, written as its proto name
        /// (`EU_868`, `LONG_FAST`, `CLIENT`).
        Enum(&'static str),
        /// A channel key, base64 as the app shows it (`AQ==` is the default).
        Base64,
    }

    pub fn generate() {
        println!("cargo:rerun-if-env-changed=OXIMESH_DEFAULTS");
        let out =
            PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("hardcoded_defaults.rs");
        let (name, table) = match std::env::var("OXIMESH_DEFAULTS") {
            Ok(path) if !path.is_empty() => {
                println!("cargo:rerun-if-changed={path}");
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|error| panic!("OXIMESH_DEFAULTS {path}: {error}"));
                let table: Table = text
                    .parse()
                    .unwrap_or_else(|error| panic!("OXIMESH_DEFAULTS {path}: {error}"));
                let name = PathBuf::from(&path)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("custom")
                    .to_owned();
                (name, table)
            }
            _ => ("none".to_owned(), Table::new()),
        };
        std::fs::write(&out, code(&name, &table)).expect("write hardcoded_defaults.rs");
    }

    fn code(name: &str, table: &Table) -> String {
        let mut config = String::new();
        let mut module = String::new();
        let mut owner = String::new();
        let mut channels = String::new();
        for (section, value) in table {
            if section == "channel" {
                let list = value
                    .as_array()
                    .unwrap_or_else(|| fail("[[channel]] must be an array of tables"));
                if list.len() > 8 {
                    fail("at most 8 [[channel]] entries");
                }
                for (index, channel) in list.iter().enumerate() {
                    channels.push_str(&channel_code(index, channel));
                }
                continue;
            }
            let keys = SCHEMA
                .iter()
                .find(|(known, _)| known == section)
                .map(|(_, keys)| *keys)
                .unwrap_or_else(|| fail(&format!("unknown section [{section}]")));
            let entries = value
                .as_table()
                .unwrap_or_else(|| fail(&format!("[{section}] must be a table")));
            for (key, value) in entries {
                let kind = keys
                    .iter()
                    .find(|(known, _)| known == key)
                    .map(|(_, kind)| *kind)
                    .unwrap_or_else(|| fail(&format!("unknown key {section}.{key}")));
                let literal = literal(&format!("{section}.{key}"), kind, value);
                let line = match (section.as_str(), key.as_str()) {
                    // C++ USERPREFS_FIXED_BLUETOOTH sets the mode too.
                    ("bluetooth", "fixed_pin") => format!(
                        "    if let Some(bluetooth) = config.mut_bluetooth() {{ bluetooth.set_fixed_pin({literal}).set_mode(Config_::BluetoothConfig_::PairingMode::FixedPin); }}\n"
                    ),
                    ("owner", _) => format!("    user.set_{key}({literal});\n"),
                    // The sub-message may not exist yet (a fresh module config
                    // has none): create it, then set the field.
                    _ => format!(
                        "    if config.{section}().is_none() {{ config.set_{section}(Default::default()); }}\n    \
                         if let Some({section}) = config.mut_{section}() {{ {section}.set_{key}({literal}); }}\n"
                    ),
                };
                match section.as_str() {
                    "owner" => owner.push_str(&line),
                    "mqtt" | "telemetry" => module.push_str(&line),
                    _ => config.push_str(&line),
                }
            }
        }
        let mut code = String::new();
        let _ = writeln!(
            code,
            "// Generated by oximesh-node/build.rs from OXIMESH_DEFAULTS.\n\
             /// The hardcoded defaults built in (the file's name, or \"none\").\n\
             pub const NAME: &str = {name:?};\n\
             #[allow(unused_imports)]\n\
             use oximesh_proto::meshtastic::{{Config_, ModuleConfig_}};\n"
        );
        for (function, ty, var, body) in [
            ("apply_config", "LocalConfig", "config", &config),
            (
                "apply_module_config",
                "LocalModuleConfig",
                "config",
                &module,
            ),
            ("apply_owner", "User", "user", &owner),
            ("apply_channels", "ChannelFile", "file", &channels),
        ] {
            let used = if body.is_empty() { "_" } else { "" };
            let _ = writeln!(
                code,
                "/// Writes the build's `{function}` values over the defaults.\n\
                 #[allow(unused_variables)]\n\
                 pub fn {function}({used}{var}: &mut oximesh_proto::meshtastic::{ty}) {{\n{body}}}\n"
            );
        }
        code
    }

    /// One `[[channel]]`: replaces slot `index` (C++ `USERPREFS_CHANNEL_n_*`
    /// over `initDefaultChannel(n)`); unset keys keep the defaults: the
    /// default key, no name, position not shared.
    fn channel_code(index: usize, value: &Value) -> String {
        let table = value
            .as_table()
            .unwrap_or_else(|| fail("each [[channel]] must be a table"));
        let mut settings = String::from(
            "        settings.set_psk(heapless::Vec::from_slice(&[1]).expect(\"PSK fits\"));\n",
        );
        let mut module = String::from("        module.set_position_precision(0);\n");
        for (key, value) in table {
            let kind = CHANNEL_KEYS
                .iter()
                .find(|(known, _)| known == key)
                .map(|(_, kind)| *kind)
                .unwrap_or_else(|| fail(&format!("unknown key channel[{index}].{key}")));
            let literal = literal(&format!("channel[{index}].{key}"), kind, value);
            match key.as_str() {
                "position_precision" | "is_muted" => {
                    module.push_str(&format!("        module.set_{key}({literal});\n"))
                }
                _ => settings.push_str(&format!("        settings.set_{key}({literal});\n")),
            }
        }
        let role = if index == 0 { "Primary" } else { "Secondary" };
        format!(
            "    {{\n\
             \x20       let mut settings = oximesh_proto::meshtastic::ChannelSettings::default();\n\
             {settings}\
             \x20       let mut module = oximesh_proto::meshtastic::ModuleSettings::default();\n\
             {module}\
             \x20       settings.set_module_settings(module);\n\
             \x20       let mut channel = oximesh_proto::meshtastic::Channel::default();\n\
             \x20       channel.set_index({index}).set_settings(settings).set_role(oximesh_proto::meshtastic::Channel_::Role::{role});\n\
             \x20       match file.channels.iter_mut().find(|slot| slot.index == {index}) {{\n\
             \x20           Some(slot) => *slot = channel,\n\
             \x20           None => {{ let _ = file.channels.push(channel); }}\n\
             \x20       }}\n\
             \x20   }}\n"
        )
    }

    fn literal(key: &str, kind: Kind, value: &Value) -> String {
        let wrong = |what: &str| -> ! { fail(&format!("{key} must be {what}")) };
        match kind {
            Kind::Bool => value
                .as_bool()
                .unwrap_or_else(|| wrong("true or false"))
                .to_string(),
            Kind::U32 => {
                let number = value
                    .as_integer()
                    .unwrap_or_else(|| wrong("a whole number"));
                u32::try_from(number)
                    .unwrap_or_else(|_| wrong("0 or more"))
                    .to_string()
            }
            Kind::I32 => {
                let number = value
                    .as_integer()
                    .unwrap_or_else(|| wrong("a whole number"));
                format!(
                    "{}",
                    i32::try_from(number).unwrap_or_else(|_| wrong("in range"))
                )
            }
            Kind::F32 => {
                let number = value
                    .as_float()
                    .or_else(|| value.as_integer().map(|n| n as f64))
                    .unwrap_or_else(|| wrong("a number"));
                format!("{number:?}_f32")
            }
            Kind::Str(max) => {
                let text = value.as_str().unwrap_or_else(|| wrong("a string"));
                if text.len() > max {
                    wrong(&format!("at most {max} bytes"));
                }
                format!("heapless::String::try_from({text:?}).expect(\"fits\")")
            }
            Kind::Enum(path) => {
                let name = value
                    .as_str()
                    .unwrap_or_else(|| wrong("a string such as EU_868"));
                if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    wrong("a protobuf enum name such as EU_868");
                }
                // EU_868 -> Eu868, LONG_FAST -> LongFast: micropb's const names.
                let ident: String = name
                    .split('_')
                    .map(|part| {
                        let mut chars = part.chars();
                        chars.next().map_or_else(String::new, |first| {
                            first.to_ascii_uppercase().to_string()
                                + &chars.as_str().to_ascii_lowercase()
                        })
                    })
                    .collect();
                format!("Config_::{path}::{ident}")
            }
            Kind::Base64 => {
                let text = value.as_str().unwrap_or_else(|| wrong("base64 text"));
                let bytes = base64(text).unwrap_or_else(|| wrong("valid base64"));
                if !matches!(bytes.len(), 0 | 1 | 16 | 32) {
                    wrong("0, 1, 16 or 32 bytes");
                }
                format!("heapless::Vec::from_slice(&{bytes:?}).expect(\"PSK fits\")")
            }
        }
    }

    /// Strict base64 (review M-20.6): a value that is not whole bytes is
    /// refused. Before, `"A"` decoded to no bytes, a PSK meaning "no
    /// encryption", without a word; only `""` means that now.
    fn base64(text: &str) -> Option<Vec<u8>> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let data = text.trim_end_matches('=');
        let padding = text.len() - data.len();
        if padding > 2 || (padding > 0 && !text.len().is_multiple_of(4)) || data.len() % 4 == 1 {
            return None;
        }
        let mut bits = 0u32;
        let mut count = 0;
        let mut out = Vec::new();
        for byte in data.bytes() {
            let value = ALPHABET.iter().position(|&c| c == byte)? as u32;
            bits = (bits << 6) | value;
            count += 6;
            if count >= 8 {
                count -= 8;
                out.push((bits >> count) as u8);
            }
        }
        // Bits left over must be zero, or the text was cut or mistyped.
        (bits & ((1 << count) - 1) == 0).then_some(out)
    }

    fn fail(message: &str) -> ! {
        panic!("OXIMESH_DEFAULTS: {message}");
    }
}

/// Review H-26.1b: a master key the firmware cannot parse used to be left
/// out without a word (`nexus::security::master_keys`). The build now
/// refuses it, naming the variable, never the value. Same formats as
/// `oximesh_nexus::security::parse_master_key`: 64 hex digits, or 32
/// `0x..` bytes (C++ `{0x.., ...}`). Unset or empty: no key in that slot.
fn master_keys_parse() {
    for slot in 1..=4 {
        let name = format!("OXIMESH_NEXUS_MASTER_KEY_{slot}");
        println!("cargo:rerun-if-env-changed={name}");
        let Ok(text) = std::env::var(&name) else {
            continue;
        };
        let text = text.trim();
        if !text.is_empty() && !master_key_ok(text) {
            panic!("{name} is not a 32-byte key (64 hex digits, or 32 0x.. bytes)");
        }
    }
}

fn master_key_ok(text: &str) -> bool {
    let hex_byte = |digits: &str| u8::from_str_radix(digits, 16).is_ok();
    if text.contains("0x") || text.contains("0X") {
        let items: Vec<&str> = text
            .trim_start_matches('{')
            .trim_end_matches('}')
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .collect();
        return items.len() == 32
            && items.iter().all(|item| {
                item.strip_prefix("0x")
                    .or_else(|| item.strip_prefix("0X"))
                    .is_some_and(hex_byte)
            });
    }
    text.len() == 64 && (0..32).all(|i| text.get(i * 2..i * 2 + 2).is_some_and(hex_byte))
}

/// `git rev-parse --git-path` answers relative to the crate directory.
fn abs(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn git(args: &[&str]) -> Option<String> {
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
