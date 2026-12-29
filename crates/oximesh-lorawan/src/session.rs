// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! A joined device: its frames, counters, and what the network sets.

use heapless::Vec;

use crate::crypto::{apply, frame_mic, Direction, Key};
use crate::region::{Link, Region};

/// A frame for the air.
pub type Frame = Vec<u8, 255>;

/// The counter is saved this far ahead, so it is written only once for so
/// many uplinks. After a reboot the rest is skipped, which a network allows.
pub const UPLINKS_PER_SAVE: u32 = 64;

/// Bytes of [`Session::to_bytes`].
pub const SESSION_LEN: usize = 4 + 4 + 16 + 16 + 4 + 5 + 4 + 4 + 1 + 1 + 2 + CHANNELS * 9;

const TAG: [u8; 4] = *b"OXW1";
const CHANNELS: usize = 16;
/// Uplinks without an answer before we ask for one, and then between two
/// steps to a slower rate.
const ADR_ACK_LIMIT: u32 = 64;
const ADR_ACK_DELAY: u32 = 32;
/// The furthest a downlink counter may jump.
const MAX_GAP: u32 = 16_384;
const FCTRL_ADR: u8 = 0x80;
const FCTRL_ADR_ACK_REQ: u8 = 0x40;
const FCTRL_ACK: u8 = 0x20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Channel {
    /// 0: no such channel.
    up_hz: u32,
    down_hz: u32,
    /// Slowest data rate in the low half, fastest in the high one.
    rates: u8,
}

impl Channel {
    fn allows(&self, rate: u8) -> bool {
        self.up_hz != 0 && (self.rates & 0x0F..=self.rates >> 4).contains(&rate)
    }
}

/// A device in a network.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    region: Region,
    address: u32,
    network_key: Key,
    app_key: Key,
    /// The counter of the next uplink.
    up: u32,
    /// The counter of the last downlink.
    down: Option<u32>,
    data_rate: u8,
    power_step: u8,
    rx1_offset: u8,
    rx2_rate: u8,
    rx2_hz: u32,
    rx_delay: u8,
    /// `DutyCycleReq`: at most one part in 2^n of the time.
    duty: u8,
    /// Uplinks since the network last answered.
    unanswered: u32,
    mask: u16,
    channels: [Channel; CHANNELS],
    /// The next uplink acknowledges a confirmed downlink.
    ack: bool,
    /// Answers to MAC commands, and those sent again until a downlink shows
    /// that the network has them.
    answers: Vec<u8, 15>,
    repeated: Vec<u8, 15>,
}

/// What came in a receive window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Downlink {
    /// The application port; `None` without a payload for the application.
    pub port: Option<u8>,
    /// The payload.
    pub payload: Vec<u8, 242>,
    /// It changed something that has to be saved.
    pub settings: bool,
}

/// A frequency in steps of 100 Hz.
pub(crate) fn read_frequency(bytes: &[u8]) -> u32 {
    (u32::from(bytes[0]) | u32::from(bytes[1]) << 8 | u32::from(bytes[2]) << 16) * 100
}

impl Session {
    /// A session as the network's operator typed it in (ABP), or as a join
    /// made it.
    pub fn new(region: Region, address: u32, network_key: Key, app_key: Key) -> Self {
        let (rx2_hz, rx2_rate) = region.rx2();
        let mut session = Self {
            region,
            address,
            network_key,
            app_key,
            up: 0,
            down: None,
            data_rate: 3,
            power_step: region.first_power_step(),
            rx1_offset: 0,
            rx2_rate,
            rx2_hz,
            rx_delay: 1,
            duty: 0,
            unanswered: 0,
            mask: 0,
            channels: [Channel::default(); CHANNELS],
            ack: false,
            answers: Vec::new(),
            repeated: Vec::new(),
        };
        for (index, frequency) in region.channels().iter().enumerate() {
            session.add_channel(index, *frequency);
        }
        session
    }

