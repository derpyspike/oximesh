// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Local AdminMessage handling.
//!
//! This is the phone-facing admin path: a `ToRadio.Packet` with
//! `ADMIN_APP` is applied locally instead of being transmitted. The remote
//! over-the-air admin path still needs PKI/session-key support.

use core::sync::atomic::{AtomicU32, Ordering};

use oximesh_mesh::payload::{ack_data, decode_admin, encode_admin, nak_data};
use oximesh_mesh::Protection;
use oximesh_proto::meshtastic::{
    AdminMessage, AdminMessage_, BluetoothConnectionStatus, Config, Config_, Data,
    DeviceConnectionStatus, DeviceUIConfig, MeshPacket, MeshPacket_, ModuleConfig, ModuleConfig_,
    NetworkConnectionStatus, NodeRemoteHardwarePinsResponse, PortNum, Routing_,
    SerialConnectionStatus, WifiConnectionStatus,
};

use crate::phone_data::device_metadata;
use crate::state::{self, RadioCommand, SaveRequest, RADIO_COMMANDS};

static NEXT_ID: AtomicU32 = AtomicU32::new(0x4000_0000);

/// C++ `hasOpenEditTransaction`: a client's begin/commit edit transaction
/// is open, so a change that needs a reboot does not reboot (C++ reboots
/// only outside one, and not at the commit).
static EDIT_OPEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// When the open transaction last did something (`editTransactionActivityMs`).
static EDIT_ACTIVITY_MS: AtomicU32 = AtomicU32::new(0);
/// C++ `EDIT_TRANSACTION_IDLE_MS`: an abandoned transaction ends after this.
const EDIT_TRANSACTION_IDLE_MS: u32 = 60_000;
/// C++ `DEFAULT_REBOOT_SECONDS`.
const DEFAULT_REBOOT_SECONDS: i32 = 7;

/// Whether an edit transaction is open (C++ `expireStaleEditTransaction`
/// closes one idle for a minute first).
fn edit_transaction_open() -> bool {
    if EDIT_OPEN.load(Ordering::Relaxed)
        && state::now_ms().wrapping_sub(EDIT_ACTIVITY_MS.load(Ordering::Relaxed))
            >= EDIT_TRANSACTION_IDLE_MS
    {
        EDIT_OPEN.store(false, Ordering::Relaxed);
        state::log(format_args!(
            "admin: edit transaction abandoned for {}s",
            EDIT_TRANSACTION_IDLE_MS / 1000
        ));
    }
    EDIT_OPEN.load(Ordering::Relaxed)
}

/// C++ `LOW_ENTROPY_RESTORE_WARNING`.
const LOW_ENTROPY_RESTORE_WARNING: &str = "That key is a known pre-2.8 low-entropy key and can't be restored. A new secure key was generated; your node number has changed.";

/// C++ `isBareKeypairRotation`: a new private key and nothing else set.
fn is_bare_keypair_rotation(
    incoming: &Config_::SecurityConfig,
    current: &Config_::SecurityConfig,
) -> bool {
    use Config_::SecurityConfig_::PacketSignaturePolicy;
    if incoming.private_key.len() != 32 {
        return false;
    }
    if current.private_key.len() == 32 && current.private_key == incoming.private_key {
        return false;
    }
    incoming.admin_key.is_empty()
        && !incoming.is_managed
        && !incoming.serial_enabled
        && !incoming.debug_log_api_enabled
        && !incoming.admin_channel_enabled
        && incoming.packet_signature_policy == PacketSignaturePolicy::Compatible
}

/// C++ `handleSetConfig` for the security config: the identity keypair
/// survives a set without a private key, a bare rotation keeps the rest, a
/// missing key is generated and a missing public key derived. The caller
/// saves config and device and reboots outside an edit transaction.
fn merge_security(
    mut incoming: Config_::SecurityConfig,
    current: &Config_::SecurityConfig,
) -> Config_::SecurityConfig {
    // An all-zero key counts as omitted (review H-05): it would clamp to a
    // fixed, well-known identity.
    let omitted = |key: &[u8]| key.len() != 32 || key.iter().all(|&byte| byte == 0);
    let kept = omitted(&incoming.private_key) && !omitted(&current.private_key);
    if kept {
        state::log(format_args!(
            "admin: security set omitted the private key; keeping the identity keypair"
        ));
        incoming.private_key = current.private_key.clone();
        incoming.public_key = current.public_key.clone();
    }
    if is_bare_keypair_rotation(&incoming, current) {
        state::log(format_args!(
            "admin: security set is a bare keypair rotation; keeping the other settings"
        ));
        let mut rotated = current.clone();
        rotated.public_key = incoming.public_key.clone();
        rotated.private_key = incoming.private_key.clone();
        incoming = rotated;
    }
    // First provisioning (or an all-zero private key) generates a key; a
    // supplied private key always derives its public key, so a pair that
    // does not match, or a listed key behind a decoy public key, cannot be
    // stored (review H-05). A private key that derives a listed key is replaced
    // by a new pair, and the app told why (C++ handleSetConfig,
    // LOW_ENTROPY_KEY_RESTORE_REJECTED).
    let generate = || {
        let mut seed = [0u8; 32];
        state::random_bytes(&mut seed);
        oximesh_crypto::PkiIdentity::generate(|private| *private = seed)
    };
    // The node's own stored pair, kept, is not derived again.
    let identity = if kept {
        None
    } else if omitted(&incoming.private_key) {
        Some(generate())
    } else {
        let mut private = [0u8; 32];
        private.copy_from_slice(&incoming.private_key);
        let derived = oximesh_crypto::PkiIdentity::from_private(private);
        if oximesh_crypto::is_low_entropy_public_key(derived.public_key()) {
            state::notify_phone(
                oximesh_proto::meshtastic::LogRecord_::Level::Warning,
                oximesh_phone::NotificationKind::LowEntropyKey,
                0,
                LOW_ENTROPY_RESTORE_WARNING,
            );
            Some(generate())
        } else {
            Some(derived)
        }
    };
    if let Some(identity) = identity {
        incoming.private_key =
            heapless::Vec::from_slice(identity.private_key()).unwrap_or_default();
        incoming.public_key = heapless::Vec::from_slice(identity.public_key()).unwrap_or_default();
    }
    if incoming.is_managed && incoming.admin_key.iter().all(|key| key.len() != 32) {
        incoming.is_managed = false;
        state::queue_log("You must provide at least one admin public key to enable managed mode");
    }
    incoming
}

/// An admin message that answers a request (C++ `messageIsResponse`).
fn is_response(message: &AdminMessage) -> bool {
    use AdminMessage_::PayloadVariant as P;
    matches!(
        message.payload_variant,
        Some(
            P::GetOwnerResponse(_)
                | P::GetConfigResponse(_)
                | P::GetChannelResponse(_)
                | P::GetModuleConfigResponse(_)
                | P::GetDeviceMetadataResponse(_)
                | P::GetUiConfigResponse(_)
                | P::GetCannedMessageModuleMessagesResponse(_)
                | P::GetRingtoneResponse(_)
                | P::GetDeviceConnectionStatusResponse(_)
                | P::GetNodeRemoteHardwarePinsResponse(_)
        )
    )
}

