// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The information field: what a frame says, by its data type identifier.
//!
//! Decoded: position reports (`!`, `=`, `/`, `@`), status (`>`), messages
//! (`:`), objects (`;`) and items (`)`), and the third-party wrapper (`}`)
//! an iGate puts around packets it sends from APRS-IS to RF.
//!
//! Everything else is handed back whole as [`Info::Unsupported`]: Mic-E
//! (`` ` `` and `'`), telemetry (`T#`), weather without a position, queries
//! and user-defined data. A known type that does not parse is also
//! `Unsupported`; the frame is still a valid frame and may be digipeated.

use crate::message::{self, Message};
use crate::position::{self, Position};
use crate::text::trim_end;

/// An object or item: a position reported on behalf of something else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Object<'a> {
    /// The object's name, without padding (objects: up to 9 characters;
    /// items: 3 to 9).
    pub name: &'a [u8],
    /// `false` when the report kills the object.
    pub live: bool,
    /// Where it is. Objects carry a timestamp, items do not.
    pub position: Position<'a>,
}

/// A decoded information field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Info<'a> {
    /// A position report.
    Position(Position<'a>),
    /// A status report: the text after `>`.
    Status(&'a [u8]),
    /// A message, acknowledgement or rejection.
    Message(Message<'a>),
    /// An object report (`;`).
    Object(Object<'a>),
    /// An item report (`)`).
    Item(Object<'a>),
    /// A third-party packet: the inner TNC2 line after `}`. Its header may
    /// hold `q` constructs and `TCPIP`, so it is not validated here.
    ThirdParty(&'a [u8]),
    /// Any other type, or a field that does not parse: the whole field.
    Unsupported(&'a [u8]),
}

impl<'a> Info<'a> {
    /// Decodes an information field ([`crate::Frame::info`]).
    pub fn decode(info: &'a [u8]) -> Self {
        let Some((&dti, body)) = info.split_first() else {
            return Self::Unsupported(info);
        };
        let decoded = match dti {
            b'!' | b'=' | b'/' | b'@' => position::decode_report(dti, body).map(Self::Position),
            b'>' => Some(Self::Status(body)),
            b':' => message::decode(body).map(Self::Message),
            b';' => decode_object(body).map(Self::Object),
            b')' => decode_item(body).map(Self::Item),
            b'}' => Some(Self::ThirdParty(body)),
            _ => None,
        };
        decoded.unwrap_or(Self::Unsupported(info))
    }
}

/// `;NAME_____*DDHHMMz` and a position (APRS101 ch. 11).
fn decode_object(body: &[u8]) -> Option<Object<'_>> {
    let (name, rest) = body.split_at_checked(9)?;
    let (&state, rest) = rest.split_first()?;
    let live = match state {
        b'*' => true,
        b'_' => false,
        _ => return None,
    };
    let (timestamp, rest) = position::split_timestamp(rest)?;
    let mut position = position::decode_body(rest)?;
    position.timestamp = Some(timestamp);
    Some(Object {
        name: trim_end(name),
        live,
        position,
    })
}

/// `)NAME!` or `)NAME_` and a position; the name is 3 to 9 characters and
/// holds neither `!` nor `_` (APRS101 ch. 11).
fn decode_item(body: &[u8]) -> Option<Object<'_>> {
    let end = body
        .iter()
        .take(10)
        .position(|&byte| matches!(byte, b'!' | b'_'))?;
    if end < 3 {
        return None;
    }
    let (name, rest) = body.split_at_checked(end)?;
    let (&state, rest) = rest.split_first()?;
    Some(Object {
        name,
        live: state == b'!',
        position: position::decode_body(rest)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::MessageContent;
    use crate::Frame;

    #[test]
    fn each_type_is_recognised() {
        assert!(matches!(
            Info::decode(b"!4903.50N/07201.75W-Test"),
            Info::Position(position) if position.comment == b"Test"
        ));
        assert_eq!(Info::decode(b">On the air"), Info::Status(b"On the air"));
        assert_eq!(Info::decode(b">"), Info::Status(b""));
        assert!(matches!(
            Info::decode(b":ED4OXI-7 :ack7"),
            Info::Message(message) if message.content == MessageContent::Ack(b"7")
        ));
    }

    #[test]
    fn object_and_item() {
        // APRS101 ch. 11 examples (quoted from memory).
        let Info::Object(object) = Info::decode(b";LEADER   *092345z4903.50N/07201.75W>088/036")
        else {
            panic!("not an object");
        };
        assert_eq!(object.name, b"LEADER");
        assert!(object.live);
        assert_eq!(object.position.timestamp, Some(&b"092345z"[..]));
        assert_eq!(object.position.latitude_e7, 490_583_333);
        assert_eq!(object.position.course_deg, Some(88));

        let Info::Object(object) = Info::decode(b";LEADER   _092345z4903.50N/07201.75W>") else {
            panic!("not an object");
        };
        assert!(!object.live);

        let Info::Item(item) = Info::decode(b")AID #2!4903.50N/07201.75WA") else {
            panic!("not an item");
        };
        assert_eq!(item.name, b"AID #2");
        assert!(item.live);
        assert_eq!(item.position.symbol_code, b'A');
        assert_eq!(item.position.timestamp, None);

        let Info::Item(item) = Info::decode(b")AID #2_4903.50N/07201.75WA") else {
            panic!("not an item");
        };
        assert!(!item.live);

        // A compressed position inside an object.
        let Info::Object(object) = Info::decode(b";CAR      *092345z/5L!!<*e7>7P[") else {
            panic!("not an object");
        };
        assert!(object.position.compressed);
        assert_eq!(object.position.course_deg, Some(88));
    }

    #[test]
    fn third_party_gives_the_inner_packet() {
        // The form CA2RXU's iGate sends from APRS-IS to RF
        // (aprs_is_utils.cpp: "}" + sender + ">" + tocall + ",TCPIP," +
        // callsign + "*:" + message).
        let frame = Frame::parse_tnc2(
            b"EA4AAA-10>APLRG1,WIDE1-1:}EB1ZZZ>APRS,TCPIP,EA4AAA-10*::ED4OXI-7 :hi{5",
        )
        .unwrap();
        let Info::ThirdParty(inner) = Info::decode(frame.info) else {
            panic!("not third-party");
        };
        let inner = Frame::parse_tnc2(inner).unwrap();
        assert!(inner.source.is(b"EB1ZZZ", 0));
        assert!(matches!(Info::decode(inner.info), Info::Message(_)));
    }

    #[test]
    fn unsupported_and_malformed_fields_come_back_whole() {
        for info in [
            &b""[..],
            b"`(_fn\"Oj/",
            b"T#005,199,000,255,073,123,01101001",
            b"_10090556c220s004g005t077",
            b"?APRS?",
            b"{userdefined",
            b"!not a position",
            b":short:x",
            b";LEADER   x092345z4903.50N/07201.75W>",
            b";LEADER   *0923454903.50N/07201.75W>",
            b")AB!4903.50N/07201.75WA",
            b")TOOLONGNAME!4903.50N/07201.75WA",
            b")AID #2!",
        ] {
            assert_eq!(Info::decode(info), Info::Unsupported(info), "{info:?}");
        }
    }
}
