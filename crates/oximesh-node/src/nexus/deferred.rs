// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Command replies that wait for the storage task.
//!
//! C++ `SAVE` and `DBFLUSH` write flash before replying, and the reply says
//! whether it worked. Here the storage task writes, so such a command hands
//! back an [`oximesh_nexus::Deferred`] job: its reply route waits here until
//! the storage task reports the save with [`save_finished`]. A phone reply
//! is queued at once; a mesh reply needs the radio, so it is parked and the
//! radio task is woken to send it.

use core::cell::RefCell;

use critical_section::Mutex;
use heapless::Vec;
use oximesh_crypto::ChannelKey;
use oximesh_mesh::PacketHeader;
use oximesh_nexus::commands::files::Files;
use oximesh_nexus::{Deferred, Response, Signature};
use oximesh_proto::meshtastic::MeshPacket;

use crate::state::{self, RadioCommand, SaveRequest, RADIO_COMMANDS};

macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::state::log(core::format_args!($($arg)*))
    };
}

/// Where a mesh command came from, to answer it on the same channel.
#[derive(Clone)]
pub struct MeshRoute {
    /// The command packet's header.
    pub header: PacketHeader,
    /// Channel slot the command arrived on.
    pub channel_index: u8,
    /// Key to encrypt the reply with.
    pub key: ChannelKey,
    /// Signature state of the command, shown in front of the reply.
    pub signature: Signature,
}

/// The parts of a phone command packet its reply needs.
#[derive(Clone, Copy)]
pub struct PhoneRoute {
    id: u32,
    from: u32,
    to: u32,
    channel: u8,
}

impl PhoneRoute {
    /// Remembers how to answer `request`.
    pub fn of(request: &MeshPacket) -> Self {
        Self {
            id: request.id,
            from: request.from,
            to: request.to,
            channel: request.channel,
        }
    }

    pub(crate) fn request(self) -> MeshPacket {
        let mut request = MeshPacket::default();
        request
            .set_id(self.id)
            .set_from(self.from)
            .set_to(self.to)
            .set_channel(self.channel);
        request
    }
}

/// Where to send a deferred reply.
#[derive(Clone)]
pub enum Route {
    /// The phone.
    Phone(PhoneRoute),
    /// The mesh.
    Mesh(MeshRoute),
    /// Nowhere to answer later (the MeshCore app's CLI gets one reply per
    /// command): a late reply goes to the log.
    Log,
    /// Back over LoRaWAN.
    #[cfg(feature = "jenwan")]
    JenWan,
}

impl Route {
    /// The command packet's id, for a reply's `reply_id` (0 when unknown).
    pub fn request_id(&self) -> u32 {
        match self {
            Route::Phone(route) => route.id,
            Route::Mesh(route) => route.header.id.as_u32(),
            Route::Log => 0,
            #[cfg(feature = "jenwan")]
            Route::JenWan => 0,
        }
    }
}

/// Replies waiting for the storage task. A few at most: one per command
/// sent while the previous one is still being handled.
const MAX_WAITING: usize = 4;

static WAITING: Mutex<RefCell<Vec<(Deferred, Route), MAX_WAITING>>> =
    Mutex::new(RefCell::new(Vec::new()));

/// The mesh reply ready for the radio task, and how far it has been sent.
struct Ready {
    route: MeshRoute,
    response: Response,
    next_page: usize,
}

crate::psram_cell::psram_static! {
    /// One slot, like the C++ paging buffer: a newer reply overwrites one that
    /// is not (fully) sent yet. A `Vec` of one rather than an `Option`: an
    /// empty `Vec` is all zeros, so the 2.4 KB slot lives in `.bss` and costs
    /// no flash (`None` here is not zeros and was stored in flash).
    static READY: heapless::Vec<Ready, 1> = heapless::Vec::new();
}

/// Places the reply slot now (`state::place_psram_buffers`).
pub(crate) fn place_ready() {
    READY.place();
}

/// Waits for `job` to finish, then replies via `route`. File jobs also wake
/// the storage task, which runs them.
///
/// Every command is answered (Jenny's rule): with storage unreadable there
/// is no storage task, so its jobs fail at once, and a full queue says so.
pub fn wait(job: Deferred, route: Route) {
    // `EXT` runs on the external-flash task, not on internal storage.
    // The readings come from the sensor tasks.
    let is_reading = matches!(job, Deferred::Reading(_));
    let needs_storage = !is_reading && !matches!(job, Deferred::Ext(_));
    if needs_storage && state::storage_unreadable() {
        let mut response = Response::new();
        if !matches!(job, Deferred::Files(_)) {
            job.finish(false, &mut response);
            let _ = core::fmt::Write::write_str(&mut response, "\n");
        }
        let _ = core::fmt::Write::write_str(
            &mut response,
            "OM: storage unreadable, nothing read or written (see /nexus FAULTS)",
        );
        deliver(route, &response);
        return;
    }
    let is_file_job = matches!(job, Deferred::Files(_));
    let is_ext_job = matches!(job, Deferred::Ext(_));
    let refused =
        critical_section::with(|cs| WAITING.borrow(cs).borrow_mut().push((job, route)).err());
    if let Some((_, route)) = refused {
        logln!("nexus: too many replies waiting for storage");
        let mut response = Response::new();
        let _ = core::fmt::Write::write_str(
            &mut response,
            "OM: busy, earlier commands are still waiting for storage; try again",
        );
        deliver(route, &response);
    } else if is_file_job {
        state::request_save(SaveRequest::NexusFiles);
    } else if is_ext_job {
        crate::ext_contacts::wake();
    } else if is_reading {
        crate::sensors::ask();
    }
}

