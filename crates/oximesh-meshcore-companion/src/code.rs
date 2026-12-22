// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Frame codes, as upstream `MyMesh.cpp` (v1.18.0) defines them.

/// The app's first frame: its protocol version; answered with `DEVICE_INFO`.
pub const CMD_DEVICE_QUERY: u8 = 22;
/// The app's name; answered with `SELF_INFO`.
pub const CMD_APP_START: u8 = 1;
/// A direct message to a contact.
pub const CMD_SEND_TXT_MSG: u8 = 2;
/// A text on a channel.
pub const CMD_SEND_CHANNEL_TXT_MSG: u8 = 3;
/// The contact list.
pub const CMD_GET_CONTACTS: u8 = 4;
/// The node's clock.
pub const CMD_GET_DEVICE_TIME: u8 = 5;
/// Sets the node's clock (forward only).
pub const CMD_SET_DEVICE_TIME: u8 = 6;
/// Sends our ADVERT.
pub const CMD_SEND_SELF_ADVERT: u8 = 7;
/// Our name.
pub const CMD_SET_ADVERT_NAME: u8 = 8;
/// Adds or changes a contact.
pub const CMD_ADD_UPDATE_CONTACT: u8 = 9;
/// The next waiting message.
pub const CMD_SYNC_NEXT_MESSAGE: u8 = 10;
/// Frequency, bandwidth, SF, CR (and client repeat).
pub const CMD_SET_RADIO_PARAMS: u8 = 11;
/// TX power.
pub const CMD_SET_RADIO_TX_POWER: u8 = 12;
/// Forgets a contact's route.
pub const CMD_RESET_PATH: u8 = 13;
/// Our position for ADVERTs.
pub const CMD_SET_ADVERT_LATLON: u8 = 14;
/// Deletes a contact.
pub const CMD_REMOVE_CONTACT: u8 = 15;
/// Sends a contact's ADVERT to our neighbours.
pub const CMD_SHARE_CONTACT: u8 = 16;
/// A contact (or us) as a signed ADVERT.
pub const CMD_EXPORT_CONTACT: u8 = 17;
/// Takes a contact from such an ADVERT.
pub const CMD_IMPORT_CONTACT: u8 = 18;
/// Reboots.
pub const CMD_REBOOT: u8 = 19;
/// Battery and storage.
pub const CMD_GET_BATT_AND_STORAGE: u8 = 20;
/// Relay timing.
pub const CMD_SET_TUNING_PARAMS: u8 = 21;
/// Our private key.
pub const CMD_EXPORT_PRIVATE_KEY: u8 = 23;
/// Replaces our identity.
pub const CMD_IMPORT_PRIVATE_KEY: u8 = 24;
/// A raw payload along a path.
pub const CMD_SEND_RAW_DATA: u8 = 25;
/// Logs into a repeater or room server.
pub const CMD_SEND_LOGIN: u8 = 26;
/// Asks a node for its status.
pub const CMD_SEND_STATUS_REQ: u8 = 27;
/// Is a session open?
pub const CMD_HAS_CONNECTION: u8 = 28;
/// Ends a session.
pub const CMD_LOGOUT: u8 = 29;
/// One contact.
pub const CMD_GET_CONTACT_BY_KEY: u8 = 30;
/// One channel.
pub const CMD_GET_CHANNEL: u8 = 31;
/// Sets a channel.
pub const CMD_SET_CHANNEL: u8 = 32;
/// Starts signing.
pub const CMD_SIGN_START: u8 = 33;
/// Data to sign.
pub const CMD_SIGN_DATA: u8 = 34;
/// The signature.
pub const CMD_SIGN_FINISH: u8 = 35;
/// A trace along a path.
pub const CMD_SEND_TRACE_PATH: u8 = 36;
/// The BLE PIN.
pub const CMD_SET_DEVICE_PIN: u8 = 37;
/// Contact adding, telemetry permissions, ADVERT location, multi-ACKs.
pub const CMD_SET_OTHER_PARAMS: u8 = 38;
/// Asks for telemetry.
pub const CMD_SEND_TELEMETRY_REQ: u8 = 39;
/// Board variables.
pub const CMD_GET_CUSTOM_VARS: u8 = 40;
/// Sets a board variable.
pub const CMD_SET_CUSTOM_VAR: u8 = 41;
/// The path an ADVERT came over.
pub const CMD_GET_ADVERT_PATH: u8 = 42;
/// Relay timing.
pub const CMD_GET_TUNING_PARAMS: u8 = 43;
/// Any request to a contact.
pub const CMD_SEND_BINARY_REQ: u8 = 50;
/// Formats the storage.
pub const CMD_FACTORY_RESET: u8 = 51;
/// Finds the route to a contact.
pub const CMD_SEND_PATH_DISCOVERY_REQ: u8 = 52;
/// Region key for our floods.
pub const CMD_SET_FLOOD_SCOPE_KEY: u8 = 54;
/// A control packet, zero-hop.
pub const CMD_SEND_CONTROL_DATA: u8 = 55;
/// Counters.
pub const CMD_GET_STATS: u8 = 56;
/// A request without being a contact.
pub const CMD_SEND_ANON_REQ: u8 = 57;
/// Which ADVERTs become contacts.
pub const CMD_SET_AUTOADD_CONFIG: u8 = 58;
/// Which ADVERTs become contacts.
pub const CMD_GET_AUTOADD_CONFIG: u8 = 59;
/// Where the companion may repeat.
pub const CMD_GET_ALLOWED_REPEAT_FREQ: u8 = 60;
/// Path hash size.
pub const CMD_SET_PATH_HASH_MODE: u8 = 61;
/// A datagram on a channel.
pub const CMD_SEND_CHANNEL_DATA: u8 = 62;
/// The default region.
pub const CMD_SET_DEFAULT_FLOOD_SCOPE: u8 = 63;
/// The default region.
pub const CMD_GET_DEFAULT_FLOOD_SCOPE: u8 = 64;
/// A complete packet from the app.
pub const CMD_SEND_RAW_PACKET: u8 = 65;
/// A text command.
pub const CMD_RUN_CLI_COMMAND: u8 = 66;
/// The highest command code: the range a first byte must be in.
pub const CMD_MAX: u8 = CMD_RUN_CLI_COMMAND;

