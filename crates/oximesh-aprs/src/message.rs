// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Messages, acknowledgements and rejections (APRS101 ch. 14), and status
//! reports (ch. 16).
//!
//! `:ADDRESSEE:text{id` with the addressee padded to nine characters, as
//! CA2RXU builds it (`APRSPacketLib_messages.cpp`, `generateMessagePacket`
//! and `formatAddressee`). The acknowledgement repeats everything after the
//! last `{` behind `ack` (`generateAckMessage`), which also covers the
//! APRS 1.2 reply-ack form `{MM}AA`.

use crate::text::{is_info_byte, trim_end, Writer};
use crate::Error;

/// The longest message text (APRS101 ch. 14).
///
/// CA2RXU's `generateMessagePacket` has no limit. The specification has, and
/// other stations may cut or drop longer texts, so the limit is kept here
/// (decision 2026-12-07: follow CA2RXU unless it conflicts with the APRS
/// specification).
pub const MAX_TEXT_LEN: usize = 67;

/// The longest message number, counting the reply-ack form `MM}AA`.
pub const MAX_ID_LEN: usize = 5;

/// A decoded message packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message<'a> {
    /// The station, group or bulletin name it is for, without padding.
    pub addressee: &'a [u8],
    /// What it carries.
    pub content: MessageContent<'a>,
}

/// The three kinds of message packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageContent<'a> {
    /// A text; `id` is present when the sender wants an acknowledgement.
    Text {
        /// The message text.
        text: &'a [u8],
        /// The message number to acknowledge.
        id: Option<&'a [u8]>,
    },
    /// `ackNNN`: the addressee's message `NNN` arrived.
    Ack(&'a [u8]),
    /// `rejNNN`: the addressee's message `NNN` was refused.
    Reject(&'a [u8]),
}

/// Decodes what follows the `:` data type identifier.
pub(crate) fn decode(body: &[u8]) -> Option<Message<'_>> {
    let (addressee, rest) = body.split_at_checked(9)?;
    let rest = rest.strip_prefix(b":")?;
    let addressee = trim_end(addressee);
    if addressee.is_empty() {
        return None;
    }
    let reply = |prefix: &[u8]| {
        rest.strip_prefix(prefix)
            .map(trim_end)
            .filter(|id| is_id(id))
    };
    let content = if let Some(id) = reply(b"ack") {
        MessageContent::Ack(id)
    } else if let Some(id) = reply(b"rej") {
        MessageContent::Reject(id)
    } else {
        split_id(rest)
    };
    Some(Message { addressee, content })
}

/// Splits `text{id` at the last `{`; text with no valid number stays whole.
fn split_id(rest: &[u8]) -> MessageContent<'_> {
    let split = rest
        .iter()
        .rposition(|&byte| byte == b'{')
        .and_then(|brace| Some((rest.get(..brace)?, trim_end(rest.get(brace + 1..)?))))
        .filter(|(_, id)| is_id(id));
    match split {
        Some((text, id)) => MessageContent::Text { text, id: Some(id) },
        None => MessageContent::Text {
            text: rest,
            id: None,
        },
    }
}

/// One to five letters and digits; `}` for reply-acks.
fn is_id(id: &[u8]) -> bool {
    (1..=MAX_ID_LEN).contains(&id.len())
        && id
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'}')
}

/// Writes the information field of a text message; returns the length.
///
/// `id` asks the addressee for an acknowledgement. The text may not hold
/// `{`, which starts the number, and is at most [`MAX_TEXT_LEN`] bytes.
/// CA2RXU checks neither; both are rules of APRS101 ch. 14, and a `{` in the
/// text would be read as a message number by the receiver (CA2RXU's tracker
/// cuts the text at the first `{`).
pub fn write_message(
    addressee: &[u8],
    text: &[u8],
    id: Option<&[u8]>,
    out: &mut [u8],
) -> Result<usize, Error> {
    let text_ok =
        text.len() <= MAX_TEXT_LEN && text.iter().all(|&byte| is_info_byte(byte) && byte != b'{');
    if !text_ok || id.is_some_and(|id| !is_id(id)) {
        return Err(Error::Message);
    }
    let mut writer = Writer::new(out);
    write_addressee(&mut writer, addressee)?;
    writer.extend(text)?;
    if let Some(id) = id {
        writer.push(b'{')?;
        writer.extend(id)?;
    }
    Ok(writer.len())
}