    /// The device address.
    pub fn address(&self) -> u32 {
        self.address
    }

    /// Uplinks counted so far.
    pub fn uplinks(&self) -> u32 {
        self.up
    }

    /// The data rate of the next uplink.
    pub fn data_rate(&self) -> u8 {
        self.data_rate
    }

    /// Starts at the rate the join worked with.
    pub fn set_data_rate(&mut self, data_rate: u8) {
        self.data_rate = data_rate;
    }

    /// True when the higher limits hold there: only while the network controls
    /// our power (`adr`).
    pub fn is_strong(&self, frequency_hz: u32, adr: bool) -> bool {
        adr && self.region.is_strong(frequency_hz)
    }

    /// Power of the next uplink. The steps count from the highest power.
    pub fn power_dbm(&self, strong: bool) -> i8 {
        let wanted = self.region.power_dbm(true) - 2 * self.power_step as i8;
        wanted.min(self.region.power_dbm(strong))
    }

    /// We may send one part in this of the time.
    pub fn duty_cycle(&self, strong: bool) -> u32 {
        self.region.duty_cycle(strong).max(1 << self.duty)
    }

    /// Seconds from the end of an uplink to the first receive window; the
    /// second is one later.
    pub fn rx_delay_secs(&self) -> u8 {
        self.rx_delay
    }

    /// Channels in use.
    pub fn channel_count(&self) -> u32 {
        self.mask.count_ones()
    }

    /// `DLSettings` and `RxDelay` of a join accept.
    pub(crate) fn set_windows(&mut self, settings: u8, delay: u8) {
        self.rx1_offset = settings >> 4 & 7;
        self.rx2_rate = settings & 0x0F;
        self.rx_delay = (delay & 0x0F).max(1);
    }

    /// A channel for the usual rates.
    pub(crate) fn add_channel(&mut self, index: usize, frequency_hz: u32) {
        if self.region.contains(frequency_hz) {
            self.channels[index] = Channel {
                up_hz: frequency_hz,
                down_hz: frequency_hz,
                rates: 0x50,
            };
            self.mask |= 1 << index;
        }
    }

    fn defined(&self) -> u16 {
        let on = |(index, channel): (usize, &Channel)| u16::from(channel.up_hz != 0) << index;
        self.channels.iter().enumerate().map(on).sum()
    }

    /// The channel (picked by `random`) and link of the next uplink, of the
    /// frequencies that are `free`.
    pub fn tx_link(&self, random: u32, free: impl Fn(u32) -> bool) -> Option<(usize, Link)> {
        let pick = |rate: u8| {
            let usable = |index: &usize| {
                let channel = &self.channels[*index];
                self.mask & 1 << index != 0 && channel.allows(rate) && free(channel.up_hz)
            };
            let count = (0..CHANNELS).filter(usable).count();
            let nth = (random as usize).checked_rem(count)?;
            let index = (0..CHANNELS).filter(usable).nth(nth)?;
            let link = self.region.link(rate, self.channels[index].up_hz)?;
            Some((index, link))
        };
        pick(self.data_rate)
    }

    /// The first receive window after an uplink on `channel`.
    pub fn rx1_link(&self, channel: usize) -> Option<Link> {
        let rate = self.data_rate.saturating_sub(self.rx1_offset);
        self.region.link(rate, self.channels[channel].down_hz)
    }

    /// The second receive window.
    pub fn rx2_link(&self) -> Option<Link> {
        self.region.link(self.rx2_rate, self.rx2_hz)
    }

    /// The most payload the next uplink carries.
    pub fn budget(&self) -> usize {
        let answers = self.repeated.len() + self.answers.len();
        self.region.max_payload(self.data_rate) - answers.min(15)
    }

