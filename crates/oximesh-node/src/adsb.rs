// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus `SETADSB`: the LR2021 as an ADS-B receiver on 1090 MHz, with the
//! aircraft frames to the phone over the raw tunnel (JRAW type 3).
//!
//! A mode, RAM only, as `SETFLRC`: on until `SETADSB OFF`, gone after a
//! reboot. While it is on the radio listens on 1090 MHz only, so the node
//! hears nothing on the mesh and sends nothing at all; `SETADSB OFF` puts
//! back the mesh link as it was, LoRa, FSK or FLRC, because ADS-B never touches
//! their settings.
//!
//! The chip checks each frame's parity and hands over its 11 data bytes;
//! the node puts the 3 parity bytes back, so the phone gets whole 14-byte
//! Mode S frames, and the phone decodes them. Frames go out in batches:
//!
//! ```text
//! JRAW type 3, one chunk, up to 14 entries of 17 bytes:
//!   0..1   ms since the batch's first frame (u16, little-endian)
//!   2      RSSI in dBm (i8)
//!   3..16  the frame, 14 bytes
//! ```
//!
//! A batch goes out when it is full or a second after its first frame.

use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use critical_section::Mutex;
use oximesh_radio::{LinkConfig, Modulation, PacketConfig, Preamble, RxInfo, SyncWord};

/// The ADS-B carrier.
pub const FREQUENCY_HZ: u32 = 1_090_000_000;
/// Data bytes the chip hands over; it keeps the 3 parity bytes.
pub const DATA_LEN: usize = 11;
/// A whole Mode S extended squitter.
pub const FRAME_LEN: usize = DATA_LEN + 3;
/// Bytes per batch entry: offset, RSSI, frame.
pub const ENTRY_LEN: usize = 2 + 1 + FRAME_LEN;
/// Entries per batch: as many as fit one JRAW chunk.
pub const BATCH_ENTRIES: usize = crate::raw_tunnel::CHUNK_SIZE / ENTRY_LEN;
/// A batch goes out this long after its first frame at the latest.
pub const BATCH_MS: u32 = 1_000;
/// `SETADSB ON`/`OFF` take effect this long after the reply.
const APPLY_DELAY_MS: u32 = 5_000;

/// Built with the feature: without it ADS-B is never on and the rest of
/// this module drops out of the image.
const BUILT: bool = cfg!(feature = "adsb");

static SUPPORTED: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(false);
/// A `SETADSB` waiting for its time: when (ms), and on or off.
static STAGED: Mutex<Cell<Option<(u32, bool)>>> = Mutex::new(Cell::new(None));
/// Frames heard and frames that failed the chip's parity check, since on.
static FRAMES: AtomicU32 = AtomicU32::new(0);
static BAD: AtomicU32 = AtomicU32::new(0);
/// When [`tick`] last ran (ms).
static LAST_TICK: AtomicU32 = AtomicU32::new(0);

/// The radio task found a radio with an ADS-B receiver.
pub fn set_supported(supported: bool) {
    SUPPORTED.store(BUILT && supported, Ordering::Relaxed);
}

/// Whether this node can receive ADS-B (an LR2021, with the feature).
pub fn supported() -> bool {
    SUPPORTED.load(Ordering::Relaxed)
}

/// Whether the radio is on ADS-B right now.
pub fn active() -> bool {
    BUILT && ON.load(Ordering::Relaxed)
}

/// On or off as last asked, staged or not: what `SETADSB` reports.
pub fn wanted() -> bool {
    critical_section::with(|cs| STAGED.borrow(cs).get()).map_or_else(active, |(_, on)| on)
}

/// Frames heard and frames with a failed parity check since ADS-B went on.
pub fn counts() -> (u32, u32) {
    (FRAMES.load(Ordering::Relaxed), BAD.load(Ordering::Relaxed))
}

/// Turns ADS-B on or off 5 s from now, after the command's reply has gone
/// out on the old link.
pub fn stage(on: bool) {
    let due = crate::state::now_ms().wrapping_add(APPLY_DELAY_MS).max(1);
    critical_section::with(|cs| STAGED.borrow(cs).set(Some((due, on))));
}

