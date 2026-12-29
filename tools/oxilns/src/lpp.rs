// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Reads CayenneLPP, the format of JenWAN's own uplinks.

use std::collections::BTreeMap;

/// Named readings.
pub type Readings = BTreeMap<String, f64>;

/// What a power bank reports, in C++ `encodePowerBank`: type, channel, name and
/// the steps in one. `bank_state` comes every time, the rest only when it is so.
pub const POWER_BANK: [(u8, u8, &str, f64); 13] = [
    (0x00, 5, "bank_state", 1.0),
    (0x78, 5, "bank_battery", 1.0),
    (0x74, 5, "bank_voltage", 100.0),
    (0x67, 5, "cell_temperature", 10.0),
    (0x74, 6, "bus_voltage", 100.0),
    (0x75, 6, "bus_current", 1000.0),
    (0x00, 6, "fast_charge", 1.0),
    (0x00, 7, "port_c1", 1.0),
    (0x00, 8, "port_c2", 1.0),
    (0x02, 9, "wireless_power", 100.0),
    (0x00, 9, "wireless_protocol", 1.0),
    (0x67, 10, "board_temperature_1", 10.0),
    (0x67, 11, "board_temperature_2", 10.0),
];

/// How a node and its mesh radio are doing (`JW SOURCE RADIO`), as
/// [`POWER_BANK`].
const HEALTH: [(u8, u8, &str, f64); 7] = [
    (0x02, 12, "noise_floor", 100.0),
    (0x02, 13, "wifi_signal", 100.0),
    (0x02, 14, "channel_use", 100.0),
    (0x02, 15, "mesh_airtime", 100.0),
    (0x02, 16, "bad_packets", 100.0),
    (0x02, 17, "free_memory", 100.0),
    // Seconds; the reading is in hours.
    (0x64, 12, "uptime", 3600.0),
];

/// Whether this is the name of a value nobody here knows.
pub fn is_unnamed(name: &str) -> bool {
    name.starts_with("channel_")
}

/// The readings of a payload; `None` when it is not CayenneLPP to its end.
pub fn read(mut bytes: &[u8]) -> Option<Readings> {
    let mut readings = Readings::new();
    while let Some((&[channel, kind], rest)) = bytes.split_first_chunk::<2>() {
        let len = match kind {
            0x00 | 0x01 | 0x66 | 0x68 | 0x78 => 1,
            0x02 | 0x03 | 0x65 | 0x67 | 0x73 | 0x74 | 0x75 => 2,
            0x64 => 4,
            0x88 => 9,
            _ => return None,
        };
        let (data, next) = rest.split_at_checked(len)?;
        bytes = next;
        let signed = |bytes: &[u8]| {
            let first = if bytes[0] & 0x80 != 0 { -1 } else { 0 };
            f64::from(
                bytes
                    .iter()
                    .fold(first, |sum, &byte| sum << 8 | i32::from(byte)),
            )
        };
        let unsigned = bytes_to_f64(data);
        let mut add = |name: &str, value: f64| {
            readings.insert(name.to_owned(), value);
        };
        if let Some((_, _, name, steps)) = POWER_BANK
            .iter()
            .chain(&HEALTH)
            .find(|entry| (entry.0, entry.1) == (kind, channel))
        {
            let value = if matches!(kind, 0x02 | 0x67) {
                signed(data)
            } else {
                unsigned
            };
            add(name, value / steps);
            continue;
        }
        // JenWAN's channels: 1 position, 2 the node, 3 weather, 4 INA, and
        // from 5 the power bank, from 12 the radio.
        // Older nodes send the battery as 0x66, CayenneLPP's presence. Their
        // current, 0x65, is a thousand times too high: left as a bare number.
        match (kind, channel) {
            (0x88, _) => {
                add("latitude", signed(&data[..3]) / 10_000.0);
                add("longitude", signed(&data[3..6]) / 10_000.0);
                add("altitude", signed(&data[6..]) / 100.0);
            }
            (0x78 | 0x66, 2) => add("battery", unsigned),
            (0x74, 2) => add("battery_voltage", unsigned / 100.0),
            (0x67, 2) => add("chip_temperature", signed(data) / 10.0),
            (0x67, 3) => add("temperature", signed(data) / 10.0),
            (0x68, 3) => add("humidity", unsigned / 2.0),
            (0x73, 3) => add("pressure", unsigned / 10.0),
            (0x74, 4) => add("voltage", unsigned / 100.0),
            (0x75, 4) => add("current", unsigned / 1000.0),
            // Something else's: the number as it was sent.
            _ => add(&format!("channel_{channel}_type_{kind:02x}"), unsigned),
        }
    }
    (bytes.is_empty() && !readings.is_empty()).then_some(readings)
}