    /// The next uplink. `adr` lets the network choose rate and power.
    pub fn uplink(&mut self, port: u8, payload: &[u8], confirmed: bool, adr: bool) -> Frame {
        let mut answers = self.repeated.clone();
        // What does not fit is asked for again.
        let _ = answers.extend_from_slice(&self.answers);
        self.answers.clear();
        let mut control = answers.len() as u8;
        if adr {
            control |= FCTRL_ADR;
            self.back_off();
            if self.unanswered >= ADR_ACK_LIMIT {
                control |= FCTRL_ADR_ACK_REQ;
            }
        }
        if core::mem::take(&mut self.ack) {
            control |= FCTRL_ACK;
        }
        let mut payload: Vec<u8, 222> = payload.iter().copied().take(self.budget()).collect();
        apply(
            &self.app_key,
            Direction::Up,
            self.address,
            self.up,
            &mut payload,
        );
        let mut frame = Frame::new();
        // 255 bytes hold the largest payload with everything around it.
        let mut add = |bytes: &[u8]| {
            let _ = frame.extend_from_slice(bytes);
        };
        add(&[if confirmed { 0x80 } else { 0x40 }]);
        add(&self.address.to_le_bytes());
        add(&[control]);
        add(&(self.up as u16).to_le_bytes());
        add(&answers);
        add(&[port]);
        add(&payload);
        let mic = frame_mic(
            &self.network_key,
            Direction::Up,
            self.address,
            self.up,
            &frame,
        );
        let _ = frame.extend_from_slice(&mic);
        self.up = self.up.wrapping_add(1);
        self.unanswered = self.unanswered.saturating_add(1);
        frame
    }

    /// Nobody answers: full power first, then slower, then the channels of
    /// the start.
    fn back_off(&mut self) {
        let Some(over) = self.unanswered.checked_sub(ADR_ACK_LIMIT + ADR_ACK_DELAY) else {
            return;
        };
        if over % ADR_ACK_DELAY != 0 {
            return;
        }
        if self.power_step > 0 {
            self.power_step = 0;
        } else if self.data_rate > 0 {
            self.data_rate -= 1;
        } else {
            self.mask |= (1 << self.region.channels().len()) - 1;
        }
    }

    /// Reads a received frame; `None` when it is not a new one for us.
    /// `snr_db` goes to the network when it asks.
    pub fn downlink(&mut self, frame: &[u8], snr_db: i8) -> Option<Downlink> {
        let (body, mic) = frame.split_last_chunk::<4>()?;
        let (&[header, a, b, c, d, control, low, high], rest) = body.split_first_chunk::<8>()?;
        let confirmed = match header {
            0x60 => false,
            0xA0 => true,
            _ => return None,
        };
        if u32::from_le_bytes([a, b, c, d]) != self.address {
            return None;
        }
        let counter = self.full_counter(u16::from_le_bytes([low, high]))?;
        let expected = frame_mic(
            &self.network_key,
            Direction::Down,
            self.address,
            counter,
            body,
        );
        if expected != *mic {
            return None;
        }
        let (options, rest) = rest.split_at_checked(usize::from(control & 0x0F))?;

        self.down = Some(counter);
        self.unanswered = 0;
        self.repeated.clear();
        self.ack = confirmed;
        let mut settings = self.commands(options, snr_db);
        let mut port = None;
        let mut payload = Vec::new();
        if let Some((&sent_port, sealed)) = rest.split_first() {
            // A radio frame is never longer than the buffer.
            let _ = payload.extend_from_slice(sealed);
            let key = if sent_port == 0 {
                &self.network_key
            } else {
                &self.app_key
            };
            apply(key, Direction::Down, self.address, counter, &mut payload);
            if sent_port == 0 {
                settings |= self.commands(&payload, snr_db);
                payload.clear();
            } else {
                port = Some(sent_port);
            }
        }
        Some(Downlink {
            port,
            payload,
            settings,
        })
    }

    /// The whole counter of which a frame carries the low half.
    fn full_counter(&self, low: u16) -> Option<u32> {
        let Some(last) = self.down else {
            return Some(low.into());
        };
        let ahead = low.wrapping_sub(last as u16);
        (ahead != 0 && u32::from(ahead) <= MAX_GAP).then(|| last.wrapping_add(ahead.into()))
    }

