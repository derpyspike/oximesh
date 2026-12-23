// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Filesystem and vault commands, with C++ Nexus texts: `LS`, `FS`, `CAT`,
//! `RM`, `LOAD`, `VAULT`/`VST`.
//!
//! The filesystem belongs to the storage task, so each command only hands
//! back a [`FileJob`] (see [`crate::Deferred`]). The storage task runs it with
//! [`run`], giving access through the [`Files`] trait, and the reply is sent
//! from there.

use core::fmt::Write as _;

use oximesh_store::nexus_vault::{fields, Field, NexusVault, FILE_LEN};

use crate::command::{Category, CommandSpec, Scope};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Deferred, Response};

/// A filesystem operation for the storage task. Paths are as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileJob {
    /// `LS`.
    List,
    /// `FS`.
    Usage,
    /// `CAT <file>`.
    Cat(heapless::String<64>),
    /// `RM <file>`.
    Remove(heapless::String<64>),
    /// `LOAD`: replace the vault in RAM with `/nexus.bin`.
    Load,
    /// `VAULT`: summarise `/nexus.bin`.
    Show,
    /// `VAULT DIFF` / `VDF`: the fields where RAM differs from `/nexus.bin`.
    Diff,
}

pub use oximesh_store::lfs::Files;

/// Largest file `CAT` sends (C++: 700 B fit its 1 KiB paging buffer).
const CAT_MAX: usize = 700;

const VAULT_PATH: &str = "/nexus.bin";

/// `LS`.
pub const LS: CommandSpec = CommandSpec {
    names: &["LS"],
    usage: help_text!("LS"),
    summary: help_text!("List files"),
    category: Category::Storage,
    scope: Scope::Any,
    run: |_, _, out| defer(out, FileJob::List),
};

/// `FS`.
pub const FS: CommandSpec = CommandSpec {
    names: &["FS"],
    usage: help_text!("FS"),
    summary: help_text!("Filesystem space"),
    category: Category::Storage,
    scope: Scope::Any,
    run: |_, _, out| defer(out, FileJob::Usage),
};

/// `CAT`.
pub const CAT: CommandSpec = CommandSpec {
    names: &["CAT"],
    usage: help_text!("CAT <file>"),
    summary: help_text!("Send a file (up to 700 B) as base64"),
    category: Category::Storage,
    scope: Scope::Any,
    run: |invocation, _, out| with_file(invocation, out, FileJob::Cat),
};

/// `RM`.
pub const RM: CommandSpec = CommandSpec {
    names: &["RM"],
    usage: help_text!("RM <file>"),
    summary: help_text!("Delete a file"),
    category: Category::Storage,
    scope: Scope::Any,
    run: |invocation, _, out| with_file(invocation, out, FileJob::Remove),
};

/// `LOAD`.
pub const LOAD: CommandSpec = CommandSpec {
    names: &["LOAD"],
    usage: help_text!("LOAD"),
    summary: help_text!("Reload /nexus.bin into RAM, dropping unsaved changes"),
    category: Category::Storage,
    scope: Scope::Any,
    run: |_, _, out| defer(out, FileJob::Load),
};

/// `VAULT` / `VST`.
pub const VAULT: CommandSpec = CommandSpec {
    names: &["VAULT", "VST"],
    usage: help_text!("VAULT"),
    summary: help_text!("Summary of the saved /nexus.bin"),
    category: Category::Storage,
    scope: Scope::Any,
    run: |invocation, _, out| {
        if invocation.args.trim().eq_ignore_ascii_case("DIFF") {
            defer(out, FileJob::Diff)
        } else {
            defer(out, FileJob::Show)
        }
    },
};

/// `VDF`, short for `VAULT DIFF`.
pub const VDF: CommandSpec = CommandSpec {
    names: &["VDF"],
    usage: help_text!("VDF"),
    summary: help_text!("Vault fields that SAVE would change"),
    category: Category::Storage,
    scope: Scope::Any,
    run: |_, _, out| defer(out, FileJob::Diff),
};

