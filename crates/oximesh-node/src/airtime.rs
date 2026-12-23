// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! LoRa airtime accounting and the regional duty-cycle gate.
//!
//! Mirrors the C++ `AirTime` windows closely enough for the radio scheduler:
//! a 60 s channel-utilisation ring in 10 s buckets and a 60 min TX ring in
//! 1 min buckets. Air time is computed from the live LoRa modulation instead
//! of being measured on the chip.

use core::cell::RefCell;

use critical_section::Mutex;
use oximesh_proto::meshtastic::Config_;
use oximesh_radio::{LinkConfig, LoRaParams, Modulation, Preamble};

/// Channel-utilisation window length in seconds.
pub const CHANNEL_WINDOW_SECS: u32 = 60;
/// Channel-utilisation bucket length in milliseconds.
const CHANNEL_BUCKET_MS: u32 = 10_000;
/// Channel-utilisation buckets.
const CHANNEL_BUCKETS: usize = (CHANNEL_WINDOW_SECS * 1000 / CHANNEL_BUCKET_MS) as usize;
/// TX-utilisation window length in minutes.
pub const TX_WINDOW_MINS: u32 = 60;
/// TX-utilisation bucket length in milliseconds.
const TX_BUCKET_MS: u32 = 60_000;
/// TX-utilisation buckets.
const TX_BUCKETS: usize = TX_WINDOW_MINS as usize;

/// C++ `PROCESSING_TIME_MSEC`: packet construction, ACK path and retry room.
pub const PROCESSING_TIME_MSEC: u32 = 4_500;
/// C++ `max_channel_util_percent`.
pub const MAX_CHANNEL_UTIL_PERCENT: f32 = 40.0;
/// C++ `polite_channel_util_percent`.
pub const POLITE_CHANNEL_UTIL_PERCENT: f32 = 25.0;

/// C++ `CHANNEL_UTILIZATION_EMA_DIVISOR`: 1/128 per 10 s bucket, a time
/// constant of about 21 minutes.
const EMA_DIVISOR: f32 = 128.0;

/// Empty is all zeros, so the static costs no flash (as `crate::slot`).
struct Airtime {
    /// The buckets below are set (false before the first call).
    started: bool,
    channel: [u32; CHANNEL_BUCKETS],
    channel_bucket: u32,
    /// C++ `channelUtilAvg`, `None` before the first bucket crossing.
    smoothed: Option<f32>,
    tx: [u32; TX_BUCKETS],
    tx_bucket: u32,
}

impl Airtime {
    const fn new() -> Self {
        Self {
            started: false,
            channel: [0; CHANNEL_BUCKETS],
            channel_bucket: 0,
            smoothed: None,
            tx: [0; TX_BUCKETS],
            tx_bucket: 0,
        }
    }

    fn advance(&mut self, now_ms: u32) {
        let channel_bucket = now_ms / CHANNEL_BUCKET_MS;
        if !self.started {
            self.channel_bucket = channel_bucket;
        } else {
            let crossed = channel_bucket.wrapping_sub(self.channel_bucket);
            let clear = crossed.min(CHANNEL_BUCKETS as u32);
            // C++ folds one reading per crossed bucket, each before that
            // bucket is cleared; time past a full window folds as idle.
            for index in 1..=clear {
                self.fold(self.channel_raw(), 1);
                let slot = (self.channel_bucket.wrapping_add(index) as usize) % CHANNEL_BUCKETS;
                self.channel[slot] = 0;
            }
            self.fold(0.0, crossed - clear);
            self.channel_bucket = channel_bucket;
        }

        let tx_bucket = now_ms / TX_BUCKET_MS;
        if !self.started {
            self.tx_bucket = tx_bucket;
        } else {
            let crossed = tx_bucket.wrapping_sub(self.tx_bucket);
            let clear = crossed.min(TX_BUCKETS as u32);
            for index in 1..=clear {
                let slot = (self.tx_bucket.wrapping_add(index) as usize) % TX_BUCKETS;
                self.tx[slot] = 0;
            }
            self.tx_bucket = tx_bucket;
        }
        self.started = true;
    }