    /// Carries out MAC commands; true when a setting changed.
    fn commands(&mut self, mut bytes: &[u8], snr_db: i8) -> bool {
        let before = self.clone();
        while let Some((&command, rest)) = bytes.split_first() {
            let len = match command {
                0x02 => 2,
                0x03 | 0x05 | 0x0A => 4,
                0x04 | 0x08 | 0x09 => 1,
                0x06 => 0,
                0x07 | 0x0D => 5,
                // Of unknown length, so what follows is lost too.
                _ => break,
            };
            let Some((arguments, next)) = rest.split_at_checked(len) else {
                break;
            };
            bytes = next;
            match (command, arguments) {
                (0x03, _) => {
                    // Requests in a row are one change.
                    let run = 1 + rest[4..]
                        .chunks_exact(5)
                        .take_while(|request| request[0] == 0x03)
                        .count();
                    let status = self.adapt(&rest[..run * 5 - 1]);
                    for _ in 0..run {
                        self.answer(&[0x03, status]);
                    }
                    bytes = &rest[run * 5 - 1..];
                }
                (0x04, &[limit]) => {
                    self.duty = limit & 0x0F;
                    self.answer(&[0x04]);
                }
                (0x05, &[choice, ref frequency @ ..]) => {
                    let frequency = read_frequency(frequency);
                    let offset = choice >> 4 & 7;
                    let rate = choice & 0x0F;
                    let status = u8::from(self.region.contains(frequency))
                        | u8::from(self.region.link(rate, 0).is_some()) << 1
                        | u8::from(offset <= 5) << 2;
                    if status == 7 {
                        self.rx1_offset = offset;
                        self.rx2_rate = rate;
                        self.rx2_hz = frequency;
                    }
                    let _ = self.repeated.extend_from_slice(&[0x05, status]);
                }
                (0x06, _) => {
                    // 255: we do not tell the battery here.
                    let margin = snr_db.clamp(-32, 31) as u8 & 0x3F;
                    self.answer(&[0x06, 255, margin]);
                }
                (0x07, &[index, ref frequency @ .., rates]) => {
                    let frequency = read_frequency(frequency);
                    let status = self.change_channel(index.into(), frequency, rates);
                    self.answer(&[0x07, status]);
                }
                (0x08, &[delay]) => {
                    self.rx_delay = (delay & 0x0F).max(1);
                    let _ = self.repeated.push(0x08);
                }
                (0x0A, &[index, ref frequency @ ..]) => {
                    let frequency = read_frequency(frequency);
                    let known = self.channels.get_mut(usize::from(index));
                    let known = known.filter(|channel| channel.up_hz != 0);
                    let good = self.region.contains(frequency);
                    let status = u8::from(good) | u8::from(known.is_some()) << 1;
                    if let (Some(channel), true) = (known, good) {
                        channel.down_hz = frequency;
                    }
                    let _ = self.repeated.extend_from_slice(&[0x0A, status]);
                }
                // Answers to what we never ask, and other regions' settings.
                _ => {}
            }
        }
        // Answers alone are nothing to save.
        let mut after = self.clone();
        after.answers = before.answers.clone();
        after.repeated = before.repeated.clone();
        after != before
    }

    fn answer(&mut self, bytes: &[u8]) {
        let _ = self.answers.extend_from_slice(bytes);
    }

