// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `SETFSK` and `SETFLRC`: the mesh link on FSK (SX126x, LR2021) or
//! FLRC (LR2021) instead of LoRa (C++ `NexusAltModem`).
//!
//! RAM only, as in C++: on until `SETFSK OFF`, gone after a reboot. While
//! it is on, everything that goes out on the mesh link (Meshtastic,
//! OxiCore, OxiRNode) goes out on that modem, and every frame heard there
//! is sorted by its content, as on a TIER TRIPLESHARED detector. The LoRa
//! config stays as it was, parked, for `SETFSK OFF`.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use oximesh_radio::{
    FlrcBt, FlrcCodingRate, FlrcParams, LinkConfig, Modulation, PacketConfig, Preamble, RadioCaps,
    SyncWord,
};
#[cfg(feature = "gfsk")]
use oximesh_radio::{GfskParams, GfskPulseShape};

/// The sync word every Nexus alternate modem uses (C++ `nexusAltSyncWord`,
/// `2D 4B D4 93`).
pub const SYNC_WORD: u32 = 0x2D4B_D493;
/// The shortest preamble the radio is given (C++
/// `FLRC_MIN_PREAMBLE_BITS`, for FSK too).
pub const MIN_PREAMBLE_BITS: u16 = 32;
/// Slot time while an alternate modem runs (C++ `ALT_MODEM_SLOT_TIME_MSEC`):
/// no CAD, so a slot only covers the turnaround.
pub const SLOT_TIME_MS: u32 = 1;
/// Processing time in the retransmission delay (C++
/// `ALT_MODEM_PROCESSING_TIME_MSEC`).
pub const PROCESSING_TIME_MS: u32 = 1000;
/// Added to every TX delay (C++ `ALT_MODEM_MIN_TX_GAP_MSEC`).
pub const MIN_TX_GAP_MS: u32 = 10;
/// The setting as given.
#[cfg(feature = "gfsk")]
pub use oximesh_nexus::context::FskSetting;
pub use oximesh_nexus::context::{AltModem as Setting, FlrcSetting};

static SETTING: Mutex<Cell<Option<Setting>>> = Mutex::new(Cell::new(None));
#[cfg(feature = "gfsk")]
static HAS_FSK: AtomicBool = AtomicBool::new(false);
static HAS_FLRC: AtomicBool = AtomicBool::new(false);

/// The radio task found its radio: what it can do.
pub fn set_supported(caps: RadioCaps) {
    #[cfg(feature = "gfsk")]
    HAS_FSK.store(caps.gfsk, Ordering::Relaxed);
    HAS_FLRC.store(caps.flrc, Ordering::Relaxed);
}

/// Whether the radio has `setting`'s modem.
pub fn supported(setting: Setting) -> bool {
    match setting {
        #[cfg(feature = "gfsk")]
        Setting::Fsk(_) => &HAS_FSK,
        Setting::Flrc(_) => &HAS_FLRC,
    }
    .load(Ordering::Relaxed)
}

/// The setting while `SETFSK` or `SETFLRC` is on.
pub fn setting() -> Option<Setting> {
    critical_section::with(|cs| SETTING.borrow(cs).get())
}

/// Whether the mesh link runs on FSK or FLRC.
pub fn active() -> bool {
    setting().is_some()
}

/// Changes the modem. The radio follows when the link is reloaded.
fn set(setting: Option<Setting>) {
    critical_section::with(|cs| SETTING.borrow(cs).set(setting));
    // An OxiRNode host loses or gets back the radio.
    crate::rnode::recheck_standalone();
}

/// A change waiting for its time: when (ms), and what.
type Staged = Option<(u32, Option<Setting>)>;
static STAGED: Mutex<Cell<Staged>> = Mutex::new(Cell::new(None));

/// Changes the modem 5 s from now, after the command's reply has gone
/// out on the old link (C++ stages it like `pendingLoRaConfig`).
pub fn stage(setting: Option<Setting>) {
    let due = crate::state::now_ms().wrapping_add(5_000).max(1);
    critical_section::with(|cs| STAGED.borrow(cs).set(Some((due, setting))));
}

/// The setting as last given, staged or not: what the commands report, as
/// C++ changes its RAM state at once.
pub fn wanted() -> Option<Setting> {
    critical_section::with(|cs| match STAGED.borrow(cs).get() {
        Some((_, staged)) => staged,
        None => SETTING.borrow(cs).get(),
    })
}

