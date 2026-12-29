// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `/nexus JW`, with the words and replies of C++. No reply shows a key.

use core::fmt::{self, Write};
use core::sync::atomic::Ordering;

use heapless::{String, Vec};
use oximesh_lorawan::Credentials;
use oximesh_nexus::zero_hop::base64_decode;

use super::config::{Config, DownlinkMode, JoinMode, Source, BANDS};
use super::payload::Payload;
use super::{by_command, request_save, with, Engine, Job, AWAY};
use crate::state;

/// The next word of `line`, which moves on past it.
fn word<'a>(line: &mut &'a str) -> &'a str {
    let text = line.trim_start();
    let (head, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    *line = rest;
    head
}

fn is(word: &str, name: &str) -> bool {
    word.eq_ignore_ascii_case(name)
}

fn on_off(word: &str) -> Option<bool> {
    match word {
        "1" => Some(true),
        "0" => Some(false),
        _ if is(word, "ON") => Some(true),
        _ if is(word, "OFF") => Some(false),
        _ => None,
    }
}

fn shown(on: bool) -> &'static str {
    if on {
        "ON"
    } else {
        "OFF"
    }
}

/// The names of [`DownlinkMode`], in its order.
const DOWNLINK_NAMES: [&str; 4] = ["OFF", "STORE", "TEXT", "CMD"];

fn source(word: &str) -> Option<Source> {
    let names: [(&[&str], Source); 5] = [
        (&["DEV", "DEVICE"], Source::Device),
        (&["PWR", "POWER"], Source::Power),
        (&["ENV", "ENVIRONMENT"], Source::Environment),
        (&["POS", "POSITION", "GPS"], Source::Position),
        (&["RADIO"], Source::Radio),
    ];
    names
        .into_iter()
        .find(|(names, _)| names.iter().any(|name| is(word, name)))
        .map(|(_, source)| source)
}

fn source_name(source: Source) -> &'static str {
    match source {
        Source::Device => "DEVICE",
        Source::Power => "POWER",
        Source::Environment => "ENV",
        Source::Position => "POS",
        Source::Radio => "RADIO",
    }
}

/// Bytes as hex or base64 (also the URL kind), with an optional `hex:` or
/// `b64:` in front; the count written.
fn decode(text: &str, out: &mut [u8]) -> Option<usize> {
    let after = |prefix: &str| {
        let (head, rest) = text.split_at_checked(prefix.len())?;
        is(head, prefix).then_some(rest)
    };
    if let Some(text) = after("hex:") {
        return hex(text, out);
    }
    if after("b64:").is_none() {
        if let Some(count) = hex(text, out) {
            return Some(count);
        }
    }
    let mut plain = String::<96>::new();
    for character in after("b64:").unwrap_or(text).chars() {
        plain
            .push(match character {
                '-' => '+',
                '_' => '/',
                '+' | '/' | '=' => character,
                _ if character.is_ascii_alphanumeric() => character,
                _ => return None,
            })
            .ok()?;
    }
    base64_decode(&plain, out).filter(|&count| count > 0)
}

fn hex(text: &str, out: &mut [u8]) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) || bytes.len() / 2 > out.len() {
        return None;
    }
    let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
    for (out, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        *out = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes.len() / 2)
}

/// Exactly `N` bytes.
fn exactly<const N: usize>(text: &str) -> Option<[u8; N]> {
    let mut out = [0; N];
    (decode(text, &mut out)? == N).then_some(out)
}

/// Over LoRaWAN itself, what would end the connection it came over.
fn cuts_us_off(args: &str) -> bool {
    let line = &mut &*args;
    let name = word(line);
    on_off(name) == Some(false)
        || ["REGION", "OTAA", "ABP", "CLEAR"]
            .iter()
            .any(|cut| is(name, cut))
}

/// Runs `/nexus JW <args>`.
pub fn command(args: &str, out: &mut dyn Write) {
    if by_command() && cuts_us_off(args) {
        let _ = out.write_str("OM JW: not over LoRaWAN, it would cut us off.");
        return;
    }
    let now = state::now_ms();
    let mut reply = String::<240>::new();
    let changed = with(|engine| engine.command(args, now, &mut reply));
    if changed {
        request_save();
    }
    let _ = out.write_str(&reply);
}

impl Engine {
    /// True when the file has to be written.
    fn command(&mut self, args: &str, now: u32, out: &mut String<240>) -> bool {
        // The reply is long enough for every text here.
        self.run(args, now, out).unwrap_or(false)
    }