    /// `LinkADRReq` requests in a row, without the first command byte.
    /// Returns the status: channels, rate and power accepted.
    fn adapt(&mut self, requests: &[u8]) -> u8 {
        let mut mask = self.mask;
        let mut mask_good = true;
        let mut choice = 0xFF;
        for request in requests.chunks(5) {
            choice = request[0];
            let wanted = u16::from_le_bytes([request[1], request[2]]);
            match request[3] >> 4 & 7 {
                0 => mask = wanted,
                6 => mask = self.defined(),
                _ => mask_good = false,
            }
        }
        mask_good &= mask != 0 && mask & !self.defined() == 0;
        // 15 keeps what is.
        let rate = match choice >> 4 {
            15 => self.data_rate,
            rate => rate,
        };
        let power = match choice & 0x0F {
            15 => self.power_step,
            power => power,
        };
        let usable = |index: usize| mask & 1 << index != 0 && self.channels[index].allows(rate);
        let rate_good = self.region.link(rate, 0).is_some() && (0..CHANNELS).any(usable);
        let power_good = power <= self.region.power_steps();
        if mask_good && rate_good && power_good {
            self.mask = mask;
            self.data_rate = rate;
            self.power_step = power;
        }
        u8::from(mask_good) | u8::from(rate_good) << 1 | u8::from(power_good) << 2
    }

    /// `NewChannelReq`: the status says frequency and rates accepted.
    fn change_channel(&mut self, index: usize, frequency_hz: u32, rates: u8) -> u8 {
        // The channels of the start stay as they are.
        if !(self.region.channels().len()..CHANNELS).contains(&index) {
            return 0;
        }
        if frequency_hz == 0 {
            self.channels[index] = Channel::default();
            self.mask &= !(1 << index);
            return 3;
        }
        let frequency_good = self.region.contains(frequency_hz);
        let rates_good = rates & 0x0F <= rates >> 4;
        if frequency_good && rates_good {
            self.channels[index] = Channel {
                up_hz: frequency_hz,
                down_hz: frequency_hz,
                rates,
            };
            self.mask |= 1 << index;
        }
        u8::from(frequency_good) | u8::from(rates_good) << 1
    }

    /// The session for a file, with the uplink counter set ahead (see
    /// [`UPLINKS_PER_SAVE`]).
    pub fn to_bytes(&self) -> [u8; SESSION_LEN] {
        let mut out = Vec::<u8, SESSION_LEN>::new();
        let mut add = |bytes: &[u8]| {
            let _ = out.extend_from_slice(bytes);
        };
        add(&TAG);
        add(&self.address.to_le_bytes());
        add(&self.network_key);
        add(&self.app_key);
        add(&self.up.wrapping_add(UPLINKS_PER_SAVE).to_le_bytes());
        add(&[self.down.is_some().into()]);
        add(&self.down.unwrap_or(0).to_le_bytes());
        add(&[
            self.data_rate,
            self.power_step,
            self.rx1_offset,
            self.rx2_rate,
        ]);
        add(&self.rx2_hz.to_le_bytes());
        add(&[self.rx_delay, self.duty]);
        add(&self.mask.to_le_bytes());
        for channel in &self.channels {
            add(&channel.up_hz.to_le_bytes());
            add(&channel.down_hz.to_le_bytes());
            add(&[channel.rates]);
        }
        let mut bytes = [0; SESSION_LEN];
        bytes[..out.len()].copy_from_slice(&out);
        bytes
    }

