//! Nexus `SETFLRC`: the mesh link on the LR2021's FLRC modem instead of
//! LoRa (C++ `NexusAltModem` mode 2 and `LR20x0Interface`'s FLRC path).
//!
//! RAM only, as in C++: on until `SETFLRC OFF`, gone after a reboot. While
//! it is on, everything that goes out on the mesh link (Meshtastic,
//! OxiCore, OxiRNode) goes out on FLRC, and every frame heard there is
//! sorted by its content, as on a TIER TRIPLESHARED detector. The LoRa
//! config stays as it was, parked, for `SETFLRC OFF`.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use oximesh_radio::{
    FlrcBt, FlrcCodingRate, FlrcParams, LinkConfig, Modulation, PacketConfig, Preamble, SyncWord,
};

/// The sync word every Nexus alternate modem uses (C++ `nexusAltSyncWord`,
/// `2D 4B D4 93`).
pub const SYNC_WORD: u32 = 0x2D4B_D493;
/// The shortest preamble the radio is given (C++ `FLRC_MIN_PREAMBLE_BITS`).
pub const MIN_PREAMBLE_BITS: u16 = 32;
/// Slot time while an alternate modem runs (C++ `ALT_MODEM_SLOT_TIME_MSEC`):
/// no CAD, so a slot only covers the turnaround.
pub const SLOT_TIME_MS: u32 = 1;
/// Processing time in the retransmission delay (C++
/// `ALT_MODEM_PROCESSING_TIME_MSEC`).
pub const PROCESSING_TIME_MS: u32 = 1000;
/// Added to every TX delay (C++ `ALT_MODEM_MIN_TX_GAP_MSEC`).
pub const MIN_TX_GAP_MS: u32 = 10;
/// Pause between the fragments of one packet (C++ `FRAG_GAP_MSEC`).
const FRAGMENT_GAP_MS: u32 = 10;
/// Largest FLRC frame, as the driver's `flrc_frames::MAX_FRAME` (C++ sends
/// 127, the SX1280's limit).
pub const MAX_FRAME: usize = 255;

/// `SETFLRC <br> <cr> [bt] [pre]` as given.
pub use oximesh_nexus::context::FlrcSetting as Setting;

static SETTING: Mutex<Cell<Option<Setting>>> = Mutex::new(Cell::new(None));
static SUPPORTED: AtomicBool = AtomicBool::new(false);

/// The radio task found a radio with FLRC.
pub fn set_supported(supported: bool) {
    SUPPORTED.store(supported, Ordering::Relaxed);
}

/// Whether the radio has FLRC (an LR2021).
pub fn supported() -> bool {
    SUPPORTED.load(Ordering::Relaxed)
}

/// The FLRC setting while `SETFLRC` is on.
pub fn setting() -> Option<Setting> {
    critical_section::with(|cs| SETTING.borrow(cs).get())
}

/// Whether the mesh link runs on FLRC.
pub fn active() -> bool {
    setting().is_some()
}

/// Turns FLRC on or off. The radio follows when the link is reloaded.
fn set(setting: Option<Setting>) {
    critical_section::with(|cs| SETTING.borrow(cs).set(setting));
    // An OxiRNode host loses or gets back the radio.
    crate::rnode::recheck_standalone();
}

/// A `SETFLRC` waiting for its time: when (ms), and what.
type Staged = Option<(u32, Option<Setting>)>;
static STAGED: Mutex<Cell<Staged>> = Mutex::new(Cell::new(None));

/// Turns FLRC on or off 5 s from now, after the command's reply has gone
/// out on the old link (C++ stages it like `pendingLoRaConfig`).
pub fn stage(setting: Option<Setting>) {
    let due = crate::state::now_ms().wrapping_add(5_000).max(1);
    critical_section::with(|cs| STAGED.borrow(cs).set(Some((due, setting))));
}

/// The setting as last given, staged or not: what `SETFLRC` reports, as
/// C++ changes its RAM state at once.
pub fn wanted() -> Option<Setting> {
    critical_section::with(|cs| match STAGED.borrow(cs).get() {
        Some((_, staged)) => staged,
        None => SETTING.borrow(cs).get(),
    })
}

/// Applies a staged `SETFLRC` whose time has come, and reloads the radio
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
        if setting.is_some() { "FLRC" } else { "LoRa" }
    ));
    let _ = crate::state::RADIO_COMMANDS.try_send(crate::state::RadioCommand::ReloadLink);
}

