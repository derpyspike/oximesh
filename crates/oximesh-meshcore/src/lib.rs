// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! MeshCore / JenCore frame header parsing.
//!
//! This is the byte-oriented header used by the C++ Nexus JenCore repeater:
//! one header byte (route type, payload type, payload version), optional
//! transport codes, then a path-length byte and path hashes.
//!
//! The parser is deliberately conservative. It only accepts frames that the
//! C++ `JenCoreRepeater::parse` would accept: version 1, a known payload type,
//! a valid path length byte and bounded path/payload sizes.

#![forbid(unsafe_code)]
#![no_std]

pub mod admin;
pub mod companion;
pub mod policy;
pub mod repeater;
pub mod room;

/// Maximum path bytes accepted by MeshCore.
pub const MAX_PATH_BYTES: usize = 64;
/// Maximum path hash width.
pub const MAX_PATH_HASH_SIZE: u8 = 3;
/// Maximum path hash count.
pub const MAX_PATH_HASH_COUNT: u8 = 63;
/// Maximum payload bytes accepted by MeshCore.
pub const MAX_PACKET_PAYLOAD: usize = 184;

/// MeshCore route type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteType {
    /// Transport flood.
    TransportFlood,
    /// Plain flood.
    Flood,
    /// Direct.
    Direct,
    /// Transport direct.
    TransportDirect,
}

/// MeshCore payload type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadType {
    /// Request.
    Request,
    /// Response.
    Response,
    /// Direct text.
    TextMessage,
    /// ACK.
    Ack,
    /// Node advert.
    Advert,
    /// Group text.
    GroupText,
    /// Group data.
    GroupData,
    /// Anonymous request.
    AnonymousRequest,
    /// Path.
    Path,
    /// Trace.
    Trace,
    /// Multipart.
    Multipart,
    /// Control.
    Control,
    /// Raw/custom tunnel payload.
    RawCustom,
}

impl PayloadType {
    /// Returns the payload type for a MeshCore nibble.
    pub const fn from_nibble(value: u8) -> Option<Self> {
        match value {
            0x00 => Some(Self::Request),
            0x01 => Some(Self::Response),
            0x02 => Some(Self::TextMessage),
            0x03 => Some(Self::Ack),
            0x04 => Some(Self::Advert),
            0x05 => Some(Self::GroupText),
            0x06 => Some(Self::GroupData),
            0x07 => Some(Self::AnonymousRequest),
            0x08 => Some(Self::Path),
            0x09 => Some(Self::Trace),
            0x0A => Some(Self::Multipart),
            0x0B => Some(Self::Control),
            0x0F => Some(Self::RawCustom),
            _ => None,
        }
    }
}

/// Parsed MeshCore frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    /// Route type from bits 0-1.
    pub route_type: RouteType,
    /// Payload type from bits 2-5.
    pub payload_type: PayloadType,
    /// Payload version from bits 6-7. Always 1 for accepted frames.
    pub payload_version: u8,
    /// Width of each path hash in bytes.
    pub path_hash_size: u8,
    /// Number of path hashes.
    pub path_hash_count: u8,
    /// Bytes consumed by header, transport codes and path.
    pub header_len: usize,
    /// Remaining payload length.
    pub payload_len: usize,
}

impl FrameInfo {
    /// Parses a raw MeshCore frame.
    pub fn parse(frame: &[u8]) -> Option<Self> {
        if frame.len() < 2 {
            return None;
        }

        let header = frame[0];
        let route_type = match header & 0x03 {
            0x00 => RouteType::TransportFlood,
            0x01 => RouteType::Flood,
            0x02 => RouteType::Direct,
            _ => RouteType::TransportDirect,
        };
        let payload_type = PayloadType::from_nibble((header >> 2) & 0x0F)?;
        let payload_version = (header >> 6) & 0x03;
        if payload_version != 0 {
            return None;
        }

        let mut offset = 1;
        if matches!(
            route_type,
            RouteType::TransportFlood | RouteType::TransportDirect
        ) {
            offset += 4;
        }

        let path_len_byte = *frame.get(offset)?;
        offset += 1;

        if path_len_byte & 0xC0 == 0xC0 {
            return None;
        }
        let path_hash_size = (path_len_byte >> 6) + 1;
        let path_hash_count = path_len_byte & 0x3F;
        if path_hash_size == 0
            || path_hash_size > MAX_PATH_HASH_SIZE
            || path_hash_count > MAX_PATH_HASH_COUNT
        {
            return None;
        }

        let path_bytes = usize::from(path_hash_count) * usize::from(path_hash_size);
        if path_bytes > MAX_PATH_BYTES || offset + path_bytes > frame.len() {
            return None;
        }
        offset += path_bytes;

        let payload_len = frame.len() - offset;
        // Upstream `Packet::readFrom`: at least one payload byte.
        if payload_len == 0 || payload_len > MAX_PACKET_PAYLOAD {
            return None;
        }

        Some(Self {
            route_type,
            payload_type,
            payload_version,
            path_hash_size,
            path_hash_count,
            header_len: offset,
            payload_len,
        })
    }