fn bytes_to_f64(bytes: &[u8]) -> f64 {
    bytes
        .iter()
        .fold(0.0, |sum, &byte| sum * 256.0 + f64::from(byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_bank() {
        // Dedenne's test case: charging on C1 with PD.
        let bytes = [
            5, 0x78, 87, 5, 0x74, 0x01, 0x88, 5, 0x67, 0x00, 0xF5, 5, 0x00, 7, // the cell
            6, 0x74, 0x03, 0x84, 6, 0x75, 0x08, 0x34, 7, 0x00, 1, 8, 0x00, 0, 6, 0x00, 6, 10, 0x67,
            0x01, 0x36, 11, 0x67, 0xFF, 0xF6,
        ];
        let readings = read(&bytes).unwrap();
        for (name, value) in [
            ("bank_battery", 87.0),
            ("bank_voltage", 3.92),
            ("cell_temperature", 24.5),
            ("bank_state", 7.0),
            ("bus_voltage", 9.0),
            ("bus_current", 2.1),
            ("port_c1", 1.0),
            ("port_c2", 0.0),
            ("fast_charge", 6.0),
            ("board_temperature_1", 31.0),
            ("board_temperature_2", -1.0),
        ] {
            assert!((readings[name] - value).abs() < 1e-9, "{name}");
        }
        assert_eq!(readings.len(), 11);
        assert_eq!(read(&[9, 0x02, 0x02, 0xEE]).unwrap()["wireless_power"], 7.5);
    }

    #[test]
    fn health() {
        // From the test of the node's own writer.
        let bytes = [
            12, 2, 0xD2, 0x4C, 13, 2, 0xE8, 0x2C, 14, 2, 0x04, 0xD2, 15, 2, 0, 5, 17, 2, 0x0E,
            0x4C, 12, 0x64, 0, 1, 0x6C, 0x10,
        ];
        let readings = read(&bytes).unwrap();
        for (name, value) in [
            ("noise_floor", -117.0),
            ("wifi_signal", -61.0),
            ("channel_use", 12.34),
            ("mesh_airtime", 0.05),
            ("free_memory", 36.6),
            ("uptime", 93_200.0 / 3600.0),
        ] {
            assert!((readings[name] - value).abs() < 1e-9, "{name}");
        }
        assert_eq!(readings.len(), 6);
    }

    #[test]
    fn older_nodes_have_other_types() {
        let new = read(&[2, 0x78, 87, 4, 0x75, 0x04, 0xD2]).unwrap();
        assert_eq!((new["battery"], new["current"]), (87.0, 1.234));
        let old = read(&[2, 0x66, 87, 4, 0x65, 0xFF, 0xFF]).unwrap();
        assert_eq!(old["battery"], 87.0);
        assert!(!old.contains_key("current"));
    }

    #[test]
    fn chip_temperature_is_not_the_weather() {
        let readings = read(&[2, 0x74, 0x01, 0x36, 2, 0x67, 0x01, 0x39]).unwrap();
        assert!((readings["battery_voltage"] - 3.1).abs() < 1e-9);
        assert!((readings["chip_temperature"] - 31.3).abs() < 1e-9);
        assert!(!readings.contains_key("temperature"));
    }

    #[test]
    fn reads_what_a_node_writes() {
        // From the test of the node's own writer.
        let bytes = [
            1, 0x88, 0x06, 0x2A, 0xC8, 0xFF, 0x6F, 0x52, 0x00, 0xFD, 0xE8, 2, 0x78, 87, 2, 0x74,
            0x01, 0x88, 3, 0x67, 0xFF, 0xD7, 3, 0x68, 111, 3, 0x73, 0x27, 0x94,
        ];
        let readings = read(&bytes).unwrap();
        for (name, value) in [
            ("latitude", 40.4168),
            ("longitude", -3.7038),
            ("altitude", 650.0),
            ("battery", 87.0),
            ("battery_voltage", 3.92),
            ("temperature", -4.1),
            ("humidity", 55.5),
            ("pressure", 1013.2),
        ] {
            assert!((readings[name] - value).abs() < 1e-9, "{name}");
        }
        assert_eq!(read(&bytes[..bytes.len() - 1]), None);
        assert_eq!(read(b"hello"), None);
        assert_eq!(read(&[]), None);
    }
}
