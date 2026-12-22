// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Frames the node sends: answers and pushes, laid out as upstream
//! `MyMesh.cpp` writes them. Numbers are little-endian; strings sit in
//! fixed, NUL-padded fields unless they end the frame.

use crate::{code, ContactRecord, Frame, MAX_FRAME_SIZE, PUB_KEY_SIZE};

fn frame(code: u8) -> Frame {
    let mut frame = Frame::new();
    let _ = frame.push(code);
    frame
}

fn put(frame: &mut Frame, bytes: &[u8]) {
    let room = MAX_FRAME_SIZE - frame.len();
    let _ = frame.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

/// `text` in a `width`-byte field: cut to fit with a NUL, zero-padded.
fn put_field(frame: &mut Frame, text: &str, width: usize) {
    let mut field = [0u8; 64];
    let len = text.len().min(width - 1);
    field[..len].copy_from_slice(&text.as_bytes()[..len]);
    put(frame, &field[..width]);
}

/// `OK`.
pub fn ok() -> Frame {
    frame(code::RESP_CODE_OK)
}

/// `ERR` with an `ERR_CODE_*`.
pub fn err(reason: u8) -> Frame {
    let mut frame = frame(code::RESP_CODE_ERR);
    put(&mut frame, &[reason]);
    frame
}

/// `CLI_REPLY`: upstream's optional `xx|` prefix echoed, then `text`, cut
/// at a character boundary with `…` when the frame is too small.
pub fn cli_reply(prefix: &str, text: &str) -> Frame {
    const MORE: &str = "\u{2026}";
    let mut frame = frame(code::RESP_CODE_CLI_REPLY);
    put(&mut frame, prefix.as_bytes());
    let room = MAX_FRAME_SIZE - frame.len();
    if text.len() <= room {
        put(&mut frame, text.as_bytes());
    } else {
        let mut end = room - MORE.len();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        put(&mut frame, &text.as_bytes()[..end]);
        put(&mut frame, MORE.as_bytes());
    }
    frame
}

/// Upstream's CLI prefix (`handleCommand`): a line longer than 4 bytes whose
/// third byte is `|` starts with a 3-byte tag the reply echoes. Gives the
/// tag (or "") and the command.
pub fn cli_prefix(line: &str) -> (&str, &str) {
    match line.as_bytes() {
        bytes if bytes.len() > 4 && bytes[2] == b'|' => line.split_at(3),
        _ => ("", line),
    }
}

/// `DEVICE_INFO`, the answer to `DEVICE_QUERY`.
#[derive(Clone, Debug)]
pub struct DeviceInfo<'a> {
    /// Contacts the node holds (sent halved, as upstream).
    pub max_contacts: u16,
    /// Channels the node holds.
    pub max_channels: u8,
    /// The fixed BLE PIN, 0 for none.
    pub ble_pin: u32,
    /// Build date (12-byte field, as `"15 Oct 2026"`).
    pub build_date: &'a str,
    /// Board maker (40-byte field).
    pub manufacturer: &'a str,
    /// Firmware version (20-byte field).
    pub version: &'a str,
    /// The node repeats MeshCore traffic.
    pub repeat: bool,
    /// Path hash size minus one.
    pub path_hash_mode: u8,
}

/// The `DEVICE_INFO` frame.
pub fn device_info(info: &DeviceInfo<'_>) -> Frame {
    let mut frame = frame(code::RESP_CODE_DEVICE_INFO);
    put(
        &mut frame,
        &[
            crate::FIRMWARE_VER_CODE,
            (info.max_contacts / 2).min(255) as u8,
            info.max_channels,
        ],
    );
    put(&mut frame, &info.ble_pin.to_le_bytes());
    put_field(&mut frame, info.build_date, 12);
    put_field(&mut frame, info.manufacturer, 40);
    put_field(&mut frame, info.version, 20);
    put(&mut frame, &[u8::from(info.repeat), info.path_hash_mode]);
    frame
}

