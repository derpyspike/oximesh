// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `PRESETSCAN`, `PRESETSWEEP` and `FREQSCAN`: a few minutes elsewhere,
//! receive only, measuring the noise and counting the packets there by
//! protocol; then back home with the result.
//!
//! The radio loop keeps running meanwhile, so the phone, USB and `CANCEL`
//! work as always. While away the node hears nothing of its own mesh, and
//! `state::tx_enabled` is false: what would be sent goes the way it goes
//! with TX switched off. Everything is in RAM; a reboot ends it, at home.
//!
//! The receiver listens on the hybrid sync word, which takes Meshtastic's
//! and MeshCore/RNode's alike and does not tell them apart: the count goes
//! by each frame's shape ([`protocol_of`]) and is a good guess, not proof.

use alloc::boxed::Box;
use core::cell::RefCell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use oximesh_mesh::PacketHeader;
use oximesh_nexus::commands::radio::setters::sweep_preset;
use oximesh_nexus::commands::scan::SWEEP_HOME_MINUTES;
use oximesh_nexus::context::{PresetScanStart, ScanPreset};
use oximesh_policy::Protocol;
use oximesh_radio::{LinkConfig, LoRaParams, RxInfo, MESHTASTIC_LORA_SYNCWORD};

use crate::nexus::Request;
use crate::state;

/// Built in: without the commands this module drops out of the image.
const BUILT: bool = cfg!(not(feature = "no-cmd-presetscan"));

/// The radio leaves this long after the command at the earliest, and once
/// the TX queue (with the reply) is empty.
const LEAVE_MS: u32 = 5_000;
/// Leaves even with frames still queued after this long.
const LEAVE_MAX_MS: u32 = 30_000;
/// Back home this long before the result goes out.
const SETTLE_MS: u32 = 3_000;
const MINUTE_MS: u32 = 60_000;

/// The radio is away, listening.
static AWAY: AtomicBool = AtomicBool::new(false);
/// The radio is on the preset: what it hears now counts.
static ARRIVED: AtomicBool = AtomicBool::new(false);
/// The radio still has to be told to change its link.
static RELOAD: AtomicBool = AtomicBool::new(false);
static JOB: Mutex<RefCell<Option<Box<Job>>>> = Mutex::new(RefCell::new(None));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The reply is going out.
    Leaving,
    /// On the preset.
    Listening,
    /// Home again, the result goes out next.
    Settling,
    /// `PRESETSWEEP` between two presets.
    Home,
}

struct Job {
    request: Request,
    preset: ScanPreset,
    minutes: u8,
    /// `PRESETSWEEP`: how many presets there are.
    total: Option<u8>,
    /// `PRESETSWEEP`: which one this is, from 0.
    index: u8,
    phase: Phase,
    since_ms: u32,
    tally: Tally,
}

/// What was heard on one preset.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Tally {
    /// The radio did not take the preset.
    refused: bool,
    /// The latest noise reading, not counted until the next one: a packet
    /// meanwhile means the reading may have caught its start.
    waiting: Option<i16>,
    samples: u32,
    sum: i32,
    squares: u64,
    min: i16,
    max: i16,
    meshtastic: u32,
    meshcore: u32,
    rnode: u32,
    unknown: u32,
    bad: u32,
    /// The strongest frame: RSSI in dBm, SNR in quarter dB.
    best: Option<(i16, i16)>,
}

impl Tally {
    fn noise(&mut self, rssi: i16) {
        let Some(rssi) = self.waiting.replace(rssi) else {
            return;
        };
        if self.samples == 0 {
            (self.min, self.max) = (rssi, rssi);
        }
        self.min = self.min.min(rssi);
        self.max = self.max.max(rssi);
        self.samples += 1;
        self.sum += i32::from(rssi);
        self.squares += u64::from(rssi.unsigned_abs()).pow(2);
    }

    fn frame(&mut self, protocol: Protocol, rssi: i16, snr_q4: i16) {
        self.waiting = None;
        *match protocol {
            Protocol::Meshtastic => &mut self.meshtastic,
            Protocol::MeshCore => &mut self.meshcore,
            Protocol::RNode => &mut self.rnode,
            _ => &mut self.unknown,
        } += 1;
        if self.best.is_none_or(|(best, _)| rssi > best) {
            self.best = Some((rssi, snr_q4));
        }
    }

