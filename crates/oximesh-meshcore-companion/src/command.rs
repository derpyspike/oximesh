//! Commands from the app, read with upstream's length checks. A frame that
//! fails its check falls through to `ERR_CODE_UNSUPPORTED_CMD` upstream, so
//! [`parse`] gives [`Command::Unsupported`] for it, as for unknown codes.
//! Numbers are little-endian.

use crate::{code, name_from, ContactRecord, MAX_PATH_SIZE, PUB_KEY_SIZE};

/// A command, borrowing its variable parts from the frame.
#[derive(Clone, Debug, PartialEq)]
pub enum Command<'a> {
    /// `DEVICE_QUERY`: the protocol version the app understands.
    DeviceQuery {
        /// Upstream `app_target_ver`.
        app_version: u8,
    },
    /// `APP_START`.
    AppStart,
    /// `SEND_TXT_MSG`.
    SendText {
        /// `TXT_TYPE_*`.
        txt_type: u8,
        /// Retry count (0..3), part of the ACK.
        attempt: u8,
        /// The app's timestamp for the message.
        timestamp: u32,
        /// The first 6 bytes of the contact's key.
        key_prefix: [u8; 6],
        /// The text.
        text: &'a [u8],
    },
    /// `SEND_CHANNEL_TXT_MSG`.
    SendChannelText {
        /// `TXT_TYPE_*`.
        txt_type: u8,
        /// Channel index.
        channel: u8,
        /// The app's timestamp.
        timestamp: u32,
        /// The text (our name is put in front).
        text: &'a [u8],
    },
    /// `GET_CONTACTS`: those changed after `since` (0: all).
    GetContacts {
        /// Upstream `_iter_filter_since`.
        since: u32,
    },
    /// `GET_DEVICE_TIME`.
    GetTime,
    /// `SET_DEVICE_TIME`.
    SetTime(u32),
    /// `SEND_SELF_ADVERT`: flooded or zero-hop.
    SendSelfAdvert {
        /// Flood (else zero-hop).
        flood: bool,
    },
    /// `SET_ADVERT_NAME`.
    SetName(&'a [u8]),
    /// `ADD_UPDATE_CONTACT`; `lastmod` when the app sent one.
    AddUpdateContact {
        /// The record.
        contact: ContactRecord,
        /// The app's `lastmod`, else the node's clock.
        lastmod: Option<u32>,
    },
    /// `SYNC_NEXT_MESSAGE`.
    SyncNextMessage,
    /// `SET_RADIO_PARAMS`.
    SetRadio {
        /// kHz.
        freq_khz: u32,
        /// Hz.
        bw_hz: u32,
        /// 5..=12.
        sf: u8,
        /// 5..=8.
        cr: u8,
        /// Client repeat (v9+), off when absent.
        repeat: bool,
    },
    /// `SET_RADIO_TX_POWER` in dBm.
    SetTxPower(i8),
    /// `RESET_PATH`.
    ResetPath([u8; PUB_KEY_SIZE]),
    /// `SET_ADVERT_LATLON` in 1e-6 degrees.
    SetPosition {
        /// Latitude.
        lat: i32,
        /// Longitude.
        lon: i32,
    },
    /// `REMOVE_CONTACT`.
    RemoveContact([u8; PUB_KEY_SIZE]),
    /// `EXPORT_CONTACT`: a contact, or ourselves when `None`.
    ExportContact(Option<[u8; PUB_KEY_SIZE]>),
    /// `REBOOT` (with the word `reboot`).
    Reboot,
    /// `GET_BATT_AND_STORAGE`.
    GetBatteryAndStorage,
    /// `EXPORT_PRIVATE_KEY`.
    ExportPrivateKey,
    /// `GET_CONTACT_BY_KEY`.
    GetContact([u8; PUB_KEY_SIZE]),
    /// `GET_CHANNEL`.
    GetChannel(u8),
    /// `SET_CHANNEL` with a 128-bit secret.
    SetChannel {
        /// Index.
        index: u8,
        /// Name (32-byte field).
        name: &'a [u8],
        /// Secret.
        secret: [u8; 16],
    },
    /// `GET_CUSTOM_VARS`.
    GetCustomVars,
    /// `GET_AUTOADD_CONFIG`.
    GetAutoAddConfig,
    /// `GET_ALLOWED_REPEAT_FREQ`.
    GetAllowedRepeatFrequencies,
    /// `GET_DEFAULT_FLOOD_SCOPE`.
    GetDefaultFloodScope,
    /// `SET_DEFAULT_FLOOD_SCOPE`: a region name (no `#`) and its key, or
    /// `None` to clear it (the bare command code).
    SetDefaultFloodScope(Option<(&'a [u8], [u8; 16])>),
    /// `IMPORT_CONTACT`: an ADVERT as `EXPORT_CONTACT` gives it.
    ImportContact(&'a [u8]),
    /// `SIGN_START`.
    SignStart,
    /// `SIGN_DATA`: more data to sign.
    SignData(&'a [u8]),
    /// `SIGN_FINISH`.
    SignFinish,
    /// `SEND_TRACE_PATH`.
    SendTrace {
        /// Tag the answer carries.
        tag: u32,
        /// Auth code.
        auth: u32,
        /// Flags; the low two bits are the path hash size (1 << n bytes).
        flags: u8,
        /// The repeater hashes to go through.
        path: &'a [u8],
    },
    /// `GET_ADVERT_PATH`: the contact's key (its first 7 bytes are used).
    GetAdvertPath([u8; PUB_KEY_SIZE]),
    /// `GET_STATS` with its `STATS_TYPE_*`.
    GetStats(u8),
    /// `SHARE_CONTACT`: send the contact's ADVERT zero-hop.
    ShareContact([u8; PUB_KEY_SIZE]),
    /// `SET_DEVICE_PIN`: 0 or a six-digit PIN (checked by the node).
    SetDevicePin(u32),
    /// `SET_PATH_HASH_MODE`: path hash size minus one.
    SetPathHashMode(u8),
    /// `SET_TUNING_PARAMS` (its values are not read).
    SetTuning,
    /// `GET_TUNING_PARAMS`.
    GetTuning,
    /// `SET_OTHER_PARAMS`; older apps send fewer fields.
    SetOtherParams {
        /// `manual_add_contacts`.
        manual_add: u8,
        /// Telemetry modes: base (bits 0-1), location (2-3), environment (4-5).
        telemetry: Option<u8>,
        /// Advert location policy: 0 none, 1 share.
        advert_location: Option<u8>,
        /// Extra ACKs.
        multi_acks: Option<u8>,
    },
    /// `SET_AUTOADD_CONFIG`.
    SetAutoAdd {
        /// `AUTO_ADD_*` bits.
        flags: u8,
        /// Hop limit (0 none), when sent.
        max_hops: Option<u8>,
    },
    /// `RUN_CLI_COMMAND`: a text command line.
    RunCli(&'a [u8]),
    /// Anything else: answered with `ERR_CODE_UNSUPPORTED_CMD`.
    Unsupported(u8),
}

/// Upstream `MAX_PACKET_PAYLOAD`.
const MAX_PACKET_PAYLOAD: usize = 184;

fn u32_at(frame: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([frame[at], frame[at + 1], frame[at + 2], frame[at + 3]])
}

fn i32_at(frame: &[u8], at: usize) -> i32 {
    u32_at(frame, at) as i32
}

fn key_at(frame: &[u8], at: usize) -> [u8; PUB_KEY_SIZE] {
    let mut key = [0; PUB_KEY_SIZE];
    key.copy_from_slice(&frame[at..at + PUB_KEY_SIZE]);
    key
}

/// Upstream `updateContactFromFrame`: key, type, flags, route, name and
/// ADVERT time, then optionally position and `lastmod`.
fn contact_from(frame: &[u8]) -> (ContactRecord, Option<u32>) {
    let mut i = 1;
    let key = key_at(frame, i);
    i += PUB_KEY_SIZE;
    let mut contact = ContactRecord::new(key, "");
    contact.kind = frame[i];
    contact.flags = frame[i + 1];
    contact.out_path_len = frame[i + 2];
    i += 3;
    contact
        .out_path
        .copy_from_slice(&frame[i..i + MAX_PATH_SIZE]);
    i += MAX_PATH_SIZE;
    contact.name = name_from(&frame[i..i + 32]);
    i += 32;
    contact.last_advert = u32_at(frame, i);
    i += 4;
    let mut lastmod = None;
    if frame.len() >= i + 8 {
        contact.lat = i32_at(frame, i);
        contact.lon = i32_at(frame, i + 4);
        i += 8;
        if frame.len() >= i + 4 {
            lastmod = Some(u32_at(frame, i));
        }
    }
    (contact, lastmod)
}

/// The full `ADD_UPDATE_CONTACT` record: everything up to the ADVERT time.
const CONTACT_FRAME_MIN: usize = 1 + PUB_KEY_SIZE + 3 + MAX_PATH_SIZE + 32 + 4;

/// Reads one frame from the app.
pub fn parse(frame: &[u8]) -> Command<'_> {
    let Some(&code) = frame.first() else {
        return Command::Unsupported(0);
    };
    let len = frame.len();
    let has_key = len > PUB_KEY_SIZE;
    match code {
        code::CMD_DEVICE_QUERY if len >= 2 => Command::DeviceQuery {
            app_version: frame[1],
        },
        code::CMD_APP_START if len >= 8 => Command::AppStart,
        code::CMD_SEND_TXT_MSG if len >= 14 => {
            let mut key_prefix = [0; 6];
            key_prefix.copy_from_slice(&frame[7..13]);
            Command::SendText {
                txt_type: frame[1],
                attempt: frame[2],
                timestamp: u32_at(frame, 3),
                key_prefix,
                text: &frame[13..],
            }
        }
        code::CMD_SEND_CHANNEL_TXT_MSG if len >= 7 => Command::SendChannelText {
            txt_type: frame[1],
            channel: frame[2],
            timestamp: u32_at(frame, 3),
            text: &frame[7..],
        },
        code::CMD_GET_CONTACTS => Command::GetContacts {
            since: if len >= 5 { u32_at(frame, 1) } else { 0 },
        },
        code::CMD_GET_DEVICE_TIME => Command::GetTime,
        code::CMD_SET_DEVICE_TIME if len >= 5 => Command::SetTime(u32_at(frame, 1)),
        code::CMD_SEND_SELF_ADVERT => Command::SendSelfAdvert {
            flood: len >= 2 && frame[1] == 1,
        },
        code::CMD_SET_ADVERT_NAME if len >= 2 => Command::SetName(&frame[1..]),
        // Upstream takes 36 bytes and reads the rest of the record from
        // whatever is in its buffer; a frame without the whole record is
        // refused here instead.
        code::CMD_ADD_UPDATE_CONTACT if len >= CONTACT_FRAME_MIN => {
            let (contact, lastmod) = contact_from(frame);
            Command::AddUpdateContact { contact, lastmod }
        }
        code::CMD_SYNC_NEXT_MESSAGE => Command::SyncNextMessage,
        code::CMD_SET_RADIO_PARAMS if len >= 11 => Command::SetRadio {
            freq_khz: u32_at(frame, 1),
            bw_hz: u32_at(frame, 5),
            sf: frame[9],
            cr: frame[10],
            repeat: len > 11 && frame[11] != 0,
        },
        code::CMD_SET_RADIO_TX_POWER if len >= 2 => Command::SetTxPower(frame[1] as i8),
        code::CMD_RESET_PATH if has_key => Command::ResetPath(key_at(frame, 1)),
        code::CMD_SET_ADVERT_LATLON if len >= 9 => Command::SetPosition {
            lat: i32_at(frame, 1),
            lon: i32_at(frame, 5),
        },
        code::CMD_REMOVE_CONTACT if has_key => Command::RemoveContact(key_at(frame, 1)),
        code::CMD_EXPORT_CONTACT => Command::ExportContact(has_key.then(|| key_at(frame, 1))),
        code::CMD_REBOOT if frame.get(1..7) == Some(b"reboot".as_slice()) => Command::Reboot,
        code::CMD_GET_BATT_AND_STORAGE => Command::GetBatteryAndStorage,
        code::CMD_EXPORT_PRIVATE_KEY => Command::ExportPrivateKey,
        code::CMD_GET_CONTACT_BY_KEY if has_key => Command::GetContact(key_at(frame, 1)),
        code::CMD_GET_CHANNEL if len >= 2 => Command::GetChannel(frame[1]),
        // A 256-bit secret is "not supported (yet)" upstream.
        code::CMD_SET_CHANNEL if (2 + 32 + 16..2 + 32 + 32).contains(&len) => {
            let mut secret = [0; 16];
            secret.copy_from_slice(&frame[34..50]);
            Command::SetChannel {
                index: frame[1],
                name: &frame[2..34],
                secret,
            }
        }
        code::CMD_GET_CUSTOM_VARS => Command::GetCustomVars,
        code::CMD_GET_AUTOADD_CONFIG => Command::GetAutoAddConfig,
        code::CMD_GET_ALLOWED_REPEAT_FREQ => Command::GetAllowedRepeatFrequencies,
        code::CMD_GET_DEFAULT_FLOOD_SCOPE => Command::GetDefaultFloodScope,
        // Upstream: name in a 31-byte field, then the 16-byte key; anything
        // shorter clears the scope.
        code::CMD_SET_DEFAULT_FLOOD_SCOPE if len >= 1 + 31 + 16 => {
            let field = &frame[1..32];
            let name = &field[..field.iter().position(|&b| b == 0).unwrap_or(31)];
            let mut key = [0u8; 16];
            key.copy_from_slice(&frame[32..48]);
            Command::SetDefaultFloodScope(Some((name, key)))
        }
        code::CMD_SET_DEFAULT_FLOOD_SCOPE => Command::SetDefaultFloodScope(None),
        code::CMD_IMPORT_CONTACT if len > 2 + 32 + 64 => Command::ImportContact(&frame[1..]),
        code::CMD_SIGN_START => Command::SignStart,
        code::CMD_SIGN_DATA if len > 1 => Command::SignData(&frame[1..]),
        code::CMD_SIGN_FINISH => Command::SignFinish,
        // Upstream: `len - 10 < MAX_PACKET_PAYLOAD - 5`.
        code::CMD_SEND_TRACE_PATH if len > 10 && len - 10 < MAX_PACKET_PAYLOAD - 5 => {
            Command::SendTrace {
                tag: u32_at(frame, 1),
                auth: u32_at(frame, 5),
                flags: frame[9],
                path: &frame[10..],
            }
        }
        code::CMD_GET_ADVERT_PATH if len >= PUB_KEY_SIZE + 2 => {
            Command::GetAdvertPath(key_at(frame, 2))
        }
        code::CMD_GET_STATS if len >= 2 => Command::GetStats(frame[1]),
        code::CMD_SHARE_CONTACT if has_key => Command::ShareContact(key_at(frame, 1)),
        code::CMD_SET_DEVICE_PIN if len >= 5 => Command::SetDevicePin(u32_at(frame, 1)),
        code::CMD_SET_PATH_HASH_MODE if len >= 3 && frame[1] == 0 => {
            Command::SetPathHashMode(frame[2])
        }
        code::CMD_SET_TUNING_PARAMS => Command::SetTuning,
        code::CMD_SET_OTHER_PARAMS if len >= 2 => Command::SetOtherParams {
            manual_add: frame[1],
            telemetry: frame.get(2).copied(),
            advert_location: frame.get(3).copied(),
            multi_acks: frame.get(4).copied(),
        },
        code::CMD_SET_AUTOADD_CONFIG if len >= 2 => Command::SetAutoAdd {
            flags: frame[1],
            max_hops: frame.get(2).copied(),
        },
        code::CMD_GET_TUNING_PARAMS => Command::GetTuning,
        code::CMD_RUN_CLI_COMMAND if len >= 3 => Command::RunCli(&frame[1..]),
        other => Command::Unsupported(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handshake() {
        assert_eq!(parse(&[22, 3]), Command::DeviceQuery { app_version: 3 });
        assert_eq!(parse(b"\x01\0\0\0\0\0\0\0mccli"), Command::AppStart);
        // Too short: unsupported, as upstream.
        assert_eq!(parse(&[1, 0, 0]), Command::Unsupported(1));
        assert_eq!(parse(&[22]), Command::Unsupported(22));
    }

    #[test]
    fn a_direct_text() {
        let mut frame = heapless::Vec::<u8, 64>::new();
        frame.extend_from_slice(&[2, 0, 1]).unwrap();
        frame
            .extend_from_slice(&0x6789_ABCDu32.to_le_bytes())
            .unwrap();
        frame.extend_from_slice(&[1, 2, 3, 4, 5, 6]).unwrap();
        frame.extend_from_slice(b"hola").unwrap();
        assert_eq!(
            parse(&frame),
            Command::SendText {
                txt_type: 0,
                attempt: 1,
                timestamp: 0x6789_ABCD,
                key_prefix: [1, 2, 3, 4, 5, 6],
                text: b"hola",
            }
        );
    }

    #[test]
    fn a_cli_line() {
        assert_eq!(parse(b"\x42ver"), Command::RunCli(b"ver"));
        assert_eq!(parse(b"\x42v"), Command::Unsupported(66));
    }

    #[test]
    fn a_channel_text_and_contacts_since() {
        let frame = [3, 0, 2, 1, 0, 0, 0, b'h', b'i'];
        assert_eq!(
            parse(&frame),
            Command::SendChannelText {
                txt_type: 0,
                channel: 2,
                timestamp: 1,
                text: b"hi",
            }
        );
        assert_eq!(parse(&[4]), Command::GetContacts { since: 0 });
        assert_eq!(
            parse(&[4, 0x10, 0, 0, 0]),
            Command::GetContacts { since: 16 }
        );
    }

    #[test]
    fn radio_settings_with_and_without_repeat() {
        let mut frame = [0u8; 12];
        frame[0] = 11;
        frame[1..5].copy_from_slice(&869_525u32.to_le_bytes());
        frame[5..9].copy_from_slice(&250_000u32.to_le_bytes());
        frame[9] = 11;
        frame[10] = 5;
        frame[11] = 1;
        let expected = |repeat| Command::SetRadio {
            freq_khz: 869_525,
            bw_hz: 250_000,
            sf: 11,
            cr: 5,
            repeat,
        };
        assert_eq!(parse(&frame), expected(true));
        assert_eq!(parse(&frame[..11]), expected(false));
        assert_eq!(parse(&[12, 0xF7]), Command::SetTxPower(-9));
    }

    #[test]
    fn a_whole_contact_record() {
        let mut frame = [0u8; 148];
        frame[0] = 9;
        frame[1..33].copy_from_slice(&[7; 32]);
        frame[33] = 2; // repeater
        frame[34] = 1; // flags
        frame[35] = 0xFF;
        frame[100..106].copy_from_slice(b"Rep 1\0");
        frame[132..136].copy_from_slice(&1000u32.to_le_bytes());
        frame[136..140].copy_from_slice(&40_416_775i32.to_le_bytes());
        frame[140..144].copy_from_slice(&(-3_703_790i32).to_le_bytes());
        frame[144..148].copy_from_slice(&5u32.to_le_bytes());
        let Command::AddUpdateContact { contact, lastmod } = parse(&frame) else {
            panic!("not a contact");
        };
        assert_eq!(contact.public_key, [7; 32]);
        assert_eq!(contact.kind, 2);
        assert_eq!(contact.flags, 1);
        assert_eq!(contact.out_path_len, 0xFF);
        assert_eq!(contact.name.as_str(), "Rep 1");
        assert_eq!(contact.last_advert, 1000);
        assert_eq!((contact.lat, contact.lon), (40_416_775, -3_703_790));
        assert_eq!(lastmod, Some(5));
        // Without position and lastmod.
        let Command::AddUpdateContact { contact, lastmod } = parse(&frame[..136]) else {
            panic!("not a contact");
        };
        assert_eq!((contact.lat, contact.lon, lastmod), (0, 0, None));
        assert_eq!(parse(&frame[..100]), Command::Unsupported(9));
    }

    #[test]
    fn keys_reboot_and_channels() {
        let mut frame = [0u8; 33];
        frame[0] = 30;
        frame[1] = 9;
        assert!(matches!(parse(&frame), Command::GetContact(key) if key[0] == 9));
        assert_eq!(parse(&frame[..32]), Command::Unsupported(30));
        frame[0] = 17;
        assert!(matches!(parse(&frame), Command::ExportContact(Some(_))));
        assert_eq!(parse(&[17]), Command::ExportContact(None));
        assert_eq!(parse(b"\x13reboot"), Command::Reboot);
        assert_eq!(parse(b"\x13rebo"), Command::Unsupported(19));

        let mut set = [0u8; 50];
        set[0] = 32;
        set[1] = 1;
        set[2..8].copy_from_slice(b"Madrid");
        set[34..50].copy_from_slice(&[0xAB; 16]);
        assert_eq!(
            parse(&set),
            Command::SetChannel {
                index: 1,
                name: &set[2..34],
                secret: [0xAB; 16],
            }
        );
        let long = [32u8; 66];
        assert_eq!(parse(&long), Command::Unsupported(32));
    }

    #[test]
    fn unknown_and_empty() {
        assert_eq!(parse(&[]), Command::Unsupported(0));
        assert_eq!(parse(&[26, 0]), Command::Unsupported(26));
        assert_eq!(parse(&[40]), Command::GetCustomVars);
        assert_eq!(parse(&[59]), Command::GetAutoAddConfig);
        assert_eq!(parse(&[60]), Command::GetAllowedRepeatFrequencies);
        assert_eq!(parse(&[64]), Command::GetDefaultFloodScope);
        assert_eq!(parse(&[63]), Command::SetDefaultFloodScope(None));
        let mut set = [0u8; 48];
        set[0] = 63;
        set[1..7].copy_from_slice(b"madrid");
        set[32..48].copy_from_slice(&[9; 16]);
        assert_eq!(
            parse(&set),
            Command::SetDefaultFloodScope(Some((b"madrid".as_slice(), [9; 16])))
        );
        assert_eq!(parse(&[99]), Command::Unsupported(99));
    }

    #[test]
    fn trace_stats_signing_and_advert_path() {
        let mut trace = [0u8; 12];
        trace[0] = 36;
        trace[1..5].copy_from_slice(&0xAABB_CCDDu32.to_le_bytes());
        trace[5..9].copy_from_slice(&9u32.to_le_bytes());
        trace[9] = 1;
        trace[10..12].copy_from_slice(&[0x12, 0x34]);
        assert_eq!(
            parse(&trace),
            Command::SendTrace {
                tag: 0xAABB_CCDD,
                auth: 9,
                flags: 1,
                path: &[0x12, 0x34],
            }
        );
        // No hop at all, or more path than upstream's payload limit.
        assert_eq!(parse(&trace[..10]), Command::Unsupported(36));
        let long = [36u8; 10 + 179];
        assert_eq!(parse(&long), Command::Unsupported(36));
        assert!(matches!(
            parse(&long[..10 + 178]),
            Command::SendTrace { .. }
        ));

        assert_eq!(parse(&[56, 2]), Command::GetStats(2));
        assert_eq!(parse(&[56]), Command::Unsupported(56));
        assert_eq!(parse(&[33]), Command::SignStart);
        assert_eq!(parse(&[34, 1, 2]), Command::SignData(&[1, 2]));
        assert_eq!(parse(&[34]), Command::Unsupported(34));
        assert_eq!(parse(&[35]), Command::SignFinish);

        let mut ask = [7u8; 34];
        ask[0] = 42;
        assert_eq!(parse(&ask), Command::GetAdvertPath([7; 32]));
        assert_eq!(parse(&ask[..33]), Command::Unsupported(42));
        let import = [18u8; 99];
        assert_eq!(parse(&import), Command::ImportContact(&import[1..]));
        assert_eq!(parse(&import[..98]), Command::Unsupported(18));
    }

    #[test]
    fn pin_path_hash_share_and_tuning() {
        assert_eq!(
            parse(&[37, 0x40, 0xE2, 0x01, 0]),
            Command::SetDevicePin(123_456)
        );
        assert_eq!(parse(&[37, 1, 2, 3]), Command::Unsupported(37));
        assert_eq!(parse(&[61, 0, 2]), Command::SetPathHashMode(2));
        assert_eq!(parse(&[61, 1, 2]), Command::Unsupported(61));
        let mut share = [5u8; 33];
        share[0] = 16;
        assert_eq!(parse(&share), Command::ShareContact([5; 32]));
        assert_eq!(parse(&[21, 1, 2]), Command::SetTuning);
        assert_eq!(parse(&[43]), Command::GetTuning);
        assert_eq!(
            parse(&[38, 1, 0x26, 1]),
            Command::SetOtherParams {
                manual_add: 1,
                telemetry: Some(0x26),
                advert_location: Some(1),
                multi_acks: None,
            }
        );
        assert_eq!(parse(&[38]), Command::Unsupported(38));
        assert_eq!(
            parse(&[58, 0x07, 3]),
            Command::SetAutoAdd {
                flags: 0x07,
                max_hops: Some(3),
            }
        );
    }
}