    fn run(&mut self, args: &str, now: u32, out: &mut String<240>) -> Result<bool, fmt::Error> {
        let line = &mut &*args;
        let name = word(line);
        if name.is_empty() || is(name, "STATUS") {
            self.status(now, out)?;
            return Ok(false);
        }
        if is(name, "HELP") {
            write!(
                out,
                "OM JW: ON/OFF|STATUS|SAVE|CLEAR|RESTART\n\
                 REGION <band>|OTAA <j> <d> <a>|ABP <a> <n> <k>|JOIN [CLEAR]\n\
                 SOURCE|INTERVAL|PORT|UPLINK|TELEMETRY|DOWNLINK|CONFIRMED|DUTY|ADR"
            )?;
            return Ok(false);
        }
        write!(out, "OM JW: ")?;
        if let Some(on) = on_off(name) {
            self.config.enabled = on;
            if on {
                write!(out, "ON. Configure sources with JW SOURCE/INTERVAL.")?;
            } else {
                write!(out, "OFF.")?;
            }
            return Ok(true);
        }
        if is(name, "SAVE") {
            write!(out, "saved.")?;
            return Ok(true);
        }
        if is(name, "RESTART") {
            self.forget_session();
            write!(out, "restarting on next window.")?;
            return Ok(true);
        }
        if is(name, "CLEAR") {
            self.config = Config::new();
            self.forget_session();
            self.downlinks.clear();
            write!(out, "cleared (keys and session wiped).")?;
            return Ok(true);
        }
        if is(name, "REGION") {
            return self.region(word(line), out);
        }
        if is(name, "OTAA") {
            return self.otaa(line, out);
        }
        if is(name, "ABP") {
            return self.abp(line, out);
        }
        if is(name, "JOIN") {
            if is(word(line), "CLEAR") {
                self.forget_session();
                write!(out, "session cleared.")?;
                return Ok(true);
            }
            if !self.config.has_keys() {
                write!(out, "no keys; use JW OTAA or JW ABP first.")?;
            } else if self.config.region().is_none() {
                write!(out, "no region; use JW REGION first.")?;
            } else if self.session.is_some() {
                write!(out, "already joined.")?;
            } else {
                self.asked = Some(Job::Join);
                write!(out, "join queued.")?;
            }
            return Ok(false);
        }
        if is(name, "SOURCE") {
            let (Some(source), Some(on)) = (source(word(line)), on_off(word(line))) else {
                write!(out, "SOURCE DEV|PWR|ENV|POS|RADIO ON|OFF")?;
                return Ok(false);
            };
            if on {
                self.config.sources |= source.bit();
            } else {
                self.config.sources &= !source.bit();
            }
            write!(
                out,
                "{} {} (interval {}s).",
                source_name(source),
                shown(on),
                self.config.intervals[source as usize]
            )?;
            return Ok(true);
        }
        if is(name, "INTERVAL") {
            let source = source(word(line));
            let seconds = word(line).parse::<u32>().ok();
            let seconds = seconds.filter(|seconds| matches!(seconds, 0 | 60..=604_800));
            let (Some(source), Some(seconds)) = (source, seconds) else {
                write!(out, "INTERVAL <DEV|PWR|ENV|POS|RADIO> <60..604800|0>")?;
                return Ok(false);
            };
            self.config.intervals[source as usize] = seconds;
            write!(out, "{} interval {seconds}s.", source_name(source))?;
            return Ok(true);
        }
        if is(name, "PORT") {
            let port = word(line).parse().ok();
            let Some(port) = port.filter(|port| (1..=223).contains(port)) else {
                write!(out, "PORT 1..223")?;
                return Ok(false);
            };
            self.config.port = port;
            write!(out, "port {port}.")?;
            return Ok(true);
        }
        if is(name, "FORMAT") {
            if is(word(line), "CAYENNE") {
                write!(out, "format CayenneLPP.")?;
            } else {
                write!(out, "FORMAT CAYENNE")?;
            }
            return Ok(false);
        }
        let switches = [
            ("CONFIRMED", &mut self.config.confirmed),
            ("DUTY", &mut self.config.duty),
            ("ADR", &mut self.config.adr),
        ];
        for (switch, value) in switches {
            if !is(name, switch) {
                continue;
            }
            let Some(on) = on_off(word(line)) else {
                write!(out, "{switch} ON|OFF")?;
                return Ok(false);
            };
            *value = on;
            write!(out, "{switch} {}.", shown(on))?;
            return Ok(true);
        }
        if is(name, "DOWNLINK") {
            return self.downlink(line, out);
        }
        if is(name, "UPLINK") {
            self.uplink(line, out)?;
            return Ok(false);
        }
        if is(name, "TELEMETRY") {
            if !self.config.enabled {
                write!(out, "OFF (JW ON first).")?;
            } else if self.config.sources == 0 {
                write!(out, "no sources enabled.")?;
            } else {
                self.asked = Some(Job::Sources(self.config.sources));
                write!(out, "telemetry queued.")?;
            }
            return Ok(false);
        }
        write!(out, "unknown '{name:.20}' (JW HELP).")?;
        Ok(false)
    }