/// Done.
pub const RESP_CODE_OK: u8 = 0;
/// Failed; one more byte says why (`ERR_CODE_*`).
pub const RESP_CODE_ERR: u8 = 1;
/// The contact list starts; its total.
pub const RESP_CODE_CONTACTS_START: u8 = 2;
/// One contact.
pub const RESP_CODE_CONTACT: u8 = 3;
/// The contact list ended; the newest `lastmod`.
pub const RESP_CODE_END_OF_CONTACTS: u8 = 4;
/// Who the node is.
pub const RESP_CODE_SELF_INFO: u8 = 5;
/// A message left: flood or direct, its ACK and timeout.
pub const RESP_CODE_SENT: u8 = 6;
/// A direct message (apps before v3).
pub const RESP_CODE_CONTACT_MSG_RECV: u8 = 7;
/// A channel message (apps before v3).
pub const RESP_CODE_CHANNEL_MSG_RECV: u8 = 8;
/// The clock.
pub const RESP_CODE_CURR_TIME: u8 = 9;
/// No message waiting.
pub const RESP_CODE_NO_MORE_MESSAGES: u8 = 10;
/// A signed ADVERT.
pub const RESP_CODE_EXPORT_CONTACT: u8 = 11;
/// Battery and storage.
pub const RESP_CODE_BATT_AND_STORAGE: u8 = 12;
/// The firmware.
pub const RESP_CODE_DEVICE_INFO: u8 = 13;
/// Our private key.
pub const RESP_CODE_PRIVATE_KEY: u8 = 14;
/// Turned off in this firmware.
pub const RESP_CODE_DISABLED: u8 = 15;
/// A direct message, with SNR.
pub const RESP_CODE_CONTACT_MSG_RECV_V3: u8 = 16;
/// A channel message, with SNR.
pub const RESP_CODE_CHANNEL_MSG_RECV_V3: u8 = 17;
/// One channel.
pub const RESP_CODE_CHANNEL_INFO: u8 = 18;
/// Answer to `SIGN_START`: the most data one signature covers.
pub const RESP_CODE_SIGN_START: u8 = 19;
/// Answer to `SIGN_FINISH`: the 64-byte Ed25519 signature.
pub const RESP_CODE_SIGNATURE: u8 = 20;
/// Answer to `GET_CUSTOM_VARS`: `name:value` pairs, comma separated.
pub const RESP_CODE_CUSTOM_VARS: u8 = 21;
/// Answer to `GET_ADVERT_PATH`: when and along which path an ADVERT came.
pub const RESP_CODE_ADVERT_PATH: u8 = 22;
/// Answer to `GET_STATS`; the second byte is the `STATS_TYPE_*`.
pub const RESP_CODE_STATS: u8 = 24;
/// Answer to `GET_AUTOADD_CONFIG`.
pub const RESP_CODE_AUTOADD_CONFIG: u8 = 25;
/// Answer to `GET_ALLOWED_REPEAT_FREQ` (upstream `RESP_ALLOWED_REPEAT_FREQ`).
pub const RESP_CODE_ALLOWED_REPEAT_FREQ: u8 = 26;
/// A channel datagram.
pub const RESP_CODE_CHANNEL_DATA_RECV: u8 = 27;
/// Answer to `GET_DEFAULT_FLOOD_SCOPE`.
pub const RESP_CODE_DEFAULT_FLOOD_SCOPE: u8 = 28;
/// Answer to `RUN_CLI_COMMAND`: the reply text.
pub const RESP_CODE_CLI_REPLY: u8 = 29;

