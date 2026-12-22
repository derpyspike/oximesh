// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Meshtastic protocol constants and generated codecs.
//!
//! The protobuf types are generated from the oracle's `protobufs/` submodule
//! in Phase 0. Until then this crate holds the wire limits and a single place
//! for every fixed size that other crates must share.
//!
//! Rule: generated code lands under `meshtastic/` and is not hand-edited. If a
//! field is missing or wrong, change the `.proto` input or the generator, not
//! the generated Rust.

#![forbid(unsafe_code)]
#![no_std]

#[allow(clippy::all, missing_docs, nonstandard_style, unused)]
mod generated {
    include!("generated/meshtastic.rs");
}

/// Generated Meshtastic protobuf types.
///
/// The module is generated from the pinned oracle's `.proto` files by
/// `cargo xtask proto`. Do not edit the generated file by hand.
pub use generated::r#meshtastic;

/// Size of the Meshtastic over-the-air packet header in bytes.
///
/// The header contains `to`, `from`, `id`, hop limits, channel hash and flags.
/// It is not a protobuf message; it is packed directly in front of the
/// encrypted payload.
pub const PACKET_HEADER_LEN: usize = 16;

/// Maximum LoRa payload handed to the radio, in bytes.
///
/// Meshtastic's mesh layer caps packets below the SX126x maximum; keeping the
/// constant here makes the limit visible to the radio and codec layers.
pub const MAX_LORA_PAYLOAD: usize = 255;

/// Maximum `ToRadio` / `FromRadio` protobuf size, in bytes.
///
/// Mirrors `MAX_TO_FROM_RADIO_SIZE` in the C++ `PhoneAPI.h`.
pub const MAX_PHONE_MESSAGE: usize = 512;

/// Maximum channel PSK length in bytes (AES-256).
pub const CHANNEL_PSK_MAX_LEN: usize = 32;

/// Maximum channel name length in bytes, including the terminating NUL in the
/// C++ representation. The protobuf field itself carries the string.
pub const CHANNEL_NAME_MAX_LEN: usize = 12;

/// Maximum number of channels in a Meshtastic channel file.
pub const MAX_CHANNELS: usize = 8;

/// A protobuf writer over a `heapless::Vec` of any size. micropb implements
/// its writer for each `Vec<u8, N>` separately, so every message encoder
/// was compiled once per buffer size used; through this one writer type it
/// is compiled once. Fails (`()`) when the buffer is full, as micropb's own.
pub struct BufWriter<'a>(&'a mut heapless::vec::VecView<u8>);

impl<'a> BufWriter<'a> {
    /// Appends to `buffer`.
    pub fn new<const N: usize>(buffer: &'a mut heapless::Vec<u8, N>) -> Self {
        Self(buffer.as_mut_view())
    }
}

impl micropb::PbWrite for BufWriter<'_> {
    type Error = ();

    fn pb_write(&mut self, data: &[u8]) -> Result<(), ()> {
        self.0.extend_from_slice(data).map_err(|_| ())
    }
}

/// Every message's slice decoder and [`BufWriter`] encoder, compiled once,
/// here.
///
/// micropb's `decode`/`encode` are generic, so each crate calling them
/// compiled its own copy of the whole message tree: the config messages
/// sat in the image three times (admin in oximesh-mesh, `/prefs` in
/// oximesh-store, `FromRadio` in oximesh-phone), about 18 KB on the X1.
/// These methods are not generic, so they exist once; call them instead of
/// `decode_from_bytes` / `encode` with a `BufWriter`. `cargo xtask proto`
/// implements the trait for every message.
pub trait Codec {
    /// `MessageDecode::decode_from_bytes`.
    fn decode_slice(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), micropb::DecodeError<core::convert::Infallible>>;
    /// `MessageEncode::encode` into a [`BufWriter`] (its error is `()`).
    #[allow(clippy::result_unit_err)]
    fn encode_buf(&self, encoder: &mut micropb::PbEncoder<BufWriter<'_>>) -> Result<(), ()>;
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_buffer_writer_encodes_as_micropbs_own_and_fails_when_full() {
        use crate::meshtastic::ChannelSettings;
        use heapless::{String, Vec};
        use micropb::{MessageEncode, PbEncoder};

        let mut settings = ChannelSettings::default();
        settings.set_name(String::try_from("LongFast").unwrap());
        let mut own = PbEncoder::new(Vec::<u8, 64>::new());
        settings.encode(&mut own).unwrap();
        let mut buffer = Vec::<u8, 64>::new();
        settings
            .encode(&mut PbEncoder::new(super::BufWriter::new(&mut buffer)))
            .unwrap();
        assert_eq!(buffer, own.into_writer());

        let mut small = Vec::<u8, 4>::new();
        assert!(settings
            .encode(&mut PbEncoder::new(super::BufWriter::new(&mut small)))
            .is_err());
    }

    use super::{MAX_LORA_PAYLOAD, MAX_PHONE_MESSAGE, PACKET_HEADER_LEN};

    #[test]
    fn wire_limits_match_the_oracle() {
        // These are contract constants, not implementation details. A change
        // here needs a compatibility note in docs/architecture/compatibility.md.
        assert_eq!(PACKET_HEADER_LEN, 16);
        assert_eq!(MAX_LORA_PAYLOAD, 255);
        assert_eq!(MAX_PHONE_MESSAGE, 512);
    }

    #[test]
    fn channel_settings_round_trips_and_uses_the_expected_wire_bytes() {
        use heapless::{String, Vec};
        use micropb::{MessageDecode, MessageEncode, PbEncoder};

        use crate::meshtastic::ChannelSettings;

        let mut settings = ChannelSettings::default();
        settings
            .set_psk(Vec::from_slice(&[0x01]).expect("one-byte PSK fits"))
            .set_name(String::try_from("LongFast").expect("name fits"));

        let mut encoder = PbEncoder::new(Vec::<u8, 64>::new());
        settings.encode(&mut encoder).expect("encode fits");

        // Standard protobuf ordering: field 2 (psk) then field 3 (name).
        assert_eq!(
            encoder.as_writer().as_slice(),
            &[0x12, 0x01, 0x01, 0x1A, 0x08, b'L', b'o', b'n', b'g', b'F', b'a', b's', b't']
        );

        let mut bytes = Vec::<u8, 64>::new();
        bytes
            .extend_from_slice(encoder.as_writer().as_slice())
            .expect("encoded frame fits the copy buffer");

        let mut decoded = ChannelSettings::default();
        decoded
            .decode_from_bytes(&bytes)
            .expect("round-trip decode");

        assert_eq!(decoded, settings);
    }
}