    fn region(&mut self, name: &str, out: &mut String<240>) -> Result<bool, fmt::Error> {
        let band = BANDS.iter().find(|(_, band)| is(name, band));
        let before = self.config.band;
        self.config.band = band.map_or(0, |(band, _)| *band);
        if self.config.region().is_none() {
            self.config.band = before;
            match band {
                Some((_, band)) => write!(out, "{band} is not supported here yet.")?,
                None => write!(out, "region? EU868 EU433 IN865 ESP915")?,
            }
            return Ok(false);
        }
        self.config.sub_band = 0;
        self.forget_session();
        write!(out, "region {} (session cleared).", self.config.band_name())?;
        Ok(true)
    }

    fn otaa(&mut self, line: &mut &str, out: &mut String<240>) -> Result<bool, fmt::Error> {
        let keys = (
            exactly(word(line)),
            exactly(word(line)),
            exactly::<16>(word(line)),
        );
        let (Some(join_eui), Some(dev_eui), Some(app_key)) = keys else {
            write!(out, "OTAA <joinEui8B> <devEui8B> <appKey16B>")?;
            return Ok(false);
        };
        let network = word(line);
        if !network.is_empty() && exactly(network) != Some(app_key) {
            write!(
                out,
                "a second key is for LoRaWAN 1.1; make the device 1.0.x."
            )?;
            return Ok(false);
        }
        let credentials = Credentials {
            join_eui,
            dev_eui,
            app_key,
        };
        // The same device keeps counting: its network knows the old nonces.
        if self.config.credentials != credentials {
            self.config.dev_nonce = 0;
            self.config.join_nonce = 0;
            self.nonce_limit = 0;
        }
        self.config.credentials = credentials;
        self.config.nwk_key = app_key;
        self.config.join_mode = JoinMode::Otaa;
        self.config.key_flags |= 1;
        self.forget_session();
        let [.., a, b] = dev_eui;
        write!(out, "OTAA keys set (dev={a:02x}{b:02x}). JW JOIN to join.")?;
        Ok(true)
    }

    fn abp(&mut self, line: &mut &str, out: &mut String<240>) -> Result<bool, fmt::Error> {
        let keys = (
            exactly(word(line)),
            exactly(word(line)),
            exactly(word(line)),
        );
        let (Some(address), Some(network), Some(app)) = keys else {
            write!(out, "ABP <devAddr4B> <nwkSKey16B> <appSKey16B>")?;
            return Ok(false);
        };
        self.config.dev_addr = address;
        self.config.nwk_s_key = network;
        self.config.app_s_key = app;
        self.config.join_mode = JoinMode::Abp;
        self.config.key_flags |= 2;
        self.forget_session();
        write!(out, "ABP keys set.")?;
        Ok(true)
    }

    fn uplink(&mut self, line: &mut &str, out: &mut String<240>) -> fmt::Result {
        if !self.config.enabled {
            return write!(out, "OFF (JW ON first).");
        }
        let port = word(line).parse().ok();
        let port = port.filter(|port| (1..=223).contains(port));
        let text = line.trim_start();
        let Some(port) = port.filter(|_| !text.is_empty()) else {
            return write!(out, "UPLINK <port> <hex|b64:..|txt:..>");
        };
        let plain = text
            .split_at_checked(4)
            .filter(|(head, _)| is(head, "txt:"));
        let payload: Payload = if let Some((_, plain)) = plain {
            plain.bytes().take(51).collect()
        } else {
            let mut bytes = [0; 51];
            let Some(count) = decode(text.trim_end(), &mut bytes) else {
                return write!(out, "bad payload (use hex, b64: or txt:).");
            };
            bytes[..count].iter().copied().collect()
        };
        self.asked = Some(Job::Manual(port, payload));
        write!(out, "uplink queued.")
    }