/// `SELF_INFO`, the answer to `APP_START`: who the node is.
#[derive(Clone, Debug)]
pub struct SelfInfo<'a> {
    /// TX power, dBm.
    pub tx_power_dbm: i8,
    /// The most the radio can do, dBm.
    pub max_tx_power_dbm: i8,
    /// Our MeshCore key.
    pub public_key: [u8; PUB_KEY_SIZE],
    /// Latitude, 1e-6 degrees.
    pub lat: i32,
    /// Longitude, 1e-6 degrees.
    pub lon: i32,
    /// Extra ACKs sent.
    pub multi_acks: u8,
    /// Location in our ADVERTs.
    pub advert_location_policy: u8,
    /// Telemetry permissions (env << 4 | loc << 2 | base).
    pub telemetry_modes: u8,
    /// Contacts are added by hand only.
    pub manual_add_contacts: u8,
    /// Frequency, kHz.
    pub freq_khz: u32,
    /// Bandwidth, Hz.
    pub bw_hz: u32,
    /// Spreading factor.
    pub sf: u8,
    /// Coding rate (5..=8).
    pub cr: u8,
    /// Our name (ends the frame).
    pub name: &'a str,
}

/// The `SELF_INFO` frame.
pub fn self_info(info: &SelfInfo<'_>) -> Frame {
    let mut frame = frame(code::RESP_CODE_SELF_INFO);
    put(
        &mut frame,
        &[
            crate::ADV_TYPE_CHAT,
            info.tx_power_dbm as u8,
            info.max_tx_power_dbm as u8,
        ],
    );
    put(&mut frame, &info.public_key);
    put(&mut frame, &info.lat.to_le_bytes());
    put(&mut frame, &info.lon.to_le_bytes());
    put(
        &mut frame,
        &[
            info.multi_acks,
            info.advert_location_policy,
            info.telemetry_modes,
            info.manual_add_contacts,
        ],
    );
    put(&mut frame, &info.freq_khz.to_le_bytes());
    put(&mut frame, &info.bw_hz.to_le_bytes());
    put(&mut frame, &[info.sf, info.cr]);
    put(&mut frame, info.name.as_bytes());
    frame
}

/// `CONTACTS_START` with the total (not the filtered count, as upstream).
pub fn contacts_start(total: u32) -> Frame {
    let mut frame = frame(code::RESP_CODE_CONTACTS_START);
    put(&mut frame, &total.to_le_bytes());
    frame
}

/// A contact record under `code` (`RESP_CODE_CONTACT` or
/// `PUSH_CODE_NEW_ADVERT`): 148 bytes.
pub fn contact(code: u8, contact: &ContactRecord) -> Frame {
    let mut frame = frame(code);
    put(&mut frame, &contact.public_key);
    put(
        &mut frame,
        &[contact.kind, contact.flags, contact.out_path_len],
    );
    put(&mut frame, &contact.out_path);
    put_field(&mut frame, contact.name.as_str(), 32);
    put(&mut frame, &contact.last_advert.to_le_bytes());
    put(&mut frame, &contact.lat.to_le_bytes());
    put(&mut frame, &contact.lon.to_le_bytes());
    put(&mut frame, &contact.lastmod.to_le_bytes());
    frame
}

/// `END_OF_CONTACTS` with the newest `lastmod` sent, for the app's next
/// `since`.
pub fn end_of_contacts(newest_lastmod: u32) -> Frame {
    let mut frame = frame(code::RESP_CODE_END_OF_CONTACTS);
    put(&mut frame, &newest_lastmod.to_le_bytes());
    frame
}

/// `SENT`: flooded or direct, the ACK to expect and how long to wait (ms).
pub fn sent(flood: bool, expected_ack: u32, timeout_ms: u32) -> Frame {
    let mut frame = frame(code::RESP_CODE_SENT);
    put(&mut frame, &[u8::from(flood)]);
    put(&mut frame, &expected_ack.to_le_bytes());
    put(&mut frame, &timeout_ms.to_le_bytes());
    frame
}

/// `CURR_TIME`.
pub fn current_time(seconds: u32) -> Frame {
    let mut frame = frame(code::RESP_CODE_CURR_TIME);
    put(&mut frame, &seconds.to_le_bytes());
    frame
}