/// Applies a staged change whose time has come, and reloads the radio
/// link. Called from the radio loop's tick.
pub fn apply_staged(now: u32) {
    let due = critical_section::with(|cs| {
        let staged = STAGED.borrow(cs);
        match staged.get() {
            Some((at, setting)) if (now.wrapping_sub(at) as i32) >= 0 => {
                staged.set(None);
                Some(setting)
            }
            _ => None,
        }
    });
    let Some(setting) = due else {
        return;
    };
    set(setting);
    crate::state::log(format_args!(
        "radio: mesh link on {}",
        match setting {
            #[cfg(feature = "gfsk")]
            Some(Setting::Fsk(_)) => "FSK",
            Some(Setting::Flrc(_)) => "FLRC",
            None => "LoRa",
        }
    ));
    let _ = crate::state::RADIO_COMMANDS.try_send(crate::state::RadioCommand::ReloadLink);
}

/// The link on `lora`'s frequency.
pub fn link(lora: &LinkConfig, setting: &Setting) -> LinkConfig {
    let (modulation, sync_word, preamble_bits) = match setting {
        #[cfg(feature = "gfsk")]
        Setting::Fsk(fsk) => (
            Modulation::Gfsk(GfskParams {
                bitrate_bps: fsk.bitrate_bps,
                frequency_deviation_hz: fsk.deviation_hz,
                rx_bandwidth_hz: fsk.rx_bandwidth_hz,
                pulse_shape: GfskPulseShape::None,
            }),
            SyncWord::Gfsk(SYNC_WORD),
            fsk.preamble_bits,
        ),
        Setting::Flrc(flrc) => (
            Modulation::Flrc(FlrcParams {
                bitrate_bps: u32::from(flrc.bitrate_kbps) * 1000,
                coding_rate: match flrc.cr {
                    2 => FlrcCodingRate::Half,
                    3 => FlrcCodingRate::ThreeQuarter,
                    _ => FlrcCodingRate::One,
                },
                bt: match flrc.bt {
                    0 => FlrcBt::Off,
                    1 => FlrcBt::Bt0_3,
                    _ => FlrcBt::Bt0_5,
                },
            }),
            SyncWord::Flrc(SYNC_WORD),
            flrc.preamble_bits,
        ),
    };
    LinkConfig {
        frequency_hz: lora.frequency_hz,
        modulation,
        sync_word,
        preamble: Preamble::Bits(preamble_bits.max(MIN_PREAMBLE_BITS)),
        packet: PacketConfig {
            explicit_header: true,
            crc: true,
            invert_iq: false,
            fixed_length: None,
            ldro: None,
            tx_coding: None,
        },
    }
}

/// Whether `link` runs on FSK or FLRC.
pub fn is_alt(link: &LinkConfig) -> bool {
    matches!(link.modulation, Modulation::Gfsk(_) | Modulation::Flrc(_))
}

/// Whether a frame with this sync word came in on FSK or FLRC.
pub fn is_alt_word(word: SyncWord) -> bool {
    matches!(word, SyncWord::Gfsk(_) | SyncWord::Flrc(_))
}

/// The largest packet `link` carries: a whole frame on FSK, a frame without
/// its header byte on FLRC (the driver's `flrc_frames`).
pub fn max_packet(link: &LinkConfig) -> usize {
    match link.modulation {
        Modulation::Flrc(_) => oximesh_radio::MAX_FRAME - 1,
        _ => 255,
    }
}

/// Approximate sensitivity on `frequency_hz` from the datasheets (C++
/// `altSensitivityDbm`).
#[cfg_attr(not(feature = "gfsk"), allow(unused_variables))]
pub fn sensitivity_dbm(setting: &Setting, frequency_hz: u32) -> i32 {
    match setting {
        #[cfg(feature = "gfsk")]
        Setting::Fsk(fsk) if frequency_hz >= 2_400_000_000 => match fsk.bitrate_bps {
            2_000_000.. => -85,
            1_000_000.. => -89,
            500_000.. => -92,
            _ => -95,
        },
        #[cfg(feature = "gfsk")]
        Setting::Fsk(fsk) => match fsk.bitrate_bps {
            250_000.. => -99,
            150_000.. => -103,
            50_000.. => -108,
            10_000.. => -114,
            _ => -118,
        },
        Setting::Flrc(flrc) => {
            let base = match flrc.bitrate_kbps {
                1300.. => -99,
                1000.. => -100,
                520.. => -104,
                _ => -106,
            };
            base + match flrc.cr {
                3 => 2,
                4 => 3,
                _ => 0,
            }
        }
    }
}

