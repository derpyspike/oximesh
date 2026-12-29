// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! OxiRNode in the node: the KISS host link and the radio side of
//! `oximesh_rnode`, joined here (feature `persona-rnode`).
//!
//! - The host link (`connect`, `input`, `OUTPUT`) runs in the transport's
//!   task (BLE on nRF, TCP on ESP32), so queries are answered at once even
//!   while the radio sends.
//! - Packets to send cross to the radio task on [`TX`]; it frames them
//!   ([`send`]) and puts frames it hears back together ([`Engine`]).
//!
//! The mode lives in the Nexus vault (`jen_config` byte 0, as C++):
//! OFF, BRIDGE or STANDALONE (MICRORETICULUM, C++ only, counts as OFF).

#[cfg(feature = "persona-rnode")]
use core::cell::RefCell;
#[cfg(feature = "persona-rnode")]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "persona-rnode")]
use critical_section::Mutex;

#[cfg(feature = "persona-rnode")]
use crate::slot::Slot;
#[cfg(feature = "persona-rnode")]
use embassy_futures::select::{select, Either};
#[cfg(feature = "persona-rnode")]
use embassy_sync::{
    blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel, signal::Signal,
};
#[cfg(feature = "persona-rnode")]
use oximesh_rnode::host::{Context, Device, Event, Host};
use oximesh_rnode::ota;

#[cfg(feature = "persona-rnode")]
use crate::state;

/// Whether OxiRNode is built in.
pub const BUILT: bool = cfg!(feature = "persona-rnode");

/// A packet between host and air.
pub type Packet = heapless::Vec<u8, { ota::MTU }>;

pub use oximesh_nexus::rnode::Mode;

/// The mode in force (always OFF without the feature).
pub fn mode() -> Mode {
    #[cfg(feature = "persona-rnode")]
    {
        state::with_nexus_vault(|vault| oximesh_nexus::rnode::settings(vault).mode)
    }
    #[cfg(not(feature = "persona-rnode"))]
    Mode::Off
}

/// How many host packets wait for the radio (review RN-04: the reference
/// buffers 200 packets / 6 KB; each slot here costs about 510 bytes of
/// RAM). A packet that finds them full is dropped, as on the reference.
pub const HOST_TX_QUEUE: usize = 8;

/// Packets from the host for the radio task.
#[cfg(feature = "persona-rnode")]
pub static TX: Channel<CriticalSectionRawMutex, Packet, HOST_TX_QUEUE> = Channel::new();

/// What the transport sends the host besides answers.
#[cfg(feature = "persona-rnode")]
#[allow(clippy::large_enum_variant)]
pub enum Output {
    /// A received packet with its RSSI and SNR bytes.
    Packet {
        /// `CMD_STAT_RSSI` byte.
        rssi: u8,
        /// `CMD_STAT_SNR` byte.
        snr: u8,
        /// The packet.
        data: Packet,
    },
    /// A packet went out: `CMD_READY` 1, for hosts with flow control.
    Ready,
}

/// Output for the connected host: received packets in a queue of their own,
/// and `READY`s as a count beside it, so a burst of packets can neither
/// drop a `READY` nor be held up by one (review RN-09; a flow-controlled
/// host that misses one `READY` never sends again).
#[cfg(feature = "persona-rnode")]
pub struct HostOutput {
    packets: Channel<CriticalSectionRawMutex, Output, 2>,
    ready: Mutex<core::cell::Cell<u8>>,
    ready_signal: Signal<CriticalSectionRawMutex, ()>,
}

#[cfg(feature = "persona-rnode")]
impl HostOutput {
    const fn new() -> Self {
        Self {
            packets: Channel::new(),
            ready: Mutex::new(core::cell::Cell::new(0)),
            ready_signal: Signal::new(),
        }
    }

    fn take_ready(&self) -> bool {
        critical_section::with(|cs| {
            let ready = self.ready.borrow(cs);
            let waiting = ready.get();
            ready.set(waiting.saturating_sub(1));
            waiting > 0
        })
    }

    fn send_ready(&self) {
        critical_section::with(|cs| {
            let ready = self.ready.borrow(cs);
            ready.set(ready.get().saturating_add(1));
        });
        self.ready_signal.signal(());
    }

    fn try_send(&self, output: Output) -> Result<(), ()> {
        self.packets.try_send(output).map_err(|_| ())
    }

