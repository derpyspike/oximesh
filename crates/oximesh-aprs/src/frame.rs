// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The LoRa-APRS frame: three prefix bytes and a TNC2 text line.
//!
//! CA2RXU transmits `"\x3c\xff\x01" + packet` and on receive only looks at
//! packets whose first three bytes are that prefix
//! (`LoRa_APRS_iGate/src/lora_utils.cpp`, `sendNewPacket` and
//! `receivePacket`). It does not validate the header any further: the fields
//! are whatever lies between the first `>`, the first `,` and the first `:`
//! (`APRSPacketLib::processReceivedPacket`).
//!
//! So there are two parsers:
//!
//! - [`RawFrame`] splits a packet exactly as CA2RXU does and accepts what it
//!   accepts: lower-case callsigns, tactical names of any length, letter
//!   SSIDs, `q` constructs. For a radio that only listens to APRS
//!   (STANDALONE), to show everything a CA2RXU station would show.
//! - [`Frame`] is strict, because [`is_aprs`] has to tell APRS apart from
//!   other protocols on a shared tier, and because only such a frame can be
//!   written as AX.25 for a KISS app or digipeated:
//!
//! - callsigns are 1 to 6 characters of `A-Z` and `0-9` (AX.25 address rules);
//! - an SSID is `-0` to `-15`, digits only, no leading zero. CA2RXU's
//!   `Utils::callsignIsValid` accepts the same digit-only form; the
//!   alphanumeric SSIDs seen on APRS-IS (`-DP`, `-WX`) cannot be put into an
//!   AX.25 address and are refused;
//! - the path has at most eight elements (the AX.25 digipeater limit), each a
//!   callsign with an optional SSID and an optional trailing `*`;
//! - the information field is not empty and holds no byte below `0x1C`.
//!   Bytes from `0x80` up are allowed: comments and messages carry UTF-8
//!   (owner's decision, 2026-12-07), and Mic-E data uses `0x1C..=0x7F`.

use heapless::Vec;

use crate::text::{is_info_byte, parse_decimal, Writer};
use crate::Error;

/// The bytes before the TNC2 text of every LoRa-APRS packet (`"<\xff\x01"`).
pub const PREFIX: [u8; 3] = [0x3C, 0xFF, 0x01];

/// The largest LoRa payload, prefix included.
pub const MAX_LORA_LEN: usize = 255;

/// The most path elements a frame may carry (AX.25 allows eight digipeaters).
pub const MAX_PATH: usize = 8;

/// The destination callsign ("tocall") OxiMesh sends. **Provisional.**
///
/// `APZ???` is the experimental range of the APRS device identifier
/// registry (`aprsorg/aprs-deviceid`, `ALLOCATING.md`: "a random unallocated
/// identifier in the experimental APZ??? range can be used" for
/// development). `APZOXI` was not allocated in `tocalls.yaml` on 2026-12-07.
/// Before a release the developer asks for an own identifier with an issue
/// in that repository and this constant changes. CA2RXU's firmware uses its
/// registered `APLRT1` (tracker) and `APLRG1` (iGate).
pub const TOCALL: &[u8] = b"APZOXI";

/// A callsign with its SSID, as used for source, destination and path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    /// Padded with spaces to six bytes.
    call: [u8; 6],
    ssid: u8,
}

impl Address {
    /// An address from a callsign (1 to 6 of `A-Z0-9`) and an SSID (0 to 15).
    pub fn new(call: &[u8], ssid: u8) -> Result<Self, Error> {
        let valid = |byte: &u8| byte.is_ascii_uppercase() || byte.is_ascii_digit();
        if call.is_empty() || call.len() > 6 || !call.iter().all(valid) {
            return Err(Error::Callsign);
        }
        if ssid > 15 {
            return Err(Error::Ssid);
        }
        let mut padded = [b' '; 6];
        for (slot, &byte) in padded.iter_mut().zip(call) {
            *slot = byte;
        }
        Ok(Self { call: padded, ssid })
    }

