// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus traffic counters: C++ `NexusModule::updateStats`.
//!
//! One [`TrafficStats::record`] per received packet the firewall looks at
//! (the first copy, re-relayed copies and undecodable packets, as C++
//! `shouldDropPacket`/`shouldDropPrivate`). The stats commands (`RELAYS`,
//! `SRY`, `HOPSTATS`, `HOPMATRIX`, and the channel, port, transport, MQTT,
//! CR and signature views) read them. RAM only, about 4.8 KiB, as in C++.

/// One `NexusRelayCounter`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayCounter {
    /// Heard straight from the sender (no hop used).
    pub direct: u32,
    /// Heard after at least one hop.
    pub relayed: u32,
}

impl RelayCounter {
    /// Both, as C++ sums them (wrapping).
    pub fn total(&self) -> u32 {
        self.direct.wrapping_add(self.relayed)
    }
}

/// Signature state of a decoded packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signature {
    /// Verified XEdDSA signature.
    Valid,
    /// A signature that did not verify.
    Invalid,
    /// No signature.
    None,
}

/// The decoded part of a [`Sample`].
#[derive(Clone, Copy, Debug)]
pub struct Decoded {
    /// Port number.
    pub port: u32,
    /// `decoded.payload.size`.
    pub payload_len: u32,
    /// `decoded.want_response`.
    pub want_response: bool,
    /// The OK-to-MQTT bit, `None` without a bitfield.
    pub ok_to_mqtt: Option<bool>,
    /// Signature state.
    pub signature: Signature,
    /// Telemetry variant tag, when a TELEMETRY_APP payload decoded.
    pub telemetry_tag: Option<u32>,
    /// `location_source`, when a POSITION_APP payload decoded.
    pub location_source: Option<u32>,
}

/// What `updateStats` reads from a packet.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    /// `from`.
    pub from: u32,
    /// `id`.
    pub id: u32,
    /// `to` is the broadcast address.
    pub to_broadcast: bool,
    /// `hop_start`.
    pub hop_start: u8,
    /// `hop_limit`.
    pub hop_limit: u8,
    /// `relay_node`.
    pub relay_node: u8,
    /// `channel`: the slot index when decoded, the on-air hash otherwise.
    pub channel: u8,
    /// `transport_mechanism` (1 LoRa, 5 MQTT, ...).
    pub transport: u8,
    /// `via_mqtt`.
    pub via_mqtt: bool,
    /// Raw RX coding rate from the radio (C++ display CR is this + 4).
    pub coding_rate: Option<u8>,
    /// The decoded payload, or `None` for a packet still encrypted.
    pub decoded: Option<Decoded>,
    /// `encrypted.size` for a packet still encrypted.
    pub encrypted_len: u32,
}

/// Transport numbers counted as "wire" packets.
const WIRE: [u8; 5] = [1, 2, 3, 4, 6];
/// `TRANSPORT_MQTT`.
const MQTT: u8 = 5;

/// The C++ `nexus_port_stats` slot of a port number.
pub fn port_slot(port: u32) -> Option<usize> {
    Some(match port {
        1 => 0,
        3 => 1,
        4 => 2,
        67 => 3,
        71 => 4,
        6 => 5,
        70 => 6,
        65 => 7,
        32 => 8,
        2 => 9,
        257 => 10,
        8 => 11,
        33 => 12,
        10 => 13,
        34 => 14,
        0 => 15,
        9 => 16,
        66 => 17,
        76 => 18,
        64 => 19,
        11 => 20,
        12 => 21,
        35 => 22,
        36 => 23,
        78 => 24,
        73 => 25,
        74 => 26,
        75 => 27,
        77 => 28,
        _ => return None,
    })
}

/// Every `updateStats` counter.
#[derive(Clone, Debug)]
pub struct TrafficStats {
    /// `rx_total_count`.
    pub rx_total: u32,
    /// `rx_private_count`: wire packets still encrypted.
    pub rx_private: u32,
    /// `rx_sig_valid_count` / `_bytes`.
    pub sig_valid: (u32, u32),
    /// `rx_sig_invalid_count` / `_bytes`.
    pub sig_invalid: (u32, u32),
    /// `rx_no_sig_count` / `_bytes`.
    pub sig_none: (u32, u32),
    /// `relay_stats`, by relay byte.
    pub relays: [RelayCounter; 256],
    /// `cr_stats[CR 5..8][direct, relayed]`.
    pub coding_rates: [[u32; 2]; 4],
    /// `nexus_hop_matrix[hop_start][hops used]`.
    pub hop_matrix: [[u32; 8]; 8],
    /// `channel_stats`, by `Sample::channel`.
    pub channel_packets: [u32; 256],
    /// `channel_bytes`.
    pub channel_bytes: [u32; 256],
    /// `nexus_transport_stats`.
    pub transports: [u32; 8],
    /// `mqtt_ok_off_flag_on`: arrived via MQTT.
    pub mqtt_via: u32,
    /// `mqtt_ok_on`: RF with the OK-to-MQTT bit.
    pub mqtt_ok: u32,
    /// `mqtt_both_off`: RF without it.
    pub mqtt_neither: u32,
    /// `nexus_tele_stats`: device, power, environment, other.
    pub telemetry: [u32; 4],
    /// `nexus_nodeinfo_stats`: broadcast, request, broadcast request.
    pub nodeinfo: [u32; 3],
    /// `nexus_pos_stats`: manual, GPS, other.
    pub positions: [u32; 3],
    /// `nexus_mqtt_blocked_stats`: bitfield without OK-to-MQTT.
    pub mqtt_blocked: u32,
    /// `nexus_port_stats`, by [`port_slot`].
    pub ports: [u32; 32],
    /// `nexus_port_bytes`.
    pub port_bytes: [u32; 32],
    /// Uptime of the last `CLRSTATS` in ms, 0 when never (C++
    /// `sps_last_clear_ms`): starts the rate window of `SPS` and `SCHS`.
    pub cleared_at_ms: u32,
    last: (u32, u32),
}