/// The FLRC link on `lora`'s frequency.
pub fn link(lora: &LinkConfig, setting: &Setting) -> LinkConfig {
    LinkConfig {
        frequency_hz: lora.frequency_hz,
        modulation: Modulation::Flrc(FlrcParams {
            bitrate_bps: u32::from(setting.bitrate_kbps) * 1000,
            coding_rate: match setting.cr {
                2 => FlrcCodingRate::Half,
                3 => FlrcCodingRate::ThreeQuarter,
                _ => FlrcCodingRate::One,
            },
            bt: match setting.bt {
                0 => FlrcBt::Off,
                1 => FlrcBt::Bt0_3,
                _ => FlrcBt::Bt0_5,
            },
        }),
        sync_word: SyncWord::Flrc(SYNC_WORD),
        preamble: Preamble::Bits(setting.preamble_bits.max(MIN_PREAMBLE_BITS)),
        packet: PacketConfig {
            explicit_header: true,
            crc: true,
            invert_iq: false,
            fixed_length: None,
            ldro: None,
        },
    }
}

/// The setting a link carries, if it is an FLRC one.
fn of_link(link: &LinkConfig) -> Option<Setting> {
    let Modulation::Flrc(params) = link.modulation else {
        return None;
    };
    Some(Setting {
        bitrate_kbps: (params.bitrate_bps / 1000) as u16,
        cr: match params.coding_rate {
            FlrcCodingRate::Half => 2,
            FlrcCodingRate::ThreeQuarter => 3,
            FlrcCodingRate::One => 4,
        },
        bt: match params.bt {
            FlrcBt::Off => 0,
            FlrcBt::Bt0_3 => 1,
            FlrcBt::Bt0_5 => 2,
        },
        preamble_bits: match link.preamble {
            Preamble::Bits(bits) => bits,
            Preamble::LoraSymbols(_) => MIN_PREAMBLE_BITS,
        },
    })
}

/// Whether `link` runs on FLRC.
pub fn is_flrc(link: &LinkConfig) -> bool {
    matches!(link.modulation, Modulation::Flrc(_))
}

/// Approximate LR2021 FLRC sensitivity from the datasheet (C++
/// `altSensitivityDbm`).
pub fn sensitivity_dbm(setting: &Setting) -> i32 {
    let base = match setting.bitrate_kbps {
        1300.. => -99,
        1000.. => -100,
        520.. => -104,
        _ => -106,
    };
    base + match setting.cr {
        3 => 2,
        4 => 3,
        _ => 0,
    }
}

/// Whether the channel counts as busy: the instant RSSI 10 dB over the
/// larger of the sensitivity and the noise floor (C++ `isChannelActive`'s
/// alternate-modem sniff, which replaces LoRa CAD).
pub fn busy(setting: &Setting, rssi_dbm: i32, noise_floor_dbm: i32) -> bool {
    rssi_dbm > sensitivity_dbm(setting).max(noise_floor_dbm) + 10
}

/// FLRC has no SNR; relays still weigh their delay by one, taken from the
/// RSSI (C++ `altPseudoSnr`: -120..-50 dBm onto -10..+10 dB), in 0.25 dB.
pub fn pseudo_snr_q4(rssi_dbm: i16) -> i16 {
    let snr = (f32::from(rssi_dbm) + 120.0) * (20.0 / 70.0) - 10.0;
    let snr = snr.clamp(-10.0, 10.0);
    let q4 = snr * 4.0;
    // Round half away from zero without `f32::round`, which `core` lacks.
    (if q4 < 0.0 { q4 - 0.5 } else { q4 + 0.5 }) as i16
}