/// Whether the channel counts as busy: the instant RSSI 10 dB over the
/// larger of the sensitivity and the noise floor (C++ `isChannelActive`'s
/// alternate-modem sniff, which replaces LoRa CAD).
pub fn busy(setting: &Setting, frequency_hz: u32, rssi_dbm: i32, noise_floor_dbm: i32) -> bool {
    rssi_dbm > sensitivity_dbm(setting, frequency_hz).max(noise_floor_dbm) + 10
}

/// FSK and FLRC have no SNR; relays still weigh their delay by one, taken from the
/// RSSI (C++ `altPseudoSnr`: -120..-50 dBm onto -10..+10 dB), in 0.25 dB.
pub fn pseudo_snr_q4(rssi_dbm: i16) -> i16 {
    let snr = (f32::from(rssi_dbm) + 120.0) * (20.0 / 70.0) - 10.0;
    let snr = snr.clamp(-10.0, 10.0);
    let q4 = snr * 4.0;
    // Round half away from zero without `f32::round`, which `core` lacks.
    (if q4 < 0.0 { q4 - 0.5 } else { q4 + 0.5 }) as i16
}

/// Time on air of a packet of `len` bytes, rounded up to 1 ms.
pub fn packet_time_ms(len: usize, link: &LinkConfig) -> u32 {
    let preamble = match link.preamble {
        Preamble::Bits(bits) => u32::from(bits),
        Preamble::LoraSymbols(_) => u32::from(MIN_PREAMBLE_BITS),
    };
    let len = len as u32;
    let (bits, bitrate_bps) = match link.modulation {
        // Sync word, length byte (RadioLib and so C++ leave it out), CRC.
        #[cfg(feature = "gfsk")]
        Modulation::Gfsk(params) => (preamble + 32 + 8 + len * 8 + 16, params.bitrate_bps),
        // One frame with its header byte (C++ `flrcPacketTimeMsec` for a
        // whole packet).
        Modulation::Flrc(params) => {
            let (num, den, tail) = match params.coding_rate {
                FlrcCodingRate::Half => (1, 2, 6),
                FlrcCodingRate::ThreeQuarter => (3, 4, 6),
                FlrcCodingRate::One => (1, 1, 0),
            };
            let raw = (len + 1 + 2) * 8 + tail;
            (
                preamble + 21 + 32 + 16 + raw * den / num,
                params.bitrate_bps,
            )
        }
        _ => return 1,
    };
    (bits * 1000).div_ceil(bitrate_bps.max(1)).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_radio::LoRaParams;

    fn setting(bitrate_kbps: u16, cr: u8) -> Setting {
        Setting::Flrc(flrc(bitrate_kbps, cr))
    }

    fn flrc(bitrate_kbps: u16, cr: u8) -> FlrcSetting {
        FlrcSetting {
            bitrate_kbps,
            cr,
            bt: 2,
            preamble_bits: 16,
        }
    }

    #[cfg(feature = "gfsk")]
    fn fsk(bitrate_bps: u32) -> Setting {
        Setting::Fsk(FskSetting {
            bitrate_bps,
            deviation_hz: 25_000,
            rx_bandwidth_hz: 117_300,
            preamble_bits: 16,
        })
    }

    fn lora() -> LinkConfig {
        LinkConfig::lora(
            869_525_000,
            LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 125_000,
                coding_rate: 5,
            },
            0x24B4,
            16,
        )
    }

    #[test]
    fn checks_follow_cpp_for_the_lr2021() {
        assert!(flrc(650, 3).valid());
        assert!(flrc(2600, 4).valid());
        assert!(!flrc(1000, 3).valid());
        assert!(!flrc(650, 5).valid());
        assert!(!FlrcSetting {
            bt: 3,
            ..flrc(650, 3)
        }
        .valid());
        assert!(!FlrcSetting {
            preamble_bits: 36,
            ..flrc(650, 3)
        }
        .valid());
        assert!(!FlrcSetting {
            preamble_bits: 18,
            ..flrc(650, 3)
        }
        .valid());
    }

    #[test]
    fn the_link_keeps_the_frequency_and_pads_the_preamble() {
        let link = link(&lora(), &setting(650, 3));
        assert_eq!(link.frequency_hz, 869_525_000);
        assert_eq!(link.sync_word, SyncWord::Flrc(0x2D4B_D493));
        assert_eq!(link.preamble, Preamble::Bits(32));
        assert!(is_alt(&link));
        assert!(!is_alt(&lora()));
    }

    #[test]
    fn sensitivity_and_busy_follow_cpp() {
        assert_eq!(sensitivity_dbm(&setting(260, 2), 869_525_000), -106);
        assert_eq!(sensitivity_dbm(&setting(650, 3), 869_525_000), -102);
        assert_eq!(sensitivity_dbm(&setting(1040, 4), 869_525_000), -97);
        assert_eq!(sensitivity_dbm(&setting(2600, 2), 869_525_000), -99);
        // -102 + 10 over a quieter floor
        assert!(!busy(&setting(650, 3), 869_525_000, -92, -115));
        assert!(busy(&setting(650, 3), 869_525_000, -91, -115));
        // a louder floor wins
        assert!(!busy(&setting(650, 3), 869_525_000, -81, -91));
    }

    #[cfg(feature = "gfsk")]
    #[test]
    fn fsk_links_follow_cpp() {
        let link = super::link(&lora(), &fsk(50_000));
        assert_eq!(link.frequency_hz, 869_525_000);
        assert_eq!(link.sync_word, SyncWord::Gfsk(0x2D4B_D493));
        assert_eq!(link.preamble, Preamble::Bits(32));
        assert!(is_alt(&link) && is_alt_word(link.sync_word));
        assert_eq!(max_packet(&link), 255);
        assert_eq!(sensitivity_dbm(&fsk(50_000), 869_525_000), -108);
        assert_eq!(sensitivity_dbm(&fsk(300_000), 869_525_000), -99);
        assert_eq!(sensitivity_dbm(&fsk(50_000), 2_450_000_000), -95);
        // FSK 50 kbps, 255 bytes: (32 + 32 + 8 + 2040 + 16) / 50 = 42.6 ms
        let slow = super::link(&lora(), &fsk(50_000));
        assert_eq!(packet_time_ms(255, &slow), 43);
        assert_eq!(packet_time_ms(10, &slow), 4);
    }

    #[test]
    fn pseudo_snr_maps_rssi_like_cpp() {
        assert_eq!(pseudo_snr_q4(-120), -40);
        assert_eq!(pseudo_snr_q4(-130), -40);
        assert_eq!(pseudo_snr_q4(-85), 0);
        assert_eq!(pseudo_snr_q4(-50), 40);
        assert_eq!(pseudo_snr_q4(-20), 40);
        // -100: (20 * 20 / 70 - 10) = -4.29 dB
        assert_eq!(pseudo_snr_q4(-100), -17);
    }

    #[test]
    fn airtime_follows_cpp() {
        // 650 kbps, CR 3/4, 32-bit preamble, 50 bytes: one frame of 51:
        // (101 + (53 * 8 + 6) * 4 / 3) * 1000 / 650 = 1036 us -> 2 ms
        let link = link(&lora(), &setting(650, 3));
        assert_eq!(packet_time_ms(50, &link), 2);
        // 254 bytes: one frame of 255:
        // (101 + (257 * 8 + 6) * 4 / 3) * 1000 / 650 = 4384 us -> 5 ms
        assert_eq!(packet_time_ms(254, &link), 5);
        // 255 bytes: one frame of 256:
        // (101 + (258 * 8 + 6) * 4 / 3) * 1000 / 650 = 4401 us -> 5 ms
        assert_eq!(packet_time_ms(255, &link), 5);
        // uncoded 2600 kbps, 10 bytes: (101 + 13 * 8) * 1000 / 2600 = 78 us -> 1
        assert_eq!(
            packet_time_ms(10, &super::link(&lora(), &setting(2600, 4))),
            1
        );
        // LoRa
        assert_eq!(packet_time_ms(10, &lora()), 1);
    }

    /// The largest packet, 510 bytes, in one 511-byte frame (`long-frames`
    /// builds): the send listen window's frame.
    #[cfg(feature = "long-frames")]
    #[test]
    fn the_largest_frame_is_one_frame() {
        let fast = super::link(&lora(), &setting(1300, 2));
        // (101 + (513 * 8 + 6) * 2) * 1000 / 1300 = 6400 us -> 7 ms
        assert_eq!(packet_time_ms(max_packet(&fast), &fast), 7);
        // 2600 kbps uncoded: (101 + 513 * 8) * 1000 / 2600 = 1617 us -> 2 ms
        let fastest = super::link(&lora(), &setting(2600, 4));
        assert_eq!(packet_time_ms(max_packet(&fastest), &fastest), 2);
    }
}
