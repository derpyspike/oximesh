// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Decoding and encoding of the C++ firmware's on-flash protobuf files.
//!
//! The C++ firmware stores its state in six protobuf files under `/prefs`.
//! The decoder resets the caller-provided message before reading, so a corrupt
//! file can never leave stale state behind in a reused struct.
//!
//! The functions take an output reference rather than returning a message by
//! value. `DeviceState` and `NodeDatabase` are large, and the nRF52 migration
//! path must be able to place them in a caller-owned buffer.

use core::convert::Infallible;
use oximesh_proto::Codec;

use micropb::{DecodeError, MessageEncode, PbEncoder, PbWrite};
use oximesh_proto::meshtastic::{
    CannedMessageModuleConfig, ChannelFile, DeviceState, DeviceUIConfig, LocalConfig,
    LocalModuleConfig, NodeDatabase, RTTTLConfig,
};

/// Error returned when a `/prefs` file cannot be decoded.
///
/// The reader is a byte slice, so the only possible reader error is
/// [`Infallible`].
pub type PrefsDecodeError = DecodeError<Infallible>;

fn decode_into<M: Codec + Default>(bytes: &[u8], out: &mut M) -> Result<(), PrefsDecodeError> {
    // Reset first: micropb merges into the target, and reusing a buffer after
    // a failed decode must not preserve fields from the previous attempt.
    *out = M::default();
    out.decode_slice(bytes)
}

fn encode_into<M: MessageEncode, W: PbWrite>(value: &M, writer: W) -> Result<W, W::Error> {
    let mut encoder = PbEncoder::new(writer);
    value.encode(&mut encoder)?;
    Ok(encoder.into_writer())
}

/// Decodes `/prefs/config.proto` into `out`.
pub fn decode_config(bytes: &[u8], out: &mut LocalConfig) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `config` in the `/prefs/config.proto` format.
pub fn encode_config<W: PbWrite>(config: &LocalConfig, writer: W) -> Result<W, W::Error> {
    encode_into(config, writer)
}

/// Decodes `/prefs/channels.proto` into `out`.
pub fn decode_channels(bytes: &[u8], out: &mut ChannelFile) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `channels` in the `/prefs/channels.proto` format.
pub fn encode_channels<W: PbWrite>(channels: &ChannelFile, writer: W) -> Result<W, W::Error> {
    encode_into(channels, writer)
}

/// Decodes `/prefs/module.proto` into `out`.
pub fn decode_module_config(
    bytes: &[u8],
    out: &mut LocalModuleConfig,
) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `module_config` in the `/prefs/module.proto` format.
pub fn encode_module_config<W: PbWrite>(
    module_config: &LocalModuleConfig,
    writer: W,
) -> Result<W, W::Error> {
    encode_into(module_config, writer)
}

/// Decodes `/prefs/device.proto` into `out`.
pub fn decode_device_state(bytes: &[u8], out: &mut DeviceState) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `device_state` in the `/prefs/device.proto` format.
pub fn encode_device_state<W: PbWrite>(
    device_state: &DeviceState,
    writer: W,
) -> Result<W, W::Error> {
    encode_into(device_state, writer)
}

/// Decodes `/prefs/nodes.proto` into `out`.
pub fn decode_nodes(bytes: &[u8], out: &mut NodeDatabase) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `nodes` in the `/prefs/nodes.proto` format.
pub fn encode_nodes<W: PbWrite>(nodes: &NodeDatabase, writer: W) -> Result<W, W::Error> {
    encode_into(nodes, writer)
}

/// Decodes `/prefs/uiconfig.proto` into `out`.
pub fn decode_ui_config(bytes: &[u8], out: &mut DeviceUIConfig) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `ui_config` in the `/prefs/uiconfig.proto` format.
pub fn encode_ui_config<W: PbWrite>(ui_config: &DeviceUIConfig, writer: W) -> Result<W, W::Error> {
    encode_into(ui_config, writer)
}

/// Decodes `/prefs/cannedConf.proto` into `out`.
pub fn decode_canned_messages(
    bytes: &[u8],
    out: &mut CannedMessageModuleConfig,
) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `config` in the `/prefs/cannedConf.proto` format.
pub fn encode_canned_messages<W: PbWrite>(
    config: &CannedMessageModuleConfig,
    writer: W,
) -> Result<W, W::Error> {
    encode_into(config, writer)
}

/// Decodes `/prefs/ringtone.proto` into `out`.
pub fn decode_ringtone(bytes: &[u8], out: &mut RTTTLConfig) -> Result<(), PrefsDecodeError> {
    decode_into(bytes, out)
}

/// Encodes `config` in the `/prefs/ringtone.proto` format.
pub fn encode_ringtone<W: PbWrite>(config: &RTTTLConfig, writer: W) -> Result<W, W::Error> {
    encode_into(config, writer)
}

#[cfg(test)]
mod tests {
    use heapless::{String, Vec};
    use oximesh_proto::meshtastic::{Channel, ChannelFile, ChannelSettings, Channel_};

    use super::{decode_channels, encode_channels};

    #[test]
    fn channel_file_uses_the_cpp_field_numbers_and_round_trips() {
        let mut settings = ChannelSettings::default();
        settings
            .set_name(String::try_from("Test").expect("name fits"))
            .set_psk(Vec::from_slice(&[0x01]).expect("PSK fits"));

        let mut channel = Channel::default();
        channel
            .set_index(0)
            .set_settings(settings)
            .set_role(Channel_::Role::Primary);

        let mut file = ChannelFile::default();
        file.channels.push(channel).expect("one channel fits");
        file.set_version(1);

        let encoded = encode_channels(&file, Vec::<u8, 128>::new()).expect("encoded size fits");

        // Field 1: channels. Field 2: version. These numbers and the presence
        // of the settings submessage are part of the on-flash contract.
        assert_eq!(
            encoded.as_slice(),
            &[
                0x0A, 0x0D, // channels[0], length 13
                0x12, 0x09, // settings, length 9
                0x12, 0x01, 0x01, // settings.psk = [0x01]
                0x1A, 0x04, b'T', b'e', b's', b't', // settings.name
                0x18, 0x01, // role = Primary
                0x10, 0x01, // version = 1
            ]
        );

        let mut decoded = ChannelFile::default();
        decode_channels(encoded.as_slice(), &mut decoded).expect("round-trip decode");
        assert_eq!(decoded, file);
    }

    #[test]
    fn a_corrupt_file_resets_the_output() {
        let mut decoded = ChannelFile::default();
        decoded.set_version(99);

        assert!(decode_channels(&[0xFF], &mut decoded).is_err());
        assert_eq!(decoded, ChannelFile::default());
    }
}