    fn log_channel(&mut self, now_ms: u32, airtime_ms: u32) {
        self.advance(now_ms);
        let slot = (now_ms / CHANNEL_BUCKET_MS) as usize % CHANNEL_BUCKETS;
        self.channel[slot] = self.channel[slot].saturating_add(airtime_ms);
    }

    fn log_tx_at(&mut self, now_ms: u32, airtime_ms: u32) {
        self.log_channel(now_ms, airtime_ms);
        let slot = (now_ms / TX_BUCKET_MS) as usize % TX_BUCKETS;
        self.tx[slot] = self.tx[slot].saturating_add(airtime_ms);
    }

    fn channel_raw(&self) -> f32 {
        let used: u32 = self.channel.iter().sum();
        used as f32 * 100.0 / (CHANNEL_WINDOW_SECS * 1000) as f32
    }

    /// C++ `foldChannelUtil`: `steps` readings of `sample` into the EMA.
    fn fold(&mut self, sample: f32, mut steps: u32) {
        if steps == 0 {
            return;
        }
        let average = match self.smoothed {
            Some(average) => average,
            None => {
                steps -= 1;
                sample
            }
        };
        let mut base = 1.0 - 1.0 / EMA_DIVISOR;
        let mut retained = 1.0f32;
        while steps != 0 {
            if steps & 1 != 0 {
                retained *= base;
            }
            base *= base;
            steps >>= 1;
        }
        self.smoothed = Some(sample + (average - sample) * retained);
    }

    fn channel_percent(&mut self, now_ms: u32) -> f32 {
        self.advance(now_ms);
        self.channel_raw()
    }

    /// C++ `smoothedChannelUtilizationPercent`.
    fn smoothed_percent(&mut self, now_ms: u32) -> f32 {
        self.advance(now_ms);
        self.smoothed.unwrap_or_else(|| self.channel_raw())
    }

    fn tx_percent(&mut self, now_ms: u32) -> f32 {
        self.advance(now_ms);
        let used: u32 = self.tx.iter().sum();
        used as f32 * 100.0 / (TX_WINDOW_MINS * 60_000) as f32
    }
}

static AIRTIME: Mutex<RefCell<Airtime>> = Mutex::new(RefCell::new(Airtime::new()));

/// Records received airtime in the channel-utilisation window.
///
/// `sf` is the SF it was received at, 0 when unknown (C++ `logAirtimeSf`).
pub fn log_rx(airtime_ms: u32, sf: u8) {
    let now = crate::state::now_ms();
    critical_section::with(|cs| {
        AIRTIME.borrow(cs).borrow_mut().log_channel(now, airtime_ms);
        SF_AIRTIME
            .borrow(cs)
            .borrow_mut()
            .log(false, sf, airtime_ms, now / 1000);
    });
}

/// Records transmitted airtime in both windows, at `sf`.
pub fn log_tx(airtime_ms: u32, sf: u8) {
    let now = crate::state::now_ms();
    critical_section::with(|cs| {
        AIRTIME.borrow(cs).borrow_mut().log_tx_at(now, airtime_ms);
        SF_AIRTIME
            .borrow(cs)
            .borrow_mut()
            .log(true, sf, airtime_ms, now / 1000);
    });
}

/// Air time per SF (C++ `RadioLibInterface::sfAirtime`), for `CHUTIL`.
static SF_AIRTIME: Mutex<RefCell<oximesh_nexus::sf_airtime::SfAirtime>> =
    Mutex::new(RefCell::new(oximesh_nexus::sf_airtime::SfAirtime::new()));

/// Channel and TX use of one SF slot: percent of the last 60 s, of the
/// last hour.
pub fn sf_use(slot: usize) -> (f32, f32) {
    let sec = crate::state::now_ms() / 1000;
    critical_section::with(|cs| {
        let mut air = SF_AIRTIME.borrow(cs).borrow_mut();
        (air.ch_percent(slot, sec), air.tx_percent(slot, sec))
    })
}