fn defer(out: &mut Response, job: FileJob) -> Result<(), CommandError> {
    out.defer(Deferred::Files(job));
    Ok(())
}

/// `CAT` and `RM` need a file name; alone they are unknown, as in C++.
fn with_file(
    invocation: &Invocation<'_>,
    out: &mut Response,
    job: fn(heapless::String<64>) -> FileJob,
) -> Result<(), CommandError> {
    let name = invocation.args.trim_start_matches(' ');
    if name.is_empty() {
        write!(out, "OM: Unknown command '{}'", invocation.line)?;
        return Ok(());
    }
    let name = &name[..floor_char_boundary(name, 63)];
    defer(
        out,
        job(heapless::String::try_from(name).unwrap_or_default()),
    )
}

/// C++ makes a name absolute by adding `/`, in a 64-byte buffer.
fn absolute(name: &str) -> heapless::String<64> {
    let mut path = heapless::String::new();
    if !name.starts_with('/') {
        let _ = path.push('/');
    }
    let room = 63 - path.len();
    let _ = path.push_str(&name[..floor_char_boundary(name, room)]);
    path
}

/// Runs a file job on the storage task and writes its reply.
pub fn run(
    job: &FileJob,
    files: &mut dyn Files,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    match job {
        FileJob::List => {
            out.start_report("File List (LS)");
            let report = out.report();
            files.visit(&mut |path, size| {
                let path = &path[..floor_char_boundary(path, 24)];
                let _ = writeln!(report, "{path}:{size}B");
            });
            write!(out, "OM: Paging file list to mesh...")?;
        }
        FileJob::Usage => {
            let (used, total) = files.usage();
            let free = total.saturating_sub(used);
            if files.is_nrf52() {
                // C++ adds a line on its warm-node ring; OxiMesh has none.
                write!(
                    out,
                    "OM FS (nRF52):\n  LittleFS: {used}B / {total}B ({free}B free)"
                )?;
            } else {
                write!(out, "OM FS:\nUsed: {used}B\nTotal: {total}B\nFree: {free}B")?;
            }
        }
        FileJob::Cat(name) => match files.size(&absolute(name)) {
            None => write!(out, "OM: File '{name}' not found")?,
            Some(size) if size as usize > CAT_MAX => {
                write!(out, "OM: File too large ({size}B > {CAT_MAX}B)")?
            }
            Some(size) => {
                let mut bytes = [0u8; CAT_MAX];
                let len = files.read(&absolute(name), &mut bytes).unwrap_or(0);
                out.start_report("File Download (B64)");
                write_base64(out.report(), &bytes[..len])?;
                write!(out, "OM: Paging file '{name}' ({size}B) to mesh...")?;
            }
        },
        FileJob::Remove(name) => {
            let path = absolute(name);
            if files.size(&path).is_none() {
                write!(out, "OM: File '{name}' not found")?;
            } else if files.remove(&path) {
                write!(out, "OM: File '{name}' deleted")?;
            } else {
                write!(out, "OM: Failed to delete '{name}'")?;
            }
        }
        FileJob::Load => {
            // Straight into the RAM vault (`load` changes nothing unless the
            // whole file is valid): no vault copies on the stack.
            let mut file = [0u8; FILE_LEN];
            let lora = context.lora();
            let mut loaded = None;
            if let Ok(len) = read_vault_file(files, &mut file) {
                context.with_vault(&mut |ram| {
                    if ram.load(&file[..len]).is_ok() {
                        // C++ loadVault's fix-ups (hop masks, TIER).
                        crate::on_vault_loaded(ram, lora.spread_factor, lora.bandwidth);
                        loaded = Some(crate::sf_relay::RamOverrides::from_vault(ram));
                    }
                });
            }
            if let Some(sf_relay) = loaded {
                // The per-SF relay values live in RAM: a load replaces them.
                context.with_sf_relay_ram(&mut |values| *values = sf_relay);
                context.gpio_watch_loaded();
                write!(out, "OM: Nexus vault loaded and validated.")?;
            } else {
                write!(
                    out,
                    "OM: LOAD failed. RAM unchanged; check vault CRC, size and version."
                )?;
            }
        }
        FileJob::Show => match stored_vault(files) {
            Ok(vault) => write_vault_summary(out, &vault)?,
            Err(reason) => write!(
                out,
                "OM VAULT:\nState: INVALID ({reason})\nFile: /nexus.bin missing or unreadable"
            )?,
        },
        FileJob::Diff => match stored_vault(files) {
            Ok(saved) => {
                // As C++: only the paged report, each differing field, then
                // the count. (C++ glues the lines together; one per line.)
                out.start_report("VAULT DIFF");
                let mut diffs = 0;
                context.with_vault(&mut |ram| {
                    diffs = write_vault_diff(out.report(), ram, &saved);
                });
                let report = out.report();
                if diffs == 0 {
                    let _ = write!(report, "\u{2713} no diffs (vault mirrors RAM)");
                } else {
                    let _ = write!(report, "{diffs} field(s) differ");
                }
            }
            Err(reason) => write!(
                out,
                "OM VAULT DIFF:\nNo valid vault ({reason}) - any RAM state will be saved on next /nexus SAVE"
            )?,
        },
    }
    Ok(())
}