/// Applies a staged `SETADSB` whose time has come, and reloads the radio
/// link. Called from the radio loop's tick.
pub fn apply_staged(now: u32) {
    let due = critical_section::with(|cs| {
        let staged = STAGED.borrow(cs);
        match staged.get() {
            Some((at, on)) if (now.wrapping_sub(at) as i32) >= 0 => {
                staged.set(None);
                Some(on)
            }
            _ => None,
        }
    });
    let Some(on) = due else {
        return;
    };
    if on == active() {
        return;
    }
    if on {
        FRAMES.store(0, Ordering::Relaxed);
        BAD.store(0, Ordering::Relaxed);
    } else {
        flush();
    }
    ON.store(BUILT && on, Ordering::Relaxed);
    crate::state::log(format_args!(
        "radio: {}",
        if on {
            "ADS-B receive on 1090 MHz, mesh paused"
        } else {
            "ADS-B off, back to the mesh link"
        }
    ));
    let _ = crate::state::RADIO_COMMANDS.try_send(crate::state::RadioCommand::ReloadLink);
}

/// The receive-only link on 1090 MHz.
pub const fn link() -> LinkConfig {
    LinkConfig {
        frequency_hz: FREQUENCY_HZ,
        modulation: Modulation::Adsb,
        sync_word: SyncWord::None,
        preamble: Preamble::Bits(16),
        packet: PacketConfig {
            explicit_header: true,
            crc: true,
            invert_iq: false,
            fixed_length: Some(DATA_LEN as u16),
            ldro: None,
            tx_coding: None,
        },
    }
}

/// A frame the radio heard on the ADS-B link.
pub fn is_adsb(info: &RxInfo) -> bool {
    BUILT && info.frequency_hz == FREQUENCY_HZ
}

/// The Mode S parity of `data`: CRC-24 with the generator 0x1FFF409, the
/// one the chip checked. For an extended squitter it is the frame's last 3
/// bytes.
pub fn parity(data: &[u8]) -> [u8; 3] {
    let mut crc = 0u32;
    for &byte in data {
        crc ^= u32::from(byte) << 16;
        for _ in 0..8 {
            crc <<= 1;
            if crc & 0x100_0000 != 0 {
                crc ^= 0x1FF_F409;
            }
        }
    }
    let [_, a, b, c] = crc.to_be_bytes();
    [a, b, c]
}

/// The frames waiting for the phone.
struct Batch {
    bytes: heapless::Vec<u8, { BATCH_ENTRIES * ENTRY_LEN }>,
    first_ms: u32,
}

static BATCH: Mutex<RefCell<Batch>> = Mutex::new(RefCell::new(Batch {
    bytes: heapless::Vec::new(),
    first_ms: 0,
}));

impl Batch {
    /// Adds a frame; true when the batch is now full.
    fn push(&mut self, data: &[u8; DATA_LEN], rssi_dbm: i16, now_ms: u32) -> bool {
        if self.bytes.is_empty() {
            self.first_ms = now_ms;
        }
        let offset = now_ms.wrapping_sub(self.first_ms).min(u32::from(u16::MAX)) as u16;
        let rssi = rssi_dbm.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8;
        let _ = self.bytes.extend_from_slice(&offset.to_le_bytes());
        let _ = self.bytes.push(rssi as u8);
        let _ = self.bytes.extend_from_slice(data);
        let _ = self.bytes.extend_from_slice(&parity(data));
        self.bytes.is_full()
    }
}

/// A frame off the air: counted, and into the batch for the phone.
pub fn received(data: &[u8], rssi_dbm: i16, now_ms: u32) {
    let Ok(data) = <&[u8; DATA_LEN]>::try_from(data) else {
        crate::state::log(format_args!("adsb: dropping a {}-byte frame", data.len()));
        return;
    };
    FRAMES.fetch_add(1, Ordering::Relaxed);
    let full = critical_section::with(|cs| BATCH.borrow_ref_mut(cs).push(data, rssi_dbm, now_ms));
    if full {
        flush();
    }
}

