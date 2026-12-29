// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Semtech's UDP protocol, spoken by the packet forwarder of the gateway.

use std::io;
use std::net::{SocketAddr, UdpSocket};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

use crate::server::{Heard, Transmit};

pub enum Packet {
    Heard(Vec<Heard>),
    /// The forwarder's own report.
    Status {
        temperature: Option<f64>,
    },
    /// It could not send: why.
    Refused(String),
    Nothing,
}

pub struct Gateway {
    socket: UdpSocket,
    /// Where it asked for frames from.
    listens_at: Option<SocketAddr>,
}

impl Gateway {
    pub fn bind(address: &str) -> io::Result<Self> {
        Ok(Self {
            socket: UdpSocket::bind(address)?,
            listens_at: None,
        })
    }

    /// Waits for the next packet and answers it.
    pub fn receive(&mut self) -> io::Result<Packet> {
        let mut buffer = [0; 65_536];
        let (len, from) = self.socket.recv_from(&mut buffer)?;
        let &[version, token_a, token_b, kind, ref rest @ ..] = &buffer[..len] else {
            return Ok(Packet::Nothing);
        };
        // Behind the gateway's own number.
        let body = || serde_json::from_slice(rest.get(8..)?).ok();
        Ok(match kind {
            0 => {
                self.socket.send_to(&[version, token_a, token_b, 1], from)?;
                body().map_or(Packet::Nothing, |body| read(&body))
            }
            2 => {
                self.listens_at = Some(from);
                self.socket.send_to(&[version, token_a, token_b, 4], from)?;
                Packet::Nothing
            }
            5 => {
                let body: Value = body().unwrap_or_default();
                match body["txpk_ack"]["error"].as_str() {
                    None | Some("NONE") => Packet::Nothing,
                    Some(error) => Packet::Refused(error.to_owned()),
                }
            }
            _ => Packet::Nothing,
        })
    }

    pub fn send(&self, transmit: &Transmit, power_dbm: i8) -> io::Result<()> {
        let to = self
            .listens_at
            .ok_or_else(|| io::Error::other("the packet forwarder is not connected"))?;
        let body = json!({"txpk": {
            "imme": false,
            "tmst": transmit.clock,
            "freq": f64::from(transmit.hz) / 1e6,
            "rfch": 0,
            "powe": power_dbm,
            "modu": "LORA",
            "datr": format!("SF{}BW125", transmit.sf),
            "codr": "4/5",
            "ipol": true,
            "ncrc": true,
            "size": transmit.frame.len(),
            "data": STANDARD.encode(&transmit.frame),
        }});
        let mut packet = vec![2, 0, 0, 3];
        packet.extend(body.to_string().bytes());
        self.socket.send_to(&packet, to).map(|_| ())
    }
}

fn read(body: &Value) -> Packet {
    if let Some(frames) = body["rxpk"].as_array() {
        return Packet::Heard(frames.iter().filter_map(frame).collect());
    }
    if body["stat"].is_object() {
        let temperature = body["stat"]["temp"].as_f64();
        return Packet::Status { temperature };
    }
    Packet::Nothing
}

/// One frame with a good CRC and 125 kHz.
fn frame(rxpk: &Value) -> Option<Heard> {
    if rxpk["stat"].as_i64() != Some(1) || rxpk["modu"].as_str() != Some("LORA") {
        return None;
    }
    let (sf, bandwidth) = rxpk["datr"]
        .as_str()?
        .strip_prefix("SF")?
        .split_once("BW")?;
    let sf = sf.parse().ok().filter(|sf| (7..=12).contains(sf))?;
    if bandwidth != "125" {
        return None;
    }
    Some(Heard {
        clock: rxpk["tmst"].as_u64()? as u32,
        hz: (rxpk["freq"].as_f64()? * 1e6).round() as u32,
        sf,
        rssi: rxpk["rssi"].as_f64()?,
        snr: rxpk["lsnr"].as_f64()?,
        frame: STANDARD.decode(rxpk["data"].as_str()?).ok()?,
    })
}
