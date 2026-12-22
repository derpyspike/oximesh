// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Updates in checked blocks over the radio and the phone API
//! (`docs/ota-plan.md`, `docs/ota-protocol.md`).
//!
//! One task owns everything: it receives an update into the app slot the
//! node does not run from, and serves the updates its two slots hold. The
//! protocol itself is in `oximesh-ota`; this is who may send what, the
//! timing, and the way in and out of the node.
//!
//! - **From the phone API** (the host tool): any offer is taken. An image
//!   for this board is installed, one for another board is only carried.
//! - **From the radio**: an offer is taken only for this board, with a
//!   higher build number and a signature from a key the node trusts. The
//!   node serves over the radio only after `OXIOTA OFFER`.
//! - Either way the node has to be in A/B mode: the other slot is
//!   overwritten.

use alloc::boxed::Box;
use core::cell::RefCell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use critical_section::Mutex;
use embassy_futures::select::{select4, Either4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use heapless::{String, Vec};
use oximesh_ota::{
    read_chunk, stored_manifest, verify_stored, Event, Manifest, Message, Receiver, Slot, Stream,
    CHUNK_LEN, MAX_MESSAGE_LEN,
};
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};

use crate::state::{self, RadioCommand, RADIO_COMMANDS};

/// Logs what happened and keeps it for the status.
macro_rules! event {
    ($engine:expr, $($arg:tt)*) => {
        $engine.event(core::format_args!($($arg)*))
    };
}

macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// The private port the messages travel on.
pub const PORT: i32 = 290;

const BROADCAST: u32 = 0xFFFF_FFFF;

/// How long `OXIOTA OFFER` lets radio neighbours fetch from this node.
const SERVE_WINDOW: Duration = Duration::from_secs(12 * 60 * 60);

/// Chunks asked from the phone at once: what the inbox holds. Each place
/// in the inbox is 220 bytes of internal RAM on every board.
const PHONE_WINDOW: u32 = 2;

/// With nothing to receive and nothing to serve, the engine is dropped
/// after this long.
const IDLE: Duration = Duration::from_secs(60);

/// Tries without progress before the receiver only asks now and then.
const EAGER_TRIES: u8 = 10;

/// Tries without progress before the receiver gives up: six slow ones,
/// an hour. Until then it ignored every other radio offer and kept its
/// heap; the blocks it has stay in the slot, so a new offer of the same
/// update resumes.
const GIVE_UP_TRIES: u8 = EAGER_TRIES + 6;

/// An app slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    /// The slot the node runs from.
    Running,
    /// The other one.
    Other,
}

/// Flash access to the app slots, from the platform.
#[derive(Clone, Copy)]
pub struct SlotHooks {
    /// Slot size; 0 when there is no such slot.
    pub capacity: fn(Which) -> u32,
    /// Reads from a slot.
    pub read: fn(Which, u32, &mut [u8]) -> bool,
    /// Erases one sector of the other slot.
    pub erase_block: fn(u32) -> bool,
    /// Writes up to 200 bytes into an erased part of the other slot.
    pub write: fn(u32, &[u8]) -> bool,
    /// True when updates go into the other slot (A/B mode).
    pub ab_mode: fn() -> bool,
    /// Makes the other slot boot next, with the bootloader's fallback.
    pub boot_other: fn() -> bool,
}

static HOOKS: Mutex<core::cell::Cell<Option<SlotHooks>>> = Mutex::new(core::cell::Cell::new(None));

/// Installs the platform's slot access.
pub fn set_slot_hooks(hooks: SlotHooks) {
    critical_section::with(|cs| HOOKS.borrow(cs).set(Some(hooks)));
}

struct HookSlot {
    hooks: SlotHooks,
    which: Which,
}

impl Slot for HookSlot {
    fn capacity(&self) -> u32 {
        (self.hooks.capacity)(self.which)
    }

    fn read(&mut self, offset: u32, out: &mut [u8]) -> bool {
        (self.hooks.read)(self.which, offset, out)
    }

