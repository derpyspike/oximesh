// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! A UART on two free pins that talks to the mesh (C++ `SerialModule`).
//!
//! - `SIMPLE` (and the default): bytes in go out as `SERIAL_APP` packets on
//!   the channel named `serial`, or the primary one without it; packets of
//!   the `serial` channel come out as they are.
//! - `TEXTMSG`: a line in is a text message to everybody; messages come out
//!   as `NAME: text`.
//! - `NMEA`: our position every 2 s (`$GNGGA`) and each position heard
//!   (`$GNWPL`). Nothing is read.
//! - `CALTOPO`: every node with a position, every 10 s (`$GPWPL`), and each
//!   position heard. Nothing is read.
//!
//! Not ported: `PROTO` (the phone protocol on this UART), the WS85 weather
//! station and the output on the console's own UART.

use core::fmt::Write as _;

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use heapless::{String, Vec};
use oximesh_proto::meshtastic::{
    Data, MeshPacket, MeshPacket_,
    ModuleConfig_::{
        SerialConfig,
        SerialConfig_::{Serial_Baud as Baud, Serial_Mode as Mode},
    },
    PortNum, Position,
};

use crate::state::{self, RadioCommand, RADIO_COMMANDS};

/// C++ `Channels::serialChannel`.
const CHANNEL: &str = "serial";
/// C++ `TIMEOUT`.
const DEFAULT_TIMEOUT_MS: u32 = 250;
/// The most bytes one packet carries.
pub const PAYLOAD: usize = 233;

/// Bytes for the UART.
pub type Output = Vec<u8, 256>;

/// What waits to be written to the UART.
pub static OUTPUT: Channel<CriticalSectionRawMutex, Output, 4> = Channel::new();

/// How the UART runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Receive pin.
    pub rx: u8,
    /// Transmit pin.
    pub tx: u8,
    /// Bits per second.
    pub baud: u32,
    /// Silence that ends a packet.
    pub timeout_ms: u32,
    mode: Mode,
    echo: bool,
}

/// The settings while the module is on, in a mode we have and with both
/// pins given.
pub fn settings() -> Option<Settings> {
    settings_of(&state::serial_config()?)
}

fn settings_of(config: &SerialConfig) -> Option<Settings> {
    let known = matches!(
        config.mode,
        Mode::Default | Mode::Simple | Mode::Textmsg | Mode::Nmea | Mode::Caltopo
    );
    if !config.enabled || !known || config.override_console_serial_port {
        return None;
    }
    let pin = |number: u32| u8::try_from(number).ok().filter(|&number| number != 0);
    Some(Settings {
        rx: pin(config.rxd)?,
        tx: pin(config.txd)?,
        baud: baud_rate(config.baud),
        timeout_ms: match config.timeout {
            0 => DEFAULT_TIMEOUT_MS,
            timeout => timeout,
        },
        mode: config.mode,
        echo: config.echo,
    })
}

fn baud_rate(baud: Baud) -> u32 {
    match baud {
        Baud::Baud110 => 110,
        Baud::Baud300 => 300,
        Baud::Baud600 => 600,
        Baud::Baud1200 => 1200,
        Baud::Baud2400 => 2400,
        Baud::Baud4800 => 4800,
        Baud::Baud9600 => 9600,
        Baud::Baud19200 => 19_200,
        Baud::Baud57600 => 57_600,
        Baud::Baud115200 => 115_200,
        Baud::Baud230400 => 230_400,
        Baud::Baud460800 => 460_800,
        Baud::Baud576000 => 576_000,
        Baud::Baud921600 => 921_600,
        // The default of C++ too.
        _ => 38_400,
    }
}

impl Settings {
    /// Whether what comes in on the UART goes to the mesh.
    pub fn reads(&self) -> bool {
        matches!(self.mode, Mode::Default | Mode::Simple | Mode::Textmsg)
    }

    /// Time between two reports of [`report`]; `None` without any.
    pub fn report_every_ms(&self) -> Option<u32> {
        match self.mode {
            Mode::Nmea => Some(2_000),
            Mode::Caltopo => Some(10_000),
            _ => None,
        }
    }