/// Whether an admin packet from the mesh needs an authorised sender: any
/// readable one that is not itself an answer to a request.
#[inline(never)]
pub fn needs_authority(data: &Data) -> bool {
    decode_admin(data).is_ok_and(|message| !is_response(&message))
}

/// Handles an admin packet addressed to this node.
///
/// Returns a packet to send back to the phone, or `None` when the packet is
/// not an admin request or asks for no response.
pub fn handle(packet: &MeshPacket) -> Option<MeshPacket> {
    let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
        return None;
    };
    if data.portnum != PortNum::AdminApp {
        return None;
    }

    let message = match decode_admin(data) {
        Ok(message) => message,
        Err(error) => {
            crate::state::log(core::format_args!(
                "admin: malformed AdminMessage: {error:?}"
            ));
            return Some(response(
                packet,
                nak_data(packet.id, Routing_::Error::BadRequest),
            ));
        }
    };

    // C++ (without PHONEAPI_ACCESS_CONTROL): a managed node ignores every
    // plain local admin payload; it is configured over PKI remote admin
    // only (review ND-05).
    if packet.from == 0 && !is_response(&message) && state::config().security.is_managed {
        crate::state::log(core::format_args!(
            "admin: ignore local admin payload: is_managed"
        ));
        return None;
    }

    if packet.from != 0
        && needs_session_passkey(&message)
        && !state::admin_session_check(message.session_passkey.as_slice())
    {
        return Some(response(
            packet,
            nak_data(packet.id, Routing_::Error::AdminBadSessionKey),
        ));
    }

    match message.payload_variant {
        Some(AdminMessage_::PayloadVariant::GetOwnerRequest(_)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetOwnerResponse(state::our_user())
            })
        }
        Some(AdminMessage_::PayloadVariant::GetConfigRequest(kind)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetConfigResponse(config_for(
                    kind.0,
                    packet.from != 0,
                ))
            })
        }
        Some(AdminMessage_::PayloadVariant::GetChannelRequest(index)) => {
            if !data.want_response || index == 0 {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetChannelResponse(channel_for((index - 1) as usize))
            })
        }
        Some(AdminMessage_::PayloadVariant::GetModuleConfigRequest(kind)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetModuleConfigResponse(module_config_for(
                    kind.0,
                    packet.from != 0,
                ))
            })
        }
        Some(AdminMessage_::PayloadVariant::GetDeviceMetadataRequest(_)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetDeviceMetadataResponse(device_metadata())
            })
        }
        Some(AdminMessage_::PayloadVariant::GetUiConfigRequest(_)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetUiConfigResponse(ui_config())
            })
        }
        Some(AdminMessage_::PayloadVariant::GetCannedMessageModuleMessagesRequest(_)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetCannedMessageModuleMessagesResponse(
                    state::canned_messages(),
                )
            })
        }
        Some(AdminMessage_::PayloadVariant::GetRingtoneRequest(_)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetRingtoneResponse(state::ringtone())
            })
        }
        Some(AdminMessage_::PayloadVariant::GetDeviceConnectionStatusRequest(_)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetDeviceConnectionStatusResponse(connection_status())
            })
        }
        Some(AdminMessage_::PayloadVariant::GetNodeRemoteHardwarePinsRequest(_)) => {
            if !data.want_response {
                return None;
            }
            reply_with(packet, || {
                AdminMessage_::PayloadVariant::GetNodeRemoteHardwarePinsResponse(
                    NodeRemoteHardwarePinsResponse::default(),
                )
            })
        }
        Some(AdminMessage_::PayloadVariant::StoreUiConfig(config)) => {
            state::set_device_ui_config(config);
            state::request_save(SaveRequest::UiConfig);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetFavoriteNode(num)) => {
            state::protect_node(num, Protection::Favorite, true);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::RemoveFavoriteNode(num)) => {
            state::protect_node(num, Protection::Favorite, false);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetIgnoredNode(num)) => {
            // C++ creates the entry so the block sticks for a node not heard yet.
            state::ensure_node(num);
            state::protect_node(num, Protection::Ignored, true);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::RemoveIgnoredNode(num)) => {
            state::protect_node(num, Protection::Ignored, false);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::ToggleMutedNode(num)) => {
            state::toggle_node_muted(num);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::RemoveByNodenum(num)) => {
            state::remove_node(num);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::NodedbReset(_)) => {
            state::clear_node_db();
            state::request_save(SaveRequest::NodedbReset);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetFixedPosition(position)) => {
            state::set_fixed_position(position);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::RemoveFixedPosition(_)) => {
            state::clear_fixed_position();
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetCannedMessageModuleMessages(text)) => {
            state::set_canned_messages(text);
            state::request_save(SaveRequest::AdminStrings);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetRingtoneMessage(text)) => {
            state::set_ringtone(text);
            state::request_save(SaveRequest::AdminStrings);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::AddContact(contact)) => {
            state::upsert_contact(
                contact.node_num,
                contact.user,
                contact.should_ignore,
                contact.manually_verified,
            );
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetHamMode(params)) => {
            if params.call_sign.chars().all(char::is_whitespace) {
                return Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ));
            }
            let mut owner = state::our_user();
            let mut long_name = heapless::String::<40>::new();
            let _ = core::fmt::Write::write_fmt(
                &mut long_name,
                format_args!("{}//{}", params.call_sign, params.long_name),
            );
            owner.set_long_name(if params.long_name.is_empty() {
                heapless::String::try_from(params.call_sign.as_str()).unwrap_or_default()
            } else {
                heapless::String::try_from(long_name.as_str()).unwrap_or_default()
            });
            owner.set_is_licensed(true);
            if !params.short_name.is_empty() {
                owner.set_short_name(params.short_name.clone());
            }
            state::set_owner(owner);
            state::request_save(SaveRequest::Device);

            let mut config = state::config();
            if let Some(lora) = config.mut_lora() {
                lora.set_override_duty_cycle(true)
                    .set_tx_power(params.tx_power.clamp(i8::MIN as i32, i8::MAX as i32) as i8)
                    .set_override_frequency(params.frequency);
                if params.call_sign.as_str() == "N0CALL" {
                    lora.set_tx_enabled(false);
                }
            }
            if let Some(device) = config.mut_device() {
                device
                    .set_node_info_broadcast_secs(600)
                    .set_rebroadcast_mode(
                    oximesh_proto::meshtastic::Config_::DeviceConfig_::RebroadcastMode::LocalOnly,
                );
            }
            state::set_config(config);
            state::request_save(SaveRequest::Config);
            let _ = RADIO_COMMANDS.try_send(RadioCommand::ReloadLink);
            let _ = RADIO_COMMANDS.try_send(RadioCommand::SendNodeInfo);
            Some(response(packet, ack_data(packet.id)))
        }
        // With unreadable storage there is no storage task to reset; the
        // app's factory reset formats the partition on the next boot instead.
        Some(AdminMessage_::PayloadVariant::FactoryResetConfig(_)) => {
            if !state::storage_unreadable() || state::request_storage_format().is_err() {
                state::request_save(SaveRequest::FactoryResetConfig);
            }
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::FactoryResetDevice(_)) => {
            if !state::storage_unreadable() || state::request_storage_format().is_err() {
                state::request_save(SaveRequest::FactoryResetDevice);
            }
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::DeleteFileRequest(path)) => {
            if !path.starts_with("/prefs/") {
                return Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ));
            }
            state::set_pending_delete_file(path.as_str());
            state::request_save(SaveRequest::DeleteFile);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::BackupPreferences(location)) => {
            if location != AdminMessage_::BackupLocation::Flash {
                return Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ));
            }
            state::request_save(SaveRequest::BackupPreferences);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::RestorePreferences(location)) => {
            if location != AdminMessage_::BackupLocation::Flash {
                return Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ));
            }
            state::request_save(SaveRequest::RestorePreferences);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::RemoveBackupPreferences(location)) => {
            if location != AdminMessage_::BackupLocation::Flash {
                return Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ));
            }
            state::request_save(SaveRequest::RemoveBackupPreferences);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::OtaRequest(event)) => {
            let method = match event.reboot_ota_mode {
                oximesh_proto::meshtastic::OTAMode::OtaBle => 1,
                oximesh_proto::meshtastic::OTAMode::OtaWifi => 2,
                _ => {
                    return Some(response(
                        packet,
                        nak_data(packet.id, Routing_::Error::BadRequest),
                    ));
                }
            };
            // C++ `sendWarningAndLog` for each outcome.
            let warn = |text: &str| {
                state::notify_phone(
                    oximesh_proto::meshtastic::LogRecord_::Level::Warning,
                    oximesh_phone::NotificationKind::Plain,
                    0,
                    text,
                )
            };
            let Ok(hash) = <[u8; 32]>::try_from(event.ota_hash.as_slice()) else {
                warn("Cannot start OTA: Invalid `ota_hash` provided.");
                return Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ));
            };
            let started = state::ota_hooks().map_or(
                state::OtaStart::Refused("Cannot start OTA: Cannot find OTA Loader partition."),
                |hooks| (hooks.start)(&hash, method),
            );
            let mode = if method == 1 { "BLE" } else { "WiFi" };
            match started {
                state::OtaStart::Reboot => {
                    let mut text = heapless::String::<32>::new();
                    let _ = core::fmt::Write::write_fmt(
                        &mut text,
                        format_args!("Rebooting to {mode} OTA"),
                    );
                    warn(&text);
                    state::request_reset(1);
                }
                // A/B (OxiMesh): this firmware takes the upload itself.
                state::OtaStart::Listen => warn("Waiting for the WiFi OTA upload"),
                state::OtaStart::Refused(reason) => {
                    warn(reason);
                    return Some(response(
                        packet,
                        nak_data(packet.id, Routing_::Error::BadRequest),
                    ));
                }
            }
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::EnterDfuModeRequest(_)) => {
            if state::request_dfu(1) {
                Some(response(packet, ack_data(packet.id)))
            } else {
                Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ))
            }
        }
        Some(AdminMessage_::PayloadVariant::ShutdownSeconds(seconds)) => {
            if state::request_shutdown(seconds) {
                Some(response(packet, ack_data(packet.id)))
            } else {
                Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ))
            }
        }
        // Only the owner's own app runs a verification (C++ `mp.from == 0`).
        #[cfg(feature = "module-key-verification")]
        Some(AdminMessage_::PayloadVariant::KeyVerification(verification)) => {
            if packet.r#from == 0 || packet.r#from == state::our_num() {
                crate::key_verification::on_admin(&verification);
            }
            Some(response(packet, ack_data(packet.id)))
        }
        #[cfg(not(feature = "module-key-verification"))]
        Some(AdminMessage_::PayloadVariant::KeyVerification(verification)) => {
            match verification.message_type {
                oximesh_proto::meshtastic::KeyVerificationAdmin_::MessageType::DoVerify => {
                    state::protect_node(verification.remote_nodenum, Protection::Verified, true);
                }
                oximesh_proto::meshtastic::KeyVerificationAdmin_::MessageType::DoNotVerify => {
                    state::protect_node(verification.remote_nodenum, Protection::Verified, false);
                }
                _ => {}
            }
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::BeginEditSettings(_)) => {
            EDIT_OPEN.store(true, Ordering::Relaxed);
            EDIT_ACTIVITY_MS.store(state::now_ms(), Ordering::Relaxed);
            Some(response(packet, ack_data(packet.id)))
        }
        // C++ commits without a reboot: the settings are live already.
        Some(AdminMessage_::PayloadVariant::CommitEditSettings(_)) => {
            EDIT_OPEN.store(false, Ordering::Relaxed);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::ExitSimulator(_)) => {
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetOwner(owner)) => {
            if !valid_name(owner.long_name.as_str()) || !valid_name(owner.short_name.as_str()) {
                return Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ));
            }

            let mut current = state::our_user();
            if !owner.long_name.is_empty() {
                current.set_long_name(
                    heapless::String::try_from(truncate_utf8(owner.long_name.as_str(), 24))
                        .unwrap_or_default(),
                );
            }
            if !owner.short_name.is_empty() {
                current.set_short_name(
                    heapless::String::try_from(truncate_utf8(owner.short_name.as_str(), 4))
                        .unwrap_or_default(),
                );
            }
            current.set_is_licensed(owner.is_licensed);
            if let Some(unmessagable) = owner.is_unmessagable() {
                current.set_is_unmessagable(*unmessagable);
            }
            state::set_owner(current);
            state::request_save(SaveRequest::Device);
            let _ = RADIO_COMMANDS.try_send(RadioCommand::SendNodeInfo);
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::SetChannel(channel)) => {
            if set_channel(channel) {
                state::request_save(SaveRequest::Channels);
                let _ = RADIO_COMMANDS.try_send(RadioCommand::SendNodeInfo);
                Some(response(packet, ack_data(packet.id)))
            } else {
                Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ))
            }
        }
        Some(AdminMessage_::PayloadVariant::SetConfig(config)) => {
            if set_config(config) {
                state::request_save(SaveRequest::Config);
                let _ = RADIO_COMMANDS.try_send(RadioCommand::ReloadLink);
                let _ = RADIO_COMMANDS.try_send(RadioCommand::SendNodeInfo);
                Some(response(packet, ack_data(packet.id)))
            } else {
                Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ))
            }
        }
        Some(AdminMessage_::PayloadVariant::SetModuleConfig(config)) => {
            if set_module_config(config) {
                state::request_save(SaveRequest::ModuleConfig);
                Some(response(packet, ack_data(packet.id)))
            } else {
                Some(response(
                    packet,
                    nak_data(packet.id, Routing_::Error::BadRequest),
                ))
            }
        }
        Some(AdminMessage_::PayloadVariant::GetOwnerResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetConfigResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetChannelResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetModuleConfigResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetDeviceMetadataResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetUiConfigResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetCannedMessageModuleMessagesResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetRingtoneResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetDeviceConnectionStatusResponse(_))
        | Some(AdminMessage_::PayloadVariant::GetNodeRemoteHardwarePinsResponse(_)) => None,
        Some(AdminMessage_::PayloadVariant::SetTimeOnly(seconds)) => {
            if seconds > 0 {
                state::set_wall_clock(state::ClockQuality::Ntp, seconds, false);
                crate::state::log(core::format_args!("admin: time set to {seconds}"));
            }
            Some(response(packet, ack_data(packet.id)))
        }
        Some(AdminMessage_::PayloadVariant::RebootSeconds(seconds)) => {
            state::queue_log("admin: rebooting");
            state::request_reset(seconds);
            Some(response(packet, ack_data(packet.id)))
        }
        _ => Some(response(
            packet,
            nak_data(packet.id, Routing_::Error::BadRequest),
        )),
    }
}