    fn erase_block(&mut self, offset: u32) -> bool {
        self.which == Which::Other && (self.hooks.erase_block)(offset)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> bool {
        self.which == Which::Other && (self.hooks.write)(offset, bytes)
    }
}

/// Who a message came from or goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Peer {
    Phone,
    Radio(u32),
}

struct Inbound {
    peer: Peer,
    channel: u8,
    /// When it arrived (`state::now_ms`).
    at: u32,
    bytes: Vec<u8, MAX_MESSAGE_LEN>,
}

static INBOX: Channel<CriticalSectionRawMutex, Inbound, { PHONE_WINDOW as usize }> = Channel::new();

/// What the `OXIOTA` command asks of the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// Look at what the slots hold.
    Check,
    /// Offer what the slots hold to the radio neighbours on this channel
    /// (its index) and serve it.
    Offer(u8),
    /// Ask the radio neighbours on this channel what they serve.
    Query(u8),
    /// Stop receiving and serving.
    Stop,
}

static CONTROL: Channel<CriticalSectionRawMutex, Control, 2> = Channel::new();

static STATUS: Mutex<RefCell<String<300>>> = Mutex::new(RefCell::new(String::new()));

/// Heap the engine takes while it runs, for the status.
static ENGINE_BYTES: AtomicU32 = AtomicU32::new(0);

/// The engine exists (its heap is taken).
static ALIVE: AtomicBool = AtomicBool::new(false);

/// Somebody needs the engine's heap: see [`make_room`].
static STEP_ASIDE: AtomicBool = AtomicBool::new(false);
static STEP_ASIDE_NOW: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Frees the engine's heap for a save and returns when it is gone (it
/// waits three seconds at most). The engine starts again by itself once
/// no save is pending, and goes on from what the slot holds.
///
/// A save needs about 20 KB of heap. On a board without PSRAM the engine's
/// few KiB next to it were enough to make an allocation fail (a Heltec V3
/// panicked that way).
pub async fn make_room() {
    if !ALIVE.load(Ordering::Relaxed) {
        return;
    }
    STEP_ASIDE.store(true, Ordering::Relaxed);
    STEP_ASIDE_NOW.signal(());
    let asked = Instant::now();
    while ALIVE.load(Ordering::Relaxed) && asked.elapsed() < Duration::from_secs(3) {
        Timer::after(Duration::from_millis(20)).await;
    }
}

/// What an engine that stepped aside was doing.
struct Resume {
    /// Who it was receiving from, and on which channel.
    incoming: Option<(Peer, u8)>,
    serve_radio_until: Option<Instant>,
}

/// Something is in the inbox or the control queue.
static WAKE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Hands a control request to the task. False when it is busy.
pub fn control(request: Control) -> bool {
    let queued = CONTROL.try_send(request).is_ok();
    WAKE.signal(());
    queued
}

/// What the task last said about itself, for the `OXIOTA` command.
pub fn status(out: &mut dyn core::fmt::Write) -> core::fmt::Result {
    critical_section::with(|cs| {
        let status = STATUS.borrow(cs).borrow();
        if status.is_empty() {
            write!(out, "not started")
        } else {
            out.write_str(status.as_str())
        }
    })
}

fn inbox(peer: Peer, channel: u8, payload: &[u8]) {
    if let Ok(bytes) = Vec::from_slice(payload) {
        // A full inbox drops the message: the receiver asks again.
        let _ = INBOX.try_send(Inbound {
            peer,
            channel,
            // Not `Instant::now()`: this is called from code the host tests link.
            at: state::now_ms(),
            bytes,
        });
        WAKE.signal(());
    }
}

/// A packet on [`PORT`] heard on the radio, for us or broadcast.
pub fn from_radio(from: u32, channel: u8, payload: &[u8]) {
    inbox(Peer::Radio(from), channel, payload);
}

/// Takes a packet from the phone when it is on [`PORT`] and for this node.
pub fn from_phone(packet: &MeshPacket) -> bool {
    let Some(MeshPacket_::PayloadVariant::Decoded(data)) = &packet.payload_variant else {
        return false;
    };
    if data.portnum.0 != PORT || packet.to != state::our_num() {
        return false;
    }
    inbox(Peer::Phone, 0, &data.payload);
    true
}