    /// Bytes from the UART, to the mesh. True when the UART echoes them.
    pub fn send(&self, bytes: &[u8]) -> bool {
        let text = self.mode == Mode::Textmsg;
        let mut data = Data::default();
        data.set_portnum(if text {
            PortNum::TextMessageApp
        } else {
            PortNum::SerialApp
        });
        if data.payload.extend_from_slice(bytes).is_err() {
            return false;
        }
        let channel = if text { None } else { channel() };
        let packet = MeshPacket {
            to: u32::MAX,
            channel: channel.unwrap_or(0) as _,
            hop_limit: state::hop_limit(),
            want_ack: true,
            payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
            ..MeshPacket::default()
        };
        let sent = RADIO_COMMANDS
            .try_send(RadioCommand::SendPacket(packet))
            .is_ok();
        sent && self.echo
    }

    /// The regular report number `index`; `None` after the last one.
    pub fn report(&self, index: usize) -> Option<String<128>> {
        match self.mode {
            Mode::Nmea if index == 0 => Some(gga(
                &state::last_position()?,
                state::epoch_now().unwrap_or(0),
            )),
            Mode::Caltopo => {
                let (name, latitude, longitude) = state::located_node(index)?;
                // C++ begins these with an empty line.
                let mut line = String::new();
                let _ = write!(line, "\r\n{}", wpl('P', latitude, longitude, &name));
                Some(line)
            }
            _ => None,
        }
    }
}

/// The channel named `serial`.
fn channel() -> Option<usize> {
    (0..oximesh_mesh::MAX_CHANNELS).find(|&index| {
        state::channel_entry_for_index(index).is_some()
            && state::channel_name_for(index).eq_ignore_ascii_case(CHANNEL)
    })
}

/// A packet from the mesh, to us or to everybody.
pub fn on_packet(from: u32, data: &Data, channel_index: Option<usize>) {
    let Some(settings) = settings() else { return };
    let mut out = Output::new();
    match (settings.mode, data.portnum) {
        (Mode::Default | Mode::Simple, PortNum::SerialApp)
            if channel_index.is_some() && channel_index == channel() =>
        {
            let _ = out.extend_from_slice(&data.payload);
        }
        (Mode::Textmsg, PortNum::TextMessageApp) => {
            let name = state::node_short_name(from);
            let name = name.as_deref().unwrap_or("???");
            for part in [b"\r\n", name.as_bytes(), b": ", &data.payload, b"\r\n"] {
                let _ = out.extend_from_slice(part);
            }
        }
        (Mode::Nmea | Mode::Caltopo, PortNum::PositionApp) => {
            let Ok(position) = oximesh_mesh::payload::decode_position(data) else {
                return;
            };
            let (Some(&latitude), Some(&longitude)) =
                (position.latitude_i(), position.longitude_i())
            else {
                return;
            };
            let talker = if settings.mode == Mode::Nmea {
                'N'
            } else {
                'P'
            };
            let name = state::node_long_name(from).unwrap_or_default();
            let line = wpl(talker, latitude, longitude, &name);
            let _ = out.extend_from_slice(line.as_bytes());
        }
        _ => return,
    }
    let _ = OUTPUT.try_send(out);
}

/// Degrees and minutes as NMEA writes them, with `digits` for the degrees.
fn write_angle(line: &mut String<128>, value: i32, digits: usize, signs: [char; 2]) {
    let angle = value.unsigned_abs();
    // Minutes in 1/10000: a degree is 10^7 units and 60 minutes.
    let minutes = (u64::from(angle % 10_000_000) * 6 + 50) / 100;
    let _ = write!(
        line,
        "{:0digits$}{:02}.{:04},{}",
        angle / 10_000_000,
        minutes / 10_000,
        minutes % 10_000,
        signs[usize::from(value < 0)]
    );
}

/// Closes a sentence with its checksum.
fn finish(mut line: String<128>) -> String<128> {
    let checksum = line.bytes().skip(1).fold(0, |sum, byte| sum ^ byte);
    let _ = write!(line, "*{checksum:02X}\r\n");
    line
}

