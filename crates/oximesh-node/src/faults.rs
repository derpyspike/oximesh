// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! What is broken, for whoever connects: each subsystem reports its state
//! here instead of taking the firmware down, and Nexus `FAULTS` (and the
//! boot log) read it back. A subsystem that never reports is `Ok`.

use core::cell::RefCell;
use core::fmt::Write as _;

use critical_section::Mutex;
use heapless::String;

/// A part of the firmware that can fail on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subsystem {
    /// The preference filesystem.
    Storage,
    /// The LoRa radio.
    Radio,
    /// Bluetooth.
    Ble,
    /// The GNSS receiver.
    Gps,
    /// The screen.
    Display,
    /// The boot itself (safe mode, a hang in the previous boot).
    Boot,
    /// Writing settings to flash (a save that failed).
    Saves,
}

impl Subsystem {
    /// Every subsystem, in report order.
    pub const ALL: [Subsystem; 7] = [
        Subsystem::Boot,
        Subsystem::Storage,
        Subsystem::Saves,
        Subsystem::Radio,
        Subsystem::Ble,
        Subsystem::Gps,
        Subsystem::Display,
    ];

    /// The name `FAULTS` prints.
    pub const fn name(self) -> &'static str {
        match self {
            Subsystem::Storage => "Storage",
            Subsystem::Radio => "Radio",
            Subsystem::Ble => "BLE",
            Subsystem::Gps => "GPS",
            Subsystem::Display => "Display",
            Subsystem::Boot => "Boot",
            Subsystem::Saves => "Saves",
        }
    }

    const fn index(self) -> usize {
        match self {
            Subsystem::Boot => 0,
            Subsystem::Storage => 1,
            Subsystem::Radio => 2,
            Subsystem::Ble => 3,
            Subsystem::Gps => 4,
            Subsystem::Display => 5,
            Subsystem::Saves => 6,
        }
    }
}

/// How a subsystem is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// Working (or never reported).
    Ok,
    /// Running in a reduced way, e.g. storage on RAM defaults.
    Degraded,
    /// Not working; the rest of the firmware carries on without it.
    Failed,
}

impl Health {
    /// The word `FAULTS` prints.
    pub const fn name(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Degraded => "DEGRADED",
            Health::Failed => "FAILED",
        }
    }
}

/// The longest note kept per subsystem.
pub const NOTE_LEN: usize = 64;

/// One subsystem's state and its last note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// Which part.
    pub subsystem: Subsystem,
    /// How it is doing.
    pub health: Health,
    /// Why, in a few words (cut at [`NOTE_LEN`]).
    pub note: String<NOTE_LEN>,
}

type Table = [(Health, String<NOTE_LEN>); 7];

static FAULTS: Mutex<RefCell<Table>> =
    Mutex::new(RefCell::new([const { (Health::Ok, String::new()) }; 7]));

/// A phone session started: replay every active fault to it.
static REPLAY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Records `subsystem`'s state with a note (`format_args!`), replacing the
/// previous one, and logs it.
pub fn report(subsystem: Subsystem, health: Health, note: core::fmt::Arguments<'_>) {
    let mut text = Truncating(String::new());
    let _ = text.write_fmt(note);
    let text = text.0;
    crate::state::log(format_args!(
        "fault: {} {} {}",
        subsystem.name(),
        health.name(),
        text.as_str()
    ));
    if crate::state::phone_streaming() {
        send_line(subsystem, health, text.as_str());
        send_message(subsystem, health, text.as_str());
    }
    critical_section::with(|cs| {
        FAULTS.borrow(cs).borrow_mut()[subsystem.index()] = (health, text);
    });
}

/// Sends one fault to the phones' debug log (as the crash report), split
/// into the 60-character pieces a log record carries.
fn send_line(subsystem: Subsystem, health: Health, note: &str) {
    let mut head = String::<24>::new();
    let _ = write!(head, "fault: {} {}", subsystem.name(), health.name());
    crate::state::queue_log(head.as_str());
    let mut start = 0;
    while start < note.len() {
        let mut end = (start + 60).min(note.len());
        while !note.is_char_boundary(end) {
            end -= 1;
        }
        crate::state::queue_log(&note[start..end]);
        start = end;
    }
}

impl Subsystem {
    /// Its faults also come as a chat message (Jenny, 2026-12-01: critical
    /// ones only, what keeps the node from working as a node). GPS and the
    /// screen stay in the debug log.
    pub const fn is_critical(self) -> bool {
        matches!(
            self,
            Subsystem::Boot
                | Subsystem::Storage
                | Subsystem::Saves
                | Subsystem::Radio
                | Subsystem::Ble
        )
    }
}

/// The chat line for a critical fault, or for one that cleared.
fn message_text(subsystem: Subsystem, health: Health, note: &str) -> String<160> {
    let mut text = String::new();
    let _ = if health == Health::Ok {
        write!(text, "OM FAULT: {} ok again", subsystem.name())
    } else {
        write!(
            text,
            "OM FAULT: {} {}: {note}",
            subsystem.name(),
            health.name()
        )
    };
    text
}

