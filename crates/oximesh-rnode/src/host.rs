// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The RNode side of the host link: parses KISS bytes from RNS, answers its
//! queries and hands packets and radio changes to the caller.
//!
//! Behaviour follows RNode_Firmware 1.85 (`serial_callback`) as RNS 1.6.0
//! `RNodeInterface` sees it, without the reference's quirks: every FEND
//! closes the frame in progress and opens a new one (so frames may share a
//! FEND either way), the escape state ends with the frame, and a frame's
//! command runs once, at its closing FEND.

use crate::kiss::*;
use crate::ota::MTU;

/// Firmware version answered to `CMD_FW_VERSION`: RNode_Firmware 1.85, the
/// reference. RNS stops at anything below 1.52.
pub const FIRMWARE_VERSION: [u8; 2] = [1, 85];
/// `CMD_PLATFORM` for nRF52.
pub const PLATFORM_NRF52: u8 = 0x70;
/// `CMD_PLATFORM` for ESP32.
pub const PLATFORM_ESP32: u8 = 0x80;
/// `CMD_MCU` for the nRF52840.
pub const MCU_NRF52840: u8 = 0x71;
/// `CMD_MCU` for the ESP32 family.
pub const MCU_ESP32: u8 = 0x81;
/// `CMD_BOARD` for a generic nRF52 board.
pub const BOARD_GENERIC_NRF52: u8 = 0x50;
/// `CMD_BOARD` for a generic ESP32 board.
pub const BOARD_GENERIC_ESP32: u8 = 0x35;
/// RSSI offset of `CMD_STAT_RSSI` (`dBm + 157`).
pub const RSSI_OFFSET: i16 = 157;

/// Largest argument kept for a non-data command.
const ARGS: usize = 16;

/// What the device answers about itself.
#[derive(Clone, Copy, Debug)]
pub struct Device {
    /// `CMD_PLATFORM`.
    pub platform: u8,
    /// `CMD_MCU`.
    pub mcu: u8,
    /// `CMD_BOARD`.
    pub board: u8,
    /// Highest TX power in dBm; larger requests are clamped to it.
    pub max_tx_power: u8,
}

/// The radio settings as the host set them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioParams {
    /// Hz; 0 until set.
    pub frequency_hz: u32,
    /// Hz; 0 until set.
    pub bandwidth_hz: u32,
    /// dBm; 0xFF until set.
    pub tx_power: u8,
    /// 5..12; 0 until set.
    pub spreading_factor: u8,
    /// Denominator 5..8 (4/5..4/8).
    pub coding_rate: u8,
    /// Short-term airtime limit in 0.01 %; 0 is none.
    pub st_alock: u16,
    /// Long-term airtime limit in 0.01 %; 0 is none.
    pub lt_alock: u16,
}

impl RadioParams {
    /// Nothing set, as the reference boots.
    pub const UNSET: Self = Self {
        frequency_hz: 0,
        bandwidth_hz: 0,
        tx_power: 0xFF,
        spreading_factor: 0,
        coding_rate: 5,
        st_alock: 0,
        lt_alock: 0,
    };

    /// The radio stays off until frequency, bandwidth, TX power and SF are
    /// set (coding rate defaults to 4/5).
    pub const fn locked(&self) -> bool {
        self.frequency_hz == 0
            || self.bandwidth_hz == 0
            || self.tx_power == 0xFF
            || self.spreading_factor == 0
    }
}

/// What a frame from the host asks of the caller.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// Transmit this packet (1..=508 bytes).
    Transmit(&'a [u8]),
    /// The host turned the radio on with these settings.
    RadioOn(RadioParams),
    /// The host turned the radio off.
    RadioOff,
    /// A setting changed while the radio was on.
    Changed(RadioParams),
    /// The host left (`CMD_LEAVE`).
    Leave,
}

/// Values the caller supplies when a query needs them.
pub struct Context {
    /// The TX queue has room (`CMD_READY`).
    pub ready: bool,
    /// A random byte (`CMD_RANDOM`).
    pub random: u8,
    /// Whether this radio can run these settings. The radio is only
    /// reported on when it can; else the host gets `ERROR_INITRADIO`, as
    /// a reference board whose radio fails to start.
    pub accepts: fn(&RadioParams) -> bool,
}