/// Channel utilisation percentage over the last 60 s.
pub fn channel_utilization_percent() -> f32 {
    let now = crate::state::now_ms();
    critical_section::with(|cs| AIRTIME.borrow(cs).borrow_mut().channel_percent(now))
}

/// Channel utilisation behind a ~21 min average (C++
/// `smoothedChannelUtilizationPercent`), for HopScaling.
pub fn smoothed_channel_utilization_percent() -> f32 {
    let now = crate::state::now_ms();
    critical_section::with(|cs| AIRTIME.borrow(cs).borrow_mut().smoothed_percent(now))
}

/// Our TX airtime percentage over the last 60 minutes.
pub fn tx_utilization_percent() -> f32 {
    let now = crate::state::now_ms();
    critical_section::with(|cs| AIRTIME.borrow(cs).borrow_mut().tx_percent(now))
}

/// The duty cycle limit that applies to this node, in percent.
pub fn effective_duty_cycle_percent() -> f32 {
    let config = crate::state::config();
    match config.lora().map(|lora| lora.region) {
        Some(region) => duty_cycle_percent(region, crate::state::our_user().role),
        None => 100.0,
    }
}

/// C++ `getEffectiveDutyCycle()`: the region's table value, except EU_866,
/// which is 10 % for routers and 2.5 % for everyone else.
fn duty_cycle_percent(
    region: Config_::LoRaConfig_::RegionCode,
    role: Config_::DeviceConfig_::Role,
) -> f32 {
    use Config_::DeviceConfig_::Role;

    if region == Config_::LoRaConfig_::RegionCode::Eu866 {
        if role == Role::Router || role == Role::RouterLate {
            10.0
        } else {
            2.5
        }
    } else {
        oximesh_mesh::region::region_info(region).duty_cycle_percent
    }
}

/// True when channel utilisation is below the C++ gate for this priority.
pub fn channel_util_allows(polite: bool) -> bool {
    let limit = if polite {
        POLITE_CHANNEL_UTIL_PERCENT
    } else {
        MAX_CHANNEL_UTIL_PERCENT
    };
    channel_utilization_percent() < limit
}

/// True when the regional duty cycle allows another transmission.
pub fn tx_allowed() -> bool {
    let override_duty_cycle = crate::state::config()
        .lora()
        .map(|lora| lora.override_duty_cycle)
        .unwrap_or(false);
    if override_duty_cycle {
        return true;
    }
    let duty = effective_duty_cycle_percent();
    if duty >= 100.0 {
        return true;
    }
    tx_utilization_percent() <= duty
}

/// Milliseconds until [`tx_allowed`] can change its mind: the TX window
/// only drops old air time when it moves on to its next one-minute bucket.
/// A frame held for the duty cycle waits this long, not in a busy loop.
pub fn tx_allowed_again_in_ms() -> u32 {
    tx_bucket_left_ms(crate::state::now_ms())
}

fn tx_bucket_left_ms(now_ms: u32) -> u32 {
    TX_BUCKET_MS - now_ms % TX_BUCKET_MS
}

/// LoRa time-on-air for `payload_len` bytes on `link`, rounded up to 1 ms.
pub fn packet_time_ms(payload_len: usize, link: &LinkConfig) -> u32 {
    if crate::flrc::is_flrc(link) {
        return crate::flrc::packet_time_ms(payload_len, link);
    }
    let Modulation::Lora(params) = link.modulation else {
        return 1;
    };
    // CONVOLUTIONAL: RadioLib times raw 8 and 9 as 4/8 and 4/9, at or
    // above their real overhead (C++ LR20x0Band.h)
    let denominator = match (link.packet.tx_coding, crate::convolutional::raw()) {
        // TIER CR
        (Some(coding), _) => coding.airtime_denominator(),
        (None, 0) => params.coding_rate.clamp(5, 8),
        (None, raw) => raw,
    };
    lora_time_ms(payload_len, link, params, denominator)
}