    fn downlink(&mut self, line: &mut &str, out: &mut String<240>) -> Result<bool, fmt::Error> {
        let mode = word(line);
        if mode.is_empty() {
            if self.downlinks.is_empty() {
                write!(out, "no stored downlinks.")?;
            }
            for (index, downlink) in self.downlinks.iter().enumerate() {
                let gap = if index > 0 { " " } else { "" };
                // A reply that is full keeps the oldest ones.
                let mut entry = Vec::<u8, 48>::new();
                let _ = entry.extend_from_slice(downlink);
                if write!(out, "{gap}{}:", entry.len()).is_err() {
                    break;
                }
                for byte in entry {
                    let _ = write!(out, "{byte:02X}");
                }
            }
            return Ok(false);
        }
        let choice = match mode {
            _ if is(mode, "OFF") => DownlinkMode::Off,
            _ if is(mode, "STORE") => DownlinkMode::Store,
            _ if is(mode, "TEXT") => DownlinkMode::Text,
            _ if is(mode, "CMD") => DownlinkMode::Command,
            _ => {
                write!(out, "DOWNLINK OFF|STORE|TEXT|CMD [CHAN n]")?;
                return Ok(false);
            }
        };
        let mut channel = self.config.downlink_channel;
        if is(word(line), "CHAN") {
            let given = word(line).parse::<u8>().ok();
            let given = given.filter(|&given| usize::from(given) < oximesh_mesh::MAX_CHANNELS);
            let Some(given) = given else {
                write!(out, "bad channel.")?;
                return Ok(false);
            };
            channel = given;
        }
        self.config.downlink = choice;
        self.config.downlink_channel = channel;
        let name = DOWNLINK_NAMES[choice as usize];
        write!(out, "downlink {name} ch{channel}.")?;
        Ok(true)
    }