/// Writes the acknowledgement of message `id` from `addressee`.
pub fn write_ack(addressee: &[u8], id: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    write_reply(addressee, b"ack", id, out)
}

/// Writes the rejection of message `id` from `addressee`.
pub fn write_reject(addressee: &[u8], id: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    write_reply(addressee, b"rej", id, out)
}

fn write_reply(addressee: &[u8], word: &[u8], id: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    if !is_id(id) {
        return Err(Error::Message);
    }
    let mut writer = Writer::new(out);
    write_addressee(&mut writer, addressee)?;
    writer.extend(word)?;
    writer.extend(id)?;
    Ok(writer.len())
}

/// `:ADDRESSEE:` with the name padded to nine characters.
fn write_addressee(writer: &mut Writer<'_>, addressee: &[u8]) -> Result<(), Error> {
    let valid = (1..=9).contains(&addressee.len())
        && addressee
            .iter()
            .all(|&byte| byte.is_ascii_graphic() && byte != b':');
    if !valid {
        return Err(Error::Message);
    }
    writer.push(b':')?;
    writer.extend(addressee)?;
    for _ in addressee.len()..9 {
        writer.push(b' ')?;
    }
    writer.push(b':')
}

/// Writes the information field of a status report, `>text`; returns the
/// length.
pub fn write_status(text: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    if !text.iter().copied().all(is_info_byte) {
        return Err(Error::Info);
    }
    let mut writer = Writer::new(out);
    writer.push(b'>')?;
    writer.extend(text)?;
    Ok(writer.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text<'a>(text: &'a [u8], id: Option<&'a [u8]>) -> MessageContent<'a> {
        MessageContent::Text { text, id }
    }

    #[test]
    fn specification_examples() {
        // APRS101 ch. 14 examples (quoted from memory).
        let message = decode(b"WU2Z     :Testing").unwrap();
        assert_eq!(message.addressee, b"WU2Z");
        assert_eq!(message.content, text(b"Testing", None));

        let message = decode(b"WU2Z     :Testing{003").unwrap();
        assert_eq!(message.content, text(b"Testing", Some(b"003")));

        let message = decode(b"KB2ICI-14:ack003").unwrap();
        assert_eq!(message.addressee, b"KB2ICI-14");
        assert_eq!(message.content, MessageContent::Ack(b"003"));

        let message = decode(b"KB2ICI-14:rej003").unwrap();
        assert_eq!(message.content, MessageContent::Reject(b"003"));
    }

    #[test]
    fn message_numbers() {
        let content = |body: &'static [u8]| decode(body).unwrap().content;
        // CA2RXU's tracker numbers its messages 1 to 999 (msg_utils.cpp).
        assert_eq!(content(b"ED4OXI-7 :hola{1"), text(b"hola", Some(b"1")));
        assert_eq!(content(b"ED4OXI-7 :hola{999 "), text(b"hola", Some(b"999")));
        // Reply-ack, as in the comment of CA2RXU's generateAckMessage.
        assert_eq!(
            content(b"ED4OXI-7 :hola{MM}AA"),
            text(b"hola", Some(b"MM}AA"))
        );
        assert_eq!(
            content(b"ED4OXI-7 :ackMM}AA"),
            MessageContent::Ack(b"MM}AA")
        );
        // The last '{' counts.
        assert_eq!(content(b"ED4OXI-7 :a{b{12"), text(b"a{b", Some(b"12")));
        // Not a number: the text stays whole.
        assert_eq!(content(b"ED4OXI-7 :a{"), text(b"a{", None));
        assert_eq!(content(b"ED4OXI-7 :a{123456"), text(b"a{123456", None));
        assert_eq!(content(b"ED4OXI-7 :a{1 2"), text(b"a{1 2", None));
        // "ack" as a word of an ordinary text.
        assert_eq!(content(b"ED4OXI-7 :ack"), text(b"ack", None));
        assert_eq!(
            content(b"ED4OXI-7 :acknowledged"),
            text(b"acknowledged", None)
        );
        assert_eq!(content(b"ED4OXI-7 :ack 12"), text(b"ack 12", None));
        assert_eq!(content(b"ED4OXI-7 :"), text(b"", None));
    }

    #[test]
    fn malformed_messages() {
        assert_eq!(decode(b""), None);
        assert_eq!(decode(b"ED4OXI-7:hola"), None);
        assert_eq!(decode(b"ED4OXI-7  hola"), None);
        assert_eq!(decode(b"         :hola"), None);
    }

    #[test]
    fn written_messages_decode_again() {
        let mut out = [0u8; 96];
        let len = write_message(b"EA4AAA", b"hola Madrid", Some(b"42"), &mut out).unwrap();
        assert_eq!(&out[..len], b":EA4AAA   :hola Madrid{42");
        let message = decode(&out[1..len]).unwrap();
        assert_eq!(message.addressee, b"EA4AAA");
        assert_eq!(message.content, text(b"hola Madrid", Some(b"42")));

        let len = write_message(b"EA4AAA-15", b"x", None, &mut out).unwrap();
        assert_eq!(&out[..len], b":EA4AAA-15:x");

        let len = write_ack(b"EA4AAA", b"42", &mut out).unwrap();
        assert_eq!(&out[..len], b":EA4AAA   :ack42");
        assert_eq!(
            decode(&out[1..len]).unwrap().content,
            MessageContent::Ack(b"42")
        );

        let len = write_reject(b"EA4AAA", b"42", &mut out).unwrap();
        assert_eq!(&out[..len], b":EA4AAA   :rej42");
    }

    #[test]
    fn message_limits() {
        let mut out = [0u8; 96];
        let longest = [b'x'; MAX_TEXT_LEN];
        assert_eq!(write_message(b"EA4AAA", &longest, None, &mut out), Ok(78));
        assert_eq!(
            write_message(b"EA4AAA", &[b'x'; MAX_TEXT_LEN + 1], None, &mut out),
            Err(Error::Message)
        );
        for (addressee, text, id) in [
            (&b""[..], &b"x"[..], None),
            (b"EA4AAA-150", b"x", None),
            (b"EA4:AA", b"x", None),
            (b"EA4 AA", b"x", None),
            (b"EA4AAA", b"a{b", None),
            (b"EA4AAA", b"a\nb", None),
            (b"EA4AAA", b"x", Some(&b""[..])),
            (b"EA4AAA", b"x", Some(b"123456")),
            (b"EA4AAA", b"x", Some(b"1 2")),
        ] {
            assert_eq!(
                write_message(addressee, text, id, &mut out),
                Err(Error::Message)
            );
        }
        assert_eq!(write_ack(b"EA4AAA", b"", &mut out), Err(Error::Message));
        assert_eq!(
            write_message(b"EA4AAA", b"hola", None, &mut [0u8; 12]),
            Err(Error::NoSpace)
        );
    }

    #[test]
    fn status_report() {
        let mut out = [0u8; 32];
        // APRS101 ch. 16 example (from memory): ">Net Control Center".
        let len = write_status(b"Net Control Center", &mut out).unwrap();
        assert_eq!(&out[..len], b">Net Control Center");
        assert_eq!(write_status(b"a\x07", &mut out), Err(Error::Info));
        assert_eq!(write_status(b"abc", &mut [0u8; 3]), Err(Error::NoSpace));
    }
}