impl Default for TrafficStats {
    fn default() -> Self {
        Self::new()
    }
}

impl TrafficStats {
    /// All zero.
    pub const fn new() -> Self {
        Self {
            rx_total: 0,
            rx_private: 0,
            sig_valid: (0, 0),
            sig_invalid: (0, 0),
            sig_none: (0, 0),
            relays: [RelayCounter {
                direct: 0,
                relayed: 0,
            }; 256],
            coding_rates: [[0; 2]; 4],
            hop_matrix: [[0; 8]; 8],
            channel_packets: [0; 256],
            channel_bytes: [0; 256],
            transports: [0; 8],
            mqtt_via: 0,
            mqtt_ok: 0,
            mqtt_neither: 0,
            telemetry: [0; 4],
            nodeinfo: [0; 3],
            positions: [0; 3],
            mqtt_blocked: 0,
            ports: [0; 32],
            port_bytes: [0; 32],
            cleared_at_ms: 0,
            last: (0, 0),
        }
    }

    /// C++ `CLRSTATS`: every counter but the signature buckets, and a new
    /// rate window from `now_ms`.
    pub fn clear(&mut self, now_ms: u32) {
        let keep = (self.sig_valid, self.sig_invalid, self.sig_none, self.last);
        *self = Self::new();
        (self.sig_valid, self.sig_invalid, self.sig_none, self.last) = keep;
        self.cleared_at_ms = now_ms;
    }

    /// Seconds since `CLRSTATS`, when a window exists (C++ `have_window`).
    pub fn window_s(&self, now_ms: u32) -> Option<f32> {
        (self.cleared_at_ms > 0 && now_ms > self.cleared_at_ms)
            .then(|| (now_ms - self.cleared_at_ms) as f32 / 1000.0)
    }

    /// C++ `updateStats` for one packet.
    ///
    /// Returns true for a new packet off the air (C++ then updates the
    /// `WATCH` list).
    pub fn record(&mut self, sample: &Sample) -> bool {
        fn add(counter: &mut u32, value: u32) {
            *counter = counter.wrapping_add(value);
        }
        // C++ skips the same (id, from) seen just before.
        if (sample.id, sample.from) == self.last {
            return false;
        }
        self.last = (sample.id, sample.from);

        let bytes = match sample.decoded {
            Some(decoded) => decoded.payload_len,
            None => sample.encrypted_len,
        };
        if WIRE.contains(&sample.transport) {
            add(&mut self.rx_total, 1);
            if sample.decoded.is_none() {
                add(&mut self.rx_private, 1);
            }
            let bucket = match sample.decoded.map(|decoded| decoded.signature) {
                Some(Signature::Valid) => &mut self.sig_valid,
                Some(Signature::Invalid) => &mut self.sig_invalid,
                _ => &mut self.sig_none,
            };
            add(&mut bucket.0, 1);
            add(&mut bucket.1, bytes);

            let used = sample.hop_start.saturating_sub(sample.hop_limit);
            let relay = &mut self.relays[usize::from(sample.relay_node)];
            if used == 0 {
                add(&mut relay.direct, 1);
            } else {
                add(&mut relay.relayed, 1);
            }
            // Display CR 5..8 only (short interleave).
            if let Some(raw @ 1..=4) = sample.coding_rate {
                let column = usize::from(used != 0);
                add(&mut self.coding_rates[usize::from(raw - 1)][column], 1);
            }
            if used < 8 && sample.hop_start < 8 {
                add(
                    &mut self.hop_matrix[usize::from(sample.hop_start)][usize::from(used)],
                    1,
                );
            }
            add(&mut self.channel_packets[usize::from(sample.channel)], 1);
            add(&mut self.channel_bytes[usize::from(sample.channel)], bytes);
        }

        if sample.transport < 8 {
            add(&mut self.transports[usize::from(sample.transport)], 1);
        }

        let ok_to_mqtt = sample
            .decoded
            .and_then(|decoded| decoded.ok_to_mqtt)
            .unwrap_or(false);
        if sample.via_mqtt {
            add(&mut self.mqtt_via, 1);
        } else if ok_to_mqtt {
            add(&mut self.mqtt_ok, 1);
        } else {
            add(&mut self.mqtt_neither, 1);
        }

        let port_packet = WIRE.contains(&sample.transport) || sample.transport == MQTT;
        let wire = WIRE.contains(&sample.transport);
        let Some(decoded) = sample.decoded.filter(|_| port_packet) else {
            return wire;
        };
        if decoded.port == 67 {
            if let Some(tag) = decoded.telemetry_tag {
                let slot = match tag {
                    2 => 0, // device
                    5 => 1, // power
                    3 => 2, // environment
                    _ => 3,
                };
                add(&mut self.telemetry[slot], 1);
            }
        }
        if decoded.port == 4 {
            match (decoded.want_response, sample.to_broadcast) {
                (true, true) => add(&mut self.nodeinfo[2], 1),
                (true, false) => add(&mut self.nodeinfo[1], 1),
                (false, true) => add(&mut self.nodeinfo[0], 1),
                (false, false) => {}
            }
        }
        if decoded.port == 3 {
            if let Some(source) = decoded.location_source {
                let slot = match source {
                    1 => 0,     // manual
                    2 | 3 => 1, // internal or external GPS
                    _ => 2,
                };
                add(&mut self.positions[slot], 1);
            }
        }
        if decoded.ok_to_mqtt == Some(false) {
            add(&mut self.mqtt_blocked, 1);
        }
        if let Some(slot) = port_slot(decoded.port) {
            add(&mut self.ports[slot], 1);
            add(&mut self.port_bytes[slot], decoded.payload_len);
        }
        wire
    }

