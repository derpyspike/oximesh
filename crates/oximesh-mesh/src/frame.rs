// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Encoding and decoding of a complete Meshtastic radio frame.
//!
//! The on-air format is a 16-byte [`PacketHeader`] followed by the encrypted
//! `Data` protobuf. The header duplicates the addressing fields so a receiver
//! can filter frames before decrypting; the `Data` message carries the
//! portnum and payload.
//!
//! This module deliberately owns the fixed-size buffers. The radio layer
//! passes a slice it already has, and no allocation happens here.

use core::convert::Infallible;
use oximesh_proto::BufWriter;
use oximesh_proto::Codec;

use heapless::Vec;
use micropb::{DecodeError, PbEncoder};
use oximesh_crypto::{ChannelKey, CryptoError, PkiIdentity, AEAD_TAG_LEN, PKI_OVERHEAD};
use oximesh_proto::meshtastic::Data;

use crate::packet::{PacketError, PacketHeader, HEADER_LEN};

/// Maximum encrypted payload that fits in one LoRa frame.
pub const MAX_RADIO_PAYLOAD: usize = oximesh_proto::MAX_LORA_PAYLOAD - HEADER_LEN;

/// Errors from frame encoding or decoding.
#[derive(Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The header could not be encoded or decoded.
    Packet(PacketError),
    /// The channel or PKI layer rejected the packet.
    Crypto(CryptoError),
    /// The `Data` message did not fit the radio buffer.
    Encode,
    /// The decrypted bytes were not a valid `Data` message.
    Decode(DecodeError<Infallible>),
    /// The caller's output buffer was too small.
    BufferTooSmall,
}

impl From<PacketError> for FrameError {
    fn from(error: PacketError) -> Self {
        Self::Packet(error)
    }
}

impl From<CryptoError> for FrameError {
    fn from(error: CryptoError) -> Self {
        Self::Crypto(error)
    }
}

/// Encodes `header` and `data` into `out`.
///
/// The `Data` message is encrypted in place in a fixed scratch buffer, then
/// copied after the header. Returns the total frame length.
pub fn encode_frame(
    header: &PacketHeader,
    data: &Data,
    key: &ChannelKey,
    out: &mut [u8],
) -> Result<usize, FrameError> {
    let mut buffer = Vec::<u8, MAX_RADIO_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    data.encode_buf(&mut encoder)
        .map_err(|_| FrameError::Encode)?;
    let mut encrypted = buffer;

    // An AEAD channel: AES-CCM with its tag after the ciphertext (C++
    // `Router::perhapsEncode`, `encryptPacketCCM`).
    if key.is_aead() {
        let total = HEADER_LEN + encrypted.len() + AEAD_TAG_LEN;
        if total > oximesh_proto::MAX_LORA_PAYLOAD {
            return Err(FrameError::Encode);
        }
        if out.len() < total {
            return Err(FrameError::BufferTooSmall);
        }
        header.encode(out)?;
        out[HEADER_LEN..HEADER_LEN + encrypted.len()].copy_from_slice(&encrypted);
        key.seal(
            header.from.as_u32(),
            header.to.as_u32(),
            header.id.as_u32(),
            encrypted.len(),
            &mut out[HEADER_LEN..total],
        )?;
        return Ok(total);
    }

    let total = HEADER_LEN + encrypted.len();
    if out.len() < total {
        return Err(FrameError::BufferTooSmall);
    }

    header.encode(out)?;
    key.encrypt_in_place(
        header.from.as_u32(),
        header.id.as_u32(),
        encrypted.as_mut_slice(),
    );
    out[HEADER_LEN..total].copy_from_slice(&encrypted);

    Ok(total)
}

