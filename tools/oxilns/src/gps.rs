// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The gateway's own GPS, read as NMEA from a serial port.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{lock, now, App};

/// The position goes to the file this often: the gateway hardly moves.
const SAVE_MS: u64 = 3_600_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position {
    /// Milliseconds since 1970.
    pub time: u64,
    pub latitude: f64,
    pub longitude: f64,
    /// Above the sea, in metres.
    pub altitude: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Satellite {
    pub system: &'static str,
    pub number: u16,
    /// Degrees above the horizon and from north.
    pub elevation: Option<u8>,
    pub azimuth: Option<u16>,
    /// dB-Hz; `None` for one that is expected but not heard.
    pub signal: Option<u8>,
}

#[derive(Default, Serialize)]
pub struct Gps {
    /// When it last said anything.
    pub last_seen: Option<u64>,
    /// It knows where it is now.
    pub fix: bool,
    /// The last one it knew.
    pub position: Option<Position>,
    /// Satellites the position comes from.
    pub used: u8,
    /// How much the satellites' places blur the position; 1 is good.
    pub hdop: Option<f64>,
    /// What the receiver says about its antenna.
    pub antenna: Option<String>,
    /// By the letters of the sentence, with what is still coming in.
    #[serde(skip)]
    view: BTreeMap<String, (Vec<Satellite>, Vec<Satellite>)>,
}

impl Gps {
    pub fn satellites(&self) -> impl Iterator<Item = &Satellite> {
        self.view.values().flat_map(|(complete, _)| complete)
    }

    /// Takes one sentence; false when it is damaged.
    fn read(&mut self, now: u64, line: &str) -> bool {
        let Some((body, sum)) = line
            .trim()
            .strip_prefix('$')
            .and_then(|l| l.split_once('*'))
        else {
            return false;
        };
        let real = body.bytes().fold(0, |sum, byte| sum ^ byte);
        if u8::from_str_radix(sum, 16) != Ok(real) {
            return false;
        }
        self.last_seen = Some(now);
        let fields: Vec<&str> = body.split(',').collect();
        let field = |index: usize| fields.get(index).copied().unwrap_or_default();
        let Some((talker, kind)) = field(0).split_at_checked(2) else {
            return true;
        };
        match kind {
            "GGA" => {
                self.used = field(7).parse().unwrap_or(0);
                // 25.5 and 99.99 are receivers' ways to say "none".
                self.hdop = field(8).parse().ok().filter(|hdop| *hdop < 25.0);
                self.fix = !matches!(field(6), "" | "0");
                let place = (angle(field(2), field(3)), angle(field(4), field(5)));
                if let (true, (Some(latitude), Some(longitude))) = (self.fix, place) {
                    self.position = Some(Position {
                        time: now,
                        latitude,
                        longitude,
                        altitude: field(9).parse().ok(),
                    });
                }
            }
            "GSV" => {
                let (complete, coming) = self.view.entry(talker.to_owned()).or_default();
                if field(2) == "1" {
                    coming.clear();
                }
                for satellite in fields.get(4..).unwrap_or_default().chunks_exact(4) {
                    let Ok(number) = satellite[0].parse() else {
                        continue;
                    };
                    coming.push(Satellite {
                        system: match talker {
                            "GP" => "GPS",
                            "GL" => "GLONASS",
                            "GA" => "Galileo",
                            "GB" | "BD" => "BeiDou",
                            "GQ" => "QZSS",
                            _ => "other",
                        },
                        number,
                        elevation: satellite[1].parse().ok(),
                        azimuth: satellite[2].parse().ok(),
                        signal: satellite[3].parse().ok(),
                    });
                }
                if field(1) == field(2) {
                    *complete = std::mem::take(coming);
                }
            }
            "TXT" => {
                if let Some(antenna) = field(4).strip_prefix("ANTENNA ") {
                    self.antenna = Some(antenna.to_owned());
                }
            }
            _ => {}
        }
        true
    }
}

/// `4025.0080`, `N`: degrees and minutes, to degrees.
fn angle(text: &str, side: &str) -> Option<f64> {
    let minutes_at = text.find('.')?.checked_sub(2)?;
    let (degrees, minutes) = text.split_at_checked(minutes_at)?;
    let angle = degrees.parse::<f64>().ok()? + minutes.parse::<f64>().ok()? / 60.0;
    Some(if matches!(side, "S" | "W") {
        -angle
    } else {
        angle
    })
}

fn open(path: &str) -> io::Result<File> {
    let port = File::options().read(true).write(true).open(path)?;
    let mut stty = Command::new("stty");
    let done = stty
        .args(["9600", "raw", "-echo"])
        .stdin(port.try_clone()?)
        .status()?;
    if done.success() {
        Ok(port)
    } else {
        Err(io::Error::other("stty did not accept the port"))
    }
}

/// Reads the port for as long as the server runs.
pub fn start(app: Arc<App>, path: String) {
    lock(&app.server).gps.position = app.store.load_position();
    thread::spawn(move || {
        let mut saved = lock(&app.server)
            .gps
            .position
            .as_ref()
            .map(|position| position.time);
        loop {
            let error = match open(&path) {
                Ok(port) => follow(&app, port, &mut saved),
                Err(error) => error,
            };
            eprintln!("gps: {path}: {error}, trying again");
            thread::sleep(Duration::from_secs(30));
        }
    });
}

fn follow(app: &App, port: File, saved: &mut Option<u64>) -> io::Error {
    let mut port = BufReader::new(port);
    loop {
        let mut line = Vec::new();
        // A sentence has up to 82 characters; noise may have no end.
        match port.by_ref().take(256).read_until(b'\n', &mut line) {
            Ok(0) => return io::Error::other("the port was closed"),
            Ok(_) => {}
            Err(error) => return error,
        }
        let now = now();
        let position = {
            let mut server = lock(&app.server);
            server.gps.read(now, &String::from_utf8_lossy(&line));
            server.gps.position.clone()
        };
        let due = |position: &Position| saved.is_none_or(|saved| position.time > saved + SAVE_MS);
        if let Some(position) = position.filter(due) {
            *saved = Some(position.time);
            if let Err(error) = app.store.save_position(&position) {
                eprintln!("gps: position not saved: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(gps: &mut Gps, body: &str) -> bool {
        let sum = body.bytes().fold(0, |sum, byte| sum ^ byte);
        gps.read(7, &format!("${body}*{sum:02X}\r\n"))
    }

    #[test]
    fn a_receiver_without_a_position() {
        let mut gps = Gps::default();
        assert!(gps.read(7, "$GPTXT,01,01,01,ANTENNA OK*35\r\n"));
        assert!(gps.read(7, "$GLGSV,1,1,01,88,,,37,0*7C\r\n"));
        assert!(say(&mut gps, "GNGGA,,,,,,0,00,25.5,,,,,,"));
        assert_eq!(gps.antenna.as_deref(), Some("OK"));
        assert_eq!(
            (gps.fix, gps.hdop, gps.position.is_none()),
            (false, None, true)
        );
        let seen: Vec<_> = gps.satellites().collect();
        assert_eq!(
            (seen.len(), seen[0].system, seen[0].signal),
            (1, "GLONASS", Some(37))
        );
        assert_eq!(seen[0].elevation, None);
        // One bad character.
        assert!(!gps.read(9, "$GPTXT,01,01,01,ANTENNA OL*35"));
        assert!(!gps.read(9, "NR,,,,,,,N*3"));
    }

    #[test]
    fn the_last_position_stays_when_the_sky_is_gone() {
        let mut gps = Gps::default();
        assert!(say(
            &mut gps,
            "GNGGA,101500.000,4025.0080,N,00342.2280,W,1,07,1.4,667.2,M,51.0,M,,"
        ));
        let position = gps.position.clone().unwrap();
        assert!((position.latitude - 40.4168).abs() < 1e-9);
        assert!((position.longitude + 3.7038).abs() < 1e-9);
        assert_eq!(
            (position.altitude, gps.used, gps.hdop),
            (Some(667.2), 7, Some(1.4))
        );
        assert!(say(&mut gps, "GNGGA,101501.000,,,,,0,00,25.5,,,,,,"));
        assert!(!gps.fix);
        assert_eq!(gps.position, Some(position));
    }

    #[test]
    fn satellites_change_when_all_sentences_are_there() {
        let mut gps = Gps::default();
        say(&mut gps, "GPGSV,1,1,01,05,40,083,46,0");
        say(
            &mut gps,
            "GPGSV,2,1,05,01,40,083,46,02,17,308,,12,07,344,39,14,22,228,45,0",
        );
        assert_eq!(gps.satellites().count(), 1);
        say(&mut gps, "GPGSV,2,2,05,20,88,010,30,0");
        assert_eq!(gps.satellites().count(), 5);
        assert_eq!(
            gps.satellites().filter(|one| one.signal.is_some()).count(),
            4
        );
    }
}