/// `BATT_AND_STORAGE`: millivolts, then kB used and total.
pub fn battery_and_storage(millivolts: u16, used_kb: u32, total_kb: u32) -> Frame {
    let mut frame = frame(code::RESP_CODE_BATT_AND_STORAGE);
    put(&mut frame, &millivolts.to_le_bytes());
    put(&mut frame, &used_kb.to_le_bytes());
    put(&mut frame, &total_kb.to_le_bytes());
    frame
}

/// `NO_MORE_MESSAGES`.
pub fn no_more_messages() -> Frame {
    frame(code::RESP_CODE_NO_MORE_MESSAGES)
}

/// A received frame's route for the message frames: the path length byte
/// of a flood, `0xFF` for a direct one.
#[derive(Clone, Copy, Debug)]
pub struct Received {
    /// SNR in quarter-decibels.
    pub snr_q4: i8,
    /// Upstream `pkt->isRouteFlood() ? pkt->path_len : 0xFF`.
    pub path_len: u8,
    /// The sender's timestamp.
    pub timestamp: u32,
}

/// A direct message for the queue (upstream `queueMessage`): the V3 layout
/// with SNR for apps of version 3 and up.
pub fn contact_message(
    app_version: u8,
    from_prefix: &[u8; 6],
    txt_type: u8,
    received: Received,
    extra: &[u8],
    text: &[u8],
) -> Frame {
    let mut frame = if app_version >= 3 {
        let mut frame = frame(code::RESP_CODE_CONTACT_MSG_RECV_V3);
        put(&mut frame, &[received.snr_q4 as u8, 0, 0]);
        frame
    } else {
        frame(code::RESP_CODE_CONTACT_MSG_RECV)
    };
    put(&mut frame, from_prefix);
    put(&mut frame, &[received.path_len, txt_type]);
    put(&mut frame, &received.timestamp.to_le_bytes());
    // A room server's post: its author's key prefix.
    put(&mut frame, extra);
    put(&mut frame, text);
    frame
}

/// A channel message for the queue (upstream `onChannelMessageRecv`); the
/// text is `"name: text"` as it came.
pub fn channel_message(app_version: u8, channel: u8, received: Received, text: &[u8]) -> Frame {
    let mut frame = if app_version >= 3 {
        let mut frame = frame(code::RESP_CODE_CHANNEL_MSG_RECV_V3);
        put(&mut frame, &[received.snr_q4 as u8, 0, 0]);
        frame
    } else {
        frame(code::RESP_CODE_CHANNEL_MSG_RECV)
    };
    put(
        &mut frame,
        &[channel, received.path_len, code::TXT_TYPE_PLAIN],
    );
    put(&mut frame, &received.timestamp.to_le_bytes());
    put(&mut frame, text);
    frame
}

/// `CHANNEL_INFO`: index, name in 32 bytes, 128-bit secret.
pub fn channel_info(index: u8, name: &str, secret: &[u8; 16]) -> Frame {
    let mut frame = frame(code::RESP_CODE_CHANNEL_INFO);
    put(&mut frame, &[index]);
    put_field(&mut frame, name, 32);
    put(&mut frame, secret);
    frame
}

/// `EXPORT_CONTACT`: a signed ADVERT as it goes on air.
pub fn export_contact(advert: &[u8]) -> Frame {
    let mut frame = frame(code::RESP_CODE_EXPORT_CONTACT);
    put(&mut frame, advert);
    frame
}

/// `PRIVATE_KEY`: the 64-byte Ed25519 private key (scalar and prefix, as
/// upstream's `LocalIdentity::writeTo`).
pub fn private_key(key: &[u8; 64]) -> Frame {
    let mut frame = frame(code::RESP_CODE_PRIVATE_KEY);
    put(&mut frame, key);
    frame
}

/// `CUSTOM_VARS`: `name:value` pairs separated by commas (upstream sends
/// the board's sensor settings; empty for none).
pub fn custom_vars(pairs: &str) -> Frame {
    let mut frame = frame(code::RESP_CODE_CUSTOM_VARS);
    put(&mut frame, pairs.as_bytes());
    frame
}

/// `AUTOADD_CONFIG`: the `AUTO_ADD_*` bits and the hop limit (0: none).
pub fn autoadd_config(flags: u8, max_hops: u8) -> Frame {
    let mut frame = frame(code::RESP_CODE_AUTOADD_CONFIG);
    put(&mut frame, &[flags, max_hops]);
    frame
}