/// Encodes a PKI direct-message frame.
///
/// The C++ firmware marks a PKI packet with channel hash `0` and writes the
/// ciphertext, 8-byte AES-CCM tag and 4-byte `extra_nonce` after the header.
/// The header passed by the caller is copied so the caller's value is not
/// modified.
pub fn encode_frame_pki(
    header: &PacketHeader,
    data: &Data,
    identity: &PkiIdentity,
    peer_public: &[u8; 32],
    extra_nonce: u32,
    out: &mut [u8],
) -> Result<usize, FrameError> {
    let mut buffer = Vec::<u8, MAX_RADIO_PAYLOAD>::new();
    let mut encoder = PbEncoder::new(BufWriter::new(&mut buffer));
    data.encode_buf(&mut encoder)
        .map_err(|_| FrameError::Encode)?;
    let plain = buffer;

    let total = HEADER_LEN + plain.len() + PKI_OVERHEAD;
    if out.len() < total {
        return Err(FrameError::BufferTooSmall);
    }

    let mut pki_header = *header;
    pki_header.channel = crate::packet::ChannelHash::from_u8(0);
    pki_header.encode(out)?;

    let written = identity.encrypt(
        peer_public,
        header.from.as_u32(),
        header.id.as_u32(),
        extra_nonce,
        &plain,
        &mut out[HEADER_LEN..total],
    )?;
    debug_assert_eq!(written, plain.len() + PKI_OVERHEAD);

    Ok(total)
}

/// Decodes a PKI direct-message frame.
///
/// The caller supplies the sender's public key after resolving `header.from`
/// in the NodeDB. A failed AES-CCM check is an error, not a malformed packet:
/// only the holder of the sender's private key can produce a valid payload.
pub fn decode_frame_pki(
    frame: &[u8],
    identity: &PkiIdentity,
    peer_public: &[u8; 32],
) -> Result<(PacketHeader, Data), FrameError> {
    let header = PacketHeader::decode(frame)?;
    let payload_len = frame.len().saturating_sub(HEADER_LEN);
    if payload_len <= PKI_OVERHEAD || payload_len > MAX_RADIO_PAYLOAD + PKI_OVERHEAD {
        return Err(FrameError::BufferTooSmall);
    }

    let mut plain = [0u8; MAX_RADIO_PAYLOAD];
    let plain_len = identity.decrypt(
        peer_public,
        header.from.as_u32(),
        header.id.as_u32(),
        &frame[HEADER_LEN..],
        &mut plain,
    )?;

    let mut data = Data::default();
    data.decode_slice(&plain[..plain_len])
        .map_err(FrameError::Decode)?;

    Ok((header, data))
}

/// Copies a frame and replaces only its unencrypted header.
///
/// Relaying does not decrypt or re-encrypt the payload. The router decrements
/// the hop limit, stamps the relay node and then sends the same encrypted
/// bytes with the updated header. Keeping this operation explicit avoids
/// accidentally re-encrypting a packet with the local channel key.
pub fn replace_header(
    frame: &[u8],
    header: &PacketHeader,
    out: &mut [u8],
) -> Result<usize, FrameError> {
    if frame.len() < HEADER_LEN {
        return Err(FrameError::Packet(PacketError::TooShort));
    }
    if out.len() < frame.len() {
        return Err(FrameError::BufferTooSmall);
    }

    out[..frame.len()].copy_from_slice(frame);
    header.encode(&mut out[..HEADER_LEN])?;

    Ok(frame.len())
}

/// Decodes one complete frame.
///
/// The input is not modified: the encrypted payload is copied into a fixed
/// scratch buffer before decryption. Extra bytes after the decoded frame are
/// rejected as too large for one radio packet.
pub fn decode_frame(frame: &[u8], key: &ChannelKey) -> Result<(PacketHeader, Data), FrameError> {
    let header = PacketHeader::decode(frame)?;
    let payload_len = frame.len() - HEADER_LEN;

    if payload_len > MAX_RADIO_PAYLOAD {
        return Err(FrameError::BufferTooSmall);
    }

    let mut plain = [0u8; MAX_RADIO_PAYLOAD];
    plain[..payload_len].copy_from_slice(&frame[HEADER_LEN..]);
    // An AEAD channel takes only a frame whose tag checks: no CTR fallback
    // (C++ `perhapsDecode`).
    let plain_len = if key.is_aead() {
        key.open(
            header.from.as_u32(),
            header.to.as_u32(),
            header.id.as_u32(),
            &mut plain[..payload_len],
        )?
    } else {
        key.decrypt_in_place(
            header.from.as_u32(),
            header.id.as_u32(),
            &mut plain[..payload_len],
        );
        payload_len
    };

    let mut data = Data::default();
    data.decode_slice(&plain[..plain_len])
        .map_err(FrameError::Decode)?;

    Ok((header, data))
}

