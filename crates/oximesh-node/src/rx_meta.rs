// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! What the radio measured on a received packet, as the `MeshPacket`
//! fields C++ fills in `addReceiveMetadata` and copies to the phone, MQTT
//! and the implicit ACK.

use oximesh_proto::meshtastic::MeshPacket;

/// A received packet's signal and modulation; all zero for our own packets
/// and anything that did not come over LoRa.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RxMeta {
    /// SNR in quarter-decibels.
    pub snr_q4: i16,
    /// RSSI in dBm; 0 when there is none.
    pub rssi_dbm: i16,
    /// `rx_sf_tier`: SF in the low nibble, TIER in the high one.
    pub sf_tier: u8,
    /// Frequency error in Hz (Nexus `rx_frequency_error`).
    pub frequency_error_hz: f32,
    /// Raw LoRa header coding rate, 1-7 (Nexus `rx_coding_rate`).
    pub coding_rate: u8,
}

impl RxMeta {
    /// Writes the fields into `packet`. `rx_rssi` has explicit presence:
    /// it is marked present only for a real reading, as C++ does for
    /// packets it received.
    pub fn apply(&self, packet: &mut MeshPacket) {
        packet.rx_snr = f32::from(self.snr_q4) / 4.0;
        if self.rssi_dbm != 0 {
            packet.set_rx_rssi(i32::from(self.rssi_dbm));
        }
        packet.rx_sf_tier = self.sf_tier;
        packet.rx_frequency_error = self.frequency_error_hz;
        packet.rx_coding_rate = self.coding_rate;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_received_packet_carries_every_field_and_its_rssi_is_present() {
        let meta = RxMeta {
            snr_q4: -30,
            rssi_dbm: -112,
            sf_tier: 0x0B,
            frequency_error_hz: -1211.0,
            coding_rate: 1,
        };
        let mut packet = MeshPacket::default();
        meta.apply(&mut packet);
        assert_eq!(packet.rx_snr, -7.5);
        assert_eq!(packet.rx_rssi(), Some(&-112));
        assert_eq!(packet.rx_sf_tier, 0x0B);
        assert_eq!(packet.rx_frequency_error, -1211.0);
        assert_eq!(packet.rx_coding_rate, 1);
    }

    #[test]
    fn without_a_reading_rssi_stays_absent() {
        let mut packet = MeshPacket::default();
        RxMeta::default().apply(&mut packet);
        assert_eq!(packet.rx_rssi(), None);
    }
}
