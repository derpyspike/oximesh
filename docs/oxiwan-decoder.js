// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//
// Uplink decoder for OxiWAN nodes, for The Things Stack (TTN) and
// ChirpStack 4. See docs/oxiwan.md.

function decodeUplink(input) {
  // The last value of each entry is its size in bytes.
  var types = {
    0x02: ["analog", 100, 2],
    0x64: ["count", 1, 4],
    0x67: ["temperature", 10, 2],
    0x68: ["humidity", 2, 1],
    0x73: ["pressure", 10, 2],
    0x74: ["voltage", 100, 2],
    0x75: ["current", 1000, 2],
    0x78: ["battery", 1, 1],
    0x88: ["position", 1, 9],
  };
  var signed = { 0x02: true, 0x67: true };
  var names = {
    "2_battery": "battery_percent",
    "2_voltage": "battery_volts",
    "2_temperature": "chip_celsius",
    "3_temperature": "temperature_celsius",
    "3_humidity": "humidity_percent",
    "3_pressure": "pressure_hpa",
    "4_voltage": "ina_volts",
    "4_current": "ina_amps",
    "12_analog": "noise_dbm",
    "12_count": "uptime_seconds",
    "13_analog": "wifi_dbm",
    "14_analog": "channel_use_percent",
    "15_analog": "airtime_percent",
    "16_analog": "damaged_percent",
    "17_analog": "free_memory_kib",
  };

  function number(bytes, start, size, isSigned) {
    var value = 0;
    for (var i = 0; i < size; i++) {
      value = value * 256 + bytes[start + i];
    }
    return isSigned && bytes[start] > 127 ? value - Math.pow(256, size) : value;
  }

  var bytes = input.bytes;
  if (input.fPort === 11) {
    // The answer to a command: its number, the part, then text.
    var text = "";
    for (var c = 2; c < bytes.length; c++) {
      text += String.fromCharCode(bytes[c]);
    }
    return {
      data: { command: bytes[0], part: bytes[1] & 0x7f, last: bytes[1] > 127, answer: text },
    };
  }

  var data = {};
  var at = 0;
  while (at + 2 <= bytes.length) {
    var channel = bytes[at];
    var type = types[bytes[at + 1]];
    at += 2;
    if (!type || at + type[2] > bytes.length) {
      return { data: data, warnings: ["stopped at byte " + (at - 2)] };
    }
    if (type[0] === "position") {
      data.latitude = number(bytes, at, 3, true) / 10000;
      data.longitude = number(bytes, at + 3, 3, true) / 10000;
      data.altitude_m = number(bytes, at + 6, 3, true) / 100;
    } else {
      var key = channel + "_" + type[0];
      var value = number(bytes, at, type[2], signed[bytes[at - 1]]);
      data[names[key] || "channel_" + key] = value / type[1];
    }
    at += type[2];
  }
  return { data: data };
}