/// C++ `printWPL`: where a node is.
fn wpl(talker: char, latitude: i32, longitude: i32, name: &str) -> String<128> {
    let mut line = String::new();
    let _ = write!(line, "$G{talker}WPL,");
    write_angle(&mut line, latitude, 2, ['N', 'S']);
    let _ = line.push(',');
    write_angle(&mut line, longitude, 3, ['E', 'W']);
    let _ = write!(line, ",{name}");
    finish(line)
}

/// C++ `printGGA`: our position at `epoch`.
fn gga(position: &Position, epoch: u32) -> String<128> {
    let time = if epoch == 0 {
        position.timestamp
    } else {
        epoch
    };
    let mut line = String::new();
    let _ = write!(
        line,
        "$GNGGA,{:02}{:02}{:02}.{:02},",
        time / 3600 % 24,
        time / 60 % 60,
        time % 60,
        position.timestamp_millis_adjust
    );
    write_angle(
        &mut line,
        position.latitude_i().copied().unwrap_or(0),
        2,
        ['N', 'S'],
    );
    let _ = line.push(',');
    write_angle(
        &mut line,
        position.longitude_i().copied().unwrap_or(0),
        3,
        ['E', 'W'],
    );
    let _ = write!(
        line,
        ",{},{:02},{:04},{:04},M,{:04},M,0,0000",
        position.fix_quality,
        position.sats_in_view,
        position.HDOP,
        position.altitude().copied().unwrap_or(0),
        position.altitude_geoidal_separation().copied().unwrap_or(0)
    );
    finish(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_needs_two_pins_and_a_mode_we_have() {
        let mut config = SerialConfig {
            enabled: true,
            rxd: 4,
            txd: 5,
            ..SerialConfig::default()
        };
        let settings = settings_of(&config).unwrap();
        assert_eq!((settings.rx, settings.tx), (4, 5));
        assert_eq!((settings.baud, settings.timeout_ms), (38_400, 250));
        assert!(settings.reads());
        config.mode = Mode::Nmea;
        let settings = settings_of(&config).unwrap();
        assert!(!settings.reads());
        assert_eq!(settings.report_every_ms(), Some(2000));
        config.mode = Mode::Proto;
        assert_eq!(settings_of(&config), None);
        config.mode = Mode::Textmsg;
        // 303 is not pin 47.
        config.txd = 303;
        assert_eq!(settings_of(&config), None);
        config.txd = 0;
        assert_eq!(settings_of(&config), None);
        config.txd = 5;
        config.enabled = false;
        assert_eq!(settings_of(&config), None);
    }

    #[test]
    fn a_waypoint_sentence_has_minutes_and_a_checksum() {
        // 40.4168 N = 40 25.0080, 3.7038 W = 3 42.2280.
        let line = wpl('P', 404_168_000, -37_038_000, "Ditto");
        let body = "GPWPL,4025.0080,N,00342.2280,W,Ditto";
        let checksum = body.bytes().fold(0, |sum, byte| sum ^ byte);
        assert_eq!(line, std::format!("${body}*{checksum:02X}\r\n").as_str());
        let south = wpl('N', -1, 1_800_000_000, "");
        assert!(south.starts_with("$GNWPL,0000.0000,S,18000.0000,E,*"));
    }

    #[test]
    fn our_position_is_a_gga_sentence() {
        let mut position = Position::default();
        position
            .set_latitude_i(404_168_000)
            .set_longitude_i(-37_038_000)
            .set_altitude(667);
        position.fix_quality = 1;
        position.sats_in_view = 9;
        position.HDOP = 120;
        // 2026-12-24 18:05:09 UTC.
        let line = gga(&position, 1_798_135_509);
        assert!(line.starts_with(
            "$GNGGA,180509.00,4025.0080,N,00342.2280,W,1,09,0120,0667,M,0000,M,0,0000*"
        ));
        assert!(line.len() < 100);
    }
}
