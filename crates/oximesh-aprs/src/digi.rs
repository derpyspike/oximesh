// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The digipeater, as CA2RXU's iGate firmware does it.
//!
//! Follows `LoRa_APRS_iGate/src/digi_utils.cpp` (`processLoRaPacket`,
//! `generateDigipeatedPacket`, `buildPacket`, `processMode3Path`) and the
//! duplicate buffer in `station_utils.cpp` (`isIn25SegHashBuffer`), `main`
//! branch as of 2026-12-07.
//!
//! In order, a heard frame is **not** repeated when:
//!
//! 1. its path holds `NOGATE`;
//! 2. it is our own (for a third-party packet: the inner sender is us);
//! 3. its sender does not look like an amateur callsign
//!    (`Utils::callsignIsValid`; skipped for third-party packets);
//! 4. the same sender and text were heard in the last 25 seconds;
//! 5. the path does not ask this digipeater's mode for a hop.
//!
//! `RFONLY` does not stop digipeating in CA2RXU; it only keeps a packet off
//! APRS-IS (`aprs_is_utils.cpp`). Use [`Frame::path_has`] for that later.
//!
//! Left out on purpose: the cross-frequency digipeater (different TX and RX
//! frequency), the "backup digi" mode of an iGate that lost Wi-Fi (it behaves
//! as [`Mode::Wide1`]), tactical callsigns, and the rule that a query message
//! addressed to the digipeater is answered instead of repeated (queries are
//! not implemented).

use crate::frame::{Address, Frame, Path, PathEntry};

/// How long a heard packet blocks its repetition, in milliseconds.
///
/// `station_utils.cpp`, `clean25SegHashBuffer`: entries older than
/// `25 * 1000` ms are dropped.
pub const DUPLICATE_WINDOW_MS: u32 = 25_000;

/// CA2RXU's `digi.mode` setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 0: never repeat.
    Off,
    /// 1: fill-in digipeater, repeats `WIDE1-1` as the first hop only.
    Wide1,
    /// 2: also repeats `WIDE2-1` and `WIDE2-2`.
    Wide2,
    /// 3: repeats only when its own callsign is the next unused hop.
    OwnCall,
}

/// Why a frame is not repeated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// The digipeater is off.
    Off,
    /// `NOGATE` is in the path.
    NoGate,
    /// We sent it.
    OwnPacket,
    /// The sender is not shaped like an amateur callsign.
    InvalidSender,
    /// Heard within [`DUPLICATE_WINDOW_MS`].
    Duplicate,
    /// The path has no hop for this mode.
    NoHop,
}

/// The places where CA2RXU's digipeater does something a careful reading
/// of the APRS path rules would not. Each is on in [`Compat::CA2RXU`], the
/// default, and off in [`Compat::STRICT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compat {
    /// CA2RXU chooses the `WIDE1-1` rule when the path *text* contains
    /// `WIDE1-1` anywhere (`path.indexOf("WIDE1-1")`). So `WIDE1-1*`,
    /// `WIDE1-10` to `WIDE1-15` and `XWIDE1-1` select the rule, fail it, and
    /// the frame is not repeated even when a `WIDE2-n` hop follows.
    ///
    /// Off: only an unused path element that is exactly `WIDE1-1` selects
    /// the rule; otherwise mode 2 goes on to look for `WIDE2-n`.
    pub wide1_1_matched_as_text: bool,
    /// CA2RXU's `WIDE2-n` rule does not look at the hops before the one it
    /// takes: `EA4BBB,WIDE2-1` is repeated although `EA4BBB` has not
    /// repeated it yet.
    ///
    /// Off: every element before the `WIDE2-n` taken must be used (`*`).
    pub wide2_ignores_open_hops: bool,
    /// CA2RXU looks for `WIDE2-1` in the whole path first and only then for
    /// `WIDE2-2`: `WIDE2-2,WIDE2-1` becomes `WIDE2-2,MYCALL*`.
    ///
    /// Off: the first unused `WIDE2-1` or `WIDE2-2` in path order is taken.
    pub wide2_1_taken_first: bool,
    /// CA2RXU only sees a path when the first `,` of `TOCALL,PATH` is past
    /// index 2 (`commaIndex > 2`), so a frame whose destination has fewer
    /// than three characters is never repeated.
    ///
    /// Off: the length of the destination does not matter.
    pub short_destination_hides_path: bool,
    /// CA2RXU's `callsignIsValid` lets names of four to six letters pass as
    /// callsigns (`METEO`, `NOGATE`), so such senders are repeated.
    ///
    /// Off: the sender must also hold a digit, as every amateur callsign
    /// does.
    pub letter_only_senders_pass: bool,
}