    /// A saved session; `None` when the bytes are not one.
    pub fn from_bytes(region: Region, bytes: &[u8]) -> Option<Self> {
        fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
            let (head, rest) = bytes.split_first_chunk::<N>()?;
            *bytes = rest;
            Some(*head)
        }
        if bytes.len() != SESSION_LEN {
            return None;
        }
        let rest = &mut &*bytes;
        if take(rest)? != TAG {
            return None;
        }
        let address = u32::from_le_bytes(take(rest)?);
        let mut session = Self::new(region, address, take(rest)?, take(rest)?);
        session.up = u32::from_le_bytes(take(rest)?);
        let [has_down] = take(rest)?;
        let down = u32::from_le_bytes(take(rest)?);
        session.down = (has_down != 0).then_some(down);
        [
            session.data_rate,
            session.power_step,
            session.rx1_offset,
            session.rx2_rate,
        ] = take(rest)?;
        session.rx2_hz = u32::from_le_bytes(take(rest)?);
        [session.rx_delay, session.duty] = take(rest)?;
        session.mask = u16::from_le_bytes(take(rest)?);
        for channel in &mut session.channels {
            channel.up_hz = u32::from_le_bytes(take(rest)?);
            channel.down_hz = u32::from_le_bytes(take(rest)?);
            [channel.rates] = take(rest)?;
        }
        Some(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETWORK_KEY: Key = 0x44024241_ed4ce9a6_8c6a8bc0_55233fd3_u128.to_be_bytes();
    const APP_KEY: Key = 0xec925802_ae430ca7_7fd3dd73_cb2cc588_u128.to_be_bytes();
    const ADDRESS: u32 = 0x49be_7df1;

    fn session() -> Session {
        Session::new(Region::Eu868, ADDRESS, NETWORK_KEY, APP_KEY)
    }

    /// A downlink as the network makes it.
    fn down(counter: u32, options: &[u8], port: Option<u8>, payload: &[u8]) -> std::vec::Vec<u8> {
        let mut frame = std::vec![0x60];
        frame.extend(ADDRESS.to_le_bytes());
        frame.push(options.len() as u8);
        frame.extend((counter as u16).to_le_bytes());
        frame.extend(options);
        if let Some(port) = port {
            let key = if port == 0 { &NETWORK_KEY } else { &APP_KEY };
            let mut payload = payload.to_vec();
            apply(key, Direction::Down, ADDRESS, counter, &mut payload);
            frame.push(port);
            frame.extend(payload);
        }
        let mic = frame_mic(&NETWORK_KEY, Direction::Down, ADDRESS, counter, &frame);
        frame.extend(mic);
        frame
    }

    /// The MAC answers in an uplink.
    fn answers(frame: &[u8]) -> &[u8] {
        &frame[8..8 + usize::from(frame[5] & 0x0F)]
    }

    #[test]
    fn an_uplink_is_the_frame_others_make() {
        // The example of the `lora-packet` project.
        let mut session = session();
        session.up = 2;
        let frame = session.uplink(1, b"test", false, false);
        assert_eq!(
            frame,
            [
                0x40, 0xF1, 0x7D, 0xBE, 0x49, 0x00, 0x02, 0x00, 0x01, 0x95, 0x43, 0x78, 0x76, 0x2B,
                0x11, 0xFF, 0x0D
            ]
        );
        assert_eq!(session.uplinks(), 3);
    }

    #[test]
    fn a_downlink_counts_once() {
        let mut session = session();
        let frame = down(5, &[], Some(10), b"hola");
        let heard = session.downlink(&frame, 0).unwrap();
        assert_eq!((heard.port, &heard.payload[..]), (Some(10), &b"hola"[..]));
        assert_eq!(session.downlink(&frame, 0), None);
        assert_eq!(session.downlink(&down(4, &[], Some(1), b"old"), 0), None);
        let mut bad = down(6, &[], Some(1), b"x");
        bad[9] ^= 1;
        assert_eq!(session.downlink(&bad, 0), None);
        // The low half of the counter goes round.
        session.down = Some(0xFFFF);
        assert!(session
            .downlink(&down(0x1_0000, &[], None, &[]), 0)
            .is_some());
        assert_eq!(session.down, Some(0x1_0000));
        for cut in 0..frame.len() {
            assert_eq!(session.downlink(&frame[..cut], 0), None);
        }
    }

    #[test]
    fn a_confirmed_downlink_is_acknowledged_once() {
        let mut session = session();
        let mut frame = down(1, &[], None, &[]);
        frame.truncate(frame.len() - 4);
        frame[0] = 0xA0;
        let mic = frame_mic(&NETWORK_KEY, Direction::Down, ADDRESS, 1, &frame);
        frame.extend(mic);
        assert!(session.downlink(&frame, 0).is_some());
        assert_eq!(session.uplink(1, b"a", false, false)[5], FCTRL_ACK);
        assert_eq!(session.uplink(1, b"a", false, false)[5], 0);
    }

    #[test]
    fn the_network_chooses_rate_power_and_channels() {
        let mut session = session();
        // DR5, power step 2, channels 0 and 2.
        let heard = session.downlink(&down(0, &[0x03, 0x52, 0b101, 0, 0x01], None, &[]), 0);
        assert!(heard.unwrap().settings);
        assert_eq!(session.data_rate(), 5);
        assert_eq!(session.power_dbm(false), 10);
        assert_eq!(answers(&session.uplink(1, b"", false, true)), [0x03, 7]);
        for random in 0..8 {
            let (index, link) = session.tx_link(random, |_| true).unwrap();
            assert!(index == 0 || index == 2);
            assert_eq!(link.spreading_factor, 7);
        }
        // A channel nobody told us about: nothing changes.
        session.downlink(&down(1, &[0x03, 0x00, 0xFF, 0, 0x01], None, &[]), 0);
        assert_eq!(session.data_rate(), 5);
        assert_eq!(answers(&session.uplink(1, b"", false, true)), [0x03, 6]);
    }

    #[test]
    fn two_rate_requests_in_a_row_get_two_answers() {
        let mut session = session();
        let options = [0x03, 0x30, 0b111, 0, 0x01, 0x03, 0x41, 0b011, 0, 0x01, 0x06];
        session.downlink(&down(0, &options, None, &[]), -5);
        assert_eq!((session.data_rate(), session.mask), (4, 0b011));
        assert_eq!(
            answers(&session.uplink(1, b"", false, true)),
            [0x03, 7, 0x03, 7, 0x06, 255, 0x3B]
        );
    }

    #[test]
    fn window_settings_are_answered_until_the_network_speaks() {
        let mut session = session();
        // RX2 on 869.525 MHz at DR3, windows after 5 s, a new channel 3.
        let frequency = &8_695_250u32.to_le_bytes()[..3];
        let channel = &8_671_000u32.to_le_bytes()[..3];
        let mut commands = std::vec![0x05, 0x13];
        commands.extend(frequency);
        commands.extend([0x08, 5, 0x07, 3]);
        commands.extend(channel);
        commands.push(0x50);
        // Too long for the header: they come as a payload on port 0.
        let heard = session.downlink(&down(0, &[], Some(0), &commands), 0);
        assert_eq!(heard.unwrap().port, None);
        assert_eq!(session.rx_delay_secs(), 5);
        assert_eq!(session.rx2_link().unwrap().spreading_factor, 9);
        assert_eq!(session.channel_count(), 4);
        let first = session.uplink(1, b"", false, true);
        assert_eq!(answers(&first), [0x05, 7, 0x08, 0x07, 3]);
        let second = session.uplink(1, b"", false, true);
        assert_eq!(answers(&second), [0x05, 7, 0x08]);
        session.downlink(&down(1, &[], None, &[]), 0);
        assert!(answers(&session.uplink(1, b"", false, true)).is_empty());
    }

    #[test]
    fn a_silent_network_makes_us_louder_and_slower() {
        let mut session = session();
        session.data_rate = 5;
        session.power_step = 3;
        for _ in 0..ADR_ACK_LIMIT {
            assert_eq!(session.uplink(1, b"", false, true)[5], FCTRL_ADR);
        }
        let asking = FCTRL_ADR | FCTRL_ADR_ACK_REQ;
        assert_eq!(session.uplink(1, b"", false, true)[5], asking);
        for _ in 0..ADR_ACK_DELAY {
            session.uplink(1, b"", false, true);
        }
        assert_eq!((session.power_step, session.data_rate), (0, 5));
        for _ in 0..ADR_ACK_DELAY {
            session.uplink(1, b"", false, true);
        }
        assert_eq!(session.data_rate, 4);
    }

    #[test]
    fn a_saved_session_skips_counters_and_repeats_none() {
        let mut session = session();
        session.uplink(1, b"a", false, true);
        session.downlink(&down(9, &[0x03, 0x52, 0b101, 0, 0x01], None, &[]), 0);
        let restored = Session::from_bytes(Region::Eu868, &session.to_bytes()).unwrap();
        assert_eq!(restored.uplinks(), 1 + UPLINKS_PER_SAVE);
        assert_eq!(restored.down, Some(9));
        assert_eq!((restored.data_rate, restored.mask), (5, 0b101));
        assert!(Session::from_bytes(Region::Eu868, &[0; SESSION_LEN]).is_none());
        assert!(Session::from_bytes(Region::Eu868, &[1; 9]).is_none());
    }

    #[test]
    fn the_payload_fits_the_rate() {
        let mut session = session();
        session.data_rate = 0;
        assert_eq!(session.budget(), 51);
        let frame = session.uplink(1, &[7; 200], false, false);
        assert_eq!(frame.len(), 51 + 13);
        session.data_rate = 5;
        let frame = session.uplink(1, &[7; 255], false, false);
        assert_eq!(frame.len(), 222 + 13);
    }

    #[test]
    fn spain_allows_more_only_under_control() {
        let mut session = Session::new(Region::Esp915, ADDRESS, NETWORK_KEY, APP_KEY);
        assert_eq!(session.channel_count(), 7);
        let limits = |session: &Session, frequency: u32, adr: bool| {
            let strong = session.is_strong(frequency, adr);
            (session.power_dbm(strong), session.duty_cycle(strong))
        };
        // 25 mW at the start, everywhere.
        assert_eq!(limits(&session, 917_400_000, true), (13, 40));
        assert_eq!(limits(&session, 916_600_000, true), (13, 100));
        // Full power: only on the four, and only while the network controls it.
        session.downlink(&down(0, &[0x03, 0x50, 0x7F, 0, 0x01], None, &[]), 0);
        for frequency in [917_400_000, 917_600_000, 918_600_000, 918_800_000] {
            assert_eq!(limits(&session, frequency, true), (27, 40));
            assert_eq!(limits(&session, frequency, false), (14, 100));
        }
        for frequency in [
            916_600_000,
            916_800_000,
            917_000_000,
            917_200_000,
            918_000_000,
        ] {
            assert_eq!(limits(&session, frequency, true), (14, 100));
        }
        // Down to 5 mW, and no further.
        session.downlink(&down(1, &[0x03, 0x5A, 0x7F, 0, 0x01], None, &[]), 0);
        assert_eq!(limits(&session, 917_400_000, true), (7, 40));
        session.uplink(1, b"", false, true);
        session.downlink(&down(2, &[0x03, 0x5B, 0x7F, 0, 0x01], None, &[]), 0);
        assert_eq!(answers(&session.uplink(1, b"", false, true)), [0x03, 3]);
    }

    #[test]
    fn spain_ends_where_the_railway_starts() {
        let mut session = Session::new(Region::Esp915, ADDRESS, NETWORK_KEY, APP_KEY);
        let mut asked = |counter: u32, index: u8, frequency: u32, rates: u8| {
            let [a, b, c, _] = frequency.to_le_bytes();
            let options = [0x07, index, a, b, c, rates];
            session.downlink(&down(counter, &options, None, &[]), 0);
            answers(&session.uplink(1, b"", false, true)).to_vec()
        };
        assert_eq!(asked(0, 7, 9_180_000, 0x50), [0x07, 3]);
        assert_eq!(asked(1, 8, 9_194_000, 0x50), [0x07, 2]);
        assert_eq!(asked(2, 6, 9_180_000, 0x50), [0x07, 0]);
        assert_eq!(session.channel_count(), 8);
        // Only channels whose share of the time is not used up.
        for random in 0..20 {
            let (_, link) = session.tx_link(random, |hz| hz > 918_500_000).unwrap();
            assert!(link.frequency_hz >= 918_600_000);
        }
        assert!(session.tx_link(0, |_| false).is_none());
    }
}