/// Sends a message. False when the duty cycle does not allow it now: it is
/// dropped then, and the other side asks again later.
async fn send(peer: Peer, channel: u8, message: &Message<'_>) -> bool {
    let mut out = [0u8; MAX_MESSAGE_LEN];
    let len = message.encode(&mut out);
    let Ok(payload) = Vec::<u8, 233>::from_slice(&out[..len]) else {
        return false;
    };
    match peer {
        Peer::Phone => {
            let data = Data {
                r#portnum: PortNum(PORT),
                payload,
                ..Data::default()
            };
            state::queue_phone_packet(MeshPacket {
                r#from: state::our_num(),
                r#to: state::our_num(),
                r#id: state::next_packet_id(),
                r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
                ..MeshPacket::default()
            });
        }
        Peer::Radio(to) => {
            // The duty cycle comes first; then one frame in the queue at a
            // time, so mesh traffic is never pushed out by an update.
            if !crate::airtime::tx_allowed() {
                return false;
            }
            RADIO_COMMANDS
                .send(RadioCommand::SendOta {
                    to,
                    channel,
                    payload,
                })
                .await;
            Timer::after(Duration::from_millis(30)).await;
            let started = Instant::now();
            while crate::radio_task::tx_queued() && started.elapsed() < Duration::from_secs(60) {
                Timer::after(Duration::from_millis(20)).await;
            }
        }
    }
    true
}

/// The lowest `count` set bits of `bits`.
fn lowest_bits(bits: u32, count: u32) -> u32 {
    let mut out = 0;
    let mut left = bits;
    for _ in 0..count {
        let lowest = left & left.wrapping_neg();
        out |= lowest;
        left &= !lowest;
    }
    out
}

/// One update being received.
struct Incoming {
    receiver: Receiver,
    peer: Peer,
    channel: u8,
    /// Boot it when it is complete (an image for this board).
    install: bool,
    /// The chunks of the last request.
    asked: u32,
    /// When the last request went out or the last chunk came in.
    last: Instant,
    /// Time between the last two chunks.
    gap: Duration,
    /// Requests since the last chunk that was kept.
    tries: u8,
}

impl Incoming {
    /// How long to wait for the next chunk before asking again.
    fn patience(&self) -> Duration {
        if self.tries >= EAGER_TRIES {
            return Duration::from_secs(10 * 60);
        }
        match self.peer {
            Peer::Phone => Duration::from_millis(1500),
            Peer::Radio(_) => (self.gap * 3).clamp(Duration::from_secs(5), Duration::from_secs(90)),
        }
    }
}

/// What a slot holds, once looked at.
type Held = Option<Option<Manifest>>;

struct Engine {
    hooks: SlotHooks,
    incoming: Option<Incoming>,
    running: Held,
    other: Held,
    serve_radio_until: Option<Instant>,
    /// The last thing that happened, for the status.
    last_event: String<72>,
    /// Messages taken from the inbox and sent, since the engine started.
    received: u32,
    sent: u32,
    /// Messages not sent because of the duty cycle.
    held_back: u32,
    /// An update is installed and the reset is on its way.
    rebooting: bool,
    /// The last request served and when its last chunk went out: the same
    /// request again from before that moment was sent while it was being
    /// answered.
    served: Option<(Request, u32)>,
}

/// A request for chunks: who, which update, stream, block and chunks.
type Request = (Peer, u32, Stream, u16, u32);

impl Engine {
    /// Logs what happened and keeps it for the status.
    fn event(&mut self, args: core::fmt::Arguments<'_>) {
        self.last_event.clear();
        let _ = self.last_event.write_fmt(args);
        logln!("ota: {}", self.last_event.as_str());
    }

    async fn send(&mut self, peer: Peer, channel: u8, message: &Message<'_>) -> bool {
        let sent = send(peer, channel, message).await;
        if sent {
            self.sent += 1;
        } else {
            self.held_back += 1;
        }
        sent
    }

    fn slot(&self, which: Which) -> HookSlot {
        HookSlot {
            hooks: self.hooks,
            which,
        }
    }