/// Called by the last sensor task that was asked for a reading: answers
/// `TELEMETRY`, `ENV`, `POWER` and `SENSORS`.
#[inline(never)]
pub fn readings_done() {
    for (job, route) in take_waiting(&|job| matches!(job, Deferred::Reading(_))) {
        let Deferred::Reading(reading) = job else {
            continue;
        };
        let mut response = Response::new();
        let _ = reading.show(&mut super::NodeContext, &mut response);
        deliver(route, &response);
    }
}

/// Removes and returns the waiting jobs `pick` selects. One copy for all.
#[inline(never)]
fn take_waiting(pick: &dyn Fn(&Deferred) -> bool) -> Vec<(Deferred, Route), MAX_WAITING> {
    let mut taken = Vec::new();
    critical_section::with(|cs| {
        let mut waiting = WAITING.borrow(cs).borrow_mut();
        let mut index = 0;
        while index < waiting.len() {
            if pick(&waiting[index].0) {
                let _ = taken.push(waiting.remove(index));
            } else {
                index += 1;
            }
        }
    });
    taken
}

/// Called by the storage task after each save: answers every reply waiting
/// for it with `ok`.
pub fn save_finished(request: &SaveRequest, ok: bool) {
    let finished_by = |job: &Deferred| {
        matches!(
            (job, request),
            (Deferred::SaveVault, SaveRequest::Nexus)
                | (Deferred::Backup, SaveRequest::BackupPreferences)
                | (Deferred::Restore, SaveRequest::RestorePreferences)
                | (Deferred::FlushNodes { .. }, SaveRequest::Nodes)
        )
    };
    for (job, route) in take_waiting(&finished_by) {
        let mut response = Response::new();
        job.finish(ok, &mut response);
        deliver(route, &response);
        // C++ BLOAD reboots 5 s after a good restore.
        if ok && job == Deferred::Restore {
            crate::state::request_reset(5);
        }
    }
}

/// Called by the storage task: runs every waiting file command.
pub fn run_file_jobs(files: &mut dyn Files) {
    for (job, route) in take_waiting(&|job| matches!(job, Deferred::Files(_))) {
        let Deferred::Files(job) = job else {
            continue;
        };
        let mut response = Response::new();
        let _ = oximesh_nexus::commands::files::run(
            &job,
            files,
            &mut super::NodeContext,
            &mut response,
        );
        deliver(route, &response);
    }
}

/// Called by the board's external-flash task: answers every waiting `EXT`
/// job with what `run` returns for it.
pub fn run_ext_jobs(
    run: &mut dyn FnMut(&oximesh_nexus::commands::ext::ExtJob) -> heapless::String<200>,
) {
    for (job, route) in take_waiting(&|job| matches!(job, Deferred::Ext(_))) {
        let Deferred::Ext(job) = job else {
            continue;
        };
        let mut response = Response::new();
        let _ = core::fmt::Write::write_str(&mut response, &run(&job));
        deliver(route, &response);
    }
}

pub(crate) fn deliver(route: Route, response: &Response) {
    match route {
        Route::Phone(request) => {
            for packet in super::reply::response_packets(&request.request(), response) {
                state::queue_phone_packet(packet);
            }
        }
        Route::Mesh(route) => {
            let ready = Ready {
                route,
                response: response.clone(),
                next_page: 0,
            };
            let overwritten = critical_section::with(|cs| {
                let mut slot = READY.borrow(cs).borrow_mut();
                let overwritten = slot.pop().is_some();
                let _ = slot.push(ready);
                overwritten
            });
            if overwritten {
                logln!("nexus: unsent mesh reply overwritten by a newer one");
            }
            let _ = RADIO_COMMANDS.try_send(RadioCommand::SendDeferredReplies);
        }
        Route::Log => logln!("nexus: late reply: {}", response.reply()),
        #[cfg(feature = "jenwan")]
        Route::JenWan => crate::jenwan::answer(response),
    }
}

/// The next page of the ready mesh reply: its route, page index and text.
/// The slot empties after the last page. One page at a time, so the radio
/// task never holds the whole 2 KiB response on its stack.
pub fn next_ready_page() -> Option<(MeshRoute, usize, oximesh_nexus::Message)> {
    critical_section::with(|cs| {
        let mut slot = READY.borrow(cs).borrow_mut();
        let ready = slot.first_mut()?;
        let index = ready.next_page;
        let page = ready.response.pages(ready.route.signature).nth(index);
        match page {
            Some(message) => {
                ready.next_page += 1;
                Some((ready.route.clone(), index, message))
            }
            None => {
                slot.clear();
                None
            }
        }
    })
}