    /// Path bytes before the payload.
    pub fn path<'a>(&self, frame: &'a [u8]) -> Option<&'a [u8]> {
        let start =
            self.header_len - usize::from(self.path_hash_count) * usize::from(self.path_hash_size);
        frame.get(start..self.header_len)
    }

    /// Payload bytes after the header.
    pub fn payload<'a>(&self, frame: &'a [u8]) -> Option<&'a [u8]> {
        frame.get(self.header_len..)
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameInfo, PayloadType, RouteType};

    #[test]
    fn parses_plain_group_text() {
        // Flood + GRP_TXT + version 1, one-byte path hashes, zero path entries.
        let frame = [0x15, 0x00, 0xAA, 0xBB];
        let info = FrameInfo::parse(&frame).expect("valid frame");
        assert_eq!(info.route_type, RouteType::Flood);
        assert_eq!(info.payload_type, PayloadType::GroupText);
        assert_eq!(info.payload_version, 0);
        assert_eq!(info.path_hash_size, 1);
        assert_eq!(info.path_hash_count, 0);
        assert_eq!(info.header_len, 2);
        assert_eq!(info.payload(&frame), Some(&[0xAA, 0xBB][..]));
    }

    #[test]
    fn parses_transport_and_path_hashes() {
        // Transport direct + TXT_MSG, four transport bytes, two 3-byte hashes.
        let frame = [0x0B, 0x11, 0x22, 0x33, 0x44, 0x82, 1, 2, 3, 4, 5, 6, 0x55];
        let info = FrameInfo::parse(&frame).expect("valid frame");
        assert_eq!(info.route_type, RouteType::TransportDirect);
        assert_eq!(info.payload_type, PayloadType::TextMessage);
        assert_eq!(info.path_hash_size, 3);
        assert_eq!(info.path_hash_count, 2);
        assert_eq!(info.header_len, 12);
        assert_eq!(info.path(&frame), Some(&[1, 2, 3, 4, 5, 6][..]));
        assert_eq!(info.payload(&frame), Some(&[0x55][..]));
    }

    #[test]
    fn rejects_unknown_version_type_and_reserved_path_mode() {
        assert!(FrameInfo::parse(&[0x55, 0x00]).is_none());
        assert!(FrameInfo::parse(&[0x31, 0x00]).is_none());
        assert!(FrameInfo::parse(&[0xD5, 0x00]).is_none());
        assert!(FrameInfo::parse(&[0x15, 0x00, 0xAA]).is_some());
        assert!(FrameInfo::parse(&[0x15, 0xC0]).is_none());
        assert!(FrameInfo::parse(&[0x15, 0x00, 0xAA, 0xBB, 0xCC]).is_some());
    }

    /// Review WF-10: upstream `readFrom` refuses a frame with no payload.
    #[test]
    fn rejects_an_empty_payload() {
        assert!(FrameInfo::parse(&[0x15, 0x00]).is_none());
        assert!(FrameInfo::parse(&[0x15, 0x01, 0x42]).is_none());
        assert!(FrameInfo::parse(&[0x15, 0x01, 0x42, 0x00]).is_some());
    }

    #[test]
    fn rejects_overlong_payload_and_truncated_path() {
        let mut frame = [0u8; 200];
        frame[0] = 0x15;
        frame[1] = 0x00;
        assert!(FrameInfo::parse(&frame).is_none());

        let frame = [0x15, 0x42, 1, 2];
        assert!(FrameInfo::parse(&frame).is_none());
    }
}