    fn clear(&self) {
        critical_section::with(|cs| self.ready.borrow(cs).set(0));
        self.ready_signal.reset();
        while self.packets.try_receive().is_ok() {}
    }

    /// The next output, if one is waiting (`READY` first).
    pub fn try_receive(&self) -> Option<Output> {
        if self.take_ready() {
            return Some(Output::Ready);
        }
        self.packets.try_receive().ok()
    }

    /// Waits for the next output (`READY` first).
    pub async fn receive(&self) -> Output {
        loop {
            if self.take_ready() {
                return Output::Ready;
            }
            match select(self.packets.receive(), self.ready_signal.wait()).await {
                Either::First(output) => return output,
                Either::Second(()) => {}
            }
        }
    }
}

/// Output for the connected host.
#[cfg(feature = "persona-rnode")]
pub static OUTPUT: HostOutput = HostOutput::new();

#[cfg(feature = "persona-rnode")]
static HOST: Mutex<RefCell<Slot<Host>>> = Mutex::new(RefCell::new(Slot::new()));
#[cfg(feature = "persona-rnode")]
static CONNECTED: AtomicBool = AtomicBool::new(false);
/// STANDALONE in force: the radio runs on the host's settings.
#[cfg(feature = "persona-rnode")]
static STANDALONE: AtomicBool = AtomicBool::new(false);

/// Whether the radio is the host's now (STANDALONE, a host connected with
/// its radio on): only RNode frames go out, everything heard is RNode's.
pub fn standalone() -> bool {
    #[cfg(feature = "persona-rnode")]
    {
        STANDALONE.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "persona-rnode"))]
    false
}

/// The link the host set, while [`standalone`]: its frequency, bandwidth,
/// SF and CR with RNode's sync word and preamble.
pub fn standalone_link() -> Option<oximesh_radio::LinkConfig> {
    #[cfg(feature = "persona-rnode")]
    if standalone() {
        let params = with_host(|host| host.params())?;
        if params.locked() {
            return None;
        }
        // RNode's step for the host's bandwidth: LDRO and the preamble use
        // it, as RNode does; the driver gets its own name for that step.
        let step = ota::bandwidth_step(params.bandwidth_hz);
        let lora = oximesh_radio::LoRaParams {
            spreading_factor: params.spreading_factor,
            bandwidth_hz: driver_bandwidth(step),
            coding_rate: params.coding_rate,
        };
        let mut link = oximesh_radio::LinkConfig::lora(
            params.frequency_hz,
            lora,
            ota::SYNC_WORD,
            ota::preamble_symbols(params.spreading_factor, step, params.coding_rate),
        );
        // RNode's own LDRO rule, or real RNodes fail every CRC at the
        // pairs where it differs (review RN-01).
        link.packet.ldro = Some(ota::low_data_rate_optimize(params.spreading_factor, step));
        return Some(link);
    }
    None
}

/// The radio drivers' value for one of RNode's bandwidth steps (they name
/// the narrow ones as RadioLib does: 7810, 10420, 15630, 20830, 41670).
#[cfg(feature = "persona-rnode")]
fn driver_bandwidth(step: u32) -> u32 {
    match step {
        7_800 => 7_810,
        10_400 => 10_420,
        15_600 => 15_630,
        20_800 => 20_830,
        41_700 => 41_670,
        other => other,
    }
}

/// Whether this board's radio can run the host's settings; the host is
/// only told the radio is on when it can (review RN-02).
#[cfg(feature = "persona-rnode")]
fn radio_accepts(params: &oximesh_rnode::host::RadioParams) -> bool {
    let radio = state::board_info().radio;
    let is = |names: &[&str]| names.iter().any(|name| radio.eq_ignore_ascii_case(name));
    let step = ota::bandwidth_step(params.bandwidth_hz);
    let frequency = params.frequency_hz;
    let sub_ghz = (150_000_000..=960_000_000).contains(&frequency);
    let ghz24 =
        is(&["LR2021", "LR1121", "SX1280"]) && (2_400_000_000..=2_500_000_000).contains(&frequency);
    if !sub_ghz && !ghz24 {
        return false;
    }
    // The SX126x and LR11x0 drivers refuse 250 and 500 kHz below 400 MHz;
    // the LR11x0 has no 7.8 kHz.
    if !is(&["LR2021"]) && step >= 250_000 && frequency < 400_000_000 {
        return false;
    }
    !(is(&["LR1110", "LR1120", "LR1121"]) && step == 7_800)
}