    /// The verified update of a slot. The first look hashes the whole
    /// image, which takes a second or two.
    fn held(&mut self, which: Which) -> Option<Manifest> {
        let known = match which {
            Which::Running => &self.running,
            Which::Other => &self.other,
        };
        if let Some(held) = known {
            return held.clone();
        }
        let mut slot = self.slot(which);
        let held = stored_manifest(&mut slot).filter(|manifest| verify_stored(&mut slot, manifest));
        match which {
            Which::Running => self.running = Some(held.clone()),
            Which::Other => self.other = Some(held.clone()),
        }
        held
    }

    fn serving_radio(&self) -> bool {
        self.serve_radio_until
            .is_some_and(|until| Instant::now() < until)
    }

    async fn ask(&mut self) {
        let mut slot = self.slot(Which::Other);
        let Some(incoming) = self.incoming.as_mut() else {
            return;
        };
        let Some(Message::Get {
            id,
            stream,
            block,
            chunks,
        }) = incoming.receiver.request(&mut slot)
        else {
            return;
        };
        let chunks = match incoming.peer {
            Peer::Phone => lowest_bits(chunks, PHONE_WINDOW),
            Peer::Radio(_) => chunks,
        };
        incoming.asked = chunks;
        incoming.last = Instant::now();
        let (peer, channel) = (incoming.peer, incoming.channel);
        self.send(
            peer,
            channel,
            &Message::Get {
                id,
                stream,
                block,
                chunks,
            },
        )
        .await;
    }

    async fn offer(&mut self, peer: Peer, channel: u8, manifest: Manifest) {
        let id = manifest.id();
        if let Some(incoming) = self.incoming.as_mut() {
            if incoming.receiver.manifest().id() == id {
                // The same update from another neighbour: switch only when
                // the current source went quiet, and never away from the
                // phone, so a broadcast offer cannot take a live transfer
                // (review H-04).
                let stalled = incoming.peer != Peer::Phone && incoming.tries > 0;
                if peer != incoming.peer && !stalled {
                    return;
                }
                incoming.peer = peer;
                incoming.channel = channel;
                incoming.tries = 0;
                self.ask().await;
                return;
            }
            if peer != Peer::Phone {
                return;
            }
        }
        if [Which::Running, Which::Other]
            .into_iter()
            .any(|which| self.held(which).is_some_and(|held| held.id() == id))
        {
            self.send(
                peer,
                channel,
                &Message::Result {
                    id,
                    code: RESULT_HELD,
                },
            )
            .await;
            return;
        }
        let board = state::board_info().env;
        let own = manifest.board() == board;
        let refusal = if !(self.hooks.ab_mode)() {
            Some(RESULT_NOT_AB)
        } else if own && manifest.refusal(board, crate::BUILD_NUMBER).is_some() {
            Some(RESULT_NOT_NEWER)
        } else if peer != Peer::Phone && !own {
            Some(RESULT_OTHER_BOARD)
        } else if peer != Peer::Phone && !crate::nexus::security::signed_by_trusted_key(&manifest) {
            Some(RESULT_NOT_SIGNED)
        } else {
            None
        };
        if let Some(code) = refusal {
            event!(
                self,
                "offer {} for {} refused ({})",
                manifest.version(),
                manifest.board(),
                code
            );
            // Over the radio a refusal stays silent: an offer is a broadcast.
            if peer == Peer::Phone {
                self.send(peer, channel, &Message::Result { id, code })
                    .await;
            }
            return;
        }

        if !self.begin(manifest, peer, channel, own).await {
            self.send(
                peer,
                channel,
                &Message::Result {
                    id,
                    code: RESULT_FAILED,
                },
            )
            .await;
        }
    }