/// [`Context::accepts`] for a radio that runs anything.
pub fn accepts_all(_: &RadioParams) -> bool {
    true
}

/// One host link.
pub struct Host {
    device: Device,
    params: RadioParams,
    online: bool,
    in_frame: bool,
    escape: bool,
    command: Option<u8>,
    data: [u8; MTU],
    len: usize,
    overflow: bool,
    /// Last received packet's RSSI byte (`dBm + 157`).
    last_rssi: u8,
    /// Last received packet's SNR byte.
    last_snr: u8,
    /// The same for Nexus `JRNODE STATUS`, which a host's `CMD_LEAVE` does
    /// not reset (it showed -157 dBm / -32 dB after every leave).
    seen_rssi: u8,
    seen_snr: u8,
    /// Packets received from the air and given to the host.
    pub rx_packets: u32,
    /// Their bytes.
    pub rx_bytes: u32,
    /// Packets from the host put on the air.
    pub tx_packets: u32,
    /// Their bytes.
    pub tx_bytes: u32,
}

impl Host {
    /// A host link with nothing set.
    pub const fn new(device: Device) -> Self {
        Self {
            device,
            params: RadioParams::UNSET,
            online: false,
            in_frame: false,
            escape: false,
            command: None,
            data: [0; MTU],
            len: 0,
            overflow: false,
            last_rssi: 0,
            last_snr: 0x80,
            seen_rssi: 0,
            seen_snr: 0,
            rx_packets: 0,
            rx_bytes: 0,
            tx_packets: 0,
            tx_bytes: 0,
        }
    }

    /// What the device answers about itself.
    pub const fn device(&self) -> Device {
        self.device
    }

    /// The settings as the host set them.
    pub const fn params(&self) -> RadioParams {
        self.params
    }

    /// Whether the host turned the radio on.
    pub const fn online(&self) -> bool {
        self.online
    }

    /// A new connection: the parser starts clean and the radio is off until
    /// the host turns it on again. Settings are kept, as the reference does.
    pub fn connect(&mut self) {
        self.in_frame = false;
        self.escape = false;
        self.command = None;
        self.len = 0;
        self.online = false;
    }

    /// Notes a received packet of `len` bytes, its RSSI (dBm) and raw SNR
    /// byte, and returns the two bytes to send before it
    /// (`CMD_STAT_RSSI`, `CMD_STAT_SNR`).
    pub fn received(&mut self, len: usize, rssi_dbm: i16, snr_raw: i8) -> (u8, u8) {
        self.last_rssi = (rssi_dbm + RSSI_OFFSET).clamp(0, 255) as u8;
        self.last_snr = snr_raw as u8;
        self.seen_rssi = self.last_rssi;
        self.seen_snr = self.last_snr;
        self.rx_packets = self.rx_packets.wrapping_add(1);
        self.rx_bytes = self.rx_bytes.wrapping_add(len as u32);
        (self.last_rssi, self.last_snr)
    }

    /// The last received packet's RSSI in dBm (0 before any).
    pub fn last_rssi_dbm(&self) -> i16 {
        if self.rx_packets == 0 {
            0
        } else {
            i16::from(self.seen_rssi) - RSSI_OFFSET
        }
    }

    /// The last received packet's SNR in quarter dB (0 before any).
    pub fn last_snr_q4(&self) -> i8 {
        if self.rx_packets == 0 {
            0
        } else {
            self.seen_snr as i8
        }
    }