    /// Parses `CALL` or `CALL-SSID`.
    pub fn parse(text: &[u8]) -> Result<Self, Error> {
        let mut parts = text.splitn(2, |&byte| byte == b'-');
        let call = parts.next().unwrap_or(&[]);
        let ssid = match parts.next() {
            None => 0,
            // "-07" is refused like CA2RXU's callsignIsValid does.
            Some([b'0', _]) => return Err(Error::Ssid),
            Some(digits) if digits.len() <= 2 => parse_decimal(digits)
                .and_then(|ssid| u8::try_from(ssid).ok())
                .ok_or(Error::Ssid)?,
            Some(_) => return Err(Error::Ssid),
        };
        Self::new(call, ssid)
    }

    /// The callsign without its SSID.
    pub fn call(&self) -> &[u8] {
        let len = self.call.iter().position(|&byte| byte == b' ');
        self.call.get(..len.unwrap_or(6)).unwrap_or(&self.call)
    }

    /// The SSID, 0 when the text form has none.
    pub fn ssid(&self) -> u8 {
        self.ssid
    }

    /// Whether this is `call` with `ssid`.
    pub fn is(&self, call: &[u8], ssid: u8) -> bool {
        self.call() == call && self.ssid == ssid
    }

    /// Writes `CALL` or `CALL-SSID` into `out`; returns the length.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, Error> {
        let mut writer = Writer::new(out);
        self.write_to(&mut writer)?;
        Ok(writer.len())
    }

    pub(crate) fn write_to(&self, writer: &mut Writer<'_>) -> Result<(), Error> {
        writer.extend(self.call())?;
        if self.ssid > 0 {
            writer.push(b'-')?;
            writer.decimal(u32::from(self.ssid), if self.ssid > 9 { 2 } else { 1 })?;
        }
        Ok(())
    }
}

/// One element of the digipeater path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathEntry {
    /// The digipeater or alias (`WIDE1-1`, `NOGATE`, a callsign).
    pub address: Address,
    /// Whether it carries the `*` mark: this hop has been used.
    pub used: bool,
}

impl PathEntry {
    /// An entry that has not been used yet.
    pub fn new(address: Address) -> Self {
        Self {
            address,
            used: false,
        }
    }

    fn parse(text: &[u8]) -> Result<Self, Error> {
        let (text, used) = match text.split_last() {
            Some((b'*', rest)) => (rest, true),
            _ => (text, false),
        };
        let address = Address::parse(text).map_err(|_| Error::Path)?;
        Ok(Self { address, used })
    }
}

/// The digipeater path of a frame.
pub type Path = Vec<PathEntry, MAX_PATH>;

/// A parsed frame; the information field is borrowed from the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    /// The sending station.
    pub source: Address,
    /// The destination, in APRS the "tocall" (`APLRG1`) or Mic-E data.
    pub destination: Address,
    /// The digipeater path, possibly empty.
    pub path: Path,
    /// Everything after the first `:`, starting with the data type
    /// identifier. Never empty.
    pub info: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Parses a LoRa payload: the prefix and a TNC2 line.
    pub fn parse(lora: &'a [u8]) -> Result<Self, Error> {
        if lora.len() > MAX_LORA_LEN {
            return Err(Error::TooLong);
        }
        let text = lora.strip_prefix(&PREFIX).ok_or(Error::Prefix)?;
        Self::parse_tnc2(text)
    }

    /// Parses a TNC2 line (`SOURCE>DEST,PATH:information`) without the LoRa
    /// prefix and without a line ending.
    pub fn parse_tnc2(text: &'a [u8]) -> Result<Self, Error> {
        // Callsigns and paths never hold ':', so the first one ends the header.
        let colon = text.iter().position(|&byte| byte == b':');
        let (header, info) = colon
            .and_then(|colon| Some((text.get(..colon)?, text.get(colon + 1..)?)))
            .ok_or(Error::Header)?;
        let mut sides = header.splitn(2, |&byte| byte == b'>');
        let source = sides.next().unwrap_or(&[]);
        let route = sides.next().ok_or(Error::Header)?;

        let mut hops = route.split(|&byte| byte == b',');
        let source = Address::parse(source)?;
        let destination = Address::parse(hops.next().unwrap_or(&[]))?;
        let mut path = Path::new();
        for hop in hops {
            path.push(PathEntry::parse(hop)?).map_err(|_| Error::Path)?;
        }
        check_info(info)?;
        Ok(Self {
            source,
            destination,
            path,
            info,
        })
    }

    /// Writes the TNC2 line into `out`; returns the length.
    pub fn write_tnc2(&self, out: &mut [u8]) -> Result<usize, Error> {
        let mut writer = Writer::new(out);
        self.write_to(&mut writer)?;
        Ok(writer.len())
    }

    /// Writes the LoRa payload (prefix and TNC2 line) into `out`; returns the
    /// length, at most [`MAX_LORA_LEN`].
    pub fn write_lora(&self, out: &mut [u8]) -> Result<usize, Error> {
        let limit = out.len().min(MAX_LORA_LEN);
        let too_long = out.len() >= MAX_LORA_LEN;
        let mut writer = Writer::new(out.get_mut(..limit).unwrap_or(&mut []));
        let written = writer
            .extend(&PREFIX)
            .and_then(|()| self.write_to(&mut writer));
        match written {
            Ok(()) => Ok(writer.len()),
            // A full 255-byte buffer that still overflows: the frame itself
            // is too long for LoRa, a bigger buffer would not help.
            Err(Error::NoSpace) if too_long => Err(Error::TooLong),
            Err(error) => Err(error),
        }
    }

    fn write_to(&self, writer: &mut Writer<'_>) -> Result<(), Error> {
        check_info(self.info)?;
        self.source.write_to(writer)?;
        writer.push(b'>')?;
        self.destination.write_to(writer)?;
        for entry in &self.path {
            writer.push(b',')?;
            entry.address.write_to(writer)?;
            if entry.used {
                writer.push(b'*')?;
            }
        }
        writer.push(b':')?;
        writer.extend(self.info)
    }

    /// Whether the path holds `call` (any SSID, used or not), for the
    /// `NOGATE`, `RFONLY` and `TCPIP` markers.
    pub fn path_has(&self, call: &[u8]) -> bool {
        self.path.iter().any(|entry| entry.address.call() == call)
    }
}

