// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The network's side of LoRaWAN 1.0: reads what a device sends and writes
//! what it understands.

use aes::cipher::{BlockDecrypt, KeyInit};
use aes::Aes128;
use heapless::Vec;

use crate::crypto::{apply, encrypt, frame_mic, mic, Direction, Key};
use crate::Frame;

/// How far the counter of an uplink may be ahead of the last one.
const MAX_GAP: u16 = 16_384;

/// A device that wants to join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JoinRequest {
    /// JoinEUI as it is printed.
    pub join_eui: [u8; 8],
    /// DevEUI as it is printed.
    pub dev_eui: [u8; 8],
    /// Never the same twice.
    pub nonce: u16,
}

impl JoinRequest {
    /// Reads a join request. Nothing is proven before [`Self::is_signed`].
    pub fn read(frame: &[u8]) -> Option<Self> {
        let frame: &[u8; 23] = frame.try_into().ok()?;
        let [0x00, rest @ ..] = frame else {
            return None;
        };
        let eui = |bytes: &[u8]| {
            let mut eui = [0; 8];
            eui.copy_from_slice(bytes);
            eui.reverse();
            eui
        };
        Some(Self {
            join_eui: eui(&rest[..8]),
            dev_eui: eui(&rest[8..16]),
            nonce: u16::from_le_bytes([rest[16], rest[17]]),
        })
    }

    /// True when the device that sent `frame` has `app_key`.
    pub fn is_signed(frame: &[u8], app_key: &Key) -> bool {
        frame
            .split_last_chunk::<4>()
            .is_some_and(|(body, sent)| mic(app_key, &[body]) == *sent)
    }

    /// The answer, and the session it starts. The device keeps the channels
    /// of its region, answers after one second and listens at rate 0.
    pub fn accept(&self, app_key: &Key, join_nonce: [u8; 3], address: u32) -> ([u8; 17], Keys) {
        const HEADER: u8 = 0x20;
        let mut body = [0; 16];
        body[..3].copy_from_slice(&join_nonce);
        // 3..6: network 0, for experiments.
        body[6..10].copy_from_slice(&address.to_le_bytes());
        body[11] = 1;
        let derive = |kind: u8| {
            let mut block = [0; 16];
            block[0] = kind;
            block[1..7].copy_from_slice(&body[..6]);
            block[7..9].copy_from_slice(&self.nonce.to_le_bytes());
            encrypt(app_key, block)
        };
        let keys = Keys {
            address,
            network: derive(1),
            app: derive(2),
        };
        let sign = mic(app_key, &[&[HEADER], &body[..12]]);
        body[12..].copy_from_slice(&sign);
        // Decrypted, so that a device only ever encrypts.
        Aes128::new(app_key.into()).decrypt_block((&mut body).into());
        let mut frame = [HEADER; 17];
        frame[1..].copy_from_slice(&body);
        (frame, keys)
    }
}

/// What both sides know after a join.
#[derive(Clone, PartialEq, Eq)]
pub struct Keys {
    /// DevAddr.
    pub address: u32,
    /// NwkSKey.
    pub network: Key,
    /// AppSKey.
    pub app: Key,
}

/// A frame of a device, checked and decrypted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uplink {
    /// The whole counter.
    pub counter: u32,
    /// The device wants an answer.
    pub confirmed: bool,
    /// The network chooses rate and power.
    pub adr: bool,
    /// Nobody answered for long.
    pub adr_ack_req: bool,
    /// MAC commands.
    pub commands: Vec<u8, 222>,
    /// 1 to 223, with its payload.
    pub port: Option<u8>,
    /// What the application sent.
    pub payload: Vec<u8, 222>,
}

/// The DevAddr a data frame claims to come from.
pub fn sender(frame: &[u8]) -> Option<u32> {
    match frame {
        [0x40 | 0x80, a, b, c, d, _, _, _, ..] if frame.len() >= 12 => {
            Some(u32::from_le_bytes([*a, *b, *c, *d]))
        }
        _ => None,
    }
}

/// A frame for a device.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reply<'a> {
    /// Answers a confirmed uplink.
    pub ack: bool,
    /// MAC commands, at most 15 bytes.
    pub commands: &'a [u8],
    /// Port and payload.
    pub message: Option<(u8, &'a [u8])>,
}

impl Keys {
    /// Reads a data frame with a counter after `last`; `None` when it is an
    /// old one or not from this device.
    pub fn uplink(&self, last: Option<u32>, frame: &[u8]) -> Option<Uplink> {
        if sender(frame)? != self.address {
            return None;
        }
        let (body, sent) = frame.split_last_chunk::<4>()?;
        let control = body[5];
        let low = u16::from_le_bytes([body[6], body[7]]);
        let counter = match last {
            None => low.into(),
            Some(last) => {
                let ahead = low.wrapping_sub(last as u16);
                if ahead == 0 || ahead > MAX_GAP {
                    return None;
                }
                last.checked_add(ahead.into())?
            }
        };
        let (address, up) = (self.address, Direction::Up);
        if frame_mic(&self.network, up, address, counter, body) != *sent {
            return None;
        }
        let (options, rest) = body[8..].split_at_checked(usize::from(control & 0x0F))?;
        let mut commands = Vec::from_slice(options).ok()?;
        let mut payload = Vec::new();
        let mut port = None;
        if let Some((&number, sealed)) = rest.split_first() {
            payload.extend_from_slice(sealed).ok()?;
            let key = if number == 0 {
                &self.network
            } else {
                &self.app
            };
            apply(key, up, address, counter, &mut payload);
            if number == 0 {
                commands = core::mem::take(&mut payload);
            } else {
                port = Some(number);
            }
        }
        Some(Uplink {
            counter,
            confirmed: body[0] == 0x80,
            adr: control & 0x80 != 0,
            adr_ack_req: control & 0x40 != 0,
            commands,
            port,
            payload,
        })
    }