    /// Takes one byte from the host. Answers go to `reply` as
    /// (command, payload) frames.
    pub fn push(
        &mut self,
        byte: u8,
        context: &Context,
        reply: &mut impl FnMut(u8, &[u8]),
    ) -> Option<Event<'_>> {
        if byte == FEND {
            let done = self.in_frame.then_some(self.command).flatten();
            self.in_frame = true;
            self.escape = false;
            self.command = None;
            let len = core::mem::replace(&mut self.len, 0);
            let overflow = core::mem::replace(&mut self.overflow, false);
            let command = done?;
            if overflow {
                return None;
            }
            return self.run(command, len, context, reply);
        }
        if !self.in_frame {
            return None;
        }
        if self.command.is_none() {
            self.command = Some(byte);
            return None;
        }
        let value = if self.escape {
            self.escape = false;
            match byte {
                TFEND => FEND,
                TFESC => FESC,
                other => other,
            }
        } else if byte == FESC {
            self.escape = true;
            return None;
        } else {
            byte
        };
        let limit = if self.command == Some(CMD_DATA) {
            MTU
        } else {
            ARGS
        };
        if self.len < limit {
            self.data[self.len] = value;
            self.len += 1;
        } else {
            self.overflow = true;
        }
        None
    }

    fn run(
        &mut self,
        command: u8,
        len: usize,
        context: &Context,
        reply: &mut impl FnMut(u8, &[u8]),
    ) -> Option<Event<'_>> {
        if command == CMD_DATA {
            if len == 0 {
                return None;
            }
            self.tx_packets = self.tx_packets.wrapping_add(1);
            self.tx_bytes = self.tx_bytes.wrapping_add(len as u32);
            return Some(Event::Transmit(&self.data[..len]));
        }
        // Every other command needs an argument byte; RNS sends a dummy
        // 0x00 with its queries.
        let args = &self.data[..len];
        let &first = args.first()?;
        let before = self.params;
        match command {
            CMD_FREQUENCY | CMD_BANDWIDTH => {
                if let Some(value) = args.get(..4) {
                    let value = u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
                    let field = if command == CMD_FREQUENCY {
                        &mut self.params.frequency_hz
                    } else {
                        &mut self.params.bandwidth_hz
                    };
                    if value != 0 {
                        // A running radio answers with the step it uses.
                        *field = if self.online && command == CMD_BANDWIDTH {
                            crate::ota::bandwidth_step(value)
                        } else {
                            value
                        };
                    }
                    reply(command, &field.to_be_bytes());
                }
            }
            CMD_TXPOWER => {
                if first != 0xFF {
                    self.params.tx_power = first.min(self.device.max_tx_power);
                }
                reply(command, &[self.params.tx_power]);
            }
            CMD_SF => {
                if first != 0xFF {
                    self.params.spreading_factor = first.clamp(5, 12);
                }
                reply(command, &[self.params.spreading_factor]);
            }
            CMD_CR => {
                if first != 0xFF {
                    self.params.coding_rate = first.clamp(5, 8);
                }
                reply(command, &[self.params.coding_rate]);
            }
            CMD_ST_ALOCK | CMD_LT_ALOCK => {
                if let Some(value) = args.get(..2) {
                    let value = u16::from_be_bytes([value[0], value[1]]);
                    // At or above 100 % is no limit.
                    let value = if value >= 10_000 { 0 } else { value };
                    let field = if command == CMD_ST_ALOCK {
                        &mut self.params.st_alock
                    } else {
                        &mut self.params.lt_alock
                    };
                    *field = value;
                    reply(command, &value.to_be_bytes());
                }
            }
            CMD_RADIO_STATE => {
                let event = match first {
                    0x00 => {
                        let was = core::mem::replace(&mut self.online, false);
                        was.then_some(Event::RadioOff)
                    }
                    0x01 if !self.params.locked() => {
                        if (context.accepts)(&self.params) {
                            let was = core::mem::replace(&mut self.online, true);
                            (!was).then_some(Event::RadioOn(self.params))
                        } else {
                            reply(CMD_ERROR, &[ERROR_INITRADIO]);
                            let was = core::mem::replace(&mut self.online, false);
                            was.then_some(Event::RadioOff)
                        }
                    }
                    _ => None,
                };
                reply(command, &[u8::from(self.online)]);
                return event;
            }
            CMD_RADIO_LOCK => reply(command, &[u8::from(self.params.locked())]),
            CMD_DETECT if first == DETECT_REQ => reply(command, &[DETECT_RESP]),
            CMD_LEAVE => {
                self.last_rssi = 0;
                self.last_snr = 0x80;
                return Some(Event::Leave);
            }
            CMD_READY => reply(command, &[u8::from(context.ready)]),
            CMD_STAT_RX => reply(command, &self.rx_packets.to_be_bytes()),
            CMD_STAT_TX => reply(command, &self.tx_packets.to_be_bytes()),
            CMD_STAT_RSSI => reply(command, &[self.last_rssi]),
            CMD_STAT_SNR => reply(command, &[self.last_snr]),
            CMD_RANDOM => reply(command, &[context.random]),
            // Not supported: answered as off.
            CMD_PROMISC | CMD_IMPLICIT => reply(command, &[0]),
            CMD_FW_VERSION => reply(command, &FIRMWARE_VERSION),
            CMD_PLATFORM => reply(command, &[self.device.platform]),
            CMD_MCU => reply(command, &[self.device.mcu]),
            CMD_BOARD => reply(command, &[self.device.board]),
            // Display, provisioning, EEPROM, Bluetooth and WiFi commands
            // (and CMD_RESET, which only rnodeconf sends) are left
            // unanswered, as on a reference board without them.
            _ => {}
        }
        if self.online && self.params != before {
            // A setting the radio cannot run turns it off, and the host is
            // told so.
            if !(context.accepts)(&self.params) {
                self.online = false;
                reply(CMD_ERROR, &[ERROR_INITRADIO]);
                reply(CMD_RADIO_STATE, &[0]);
                return Some(Event::RadioOff);
            }
            return Some(Event::Changed(self.params));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    const DEVICE: Device = Device {
        platform: PLATFORM_NRF52,
        mcu: MCU_NRF52840,
        board: BOARD_GENERIC_NRF52,
        max_tx_power: 22,
    };
    const CONTEXT: Context = Context {
        ready: true,
        random: 0x42,
        accepts: accepts_all,
    };

    #[derive(Debug, PartialEq)]
    enum Seen {
        Transmit(Vec<u8>),
        RadioOn(RadioParams),
        RadioOff,
        Changed(RadioParams),
        Leave,
    }

    /// Feeds `bytes`; returns the encoded replies and the events.
    fn feed(host: &mut Host, bytes: &[u8]) -> (Vec<u8>, Vec<Seen>) {
        feed_with(host, bytes, &CONTEXT)
    }

    fn feed_with(host: &mut Host, bytes: &[u8], context: &Context) -> (Vec<u8>, Vec<Seen>) {
        let mut replies = Vec::new();
        let mut events = Vec::new();
        for &byte in bytes {
            let mut reply = |command: u8, payload: &[u8]| {
                replies.extend(Encoded::new(command, payload));
            };
            if let Some(event) = host.push(byte, context, &mut reply) {
                events.push(match event {
                    Event::Transmit(packet) => Seen::Transmit(packet.to_vec()),
                    Event::RadioOn(params) => Seen::RadioOn(params),
                    Event::RadioOff => Seen::RadioOff,
                    Event::Changed(params) => Seen::Changed(params),
                    Event::Leave => Seen::Leave,
                });
            }
        }
        (replies, events)
    }

    fn frame(command: u8, payload: &[u8]) -> Vec<u8> {
        Encoded::new(command, payload).collect()
    }

    #[test]
    fn answers_rns_detect_burst_with_shared_fends() {
        let mut host = Host::new(DEVICE);
        // RNodeInterface.detect(): one write, frames sharing their FENDs.
        let (replies, events) = feed(
            &mut host,
            &[
                0xC0, 0x08, 0x73, 0xC0, 0x50, 0x00, 0xC0, 0x48, 0x00, 0xC0, 0x49, 0x00, 0xC0,
            ],
        );
        assert!(events.is_empty());
        assert_eq!(
            replies,
            [
                frame(CMD_DETECT, &[0x46]),
                frame(CMD_FW_VERSION, &[0x01, 0x55]),
                frame(CMD_PLATFORM, &[0x70]),
                frame(CMD_MCU, &[0x71]),
            ]
            .concat()
        );
    }

    #[test]
    fn echoes_rns_configuration_and_turns_the_radio_on() {
        let mut host = Host::new(DEVICE);
        let mut bytes = Vec::new();
        // RNodeInterface.initRadio(): 869.525 MHz, 125 kHz, 14 dBm, SF8, 4/5.
        bytes.extend(frame(CMD_FREQUENCY, &869_525_000u32.to_be_bytes()));
        bytes.extend(frame(CMD_BANDWIDTH, &125_000u32.to_be_bytes()));
        bytes.extend(frame(CMD_TXPOWER, &[14]));
        bytes.extend(frame(CMD_SF, &[8]));
        bytes.extend(frame(CMD_CR, &[5]));
        bytes.extend(frame(CMD_ST_ALOCK, &1500u16.to_be_bytes()));
        bytes.extend(frame(CMD_RADIO_STATE, &[0x01]));
        let (replies, events) = feed(&mut host, &bytes);
        let params = RadioParams {
            frequency_hz: 869_525_000,
            bandwidth_hz: 125_000,
            tx_power: 14,
            spreading_factor: 8,
            coding_rate: 5,
            st_alock: 1500,
            lt_alock: 0,
        };
        assert_eq!(events, [Seen::RadioOn(params)]);
        assert_eq!(
            replies,
            [
                frame(CMD_FREQUENCY, &869_525_000u32.to_be_bytes()),
                frame(CMD_BANDWIDTH, &125_000u32.to_be_bytes()),
                frame(CMD_TXPOWER, &[14]),
                frame(CMD_SF, &[8]),
                frame(CMD_CR, &[5]),
                frame(CMD_ST_ALOCK, &1500u16.to_be_bytes()),
                frame(CMD_RADIO_STATE, &[0x01]),
            ]
            .concat()
        );
        // A change while on is reported; turning off once.
        let (_, events) = feed(&mut host, &frame(CMD_SF, &[9]));
        assert_eq!(
            events,
            [Seen::Changed(RadioParams {
                spreading_factor: 9,
                ..params
            })]
        );
        // A running radio names the bandwidth step it uses.
        let (replies, _) = feed(&mut host, &frame(CMD_BANDWIDTH, &100_000u32.to_be_bytes()));
        assert_eq!(replies, frame(CMD_BANDWIDTH, &125_000u32.to_be_bytes()));
        let (replies, events) = feed(&mut host, &frame(CMD_RADIO_STATE, &[0x00]));
        assert_eq!(events, [Seen::RadioOff]);
        assert_eq!(replies, frame(CMD_RADIO_STATE, &[0x00]));
    }

    /// Review RN-02: settings the radio cannot run are never reported as
    /// on; the host gets `ERROR_INITRADIO`, as from a reference board.
    #[test]
    fn settings_the_radio_cannot_run_are_refused() {
        fn sub_ghz_only(params: &RadioParams) -> bool {
            params.frequency_hz < 1_000_000_000
        }
        let context = Context {
            accepts: sub_ghz_only,
            ..CONTEXT
        };
        let mut host = Host::new(DEVICE);
        let mut bytes = Vec::new();
        bytes.extend(frame(CMD_FREQUENCY, &2_440_000_000u32.to_be_bytes()));
        bytes.extend(frame(CMD_BANDWIDTH, &125_000u32.to_be_bytes()));
        bytes.extend(frame(CMD_TXPOWER, &[14]));
        bytes.extend(frame(CMD_SF, &[8]));
        let _ = feed_with(&mut host, &bytes, &context);
        let (replies, events) = feed_with(&mut host, &frame(CMD_RADIO_STATE, &[1]), &context);
        assert!(events.is_empty());
        assert_eq!(
            replies,
            [
                frame(CMD_ERROR, &[ERROR_INITRADIO]),
                frame(CMD_RADIO_STATE, &[0]),
            ]
            .concat()
        );
        assert!(!host.online());

        // On at 869 MHz, then moved to 2.4 GHz: off, and the host is told.
        let _ = feed_with(
            &mut host,
            &frame(CMD_FREQUENCY, &869_525_000u32.to_be_bytes()),
            &context,
        );
        let (_, events) = feed_with(&mut host, &frame(CMD_RADIO_STATE, &[1]), &context);
        assert!(matches!(events[..], [Seen::RadioOn(_)]));
        let (replies, events) = feed_with(
            &mut host,
            &frame(CMD_FREQUENCY, &2_440_000_000u32.to_be_bytes()),
            &context,
        );
        assert_eq!(events, [Seen::RadioOff]);
        assert!(replies.ends_with(
            &[
                frame(CMD_ERROR, &[ERROR_INITRADIO]),
                frame(CMD_RADIO_STATE, &[0]),
            ]
            .concat()
        ));
        assert!(!host.online());
    }

    #[test]
    fn the_radio_stays_off_until_configured_and_values_are_clamped() {
        let mut host = Host::new(DEVICE);
        let (replies, events) = feed(&mut host, &frame(CMD_RADIO_STATE, &[0x01]));
        assert!(events.is_empty());
        assert_eq!(replies, frame(CMD_RADIO_STATE, &[0x00]));
        let (replies, _) = feed(&mut host, &frame(CMD_TXPOWER, &[30]));
        assert_eq!(replies, frame(CMD_TXPOWER, &[22]));
        let (replies, _) = feed(&mut host, &frame(CMD_SF, &[13]));
        assert_eq!(replies, frame(CMD_SF, &[12]));
        // Queries leave the values alone.
        let (replies, _) = feed(&mut host, &frame(CMD_SF, &[0xFF]));
        assert_eq!(replies, frame(CMD_SF, &[12]));
        let (replies, _) = feed(&mut host, &frame(CMD_FREQUENCY, &[0; 4]));
        assert_eq!(replies, frame(CMD_FREQUENCY, &[0; 4]));
        let (replies, _) = feed(&mut host, &frame(CMD_RADIO_LOCK, &[0]));
        assert_eq!(replies, frame(CMD_RADIO_LOCK, &[1]));
    }

    #[test]
    fn data_frames_are_unescaped_bounded_and_never_empty() {
        let mut host = Host::new(DEVICE);
        let packet = [0x01, FEND, 0x02, FESC, 0x03];
        let (_, events) = feed(&mut host, &frame(CMD_DATA, &packet));
        assert_eq!(events, [Seen::Transmit(packet.to_vec())]);
        let (_, events) = feed(&mut host, &[FEND, CMD_DATA, FEND]);
        assert!(events.is_empty());
        let (_, events) = feed(&mut host, &frame(CMD_DATA, &[7; MTU + 1]));
        assert!(events.is_empty());
        let (_, events) = feed(&mut host, &frame(CMD_DATA, &[7; MTU]));
        assert_eq!(events, [Seen::Transmit([7; MTU].to_vec())]);
        assert_eq!(host.tx_packets, 2);
        // A data frame right after another, sharing its FEND.
        let (_, events) = feed(&mut host, &[FEND, 0, 1, FEND, 0, 2, FEND]);
        assert_eq!(
            events,
            [Seen::Transmit([1].to_vec()), Seen::Transmit([2].to_vec())]
        );
    }

    #[test]
    fn a_dangling_escape_ends_with_its_frame() {
        let mut host = Host::new(DEVICE);
        let (_, events) = feed(&mut host, &[FEND, 0, 1, FESC, FEND, 0, TFEND, FEND]);
        assert_eq!(
            events,
            [
                Seen::Transmit([1].to_vec()),
                Seen::Transmit([TFEND].to_vec())
            ]
        );
    }

    #[test]
    fn stats_answer_only_when_asked_and_leave_resets_them() {
        let mut host = Host::new(DEVICE);
        assert_eq!(host.received(30, -90, -8), (67, 0xF8));
        assert_eq!(
            (host.last_rssi_dbm(), host.last_snr_q4(), host.rx_bytes),
            (-90, -8, 30)
        );
        let (replies, _) = feed(&mut host, &frame(CMD_STAT_RSSI, &[0]));
        assert_eq!(replies, frame(CMD_STAT_RSSI, &[67]));
        let (replies, _) = feed(&mut host, &frame(CMD_STAT_RX, &[0]));
        assert_eq!(replies, frame(CMD_STAT_RX, &1u32.to_be_bytes()));
        let (replies, events) = feed(&mut host, &frame(CMD_LEAVE, &[0xFF]));
        assert!(replies.is_empty());
        assert_eq!(events, [Seen::Leave]);
        // The host's query answer is reset; the status keeps the last packet.
        let (replies, _) = feed(&mut host, &frame(CMD_STAT_RSSI, &[0]));
        assert_eq!(replies, frame(CMD_STAT_RSSI, &[0]));
        assert_eq!((host.last_rssi_dbm(), host.last_snr_q4()), (-90, -8));
        let (replies, _) = feed(&mut host, &frame(CMD_READY, &[0]));
        assert_eq!(replies, frame(CMD_READY, &[1]));
        // Unknown and unsupported commands stay silent; RESET does nothing.
        let (replies, events) = feed(&mut host, &frame(CMD_RESET, &[0xF8]));
        assert!(replies.is_empty() && events.is_empty());
        let (replies, _) = feed(&mut host, &frame(0x43, &[0; 9]));
        assert!(replies.is_empty());
    }
}