/// FLRC time on air for a packet of `len` bytes: each fragment with its
/// header byte, plus the gaps between them (C++ `flrcPacketTimeMsec`).
pub fn packet_time_ms(len: usize, link: &LinkConfig) -> u32 {
    let Some(setting) = of_link(link) else {
        return 1;
    };
    let (num, den) = match setting.cr {
        2 => (1, 2),
        3 => (3, 4),
        _ => (1, 1),
    };
    let len = len as u32;
    let count = len.div_ceil(MAX_FRAME as u32 - 1).max(1);
    let per = len.div_ceil(count);
    let preamble = u32::from(setting.preamble_bits.max(MIN_PREAMBLE_BITS));
    let mut us = 0;
    for index in 0..count {
        let fragment = per.min(len.saturating_sub(index * per)) + 1;
        let uncoded = preamble + 21 + 32 + 16;
        let raw = (fragment + 2) * 8 + if num == den { 0 } else { 6 };
        us += (uncoded + raw * den / num) * 1000 / u32::from(setting.bitrate_kbps.max(1));
    }
    us += (count - 1) * FRAGMENT_GAP_MS * 1000;
    us.div_ceil(1000).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oximesh_radio::LoRaParams;

    fn setting(bitrate_kbps: u16, cr: u8) -> Setting {
        Setting {
            bitrate_kbps,
            cr,
            bt: 2,
            preamble_bits: 16,
        }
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
        assert!(setting(650, 3).valid());
        assert!(setting(2600, 4).valid());
        assert!(!setting(1000, 3).valid());
        assert!(!setting(650, 5).valid());
        assert!(!Setting {
            bt: 3,
            ..setting(650, 3)
        }
        .valid());
        assert!(!Setting {
            preamble_bits: 36,
            ..setting(650, 3)
        }
        .valid());
        assert!(!Setting {
            preamble_bits: 18,
            ..setting(650, 3)
        }
        .valid());
    }

    #[test]
    fn the_link_keeps_the_frequency_and_pads_the_preamble() {
        let link = link(&lora(), &setting(650, 3));
        assert_eq!(link.frequency_hz, 869_525_000);
        assert_eq!(link.sync_word, SyncWord::Flrc(0x2D4B_D493));
        assert_eq!(link.preamble, Preamble::Bits(32));
        assert_eq!(
            of_link(&link),
            Some(setting(650, 3)).map(|s| Setting {
                preamble_bits: 32,
                ..s
            })
        );
        assert!(is_flrc(&link));
        assert!(!is_flrc(&lora()));
    }

    #[test]
    fn sensitivity_and_busy_follow_cpp() {
        assert_eq!(sensitivity_dbm(&setting(260, 2)), -106);
        assert_eq!(sensitivity_dbm(&setting(650, 3)), -102);
        assert_eq!(sensitivity_dbm(&setting(1040, 4)), -97);
        assert_eq!(sensitivity_dbm(&setting(2600, 2)), -99);
        // -102 + 10 over a quieter floor
        assert!(!busy(&setting(650, 3), -92, -115));
        assert!(busy(&setting(650, 3), -91, -115));
        // a louder floor wins
        assert!(!busy(&setting(650, 3), -81, -91));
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
        // 650 kbps, CR 3/4, 32-bit preamble, 50 bytes: one fragment of 51:
        // (101 + (53 * 8 + 6) * 4 / 3) * 1000 / 650 = 1036 us -> 2 ms
        let link = link(&lora(), &setting(650, 3));
        assert_eq!(packet_time_ms(50, &link), 2);
        // 254 bytes: one frame of 255:
        // (101 + (257 * 8 + 6) * 4 / 3) * 1000 / 650 = 4384 us -> 5 ms
        assert_eq!(packet_time_ms(254, &link), 5);
        // 255 bytes: fragments of 128 and 127 plus a 10 ms gap
        // (101 + (131 * 8 + 6) * 4 / 3) * 1000 / 650 = 2316 us,
        // (101 + (130 * 8 + 6) * 4 / 3) * 1000 / 650 = 2300 us
        assert_eq!(
            packet_time_ms(255, &link),
            (2316 + 2300 + 10_000_u32).div_ceil(1000)
        );
        // uncoded 2600 kbps, 10 bytes: (101 + 13 * 8) * 1000 / 2600 = 78 us -> 1
        assert_eq!(
            packet_time_ms(10, &super::link(&lora(), &setting(2600, 4))),
            1
        );
        // not FLRC
        assert_eq!(packet_time_ms(10, &lora()), 1);
        // The send listen window's frame: 254 bytes at 1300 kbps, CR 1/2:
        // (101 + (257 * 8 + 6) * 2) * 1000 / 1300 = 3250 us -> 4 ms
        let fast = super::link(&lora(), &setting(1300, 2));
        assert_eq!(packet_time_ms(MAX_FRAME - 1, &fast), 4);
    }
}