impl Compat {
    /// Exactly as CA2RXU's iGate firmware (`digi_utils.cpp`, 2026-12-07).
    pub const CA2RXU: Self = Self {
        wide1_1_matched_as_text: true,
        wide2_ignores_open_hops: true,
        wide2_1_taken_first: true,
        short_destination_hides_path: true,
        letter_only_senders_pass: true,
    };

    /// None of the oddities.
    pub const STRICT: Self = Self {
        wide1_1_matched_as_text: false,
        wide2_ignores_open_hops: false,
        wide2_1_taken_first: false,
        short_destination_hides_path: false,
        letter_only_senders_pass: false,
    };
}

impl Default for Compat {
    fn default() -> Self {
        Self::CA2RXU
    }
}

/// Rewrites `frame`'s path for one hop through `mycall`, or says there is
/// none for `mode`. The path rules only: no sender or duplicate checks.
pub fn rewrite_path(
    frame: &Frame<'_>,
    mycall: &Address,
    mode: Mode,
    compat: &Compat,
) -> Option<Path> {
    let mut destination = [0u8; 9];
    let short = frame.destination.write(&mut destination).ok()? < 3;
    if frame.path.is_empty() || (short && compat.short_destination_hides_path) {
        return None;
    }
    let path = &frame.path;
    let names_wide1 = if compat.wide1_1_matched_as_text {
        path.iter().any(contains_wide1_1)
    } else {
        path.iter()
            .any(|entry| !entry.used && entry.address.is(b"WIDE1", 1))
    };
    match mode {
        Mode::Off => None,
        Mode::Wide1 | Mode::Wide2 if names_wide1 => fill_in(path, mycall),
        Mode::Wide1 => None,
        Mode::Wide2 => wide2(path, mycall, compat),
        Mode::OwnCall => own_call(path, mycall),
    }
}

/// `WIDE1-1` must be the first hop of a path without any `*`; it becomes
/// `MYCALL*`.
fn fill_in(path: &Path, mycall: &Address) -> Option<Path> {
    let first = path.first()?;
    if path.iter().any(|entry| entry.used) || !first.address.is(b"WIDE1", 1) {
        return None;
    }
    let mut rewritten = path.clone();
    *rewritten.first_mut()? = used(mycall);
    Some(rewritten)
}

/// The first `WIDE2-1` becomes `MYCALL*`; failing that, the first `WIDE2-2`
/// becomes `MYCALL*,WIDE2-1`. Spent `WIDE1*` and `WIDE2*` are dropped.
fn wide2(path: &Path, mycall: &Address, compat: &Compat) -> Option<Path> {
    let kept = || path.iter().filter(|entry| !is_spent_wide(entry));
    let unused = |ssid| kept().position(|entry| !entry.used && entry.address.is(b"WIDE2", ssid));
    let (hop, one_hop_left) = match (unused(1), unused(2)) {
        (Some(one), Some(two)) if two < one && !compat.wide2_1_taken_first => (two, true),
        (Some(hop), _) => (hop, false),
        (None, Some(hop)) => (hop, true),
        (None, None) => return None,
    };
    if !compat.wide2_ignores_open_hops && kept().take(hop).any(|entry| !entry.used) {
        return None;
    }
    // CA2RXU has no path limit; AX.25 has eight, so a full path that would
    // grow is not repeated (`push` fails).
    let mut rewritten = Path::new();
    for (index, entry) in kept().enumerate() {
        if index != hop {
            rewritten.push(*entry).ok()?;
            continue;
        }
        rewritten.push(used(mycall)).ok()?;
        if one_hop_left {
            let wide2_1 = Address::new(b"WIDE2", 1).ok()?;
            rewritten.push(PathEntry::new(wide2_1)).ok()?;
        }
    }
    Some(rewritten)
}

/// Our callsign must be unused with every hop before it used; it gets the
/// `*`, and spent `WIDE1*`/`WIDE2*` before it are dropped.
fn own_call(path: &Path, mycall: &Address) -> Option<Path> {
    let own = path.iter().position(|entry| entry.address == *mycall)?;
    let before = path.get(..own)?;
    if path.get(own)?.used || before.iter().any(|entry| !entry.used) {
        return None;
    }
    let mut rewritten = Path::new();
    for entry in before.iter().filter(|entry| !is_spent_wide(entry)) {
        rewritten.push(*entry).ok()?;
    }
    rewritten.push(used(mycall)).ok()?;
    rewritten.extend_from_slice(path.get(own + 1..)?).ok()?;
    Some(rewritten)
}

fn used(address: &Address) -> PathEntry {
    PathEntry {
        address: *address,
        used: true,
    }
}

