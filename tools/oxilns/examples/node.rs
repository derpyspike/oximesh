// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Plays a packet forwarder with one node behind it, to try the server
//! without a radio: `node <server> <JoinEUI> <DevEUI> <AppKey> <uplinks>`.

use std::error::Error;
use std::net::UdpSocket;
use std::time::Duration;
use std::{env, thread};

use base64::{engine::general_purpose::STANDARD, Engine};
use oximesh_lorawan::{join_accept, join_request, Credentials, Region};
use serde_json::{json, Value};

fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let bytes: Option<Vec<u8>> = (0..text.len() / 2)
        .map(|at| u8::from_str_radix(text.get(2 * at..2 * at + 2)?, 16).ok())
        .collect();
    bytes?.try_into().ok()
}

/// Hands over a frame and waits a second for an answer.
fn exchange(socket: &UdpSocket, sf: u8, frame: &[u8]) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
    let body = json!({"rxpk": [{
        "tmst": 1_000_000, "freq": 916.6, "stat": 1, "modu": "LORA", "datr": format!("SF{sf}BW125"),
        "codr": "4/5", "rssi": -61, "lsnr": 8.5, "size": frame.len(), "data": STANDARD.encode(frame),
    }]});
    let mut packet = vec![2, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    packet.extend(body.to_string().bytes());
    socket.send(&packet)?;
    let mut buffer = [0; 4096];
    while let Ok(len) = socket.recv(&mut buffer) {
        if len > 4 && buffer[3] == 3 {
            let body: Value = serde_json::from_slice(&buffer[4..len])?;
            println!("answer: {} {}", body["txpk"]["freq"], body["txpk"]["datr"]);
            let data = body["txpk"]["data"].as_str().unwrap_or_default();
            return Ok(Some(STANDARD.decode(data)?));
        }
    }
    Ok(None)
}

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let [server, join_eui, dev_eui, app_key, uplinks] = &arguments[..] else {
        return Err("node <server> <JoinEUI> <DevEUI> <AppKey> <uplinks>".into());
    };
    let credentials = Credentials {
        join_eui: hex(join_eui).ok_or("JoinEUI")?,
        dev_eui: hex(dev_eui).ok_or("DevEUI")?,
        app_key: hex(app_key).ok_or("AppKey")?,
    };
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.connect(server)?;
    socket.set_read_timeout(Some(Duration::from_secs(1)))?;
    // Where to send answers to.
    socket.send(&[2, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0])?;
    let request = join_request(&credentials, 1);
    let accept = exchange(&socket, 7, &request)?.ok_or("nobody answered the join")?;
    let (mut session, _) =
        join_accept(&credentials, Region::Esp915, 1, &accept).ok_or("a bad answer to the join")?;
    println!("joined");
    for turn in 0..uplinks.parse::<u8>()? {
        let payload = [
            1,
            0x88,
            0x06,
            0x2A,
            0xC8,
            0xFF,
            0x6F,
            0x52,
            0x00,
            0xFD,
            0xE8,
            2,
            0x78,
            90 - turn,
            2,
            0x74,
            0x01,
            0x88,
            3,
            0x67,
            0x00,
            0xD7 + turn,
            3,
            0x68,
            111,
            3,
            0x73,
            0x25,
            0x7A,
        ];
        let sf = 12 - session.data_rate();
        let frame = session.uplink(2, &payload, false, true);
        if let Some(answer) = exchange(&socket, sf, &frame)? {
            let heard = session.downlink(&answer, 8).ok_or("a bad answer")?;
            println!(
                "port {:?} {:?}, now rate {} and {} dBm",
                heard.port,
                String::from_utf8_lossy(&heard.payload),
                session.data_rate(),
                session.power_dbm(true)
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