#[cfg(test)]
mod tests {
    use oximesh_crypto::ChannelKey;
    use oximesh_proto::meshtastic::{Data, PortNum};

    use super::{
        decode_frame, decode_frame_pki, encode_frame, encode_frame_pki, replace_header, FrameError,
    };
    use crate::channel::{channel_hash, expand_psk};
    use crate::packet::{ChannelHash, HopLimit, HopStart, NodeNum, PacketId, HEADER_LEN};

    fn text_header() -> crate::packet::PacketHeader {
        crate::packet::PacketHeader {
            to: NodeNum::BROADCAST,
            from: NodeNum::from_u32(0x1122_3344),
            id: PacketId::from_u32(0x5566_7788),
            hop_limit: HopLimit::new(3).unwrap(),
            hop_start: HopStart::new(3).unwrap(),
            channel: channel_hash("LongFast", &[1], false).unwrap(),
            next_hop: 0,
            relay_node: 0,
            want_ack: false,
            via_mqtt: false,
        }
    }

    fn text_data() -> Data {
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        data.payload
            .extend_from_slice(b"hello")
            .expect("payload fits");
        data
    }

    #[test]
    fn aead_channel_frames_carry_a_tag_and_never_fall_back_to_ctr() {
        let header = text_header();
        let data = text_data();
        let plain = expand_psk(&[1]).unwrap();
        let aead = expand_psk(&[1]).unwrap().with_aead(true);

        let mut ctr_frame = [0u8; 255];
        let ctr_len = encode_frame(&header, &data, &plain, &mut ctr_frame).unwrap();
        let mut frame = [0u8; 255];
        let len = encode_frame(&header, &data, &aead, &mut frame).unwrap();
        assert_eq!(len, ctr_len + oximesh_crypto::AEAD_TAG_LEN);

        let (_, back) = decode_frame(&frame[..len], &aead).unwrap();
        assert_eq!(back.payload.as_slice(), b"hello");
        // A CTR frame on an AEAD channel and a changed byte both fail.
        assert!(decode_frame(&ctr_frame[..ctr_len], &aead).is_err());
        frame[len - 1] ^= 1;
        assert!(decode_frame(&frame[..len], &aead).is_err());
        // The AEAD hash differs from the CTR one, but not without a key.
        assert_ne!(
            channel_hash("LongFast", &[1], true),
            channel_hash("LongFast", &[1], false)
        );
        assert_eq!(channel_hash("x", &[], true), channel_hash("x", &[], false));
    }

    #[test]
    fn text_frame_matches_the_independent_channel_vector() {
        let header = text_header();
        let data = text_data();
        let key = expand_psk(&[1]).expect("default PSK index");

        let mut frame = [0u8; 255];
        let written = encode_frame(&header, &data, &key, &mut frame).unwrap();

        // Header (broadcast to, 0x11223344 from, 0x55667788 id, flags 0x63,
        // channel hash 0x08) followed by AES-CTR ciphertext of
        // `08 01 12 05 hello` under the default PSK. The ciphertext was
        // produced independently with OpenSSL's aes-128-ctr.
        assert_eq!(
            &frame[..written],
            &[
                0xFF, 0xFF, 0xFF, 0xFF, // to = broadcast
                0x44, 0x33, 0x22, 0x11, // from
                0x88, 0x77, 0x66, 0x55, // id
                0x63, // hop_limit 3, hop_start 3
                0x08, // channel hash for LongFast + default PSK
                0x00, 0x00, // next_hop, relay_node
                0x19, 0xE2, 0x9E, 0x59, 0xF7, 0xE8, 0x35, 0xAE, 0x44,
            ]
        );

        let (decoded_header, decoded_data) = decode_frame(&frame[..written], &key).unwrap();
        assert_eq!(decoded_header, header);
        assert_eq!(decoded_data, data);
    }