/// `/nexus.bin` decoded, or the C++ reason it is not usable. Out of line,
/// and the vault is loaded in place: inlined, the file buffer and the
/// decoded copies made `SHOW`/`DIFF` the deepest Nexus command frame
/// (8.2 KB on ESP32-S3, 2026-12-08).
#[inline(never)]
fn stored_vault(files: &mut dyn Files) -> Result<NexusVault, &'static str> {
    let mut vault = NexusVault::ZEROED;
    let mut file = [0u8; FILE_LEN];
    let len = read_vault_file(files, &mut file)?;
    vault.load(&file[..len]).map_err(|error| error.reason())?;
    Ok(vault)
}

/// Reads `/nexus.bin` into `file`; its length, or why not.
fn read_vault_file(
    files: &mut dyn Files,
    file: &mut [u8; FILE_LEN],
) -> Result<usize, &'static str> {
    let size = files.size(VAULT_PATH).ok_or("no file")? as usize;
    if size > FILE_LEN {
        return Err(oximesh_store::nexus_vault::VaultError::InvalidSize.reason());
    }
    files.read(VAULT_PATH, file).ok_or("no file")
}

fn write_vault_summary(out: &mut Response, vault: &NexusVault) -> Result<(), CommandError> {
    let count = |field, size: usize, used: fn(&[u8]) -> bool| {
        vault
            .bytes(field)
            .chunks_exact(size)
            .filter(|entry| used(entry))
            .count()
    };
    let groups = count(fields::GROUPS, 8, |group| group[0] != 0);
    // In use as ALIAS LIST and MR see them: DEL clears an alias's node and a
    // macro's name, not the bytes C++ counts (review M-15).
    let aliases = count(fields::ALIASES, 9, |alias| alias[..4] != [0; 4]);
    let macros = count(fields::MACROS, 140, |entry| entry[0] != 0);
    let cron = count(fields::CRON_TABLE, 74, |entry| entry[0] != 0);
    let volt = count(fields::VOLT_RULES, 38, |rule| {
        rule[2] != 0 && u16::from_le_bytes([rule[0], rule[1]]) > 0
    });
    let split = vault.bytes(fields::SPLIT_CONFIG);
    // NEXUS_SPLIT_FLAG_APC_EN.
    let apc = if split[1] & (1 << 3) != 0 {
        "ON"
    } else {
        "OFF"
    };
    write!(
        out,
        "OM VAULT:\nVer:v{} Size:{}B\nDrop:0x{:016X}\nOutDr:0x{:016X}\nInv:0x{:08X}\n\
         Groups:{groups}/4\nAliases:{aliases}/16\nMacros:{macros}/4\nCron:{cron}/8\nVolt:{volt}/4\n\
         Split:{} APC:{apc}",
        vault.u32(fields::VERSION),
        vault.save_len(),
        vault.u64(fields::DROP_MASK),
        vault.u64(fields::OUT_DROP_MASK),
        vault.u32(fields::INVALID_MASK),
        split[0],
    )?;
    Ok(())
}

