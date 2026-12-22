// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The part of MQTT 3.1.1 the C++ firmware's PubSubClient uses: CONNECT
//! with optional username and password, PUBLISH at QoS 0, SUBSCRIBE,
//! PINGREQ and DISCONNECT out; CONNACK, PUBLISH (QoS 0 or 1, which gets a
//! PUBACK), SUBACK and PINGRESP in.
//!
//! Encoders write into a caller's buffer and return the length; the decoder
//! reads one packet from the front of a buffer. No allocation.

#![forbid(unsafe_code)]
#![no_std]

/// Encoding or decoding failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The output buffer is too small.
    BufferFull,
    /// Not a whole packet yet; read more bytes.
    Incomplete,
    /// The bytes are not a packet this client understands.
    Malformed,
}

/// Login of a CONNECT.
#[derive(Clone, Copy, Debug)]
pub struct Connect<'a> {
    /// Client identifier.
    pub client_id: &'a str,
    /// Username, when set.
    pub username: Option<&'a str>,
    /// Password, when set (only sent together with a username).
    pub password: Option<&'a str>,
    /// Keepalive in seconds.
    pub keepalive_secs: u16,
}

struct Writer<'a> {
    out: &'a mut [u8],
    len: usize,
}

impl Writer<'_> {
    fn byte(&mut self, byte: u8) -> Result<(), Error> {
        *self.out.get_mut(self.len).ok_or(Error::BufferFull)? = byte;
        self.len += 1;
        Ok(())
    }

    fn bytes(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let end = self.len + bytes.len();
        self.out
            .get_mut(self.len..end)
            .ok_or(Error::BufferFull)?
            .copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }

    /// A length-prefixed UTF-8 string or binary field.
    fn field(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let len = u16::try_from(bytes.len()).map_err(|_| Error::BufferFull)?;
        self.bytes(&len.to_be_bytes())?;
        self.bytes(bytes)
    }

    /// The variable "remaining length" of the fixed header.
    fn remaining_length(&mut self, mut len: usize) -> Result<(), Error> {
        loop {
            let mut byte = (len % 128) as u8;
            len /= 128;
            if len > 0 {
                byte |= 0x80;
            }
            self.byte(byte)?;
            if len == 0 {
                return Ok(());
            }
        }
    }
}

fn remaining_length_size(len: usize) -> usize {
    match len {
        0..=127 => 1,
        128..=16_383 => 2,
        16_384..=2_097_151 => 3,
        _ => 4,
    }
}

fn packet(
    out: &mut [u8],
    first: u8,
    body_len: usize,
    body: impl FnOnce(&mut Writer) -> Result<(), Error>,
) -> Result<usize, Error> {
    let mut writer = Writer { out, len: 0 };
    writer.byte(first)?;
    writer.remaining_length(body_len)?;
    let start = writer.len;
    body(&mut writer)?;
    debug_assert_eq!(writer.len - start, body_len);
    Ok(writer.len)
}

/// CONNECT, clean session.
pub fn connect(out: &mut [u8], login: &Connect) -> Result<usize, Error> {
    let username = login.username.filter(|name| !name.is_empty());
    let password = username.and(login.password);
    let mut flags = 0x02; // clean session
    let mut len = 10 + 2 + login.client_id.len();
    if let Some(name) = username {
        flags |= 0x80;
        len += 2 + name.len();
    }
    if let Some(password) = password {
        flags |= 0x40;
        len += 2 + password.len();
    }
    packet(out, 0x10, len, |w| {
        w.field(b"MQTT")?;
        w.byte(4)?; // protocol level 3.1.1
        w.byte(flags)?;
        w.bytes(&login.keepalive_secs.to_be_bytes())?;
        w.field(login.client_id.as_bytes())?;
        if let Some(name) = username {
            w.field(name.as_bytes())?;
        }
        if let Some(password) = password {
            w.field(password.as_bytes())?;
        }
        Ok(())
    })
}

/// PUBLISH at QoS 0.
pub fn publish(out: &mut [u8], topic: &str, payload: &[u8], retain: bool) -> Result<usize, Error> {
    let len = 2 + topic.len() + payload.len();
    packet(out, 0x30 | u8::from(retain), len, |w| {
        w.field(topic.as_bytes())?;
        w.bytes(payload)
    })
}