    /// Starts receiving `manifest` into the other slot, or goes on with it.
    /// False when the image does not fit or the flash failed.
    async fn begin(&mut self, manifest: Manifest, peer: Peer, channel: u8, install: bool) -> bool {
        self.other = Some(None);
        let Some(receiver) = Receiver::start(manifest, &mut self.slot(Which::Other)) else {
            return false;
        };
        event!(
            self,
            "receiving {} for {} ({} of {} blocks held)",
            receiver.manifest().version(),
            receiver.manifest().board(),
            receiver.progress().0,
            receiver.progress().1
        );
        let complete = receiver.is_complete();
        self.incoming = Some(Incoming {
            receiver,
            peer,
            channel,
            install,
            asked: 0,
            last: Instant::now(),
            gap: Duration::from_secs(10),
            tries: 0,
        });
        if complete {
            self.finish().await;
        } else {
            self.ask().await;
        }
        true
    }

    /// Goes on with the update the other slot was receiving before the
    /// engine stepped aside. Its manifest was accepted then.
    async fn resume(&mut self, peer: Peer, channel: u8) {
        if let Some(manifest) = stored_manifest(&mut self.slot(Which::Other)) {
            let install = manifest.board() == state::board_info().env;
            self.begin(manifest, peer, channel, install).await;
        }
    }

    async fn data(&mut self, peer: Peer, message: &Message<'_>) {
        let hooks = self.hooks;
        let Some(incoming) = self.incoming.as_mut() else {
            return;
        };
        let &Message::Data { chunk, .. } = message else {
            return;
        };
        if peer != incoming.peer {
            return;
        }
        let mut slot = HookSlot {
            hooks,
            which: Which::Other,
        };
        let event = incoming.receiver.handle(message, &mut slot);
        if event != Event::Ignored {
            let now = Instant::now();
            incoming.gap = now - incoming.last;
            incoming.last = now;
            incoming.tries = 0;
        }
        match event {
            Event::Ignored => {}
            // The last chunk of the request came and the block is not
            // whole: some were lost, ask for them now.
            Event::Stored if incoming.asked >> chunk == 1 => self.ask().await,
            Event::Stored => {}
            Event::Next | Event::BlockRejected | Event::TableRejected => {
                if event != Event::Next {
                    event!(self, "{:?}", event);
                }
                self.ask().await;
            }
            Event::Complete => self.finish().await,
            Event::Failed => {
                let id = incoming.receiver.manifest().id();
                let (peer, channel) = (incoming.peer, incoming.channel);
                self.incoming = None;
                event!(self, "failed (flash, or the image is not its manifest's)");
                self.send(
                    peer,
                    channel,
                    &Message::Result {
                        id,
                        code: RESULT_FAILED,
                    },
                )
                .await;
            }
        }
    }

    async fn finish(&mut self) {
        let Some(incoming) = self.incoming.take() else {
            return;
        };
        let manifest = incoming.receiver.manifest().clone();
        let id = manifest.id();
        self.other = Some(Some(manifest.clone()));
        let code = if !incoming.install {
            event!(
                self,
                "{} for {} stored, carried",
                manifest.version(),
                manifest.board()
            );
            RESULT_HELD
        } else if (self.hooks.boot_other)() {
            event!(self, "{} stored, rebooting into it", manifest.version());
            state::request_reset(5);
            self.rebooting = true;
            RESULT_INSTALLED
        } else {
            event!(
                self,
                "{} stored, but the slot cannot be made to boot",
                manifest.version()
            );
            RESULT_FAILED
        };
        self.send(
            incoming.peer,
            incoming.channel,
            &Message::Result { id, code },
        )
        .await;
    }

    async fn serve(
        &mut self,
        peer: Peer,
        channel: u8,
        id: u32,
        stream: Stream,
        block: u16,
        chunks: u32,
    ) {
        let Some((which, manifest)) = [Which::Other, Which::Running]
            .into_iter()
            .find_map(|which| Some((which, self.held(which).filter(|held| held.id() == id)?)))
        else {
            return;
        };
        let mut slot = self.slot(which);
        for chunk in 0..32u8 {
            if chunks & (1 << chunk) == 0 {
                continue;
            }
            let mut bytes = [0u8; CHUNK_LEN];
            let Some(len) = read_chunk(&mut slot, &manifest, stream, block, chunk, &mut bytes)
            else {
                continue;
            };
            let message = Message::Data {
                id,
                stream,
                block,
                chunk,
                bytes: &bytes[..len],
            };
            if !self.send(peer, channel, &message).await {
                event!(self, "serving paused: duty cycle");
                break;
            }
            if STEP_ASIDE.load(Ordering::Relaxed) {
                break;
            }
        }
        self.served = Some(((peer, id, stream, block, chunks), state::now_ms()));
    }