/// Shows a critical fault in the phone's chat, where it cannot be missed:
/// a text message from this node on the first Nexus channel (else the
/// primary), for the phone only, never sent over the air. Sent whenever
/// the debug-log lines are, so no more often.
fn send_message(subsystem: Subsystem, health: Health, note: &str) {
    use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};
    if !subsystem.is_critical() {
        return;
    }
    let text = message_text(subsystem, health, note);
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    let Ok(payload) = heapless::Vec::from_slice(text.as_bytes()) else {
        return;
    };
    data.set_payload(payload);
    let our_num = crate::state::our_num();
    let mut packet = MeshPacket::default();
    packet
        .set_from(our_num)
        .set_to(u32::MAX)
        .set_channel(crate::nexus::first_nexus_channel().unwrap_or(0))
        .set_id(crate::state::next_packet_id())
        .set_hop_limit(0)
        .set_hop_start(0)
        .set_want_ack(false);
    packet.payload_variant = Some(MeshPacket_::PayloadVariant::Decoded(data));
    crate::state::queue_phone_packet(packet);
}

/// Asks [`report_task`] to send every active fault (a phone just finished
/// its config handshake).
pub fn request_replay() {
    REPLAY.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Sends active faults to a phone that connects, spaced out like the crash
/// report so the app keeps every line.
#[embassy_executor::task]
pub async fn report_task() {
    use embassy_time::{Duration, Timer};
    loop {
        Timer::after(Duration::from_secs(1)).await;
        if !REPLAY.swap(false, core::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        for fault in active() {
            send_line(fault.subsystem, fault.health, fault.note.as_str());
            send_message(fault.subsystem, fault.health, fault.note.as_str());
            Timer::after(Duration::from_millis(200)).await;
        }
    }
}

/// Keeps what fits, cutting at a character boundary, instead of failing the
/// whole write as `heapless::String` does.
struct Truncating(String<NOTE_LEN>);

impl core::fmt::Write for Truncating {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for ch in text.chars() {
            if self.0.push(ch).is_err() {
                break;
            }
        }
        Ok(())
    }
}

/// Marks `subsystem` working again.
pub fn clear(subsystem: Subsystem) {
    let was = critical_section::with(|cs| {
        core::mem::replace(
            &mut FAULTS.borrow(cs).borrow_mut()[subsystem.index()],
            (Health::Ok, String::new()),
        )
        .0
    });
    if was != Health::Ok {
        crate::state::log(format_args!("fault: {} ok", subsystem.name()));
        if crate::state::phone_streaming() {
            send_line(subsystem, Health::Ok, "");
            send_message(subsystem, Health::Ok, "");
        }
    }
}

/// `subsystem`'s current state.
pub fn health(subsystem: Subsystem) -> Health {
    critical_section::with(|cs| FAULTS.borrow(cs).borrow()[subsystem.index()].0)
}

/// Whether any subsystem is not `Ok` (`/nexus FAULTS` lists something).
pub fn any() -> bool {
    critical_section::with(|cs| {
        FAULTS
            .borrow(cs)
            .borrow()
            .iter()
            .any(|(health, _)| *health != Health::Ok)
    })
}

/// Every subsystem that is not `Ok`, in [`Subsystem::ALL`] order.
pub fn active() -> heapless::Vec<Fault, 7> {
    critical_section::with(|cs| {
        let table = FAULTS.borrow(cs).borrow();
        Subsystem::ALL
            .iter()
            .filter_map(|&subsystem| {
                let (health, note) = &table[subsystem.index()];
                (*health != Health::Ok).then(|| Fault {
                    subsystem,
                    health: *health,
                    note: note.clone(),
                })
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn critical_faults_read_plainly_in_the_chat() {
        assert_eq!(
            message_text(
                Subsystem::Storage,
                Health::Degraded,
                "AUTOFORMAT: unreadable, formatted; defaults"
            )
            .as_str(),
            "OM FAULT: Storage DEGRADED: AUTOFORMAT: unreadable, formatted; defaults"
        );
        assert_eq!(
            message_text(Subsystem::Radio, Health::Ok, "").as_str(),
            "OM FAULT: Radio ok again"
        );
        // The longest note fits whole.
        let note = "x".repeat(NOTE_LEN);
        assert!(message_text(Subsystem::Storage, Health::Degraded, &note).ends_with(&note));
        assert!(Subsystem::Radio.is_critical() && Subsystem::Saves.is_critical());
        assert!(!Subsystem::Gps.is_critical() && !Subsystem::Display.is_critical());
    }

    #[test]
    fn reports_replace_and_clear() {
        // One test owns the global table, so no other test races it.
        assert!(active().is_empty());
        report(
            Subsystem::Radio,
            Health::Failed,
            format_args!("init: {}", "Busy"),
        );
        report(
            Subsystem::Storage,
            Health::Degraded,
            format_args!("RAM defaults"),
        );
        let faults = active();
        assert_eq!(faults.len(), 2);
        // Report order, not insertion order.
        assert_eq!(faults[0].subsystem, Subsystem::Storage);
        assert_eq!(faults[1].note.as_str(), "init: Busy");
        assert_eq!(health(Subsystem::Radio), Health::Failed);

        report(Subsystem::Radio, Health::Degraded, format_args!("retrying"));
        assert_eq!(active()[1].health, Health::Degraded);

        // A long note is cut, not dropped.
        let long = std::string::String::from("x").repeat(100);
        report(Subsystem::Gps, Health::Failed, format_args!("{long}"));
        assert_eq!(active()[2].note.len(), NOTE_LEN);

        clear(Subsystem::Radio);
        clear(Subsystem::Storage);
        clear(Subsystem::Gps);
        assert!(active().is_empty());
    }
}