/// `autoadd_config` bit: a new contact replaces the oldest non-favourite
/// when the list is full.
pub const AUTO_ADD_OVERWRITE_OLDEST: u8 = 1 << 0;
/// `autoadd_config` bit: chat (companion) nodes are added on their advert.
pub const AUTO_ADD_CHAT: u8 = 1 << 1;
/// `autoadd_config` bit: repeaters are added on their advert.
pub const AUTO_ADD_REPEATER: u8 = 1 << 2;
/// `autoadd_config` bit: room servers are added on their advert.
pub const AUTO_ADD_ROOM_SERVER: u8 = 1 << 3;
/// `autoadd_config` bit: sensors are added on their advert.
pub const AUTO_ADD_SENSOR: u8 = 1 << 4;

/// A known contact sent an ADVERT: its key.
pub const PUSH_CODE_ADVERT: u8 = 0x80;
/// A contact's route changed.
pub const PUSH_CODE_PATH_UPDATED: u8 = 0x81;
/// A sent message was acknowledged: its ACK and round trip.
pub const PUSH_CODE_SEND_CONFIRMED: u8 = 0x82;
/// A message is waiting: the app fetches it with `SYNC_NEXT_MESSAGE`.
pub const PUSH_CODE_MSG_WAITING: u8 = 0x83;
/// A new contact from an ADVERT: the whole record.
pub const PUSH_CODE_NEW_ADVERT: u8 = 0x8A;
/// Raw data received (`onRawDataRecv`).
pub const PUSH_CODE_RAW_DATA: u8 = 0x84;
/// A login was accepted.
pub const PUSH_CODE_LOGIN_SUCCESS: u8 = 0x85;
/// A login was refused.
pub const PUSH_CODE_LOGIN_FAIL: u8 = 0x86;
/// A status request's answer.
pub const PUSH_CODE_STATUS_RESPONSE: u8 = 0x87;
/// A telemetry request's answer.
pub const PUSH_CODE_TELEMETRY_RESPONSE: u8 = 0x8B;
/// A binary request's answer (and unmatched responses).
pub const PUSH_CODE_BINARY_RESPONSE: u8 = 0x8C;
/// A path discovery's answer.
pub const PUSH_CODE_PATH_DISCOVERY_RESPONSE: u8 = 0x8D;
/// Control data received (`onControlDataRecv`).
pub const PUSH_CODE_CONTROL_DATA: u8 = 0x8E;
/// Push: a packet the radio received, raw, for the app's RX log (upstream
/// `logRxRaw`).
pub const PUSH_CODE_LOG_RX_DATA: u8 = 0x88;
/// Push: a TRACE reached the end of its path here.
pub const PUSH_CODE_TRACE_DATA: u8 = 0x89;
/// Push: a contact was replaced by a new one (its key).
pub const PUSH_CODE_CONTACT_DELETED: u8 = 0x8F;
/// Push: a new contact could not be added, the list is full.
pub const PUSH_CODE_CONTACTS_FULL: u8 = 0x90;

/// `GET_STATS`: battery, uptime, error flags, queue.
pub const STATS_TYPE_CORE: u8 = 0;
/// `GET_STATS`: noise floor, last signal, airtime.
pub const STATS_TYPE_RADIO: u8 = 1;
/// `GET_STATS`: packet counts.
pub const STATS_TYPE_PACKETS: u8 = 2;

/// The most data `SIGN_DATA` takes between `SIGN_START` and `SIGN_FINISH`.
pub const MAX_SIGN_DATA_LEN: u32 = 8 * 1024;

/// Unknown command, or one that does not fit its layout.
pub const ERR_CODE_UNSUPPORTED_CMD: u8 = 1;
/// No such contact or channel.
pub const ERR_CODE_NOT_FOUND: u8 = 2;
/// No room (table or send queue).
pub const ERR_CODE_TABLE_FULL: u8 = 3;
/// Not now.
pub const ERR_CODE_BAD_STATE: u8 = 4;
/// Storage failed.
pub const ERR_CODE_FILE_IO_ERROR: u8 = 5;
/// A value out of range.
pub const ERR_CODE_ILLEGAL_ARG: u8 = 6;

/// Upstream `TXT_TYPE_PLAIN`.
pub const TXT_TYPE_PLAIN: u8 = 0;