fn check_info(info: &[u8]) -> Result<(), Error> {
    if info.is_empty() || !info.iter().copied().all(is_info_byte) {
        return Err(Error::Info);
    }
    Ok(())
}

/// Whether a received LoRa payload is a LoRa-APRS frame: the strict check.
///
/// This is the content check for a tier shared with other protocols on the
/// same spreading factor and sync word. It must run **before** the MeshCore
/// check: `0x3C` is a valid MeshCore header byte, and MeshCore's parser
/// accepts many APRS frames. It is true exactly when [`Frame::parse`]
/// succeeds, so everything it lets through has a well-formed header.
///
/// It is stricter than CA2RXU's receiver; see [`RawFrame`] for that one,
/// which is too loose for a shared tier.
pub fn is_aprs(frame: &[u8]) -> bool {
    Frame::parse(frame).is_ok()
}

/// A packet split the way CA2RXU's receiver splits it, with no validation.
///
/// `LoRa_APRS_iGate/src/lora_utils.cpp` (`receivePacket`) and
/// `LoRa_APRS_Tracker/src/msg_utils.cpp` (`checkReceivedMessage`) take every
/// packet that starts with the prefix; `APRSPacketLib::processReceivedPacket`
/// then cuts it at the first `>`, the first `,` and the first `:`. The fields
/// are raw bytes: any case, any length, any character.
///
/// One difference: CA2RXU also carries on with a packet that has no `>` or
/// no `:` and works with empty or garbled fields. Here that is
/// [`Error::Header`], as nothing can be shown or answered.
///
/// Not for a shared tier: behind the prefix, any bytes with a `>` and a
/// later `:` pass (see `tests/shared_tier.rs` for the numbers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawFrame<'a> {
    /// Everything before the first `>`.
    pub source: &'a [u8],
    /// The destination: up to the first `,`.
    pub destination: &'a [u8],
    /// The path as text, commas and `*` included; empty when there is none.
    pub path: &'a [u8],
    /// Everything after the first `:`; may be empty.
    pub info: &'a [u8],
}

impl<'a> RawFrame<'a> {
    /// Splits a LoRa payload: the prefix and a TNC2 line.
    pub fn parse(lora: &'a [u8]) -> Result<Self, Error> {
        Self::parse_tnc2(lora.strip_prefix(&PREFIX).ok_or(Error::Prefix)?)
    }

