// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The C++ public ping responder (`PPING ON`: `/ping`, `/test`, `/prueba`)
//! and the 🤖 hop reaction on Nexus channels.
//!
//! Like C++, the answer goes to the phone at once and to the mesh after a
//! jitter (50 ms for a DM), through one pending-reply slot: a newer reply
//! replaces one still waiting.

use core::cell::RefCell;

use crate::slot::Slot;
use core::fmt::Write as _;

use critical_section::Mutex;
use heapless::String;
use oximesh_mesh::PacketHeader;
use oximesh_nexus::commands::pping::{bit, custom_header};
use oximesh_nexus::NexusContext;
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};
use oximesh_store::nexus_vault::fields;

use super::NodeContext;
use crate::state;

/// C++ `NEXUS_MAX_REPLY_BODY`.
const MAX_REPLY: usize = 199;

struct Pending {
    packet: MeshPacket,
    due_ms: u32,
}

static PENDING: Mutex<RefCell<Slot<Pending>>> = Mutex::new(RefCell::new(Slot::new()));

/// What the radio knows about the ping packet.
pub struct Rx {
    /// Channel slot it came on.
    pub channel: u8,
    /// RSSI in dBm.
    pub rssi_dbm: i16,
    /// SNR in quarter-dB.
    pub snr_q4: i16,
    /// Frequency error in hertz, when known.
    pub frequency_error_hz: Option<i32>,
    /// Raw RX coding rate, when known.
    pub coding_rate: Option<u8>,
    /// The signature: none, failed, verified.
    pub signature: Option<bool>,
}

/// C++ `hopsToEmoji`: `*` for direct, keycaps 1-9, digits above.
fn hops_emoji(hops: u8) -> String<8> {
    const KEYCAPS: [&str; 10] = ["0️⃣", "1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣", "9️⃣"];
    let mut text = String::new();
    match hops {
        0 => {
            let _ = text.push('*');
        }
        1..=9 => {
            let _ = text.push_str(KEYCAPS[usize::from(hops)]);
        }
        _ => {
            let _ = write!(text, "{hops}");
        }
    }
    text
}

fn text_data(text: &str, reply_id: u32, reaction: bool) -> Data {
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    data.set_payload(heapless::Vec::from_slice(text.as_bytes()).unwrap_or_default());
    data.set_reply_id(reply_id);
    if reaction {
        // `emoji` marks a reaction. (C++ also sets bitfield bit 0 as a
        // "reaction flag", but that bit is OK-to-MQTT.)
        data.set_emoji(1);
    }
    data
}

/// The local copy (C++ `sendToPhone` to broadcast on the channel).
fn to_phone(channel: u8, reply_id: u32, text: &str, reaction: bool) {
    let packet = MeshPacket {
        r#from: state::our_num(),
        to: u32::MAX,
        channel,
        r#id: state::next_packet_id(),
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(text_data(
            text, reply_id, reaction,
        ))),
        ..MeshPacket::default()
    };
    state::queue_phone_packet(packet);
}

/// The mesh answer, sent from [`tick`] after `delay_ms`.
fn queue_reply(to: u32, channel: u8, reply_id: u32, text: &str, reaction: bool, delay_ms: u32) {
    let mut packet = MeshPacket::default();
    packet.set_to(to).set_channel(channel).set_want_ack(true);
    packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(text_data(
        text, reply_id, reaction,
    )));
    let due_ms = state::now_ms().wrapping_add(delay_ms);
    critical_section::with(|cs| {
        PENDING
            .borrow(cs)
            .borrow_mut()
            .set(Pending { packet, due_ms })
    });
}

/// Sends the pending answer when due.
pub fn tick(now: u32) {
    let due = critical_section::with(|cs| {
        let mut slot = PENDING.borrow(cs).borrow_mut();
        match slot.as_ref() {
            Some(pending) if (now.wrapping_sub(pending.due_ms) as i32) >= 0 => slot.take(),
            _ => None,
        }
    });
    if let Some(pending) = due {
        let _ = state::RADIO_COMMANDS.try_send(state::RadioCommand::SendPacket(pending.packet));
    }
}

fn hops_of(header: &PacketHeader) -> u8 {
    header
        .hop_start
        .as_u8()
        .saturating_sub(header.hop_limit.as_u8())
}

fn is_dm(header: &PacketHeader) -> bool {
    header.to.as_u32() == state::our_num()
}

/// 🤖 on a Nexus channel: the hops as an emoji reaction.
pub fn hop_reaction(header: &PacketHeader, channel: u8) {
    let emoji = hops_emoji(hops_of(header));
    let id = header.id.as_u32();
    to_phone(channel, id, &emoji, true);
    // A DM answer waits 50 ms like the ping's (C++ uses the broadcast
    // jitter for reactions either way).
    let (to, delay) = if is_dm(header) {
        (header.from.as_u32(), 50)
    } else {
        (u32::MAX, state::broadcast_reply_jitter_ms())
    };
    queue_reply(to, channel, id, &emoji, true, delay);
}