/// The exact tokens `WIDE1*` and `WIDE2*` that `cleanPath` removes.
fn is_spent_wide(entry: &PathEntry) -> bool {
    entry.used && (entry.address.is(b"WIDE1", 0) || entry.address.is(b"WIDE2", 0))
}

/// Whether the entry's text contains `WIDE1-1`.
///
/// CA2RXU picks the `WIDE1-1` rule with a substring search over the whole
/// path, so `WIDE1-1*`, `WIDE1-10` to `WIDE1-15` and `XWIDE1-1` also select
/// it (and then fail it, as none is the token `WIDE1-1`).
fn contains_wide1_1(entry: &PathEntry) -> bool {
    entry.address.call().ends_with(b"WIDE1") && matches!(entry.address.ssid(), 1 | 10..=15)
}

/// Whether a sender is shaped like an amateur callsign: a port of
/// `Utils::callsignIsValid` (`LoRa_APRS_iGate/src/utils.cpp`).
///
/// Four to six characters shaped like `EA4ABC`, `ED4OXI`, `N0CALL`, `R0AAA`
/// or `A0AA`, with any SSID, or `WLNK-1`. The check is as loose as CA2RXU's:
/// it refuses short names and names with a digit in fifth or sixth place
/// (`WIDE1`, `MET10`), but all-letter names (`METEO`) pass.
pub fn looks_like_callsign(address: &Address) -> bool {
    let call = address.call();
    if address.is(b"WLNK", 1) {
        return true;
    }
    let alpha = |byte: u8| byte.is_ascii_uppercase();
    let digit = |byte: u8| byte.is_ascii_digit();
    let (c0, c1, c2, c3) = match *call {
        // A0AA is checked as " A0A".
        [a, b, c, d] if alpha(a) && digit(b) && alpha(c) && alpha(d) => (b' ', a, b, c),
        [a, b, c, d, ..] => (a, b, c, d),
        _ => return false,
    };
    if (!digit(c2) || !alpha(c3)) && c0 != b'R' && !digit(c1) && !alpha(c2) {
        return false;
    }
    let prefix_ok = ((c0.is_ascii_alphanumeric() || c0 == b' ') && alpha(c1))
        || (alpha(c0) && digit(c1))
        || (c0 == b'R'
            && call.len() == 6
            && digit(c1)
            && alpha(c2)
            && alpha(c3)
            && call.get(4).copied().is_some_and(alpha));
    prefix_ok && call.iter().skip(4).copied().all(alpha)
}

/// The packets heard in the last [`DUPLICATE_WINDOW_MS`], as hashes.
///
/// CA2RXU keeps an unbounded list; this one holds `N` and, when full of
/// fresh entries, replaces the oldest.
#[derive(Clone, Debug)]
pub struct DuplicateCache<const N: usize = 16> {
    /// `(hash, heard at)`.
    entries: [Option<(u32, u32)>; N],
}

impl<const N: usize> DuplicateCache<N> {
    /// An empty cache.
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }

    /// Whether `hash` was noted within the window; if not, notes it at
    /// `now_ms` (a wrapping millisecond clock). A duplicate does not renew
    /// its entry, as in CA2RXU.
    pub fn check_and_note(&mut self, hash: u32, now_ms: u32) -> bool {
        let age = |heard: u32| now_ms.wrapping_sub(heard);
        for entry in &mut self.entries {
            if entry.is_some_and(|(_, heard)| age(heard) > DUPLICATE_WINDOW_MS) {
                *entry = None;
            }
        }
        if self.entries.iter().flatten().any(|&(seen, _)| seen == hash) {
            return true;
        }
        // An empty slot ranks as older than anything.
        let slot = self
            .entries
            .iter_mut()
            .max_by_key(|entry| entry.map_or(u32::MAX, |(_, heard)| age(heard)));
        if let Some(slot) = slot {
            *slot = Some((hash, now_ms));
        }
        false
    }
}

impl<const N: usize> Default for DuplicateCache<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// DJB2 over the sender's text and the packet text after its data type
/// identifier, as `STATION_Utils::makeHash`.
fn packet_hash(sender: &[u8], text: &[u8]) -> u32 {
    sender.iter().chain(text).fold(5381u32, |hash, &byte| {
        hash.wrapping_mul(33).wrapping_add(u32::from(byte))
    })
}