/// The host's TX power, while [`standalone`].
pub fn standalone_power() -> Option<i8> {
    #[cfg(feature = "persona-rnode")]
    if standalone() {
        return with_host(|host| host.params().tx_power.min(127) as i8);
    }
    None
}

/// Checks again who has the radio, after something other than the host
/// changed it (`SETFLRC`).
pub fn recheck_standalone() {
    #[cfg(feature = "persona-rnode")]
    refresh_standalone(false);
}

/// Puts the radio on the host's settings, or back on OxiMesh's, when that
/// changed (or, with `force`, when the host changed a setting).
#[cfg(feature = "persona-rnode")]
fn refresh_standalone(force: bool) {
    let want = host_mode()
        && connected()
        && with_host(|host| host.online() && !host.params().locked()).unwrap_or(false);
    let was = STANDALONE.swap(want, Ordering::Relaxed);
    if was != want || (want && force) {
        state::log(format_args!(
            "rnode: radio {}",
            if want {
                "is the host's (STANDALONE)"
            } else {
                "back to OxiMesh"
            }
        ));
        request_reload();
    }
}

/// The mode gives the host the radio whenever its radio is on: STANDALONE,
/// or BRIDGE alone in the firmware (no Meshtastic, no OxiCore to share the
/// radio with). Not with FLRC: RNode rides the FLRC link with the others.
#[cfg(feature = "persona-rnode")]
fn host_mode() -> bool {
    let alone = !crate::MESHTASTIC && !crate::jencore::BUILT;
    !crate::alt_modem::active() && (mode() == Mode::Standalone || (alone && mode() == Mode::Bridge))
}

/// A link reload the radio task has not taken yet (its command queue was
/// full); [`retry_reload`] sends it again.
#[cfg(feature = "persona-rnode")]
static RELOAD_PENDING: AtomicBool = AtomicBool::new(false);

/// Asks the radio task to put the radio on the right link. A full command
/// queue keeps the request pending instead of losing the switch (review
/// RN-09: the host's radio could stay deaf until the next change).
#[cfg(feature = "persona-rnode")]
fn request_reload() {
    let sent = state::RADIO_COMMANDS
        .try_send(state::RadioCommand::ReloadLink)
        .is_ok();
    RELOAD_PENDING.store(!sent, Ordering::Relaxed);
}

/// Called by the radio task each turn: sends a reload that did not fit
/// before. Its command queue drains every turn, so it fits soon.
pub fn retry_reload() {
    #[cfg(feature = "persona-rnode")]
    if RELOAD_PENDING.load(Ordering::Relaxed) {
        request_reload();
    }
}

/// Sets what the device answers about itself. Called once at boot.
#[cfg(feature = "persona-rnode")]
pub fn init(device: Device) {
    critical_section::with(|cs| HOST.borrow(cs).borrow_mut().set(Host::new(device)));
}

/// A host connected: the parser starts clean, the radio is off for it.
#[cfg(feature = "persona-rnode")]
pub fn connect() {
    with_host(|host| host.connect());
    OUTPUT.clear();
    CONNECTED.store(true, Ordering::Relaxed);
    state::log(format_args!("rnode: host connected"));
}

/// The host is gone.
#[cfg(feature = "persona-rnode")]
pub fn disconnect() {
    CONNECTED.store(false, Ordering::Relaxed);
    with_host(|host| host.connect());
    refresh_standalone(false);
    state::log(format_args!("rnode: host disconnected"));
}

/// Whether a host is connected.
pub fn connected() -> bool {
    #[cfg(feature = "persona-rnode")]
    {
        CONNECTED.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "persona-rnode"))]
    false
}

/// The numbers for Nexus `JRNODE STATUS`. The host link is TCP on ESP32,
/// BLE on nRF52.
#[cfg(feature = "persona-rnode")]
pub fn view() -> oximesh_nexus::context::RNodeView {
    let mut view = oximesh_nexus::context::RNodeView {
        connected: connected(),
        ..Default::default()
    };
    with_host(|host| {
        view.tcp_link = host.device().platform == oximesh_rnode::host::PLATFORM_ESP32;
        view.rx_packets = host.rx_packets;
        view.rx_bytes = host.rx_bytes;
        view.tx_packets = host.tx_packets;
        view.tx_bytes = host.tx_bytes;
        view.last_rssi = host.last_rssi_dbm();
        view.last_snr_q4 = host.last_snr_q4();
    });
    view
}