/// Takes the pending mesh answer, for tests.
#[cfg(test)]
pub(crate) fn take_pending_reply() -> bool {
    critical_section::with(|cs| PENDING.borrow(cs).borrow_mut().take().is_some())
}

/// `/ping`, `/test` or `/prueba` (any case) with the responder on.
#[inline(never)]
pub fn on_text(header: &PacketHeader, text: &[u8], rx: &Rx) {
    let is_ping = [b"/ping".as_slice(), b"/test", b"/prueba"]
        .iter()
        .any(|word| text.eq_ignore_ascii_case(word));
    if !is_ping || header.from.as_u32() == state::our_num() || header.from.as_u32() == 0 {
        return;
    }
    let (mask, emoji_mode, header_text) = state::with_nexus_vault(|vault| {
        (
            vault.u16(fields::PING_MASK),
            vault.u8(fields::PING_EMOJI_MODE),
            custom_header(vault),
        )
    });
    let on = |flag: u16| mask & flag != 0;
    let dm = is_dm(header);
    if !on(bit::ON) || (dm && !on(bit::ALLOW_DM)) {
        return;
    }
    let hops = hops_of(header);
    if (hops == 0 && on(bit::IGNORE_DIRECT)) || (hops > 0 && on(bit::IGNORE_REMOTE)) {
        return;
    }
    if !dm && (rx.channel >= 8 || !on(bit::CHANNEL0 << rx.channel)) {
        return;
    }
    let id = header.id.as_u32();
    let to = if dm { header.from.as_u32() } else { u32::MAX };
    let delay = if dm {
        50
    } else {
        state::broadcast_reply_jitter_ms()
    };
    if emoji_mode == 2 || (emoji_mode == 1 && hops > 0) {
        let emoji = hops_emoji(hops);
        to_phone(rx.channel, id, &emoji, true);
        queue_reply(to, rx.channel, id, &emoji, true, delay);
        return;
    }

    let mut reply = String::<512>::new();
    match header_text {
        Some(custom) => {
            let _ = writeln!(reply, "{custom}");
        }
        None => {
            let _ = reply.push_str("🤖Derpy Ping🤖\n");
        }
    }
    let _ = write!(reply, "📡 Hops:{hops}/{} ", header.hop_start.as_u8());
    if hops == 0 {
        let _ = reply.push_str("(Direct)\n");
    } else {
        let relay = header.relay_node;
        let mut names = String::<64>::new();
        let mut found = 0;
        NodeContext.visit_nodes(&mut |node| {
            if found < 5 && node.num as u8 == relay && !node.short_name.is_empty() {
                if found > 0 {
                    let _ = names.push(',');
                }
                let _ = names.push_str(&node.short_name);
                found += 1;
            }
        });
        if names.is_empty() {
            let _ = writeln!(reply, "Relay:*{relay:02x}");
        } else {
            let _ = writeln!(reply, "Relay:{names} (*{relay:02x})");
        }
    }
    if on(bit::RSSI) || on(bit::SNR) {
        let _ = reply.push_str("📶 ");
        if on(bit::RSSI) {
            let _ = write!(reply, "RSSI:{} ", rx.rssi_dbm);
        }
        if on(bit::SNR) {
            let _ = write!(
                reply,
                "SNR:{:.1}",
                oximesh_nexus::fixed::Fixed(f32::from(rx.snr_q4) / 4.0)
            );
        }
        let _ = reply.push('\n');
    }
    if on(bit::FREQERR) {
        let _ = writeln!(
            reply,
            "🔬 Δf: {:.0}Hz CR:{}",
            oximesh_nexus::fixed::Fixed(rx.frequency_error_hz.unwrap_or(0) as f32),
            rx.coding_rate.map_or(0, |rate| rate + 4)
        );
    }
    if on(bit::FLAGS) {
        let ok_to_mqtt = state::last_rx().is_some_and(|last| last.ok_to_mqtt);
        let via_mqtt = header.via_mqtt;
        let _ = write!(
            reply,
            "🌐 OM:{}{} MQTT:{}{} UDP:0 S:{}",
            u8::from(ok_to_mqtt),
            if ok_to_mqtt { "" } else { "⚠️" },
            u8::from(via_mqtt),
            if via_mqtt { "⚠️" } else { "" },
            match rx.signature {
                None => "🔴",
                Some(false) => "🟠",
                Some(true) => "🟢",
            }
        );
    }
    if reply.len() > MAX_REPLY {
        let end = (0..=MAX_REPLY)
            .rev()
            .find(|&end| reply.is_char_boundary(end))
            .unwrap_or(0);
        reply.truncate(end);
    }
    to_phone(rx.channel, id, &reply, false);
    queue_reply(to, rx.channel, id, &reply, false, delay);
}

#[cfg(test)]
mod tests {
    use super::hops_emoji;

    #[test]
    fn hop_emojis_as_cpp() {
        assert_eq!(hops_emoji(0).as_str(), "*");
        assert_eq!(hops_emoji(3).as_str(), "3️⃣");
        assert_eq!(hops_emoji(12).as_str(), "12");
    }
}