    /// Relays with traffic, by byte.
    pub fn active_relays(&self) -> impl Iterator<Item = (u8, RelayCounter)> + '_ {
        self.relays
            .iter()
            .enumerate()
            .filter(|(_, counter)| counter.total() > 0)
            .map(|(id, counter)| (id as u8, *counter))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: u32, relay: u8, start: u8, limit: u8) -> Sample {
        Sample {
            from: 0x1234_5678,
            id,
            to_broadcast: true,
            hop_start: start,
            hop_limit: limit,
            relay_node: relay,
            channel: 0,
            transport: 1,
            via_mqtt: false,
            coding_rate: Some(1),
            decoded: Some(Decoded {
                port: 1,
                payload_len: 10,
                want_response: false,
                ok_to_mqtt: Some(true),
                signature: Signature::Valid,
                telemetry_tag: None,
                location_source: None,
            }),
            encrypted_len: 0,
        }
    }

    #[test]
    fn counts_like_update_stats() {
        let mut stats = TrafficStats::new();
        stats.record(&sample(1, 0x78, 3, 3));
        stats.record(&sample(1, 0x78, 3, 3)); // same (id, from): skipped
        stats.record(&sample(2, 0xA4, 3, 1));
        assert_eq!(stats.rx_total, 2);
        assert_eq!(stats.relays[0x78].direct, 1);
        assert_eq!(stats.relays[0xA4].relayed, 1);
        assert_eq!(stats.hop_matrix[3][0], 1);
        assert_eq!(stats.hop_matrix[3][2], 1);
        assert_eq!(stats.coding_rates[0], [1, 1]);
        assert_eq!(stats.sig_valid, (2, 20));
        assert_eq!(stats.ports[0], 2);
        assert_eq!(stats.mqtt_ok, 2);
        assert_eq!(stats.active_relays().count(), 2);

        // Undecodable: private, no signature, no port stats.
        let mut opaque = sample(3, 0x10, 0, 0);
        opaque.decoded = None;
        opaque.encrypted_len = 40;
        opaque.channel = 0x5B;
        stats.record(&opaque);
        assert_eq!(stats.rx_private, 1);
        assert_eq!(stats.sig_none, (1, 40));
        assert_eq!(stats.channel_bytes[0x5B], 40);
        assert_eq!(stats.mqtt_neither, 1);

        // MQTT: not a wire packet, but ports and transports count.
        let mut mqtt = sample(4, 0x20, 3, 3);
        mqtt.transport = 5;
        mqtt.via_mqtt = true;
        stats.record(&mqtt);
        assert_eq!(stats.rx_total, 3);
        assert_eq!(stats.transports[5], 1);
        assert_eq!(stats.mqtt_via, 1);
        assert_eq!(stats.ports[0], 3);
        assert_eq!(stats.relays[0x20].total(), 0);
    }

    #[test]
    fn port_slots_match_the_cpp_switch() {
        assert_eq!(port_slot(0), Some(15));
        assert_eq!(port_slot(9), Some(16));
        assert_eq!(port_slot(77), Some(28));
        assert_eq!(port_slot(5), None);
    }
}