    async fn offer_held(&mut self, peer: Peer, channel: u8) {
        for which in [Which::Other, Which::Running] {
            if let Some(manifest) = self.held(which) {
                self.send(peer, channel, &Message::Offer(manifest)).await;
            }
        }
    }

    async fn inbound(&mut self, inbound: Inbound) {
        let Some(message) = Message::decode(&inbound.bytes) else {
            return;
        };
        let (peer, channel) = (inbound.peer, inbound.channel);
        self.received += 1;
        if let Message::Get {
            id,
            stream,
            block,
            chunks,
        } = message
        {
            let request = (peer, id, stream, block, chunks);
            if self.served.is_some_and(|(served, until)| {
                served == request && inbound.at.wrapping_sub(until) as i32 <= 0
            }) {
                return;
            }
        }
        let may_fetch = peer == Peer::Phone || self.serving_radio();
        match message {
            Message::Offer(manifest) => self.offer(peer, channel, manifest).await,
            Message::Data { .. } => self.data(peer, &message).await,
            Message::Get {
                id,
                stream,
                block,
                chunks,
            } if may_fetch => self.serve(peer, channel, id, stream, block, chunks).await,
            Message::Query if may_fetch => self.offer_held(peer, channel).await,
            Message::Get { .. } | Message::Query => {}
            Message::Result { id, code } => {
                event!(self, "{:?} says {} about {:08x}", peer, code, id)
            }
        }
    }

    async fn control(&mut self, request: Control) {
        match request {
            Control::Check => {
                self.held(Which::Running);
                self.held(Which::Other);
            }
            Control::Offer(channel) => {
                self.serve_radio_until = Some(Instant::now() + SERVE_WINDOW);
                self.offer_held(Peer::Radio(BROADCAST), channel).await;
            }
            Control::Query(channel) => {
                self.send(Peer::Radio(BROADCAST), channel, &Message::Query)
                    .await;
            }
            Control::Stop => {
                self.incoming = None;
                self.serve_radio_until = None;
            }
        }
    }

    async fn timeout(&mut self) {
        if let Some(incoming) = self.incoming.as_mut() {
            incoming.tries = incoming.tries.saturating_add(1);
            if incoming.tries >= GIVE_UP_TRIES {
                let id = incoming.receiver.manifest().id();
                self.incoming = None;
                self.event(format_args!(
                    "update {id:08x} given up, no chunk for an hour"
                ));
                return;
            }
            self.ask().await;
        }
    }

    /// The status, short enough for one Nexus reply.
    fn publish(&self) {
        let mut text: String<300> = String::new();
        let _ = write!(
            text,
            "build {} mem {}",
            crate::BUILD_NUMBER,
            ENGINE_BYTES.load(Ordering::Relaxed)
        );
        if let Some(incoming) = &self.incoming {
            let (stored, total) = incoming.receiver.progress();
            let _ = write!(
                text,
                "\nreceiving {} {}/{} from {:?}, {} tries",
                incoming.receiver.manifest().version(),
                stored,
                total,
                incoming.peer,
                incoming.tries
            );
        }
        for (name, held) in [("running", &self.running), ("other", &self.other)] {
            let _ = match held {
                None => write!(text, "\n{name}: ?"),
                Some(None) => write!(text, "\n{name}: -"),
                Some(Some(manifest)) => write!(
                    text,
                    "\n{name}: {} {} b{}",
                    manifest.version(),
                    manifest.board(),
                    manifest.build
                ),
            };
        }
        let _ = write!(
            text,
            "\nserving {} | in {} out {} held {}",
            if self.serving_radio() { "on" } else { "off" },
            self.received,
            self.sent,
            self.held_back
        );
        if !self.last_event.is_empty() {
            let _ = write!(text, "\n{}", self.last_event.as_str());
        }
        critical_section::with(|cs| *STATUS.borrow(cs).borrow_mut() = text);
    }
}