    #[test]
    fn pki_frame_round_trips_with_channel_zero() {
        let alice = oximesh_crypto::PkiIdentity::from_private([0x11; 32]);
        let bob = oximesh_crypto::PkiIdentity::from_private([0x22; 32]);

        let mut header = text_header();
        header.to = crate::packet::NodeNum::from_u32(bob.node_num());
        header.channel = ChannelHash::from_u8(0x42);

        let mut frame = [0u8; 255];
        let written = encode_frame_pki(
            &header,
            &text_data(),
            &alice,
            bob.public_key(),
            7,
            &mut frame,
        )
        .unwrap();

        let decoded_header = crate::packet::PacketHeader::decode(&frame[..written]).unwrap();
        assert_eq!(decoded_header.channel, ChannelHash::from_u8(0));
        assert_eq!(decoded_header.to.as_u32(), bob.node_num());

        let (decoded_header, decoded_data) =
            decode_frame_pki(&frame[..written], &bob, alice.public_key()).unwrap();
        assert_eq!(decoded_header.to.as_u32(), bob.node_num());
        assert_eq!(decoded_data, text_data());

        // The wrong peer identity must fail the AEAD check.
        let mallory = oximesh_crypto::PkiIdentity::from_private([0x33; 32]);
        assert!(matches!(
            decode_frame_pki(&frame[..written], &bob, mallory.public_key()),
            Err(FrameError::Crypto(_))
        ));
    }

    #[test]
    fn unencrypted_frame_round_trips() {
        let header = text_header();
        let data = text_data();

        let mut frame = [0u8; 255];
        let written = encode_frame(&header, &data, &ChannelKey::None, &mut frame).unwrap();
        let (decoded_header, decoded_data) =
            decode_frame(&frame[..written], &ChannelKey::None).unwrap();

        assert_eq!(decoded_header, header);
        assert_eq!(decoded_data, data);
    }

    #[test]
    fn encode_rejects_a_short_output_buffer() {
        let mut frame = [0u8; HEADER_LEN + 2];

        assert_eq!(
            encode_frame(&text_header(), &text_data(), &ChannelKey::None, &mut frame),
            Err(FrameError::BufferTooSmall)
        );
    }

    #[test]
    fn decode_rejects_a_short_frame() {
        let short = [0u8; HEADER_LEN - 1];

        assert_eq!(
            decode_frame(&short, &ChannelKey::None),
            Err(FrameError::Packet(crate::packet::PacketError::TooShort))
        );
    }

    #[test]
    fn channel_hash_is_carried_in_the_header() {
        // The header carries the resolved hash, not the channel index.
        assert_eq!(text_header().channel, ChannelHash::from_u8(0x08));
    }

    #[test]
    fn relay_rewrites_the_header_without_touching_the_payload() {
        let key = expand_psk(&[1]).expect("default PSK index");
        let mut original = [0u8; 255];
        let len = encode_frame(&text_header(), &text_data(), &key, &mut original).unwrap();

        let mut relayed_header = text_header();
        relayed_header.hop_limit = HopLimit::new(2).unwrap();
        relayed_header.relay_node = 0x44;

        let mut relayed = [0u8; 255];
        let relayed_len = replace_header(&original[..len], &relayed_header, &mut relayed).unwrap();

        assert_eq!(relayed_len, len);
        assert_eq!(&relayed[HEADER_LEN..len], &original[HEADER_LEN..len]);
        let decoded = crate::packet::PacketHeader::decode(&relayed[..HEADER_LEN]).unwrap();
        assert_eq!(decoded.hop_limit.as_u8(), 2);
        assert_eq!(decoded.relay_node, 0x44);
    }
}