/// LoRa time on air with the coding rate 4/`denominator`.
fn lora_time_ms(payload_len: usize, link: &LinkConfig, params: LoRaParams, denominator: u8) -> u32 {
    let sf = u32::from(params.spreading_factor.clamp(5, 12));
    let bw_hz = params.bandwidth_hz.max(1);
    let cr = u32::from(denominator) - 4;
    let symbol_ms = (1u32 << sf) as f32 / (bw_hz as f32 / 1000.0);
    // LDRO as the radio sets it: long symbols, and on the LR2021's 2.4 GHz
    // path SF11/12 as well (lora-phy `low_data_rate_optimize`, from RadioLib).
    let high_freq = link.frequency_hz > 1_500_000_000;
    let de = u32::from(symbol_ms > 16.0 || (high_freq && sf > 10));
    let ih = u32::from(!link.packet.explicit_header);
    let crc = u32::from(link.packet.crc);

    // RadioLib `getTimeOnAir` (SX126x/LR11x0/LR2021): SF5/6 have a 6.25
    // symbol sync and no 8 fixed header bits; SF7 and up 4.25 and 8 bits.
    // An explicit header adds 20 bits. Review ND-03.
    let (sync_symbols, fixed_bits) = if sf < 7 { (6.25, 0) } else { (4.25, 8) };
    let payload = (payload_len as i32) * 8;
    let numerator = payload - 4 * sf as i32 + fixed_bits + 20 * (1 - ih as i32) + 16 * crc as i32;
    let denominator = 4 * (sf - 2 * de);
    let symbols = if numerator <= 0 {
        0
    } else {
        ((numerator + denominator as i32 - 1) / denominator as i32) as u32 * (cr + 4)
    };

    let preamble_symbols = match link.preamble {
        Preamble::LoraSymbols(symbols) => u32::from(symbols),
        Preamble::Bits(bits) => u32::from(bits) / 8,
    };
    // RadioLib counts 8 symbols on top of the preamble for every SF.
    let total_ms = (preamble_symbols as f32 + 8.0 + sync_symbols + symbols as f32) * symbol_ms;
    ((total_ms + 0.999) as u32).max(1)
}

/// Worst-case time on air for one maximum-length LoRa frame.
///
/// The sender may use CR 4/8 and CRC, so the hold is sized for that even when
/// our current link uses a shorter coding rate.
pub fn max_rx_frame_ms(link: &LinkConfig) -> u32 {
    let mut worst = *link;
    if let Modulation::Lora(params) = &mut worst.modulation {
        params.coding_rate = 8;
    }
    worst.packet.crc = true;
    worst.packet.tx_coding = None;
    packet_time_ms(255, &worst)
}

/// Time after a preamble sighting by which a decodable frame would have shown
/// its header: the rest of the preamble, sync word/SFD, explicit header and
/// two extra symbols because detection dates from a look, not the first symbol.
pub fn preamble_header_grace_ms(link: &LinkConfig) -> u32 {
    // FLRC: a whole frame takes a few ms, so allow one.
    if crate::flrc::is_flrc(link) {
        return crate::flrc::packet_time_ms(126, link);
    }
    let Modulation::Lora(params) = link.modulation else {
        return 1;
    };
    let sf = u32::from(params.spreading_factor.clamp(5, 12));
    let bw_hz = params.bandwidth_hz.max(1);
    let symbol_ms = (1u32 << sf) as f32 / (bw_hz as f32 / 1000.0);
    let preamble_symbols = match link.preamble {
        Preamble::LoraSymbols(symbols) => f32::from(symbols),
        Preamble::Bits(bits) => f32::from(bits) / 8.0,
    };
    let grace = symbol_ms * (preamble_symbols + 14.25);
    let whole = grace as u32;
    let rounded = if grace > whole as f32 {
        whole + 1
    } else {
        whole
    };
    rounded.max(1)
}