/// `RESULT` codes.
const RESULT_INSTALLED: u8 = 0;
const RESULT_HELD: u8 = 1;
const RESULT_FAILED: u8 = 2;
const RESULT_NOT_AB: u8 = 3;
const RESULT_NOT_NEWER: u8 = 4;
const RESULT_OTHER_BOARD: u8 = 5;
const RESULT_NOT_SIGNED: u8 = 6;

/// Receives and serves updates. Does nothing on a board without slot
/// access.
///
/// The engine (a few KiB) lives on the heap and only
/// while there is something to do: as a static it would be taken from the
/// main stack of every board for good.
#[embassy_executor::task]
pub async fn task() {
    let Some(hooks) = critical_section::with(|cs| HOOKS.borrow(cs).get()) else {
        return;
    };
    let mut resume: Option<Resume> = None;
    loop {
        if resume.is_none() {
            WAKE.wait().await;
        }
        STEP_ASIDE.store(false, Ordering::Relaxed);
        STEP_ASIDE_NOW.reset();
        ALIVE.store(true, Ordering::Relaxed);
        resume = boxed_engine(hooks, resume.take()).await;
        ALIVE.store(false, Ordering::Relaxed);
        if resume.is_some() {
            // Stepped aside for a save: back when none is pending.
            Timer::after(Duration::from_millis(500)).await;
            while state::saves_pending() {
                Timer::after(Duration::from_millis(200)).await;
            }
        }
    }
}

/// The engine on the heap. Not built inside [`task`]: a local there would
/// keep the engine's size in the task's own future, a static (it cost 4 KB
/// of main stack on every board).
fn boxed_engine(
    hooks: SlotHooks,
    resume: Option<Resume>,
) -> core::pin::Pin<Box<impl core::future::Future<Output = Option<Resume>>>> {
    let engine = run(hooks, resume);
    ENGINE_BYTES.store(core::mem::size_of_val(&engine) as u32, Ordering::Relaxed);
    Box::pin(engine)
}

/// Runs until there is nothing to receive or serve (`None`), or until the
/// heap is needed elsewhere (what to go on with afterwards).
async fn run(hooks: SlotHooks, resume: Option<Resume>) -> Option<Resume> {
    let mut engine = Engine {
        hooks,
        incoming: None,
        running: None,
        other: None,
        serve_radio_until: None,
        last_event: String::new(),
        received: 0,
        sent: 0,
        held_back: 0,
        rebooting: false,
        served: None,
    };
    if let Some(resume) = resume {
        engine.serve_radio_until = resume.serve_radio_until;
        if let Some((peer, channel)) = resume.incoming {
            engine.resume(peer, channel).await;
        }
    }
    engine.publish();
    loop {
        if STEP_ASIDE.load(Ordering::Relaxed) {
            return Some(Resume {
                incoming: engine
                    .incoming
                    .as_ref()
                    .map(|incoming| (incoming.peer, incoming.channel)),
                serve_radio_until: engine.serve_radio_until,
            });
        }
        let wait = match &engine.incoming {
            Some(incoming) => incoming
                .patience()
                .checked_sub(incoming.last.elapsed())
                .unwrap_or(Duration::from_ticks(0)),
            None => IDLE,
        };
        match select4(
            INBOX.receive(),
            CONTROL.receive(),
            Timer::after(wait),
            STEP_ASIDE_NOW.wait(),
        )
        .await
        {
            Either4::First(inbound) => engine.inbound(inbound).await,
            Either4::Second(request) => engine.control(request).await,
            Either4::Third(()) if engine.incoming.is_none() && !engine.serving_radio() => {
                return None
            }
            Either4::Third(()) => engine.timeout().await,
            // The top of the loop hands over.
            Either4::Fourth(()) => {}
        }
        engine.publish();
        if engine.rebooting {
            // The reset flushes the node database, which needs heap: on a
            // board without PSRAM the engine must be gone by then (a
            // Heltec V3 panicked on a 3,424-byte allocation at this point).
            return None;
        }
    }
}