/// The persisted fields `VAULT DIFF` compares, by their C++ names. JenTag is
/// left out, as in C++.
const DIFF_FIELDS: [(&str, Field); 75] = [
    ("drop_mask", fields::DROP_MASK),
    ("out_drop_mask", fields::OUT_DROP_MASK),
    ("ping_emoji_mode", fields::PING_EMOJI_MODE),
    ("invalid_mask", fields::INVALID_MASK),
    ("ping_mask", fields::PING_MASK),
    ("hop_mask_active", fields::HOP_MASK_ACTIVE),
    ("hop_mask_start", fields::HOP_MASK_START),
    ("hop_mask_limit", fields::HOP_MASK_LIMIT),
    ("M_S", fields::M_S),
    ("client_always", fields::CLIENT_ALWAYS),
    ("base_texts", fields::BASE_TEXTS),
    ("R_S_mode", fields::R_S_MODE),
    ("R_S_id", fields::R_S_ID),
    ("T_S_mode", fields::T_S_MODE),
    ("T_S_id", fields::T_S_ID),
    ("v11_mode", fields::V11_MODE),
    ("v11_id", fields::V11_ID),
    ("dm_forward", fields::DM_FORWARD),
    ("trace_alert", fields::TRACE_ALERT),
    ("trace_alert_mode", fields::TRACE_ALERT_MODE),
    ("meta_alert", fields::META_ALERT),
    ("meta_alert_mode", fields::META_ALERT_MODE),
    ("skip_skip_handle", fields::SKIP_SKIP_HANDLE),
    ("secondary_keys", fields::SECONDARY_KEYS),
    ("ch_whitelist", fields::CH_WHITELIST),
    ("ch_blacklist", fields::CH_BLACKLIST),
    ("groups", fields::GROUPS),
    ("cron_table", fields::CRON_TABLE),
    ("custom_pping_active", fields::CUSTOM_PPING_ACTIVE),
    ("pping_header", fields::PPING_HEADER),
    ("trusted_ch_active", fields::TRUSTED_CH_ACTIVE),
    ("trusted_ch_names", fields::TRUSTED_CH_NAMES),
    ("nexus_ignore_count", fields::NEXUS_IGNORE_COUNT),
    ("nexus_ignore_list", fields::NEXUS_IGNORE_LIST),
    ("zero_hop_config", fields::ZERO_HOP_CONFIG),
    ("zero_hop_mask", fields::ZERO_HOP_MASK),
    ("relay_drop_mask", fields::RELAY_DROP_MASK),
    ("ignore_dupe_relay_mask", fields::IGNORE_DUPE_RELAY_MASK),
    ("mqtt_override_mode", fields::MQTT_OVERRIDE_MODE),
    ("ina_legacy_math", fields::INA_LEGACY_MATH),
    ("B_S_active", fields::B_S_ACTIVE),
    ("B_S_offset", fields::B_S_OFFSET),
    ("text_limit", fields::RL_TEXT_LIMIT),
    ("trace_limit", fields::RL_TRACE_LIMIT),
    ("other_limit", fields::RL_OTHER_LIMIT),
    ("nodeinfo_limit", fields::RL_NODEINFO_LIMIT),
    ("position_limit", fields::RL_POSITION_LIMIT),
    ("telemetry_limit", fields::RL_TELEMETRY_LIMIT),
    ("private_limit", fields::RL_PRIVATE_LIMIT),
    ("aliases", fields::ALIASES),
    ("macros", fields::MACROS),
    ("per_ch_hopmask", fields::PER_CH_HOPMASK),
    ("per_port_hopmask", fields::PER_PORT_HOPMASK),
    ("t_m", fields::T_M),
    ("s_o_active", fields::S_O_ACTIVE),
    ("s_o_value", fields::S_O_VALUE),
    ("preamble_override", fields::PREAMBLE_OVERRIDE),
    ("syncword_override", fields::SYNCWORD_OVERRIDE),
    ("gpio_watch_mask", fields::GPIO_WATCH_MASK),
    ("signatures", fields::SIGNATURES),
    ("freeze_flags", fields::FREEZE_FLAGS),
    ("broadcast_delay_max_s", fields::BROADCAST_DELAY_MAX_S),
    ("nexus_security_bitmask", fields::NEXUS_SECURITY_BITMASK),
    ("features_mask", fields::FEATURES_MASK),
    ("nexus_variant_bits", fields::NEXUS_VARIANT_BITS),
    ("volt_rules", fields::VOLT_RULES),
    ("split_config", fields::SPLIT_CONFIG),
    ("multi_sf", fields::MULTI_SF),
    ("jen_config", fields::JEN_CONFIG),
    ("jen_regions", fields::JEN_REGIONS),
    ("tier_channels", fields::TIER_CHANNELS),
    ("jen_advert", fields::JEN_ADVERT),
    ("jen_flood", fields::JEN_FLOOD),
    // v77, missing from the C++ list (review M-15).
    ("sf_relay", fields::SF_RELAY),
    ("tier_split", fields::TIER_SPLIT),
];

