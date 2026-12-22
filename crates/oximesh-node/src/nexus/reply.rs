// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Phone-facing reply packets.
//!
//! The C++ firmware answers `/nexus` commands with text packets, not log
//! records. Mirroring that makes the phone app show the reply in its normal
//! message view. Each page becomes one `TEXT_MESSAGE_APP` packet: broadcast on
//! the channel the request arrived on, or a DM back to the sender for a DM
//! request.

use oximesh_nexus::{Response, Signature};
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};

use crate::state;

/// Converts one response into phone text packets, one at a time.
///
/// A phone command is never signed when the node sees it (C++ checks before
/// signing), so its reply always carries the unsigned prefix. Lazy on
/// purpose: all 16 packets at once are 7 KiB of stack.
pub fn response_packets<'a>(
    request: &'a MeshPacket,
    response: &'a Response,
) -> impl Iterator<Item = MeshPacket> + 'a {
    response
        .pages(Signature::Unsigned)
        .map(move |message| text_packet(request, message.as_str()))
}

pub(crate) fn text_packet(request: &MeshPacket, text: &str) -> MeshPacket {
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    data.set_payload(
        heapless::Vec::from_slice(text.as_bytes()).expect("reply page is smaller than a payload"),
    );
    data.set_reply_id(request.id);

    let mut packet = MeshPacket::default();
    packet
        .set_from(state::our_num())
        .set_to(reply_destination(request, state::our_num()))
        .set_channel(request.channel)
        .set_id(state::next_packet_id())
        .set_hop_limit(0)
        .set_hop_start(0)
        .set_want_ack(false);
    packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
    packet
}

/// Picks where a phone reply is addressed, mirroring the C++ dispatcher tail
/// (`NexusCommands.cpp`, `isDM ? (mp.from ? mp.from : my_node_num) : 0xFFFFFFFF`).
///
/// A command typed into a channel reaches us as a broadcast, so its reply must
/// be a broadcast on the same channel; addressing it to a node makes the app
/// file it under DMs. Only a command sent as a DM to this node gets a DM back.
fn reply_destination(request: &MeshPacket, our_num: u32) -> u32 {
    const BROADCAST: u32 = 0xFFFF_FFFF;
    if request.to != our_num {
        return BROADCAST;
    }
    if request.from != 0 {
        request.from
    } else {
        our_num
    }
}

#[cfg(test)]
mod tests {
    use core::fmt::Write as _;

    use oximesh_nexus::Response;
    use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};

    extern crate std;
    use std::vec::Vec;

    use super::response_packets;

    fn request() -> MeshPacket {
        let mut data = Data::default();
        data.set_portnum(PortNum::TextMessageApp);
        let mut packet = MeshPacket::default();
        packet.set_id(0x1234).set_channel(2);
        packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
        packet
    }

    #[test]
    fn short_response_is_one_text_packet() {
        let mut response = Response::new();
        response.line("OM INFO:").unwrap();
        response.line("!1b2c3de4 [oxi]").unwrap();

        let packets: Vec<_> = response_packets(&request(), &response).collect();
        assert_eq!(packets.len(), 1);
        match &packets[0].payload_variant {
            Some(MeshPacket_::PayloadVariant::Decoded(data)) => {
                assert_eq!(data.portnum, PortNum::TextMessageApp);
                assert!(data.payload.starts_with("🔴 OM INFO:".as_bytes()));
                assert_eq!(data.reply_id, 0x1234);
            }
            _ => panic!("reply must be decoded text"),
        }
        assert_eq!(packets[0].channel, 2);
    }

    #[test]
    fn channel_command_gets_a_broadcast_reply() {
        const OURS: u32 = 0x1b2c_3de4;
        let mut packet = request();
        packet.set_from(0).set_to(0xFFFF_FFFF);
        assert_eq!(super::reply_destination(&packet, OURS), 0xFFFF_FFFF);
        // Phones sometimes leave `to` unset for channel messages.
        packet.set_to(0);
        assert_eq!(super::reply_destination(&packet, OURS), 0xFFFF_FFFF);
    }

    #[test]
    fn dm_command_gets_a_dm_reply() {
        const OURS: u32 = 0x1b2c_3de4;
        let mut packet = request();
        packet.set_from(0x1122_3344).set_to(OURS);
        assert_eq!(super::reply_destination(&packet, OURS), 0x1122_3344);
        // A phone-originated DM to ourselves has from == 0.
        packet.set_from(0);
        assert_eq!(super::reply_destination(&packet, OURS), OURS);
    }

    #[test]
    fn a_report_becomes_one_packet_per_page() {
        const FILLER: &str = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
        let mut response = Response::new();
        response.line("OM: Paging test...").unwrap();
        response.start_report("Test");
        for index in 0..20 {
            writeln!(response.report(), "line {index} {FILLER}").unwrap();
        }

        let packets: Vec<_> = response_packets(&request(), &response).collect();
        assert!(packets.len() > 2);
        assert!(packets.len() <= oximesh_nexus::MAX_MESSAGES);
    }

    #[test]
    fn an_empty_response_sends_nothing() {
        assert_eq!(response_packets(&request(), &Response::new()).count(), 0);
    }
}