/// `ALLOWED_REPEAT_FREQ`: (lower, upper) kHz ranges.
pub fn allowed_repeat_frequencies(ranges: &[(u32, u32)]) -> Frame {
    let mut frame = frame(code::RESP_CODE_ALLOWED_REPEAT_FREQ);
    for (lower, upper) in ranges {
        put(&mut frame, &lower.to_le_bytes());
        put(&mut frame, &upper.to_le_bytes());
    }
    frame
}

/// `DEFAULT_FLOOD_SCOPE`: the region name (31-byte field, no `#`) and its
/// 16-byte key, or the code alone for none.
pub fn default_flood_scope(scope: Option<(&str, &[u8; 16])>) -> Frame {
    let mut frame = frame(code::RESP_CODE_DEFAULT_FLOOD_SCOPE);
    if let Some((name, key)) = scope {
        put_field(&mut frame, name, 31);
        put(&mut frame, key);
    }
    frame
}

/// `LOG_RX_DATA`: a received packet with its SNR (quarter dB) and RSSI;
/// `None` when it would not fit a frame (upstream sends nothing then).
pub fn push_log_rx(snr_q4: i8, rssi: i8, raw: &[u8]) -> Option<Frame> {
    if raw.len() + 3 > MAX_FRAME_SIZE {
        return None;
    }
    let mut frame = frame(code::PUSH_CODE_LOG_RX_DATA);
    put(&mut frame, &[snr_q4 as u8, rssi as u8]);
    put(&mut frame, raw);
    Some(frame)
}

/// Upstream `onRawDataRecv` (`RAW_DATA`) and `onControlDataRecv`
/// (`CONTROL_DATA`): a received payload with its SNR (quarter dB), RSSI and
/// a path byte (`0xFF` for raw data); `None` when it would not fit a frame
/// (upstream drops it then).
pub fn push_data(code: u8, snr_q4: i8, rssi: i8, path_len: u8, payload: &[u8]) -> Option<Frame> {
    if payload.len() + 4 > MAX_FRAME_SIZE {
        return None;
    }
    let mut frame = frame(code);
    put(&mut frame, &[snr_q4 as u8, rssi as u8, path_len]);
    put(&mut frame, payload);
    Some(frame)
}

/// `SIGN_START`: the most data one signature covers.
pub fn sign_start(max_len: u32) -> Frame {
    let mut frame = frame(code::RESP_CODE_SIGN_START);
    put(&mut frame, &[0]);
    put(&mut frame, &max_len.to_le_bytes());
    frame
}

/// `SIGNATURE`.
pub fn signature(signature: &[u8; 64]) -> Frame {
    let mut frame = frame(code::RESP_CODE_SIGNATURE);
    put(&mut frame, signature);
    frame
}

/// `ADVERT_PATH`: when the ADVERT came (epoch seconds), its raw path length
/// byte and the path.
pub fn advert_path(received: u32, path_len: u8, path: &[u8]) -> Frame {
    let mut frame = frame(code::RESP_CODE_ADVERT_PATH);
    put(&mut frame, &received.to_le_bytes());
    put(&mut frame, &[path_len]);
    put(&mut frame, path);
    frame
}

/// `STATS` core: battery, uptime, error flags, queued frames.
pub fn stats_core(millivolts: u16, uptime_secs: u32, err_flags: u16, queue_len: u8) -> Frame {
    let mut frame = frame(code::RESP_CODE_STATS);
    put(&mut frame, &[code::STATS_TYPE_CORE]);
    put(&mut frame, &millivolts.to_le_bytes());
    put(&mut frame, &uptime_secs.to_le_bytes());
    put(&mut frame, &err_flags.to_le_bytes());
    put(&mut frame, &[queue_len]);
    frame
}