#[cfg(feature = "persona-rnode")]
fn with_host<R>(f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    critical_section::with(|cs| HOST.borrow(cs).borrow_mut().as_mut().map(f))
}

/// Takes bytes from the host; answers are appended to `replies` (KISS
/// encoded). Feed at most 128 bytes per call so the answers fit.
#[cfg(feature = "persona-rnode")]
pub fn input<const N: usize>(bytes: &[u8], replies: &mut heapless::Vec<u8, N>) {
    let mut context = Context {
        ready: TX.free_capacity() > 0,
        random: state::random_u32() as u8,
        accepts: radio_accepts,
    };
    let mut changed = false;
    let mut dropped = 0u32;
    let host_mode = host_mode();
    with_host(|host| {
        for &byte in bytes {
            let mut reply = |command: u8, payload: &[u8]| {
                for byte in oximesh_rnode::kiss::Encoded::new(command, payload) {
                    let _ = replies.push(byte);
                }
            };
            let online = host.online();
            match host.push(byte, &context, &mut reply) {
                Some(Event::Transmit(packet)) => {
                    let Ok(packet) = Packet::from_slice(packet) else {
                        continue;
                    };
                    // STANDALONE with the host's radio off: a real RNode
                    // sends nothing, so nothing goes out on OxiMesh's link
                    // either (review RN-09).
                    if host_mode && !online {
                        state::log(format_args!("rnode: host radio off, packet dropped"));
                        dropped += 1;
                    } else if mode() == Mode::Off || TX.try_send(packet).is_err() {
                        // As the reference with its queue full: dropped.
                        state::log(format_args!("rnode: host packet dropped"));
                        dropped += 1;
                    }
                }
                Some(Event::RadioOn(params)) => state::log(format_args!(
                    "rnode: radio on {} Hz {} Hz SF{} CR4/{} {} dBm",
                    params.frequency_hz,
                    params.bandwidth_hz,
                    params.spreading_factor,
                    params.coding_rate,
                    params.tx_power
                )),
                Some(Event::RadioOff) => state::log(format_args!("rnode: radio off")),
                Some(Event::Changed(_)) => changed = true,
                Some(Event::Leave) | None => {}
            }
            // Fresh for each frame, as the reference answers every query
            // when it comes: a packet may have filled the queue (review
            // M-14b).
            if byte == oximesh_rnode::kiss::FEND {
                context.ready = TX.free_capacity() > 0;
                context.random = state::random_u32() as u8;
            }
        }
    });
    // A dropped packet is done with too: a flow-controlled host waits for
    // its READY before it sends again.
    for _ in 0..dropped {
        transmitted();
    }
    // Also catches JRNODE changing the mode while a host is here.
    refresh_standalone(changed);
}

/// The KISS bytes of `output`, escaped as they are taken.
#[cfg(feature = "persona-rnode")]
pub fn output_bytes(output: &Output) -> impl Iterator<Item = u8> + '_ {
    use oximesh_rnode::kiss::{self, Encoded};
    const ONE: [u8; 1] = [1];
    let (first, rest) = match output {
        Output::Packet { rssi, snr, data } => (
            Encoded::new(kiss::CMD_STAT_RSSI, core::slice::from_ref(rssi)),
            Some(
                Encoded::new(kiss::CMD_STAT_SNR, core::slice::from_ref(snr))
                    .chain(Encoded::new(kiss::CMD_DATA, data)),
            ),
        ),
        Output::Ready => (Encoded::new(kiss::CMD_READY, &ONE), None),
    };
    first.chain(rest.into_iter().flatten())
}

/// Writes `output` KISS encoded through `write`.
#[cfg(feature = "persona-rnode")]
pub fn encode_output(output: &Output, write: impl FnMut(u8)) {
    output_bytes(output).for_each(write);
}