/// A digipeater: its callsign, mode and the duplicate window.
#[derive(Clone, Debug)]
pub struct Digipeater<const N: usize = 16> {
    /// The callsign written into the path.
    pub mycall: Address,
    /// The digipeater mode.
    pub mode: Mode,
    /// Which of CA2RXU's oddities to keep; all of them by default.
    pub compat: Compat,
    /// Repeat senders that are not shaped like a callsign. CA2RXU does so
    /// only when the digipeater itself runs under a tactical callsign
    /// (`Config.tacticalCallsign`); off by default, as there.
    pub repeat_any_sender: bool,
    heard: DuplicateCache<N>,
}

impl<const N: usize> Digipeater<N> {
    /// A digipeater for `mycall` that behaves as CA2RXU's.
    pub const fn new(mycall: Address, mode: Mode) -> Self {
        Self {
            mycall,
            mode,
            compat: Compat::CA2RXU,
            repeat_any_sender: false,
            heard: DuplicateCache::new(),
        }
    }

    /// Decides about a heard frame at `now_ms` (a wrapping millisecond
    /// clock): the frame to transmit, or why not.
    ///
    /// Every frame that reaches the duplicate check is noted, repeated or
    /// not, as in CA2RXU.
    pub fn process<'a>(&mut self, frame: &Frame<'a>, now_ms: u32) -> Result<Frame<'a>, Skip> {
        if self.mode == Mode::Off {
            return Err(Skip::Off);
        }
        if frame.path_has(b"NOGATE") {
            return Err(Skip::NoGate);
        }
        // A third-party packet counts by its inner sender and text.
        let mut sender = [0u8; 9];
        let (sender, text, third_party) = match third_party(frame.info) {
            Some((sender, text)) => (sender, text, true),
            None => {
                let len = frame.source.write(&mut sender).unwrap_or(0);
                (sender.get(..len).unwrap_or(&[]), frame.info, false)
            }
        };
        let own = Address::parse(sender).is_ok_and(|sender| sender == self.mycall);
        if own {
            return Err(Skip::OwnPacket);
        }
        if !third_party && !self.repeat_any_sender && !self.sender_is_valid(&frame.source) {
            return Err(Skip::InvalidSender);
        }
        let text = text.get(1..).unwrap_or(&[]);
        if self.heard.check_and_note(packet_hash(sender, text), now_ms) {
            return Err(Skip::Duplicate);
        }
        let path = rewrite_path(frame, &self.mycall, self.mode, &self.compat).ok_or(Skip::NoHop)?;
        Ok(Frame {
            source: frame.source,
            destination: frame.destination,
            path,
            info: frame.info,
        })
    }

    fn sender_is_valid(&self, sender: &Address) -> bool {
        let has_number = sender.call().iter().any(u8::is_ascii_digit);
        looks_like_callsign(sender) && (self.compat.letter_only_senders_pass || has_number)
    }
}