/// Bytes a QoS 0 PUBLISH of this topic and payload takes.
pub fn publish_len(topic: &str, payload_len: usize) -> usize {
    let len = 2 + topic.len() + payload_len;
    1 + remaining_length_size(len) + len
}

/// SUBSCRIBE to one topic filter.
pub fn subscribe(out: &mut [u8], packet_id: u16, filter: &str, qos: u8) -> Result<usize, Error> {
    let len = 2 + 2 + filter.len() + 1;
    packet(out, 0x82, len, |w| {
        w.bytes(&packet_id.to_be_bytes())?;
        w.field(filter.as_bytes())?;
        w.byte(qos.min(1))
    })
}

/// PUBACK for a QoS 1 message we received.
pub fn puback(out: &mut [u8], packet_id: u16) -> Result<usize, Error> {
    packet(out, 0x40, 2, |w| w.bytes(&packet_id.to_be_bytes()))
}

/// PINGREQ.
pub fn pingreq(out: &mut [u8]) -> Result<usize, Error> {
    packet(out, 0xc0, 0, |_| Ok(()))
}

/// DISCONNECT.
pub fn disconnect(out: &mut [u8]) -> Result<usize, Error> {
    packet(out, 0xe0, 0, |_| Ok(()))
}

/// A packet from the broker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Incoming<'a> {
    /// CONNACK with its return code (0 = accepted).
    ConnAck(u8),
    /// A message; `packet_id` is set for QoS 1, which needs a PUBACK.
    Publish {
        /// Topic name.
        topic: &'a str,
        /// Payload.
        payload: &'a [u8],
        /// QoS 1 packet identifier.
        packet_id: Option<u16>,
    },
    /// SUBACK; return code 0x80 means refused.
    SubAck(u8),
    /// PINGRESP.
    PingResp,
    /// Anything else, skipped.
    Other,
}

/// The fixed header of the packet at the front of `bytes`: where its body
/// starts and where the packet ends.
fn fixed_header(bytes: &[u8]) -> Result<(usize, usize), Error> {
    let mut len = 0usize;
    let mut index = 1;
    for shift in 0..4 {
        let byte = *bytes.get(index).ok_or(Error::Incomplete)?;
        index += 1;
        len |= usize::from(byte & 0x7f) << (7 * shift);
        if byte & 0x80 == 0 {
            return Ok((index, index + len));
        }
    }
    Err(Error::Malformed)
}

/// The whole length of the packet at the front of `bytes`, from its fixed
/// header alone: a reader can skip a packet too large for its buffer, or
/// one it cannot decode, without losing its place in the stream.
pub fn packet_len(bytes: &[u8]) -> Result<usize, Error> {
    fixed_header(bytes).map(|(_, end)| end)
}