    /// The noise's average and standard deviation, in tenths of a dB.
    fn average_and_deviation(&self) -> Option<(i32, u32)> {
        let n = u64::from(self.samples);
        if n == 0 {
            return None;
        }
        let sum = u64::from(self.sum.unsigned_abs());
        let spread = (n * self.squares).saturating_sub(sum * sum);
        // At most 63 dB: 630 tenths, so counting up is quick and small.
        let variance = (100 * spread / (n * n)) as u32;
        let mut deviation = 0;
        while (deviation + 1) * (deviation + 1) <= variance {
            deviation += 1;
        }
        Some((self.sum * 10 / self.samples as i32, deviation))
    }
}

/// Starts a scan of `preset`, or a sweep over `total` of them.
pub fn start(preset: ScanPreset, minutes: u8, total: Option<u8>) -> PresetScanStart {
    let Some(request) = crate::nexus::current_request().filter(|_| BUILT) else {
        return PresetScanStart::Unsupported;
    };
    if radio_taken() {
        return PresetScanStart::RadioTaken;
    }
    let job = Box::new(Job {
        request,
        preset,
        minutes,
        total,
        index: 0,
        phase: Phase::Leaving,
        since_ms: state::now_ms(),
        tally: Tally::default(),
    });
    critical_section::with(|cs| {
        let mut slot = JOB.borrow_ref_mut(cs);
        if slot.is_some() {
            return PresetScanStart::Busy;
        }
        *slot = Some(job);
        PresetScanStart::Started
    })
}

/// Ends the scan or sweep and brings the radio home; false when none runs.
pub fn cancel() -> bool {
    let job = critical_section::with(|cs| JOB.borrow_ref_mut(cs).take());
    come_home();
    job.is_some()
}

/// ADS-B or the RNode host has the radio, or is about to.
fn radio_taken() -> bool {
    crate::adsb::active() || crate::adsb::wanted() || crate::rnode::standalone()
}

/// Whether the radio is away on a preset right now.
pub fn listening() -> bool {
    BUILT && AWAY.load(Ordering::Relaxed)
}

fn come_home() {
    ARRIVED.store(false, Ordering::Relaxed);
    if AWAY.swap(false, Ordering::Relaxed) {
        RELOAD.store(true, Ordering::Relaxed);
    }
}

/// The hybrid word needs an SX1262/SX1268 or LR2021; the other chips
/// listen on Meshtastic's.
fn hybrid() -> bool {
    let radio = state::board_info().radio;
    ["SX1262", "SX1268", "LR2021"]
        .iter()
        .any(|name| radio.eq_ignore_ascii_case(name))
}

/// The link the receiver listens on while away.
#[inline(never)]
pub fn link() -> Option<LinkConfig> {
    if !listening() {
        return None;
    }
    let preset = critical_section::with(|cs| JOB.borrow_ref(cs).as_ref().map(|job| job.preset))?;
    let khz = oximesh_hybrid::multi_sf::bw_code_to_khz(preset.bw);
    let sync_word = if hybrid() {
        crate::jencore::HYBRID_SYNC_WORD
    } else {
        MESHTASTIC_LORA_SYNCWORD
    };
    Some(
        LinkConfig::lora(
            (preset.freq_mhz * 1_000_000.0) as u32,
            LoRaParams {
                spreading_factor: preset.sf,
                bandwidth_hz: (khz * 1000.0) as u32,
                coding_rate: preset.cr,
            },
            sync_word,
            16,
        )
        .with_coding_number(preset.cr),
    )
}

fn with_tally(change: impl FnOnce(&mut Tally)) {
    if !ARRIVED.load(Ordering::Relaxed) {
        return;
    }
    critical_section::with(|cs| {
        if let Some(job) = JOB.borrow_ref_mut(cs).as_mut() {
            change(&mut job.tally);
        }
    });
}