/// One line per field where `ram` and `saved` differ; the count of them.
fn write_vault_diff(
    out: &mut impl core::fmt::Write,
    ram: &NexusVault,
    saved: &NexusVault,
) -> usize {
    let mut diffs = 0;
    for (name, field) in DIFF_FIELDS {
        let (now, then) = (ram.bytes(field), saved.bytes(field));
        if now == then {
            continue;
        }
        diffs += 1;
        let _ = match field.len {
            // The two floats C++ prints with decimals.
            4 if matches!(name, "B_S_offset" | "s_o_value") => {
                let float =
                    |bytes: &[u8]| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                writeln!(
                    out,
                    "{name}: RAM={:.2} Vault={:.2}",
                    crate::fixed::Fixed(float(now)),
                    crate::fixed::Fixed(float(then))
                )
            }
            1 => writeln!(out, "{name}: RAM={} Vault={}", now[0], then[0]),
            2 | 4 | 8 => {
                let int = |bytes: &[u8]| {
                    bytes
                        .iter()
                        .rev()
                        .fold(0u64, |value, &byte| value << 8 | u64::from(byte))
                };
                let width = field.len * 2;
                writeln!(
                    out,
                    "{name}: RAM=0x{:0width$X} Vault=0x{:0width$X}",
                    int(now),
                    int(then)
                )
            }
            // Tables, keys and bitmaps: only that they differ.
            len => writeln!(out, "{name}: differs ({len} B)"),
        };
    }
    diffs
}