    /// Writes the downlink with `counter`, which must never go out twice.
    /// `None` when it does not fit.
    pub fn downlink(&self, counter: u32, reply: Reply<'_>) -> Option<Frame> {
        if reply.commands.len() > 15 {
            return None;
        }
        let mut frame = Frame::new();
        let mut add = |bytes: &[u8]| frame.extend_from_slice(bytes).ok();
        add(&[0x60])?;
        add(&self.address.to_le_bytes())?;
        add(&[u8::from(reply.ack) << 5 | reply.commands.len() as u8])?;
        add(&(counter as u16).to_le_bytes())?;
        add(reply.commands)?;
        let (address, down) = (self.address, Direction::Down);
        if let Some((port, message)) = reply.message {
            let mut sealed = Vec::<u8, 222>::from_slice(message).ok()?;
            apply(&self.app, down, address, counter, &mut sealed);
            add(&[port])?;
            add(&sealed)?;
        }
        let sign = frame_mic(&self.network, down, address, counter, &frame);
        frame.extend_from_slice(&sign).ok()?;
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{join_accept, join_request, Credentials, Region, Session};

    const KEY: Key = *b"0123456789abcdef";

    fn joined() -> (Session, Keys) {
        let device = Credentials {
            join_eui: [1, 2, 3, 4, 5, 6, 7, 8],
            dev_eui: [9, 10, 11, 12, 13, 14, 15, 16],
            app_key: KEY,
        };
        let asked = join_request(&device, 300);
        let request = JoinRequest::read(&asked).unwrap();
        assert_eq!(request.join_eui, device.join_eui);
        assert_eq!(request.dev_eui, device.dev_eui);
        assert_eq!(request.nonce, 300);
        assert!(JoinRequest::is_signed(&asked, &KEY));
        assert!(!JoinRequest::is_signed(&asked, &[0; 16]));
        let (answer, keys) = request.accept(&KEY, [7, 0, 0], 0x0123_4567);
        let (session, nonce) = join_accept(&device, Region::Esp915, 300, &answer).unwrap();
        assert_eq!(nonce, 7);
        assert_eq!(session.address(), keys.address);
        (session, keys)
    }

    #[test]
    fn a_device_and_the_network_understand_each_other() {
        let (mut device, keys) = joined();
        let frame = device.uplink(5, b"hello", true, true);
        assert_eq!(sender(&frame), Some(keys.address));
        let up = keys.uplink(None, &frame).unwrap();
        assert_eq!((up.counter, up.port), (0, Some(5)));
        assert_eq!(up.payload, b"hello");
        assert!(up.confirmed && up.adr && !up.adr_ack_req);
        // The same again is an old one.
        assert_eq!(keys.uplink(Some(0), &frame), None);

        let reply = Reply {
            ack: true,
            commands: &[0x03, 0x57, 0x7F, 0x00, 0x01],
            message: Some((10, b"hi")),
        };
        let frame = keys.downlink(0, reply).unwrap();
        let down = device.downlink(&frame, 5).unwrap();
        assert_eq!((down.port, &down.payload[..]), (Some(10), &b"hi"[..]));
        // Rate 5 was new to the device, and it says yes to all of it.
        assert_eq!(device.data_rate(), 5);
        let up = keys.uplink(Some(0), &device.uplink(5, b"", false, true));
        assert_eq!(up.unwrap().commands, [0x03, 0x07]);
    }

    #[test]
    fn changed_and_short_frames_are_refused() {
        let (mut device, keys) = joined();
        let frame = device.uplink(5, b"hello", false, false);
        for index in 0..frame.len() {
            let mut changed = frame.clone();
            changed[index] ^= 1;
            assert_eq!(keys.uplink(None, &changed), None, "byte {index}");
            assert_eq!(keys.uplink(None, &frame[..index]), None);
            assert_eq!(JoinRequest::read(&frame[..index]), None);
        }
    }

    #[test]
    fn the_counter_goes_on_after_its_low_half_ends() {
        let (_, keys) = joined();
        let mut device = Session::new(Region::Esp915, keys.address, keys.network, keys.app);
        let mut last = None;
        for _ in 0..0x1_0003_u32 {
            let frame = device.uplink(1, b"", false, false);
            last = Some(keys.uplink(last, &frame).unwrap().counter);
        }
        assert_eq!(last, Some(0x1_0002));
    }
}