/// A frame whose parity check failed on the chip.
pub fn bad_frame() {
    BAD.fetch_add(1, Ordering::Relaxed);
}

/// Sends the batch on its way once it is a second old.
pub fn tick(now_ms: u32) {
    LAST_TICK.store(now_ms, Ordering::Relaxed);
    let due = critical_section::with(|cs| {
        let batch = BATCH.borrow_ref(cs);
        !batch.bytes.is_empty() && now_ms.wrapping_sub(batch.first_ms) >= BATCH_MS
    });
    if due {
        flush();
    }
}

/// How long the radio loop may sleep, at most `cap`: until the batch is a
/// second old, and never more than a second after the last [`tick`]. Both
/// are fixed points in time, so frames arriving faster than that can't
/// keep pushing the tick (with a staged `SETADSB OFF`) away.
pub fn wake_in_ms(now_ms: u32, cap: u64) -> u64 {
    if !active() {
        return cap;
    }
    let tick_due = LAST_TICK.load(Ordering::Relaxed).wrapping_add(BATCH_MS);
    let due = critical_section::with(|cs| {
        let batch = BATCH.borrow_ref(cs);
        if batch.bytes.is_empty() {
            return tick_due;
        }
        let batch_due = batch.first_ms.wrapping_add(BATCH_MS);
        // The earlier of the two, on the wrapping clock
        if (batch_due.wrapping_sub(tick_due) as i32) < 0 {
            batch_due
        } else {
            tick_due
        }
    });
    let left = (due.wrapping_sub(now_ms) as i32).max(1) as u64;
    left.min(cap)
}

/// The batch to the phone (JRAW type 3), and a fresh one started.
fn flush() {
    let batch = critical_section::with(|cs| core::mem::take(&mut BATCH.borrow_ref_mut(cs).bytes));
    if !batch.is_empty() {
        crate::raw_tunnel::forward(
            crate::raw_tunnel::Kind::Adsb,
            &batch,
            crate::rx_meta::RxMeta::default(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_matches_a_real_squitter() {
        // 8D4840D6202CC371C32CE0576098: KLM1023's identification, the
        // example of "The 1090 Megahertz Riddle"
        let frame = [
            0x8D, 0x48, 0x40, 0xD6, 0x20, 0x2C, 0xC3, 0x71, 0xC3, 0x2C, 0xE0, 0x57, 0x60, 0x98,
        ];
        assert_eq!(parity(&frame[..DATA_LEN]), [0x57, 0x60, 0x98]);
        // The whole frame divides to 0
        assert_eq!(parity(&frame), [0, 0, 0]);
    }

    #[test]
    fn a_batch_holds_fourteen_entries_of_seventeen_bytes() {
        assert_eq!(ENTRY_LEN, 17);
        assert_eq!(BATCH_ENTRIES, 14);
        let data = [
            0x8D, 0x48, 0x40, 0xD6, 0x20, 0x2C, 0xC3, 0x71, 0xC3, 0x2C, 0xE0,
        ];
        let mut batch = Batch {
            bytes: heapless::Vec::new(),
            first_ms: 0,
        };
        assert!(!batch.push(&data, -71, 5_000));
        assert!(!batch.push(&data, -300, 5_300));
        assert_eq!(&batch.bytes[..3], &[0, 0, (-71i8) as u8]);
        assert_eq!(
            &batch.bytes[3..17],
            &[0x8D, 0x48, 0x40, 0xD6, 0x20, 0x2C, 0xC3, 0x71, 0xC3, 0x2C, 0xE0, 0x57, 0x60, 0x98]
        );
        // 300 ms later, little-endian; the RSSI held to an i8
        assert_eq!(&batch.bytes[17..20], &[0x2C, 0x01, 0x80]);
        for _ in 2..13 {
            assert!(!batch.push(&data, -71, 5_400));
        }
        assert!(batch.push(&data, -71, 5_400));
        assert_eq!(batch.bytes.len(), 238);
    }

    #[test]
    fn the_link_is_receive_only_on_1090() {
        let link = link();
        assert_eq!(link.frequency_hz, 1_090_000_000);
        assert_eq!(link.modulation, Modulation::Adsb);
    }
}