    fn status(&self, now: u32, out: &mut String<240>) -> fmt::Result {
        let config = &self.config;
        let (mode, device) = match config.join_mode {
            JoinMode::None => ("none", None),
            JoinMode::Otaa => {
                let [.., a, b] = config.credentials.dev_eui;
                ("OTAA", Some((a, b)))
            }
            JoinMode::Abp => ("ABP", Some((config.dev_addr[2], config.dev_addr[3]))),
        };
        write!(
            out,
            "OM JW:{} {} {mode} {} dev=",
            shown(config.enabled),
            config.band_name(),
            if self.session.is_some() {
                "joined"
            } else {
                "idle"
            },
        )?;
        match device {
            Some((a, b)) => write!(out, "{a:02x}{b:02x}")?,
            None => write!(out, "----")?,
        }
        let next = Source::ALL
            .into_iter()
            .filter_map(|source| self.next_ms(source, now))
            .min();
        let [device, power, environment, position, radio] = config.intervals;
        let ago = self
            .last_uplink
            .map_or(0, |last| now.wrapping_sub(last) / 1000);
        write!(
            out,
            "\nDEV/{device}s POS/{position}s ENV/{environment}s PWR/{power}s RADIO/{radio}s src={:X}\n\
             last={} p{} {}B {ago}s ago next={}s radio={}\n\
             dl={} ch{} duty={} adr={} conf={} ups={}",
            config.sources,
            if self.last_good { "OK" } else { "ERR" },
            self.last_port,
            self.last_len,
            next.unwrap_or(0) / 1000,
            if AWAY.load(Ordering::Relaxed) {
                "held"
            } else {
                "free"
            },
            DOWNLINK_NAMES[config.downlink as usize],
            config.downlink_channel,
            u8::from(config.duty),
            u8::from(config.adr),
            u8::from(config.confirmed),
            self.uplinks,
        )?;
        if let Some(session) = &self.session {
            write!(out, " DR{}", session.data_rate())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTAA: &str = "OTAA 0102030405060708 b64:AQIDBAUGBwg= 000102030405060708090a0b0c0d0e0f";

    fn run(engine: &mut Engine, args: &str) -> (std::string::String, bool) {
        let mut out = String::new();
        let changed = engine.command(args, 0, &mut out);
        (out.as_str().into(), changed)
    }

    #[test]
    fn the_way_to_a_network() {
        let mut engine = Engine::new();
        assert_eq!(
            run(&mut engine, "JOIN").0,
            "OM JW: no keys; use JW OTAA or JW ABP first."
        );
        assert_eq!(
            run(&mut engine, "region eu868"),
            ("OM JW: region EU868 (session cleared).".into(), true)
        );
        let (reply, changed) = run(&mut engine, OTAA);
        assert_eq!(reply, "OM JW: OTAA keys set (dev=0708). JW JOIN to join.");
        assert!(changed && engine.config.has_keys());
        assert_eq!(engine.config.credentials.dev_eui, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(run(&mut engine, "JOIN").0, "OM JW: join queued.");
        assert_eq!(engine.asked, Some(Job::Join));
    }

    #[test]
    fn the_same_keys_again_never_repeat_a_nonce() {
        let mut engine = Engine::new();
        run(&mut engine, OTAA);
        engine.config.dev_nonce = 40;
        run(&mut engine, OTAA);
        run(&mut engine, "JOIN CLEAR");
        run(&mut engine, "REGION EU868");
        assert_eq!(engine.config.dev_nonce, 40);
        let other = OTAA.replace("0102", "0909");
        run(&mut engine, &other);
        assert_eq!(engine.config.dev_nonce, 0);
    }

    #[test]
    fn bad_input_changes_nothing() {
        let mut engine = Engine::new();
        run(&mut engine, "REGION EU868");
        for line in [
            "REGION US915",
            "REGION x",
            "OTAA 01 02 03",
            "ABP 01020304 00 00",
            "SOURCE x ON",
            "SOURCE POS",
            "INTERVAL POS 59",
            "INTERVAL POS 604801",
            "PORT 0",
            "PORT 224",
            "CONFIRMED maybe",
            "DOWNLINK TEXT CHAN 8",
            "UPLINK 1 00",
            "TELEMETRY",
            "nothing",
            "\u{f1}",
        ] {
            let before = engine.config.clone();
            assert!(!run(&mut engine, line).1, "{line}");
            assert!(engine.config == before, "{line}");
            assert_eq!(engine.asked, None, "{line}");
        }
    }

    #[test]
    fn a_second_key_is_told_apart_from_the_same_one() {
        let mut engine = Engine::new();
        let same = std::format!("{OTAA} 000102030405060708090a0b0c0d0e0f");
        assert!(run(&mut engine, &same).1);
        let other = std::format!("{OTAA} ff0102030405060708090a0b0c0d0e0f");
        assert!(run(&mut engine, &other).0.contains("1.0.x"));
    }

    #[test]
    fn an_uplink_by_hand() {
        let mut engine = Engine::new();
        run(&mut engine, "ON");
        for (text, bytes) in [
            ("txt:hola tu", &b"hola tu"[..]),
            ("0aFF", &[0x0A, 0xFF]),
            ("b64:-_8=", &[0xFB, 0xFF]),
        ] {
            let reply = run(&mut engine, &std::format!("UPLINK 5 {text}")).0;
            assert_eq!(reply, "OM JW: uplink queued.");
            let payload = bytes.iter().copied().collect();
            assert_eq!(engine.asked, Some(Job::Manual(5, payload)));
        }
    }

    #[test]
    fn the_status_shows_no_key() {
        let mut engine = Engine::new();
        run(&mut engine, "REGION EU868");
        run(&mut engine, OTAA);
        run(&mut engine, "SOURCE POS ON");
        run(&mut engine, "INTERVAL POS 3600");
        assert_eq!(
            run(&mut engine, "").0,
            "OM JW:OFF EU868 OTAA idle dev=0708\n\
             DEV/0s POS/3600s ENV/0s PWR/0s RADIO/0s src=8\n\
             last=OK p0 0B 0s ago next=0s radio=free\n\
             dl=OFF ch0 duty=1 adr=1 conf=0 ups=0"
        );
    }

    #[test]
    fn the_longest_status_fits() {
        let mut engine = Engine::new();
        run(&mut engine, "REGION EU868");
        run(&mut engine, OTAA);
        run(&mut engine, "ON");
        engine.config.intervals = [604_800; 5];
        engine.config.sources = 31;
        engine.last_uplink = Some(1);
        engine.uplinks = u32::MAX;
        engine.config.downlink = DownlinkMode::Store;
        engine.last_port = 223;
        engine.session = Some(oximesh_lorawan::Session::new(
            oximesh_lorawan::Region::Eu868,
            1,
            [0; 16],
            [0; 16],
        ));
        assert!(run(&mut engine, "STATUS").0.ends_with("DR3"));
    }
}
