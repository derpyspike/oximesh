// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Canned messages and the ringtone, stored the C++ way.
//!
//! C++ keeps them in `/prefs/cannedConf.proto` and `/prefs/ringtone.proto`
//! (`oximesh_store::paths::CANNED_MESSAGES` and `RINGTONE`). Until
//! 2026-11-27 OxiMesh kept both in its own `/prefs/admin_strings.bin`; that
//! file is still read when the C++ files are missing, and the storage code
//! removes it on the next save.

use heapless::String;
use oximesh_proto::meshtastic::{CannedMessageModuleConfig, RTTTLConfig};
use oximesh_store::prefs;

/// OxiMesh's former file for both strings.
pub const LEGACY_PATH: &str = "/prefs/admin_strings.bin";

/// Canned message text, `|`-separated (C++ limit 200 characters + NUL).
pub type CannedMessages = String<201>;

/// RTTTL ringtone (C++ limit 230 characters + NUL).
pub type Ringtone = String<231>;

/// Picks the strings from the C++ files, or from the legacy file when a C++
/// file is missing. Pass `None` for a file that does not exist.
pub fn load(
    canned_file: Option<&[u8]>,
    ringtone_file: Option<&[u8]>,
    legacy_file: Option<&[u8]>,
) -> (CannedMessages, Ringtone) {
    let (mut canned, mut ringtone) = legacy_file.map(decode_legacy).unwrap_or_default();
    if let Some(bytes) = canned_file {
        let mut config = CannedMessageModuleConfig::default();
        if prefs::decode_canned_messages(bytes, &mut config).is_ok() {
            canned = config.messages;
        }
    }
    if let Some(bytes) = ringtone_file {
        let mut config = RTTTLConfig::default();
        if prefs::decode_ringtone(bytes, &mut config).is_ok() {
            ringtone = config.ringtone;
        }
    }
    (canned, ringtone)
}

/// The C++ `cannedConf.proto` message for `canned`.
pub fn canned_messages_config(canned: &CannedMessages) -> CannedMessageModuleConfig {
    CannedMessageModuleConfig {
        messages: canned.clone(),
    }
}

/// The C++ `ringtone.proto` message for `ringtone`.
pub fn ringtone_config(ringtone: &Ringtone) -> RTTTLConfig {
    RTTTLConfig {
        ringtone: ringtone.clone(),
    }
}

/// Reads `admin_strings.bin`: two little-endian length-prefixed strings.
/// Malformed bytes give empty strings.
fn decode_legacy(bytes: &[u8]) -> (CannedMessages, Ringtone) {
    let Some((canned, rest)) = read_legacy_string(bytes) else {
        return Default::default();
    };
    let Some((ringtone, _)) = read_legacy_string(rest) else {
        return Default::default();
    };
    (
        String::try_from(canned).unwrap_or_default(),
        String::try_from(ringtone).unwrap_or_default(),
    )
}

/// One length-prefixed UTF-8 string and the bytes after it.
fn read_legacy_string(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let length = usize::from(u16::from_le_bytes(bytes.get(..2)?.try_into().ok()?));
    let text = core::str::from_utf8(bytes.get(2..2 + length)?).ok()?;
    Some((text, &bytes[2 + length..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy(canned: &str, ringtone: &str) -> heapless::Vec<u8, 512> {
        let mut out = heapless::Vec::new();
        for text in [canned, ringtone] {
            out.extend_from_slice(&(text.len() as u16).to_le_bytes())
                .unwrap();
            out.extend_from_slice(text.as_bytes()).unwrap();
        }
        out
    }

    fn encoded<M: micropb::MessageEncode>(message: &M) -> heapless::Vec<u8, 256> {
        let mut encoder = micropb::PbEncoder::new(heapless::Vec::new());
        message.encode(&mut encoder).unwrap();
        encoder.into_writer()
    }

    #[test]
    fn cpp_files_are_read() {
        let canned = encoded(&canned_messages_config(&String::try_from("Hi|OK").unwrap()));
        let tone = encoded(&ringtone_config(
            &String::try_from("d=4,o=5,b=100:c").unwrap(),
        ));
        let (canned, tone) = load(Some(&canned), Some(&tone), None);
        assert_eq!(canned.as_str(), "Hi|OK");
        assert_eq!(tone.as_str(), "d=4,o=5,b=100:c");
    }

    #[test]
    fn the_legacy_file_fills_in_for_missing_cpp_files() {
        let old = legacy("old|text", "d=4:c");
        let (canned, tone) = load(None, None, Some(&old));
        assert_eq!(canned.as_str(), "old|text");
        assert_eq!(tone.as_str(), "d=4:c");

        // A C++ file wins over the legacy copy.
        let canned_file = encoded(&canned_messages_config(&String::try_from("new").unwrap()));
        let (canned, tone) = load(Some(&canned_file), None, Some(&old));
        assert_eq!(canned.as_str(), "new");
        assert_eq!(tone.as_str(), "d=4:c");
    }

    #[test]
    fn malformed_legacy_bytes_give_empty_strings() {
        let (canned, tone) = load(None, None, Some(&[5, 0, b'a']));
        assert!(canned.is_empty() && tone.is_empty());
    }
}