/// `STATS` radio: noise floor (dBm), last RSSI (dBm) and SNR (quarter dB),
/// airtime sent and heard (s).
pub fn stats_radio(noise_floor: i16, rssi: i8, snr_q4: i8, tx_secs: u32, rx_secs: u32) -> Frame {
    let mut frame = frame(code::RESP_CODE_STATS);
    put(&mut frame, &[code::STATS_TYPE_RADIO]);
    put(&mut frame, &noise_floor.to_le_bytes());
    put(&mut frame, &[rssi as u8, snr_q4 as u8]);
    put(&mut frame, &tx_secs.to_le_bytes());
    put(&mut frame, &rx_secs.to_le_bytes());
    frame
}

/// Upstream's packet counts, in its order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PacketStats {
    /// Packets received.
    pub received: u32,
    /// Packets sent.
    pub sent: u32,
    /// Floods sent.
    pub sent_flood: u32,
    /// Direct packets sent.
    pub sent_direct: u32,
    /// Floods received.
    pub received_flood: u32,
    /// Direct packets received.
    pub received_direct: u32,
    /// Receive errors.
    pub receive_errors: u32,
}

/// `STATS` packets.
pub fn stats_packets(stats: &PacketStats) -> Frame {
    let mut frame = frame(code::RESP_CODE_STATS);
    put(&mut frame, &[code::STATS_TYPE_PACKETS]);
    for count in [
        stats.received,
        stats.sent,
        stats.sent_flood,
        stats.sent_direct,
        stats.received_flood,
        stats.received_direct,
        stats.receive_errors,
    ] {
        put(&mut frame, &count.to_le_bytes());
    }
    frame
}

/// `PUSH_CODE_TRACE_DATA` (upstream `onTraceRecv`): the hash list, one SNR
/// per hop (quarter dB) and the SNR of the last hop to us; `None` when it
/// would not fit a frame (upstream sends nothing then).
pub fn push_trace(
    flags: u8,
    tag: u32,
    auth: u32,
    hashes: &[u8],
    snrs: &[u8],
    final_snr_q4: i8,
) -> Option<Frame> {
    if hashes.len() > usize::from(u8::MAX) || 12 + hashes.len() + snrs.len() + 1 > MAX_FRAME_SIZE {
        return None;
    }
    let mut frame = frame(code::PUSH_CODE_TRACE_DATA);
    put(&mut frame, &[0, hashes.len() as u8, flags]);
    put(&mut frame, &tag.to_le_bytes());
    put(&mut frame, &auth.to_le_bytes());
    put(&mut frame, hashes);
    put(&mut frame, snrs);
    put(&mut frame, &[final_snr_q4 as u8]);
    Some(frame)
}

/// `PUSH_CODE_CONTACT_DELETED`: a contact replaced by a new one.
pub fn push_contact_deleted(key: &[u8; PUB_KEY_SIZE]) -> Frame {
    let mut frame = frame(code::PUSH_CODE_CONTACT_DELETED);
    put(&mut frame, key);
    frame
}

/// `PUSH_CODE_CONTACTS_FULL`.
pub fn push_contacts_full() -> Frame {
    frame(code::PUSH_CODE_CONTACTS_FULL)
}

/// `PUSH_CODE_MSG_WAITING`.
pub fn push_message_waiting() -> Frame {
    frame(code::PUSH_CODE_MSG_WAITING)
}

/// `PUSH_CODE_SEND_CONFIRMED`: the ACK and the round trip in ms.
pub fn push_send_confirmed(ack: u32, round_trip_ms: u32) -> Frame {
    let mut frame = frame(code::PUSH_CODE_SEND_CONFIRMED);
    put(&mut frame, &ack.to_le_bytes());
    put(&mut frame, &round_trip_ms.to_le_bytes());
    frame
}

/// A server's answer pushed to the app: `code`, a reserved 0, `head` (key
/// prefix or tag), then the answer, cut to fit a frame.
pub fn push_answer(code: u8, head: &[u8], answer: &[u8]) -> Frame {
    let mut frame = frame(code);
    put(&mut frame, &[0]);
    put(&mut frame, head);
    put(&mut frame, answer);
    frame
}

/// `LOGIN_SUCCESS` (upstream `onContactResponse`): the permissions byte,
/// the server's key prefix, and for a new-style answer its timestamp, ACL
/// permissions and firmware level.
pub fn push_login_success(permissions: u8, key: &[u8], newer: Option<(u32, u8, u8)>) -> Frame {
    let mut frame = frame(code::PUSH_CODE_LOGIN_SUCCESS);
    put(&mut frame, &[permissions]);
    put(&mut frame, &key[..6]);
    if let Some((tag, acl, firmware)) = newer {
        put(&mut frame, &tag.to_le_bytes());
        put(&mut frame, &[acl, firmware]);
    }
    frame
}