    /// Splits a TNC2 line without the LoRa prefix.
    pub fn parse_tnc2(text: &'a [u8]) -> Result<Self, Error> {
        let find = |from: &[u8], wanted: u8| from.iter().position(|&byte| byte == wanted);
        let (header, info) = find(text, b':')
            .and_then(|colon| Some((text.get(..colon)?, text.get(colon + 1..)?)))
            .ok_or(Error::Header)?;
        let (source, route) = find(header, b'>')
            .and_then(|end| Some((header.get(..end)?, header.get(end + 1..)?)))
            .ok_or(Error::Header)?;
        // processReceivedPacket: a path exists when the first ',' is past
        // index 2 of "TOCALL,PATH"; otherwise all of it is the tocall.
        let (destination, path) = find(route, b',')
            .filter(|&comma| comma > 2)
            .and_then(|comma| Some((route.get(..comma)?, route.get(comma + 1..)?)))
            .unwrap_or((route, &[]));
        Ok(Self {
            source,
            destination,
            path,
            info,
        })
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec as StdVec;

    use super::*;

    fn lora(text: &[u8]) -> StdVec<u8> {
        [&PREFIX[..], text].concat()
    }

    fn address(text: &str) -> Address {
        Address::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn parses_a_ca2rxu_tracker_beacon() {
        // Shape of LoRa_APRS_Tracker's beacon: generateBase91GPSBeaconPacket
        // gives "CALL>APLRT1,PATH:=" + overlay + base91 data (APRSPacketLib
        // 1.0.10); the position is the Munich vector from its
        // tools/aprs_vectors.json.
        let bytes = lora(b"ED4OXI-7>APLRT1,WIDE1-1:=/6/Y`QG2.[8NGOxiMesh");
        let frame = Frame::parse(&bytes).unwrap();
        assert_eq!(frame.source.call(), b"ED4OXI");
        assert_eq!(frame.source.ssid(), 7);
        assert!(frame.destination.is(b"APLRT1", 0));
        assert_eq!(frame.path.len(), 1);
        assert!(frame.path[0].address.is(b"WIDE1", 1));
        assert!(!frame.path[0].used);
        assert_eq!(frame.info, b"=/6/Y`QG2.[8NGOxiMesh");
        assert!(is_aprs(&bytes));
    }

    #[test]
    fn parses_used_path_marks() {
        let frame = Frame::parse_tnc2(b"EA4AAA>APLRG1,ED4OXI-10*,WIDE2-1,NOGATE:>status").unwrap();
        let path: StdVec<(Address, bool)> =
            frame.path.iter().map(|e| (e.address, e.used)).collect();
        assert_eq!(
            path,
            [
                (address("ED4OXI-10"), true),
                (address("WIDE2-1"), false),
                (address("NOGATE"), false),
            ]
        );
        assert!(frame.path_has(b"NOGATE"));
        assert!(!frame.path_has(b"RFONLY"));
    }

    #[test]
    fn frame_without_path_and_colons_in_the_text() {
        let frame = Frame::parse_tnc2(b"N0CALL>APRS::ED4OXI-7 :hi: there{1").unwrap();
        assert!(frame.path.is_empty());
        assert_eq!(frame.info, b":ED4OXI-7 :hi: there{1");
    }

    #[test]
    fn build_then_parse_gives_the_same_frame() {
        for text in [
            &b"ED4OXI>APLRG1:!4025.00N/00342.00W#"[..],
            b"ED4OXI-15>APLRG1,WIDE1-1,WIDE2-2:>hola",
            b"A>B-1,C*,D-12*,E,F,G,H,I,J:x",
            "EA4AAA-9>APLRT1,ED4OXI*:>Ma\u{f1}ana".as_bytes(),
        ] {
            let frame = Frame::parse_tnc2(text).unwrap();
            let mut out = [0u8; MAX_LORA_LEN];
            let len = frame.write_lora(&mut out).unwrap();
            assert_eq!(&out[..3], &PREFIX);
            assert_eq!(&out[3..len], text);
            assert_eq!(Frame::parse(&out[..len]).unwrap(), frame);
        }
    }

    #[test]
    fn callsign_rules() {
        assert_eq!(Address::parse(b""), Err(Error::Callsign));
        assert_eq!(Address::parse(b"TOOLONG"), Err(Error::Callsign));
        assert_eq!(Address::parse(b"ed4oxi"), Err(Error::Callsign));
        assert_eq!(Address::parse(b"ED4 XI"), Err(Error::Callsign));
        assert_eq!(Address::parse(b"ED4\xD1XI"), Err(Error::Callsign));
        assert_eq!(Address::parse(b"-7"), Err(Error::Callsign));
        assert!(Address::parse(b"A").is_ok());
        assert!(Address::parse(b"ED4OXI").is_ok());
    }

    #[test]
    fn ssid_rules() {
        assert_eq!(address("ED4OXI-0"), address("ED4OXI"));
        assert_eq!(address("ED4OXI-15").ssid(), 15);
        for bad in [
            "ED4OXI-",
            "ED4OXI-16",
            "ED4OXI-07",
            "ED4OXI-00",
            "ED4OXI-123",
            "ED4OXI-DP",
            "ED4OXI-1A",
            "ED4OXI--1",
            "ED4OXI-1-1",
            "ED4OXI-+1",
        ] {
            assert_eq!(Address::parse(bad.as_bytes()), Err(Error::Ssid), "{bad}");
        }
        assert_eq!(Address::new(b"ED4OXI", 16), Err(Error::Ssid));
    }

    #[test]
    fn address_text_round_trip() {
        for text in [
            "A",
            "ED4OXI",
            "ED4OXI-1",
            "ED4OXI-9",
            "ED4OXI-10",
            "WIDE2-2",
        ] {
            let mut out = [0u8; 9];
            let len = address(text).write(&mut out).unwrap();
            assert_eq!(&out[..len], text.as_bytes());
        }
        assert_eq!(
            address("ED4OXI-10").write(&mut [0u8; 8]),
            Err(Error::NoSpace)
        );
    }

    #[test]
    fn malformed_headers_are_refused() {
        let cases: [(&[u8], Error); 14] = [
            (b"", Error::Header),
            (b"ED4OXI>APLRG1", Error::Header),
            (b"ED4OXI:APLRG1>x", Error::Header),
            (b"ED4OXI,APLRG1:x", Error::Header),
            (b">APLRG1:x", Error::Callsign),
            (b"ED4OXI>:x", Error::Callsign),
            (b"ED4OXI>APLRG1*:x", Error::Callsign),
            (b"ED4OXI>APLRG1,:x", Error::Path),
            (b"ED4OXI>APLRG1,WIDE1-1,,WIDE2-1:x", Error::Path),
            (b"ED4OXI>APLRG1,WIDE1-1**:x", Error::Path),
            (b"ED4OXI>APLRG1,qAR,EA4AAA:x", Error::Path),
            (b"ED4OXI>APLRG1,A,B,C,D,E,F,G,H,I:x", Error::Path),
            (b"ED4OXI>APLRG1:", Error::Info),
            (b"ED4OXI>AP>RG1:x", Error::Callsign),
        ];
        for (text, error) in cases {
            assert_eq!(Frame::parse_tnc2(text), Err(error), "{text:?}");
            assert!(!is_aprs(&lora(text)));
        }
    }

    #[test]
    fn information_field_bytes() {
        assert_eq!(
            Frame::parse_tnc2(b"ED4OXI>APLRG1:>line\n"),
            Err(Error::Info)
        );
        assert_eq!(
            Frame::parse_tnc2(b"ED4OXI>APLRG1:>a\x00b"),
            Err(Error::Info)
        );
        // A second prefix inside the text (CA2RXU cuts there) cannot pass.
        assert_eq!(
            Frame::parse_tnc2(b"ED4OXI>APLRG1:>a\x3c\xff\x01b"),
            Err(Error::Info)
        );
        // Mic-E bytes (0x1C..=0x7F) and UTF-8 do.
        assert!(Frame::parse_tnc2(b"ED4OXI>T0RSUV:`\x1c\x1d\x7f>/]").is_ok());
        assert!(Frame::parse_tnc2("ED4OXI>APLRG1:>a\u{f1}o".as_bytes()).is_ok());
    }

    #[test]
    fn prefix_and_length_limits() {
        assert_eq!(Frame::parse(b"ED4OXI>APLRG1:>x"), Err(Error::Prefix));
        assert_eq!(Frame::parse(b"\x3c\xff"), Err(Error::Prefix));
        assert_eq!(Frame::parse(b"\x3c\xff\x02A>B:x"), Err(Error::Prefix));
        assert_eq!(Frame::parse(&PREFIX), Err(Error::Header));

        // Exactly 255 bytes is the longest frame.
        let mut text = b"ED4OXI>APLRG1:>".to_vec();
        text.resize(MAX_LORA_LEN - PREFIX.len(), b'x');
        let longest = lora(&text);
        assert_eq!(longest.len(), MAX_LORA_LEN);
        let frame = Frame::parse(&longest).unwrap();
        let mut out = [0u8; 300];
        assert_eq!(frame.write_lora(&mut out), Ok(MAX_LORA_LEN));
        assert_eq!(&out[..MAX_LORA_LEN], &longest[..]);

        text.push(b'x');
        assert_eq!(Frame::parse(&lora(&text)), Err(Error::TooLong));
        let frame = Frame::parse_tnc2(&text).unwrap();
        assert_eq!(frame.write_lora(&mut out), Err(Error::TooLong));
        assert_eq!(frame.write_lora(&mut [0u8; 40]), Err(Error::NoSpace));
        assert_eq!(frame.write_tnc2(&mut out), Ok(text.len()));
    }

    #[test]
    fn raw_frame_takes_what_ca2rxu_takes() {
        // Strict frames split the same way.
        let bytes = lora(b"ED4OXI-7>APLRT1,WIDE1-1,WIDE2-1:>hola");
        let raw = RawFrame::parse(&bytes).unwrap();
        assert_eq!(raw.source, b"ED4OXI-7");
        assert_eq!(raw.destination, b"APLRT1");
        assert_eq!(raw.path, b"WIDE1-1,WIDE2-1");
        assert_eq!(raw.info, b">hola");

        // Lower case, a tactical name, a letter SSID, a q construct, a line
        // ending: all refused by the strict parser.
        for text in [
            &b"ea4aaa-7>APLRT1,WIDE1-1:>x"[..],
            b"BOMBEROS-MADRID>APLRT1:>x",
            b"EA4AAA-WX>APLRG1,qAR,EA4GGG:>x",
            b"EA4AAA>APLRG1:>x\r\n",
            b"EA4AAA>APLRG1:",
        ] {
            assert!(RawFrame::parse(&lora(text)).is_ok(), "{text:?}");
            assert!(!is_aprs(&lora(text)), "{text:?}");
        }
        let raw = RawFrame::parse_tnc2(b"BOMBEROS-MADRID>APLRT1:>x").unwrap();
        assert_eq!(raw.source, b"BOMBEROS-MADRID");
        assert_eq!((raw.destination, raw.path), (&b"APLRT1"[..], &b""[..]));

        // A destination under three characters swallows the path, as in
        // processReceivedPacket.
        let raw = RawFrame::parse_tnc2(b"EA4AAA>AP,WIDE1-1:>x").unwrap();
        assert_eq!((raw.destination, raw.path), (&b"AP,WIDE1-1"[..], &b""[..]));

        assert_eq!(RawFrame::parse(b"EA4AAA>APLRG1:>x"), Err(Error::Prefix));
        assert_eq!(RawFrame::parse(&lora(b"no header")), Err(Error::Header));
        assert_eq!(
            RawFrame::parse(&lora(b"EA4AAA:APLRG1>x")),
            Err(Error::Header)
        );
    }

    #[test]
    fn provisional_tocall_is_a_valid_experimental_destination() {
        let tocall = Address::parse(TOCALL).unwrap();
        assert!(tocall.call().starts_with(b"APZ"));
        assert_eq!(tocall.ssid(), 0);
    }

    #[test]
    fn writing_checks_the_information_field() {
        let frame = Frame {
            source: address("ED4OXI"),
            destination: address("APLRG1"),
            path: Path::new(),
            info: b"",
        };
        assert_eq!(frame.write_lora(&mut [0u8; 64]), Err(Error::Info));
        let frame = Frame {
            info: b">a\rb",
            ..frame
        };
        assert_eq!(frame.write_tnc2(&mut [0u8; 64]), Err(Error::Info));
    }
}