fn response(request: &MeshPacket, data: Data) -> MeshPacket {
    let mut packet = MeshPacket::default();
    // C++ `setReplyTo`: local phone requests come from 0, so the reply is
    // addressed to our own node number. Remote requests go back to the sender.
    let reply_to = if request.from == 0 {
        state::our_num()
    } else {
        request.from
    };
    packet
        .set_from(state::our_num())
        .set_to(reply_to)
        .set_channel(request.channel)
        .set_id(next_id())
        .set_hop_limit(0)
        .set_hop_start(0)
        .set_want_ack(false);
    // `setReplyTo` puts the request id in `decoded.request_id`; the app uses
    // it to pair an admin response with the request that opened the screen.
    let mut data = data;
    data.set_request_id(request.id);
    packet.r#payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
    packet
}

fn valid_name(name: &str) -> bool {
    name.is_empty() || name.chars().any(|character| !character.is_whitespace())
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    let mut end = 0;
    for (index, character) in text.char_indices() {
        let next = index + character.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &text[..end]
}

fn ui_config() -> DeviceUIConfig {
    state::device_ui_config()
}

fn connection_status() -> DeviceConnectionStatus {
    let mut status = DeviceConnectionStatus::default();

    let mut serial = SerialConnectionStatus::default();
    serial
        .set_baud(115_200)
        .set_is_connected(state::PHONE_ACTIVE.load(Ordering::Relaxed));
    status.set_serial(serial);

    let mut bluetooth = BluetoothConnectionStatus::default();
    bluetooth
        .set_is_connected(state::BLE_CONNECTED.load(Ordering::Relaxed))
        .set_pin(state::ble_pin().unwrap_or(0))
        .set_rssi(0);
    status.set_bluetooth(bluetooth);

    let wifi = state::wifi_status();
    let mut network = NetworkConnectionStatus::default();
    network.set_is_connected(wifi.connected);
    network.set_is_mqtt_connected(
        wifi.connected && crate::mqtt::CONNECTED.load(core::sync::atomic::Ordering::Relaxed),
    );
    let mut wifi_status = WifiConnectionStatus::default();
    wifi_status
        .set_status(network)
        .set_ssid(heapless::String::try_from(wifi.ssid.as_str()).unwrap_or_default());
    status.set_wifi(wifi_status);

    status
}

/// Builds, signs and encodes an admin response.
///
/// The payload is built by `build` *inside this function*, and the function is
/// never inlined. Building each `AdminMessage` inline in the arms of
/// [`handle`] gave every arm its own multi-KB temporary in `handle`'s frame;
/// with `opt-level = "z"` on nRF52 that frame reached ~51-58 KB of an 80 KB
/// stack. Each instantiation here has one message-sized frame, and only one is
/// live at a time.
#[inline(never)]
fn reply_with(
    request: &MeshPacket,
    build: impl FnOnce() -> AdminMessage_::PayloadVariant,
) -> Option<MeshPacket> {
    let mut message = AdminMessage {
        r#payload_variant: Some(build()),
        ..AdminMessage::default()
    };
    finish_reply(request, &mut message)
}

/// The part of [`reply_with`] that does not depend on the payload: one copy
/// instead of one per reply type (~1 KB of nRF flash).
#[inline(never)]
fn finish_reply(request: &MeshPacket, message: &mut AdminMessage) -> Option<MeshPacket> {
    message.set_session_passkey(
        heapless::Vec::from_slice(&state::admin_session_passkey()).expect("session key fits"),
    );
    let mut data = Data::default();
    encode_admin(message, &mut data).ok()?;
    Some(response(request, data))
}

fn needs_session_passkey(message: &AdminMessage) -> bool {
    !matches!(
        message.payload_variant,
        Some(
            AdminMessage_::PayloadVariant::GetChannelRequest(_)
                | AdminMessage_::PayloadVariant::GetOwnerRequest(_)
                | AdminMessage_::PayloadVariant::GetConfigRequest(_)
                | AdminMessage_::PayloadVariant::GetModuleConfigRequest(_)
                | AdminMessage_::PayloadVariant::GetCannedMessageModuleMessagesRequest(_)
                | AdminMessage_::PayloadVariant::GetDeviceMetadataRequest(_)
                | AdminMessage_::PayloadVariant::GetRingtoneRequest(_)
                | AdminMessage_::PayloadVariant::GetDeviceConnectionStatusRequest(_)
                | AdminMessage_::PayloadVariant::GetNodeRemoteHardwarePinsRequest(_)
                | AdminMessage_::PayloadVariant::GetUiConfigRequest(_)
                | AdminMessage_::PayloadVariant::GetChannelResponse(_)
                | AdminMessage_::PayloadVariant::GetOwnerResponse(_)
                | AdminMessage_::PayloadVariant::GetConfigResponse(_)
                | AdminMessage_::PayloadVariant::GetModuleConfigResponse(_)
                | AdminMessage_::PayloadVariant::GetCannedMessageModuleMessagesResponse(_)
                | AdminMessage_::PayloadVariant::GetDeviceMetadataResponse(_)
                | AdminMessage_::PayloadVariant::GetRingtoneResponse(_)
                | AdminMessage_::PayloadVariant::GetDeviceConnectionStatusResponse(_)
                | AdminMessage_::PayloadVariant::GetNodeRemoteHardwarePinsResponse(_)
                | AdminMessage_::PayloadVariant::GetUiConfigResponse(_)
        )
    )
}

fn next_id() -> u32 {
    loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// C++ `secretReserved`: sent instead of a secret to a remote admin, and a
/// set carrying it keeps the stored value (C++ `writeSecret`).
const SECRET_RESERVED: &str = "sekrit";

/// Keeps `current` when an admin set sends back the placeholder.
fn keep_secret<const N: usize>(incoming: &mut heapless::String<N>, current: &heapless::String<N>) {
    if incoming.as_str() == SECRET_RESERVED {
        incoming.clone_from(current);
    }
}

/// The placeholder in place of a secret.
fn reserved<const N: usize>() -> heapless::String<N> {
    heapless::String::try_from(SECRET_RESERVED).unwrap_or_default()
}

/// A config section for `GetConfigRequest`. A `remote` requester (over
/// the mesh, `from != 0`) never gets the private key or the Wi-Fi PSK,
/// even an authorised admin: they would travel over the air (C++,
/// review C-01).
fn config_for(kind: i32, remote: bool) -> Config {
    let config = state::config();
    let variant = if kind == AdminMessage_::ConfigType::DeviceConfig.0 {
        Config_::PayloadVariant::Device(config.device().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ConfigType::PositionConfig.0 {
        Config_::PayloadVariant::Position(config.position().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ConfigType::PowerConfig.0 {
        Config_::PayloadVariant::Power(config.power().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ConfigType::NetworkConfig.0 {
        let mut network = config.network().cloned().unwrap_or_default();
        if remote {
            network.wifi_psk = reserved();
        }
        Config_::PayloadVariant::Network(network)
    } else if kind == AdminMessage_::ConfigType::DisplayConfig.0 {
        Config_::PayloadVariant::Display(config.display().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ConfigType::LoraConfig.0 {
        Config_::PayloadVariant::Lora(config.lora().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ConfigType::BluetoothConfig.0 {
        Config_::PayloadVariant::Bluetooth(config.bluetooth().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ConfigType::SecurityConfig.0 {
        let mut security = config.security().cloned().unwrap_or_default();
        if remote {
            security.private_key.clear();
        }
        Config_::PayloadVariant::Security(security)
    } else if kind == AdminMessage_::ConfigType::SessionkeyConfig.0 {
        Config_::PayloadVariant::Sessionkey(Default::default())
    } else {
        Config_::PayloadVariant::DeviceUi(Default::default())
    };

    Config {
        r#payload_variant: Some(variant),
    }
}

/// A module section for `GetModuleConfigRequest`; a `remote` requester
/// gets the MQTT password as the placeholder (C++, review C-01).
fn module_config_for(kind: i32, remote: bool) -> ModuleConfig {
    let config = state::module_config();
    let variant = if kind == AdminMessage_::ModuleConfigType::MqttConfig.0 {
        let mut mqtt = config.mqtt().cloned().unwrap_or_default();
        if remote {
            mqtt.password = reserved();
        }
        ModuleConfig_::PayloadVariant::Mqtt(mqtt)
    } else if kind == AdminMessage_::ModuleConfigType::SerialConfig.0 {
        ModuleConfig_::PayloadVariant::Serial(config.serial().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ModuleConfigType::ExtnotifConfig.0 {
        ModuleConfig_::PayloadVariant::ExternalNotification(
            config.external_notification().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::StoreforwardConfig.0 {
        ModuleConfig_::PayloadVariant::StoreForward(
            config.store_forward().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::RangetestConfig.0 {
        ModuleConfig_::PayloadVariant::RangeTest(config.range_test().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ModuleConfigType::TelemetryConfig.0 {
        ModuleConfig_::PayloadVariant::Telemetry(config.telemetry().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ModuleConfigType::CannedmsgConfig.0 {
        ModuleConfig_::PayloadVariant::CannedMessage(
            config.canned_message().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::AudioConfig.0 {
        ModuleConfig_::PayloadVariant::Audio(config.audio().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ModuleConfigType::RemotehardwareConfig.0 {
        ModuleConfig_::PayloadVariant::RemoteHardware(
            config.remote_hardware().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::NeighborinfoConfig.0 {
        ModuleConfig_::PayloadVariant::NeighborInfo(
            config.neighbor_info().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::AmbientlightingConfig.0 {
        ModuleConfig_::PayloadVariant::AmbientLighting(
            config.ambient_lighting().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::DetectionsensorConfig.0 {
        ModuleConfig_::PayloadVariant::DetectionSensor(
            config.detection_sensor().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::PaxcounterConfig.0 {
        ModuleConfig_::PayloadVariant::Paxcounter(config.paxcounter().cloned().unwrap_or_default())
    } else if kind == AdminMessage_::ModuleConfigType::StatusmessageConfig.0 {
        ModuleConfig_::PayloadVariant::Statusmessage(
            config.statusmessage().cloned().unwrap_or_default(),
        )
    } else if kind == AdminMessage_::ModuleConfigType::TrafficmanagementConfig.0 {
        ModuleConfig_::PayloadVariant::TrafficManagement(crate::modules::traffic_management_config(
            &config,
        ))
    } else if kind == AdminMessage_::ModuleConfigType::TakConfig.0 {
        ModuleConfig_::PayloadVariant::Tak(config.tak().cloned().unwrap_or_default())
    } else {
        ModuleConfig_::PayloadVariant::MeshBeacon(config.mesh_beacon().cloned().unwrap_or_default())
    };

    ModuleConfig {
        r#payload_variant: Some(variant),
    }
}

fn channel_for(index: usize) -> oximesh_proto::meshtastic::Channel {
    let channels = state::channels();
    channels
        .channels
        .iter()
        .find(|channel| channel.index == index as i8)
        .cloned()
        .unwrap_or_else(|| {
            let mut channel = oximesh_proto::meshtastic::Channel::default();
            channel
                .set_index(index as i8)
                .set_role(oximesh_proto::meshtastic::Channel_::Role::Disabled);
            channel
        })
}

// Kept out of line: inlined into `handle` (as `opt-level = "z"` does on
// nRF52), its by-value config and locals add to `handle`'s already large
// frame on every admin request.
#[inline(never)]
pub(crate) fn set_channel(channel: oximesh_proto::meshtastic::Channel) -> bool {
    let index = channel.index;
    if !(0..oximesh_mesh::MAX_CHANNELS as i8).contains(&index) {
        return false;
    }

    let mut channels = state::channels();
    oximesh_mesh::normalize_channels(&mut channels);
    // A new primary demotes the old one (C++ `Channels::setChannel`).
    if channel.role == oximesh_proto::meshtastic::Channel_::Role::Primary {
        for slot in channels.channels.iter_mut() {
            if slot.role == oximesh_proto::meshtastic::Channel_::Role::Primary {
                slot.role = oximesh_proto::meshtastic::Channel_::Role::Secondary;
            }
        }
    }
    channels.channels[index as usize] = channel;

    state::set_channels(channels)
}

/// Applies a device config as C++ `handleSetConfig` does, in its order:
/// a ROUTER or ROUTER_LATE never gets rebroadcast mode NONE (it becomes
/// ALL); a new role installs its defaults (`installRoleDefaults`); the
/// NodeInfo interval is at least an hour; the deprecated ROUTER_CLIENT and
/// REPEATER become CLIENT. The owner record follows the role. Saves what
/// changed (C++ then reboots; OxiMesh applies it at once).
pub(crate) fn set_device_config(mut value: Config_::DeviceConfig) {
    use Config_::DeviceConfig_::{RebroadcastMode, Role};
    const MIN_NODE_INFO_SECS: u32 = 60 * 60;
    let existing_role = state::config().device().map(|device| device.role);
    if value.rebroadcast_mode == RebroadcastMode::None
        && matches!(value.role, Role::Router | Role::RouterLate)
    {
        value.rebroadcast_mode = RebroadcastMode::All;
        state::queue_log("Rebroadcast mode can't be set to NONE for a router role");
    }
    let role = value.role;
    let mut config = state::config();
    config.set_device(value);
    let mut owner = state::our_user();
    if existing_role != Some(role) {
        let mut modules = state::module_config();
        crate::role_defaults::install(role, &mut config, &mut modules, &mut owner);
        state::set_module_config(modules);
        state::request_save(SaveRequest::ModuleConfig);
        state::mark_nodes_dirty();
    }
    let mut device = config.device().cloned().unwrap_or_default();
    if device.node_info_broadcast_secs < MIN_NODE_INFO_SECS {
        device.node_info_broadcast_secs = MIN_NODE_INFO_SECS;
    }
    if matches!(device.role, Role::RouterClient | Role::Repeater) {
        device.role = Role::Client;
        let mut modules = state::module_config();
        if let Some(store_forward) = modules.store_forward().cloned() {
            if store_forward.enabled && !store_forward.is_server {
                let mut store_forward = store_forward;
                store_forward.is_server = true;
                modules.set_store_forward(store_forward);
                state::set_module_config(modules);
                state::request_save(SaveRequest::ModuleConfig);
            }
        }
    }
    let role = device.role;
    config.set_device(device);
    state::set_config(config);
    if owner.role != role || existing_role != Some(role) {
        owner.set_role(role);
        state::set_owner(owner);
        state::request_save(SaveRequest::Device);
    }
}

// Kept out of line: inlined into `handle` (as `opt-level = "z"` does on
// nRF52), its by-value config and locals add to `handle`'s already large
// frame on every admin request.
#[inline(never)]
fn set_config(config: Config) -> bool {
    let Some(variant) = config.payload_variant else {
        return false;
    };
    let mut local = state::config();

    match variant {
        Config_::PayloadVariant::Device(value) => {
            set_device_config(value);
            return true;
        }
        Config_::PayloadVariant::Position(value) => {
            local.set_position(value);
        }
        Config_::PayloadVariant::Power(value) => {
            local.set_power(value);
        }
        Config_::PayloadVariant::Network(mut value) => {
            if let Some(current) = local.network() {
                keep_secret(&mut value.wifi_psk, &current.wifi_psk);
            }
            // Wi-Fi reads its config only at boot, so a change reboots, as
            // C++ does (C++ reboots on every network set; an unchanged one
            // keeps running here). Not inside an open edit transaction.
            let changed = local.network() != Some(&value);
            local.set_network(value);
            if changed {
                if edit_transaction_open() {
                    EDIT_ACTIVITY_MS.store(state::now_ms(), Ordering::Relaxed);
                    state::queue_log("network config saved; reboot required");
                } else {
                    state::log(format_args!(
                        "admin: network changed, rebooting in {DEFAULT_REBOOT_SECONDS} s"
                    ));
                    state::request_reset(DEFAULT_REBOOT_SECONDS);
                }
            }
        }
        Config_::PayloadVariant::Display(value) => {
            local.set_display(value);
        }
        Config_::PayloadVariant::Lora(mut value) => {
            state::normalize_fem_lna(&mut value);
            local.set_lora(value);
        }
        Config_::PayloadVariant::Bluetooth(value) => {
            local.set_bluetooth(value);
        }
        Config_::PayloadVariant::Security(value) => {
            let current = local.security().cloned().unwrap_or_default();
            local.set_security(merge_security(value, &current));
            state::set_config(local);
            // C++: config, device state and NodeDB, and a reboot so the new
            // identity (node number, keys) takes effect, unless an edit
            // transaction is open.
            state::request_save(SaveRequest::Device);
            state::mark_nodes_dirty();
            if edit_transaction_open() {
                EDIT_ACTIVITY_MS.store(state::now_ms(), Ordering::Relaxed);
            } else {
                state::log(format_args!(
                    "admin: security changed, rebooting in {DEFAULT_REBOOT_SECONDS} s"
                ));
                state::request_reset(DEFAULT_REBOOT_SECONDS);
            }
            return true;
        }
        Config_::PayloadVariant::Sessionkey(_) | Config_::PayloadVariant::DeviceUi(_) => {
            return true;
        }
    }

    state::set_config(local);
    true
}

// Kept out of line: inlined into `handle` (as `opt-level = "z"` does on
// nRF52), its by-value config and locals add to `handle`'s already large
// frame on every admin request.
#[inline(never)]
fn set_module_config(config: ModuleConfig) -> bool {
    let Some(variant) = config.payload_variant else {
        return false;
    };
    let mut local = state::module_config();

    match variant {
        ModuleConfig_::PayloadVariant::Mqtt(mut value) => {
            if let Some(current) = local.mqtt() {
                keep_secret(&mut value.password, &current.password);
            }
            // C++ `isValidConfig`: refused, not saved, and the app is told why.
            if let Err(reason) = crate::mqtt::validate(&value) {
                state::notify_phone(
                    oximesh_proto::meshtastic::LogRecord_::Level::Error,
                    oximesh_phone::NotificationKind::Plain,
                    0,
                    reason,
                );
                return false;
            }
            // The Wi-Fi task reads the broker only when it connects, so a
            // change reboots, as C++ does after every module config set
            // (review M-10e); not inside an open edit transaction.
            let changed = local.mqtt() != Some(&value);
            local.set_mqtt(value);
            if changed {
                if edit_transaction_open() {
                    EDIT_ACTIVITY_MS.store(state::now_ms(), Ordering::Relaxed);
                    state::queue_log("MQTT config saved; reboot required");
                } else {
                    state::log(format_args!(
                        "admin: MQTT changed, rebooting in {DEFAULT_REBOOT_SECONDS} s"
                    ));
                    state::request_reset(DEFAULT_REBOOT_SECONDS);
                }
            }
            &mut local
        }
        ModuleConfig_::PayloadVariant::Serial(value) => local.set_serial(value),
        ModuleConfig_::PayloadVariant::ExternalNotification(value) => {
            local.set_external_notification(value)
        }
        ModuleConfig_::PayloadVariant::StoreForward(value) => local.set_store_forward(value),
        ModuleConfig_::PayloadVariant::RangeTest(value) => local.set_range_test(value),
        ModuleConfig_::PayloadVariant::Telemetry(value) => local.set_telemetry(value),
        ModuleConfig_::PayloadVariant::CannedMessage(value) => local.set_canned_message(value),
        ModuleConfig_::PayloadVariant::Audio(value) => local.set_audio(value),
        ModuleConfig_::PayloadVariant::RemoteHardware(value) => local.set_remote_hardware(value),
        ModuleConfig_::PayloadVariant::NeighborInfo(value) => local.set_neighbor_info(value),
        ModuleConfig_::PayloadVariant::AmbientLighting(value) => local.set_ambient_lighting(value),
        ModuleConfig_::PayloadVariant::DetectionSensor(value) => local.set_detection_sensor(value),
        ModuleConfig_::PayloadVariant::Paxcounter(value) => local.set_paxcounter(value),
        ModuleConfig_::PayloadVariant::Statusmessage(value) => local.set_statusmessage(value),
        ModuleConfig_::PayloadVariant::TrafficManagement(value) => {
            local.set_traffic_management(value)
        }
        ModuleConfig_::PayloadVariant::Tak(value) => local.set_tak(value),
        #[cfg(feature = "module-mesh-beacon")]
        ModuleConfig_::PayloadVariant::MeshBeacon(mut value) => {
            crate::mesh_beacon::sanitize(&mut value, &state::lora_config());
            local.set_mesh_beacon(value)
        }
        #[cfg(not(feature = "module-mesh-beacon"))]
        ModuleConfig_::PayloadVariant::MeshBeacon(value) => local.set_mesh_beacon(value),
    };

    state::set_module_config(local);
    true
}

/// True when a packet is a local admin request.
pub fn is_local_admin(packet: &MeshPacket) -> bool {
    let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
        return false;
    };
    data.portnum == PortNum::AdminApp
        && (packet.to == state::our_num() || packet.to == 0 || packet.to == u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn security(private: u8, public: u8) -> Config_::SecurityConfig {
        let mut config = Config_::SecurityConfig::default();
        if private != 0 {
            config.private_key = heapless::Vec::from_slice(&[private; 32]).unwrap();
        }
        if public != 0 {
            config.public_key = heapless::Vec::from_slice(&[public; 32]).unwrap();
        }
        config
    }

    #[test]
    fn a_security_set_without_a_private_key_keeps_the_identity() {
        let _guard = state::node_test_lock();
        let mut current = security(7, 8);
        current.serial_enabled = true;
        let mut incoming = security(0, 0);
        incoming.serial_enabled = false;
        let merged = super::merge_security(incoming, &current);
        assert_eq!(merged.private_key.as_slice(), &[7; 32]);
        assert_eq!(merged.public_key.as_slice(), &[8; 32]);
        // The rest of the set still applies.
        assert!(!merged.serial_enabled);
    }

    #[test]
    fn a_bare_rotation_keeps_the_other_security_settings() {
        let _guard = state::node_test_lock();
        let mut current = security(7, 8);
        current
            .admin_key
            .push(heapless::Vec::from_slice(&[5; 32]).unwrap())
            .unwrap();
        let merged = super::merge_security(security(9, 0), &current);
        assert_eq!(merged.private_key.as_slice(), &[9; 32]);
        assert_eq!(merged.admin_key.len(), 1, "admin key kept");
        // The public key is derived from the new private key.
        let derived = oximesh_crypto::PkiIdentity::from_private([9; 32]);
        assert_eq!(merged.public_key.as_slice(), derived.public_key());
    }

    #[test]
    fn a_restored_keypair_derives_its_public_key_and_managed_needs_an_admin_key() {
        let _guard = state::node_test_lock();
        let mut incoming = security(9, 4);
        incoming.serial_enabled = true;
        incoming.is_managed = true;
        let merged = super::merge_security(incoming, &security(7, 8));
        assert_eq!(merged.private_key.as_slice(), &[9; 32]);
        // The decoy public key is replaced by the derived one (review H-05).
        let derived = oximesh_crypto::PkiIdentity::from_private([9; 32]);
        assert_eq!(merged.public_key.as_slice(), derived.public_key());
        assert!(!merged.is_managed);
    }

    #[test]
    fn an_all_zero_private_key_keeps_the_identity_or_gets_a_new_pair() {
        let _guard = state::node_test_lock();
        let mut incoming = security(0, 4);
        incoming.private_key = heapless::Vec::from_slice(&[0; 32]).unwrap();
        let merged = super::merge_security(incoming.clone(), &security(7, 8));
        assert_eq!(merged.private_key.as_slice(), &[7; 32]);
        assert_eq!(merged.public_key.as_slice(), &[8; 32]);
        // Without an identity a pair is generated (from the platform RNG,
        // unset in host tests); the decoy public key is never stored.
        let fresh = super::merge_security(incoming, &security(0, 0));
        assert_eq!(fresh.private_key.len(), 32);
        assert_ne!(fresh.public_key.as_slice(), &[4; 32]);
    }

    /// Review C-01: secrets never go to a remote admin, and the
    /// placeholder coming back keeps them.
    #[test]
    fn remote_reads_get_placeholders_and_a_placeholder_set_keeps_the_secret() {
        let _guard = state::node_test_lock();
        let mut config = state::config();
        let mut network = config.network().cloned().unwrap_or_default();
        network.wifi_psk = heapless::String::try_from("hunter22").unwrap();
        config.set_network(network);
        let mut sec = config.security().cloned().unwrap_or_default();
        sec.private_key = heapless::Vec::from_slice(&[7; 32]).unwrap();
        config.set_security(sec);
        state::set_config(config);

        let network = |remote| match config_for(AdminMessage_::ConfigType::NetworkConfig.0, remote)
            .payload_variant
        {
            Some(Config_::PayloadVariant::Network(network)) => network,
            other => panic!("{other:?}"),
        };
        assert_eq!(network(true).wifi_psk.as_str(), "sekrit");
        assert_eq!(network(false).wifi_psk.as_str(), "hunter22");
        let Some(Config_::PayloadVariant::Security(remote)) =
            config_for(AdminMessage_::ConfigType::SecurityConfig.0, true).payload_variant
        else {
            panic!("security");
        };
        assert!(remote.private_key.is_empty());
        let Some(ModuleConfig_::PayloadVariant::Mqtt(mqtt)) =
            module_config_for(AdminMessage_::ModuleConfigType::MqttConfig.0, true).payload_variant
        else {
            panic!("mqtt");
        };
        assert_eq!(mqtt.password.as_str(), "sekrit");

        let mut incoming = network(true);
        incoming.wifi_ssid = heapless::String::try_from("Other").unwrap();
        assert!(set_config(Config {
            payload_variant: Some(Config_::PayloadVariant::Network(incoming)),
        }));
        assert_eq!(network(false).wifi_psk.as_str(), "hunter22");
        assert_eq!(network(false).wifi_ssid.as_str(), "Other");
    }

    fn request(message: AdminMessage) -> MeshPacket {
        let mut data = Data::default();
        encode_admin(&message, &mut data).expect("admin message fits");
        data.set_want_response(true);
        MeshPacket {
            r#from: 0,
            r#to: state::our_num(),
            r#channel: 0,
            r#id: 0x1234_5678,
            r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        }
    }

    #[test]
    fn owner_response_carries_the_request_id_and_local_destination() {
        let _guard = state::node_test_lock();
        let reply = handle(&request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::GetOwnerRequest(true)),
            ..AdminMessage::default()
        }))
        .expect("owner request is answered");

        assert_eq!(reply.to, state::our_num());
        let Some(MeshPacket_::PayloadVariant::Decoded(data)) = reply.payload_variant else {
            panic!("expected decoded reply");
        };
        assert_eq!(data.request_id, 0x1234_5678);
        let message = decode_admin(&data).expect("admin reply decodes");
        assert!(matches!(
            message.payload_variant,
            Some(AdminMessage_::PayloadVariant::GetOwnerResponse(_))
        ));
    }

    #[test]
    fn ui_config_request_returns_a_response() {
        let _guard = state::node_test_lock();
        let reply = handle(&request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::GetUiConfigRequest(true)),
            ..AdminMessage::default()
        }))
        .expect("UI config request is answered");

        let Some(MeshPacket_::PayloadVariant::Decoded(data)) = reply.payload_variant else {
            panic!("expected decoded reply");
        };
        assert_eq!(data.request_id, 0x1234_5678);
        let message = decode_admin(&data).expect("admin reply decodes");
        assert!(matches!(
            message.payload_variant,
            Some(AdminMessage_::PayloadVariant::GetUiConfigResponse(_))
        ));
    }

    fn add_contact(num: u32, key: &[u8], ignore: bool) {
        let mut user = oximesh_proto::meshtastic::User::default();
        user.public_key.extend_from_slice(key).unwrap();
        let mut contact = oximesh_proto::meshtastic::SharedContact {
            node_num: num,
            should_ignore: ignore,
            ..Default::default()
        };
        contact.set_user(user);
        handle(&request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::AddContact(contact)),
            ..AdminMessage::default()
        }));
    }

    fn node(num: u32) -> oximesh_mesh::NodeRecord {
        critical_section::with(|cs| {
            state::NODES
                .borrow(cs)
                .borrow()
                .get(oximesh_mesh::NodeNum::from_u32(num))
                .cloned()
                .expect("contact is stored")
        })
    }

    #[test]
    fn a_contact_becomes_a_favourite_and_keeps_its_stored_key() {
        let _guard = state::node_test_lock();
        crate::state::attach_internal_slots();
        let num = 0x7e57_c0de;
        add_contact(num, &[5; 32], false);
        add_contact(num, &[], false);

        let record = node(num);
        assert!(record.is_favorite);
        assert_eq!(record.user.public_key.as_slice(), &[5; 32]);

        add_contact(num, &[], true);
        let record = node(num);
        assert!(record.is_ignored);
        assert!(!record.is_favorite);
    }

    fn remote_request(message: AdminMessage) -> MeshPacket {
        let mut packet = request(message);
        packet.r#from = 0x1234_5678;
        packet
    }

    fn routing_error(packet: &MeshPacket) -> Option<oximesh_proto::meshtastic::Routing_::Error> {
        let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
            return None;
        };
        let routing = oximesh_mesh::payload::decode_routing(data).ok()?;
        match routing.r#variant {
            Some(oximesh_proto::meshtastic::Routing_::Variant::ErrorReason(reason)) => Some(reason),
            _ => None,
        }
    }

    #[test]
    fn remote_setters_require_the_session_passkey() {
        let _guard = state::node_test_lock();
        let missing = remote_request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::SetTimeOnly(1_800_000_000)),
            ..AdminMessage::default()
        });
        let reply = handle(&missing).expect("remote setter is answered");
        assert_eq!(
            routing_error(&reply),
            Some(oximesh_proto::meshtastic::Routing_::Error::AdminBadSessionKey)
        );

        let getter = remote_request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::GetOwnerRequest(true)),
            ..AdminMessage::default()
        });
        let reply = handle(&getter).expect("owner getter is answered");
        let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &reply.payload_variant else {
            panic!("expected decoded reply");
        };
        let message = decode_admin(data).expect("admin reply decodes");
        assert_eq!(message.session_passkey.len(), 8);

        let authorized = remote_request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::SetTimeOnly(1_800_000_000)),
            r#session_passkey: message.session_passkey,
        });
        let reply = handle(&authorized).expect("authorized setter is answered");
        assert_eq!(
            routing_error(&reply),
            Some(oximesh_proto::meshtastic::Routing_::Error::None)
        );
    }

    #[test]
    fn fixed_position_sets_the_config_flag() {
        let _guard = state::node_test_lock();
        let mut position = oximesh_proto::meshtastic::Position::default();
        position
            .set_latitude_i(404_160_000)
            .set_longitude_i(-37_030_000)
            .set_altitude(650);
        let reply = handle(&request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::SetFixedPosition(position)),
            ..AdminMessage::default()
        }))
        .expect("fixed position is answered");
        let Some(MeshPacket_::PayloadVariant::Decoded(data)) = reply.payload_variant else {
            panic!("expected decoded reply");
        };
        let routing = oximesh_mesh::payload::decode_routing(&data).expect("routing reply");
        assert!(matches!(
            routing.r#variant,
            Some(oximesh_proto::meshtastic::Routing_::Variant::ErrorReason(
                oximesh_proto::meshtastic::Routing_::Error::None
            ))
        ));
        assert!(state::config()
            .position()
            .is_some_and(|position| position.fixed_position));
    }

    #[test]
    fn blank_owner_names_are_rejected() {
        let _guard = state::node_test_lock();
        let reply = handle(&request(AdminMessage {
            r#payload_variant: Some(AdminMessage_::PayloadVariant::SetOwner(
                oximesh_proto::meshtastic::User {
                    r#long_name: heapless::String::try_from("   ").unwrap(),
                    ..Default::default()
                },
            )),
            ..AdminMessage::default()
        }))
        .expect("set owner is answered");

        let Some(MeshPacket_::PayloadVariant::Decoded(data)) = reply.payload_variant else {
            panic!("expected decoded reply");
        };
        let routing = oximesh_mesh::payload::decode_routing(&data).expect("routing reply");
        assert!(matches!(
            routing.r#variant,
            Some(oximesh_proto::meshtastic::Routing_::Variant::ErrorReason(
                oximesh_proto::meshtastic::Routing_::Error::BadRequest
            ))
        ));
    }
}