/// An RSSI reading while no frame was arriving.
pub fn noise(rssi_dbm: i16) {
    // -128 is the chip's "no reading yet", as in `radio_stats`.
    if (-127..0).contains(&rssi_dbm) {
        with_tally(|tally| tally.noise(rssi_dbm));
    }
}

/// A frame off the air, `None` for one that failed its CRC. `ours`: it
/// decrypts on one of our channels.
pub fn received(info: Option<&RxInfo>, frame: &[u8], ours: bool) {
    let Some(info) = info else {
        with_tally(|tally| {
            tally.waiting = None;
            tally.bad += 1;
        });
        return;
    };
    let protocol = if ours {
        Protocol::Meshtastic
    } else if info.no_crc {
        Protocol::Unknown
    } else {
        protocol_of(frame)
    };
    with_tally(|tally| tally.frame(protocol, info.rssi_dbm, info.snr_q4.unwrap_or(0)));
}

/// A preamble or header: a frame is on its way.
pub fn frame_arriving() {
    with_tally(|tally| tally.waiting = None);
}

/// The radio took the preset's settings, or would not.
pub fn arrived(taken: bool) {
    if !listening() {
        return;
    }
    ARRIVED.store(true, Ordering::Relaxed);
    with_tally(|tally| tally.refused = !taken);
}

/// Whose frame this looks like. A Meshtastic broadcast is unmistakable
/// (four 0xFF bytes, which no MeshCore or RNode frame starts with); the
/// rest goes from the strictest check to the loosest.
fn protocol_of(frame: &[u8]) -> Protocol {
    let header = PacketHeader::decode(frame).ok();
    if header.is_some() && frame.starts_with(&[0xFF; 4]) {
        Protocol::Meshtastic
    } else if oximesh_meshcore::repeater::looks_like_jencore(frame, state::our_num()).is_some() {
        Protocol::MeshCore
    } else if oximesh_rnode::ota::looks_like_rnode(frame) {
        Protocol::RNode
    } else if header.is_some_and(|header| header.hop_limit.as_u8() <= header.hop_start.as_u8()) {
        Protocol::Meshtastic
    } else {
        Protocol::Unknown
    }
}

/// Moves the scan along. Called from the radio loop's tick.
#[inline(never)]
pub fn tick(now_ms: u32) {
    if !BUILT {
        return;
    }
    let job = critical_section::with(|cs| JOB.borrow_ref_mut(cs).take());
    if let Some(mut job) = job {
        if step(&mut job, now_ms) {
            critical_section::with(|cs| *JOB.borrow_ref_mut(cs) = Some(job));
        }
    }
    // Tried again next time when the queue is full.
    if RELOAD.load(Ordering::Relaxed)
        && state::RADIO_COMMANDS
            .try_send(state::RadioCommand::ReloadLink)
            .is_ok()
    {
        RELOAD.store(false, Ordering::Relaxed);
    }
}

/// One step; false when the job is over.
fn step(job: &mut Job, now_ms: u32) -> bool {
    if job.phase != Phase::Home && radio_taken() {
        come_home();
        crate::nexus::scan::answer_text(
            &job.request,
            "OM: Preset scan stopped, ADS-B or RNode has the radio.",
        );
        return false;
    }
    let elapsed = now_ms.wrapping_sub(job.since_ms);
    let next = match job.phase {
        Phase::Leaving => {
            let sent = elapsed >= LEAVE_MS && !crate::radio_task::tx_queued();
            if !sent && elapsed < LEAVE_MAX_MS {
                return true;
            }
            job.tally = Tally::default();
            AWAY.store(true, Ordering::Relaxed);
            RELOAD.store(true, Ordering::Relaxed);
            Phase::Listening
        }
        Phase::Listening => {
            if elapsed < u32::from(job.minutes) * MINUTE_MS && !job.tally.refused {
                return true;
            }
            come_home();
            Phase::Settling
        }
        Phase::Settling => {
            if elapsed < SETTLE_MS {
                return true;
            }
            let upcoming = job
                .total
                .and_then(|_| sweep_preset(state::board_info().radio, usize::from(job.index) + 1));
            let text = report(job, upcoming.as_ref(), hybrid());
            crate::nexus::scan::answer_text(&job.request, &text);
            let Some(preset) = upcoming else {
                return false;
            };
            job.preset = preset;
            job.index += 1;
            Phase::Home
        }
        Phase::Home => {
            if elapsed < u32::from(SWEEP_HOME_MINUTES) * MINUTE_MS {
                return true;
            }
            Phase::Leaving
        }
    };
    job.phase = next;
    job.since_ms = now_ms;
    true
}

