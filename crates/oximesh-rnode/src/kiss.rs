// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! KISS framing as RNode uses it (RNode_Firmware 1.85 `Framing.h`).
//!
//! A frame is `FEND <command> <escaped payload> FEND`. The command byte is
//! used as it is: RNode has no KISS port nibble (`CMD_DATA` is `0x00`), and
//! RNS ignores data frames with any other command byte.

/// Frame delimiter.
pub const FEND: u8 = 0xC0;
/// Escape byte.
pub const FESC: u8 = 0xDB;
/// Escaped FEND (`FESC TFEND`).
pub const TFEND: u8 = 0xDC;
/// Escaped FESC (`FESC TFESC`).
pub const TFESC: u8 = 0xDD;

/// A packet, both ways.
pub const CMD_DATA: u8 = 0x00;
/// Frequency in Hz, u32 big-endian; 0 asks.
pub const CMD_FREQUENCY: u8 = 0x01;
/// Bandwidth in Hz, u32 big-endian; 0 asks.
pub const CMD_BANDWIDTH: u8 = 0x02;
/// TX power in dBm; 0xFF asks.
pub const CMD_TXPOWER: u8 = 0x03;
/// Spreading factor; 0xFF asks.
pub const CMD_SF: u8 = 0x04;
/// Coding rate denominator (5..8); 0xFF asks.
pub const CMD_CR: u8 = 0x05;
/// Radio on (1), off (0), 0xFF asks.
pub const CMD_RADIO_STATE: u8 = 0x06;
/// Whether the radio is locked (configuration incomplete).
pub const CMD_RADIO_LOCK: u8 = 0x07;
/// Detect handshake.
pub const CMD_DETECT: u8 = 0x08;
/// Implicit header length.
pub const CMD_IMPLICIT: u8 = 0x09;
/// The host is leaving.
pub const CMD_LEAVE: u8 = 0x0A;
/// Short-term airtime limit, u16 big-endian in 0.01 %.
pub const CMD_ST_ALOCK: u8 = 0x0B;
/// Long-term airtime limit, u16 big-endian in 0.01 %.
pub const CMD_LT_ALOCK: u8 = 0x0C;
/// Promiscuous mode.
pub const CMD_PROMISC: u8 = 0x0E;
/// Queue ready: asked by the host, answered 1 (room) or 0 (full).
pub const CMD_READY: u8 = 0x0F;
/// RX packet counter, u32. Never sent unasked: RNS 1.6.0 crashes on it.
pub const CMD_STAT_RX: u8 = 0x21;
/// TX packet counter, u32. Never sent unasked: RNS 1.6.0 crashes on it.
pub const CMD_STAT_TX: u8 = 0x22;
/// Last packet's RSSI, `dBm + 157`.
pub const CMD_STAT_RSSI: u8 = 0x23;
/// Last packet's SNR, raw SX126x byte (signed, 0.25 dB).
pub const CMD_STAT_SNR: u8 = 0x24;
/// Blink the LED.
pub const CMD_BLINK: u8 = 0x30;
/// One random byte.
pub const CMD_RANDOM: u8 = 0x40;
/// Board model.
pub const CMD_BOARD: u8 = 0x47;
/// Platform (nRF52 0x70, ESP32 0x80).
pub const CMD_PLATFORM: u8 = 0x48;
/// MCU (nRF52840 0x71, ESP32 0x81).
pub const CMD_MCU: u8 = 0x49;
/// Firmware version, major and minor.
pub const CMD_FW_VERSION: u8 = 0x50;
/// Reset; RNS 1.6.0 never sends it (only `rnodeconf`).
pub const CMD_RESET: u8 = 0x55;

/// An error report to the host; the byte says which.
pub const CMD_ERROR: u8 = 0x90;
/// `CMD_ERROR`: the radio could not start on the host's settings.
pub const ERROR_INITRADIO: u8 = 0x01;

/// The host's detect request byte.
pub const DETECT_REQ: u8 = 0x73;
/// The device's detect answer.
pub const DETECT_RESP: u8 = 0x46;

/// Bytes of one frame with its payload escaped, both FENDs included.
#[derive(Clone, Debug)]
pub struct Encoded<'a> {
    command: u8,
    payload: &'a [u8],
    /// 0: opening FEND, 1: command, 2: payload, 3: closing FEND, 4: done.
    stage: u8,
    index: usize,
    /// The second byte of an escape, still to come.
    pending: Option<u8>,
}

impl<'a> Encoded<'a> {
    /// The frame `command` with `payload`.
    pub const fn new(command: u8, payload: &'a [u8]) -> Self {
        Self {
            command,
            payload,
            stage: 0,
            index: 0,
            pending: None,
        }
    }
}

impl Iterator for Encoded<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        if let Some(byte) = self.pending.take() {
            return Some(byte);
        }
        match self.stage {
            0 => {
                self.stage = 1;
                Some(FEND)
            }
            1 => {
                self.stage = 2;
                Some(self.command)
            }
            2 => match self.payload.get(self.index) {
                Some(&byte) => {
                    self.index += 1;
                    match byte {
                        FEND => {
                            self.pending = Some(TFEND);
                            Some(FESC)
                        }
                        FESC => {
                            self.pending = Some(TFESC);
                            Some(FESC)
                        }
                        other => Some(other),
                    }
                }
                None => {
                    self.stage = 4;
                    Some(FEND)
                }
            },
            _ => None,
        }
    }
}

/// Writes one frame into `out`; `None` if it does not fit.
pub fn encode(command: u8, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut written = 0;
    for byte in Encoded::new(command, payload) {
        *out.get_mut(written)? = byte;
        written += 1;
    }
    Some(written)
}

/// The largest encoded size of a frame with `payload_len` bytes.
pub const fn max_encoded_len(payload_len: usize) -> usize {
    3 + 2 * payload_len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_fend_and_fesc_only() {
        let mut out = [0u8; 16];
        let len = encode(CMD_DATA, &[0x01, FEND, FESC, 0x02], &mut out).unwrap();
        assert_eq!(
            &out[..len],
            &[FEND, 0x00, 0x01, FESC, TFEND, FESC, TFESC, 0x02, FEND]
        );
        assert_eq!(encode(CMD_DATA, &[FEND; 4], &mut [0u8; 10]), None);
        assert_eq!(encode(CMD_DATA, &[FEND; 4], &mut [0u8; 11]), Some(11));
    }
}