/// The inner sender and information field of a `}` packet. The sender's
/// `>` must come before the colon that ends the inner header.
fn third_party(info: &[u8]) -> Option<(&[u8], &[u8])> {
    let inner = info.strip_prefix(b"}")?;
    let colon = inner.iter().position(|&byte| byte == b':')?;
    let sender_end = inner[..colon].iter().position(|&byte| byte == b'>')?;
    Some((&inner[..sender_end], &inner[colon + 1..]))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String;

    use super::*;

    const MYCALL: &[u8] = b"ED4OXI-10";

    fn mycall() -> Address {
        Address::parse(MYCALL).unwrap()
    }

    /// The repeated TNC2 line, or the reason there is none.
    fn repeat(digi: &mut Digipeater, text: &str, now_ms: u32) -> Result<String, Skip> {
        let frame = Frame::parse_tnc2(text.as_bytes()).unwrap();
        let repeated = digi.process(&frame, now_ms)?;
        let mut out = [0u8; 255];
        let len = repeated.write_tnc2(&mut out).unwrap();
        Ok(String::from_utf8(out[..len].to_vec()).unwrap())
    }

    /// One frame through a fresh digipeater: only the path rules matter.
    fn path_after(mode: Mode, path: &str) -> Option<String> {
        let mut digi: Digipeater = Digipeater::new(mycall(), mode);
        let text = std::format!("EA4AAA-7>APLRT1,{path}:>x");
        let line = repeat(&mut digi, &text, 0).ok()?;
        let path = line.strip_prefix("EA4AAA-7>APLRT1,")?.strip_suffix(":>x")?;
        Some(String::from(path))
    }

    fn some(path: &str) -> Option<String> {
        Some(String::from(path))
    }

    #[test]
    fn fill_in_digipeater_repeats_wide1_1_as_first_hop() {
        for mode in [Mode::Wide1, Mode::Wide2] {
            assert_eq!(path_after(mode, "WIDE1-1"), some("ED4OXI-10*"));
            assert_eq!(
                path_after(mode, "WIDE1-1,WIDE2-1"),
                some("ED4OXI-10*,WIDE2-1")
            );
            // "*" shouldn't be in a WIDE1-1 packet; WIDE1-1 must be first.
            assert_eq!(path_after(mode, "WIDE1-1*"), None);
            assert_eq!(path_after(mode, "EA4BBB*,WIDE1-1"), None);
            assert_eq!(path_after(mode, "EA4BBB,WIDE1-1"), None);
            assert_eq!(path_after(mode, "WIDE1-1,EA4BBB*"), None);
            assert_eq!(path_after(mode, "WIDE2-1,WIDE1-1"), None);
        }
        assert_eq!(path_after(Mode::Wide1, "WIDE2-1"), None);
        assert_eq!(path_after(Mode::Wide1, "WIDE1-2"), None);
        assert_eq!(path_after(Mode::Wide1, "ED4OXI-10"), None);
        assert_eq!(path_after(Mode::Off, "WIDE1-1"), None);
    }

    #[test]
    fn wide2_digipeater() {
        let wide2 = |path| path_after(Mode::Wide2, path);
        assert_eq!(wide2("WIDE2-1"), some("ED4OXI-10*"));
        assert_eq!(wide2("WIDE2-2"), some("ED4OXI-10*,WIDE2-1"));
        assert_eq!(wide2("EA4BBB*,WIDE2-1"), some("EA4BBB*,ED4OXI-10*"));
        assert_eq!(
            wide2("EA4BBB*,WIDE2-2,EA4CCC"),
            some("EA4BBB*,ED4OXI-10*,WIDE2-1,EA4CCC")
        );
        // Spent WIDE1*/WIDE2* tokens are cleaned away.
        assert_eq!(wide2("EA4BBB*,WIDE1*,WIDE2-1"), some("EA4BBB*,ED4OXI-10*"));
        assert_eq!(wide2("WIDE2*,WIDE2-1"), some("ED4OXI-10*"));
        // WIDE2-1 wins over an earlier WIDE2-2, as CA2RXU looks for it first.
        assert_eq!(wide2("WIDE2-2,WIDE2-1"), some("WIDE2-2,ED4OXI-10*"));
        // Used up, or not a WIDE2 hop we handle.
        assert_eq!(wide2("WIDE2-1*"), None);
        assert_eq!(wide2("WIDE2*"), None);
        assert_eq!(wide2("WIDE2-3"), None);
        assert_eq!(wide2("WIDE3-1"), None);
        assert_eq!(wide2("EA4BBB"), None);
        // Anything that contains "WIDE1-1" selects the WIDE1 rule, and fails
        // it unless it is the token WIDE1-1 in first place.
        assert_eq!(wide2("WIDE1-10,WIDE2-1"), None);
        assert_eq!(wide2("WIDE1-1*,WIDE2-1"), None);
        assert_eq!(wide2("XWIDE1-1,WIDE2-1"), None);
        assert_eq!(wide2("WIDE1-2,WIDE2-1"), some("WIDE1-2,ED4OXI-10*"));
    }

    #[test]
    fn wide2_does_not_grow_a_full_path() {
        let wide2 = |path| path_after(Mode::Wide2, path);
        assert_eq!(wide2("A*,B*,C*,D*,E*,F*,G*,WIDE2-2"), None);
        assert_eq!(
            wide2("A*,B*,C*,D*,E*,F*,G*,WIDE2-1"),
            some("A*,B*,C*,D*,E*,F*,G*,ED4OXI-10*")
        );
        assert_eq!(
            wide2("A*,B*,C*,D*,E*,F*,WIDE2-2"),
            some("A*,B*,C*,D*,E*,F*,ED4OXI-10*,WIDE2-1")
        );
    }

    #[test]
    fn own_call_digipeater() {
        let own = |path| path_after(Mode::OwnCall, path);
        assert_eq!(own("ED4OXI-10"), some("ED4OXI-10*"));
        assert_eq!(own("ED4OXI-10,WIDE2-1"), some("ED4OXI-10*,WIDE2-1"));
        assert_eq!(
            own("EA4BBB*,ED4OXI-10,EA4CCC"),
            some("EA4BBB*,ED4OXI-10*,EA4CCC")
        );
        assert_eq!(own("EA4BBB*,WIDE1*,ED4OXI-10"), some("EA4BBB*,ED4OXI-10*"));
        // Already used, an earlier hop still open, another SSID, not there.
        assert_eq!(own("ED4OXI-10*"), None);
        assert_eq!(own("EA4BBB,ED4OXI-10"), None);
        assert_eq!(own("ED4OXI-1"), None);
        assert_eq!(own("ED4OXI"), None);
        assert_eq!(own("WIDE1-1"), None);
        assert_eq!(own("WIDE2-1"), None);
        // Modes 1 and 2 do not repeat for their own callsign.
        assert_eq!(path_after(Mode::Wide2, "ED4OXI-10"), None);
    }

    #[test]
    fn frames_without_a_path_are_not_repeated() {
        for mode in [Mode::Wide1, Mode::Wide2, Mode::OwnCall] {
            let mut digi: Digipeater = Digipeater::new(mycall(), mode);
            assert_eq!(repeat(&mut digi, "EA4AAA-7>APLRT1:>x", 0), Err(Skip::NoHop));
        }
        // A destination under three characters hides the path from CA2RXU.
        let frame = Frame::parse_tnc2(b"EA4AAA-7>AP,WIDE1-1:>x").unwrap();
        let ca2rxu = Compat::CA2RXU;
        assert_eq!(rewrite_path(&frame, &mycall(), Mode::Wide1, &ca2rxu), None);
        assert!(rewrite_path(&frame, &mycall(), Mode::Wide1, &Compat::STRICT).is_some());
        let frame = Frame::parse_tnc2(b"EA4AAA-7>APZ,WIDE1-1:>x").unwrap();
        assert!(rewrite_path(&frame, &mycall(), Mode::Wide1, &ca2rxu).is_some());
    }

    /// As `path_after`, with none of the oddities.
    fn strict_path_after(mode: Mode, path: &str) -> Option<String> {
        let mut digi: Digipeater = Digipeater::new(mycall(), mode);
        digi.compat = Compat::STRICT;
        let text = std::format!("EA4AAA-7>APLRT1,{path}:>x");
        let line = repeat(&mut digi, &text, 0).ok()?;
        let path = line.strip_prefix("EA4AAA-7>APLRT1,")?.strip_suffix(":>x")?;
        Some(String::from(path))
    }

    #[test]
    fn default_is_ca2rxu_compatible() {
        let digi: Digipeater = Digipeater::new(mycall(), Mode::Wide2);
        assert_eq!(digi.compat, Compat::CA2RXU);
        assert_eq!(Compat::default(), Compat::CA2RXU);
        assert!(!digi.repeat_any_sender);
    }

    #[test]
    fn each_oddity_can_be_switched_off() {
        let ca2rxu = |path| path_after(Mode::Wide2, path);
        let strict = |path| strict_path_after(Mode::Wide2, path);

        // wide1_1_matched_as_text
        assert_eq!(ca2rxu("WIDE1-10,WIDE2-1"), None);
        assert_eq!(strict("WIDE1-10*,WIDE2-1"), some("WIDE1-10*,ED4OXI-10*"));
        assert_eq!(ca2rxu("EA4BBB*,WIDE1-1*,WIDE2-1"), None);
        assert_eq!(
            strict("EA4BBB*,WIDE1-1*,WIDE2-1"),
            some("EA4BBB*,WIDE1-1*,ED4OXI-10*")
        );

        // wide2_ignores_open_hops
        assert_eq!(ca2rxu("EA4BBB,WIDE2-1"), some("EA4BBB,ED4OXI-10*"));
        assert_eq!(strict("EA4BBB,WIDE2-1"), None);
        assert_eq!(strict("EA4BBB*,WIDE2-1"), some("EA4BBB*,ED4OXI-10*"));

        // wide2_1_taken_first
        assert_eq!(ca2rxu("WIDE2-2,WIDE2-1"), some("WIDE2-2,ED4OXI-10*"));
        assert_eq!(
            strict("WIDE2-2,WIDE2-1"),
            some("ED4OXI-10*,WIDE2-1,WIDE2-1")
        );

        // The plain cases are the same either way.
        for path in ["WIDE1-1", "WIDE1-1,WIDE2-1", "WIDE2-1", "WIDE2-2"] {
            assert_eq!(strict(path), ca2rxu(path), "{path}");
        }
        for path in ["WIDE1-1*", "EA4BBB*,WIDE1-1", "WIDE2-1*", "WIDE2-3"] {
            assert_eq!(strict(path), None, "{path}");
        }
        assert_eq!(
            strict_path_after(Mode::OwnCall, "EA4BBB*,ED4OXI-10"),
            some("EA4BBB*,ED4OXI-10*")
        );
    }

    #[test]
    fn letter_only_and_tactical_senders() {
        let packet = "METEO>APLRG1,WIDE1-1:>x";
        let mut digi: Digipeater = Digipeater::new(mycall(), Mode::Wide1);
        // CA2RXU's check lets a five-letter name pass.
        assert!(repeat(&mut digi, packet, 0).is_ok());

        let mut digi: Digipeater = Digipeater::new(mycall(), Mode::Wide1);
        digi.compat = Compat::STRICT;
        assert_eq!(repeat(&mut digi, packet, 0), Err(Skip::InvalidSender));
        assert!(repeat(&mut digi, "EA4AAA>APLRG1,WIDE1-1:>x", 0).is_ok());

        // A digipeater under a tactical callsign repeats any sender.
        digi.repeat_any_sender = true;
        assert!(repeat(&mut digi, packet, 0).is_ok());
        assert!(repeat(&mut digi, "MET10>APLRG1,WIDE1-1:>x", 0).is_ok());
    }

    #[test]
    fn the_whole_frame_is_kept() {
        let mut digi: Digipeater = Digipeater::new(mycall(), Mode::Wide1);
        assert_eq!(
            repeat(
                &mut digi,
                "EA4AAA-7>APLRT1,WIDE1-1,WIDE2-1:=/6/Y`QG2.[8NGhola: {x",
                0
            ),
            Ok(String::from(
                "EA4AAA-7>APLRT1,ED4OXI-10*,WIDE2-1:=/6/Y`QG2.[8NGhola: {x"
            ))
        );
    }

    #[test]
    fn nogate_own_and_invalid_senders() {
        let mut digi: Digipeater = Digipeater::new(mycall(), Mode::Wide2);
        assert_eq!(
            repeat(&mut digi, "EA4AAA-7>APLRT1,WIDE1-1,NOGATE:>x", 0),
            Err(Skip::NoGate)
        );
        // RFONLY keeps a packet off APRS-IS; it is still digipeated.
        assert_eq!(
            repeat(&mut digi, "EA4AAA-7>APLRT1,WIDE1-1,RFONLY:>x", 0),
            Ok(String::from("EA4AAA-7>APLRT1,ED4OXI-10*,RFONLY:>x"))
        );
        assert_eq!(
            repeat(&mut digi, "ED4OXI-10>APLRG1,WIDE1-1:>mine", 0),
            Err(Skip::OwnPacket)
        );
        // Another SSID of the same callsign is another station.
        assert!(repeat(&mut digi, "ED4OXI-7>APLRT1,WIDE1-1:>tracker", 0).is_ok());
        assert_eq!(
            repeat(&mut digi, "MET10>APLRG1,WIDE1-1:>x", 0),
            Err(Skip::InvalidSender)
        );
        digi.mode = Mode::Off;
        assert_eq!(
            repeat(&mut digi, "EA4AAA-7>APLRT1,WIDE1-1:>y", 0),
            Err(Skip::Off)
        );
    }

    #[test]
    fn third_party_packets_count_by_their_inner_sender() {
        let mut digi: Digipeater = Digipeater::new(mycall(), Mode::Wide1);
        let wrapped = "EA4GGG-10>APLRG1,WIDE1-1:}EB1ZZZ>APRS,TCPIP,EA4GGG-10*::EA4AAA-7 :hi{5";
        assert_eq!(
            repeat(&mut digi, wrapped, 0),
            Ok(String::from(
                "EA4GGG-10>APLRG1,ED4OXI-10*:}EB1ZZZ>APRS,TCPIP,EA4GGG-10*::EA4AAA-7 :hi{5"
            ))
        );
        // The same inner packet through another iGate is a duplicate.
        let other = "EA4HHH-10>APLRG1,WIDE1-1:}EB1ZZZ>APRS,TCPIP,EA4HHH-10*::EA4AAA-7 :hi{5";
        assert_eq!(repeat(&mut digi, other, 1000), Err(Skip::Duplicate));
        // Our own packet coming back wrapped.
        let ours = "EA4GGG-10>APLRG1,WIDE1-1:}ED4OXI-10>APLRG1,TCPIP,EA4GGG-10*:>x";
        assert_eq!(repeat(&mut digi, ours, 0), Err(Skip::OwnPacket));
        // The outer sender's shape is not checked for third-party packets.
        let tactical = "MET10>APLRG1,WIDE1-1:}EB1YYY>APRS,TCPIP,MET10*:>x";
        assert!(repeat(&mut digi, tactical, 0).is_ok());
    }

    /// Review M-14e: a `>` only in the text after the colon is no inner
    /// header.
    #[test]
    fn third_party_header_ends_at_its_colon() {
        assert_eq!(
            third_party(b"}EB1ZZZ>APRS,TCPIP*::EA4AAA-7 :a>b"),
            Some((&b"EB1ZZZ"[..], &b":EA4AAA-7 :a>b"[..]))
        );
        assert_eq!(third_party(b"}EB1ZZZ:a>b"), None);
    }

    #[test]
    fn duplicates_are_dropped_for_25_seconds() {
        let mut digi: Digipeater = Digipeater::new(mycall(), Mode::Wide1);
        let packet = "EA4AAA-7>APLRT1,WIDE1-1:>hola";
        assert!(repeat(&mut digi, packet, 1_000).is_ok());
        assert_eq!(repeat(&mut digi, packet, 1_001), Err(Skip::Duplicate));
        // Another path or data type identifier, same sender and text.
        assert_eq!(
            repeat(&mut digi, "EA4AAA-7>APLRT1,EA4BBB*,WIDE2-1:>hola", 20_000),
            Err(Skip::Duplicate)
        );
        assert_eq!(repeat(&mut digi, packet, 26_000), Err(Skip::Duplicate));
        // Strictly more than 25 s after the first one, which is the only one
        // noted: duplicates do not renew the entry.
        assert!(repeat(&mut digi, packet, 26_001).is_ok());
        // Other text or other sender: not a duplicate.
        assert!(repeat(&mut digi, "EA4AAA-7>APLRT1,WIDE1-1:>hola2", 26_002).is_ok());
        assert!(repeat(&mut digi, "EA4AAA-8>APLRT1,WIDE1-1:>hola", 26_003).is_ok());
    }

    #[test]
    fn a_frame_we_do_not_repeat_still_blocks_its_copy() {
        let mut digi: Digipeater = Digipeater::new(mycall(), Mode::Wide1);
        // Heard direct with no hop for us, then again via another digi.
        assert_eq!(
            repeat(&mut digi, "EA4AAA-7>APLRT1,WIDE2-1:>hola", 0),
            Err(Skip::NoHop)
        );
        assert_eq!(
            repeat(&mut digi, "EA4AAA-7>APLRT1,WIDE1-1:>hola", 5_000),
            Err(Skip::Duplicate)
        );
    }

    #[test]
    fn duplicate_cache_window_and_capacity() {
        let mut cache: DuplicateCache<4> = DuplicateCache::new();
        for hash in 0..4 {
            assert!(!cache.check_and_note(hash, hash * 100));
        }
        assert!(cache.check_and_note(0, 500));
        // Full of fresh entries: the oldest (hash 0) makes room.
        assert!(!cache.check_and_note(4, 600));
        assert!(!cache.check_and_note(0, 700));
        assert!(cache.check_and_note(2, 800));
        assert!(cache.check_and_note(3, 800));
        assert!(cache.check_and_note(4, 800));
        // All expire.
        assert!(!cache.check_and_note(4, 600 + DUPLICATE_WINDOW_MS + 1));

        // The millisecond clock may wrap.
        let mut cache: DuplicateCache<4> = DuplicateCache::default();
        assert!(!cache.check_and_note(7, u32::MAX - 10));
        assert!(cache.check_and_note(7, 20));
        assert!(cache.check_and_note(7, DUPLICATE_WINDOW_MS - 11));
        assert!(!cache.check_and_note(7, DUPLICATE_WINDOW_MS - 10));
    }

    #[test]
    fn hash_is_djb2_as_ca2rxu() {
        // h = 5381; h = h * 33 + byte.
        assert_eq!(packet_hash(b"", b""), 5381);
        assert_eq!(packet_hash(b"a", b""), 5381 * 33 + 97);
        assert_eq!(packet_hash(b"a", b"b"), (5381 * 33 + 97) * 33 + 98);
        assert_eq!(packet_hash(b"ab", b""), packet_hash(b"a", b"b"));
    }

    #[test]
    fn callsign_shapes() {
        for valid in [
            "EA4ABC",
            "ED4OXI",
            "ED4OXI-10",
            "CA2RXU",
            "N0CALL",
            "DL1ABC",
            "OE5BPA",
            "A0AA",
            "AA0A",
            "EA4AB",
            "R0AAA",
            "R0AAAA",
            "2E0ABC",
            "9A1AA",
            "WLNK-1",
            "F4ABC",
            // Loose, as CA2RXU: all-letter names pass.
            "METEO",
            "NOGATE",
        ] {
            let address = Address::parse(valid.as_bytes()).unwrap();
            assert!(looks_like_callsign(&address), "{valid}");
        }
        for invalid in [
            "A", "EA4", "WIDE1", "WIDE2", "MET10", "EA4AB1", "EA4A1B", "AB12C", "123456",
        ] {
            let address = Address::parse(invalid.as_bytes()).unwrap();
            assert!(!looks_like_callsign(&address), "{invalid}");
        }
    }
}