/// Decodes the packet at the front of `bytes`; returns it and its length.
pub fn decode(bytes: &[u8]) -> Result<(Incoming<'_>, usize), Error> {
    let first = *bytes.first().ok_or(Error::Incomplete)?;
    let (index, end) = fixed_header(bytes)?;
    let body = bytes.get(index..end).ok_or(Error::Incomplete)?;
    let incoming = match first >> 4 {
        2 => Incoming::ConnAck(*body.get(1).ok_or(Error::Malformed)?),
        3 => {
            let qos = (first >> 1) & 0x03;
            // QoS 3 is reserved: MQTT 3.1.1 section 3.3.1.2 calls it malformed.
            if qos == 3 {
                return Err(Error::Malformed);
            }
            let topic_len = usize::from(u16::from_be_bytes([
                *body.first().ok_or(Error::Malformed)?,
                *body.get(1).ok_or(Error::Malformed)?,
            ]));
            let topic = body.get(2..2 + topic_len).ok_or(Error::Malformed)?;
            let topic = core::str::from_utf8(topic).map_err(|_| Error::Malformed)?;
            let mut rest = 2 + topic_len;
            let packet_id = if qos > 0 {
                let id = body.get(rest..rest + 2).ok_or(Error::Malformed)?;
                rest += 2;
                Some(u16::from_be_bytes([id[0], id[1]]))
            } else {
                None
            };
            Incoming::Publish {
                topic,
                payload: &body[rest..],
                packet_id,
            }
        }
        9 => Incoming::SubAck(*body.get(2).ok_or(Error::Malformed)?),
        13 => Incoming::PingResp,
        _ => Incoming::Other,
    };
    Ok((incoming, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review TC-06: the length of a packet larger than the read buffer is
    /// known from its first bytes, so the rest of it can be skipped.
    #[test]
    fn packet_len_comes_from_the_fixed_header() {
        // PUBLISH with a remaining length of 2000 (0xD0 0x0F).
        assert_eq!(packet_len(&[0x30, 0xD0, 0x0F, b'x']), Ok(3 + 2000));
        assert_eq!(packet_len(&[0xD0, 0x00]), Ok(2));
        assert_eq!(packet_len(&[0x30, 0xD0]), Err(Error::Incomplete));
        assert_eq!(packet_len(&[0x30]), Err(Error::Incomplete));
        assert_eq!(
            packet_len(&[0x30, 0xFF, 0xFF, 0xFF, 0xFF]),
            Err(Error::Malformed)
        );
    }

    #[test]
    fn connect_with_login_matches_the_3_1_1_layout() {
        let mut out = [0u8; 64];
        let len = connect(
            &mut out,
            &Connect {
                client_id: "ab",
                username: Some("u"),
                password: Some("p"),
                keepalive_secs: 15,
            },
        )
        .unwrap();
        assert_eq!(
            &out[..len],
            &[
                0x10, 20, 0, 4, b'M', b'Q', b'T', b'T', 4, 0xc2, 0, 15, 0, 2, b'a', b'b', 0, 1,
                b'u', 0, 1, b'p'
            ]
        );
    }

    #[test]
    fn a_password_without_username_is_not_sent() {
        let mut out = [0u8; 64];
        let len = connect(
            &mut out,
            &Connect {
                client_id: "a",
                username: None,
                password: Some("p"),
                keepalive_secs: 15,
            },
        )
        .unwrap();
        assert_eq!(out[9], 0x02);
        assert_eq!(len, 2 + 10 + 3);
    }

    #[test]
    fn publish_round_trips_and_long_lengths_use_two_bytes() {
        let mut out = [0u8; 300];
        let payload = [7u8; 200];
        let len = publish(&mut out, "msh/x", &payload, false).unwrap();
        assert_eq!(len, publish_len("msh/x", payload.len()));
        assert_eq!(&out[..3], &[0x30, (207 % 128) as u8 | 0x80, 1]);
        let (incoming, used) = decode(&out[..len]).unwrap();
        assert_eq!(used, len);
        assert_eq!(
            incoming,
            Incoming::Publish {
                topic: "msh/x",
                payload: &payload,
                packet_id: None
            }
        );
    }

    #[test]
    fn decodes_broker_packets_and_asks_for_more_bytes() {
        assert_eq!(decode(&[0x20, 2, 0, 0]).unwrap(), (Incoming::ConnAck(0), 4));
        assert_eq!(
            decode(&[0x90, 3, 0, 1, 0]).unwrap(),
            (Incoming::SubAck(0), 5)
        );
        assert_eq!(decode(&[0xd0, 0]).unwrap(), (Incoming::PingResp, 2));
        assert_eq!(decode(&[0x20, 2, 0]), Err(Error::Incomplete));
        let qos1 = [0x32, 7, 0, 1, b't', 0, 9, b'h', b'i'];
        assert_eq!(
            decode(&qos1).unwrap().0,
            Incoming::Publish {
                topic: "t",
                payload: b"hi",
                packet_id: Some(9)
            }
        );
    }

    /// Review M-10a: QoS 3 is reserved, so a PUBLISH with both QoS bits set
    /// is malformed (the reader skips it), not a QoS 1 message.
    #[test]
    fn publish_with_reserved_qos_3_is_malformed() {
        let qos3 = [0x36, 7, 0, 1, b't', 0, 9, b'h', b'i'];
        assert_eq!(decode(&qos3), Err(Error::Malformed));
    }
}