/// Standard base64 with `=` padding (C++ `nexus_base64_encode`).
fn write_base64(out: &mut impl core::fmt::Write, bytes: &[u8]) -> core::fmt::Result {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let triple = at(0) << 16 | at(1) << 8 | at(2);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.write_char(char::from(ALPHABET[(triple >> shift) as usize & 0x3F]))?;
            } else {
                out.write_char('=')?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TestContext;
    use crate::invocation::parse;

    extern crate std;
    use std::vec::Vec;

    /// A few in-memory files.
    struct TestFiles {
        files: Vec<(&'static str, Vec<u8>)>,
        nrf: bool,
    }

    impl Files for TestFiles {
        fn visit(&mut self, visit: &mut dyn FnMut(&str, u32)) {
            for (path, data) in &self.files {
                visit(path, data.len() as u32);
            }
        }
        fn size(&mut self, path: &str) -> Option<u32> {
            self.files
                .iter()
                .find(|(name, _)| *name == path)
                .map(|(_, data)| data.len() as u32)
        }
        fn read(&mut self, path: &str, buf: &mut [u8]) -> Option<usize> {
            let (_, data) = self.files.iter().find(|(name, _)| *name == path)?;
            buf[..data.len()].copy_from_slice(data);
            Some(data.len())
        }
        fn write(&mut self, _path: &str, _data: &[u8]) -> bool {
            false
        }

        fn remove(&mut self, path: &str) -> bool {
            self.files.retain(|(name, _)| *name != path);
            true
        }
        fn usage(&mut self) -> (u32, u32) {
            (57344, 1_572_864)
        }
        fn is_nrf52(&self) -> bool {
            self.nrf
        }
    }

    fn job(line: &str) -> FileJob {
        let invocation = parse(line).unwrap();
        let spec = crate::commands::COMMANDS
            .iter()
            .find(|spec| spec.matches(invocation.command))
            .unwrap();
        let mut response = Response::new();
        (spec.run)(&invocation, &mut TestContext::default(), &mut response).unwrap();
        match response.deferred() {
            Some(Deferred::Files(job)) => job.clone(),
            other => panic!("{other:?}"),
        }
    }

    fn run_job(job: &FileJob, files: &mut TestFiles, context: &mut TestContext) -> Response {
        let mut response = Response::new();
        run(job, files, context, &mut response).unwrap();
        response
    }

    #[test]
    fn ls_fs_cat_and_rm_match_cpp() {
        let mut files = TestFiles {
            files: std::vec![
                ("/nexus.bin", NexusVault::default().encode().to_vec()),
                ("/prefs/transmit_history.bin", b"abcd".to_vec()),
            ],
            nrf: false,
        };
        let mut context = TestContext::default();
        let ls = run_job(&job("/nexus-local LS"), &mut files, &mut context);
        assert_eq!(ls.reply(), "OM: Paging file list to mesh...");
        assert_eq!(
            ls.report_text(),
            "OM File List (LS):\n/nexus.bin:2727B\n/prefs/transmit_history.:4B\n"
        );
        assert_eq!(
            run_job(&job("/nexus-local FS"), &mut files, &mut context).reply(),
            "OM FS:\nUsed: 57344B\nTotal: 1572864B\nFree: 1515520B"
        );
        let cat = run_job(
            &job("/nexus-local CAT prefs/transmit_history.bin"),
            &mut files,
            &mut context,
        );
        assert_eq!(
            cat.reply(),
            "OM: Paging file 'prefs/transmit_history.bin' (4B) to mesh..."
        );
        assert_eq!(cat.report_text(), "OM File Download (B64):\nYWJjZA==");
        assert_eq!(
            run_job(
                &job("/nexus-local CAT /nexus.bin"),
                &mut files,
                &mut context
            )
            .reply(),
            "OM: File too large (2727B > 700B)"
        );
        assert_eq!(
            run_job(&job("/nexus-local RM /nothing"), &mut files, &mut context).reply(),
            "OM: File '/nothing' not found"
        );
        assert_eq!(
            run_job(
                &job("/nexus-local RM prefs/transmit_history.bin"),
                &mut files,
                &mut context
            )
            .reply(),
            "OM: File 'prefs/transmit_history.bin' deleted"
        );
        assert_eq!(
            run_job(&job("/nexus-local VAULT"), &mut files, &mut context).reply(),
            "OM VAULT:\nVer:v77 Size:2727B\nDrop:0x0000000000000000\nOutDr:0x0000000000000000\nInv:0x00000000\n\
             Groups:0/4\nAliases:0/16\nMacros:0/4\nCron:0/8\nVolt:0/4\nSplit:0 APC:OFF"
        );
        context.vault.set_u64(fields::DROP_MASK, 1);
        context.sf_relay_ram.set(
            crate::sf_relay::Kind::Role,
            7,
            crate::sf_relay::role::ROUTER,
        );
        assert_eq!(
            run_job(&FileJob::Load, &mut files, &mut context).reply(),
            "OM: Nexus vault loaded and validated."
        );
        assert_eq!(context.vault.u64(fields::DROP_MASK), 0);
        // The per-SF relay values come from the loaded vault (none here).
        assert_eq!(context.sf_relay_ram, crate::sf_relay::RamOverrides::NONE);

        // VAULT DIFF / VDF: RAM just loaded, so nothing differs.
        let diff = run_job(&job("/nexus-local VAULT DIFF"), &mut files, &mut context);
        assert_eq!(diff.reply(), "");
        assert_eq!(
            diff.report_text(),
            "OM VAULT DIFF:\n\u{2713} no diffs (vault mirrors RAM)"
        );
        context.vault.set_u64(fields::DROP_MASK, 0x0100);
        context.vault.set_u8(fields::DM_FORWARD, 1);
        context.vault.set_bytes(fields::GROUPS, &[b'A'; 32]);
        context.vault.set_bytes(fields::SF_RELAY, &[0; 16]);
        assert_eq!(
            run_job(&job("/nexus-local VDF"), &mut files, &mut context).report_text(),
            "OM VAULT DIFF:\ndrop_mask: RAM=0x0000000000000100 Vault=0x0000000000000000\n\
             dm_forward: RAM=1 Vault=0\ngroups: differs (32 B)\nsf_relay: differs (16 B)\n\
             4 field(s) differ"
        );
        // A damaged file (CRC): LOAD fails and RAM keeps every value.
        let ram_before = context.vault.clone();
        for (path, bytes) in &mut files.files {
            if *path == VAULT_PATH {
                bytes[100] ^= 1;
            }
        }
        assert_eq!(
            run_job(&FileJob::Load, &mut files, &mut context).reply(),
            "OM: LOAD failed. RAM unchanged; check vault CRC, size and version."
        );
        assert!(context.vault == ram_before);
        files.files.clear();
        assert_eq!(
            run_job(&FileJob::Diff, &mut files, &mut context).reply(),
            "OM VAULT DIFF:\nNo valid vault (no file) - any RAM state will be saved on next /nexus SAVE"
        );
        assert_eq!(
            run_job(&FileJob::Show, &mut files, &mut context).reply(),
            "OM VAULT:\nState: INVALID (no file)\nFile: /nexus.bin missing or unreadable"
        );
        assert_eq!(
            run_job(&FileJob::Load, &mut files, &mut context).reply(),
            "OM: LOAD failed. RAM unchanged; check vault CRC, size and version."
        );
    }

    #[test]
    fn bare_cat_is_unknown() {
        let invocation = parse("/nexus-local CAT").unwrap();
        let mut response = Response::new();
        (CAT.run)(&invocation, &mut TestContext::default(), &mut response).unwrap();
        assert_eq!(response.reply(), "OM: Unknown command 'CAT'");
        assert_eq!(response.deferred(), None);
    }

    /// DEL leaves an alias's name and a macro's command behind; VAULT counts
    /// what ALIAS LIST and MR still see (review M-15).
    #[test]
    fn vault_counts_skip_deleted_aliases_and_macros() {
        let mut vault = TestContext::default().vault;
        let mut aliases = [0u8; 144];
        aliases[4] = b'X';
        aliases[9..13].copy_from_slice(&7u32.to_le_bytes());
        aliases[13] = b'Y';
        vault.set_bytes(fields::ALIASES, &aliases);
        let mut macros = [0u8; 560];
        macros[12] = b'U';
        vault.set_bytes(fields::MACROS, &macros);
        let mut out = Response::new();
        write_vault_summary(&mut out, &vault).unwrap();
        assert!(
            out.reply().contains("Aliases:1/16\nMacros:0/4"),
            "{}",
            out.reply()
        );
    }
}