/// The link RNode frames go out on: RNode's sync word and preamble at
/// `link`'s SF and bandwidth (TIER sets SF and sync word first).
pub fn tx_link(mut link: oximesh_radio::LinkConfig) -> oximesh_radio::LinkConfig {
    if let oximesh_radio::Modulation::Lora(params) = &link.modulation {
        link.preamble = oximesh_radio::Preamble::LoraSymbols(ota::preamble_symbols(
            params.spreading_factor,
            params.bandwidth_hz,
            params.coding_rate,
        ));
        // LDRO stays the mesh link's: in BRIDGE the receiver runs on that
        // link, so other OxiRNodes hear these frames with its setting.
        // RNode's own rule applies in STANDALONE (`standalone_link`).
    }
    link
}

/// Puts `packet` on the air: its frames go to `transmit` one by one, with
/// whether each is the packet's last.
pub fn send(packet: &[u8], mut transmit: impl FnMut(&[u8], bool)) {
    if packet.is_empty() || packet.len() > ota::MTU {
        return;
    }
    let header = ota::header(packet.len(), state_random());
    let mut frame = [0u8; ota::MAX_FRAME];
    let count = ota::frame_count(packet.len());
    for index in 0..count {
        let len = ota::write_frame(header, packet, index, &mut frame);
        transmit(&frame[..len], index + 1 == count);
    }
}

/// A packet from the host has left the radio's queue (sent, or given up):
/// `CMD_READY` 1 for hosts with flow control. The reference says READY when
/// a transmission is done, not when the packet is queued (review RN-09).
pub fn transmitted() {
    #[cfg(feature = "persona-rnode")]
    if connected() {
        OUTPUT.send_ready();
    }
}

fn state_random() -> u8 {
    crate::state::random_u32() as u8
}

/// The radio side: puts split frames together and hands packets on.
pub struct Engine {
    #[cfg(feature = "persona-rnode")]
    joiner: ota::Reassembler,
}