/// `PATH_DISCOVERY_RESPONSE`: the contact's route to it and the path the
/// answer came along, each as a length byte and hashes.
pub fn push_path_discovery(key: &[u8], out_path: (u8, &[u8]), in_path: (u8, &[u8])) -> Frame {
    let mut frame = frame(code::PUSH_CODE_PATH_DISCOVERY_RESPONSE);
    put(&mut frame, &[0]);
    put(&mut frame, &key[..6]);
    put(&mut frame, &[out_path.0]);
    put(&mut frame, out_path.1);
    put(&mut frame, &[in_path.0]);
    put(&mut frame, in_path.1);
    frame
}

/// `PATH_UPDATED`: a contact's route changed (upstream
/// `onContactPathUpdated`).
pub fn push_path_updated(key: &[u8; PUB_KEY_SIZE]) -> Frame {
    let mut frame = frame(code::PUSH_CODE_PATH_UPDATED);
    put(&mut frame, key);
    frame
}

/// `PUSH_CODE_ADVERT`: a known contact advertised again.
pub fn push_advert(key: &[u8; PUB_KEY_SIZE]) -> Frame {
    let mut frame = frame(code::PUSH_CODE_ADVERT);
    put(&mut frame, key);
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cli_reply_echoes_the_prefix_and_is_cut_to_the_frame() {
        assert_eq!(cli_prefix("01|ver"), ("01|", "ver"));
        assert_eq!(cli_prefix("ver"), ("", "ver"));
        assert_eq!(cli_prefix("01|x"), ("", "01|x"));
        assert_eq!(cli_reply("01|", "OK").as_slice(), b"\x1d01|OK");

        let long = "\u{e9}".repeat(200);
        let frame = cli_reply("", &long);
        assert_eq!(frame.len(), MAX_FRAME_SIZE);
        let text = core::str::from_utf8(&frame[1..]).unwrap();
        assert!(text.ends_with('\u{2026}'));
        assert!(text.starts_with("\u{e9}\u{e9}"));
    }

    #[test]
    fn device_info_is_82_bytes_in_upstream_order() {
        let frame = device_info(&DeviceInfo {
            max_contacts: 32,
            max_channels: 8,
            ble_pin: 123_456,
            build_date: "1 Dec 2026",
            manufacturer: "Heltec V3",
            version: "2.8.3-Oxi_abcdef0",
            repeat: true,
            path_hash_mode: 0,
        });
        assert_eq!(frame.len(), 1 + 3 + 4 + 12 + 40 + 20 + 2);
        assert_eq!(&frame[..4], &[13, 14, 16, 8]);
        assert_eq!(&frame[4..8], &123_456u32.to_le_bytes());
        assert_eq!(&frame[8..19], b"1 Dec 2026\0");
        assert_eq!(&frame[20..29], b"Heltec V3");
        assert_eq!(frame[29], 0);
        assert_eq!(&frame[60..77], b"2.8.3-Oxi_abcdef0");
        assert_eq!(&frame[80..], &[1, 0]);
    }

    #[test]
    fn self_info_ends_with_the_name() {
        let frame = self_info(&SelfInfo {
            tx_power_dbm: 22,
            max_tx_power_dbm: 22,
            public_key: [5; 32],
            lat: 1,
            lon: -1,
            multi_acks: 0,
            advert_location_policy: 0,
            telemetry_modes: 0,
            manual_add_contacts: 0,
            freq_khz: 869_618,
            bw_hz: 62_500,
            sf: 8,
            cr: 8,
            name: "Jenny",
        });
        assert_eq!(&frame[..4], &[5, 1, 22, 22]);
        assert_eq!(&frame[4..36], &[5; 32]);
        assert_eq!(&frame[36..40], &1i32.to_le_bytes());
        assert_eq!(&frame[40..44], &(-1i32).to_le_bytes());
        assert_eq!(&frame[48..52], &869_618u32.to_le_bytes());
        assert_eq!(&frame[52..56], &62_500u32.to_le_bytes());
        assert_eq!(&frame[56..58], &[8, 8]);
        assert_eq!(&frame[58..], b"Jenny");
    }

    #[test]
    fn the_settings_answers_are_laid_out_as_upstream() {
        assert_eq!(custom_vars("").as_slice(), &[21]);
        assert_eq!(autoadd_config(0x03, 0).as_slice(), &[25, 0x03, 0]);
        assert_eq!(
            allowed_repeat_frequencies(&[(433_000, 433_000)]).as_slice(),
            &[26, 0x68, 0x9B, 0x06, 0x00, 0x68, 0x9B, 0x06, 0x00]
        );
        assert_eq!(default_flood_scope(None).as_slice(), &[28]);
        let scope = default_flood_scope(Some(("madrid", &[7; 16])));
        assert_eq!(scope.len(), 1 + 31 + 16);
        assert_eq!(&scope[1..8], b"madrid\0");
        assert_eq!(&scope[32..], &[7; 16]);
        assert_eq!(
            push_log_rx(-10, -90, &[0x11, 0x22]).unwrap().as_slice(),
            &[0x88, 0xF6, 0xA6, 0x11, 0x22]
        );
        assert!(push_log_rx(0, 0, &[0; 174]).is_none());
    }

    #[test]
    fn a_contact_record_reads_back_through_add_update() {
        let mut record = ContactRecord::new([3; 32], "Pikachu");
        record.kind = crate::ADV_TYPE_REPEATER;
        record.last_advert = 77;
        record.lat = 40_000_000;
        record.lon = -3_000_000;
        record.lastmod = 99;
        let mut frame = contact(code::RESP_CODE_CONTACT, &record);
        assert_eq!(frame.len(), 148);
        frame[0] = code::CMD_ADD_UPDATE_CONTACT;
        let crate::command::Command::AddUpdateContact { contact, lastmod } =
            crate::command::parse(&frame)
        else {
            panic!("not a contact");
        };
        assert_eq!(lastmod, Some(99));
        record.lastmod = 0;
        assert_eq!(contact, record);
    }

    #[test]
    fn messages_in_both_layouts() {
        let received = Received {
            snr_q4: -10,
            path_len: 2,
            timestamp: 1000,
        };
        let v3 = contact_message(3, &[1, 2, 3, 4, 5, 6], 0, received, &[], b"hi");
        assert_eq!(
            v3.as_slice(),
            &[16, 0xF6, 0, 0, 1, 2, 3, 4, 5, 6, 2, 0, 0xE8, 3, 0, 0, b'h', b'i']
        );
        let old = contact_message(2, &[1, 2, 3, 4, 5, 6], 0, received, &[], b"hi");
        assert_eq!(old[0], 7);
        assert_eq!(old.len(), v3.len() - 3);
        let channel = channel_message(3, 1, received, b"Eevee: hi");
        assert_eq!(&channel[..11], &[17, 0xF6, 0, 0, 1, 2, 0, 0xE8, 3, 0, 0]);
        assert_eq!(&channel[11..], b"Eevee: hi");
    }

    #[test]
    fn short_answers() {
        assert_eq!(ok().as_slice(), &[0]);
        assert_eq!(err(code::ERR_CODE_NOT_FOUND).as_slice(), &[1, 2]);
        assert_eq!(
            sent(true, 0x0102_0304, 5000).as_slice(),
            &[6, 1, 4, 3, 2, 1, 0x88, 0x13, 0, 0]
        );
        assert_eq!(
            push_send_confirmed(7, 300).as_slice(),
            &[0x82, 7, 0, 0, 0, 0x2C, 1, 0, 0]
        );
        assert_eq!(battery_and_storage(4100, 10, 512).len(), 11);
        assert_eq!(end_of_contacts(5).as_slice(), &[4, 5, 0, 0, 0]);
        let info = channel_info(0, "Public", &[9; 16]);
        assert_eq!(info.len(), 1 + 1 + 32 + 16);
        assert_eq!(&info[2..8], b"Public");
        assert_eq!(info[8], 0);
    }
}