/// The C++ `slotTimeMsec`: CAD + propagation + turnaround + MAC time.
pub fn slot_time_ms(link: &LinkConfig) -> u32 {
    if crate::flrc::is_flrc(link) {
        return crate::flrc::SLOT_TIME_MS;
    }
    let Modulation::Lora(params) = link.modulation else {
        return 1;
    };
    let sf = u32::from(params.spreading_factor.clamp(5, 12));
    let bw_hz = params.bandwidth_hz.max(1);
    let symbol_ms = (1u32 << sf) as f32 / (bw_hz as f32 / 1000.0);
    (4.5 * symbol_ms + 0.2 + 0.4 + 7.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_radio::{PacketConfig, SyncWord};

    #[test]
    fn the_duty_cycle_is_the_regions_and_only_eu866_depends_on_the_role() {
        use Config_::DeviceConfig_::Role;
        use Config_::LoRaConfig_::RegionCode;

        // EU_868 is 10 % for every role (C++ `RDEF(EU_868, ..., 10, ...)`).
        for role in [
            Role::Client,
            Role::ClientMute,
            Role::Router,
            Role::RouterLate,
        ] {
            assert_eq!(duty_cycle_percent(RegionCode::Eu868, role), 10.0);
            assert_eq!(duty_cycle_percent(RegionCode::EuN868, role), 10.0);
            assert_eq!(duty_cycle_percent(RegionCode::Eu433, role), 10.0);
            assert_eq!(duty_cycle_percent(RegionCode::Us, role), 100.0);
            assert_eq!(duty_cycle_percent(RegionCode::Unset, role), 100.0);
        }
        // EU_866: C++ `getEffectiveDutyCycle()`.
        assert_eq!(duty_cycle_percent(RegionCode::Eu866, Role::Router), 10.0);
        assert_eq!(
            duty_cycle_percent(RegionCode::Eu866, Role::RouterLate),
            10.0
        );
        assert_eq!(duty_cycle_percent(RegionCode::Eu866, Role::Client), 2.5);
        assert_eq!(duty_cycle_percent(RegionCode::Eu866, Role::ClientMute), 2.5);
        assert_eq!(
            duty_cycle_percent(RegionCode::Eu866, Role::RouterClient),
            2.5
        );
    }

    #[test]
    fn a_held_frame_waits_for_the_next_tx_bucket() {
        assert_eq!(tx_bucket_left_ms(0), 60_000);
        assert_eq!(tx_bucket_left_ms(59_999), 1);
        assert_eq!(tx_bucket_left_ms(60_000), 60_000);
        assert_eq!(tx_bucket_left_ms(125_500), 54_500);
    }

    fn link() -> LinkConfig {
        LinkConfig {
            frequency_hz: 869_525_000,
            modulation: Modulation::Lora(LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 125_000,
                coding_rate: 5,
            }),
            sync_word: SyncWord::Lora(0x2B),
            preamble: Preamble::LoraSymbols(16),
            packet: PacketConfig::lora(),
        }
    }

    #[test]
    fn smoothed_utilization_follows_cpp() {
        let mut airtime = Airtime::new();
        airtime.log_channel(0, 6_000); // 10 % of the 60 s window
                                       // Before the first bucket crossing: the raw reading.
        assert_eq!(airtime.smoothed_percent(5_000), 10.0);
        // First crossing seeds the average with that reading.
        assert_eq!(airtime.smoothed_percent(10_000), 10.0);
        // Six more crossings: five fold 10 % (the bucket holding the 6 s
        // clears at the fifth), the sixth folds 0: 10 * 127/128.
        assert_eq!(airtime.smoothed_percent(70_000), 9.921875);
        // Then 360 idle buckets (6 stepped, 354 in closed form).
        let idle = airtime.smoothed_percent(3_670_000);
        let expected = 9.921875 * (127.0f64 / 128.0).powi(360);
        assert!(
            (f64::from(idle) - expected).abs() < 1e-4,
            "{idle} vs {expected}"
        );
    }

    /// Exact values from RadioLib's formula, rounded up to whole ms (review
    /// ND-03: the 8 symbols after the preamble were missing).
    #[test]
    fn airtime_matches_radiolib() {
        fn at(sf: u8, bw: u32, len: usize) -> u32 {
            let mut link = link();
            link.modulation = Modulation::Lora(LoRaParams {
                spreading_factor: sf,
                bandwidth_hz: bw,
                coding_rate: 5,
            });
            packet_time_ms(len, &link)
        }
        // SF7/125: (16 + 8 + 4.25 + 10 x 5) x 1.024 ms = 80.128 ms
        assert_eq!(at(7, 125_000, 32), 81);
        // LongFast SF11/250: (16 + 8 + 4.25 + 6 x 5) x 8.192 ms = 477.184 ms
        assert_eq!(at(11, 250_000, 32), 478);
        // SF5/125: (16 + 8 + 6.25 + 5 x 5) x 0.256 ms = 14.144 ms
        assert_eq!(at(5, 125_000, 10), 15);
    }

    #[test]
    fn slot_time_matches_the_cpp_sx126x_formula() {
        assert_eq!(slot_time_ms(&link()), 12);
    }

    #[test]
    fn max_rx_frame_is_longer_than_the_live_packet() {
        let link = link();
        assert!(max_rx_frame_ms(&link) > packet_time_ms(32, &link));
    }

    #[test]
    fn preamble_grace_is_positive_and_shorter_than_a_max_frame() {
        let link = link();
        let grace = preamble_header_grace_ms(&link);
        assert!(grace > 0);
        assert!(grace < max_rx_frame_ms(&link));
    }

    #[test]
    fn buckets_roll_over() {
        let mut airtime = Airtime::new();
        airtime.log_tx_at(0, 600);
        assert_eq!(airtime.channel_percent(0), 1.0);
        assert!(airtime.tx_percent(0) > 0.0);
        assert_eq!(airtime.channel_percent(61_000), 0.0);
    }

    /// Review LOW-3e: SF11 at 812.5 kHz has short symbols, but on 2.4 GHz
    /// the LR2021 still turns LDRO on, which makes the frame longer.
    #[test]
    fn sf11_on_2_4_ghz_is_timed_with_ldro() {
        let mut sub_ghz = link();
        let Modulation::Lora(params) = sub_ghz.modulation else {
            unreachable!()
        };
        sub_ghz.modulation = Modulation::Lora(LoRaParams {
            spreading_factor: 11,
            bandwidth_hz: 812_500,
            ..params
        });
        let mut wide = sub_ghz;
        wide.frequency_hz = 2_425_000_000;
        assert!(packet_time_ms(100, &wide) > packet_time_ms(100, &sub_ghz));
    }

    #[test]
    fn convolutional_rates_are_timed_as_their_raw_denominator() {
        let link = link();
        let Modulation::Lora(params) = link.modulation else {
            unreachable!()
        };
        // CR8 (4/6 on air) is timed as 4/8, CR9 (4/8) as 4/9
        let mut at_4_8 = link;
        at_4_8.modulation = Modulation::Lora(LoRaParams {
            coding_rate: 8,
            ..params
        });
        assert_eq!(
            lora_time_ms(50, &link, params, 8),
            packet_time_ms(50, &at_4_8)
        );
        assert!(lora_time_ms(50, &link, params, 9) > lora_time_ms(50, &link, params, 8));
    }

    #[test]
    fn a_tier_cr_is_timed_as_itself() {
        let mut link = link();
        let Modulation::Lora(params) = link.modulation else {
            unreachable!()
        };
        for (number, denominator) in [(8, 8), (9, 5), (12, 8), (13, 8), (14, 9)] {
            link.packet.tx_coding = oximesh_radio::TxCoding::new(number);
            assert_eq!(
                packet_time_ms(50, &link),
                lora_time_ms(50, &link, params, denominator),
                "CR{number}"
            );
        }
    }
}