impl Engine {
    /// Nothing pending.
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "persona-rnode")]
            joiner: ota::Reassembler::new(),
        }
    }

    /// Whether a frame heard on the SX1262 hybrid word may be RNode's: its
    /// shape, or the second half of a waiting packet. Such a frame also
    /// goes the Meshtastic way (Jenny, 2026-12-03).
    pub fn claims(&self, frame: &[u8]) -> bool {
        #[cfg(feature = "persona-rnode")]
        {
            mode() != Mode::Off && (ota::looks_like_rnode(frame) || self.joiner.continues(frame))
        }
        #[cfg(not(feature = "persona-rnode"))]
        {
            let _ = frame;
            false
        }
    }

    /// Whether a frame is RNode's by Reticulum's own header rules, not only
    /// by its shape. Ask before [`Self::on_air`], which takes the waiting
    /// first half of a split packet.
    pub fn is_certain(&self, frame: &[u8]) -> bool {
        #[cfg(feature = "persona-rnode")]
        {
            ota::is_certainly_rnode(frame) || self.joiner.continues_certainly(frame)
        }
        #[cfg(not(feature = "persona-rnode"))]
        {
            let _ = frame;
            false
        }
    }

    /// Whether a frame on a shared TIER tier or FLRC (several protocols on
    /// one link) is OxiRNode's: shaped like RNode's, and in BRIDGE only with
    /// somewhere to deliver it (a host or the raw tunnel), else it goes on
    /// to Meshtastic (C++ `handleReceivedRadioPacket`, review C-07).
    pub fn claims_shared(&self, frame: &[u8]) -> bool {
        #[cfg(feature = "persona-rnode")]
        {
            self.claims(frame)
                && (mode() != Mode::Bridge || connected() || crate::raw_tunnel::enabled())
        }
        #[cfg(not(feature = "persona-rnode"))]
        {
            let _ = frame;
            false
        }
    }

    /// Takes an RNode frame from the air. Returns whether OxiRNode runs.
    pub fn on_air(&mut self, frame: &[u8], rssi_dbm: i16, snr_q4: i16) -> bool {
        #[cfg(feature = "persona-rnode")]
        {
            if mode() == Mode::Off {
                return false;
            }
            let Some(packet) = self.joiner.push(frame) else {
                return true;
            };
            deliver(packet, rssi_dbm, snr_q4);
            true
        }
        #[cfg(not(feature = "persona-rnode"))]
        {
            let _ = (frame, rssi_dbm, snr_q4);
            false
        }
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// A whole packet from the air: to the phone's raw tunnel (C++
/// `deliverCompleteFrame`) and to the host while its radio is on.
#[cfg(feature = "persona-rnode")]
fn deliver(packet: &[u8], rssi_dbm: i16, snr_q4: i16) {
    crate::raw_tunnel::forward(
        crate::raw_tunnel::Kind::RNode,
        packet,
        crate::rx_meta::RxMeta {
            snr_q4,
            rssi_dbm,
            sf_tier: crate::radio_task::rx_sf_tier(),
            ..Default::default()
        },
    );
    if !connected() {
        return;
    }
    let Some((rssi, snr)) = with_host(|host| {
        host.online()
            .then(|| host.received(packet.len(), rssi_dbm, snr_q4.clamp(-128, 127) as i8))
    })
    .flatten() else {
        return;
    };
    let Ok(data) = Packet::from_slice(packet) else {
        return;
    };
    if OUTPUT.try_send(Output::Packet { rssi, snr, data }).is_err() {
        state::log(format_args!("rnode: host busy, packet dropped"));
    }
}

#[cfg(all(test, feature = "persona-rnode"))]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use oximesh_rnode::host::{Device, BOARD_GENERIC_NRF52, MCU_NRF52840, PLATFORM_NRF52};
    use oximesh_rnode::kiss::{Encoded, CMD_DATA, CMD_DETECT, CMD_STAT_RSSI, CMD_STAT_SNR};

    use super::*;

    fn frame(command: u8, payload: &[u8]) -> Vec<u8> {
        Encoded::new(command, payload).collect()
    }

    #[test]
    fn a_host_packet_goes_out_and_a_split_packet_comes_back_clean() {
        let _lock = state::node_test_lock();
        init(Device {
            platform: PLATFORM_NRF52,
            mcu: MCU_NRF52840,
            board: BOARD_GENERIC_NRF52,
            max_tx_power: 22,
        });
        state::with_nexus_vault(|vault| {
            let mut settings = oximesh_nexus::rnode::settings(vault);
            settings.mode = Mode::Bridge;
            oximesh_nexus::rnode::set_settings(vault, &settings);
        });
        connect();
        while TX.try_receive().is_ok() {}

        // Detect is answered; a data frame lands on TX.
        let mut replies = heapless::Vec::<u8, 512>::new();
        let mut bytes = frame(CMD_DETECT, &[0x73]);
        bytes.extend(frame(CMD_DATA, &[1, 2, 3]));
        input(&bytes, &mut replies);
        assert_eq!(&replies[..], &frame(CMD_DETECT, &[0x46])[..]);
        assert_eq!(&TX.try_receive().unwrap()[..], &[1, 2, 3]);

        // Nothing reaches the host before it turns the radio on.
        let packet: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        let mut frames = Vec::new();
        let mut lasts = Vec::new();
        send(&packet, |frame, last| {
            frames.push(frame.to_vec());
            lasts.push(last);
        });
        assert_eq!(frames.len(), 2);
        assert_eq!(lasts, [false, true]);
        // READY only once the radio task is done with the packet, and a
        // burst of them is never lost.
        assert!(OUTPUT.try_receive().is_none());
        transmitted();
        transmitted();
        transmitted();
        for _ in 0..3 {
            assert!(matches!(OUTPUT.try_receive(), Some(Output::Ready)));
        }
        assert!(OUTPUT.try_receive().is_none());
        let mut engine = Engine::new();
        assert!(engine.claims(&frames[0]));
        assert!(engine.on_air(&frames[0], -80, -6));
        assert!(engine.claims(&frames[1]));
        assert!(engine.on_air(&frames[1], -80, -6));
        assert!(OUTPUT.try_receive().is_none());

        // Radio on: RSSI, SNR, then the packet without its header.
        let mut on = frame(0x01, &869_525_000u32.to_be_bytes());
        on.extend(frame(0x02, &125_000u32.to_be_bytes()));
        on.extend(frame(0x03, &[14]));
        on.extend(frame(0x04, &[8]));
        on.extend(frame(0x06, &[1]));
        let mut replies = heapless::Vec::<u8, 512>::new();
        input(&on, &mut replies);
        for frame in &frames {
            engine.on_air(frame, -80, -6);
        }
        let Some(output) = OUTPUT.try_receive() else {
            panic!("no packet for the host");
        };
        let mut encoded = Vec::new();
        encode_output(&output, |byte| encoded.push(byte));
        let mut expected = frame(CMD_STAT_RSSI, &[77]);
        expected.extend(frame(CMD_STAT_SNR, &[0xFA]));
        expected.extend(frame(CMD_DATA, &packet));
        assert_eq!(encoded, expected);
        let view = view();
        assert_eq!(
            (view.rx_packets, view.rx_bytes, view.tx_packets),
            (1, 300, 1)
        );

        // Off: host packets are dropped and frames are left alone.
        state::with_nexus_vault(|vault| {
            let mut settings = oximesh_nexus::rnode::settings(vault);
            settings.mode = Mode::Off;
            oximesh_nexus::rnode::set_settings(vault, &settings);
        });
        input(&frame(CMD_DATA, &[9]), &mut replies);
        assert!(TX.try_receive().is_err());
        assert!(!engine.claims(&frames[0]));
        assert!(!engine.on_air(&frames[0], -80, -6));
        disconnect();
    }

    /// Review M-14b: READY is read when it is asked, not when the bytes
    /// came in: a packet earlier in the same read can fill the queue.
    #[test]
    fn ready_after_a_packet_in_the_same_read_sees_the_full_queue() {
        let _lock = state::node_test_lock();
        init(Device {
            platform: PLATFORM_NRF52,
            mcu: MCU_NRF52840,
            board: BOARD_GENERIC_NRF52,
            max_tx_power: 22,
        });
        state::with_nexus_vault(|vault| {
            let mut settings = oximesh_nexus::rnode::settings(vault);
            settings.mode = Mode::Bridge;
            oximesh_nexus::rnode::set_settings(vault, &settings);
        });
        connect();
        while TX.try_receive().is_ok() {}
        while TX.free_capacity() > 1 {
            TX.try_send(Packet::new()).unwrap();
        }
        let mut replies = heapless::Vec::<u8, 512>::new();
        let mut bytes = frame(CMD_DATA, &[1, 2, 3]);
        bytes.extend(frame(oximesh_rnode::kiss::CMD_READY, &[0]));
        input(&bytes, &mut replies);
        assert_eq!(
            &replies[..],
            &frame(oximesh_rnode::kiss::CMD_READY, &[0])[..]
        );
        while TX.try_receive().is_ok() {}
        disconnect();
    }

    /// Review RN-09: a reload that finds the radio's command queue full is
    /// sent again, not lost.
    #[test]
    fn a_reload_that_did_not_fit_is_sent_again() {
        let _lock = state::node_test_lock();
        while state::RADIO_COMMANDS.try_receive().is_ok() {}
        while state::RADIO_COMMANDS
            .try_send(state::RadioCommand::CheckPower)
            .is_ok()
        {}
        request_reload();
        assert!(RELOAD_PENDING.load(Ordering::Relaxed));
        retry_reload();
        assert!(RELOAD_PENDING.load(Ordering::Relaxed));
        while state::RADIO_COMMANDS.try_receive().is_ok() {}
        retry_reload();
        assert!(!RELOAD_PENDING.load(Ordering::Relaxed));
        assert!(matches!(
            state::RADIO_COMMANDS.try_receive(),
            Ok(state::RadioCommand::ReloadLink)
        ));
    }

    /// Review RN-09: in STANDALONE a host packet sent with the host's
    /// radio off goes nowhere (a real RNode sends nothing), and the host
    /// still gets its READY.
    #[test]
    fn standalone_with_the_host_radio_off_sends_nothing() {
        let _lock = state::node_test_lock();
        init(Device {
            platform: PLATFORM_NRF52,
            mcu: MCU_NRF52840,
            board: BOARD_GENERIC_NRF52,
            max_tx_power: 22,
        });
        state::with_nexus_vault(|vault| {
            let mut settings = oximesh_nexus::rnode::settings(vault);
            settings.mode = Mode::Standalone;
            oximesh_nexus::rnode::set_settings(vault, &settings);
        });
        connect();
        while TX.try_receive().is_ok() {}
        let mut replies = heapless::Vec::<u8, 512>::new();
        input(&frame(CMD_DATA, &[1, 2, 3]), &mut replies);
        assert!(TX.try_receive().is_err());
        assert!(matches!(OUTPUT.try_receive(), Some(Output::Ready)));
        disconnect();
        state::with_nexus_vault(|vault| {
            let mut settings = oximesh_nexus::rnode::settings(vault);
            settings.mode = Mode::Off;
            oximesh_nexus::rnode::set_settings(vault, &settings);
        });
        while state::RADIO_COMMANDS.try_receive().is_ok() {}
    }

    /// Review RN-02: RNode's bandwidth values reach the driver by their
    /// step, and settings the radio cannot run are refused.
    #[test]
    fn host_bandwidths_map_to_the_driver_and_bad_settings_are_refused() {
        assert_eq!(driver_bandwidth(ota::bandwidth_step(41_700)), 41_670);
        assert_eq!(driver_bandwidth(ota::bandwidth_step(41_670)), 41_670);
        assert_eq!(driver_bandwidth(ota::bandwidth_step(7_800)), 7_810);
        assert_eq!(driver_bandwidth(ota::bandwidth_step(125_000)), 125_000);
        let params = oximesh_rnode::host::RadioParams {
            frequency_hz: 869_525_000,
            bandwidth_hz: 41_700,
            tx_power: 14,
            spreading_factor: 9,
            coding_rate: 5,
            st_alock: 0,
            lt_alock: 0,
        };
        assert!(radio_accepts(&params));
        assert!(!radio_accepts(&oximesh_rnode::host::RadioParams {
            frequency_hz: 2_440_000_000,
            ..params
        }));
        assert!(!radio_accepts(&oximesh_rnode::host::RadioParams {
            frequency_hz: 100_000_000,
            ..params
        }));
        assert!(!radio_accepts(&oximesh_rnode::host::RadioParams {
            frequency_hz: 300_000_000,
            bandwidth_hz: 500_000,
            ..params
        }));
    }

    #[test]
    fn standalone_gives_the_radio_to_the_host_and_takes_it_back() {
        let _lock = state::node_test_lock();
        init(Device {
            platform: PLATFORM_NRF52,
            mcu: MCU_NRF52840,
            board: BOARD_GENERIC_NRF52,
            max_tx_power: 22,
        });
        state::with_nexus_vault(|vault| {
            let mut settings = oximesh_nexus::rnode::settings(vault);
            settings.mode = Mode::Standalone;
            oximesh_nexus::rnode::set_settings(vault, &settings);
        });
        while state::RADIO_COMMANDS.try_receive().is_ok() {}
        connect();
        assert!(!standalone());
        let mut on = frame(0x01, &433_775_000u32.to_be_bytes());
        on.extend(frame(0x02, &62_500u32.to_be_bytes()));
        on.extend(frame(0x03, &[17]));
        on.extend(frame(0x04, &[10]));
        on.extend(frame(0x05, &[6]));
        on.extend(frame(0x06, &[1]));
        let mut replies = heapless::Vec::<u8, 512>::new();
        input(&on, &mut replies);
        assert!(standalone());
        assert!(matches!(
            state::RADIO_COMMANDS.try_receive(),
            Ok(state::RadioCommand::ReloadLink)
        ));
        let link = standalone_link().unwrap();
        assert_eq!(link.frequency_hz, 433_775_000);
        assert_eq!(link.spreading_factor(), Some(10));
        assert_eq!(link.bandwidth_hz(), Some(62_500));
        // SF10/62.5 kHz: Semtech's rule says on, RNode's says off.
        assert_eq!(link.packet.ldro, Some(false));
        assert_eq!(
            link.sync_word,
            oximesh_radio::SyncWord::Lora(oximesh_rnode::ota::SYNC_WORD)
        );
        assert_eq!(standalone_power(), Some(17));
        // A setting changed while on: the radio follows.
        let mut replies = heapless::Vec::<u8, 512>::new();
        input(&frame(0x04, &[11]), &mut replies);
        assert!(matches!(
            state::RADIO_COMMANDS.try_receive(),
            Ok(state::RadioCommand::ReloadLink)
        ));
        assert_eq!(standalone_link().unwrap().spreading_factor(), Some(11));
        disconnect();
        assert!(!standalone());
        assert!(standalone_link().is_none());
        assert!(matches!(
            state::RADIO_COMMANDS.try_receive(),
            Ok(state::RadioCommand::ReloadLink)
        ));
        state::with_nexus_vault(|vault| {
            let mut settings = oximesh_nexus::rnode::settings(vault);
            settings.mode = Mode::Off;
            oximesh_nexus::rnode::set_settings(vault, &settings);
        });
    }
}