/// The result, in one message (at most 199 bytes).
fn report(job: &Job, upcoming: Option<&ScanPreset>, hybrid: bool) -> heapless::String<200> {
    let (preset, tally) = (&job.preset, &job.tally);
    let mut text = heapless::String::new();
    let _ = match job.total {
        Some(total) => write!(text, "OM PSWEEP {}/{total} {}", job.index + 1, preset.name),
        None if preset.name.is_empty() => write!(text, "OM FREQSCAN"),
        None => write!(text, "OM PSCAN {}", preset.name),
    };
    let khz = (preset.freq_mhz * 1000.0 + 0.5) as u32;
    let only = if hybrid { "" } else { " (sync 2B only)" };
    let _ = write!(
        text,
        " {}m\n{}.{:03}M/{}k SF{}{only}",
        job.minutes,
        khz / 1000,
        khz % 1000,
        preset.bw,
        preset.sf
    );
    if tally.refused {
        let _ = text.push_str("\nNot possible on this radio");
    } else {
        if let Some((average, deviation)) = tally.average_and_deviation() {
            let average = average.unsigned_abs();
            let _ = write!(
                text,
                "\nNoise avg -{}.{} sd {}.{} min {} max {}",
                average / 10,
                average % 10,
                deviation / 10,
                deviation % 10,
                tally.min,
                tally.max
            );
        }
        let _ = write!(
            text,
            "\nMT {} MC {} RN {} ? {} bad {}",
            tally.meshtastic, tally.meshcore, tally.rnode, tally.unknown, tally.bad
        );
        if let Some((rssi, snr_q4)) = tally.best {
            let sign = if snr_q4 < 0 { "-" } else { "" };
            let tenths = u32::from(snr_q4.unsigned_abs()) * 10 / 4;
            let _ = write!(
                text,
                "\nBest {rssi}dBm {sign}{}.{}dB",
                tenths / 10,
                tenths % 10
            );
        }
    }
    if let Some(next) = upcoming {
        let _ = write!(text, "\nNext {} in {SWEEP_HOME_MINUTES}m", next.name);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESET: ScanPreset = ScanPreset {
        name: "NARROWPROMAX",
        sf: 12,
        bw: 1600,
        cr: 5,
        freq_mhz: 2482.0,
    };

    fn job(total: Option<u8>, minutes: u8) -> Job {
        Job {
            request: Request {
                from: 1,
                channel: 0,
                to_us: true,
                redirected_to_us: None,
                origin: oximesh_nexus::Origin::Local,
                route: crate::nexus::deferred::Route::Log,
                signature: Default::default(),
            },
            preset: PRESET,
            minutes,
            total,
            index: 0,
            phase: Phase::Leaving,
            since_ms: 0,
            tally: Tally::default(),
        }
    }

    #[test]
    fn noise_statistics_match_the_textbook() {
        let mut tally = Tally::default();
        for rssi in [-110, -112, -114, -116, -120] {
            tally.noise(rssi);
        }
        // Mean -113, variance (9+1+1+9)/4 = 5, deviation 2.236
        assert_eq!(tally.average_and_deviation(), Some((-1130, 22)));
        assert_eq!((tally.min, tally.max), (-116, -110));
        assert_eq!(Tally::default().average_and_deviation(), None);
    }

    #[test]
    fn a_reading_just_before_a_packet_is_not_noise() {
        let mut tally = Tally::default();
        tally.noise(-100);
        tally.noise(-56);
        tally.frame(Protocol::Meshtastic, -55, 40);
        tally.noise(-101);
        tally.noise(-102);
        assert_eq!((tally.samples, tally.min, tally.max), (2, -101, -100));
    }

    #[test]
    fn the_longest_report_fits_one_message() {
        let mut long = job(Some(48), 60);
        long.index = 47;
        for rssi in [-127, -1, -1] {
            long.tally.noise(rssi);
        }
        long.tally.meshtastic = 99_999;
        long.tally.meshcore = 99_999;
        long.tally.rnode = 99_999;
        long.tally.unknown = 99_999;
        long.tally.bad = 99_999;
        long.tally.best = Some((-127, -127));
        let text = report(&long, Some(&PRESET), false);
        assert!(text.len() < 200, "{} bytes: {text}", text.len());
        assert!(text.ends_with("\nNext NARROWPROMAX in 5m"), "{text}");
    }

    #[test]
    fn a_report_reads_as_promised() {
        let mut one = job(None, 5);
        one.preset = ScanPreset {
            name: "SFNARROW",
            sf: 7,
            bw: 62,
            cr: 5,
            freq_mhz: 869.618,
        };
        one.tally.noise(-112);
        one.tally.noise(-90);
        one.tally.frame(Protocol::Meshtastic, -84, 38);
        one.tally.frame(Protocol::MeshCore, -99, -10);
        one.tally.bad = 2;
        assert_eq!(
            report(&one, None, true).as_str(),
            "OM PSCAN SFNARROW 5m\n869.618M/62k SF7\n\
             Noise avg -112.0 sd 0.0 min -112 max -112\n\
             MT 1 MC 1 RN 0 ? 0 bad 2\nBest -84dBm 9.5dB"
        );
        let mut by_hand = job(None, 5);
        by_hand.preset = ScanPreset {
            name: "",
            sf: 7,
            bw: 1000,
            cr: 5,
            freq_mhz: 872.0,
        };
        assert_eq!(
            report(&by_hand, None, true).as_str(),
            "OM FREQSCAN 5m\n872.000M/1000k SF7\nMT 0 MC 0 RN 0 ? 0 bad 0"
        );
    }

    #[test]
    fn frames_are_told_apart_by_shape() {
        let mut broadcast = [0x55u8; 40];
        broadcast[..4].fill(0xFF);
        assert_eq!(protocol_of(&broadcast), Protocol::Meshtastic);
        // Reticulum: plain RNode header, flags, 3 hops.
        let mut rnode = [0xABu8; 60];
        rnode[..3].copy_from_slice(&[0xF0, 0x08, 3]);
        assert_eq!(protocol_of(&rnode), Protocol::RNode);
        // MeshCore flooded group text: channel hash, MAC, one cipher block.
        let mut core = [0x42u8; 2 + 3 + 16];
        core[..2].copy_from_slice(&[0x15, 0]);
        assert_eq!(protocol_of(&core), Protocol::MeshCore);
        assert_eq!(protocol_of(&[1, 2]), Protocol::Unknown);
    }

    /// The whole way of a sweep's first preset, by the clock.
    #[test]
    fn a_sweep_leaves_listens_returns_and_waits() {
        let mut board = state::board_info();
        board.radio = "SX1262";
        state::set_board_info(board);
        let mut sweep = job(Some(2), 1);
        assert!(step(&mut sweep, LEAVE_MS - 1));
        assert_eq!(sweep.phase, Phase::Leaving);
        assert!(step(&mut sweep, LEAVE_MAX_MS));
        assert_eq!(sweep.phase, Phase::Listening);
        assert!(listening() && !state::tx_enabled());
        let end = LEAVE_MAX_MS + MINUTE_MS;
        assert!(step(&mut sweep, end - 1));
        assert!(listening());
        assert!(step(&mut sweep, end));
        assert!(!listening());
        assert_eq!(sweep.phase, Phase::Settling);
        assert!(step(&mut sweep, end + SETTLE_MS));
        assert_eq!((sweep.phase, sweep.index), (Phase::Home, 1));
        let left = end + SETTLE_MS + 5 * MINUTE_MS;
        assert!(step(&mut sweep, left - 1));
        assert_eq!(sweep.phase, Phase::Home);
        assert!(step(&mut sweep, left));
        assert_eq!(sweep.phase, Phase::Leaving);
        RELOAD.store(false, Ordering::Relaxed);
    }
}
