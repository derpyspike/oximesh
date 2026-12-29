// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Reports longer than one window (C++ `PagingWindow`).
//!
//! A command's report keeps one 2 KiB window in RAM. When the command
//! produced more, the next window is rendered later by running the same
//! command again with [`Response::window`], skipping what was sent, as C++
//! re-runs the command for each window. One continuation at a time: a new
//! long reply replaces an unfinished one, as C++ has one paging state.

use core::cell::RefCell;

use crate::slot::Slot;

use critical_section::Mutex;
use heapless::String;
use oximesh_nexus::{commands, CommandTable, Origin, Response};

use super::deferred::Route;
use crate::state;

/// Pages go out 2 s apart (C++ `paging_next_send`).
const PAGE_GAP_MS: u32 = 2_000;
/// Later windows reach the phone one page at a time: its event queue
/// holds 8 packets, a window up to 11 pages.
const PHONE_PAGE_GAP_MS: u32 = 500;

struct Continuation {
    /// The command text as received, to run it again.
    text: String<240>,
    origin: Origin,
    route: Route,
    skip: usize,
    first_page: u16,
    /// Next page of this window, for the phone (sent one at a time).
    page: usize,
    due_ms: u32,
}

static PAGING: Mutex<RefCell<Slot<Continuation>>> = Mutex::new(RefCell::new(Slot::new()));

/// After a response was sent: when its report did not fit, remembers how
/// to send the rest. `sent_after_ms` is when the last page of this window
/// leaves, counted from now.
pub fn start(text: &str, origin: Origin, route: Route, response: &Response, sent_after_ms: u32) {
    let Some((skip, first_page)) = response.next_window() else {
        return;
    };
    let Ok(text) = String::try_from(text) else {
        return;
    };
    // A mesh window starts after a random reply delay of up to the vault's
    // broadcast-delay maximum; wait that out too so windows never overlap.
    let jitter_ms = match route {
        Route::Mesh(_) => state::with_nexus_vault(|vault| {
            u32::from(vault.u16(oximesh_store::nexus_vault::fields::BROADCAST_DELAY_MAX_S)) * 1000
        }),
        _ => 0,
    };
    let continuation = Continuation {
        text,
        origin,
        route,
        skip,
        first_page,
        page: 0,
        due_ms: state::now_ms().wrapping_add(sent_after_ms + jitter_ms + PAGE_GAP_MS),
    };
    critical_section::with(|cs| PAGING.borrow(cs).borrow_mut().set(continuation));
}

/// After the phone session queued the first `sent` pages of a local
/// command's response: the rest of the window, and later windows, follow
/// one page at a time.
pub fn start_phone(
    request: &oximesh_proto::meshtastic::MeshPacket,
    response: &Response,
    sent: usize,
) {
    let total = response.pages(oximesh_nexus::Signature::Unsigned).count();
    let Some(oximesh_proto::meshtastic::MeshPacket_::PayloadVariant::Decoded(data)) =
        &request.payload_variant
    else {
        return;
    };
    let Ok(text) = core::str::from_utf8(data.payload.as_slice()) else {
        return;
    };
    let route = Route::Phone(super::deferred::PhoneRoute::of(request));
    if sent >= total {
        start(text, Origin::Local, route, response, 0);
        return;
    }
    let Ok(text) = String::try_from(text) else {
        return;
    };
    let continuation = Continuation {
        text,
        origin: Origin::Local,
        route,
        skip: 0,
        first_page: 1,
        page: sent,
        due_ms: state::now_ms().wrapping_add(PHONE_PAGE_GAP_MS),
    };
    critical_section::with(|cs| PAGING.borrow(cs).borrow_mut().set(continuation));
}

/// When the next window of a long report is due, renders and sends it.
/// Called from the radio loop's tick; out of line so its 2 KiB response
/// does not sit in the radio loop's frame.
#[inline(never)]
pub fn tick(now: u32) {
    let due = critical_section::with(|cs| {
        let mut slot = PAGING.borrow(cs).borrow_mut();
        match slot.as_ref() {
            Some(next) if (now.wrapping_sub(next.due_ms) as i32) >= 0 => slot.take(),
            _ => None,
        }
    });
    let Some(next) = due else {
        return;
    };
    let Some(invocation) = oximesh_nexus::invocation::parse(&next.text) else {
        return;
    };
    let table = CommandTable::new(commands::COMMANDS);
    let mut response = Response::window(next.skip, next.first_page);
    let _ = table.dispatch(
        &invocation,
        next.origin,
        &mut super::NodeContext,
        &mut response,
    );
    match &next.route {
        Route::Mesh(_) => {
            // The radio task queues the whole window, pages 2 s apart.
            let pages = response.pages(oximesh_nexus::Signature::Unsigned).count() as u32;
            super::deferred::deliver(next.route.clone(), &response);
            start(
                &next.text,
                next.origin,
                next.route,
                &response,
                pages.saturating_sub(1) * PAGE_GAP_MS,
            );
        }
        Route::Log => {}
        #[cfg(feature = "jenwan")]
        Route::JenWan => {}
        Route::Phone(request) => {
            let page = response
                .pages(oximesh_nexus::Signature::Unsigned)
                .nth(next.page);
            match page {
                Some(text) => {
                    let packet = super::reply::text_packet(&request.request(), &text);
                    state::queue_phone_packet(packet);
                    let mut next = next;
                    next.page += 1;
                    next.due_ms = now.wrapping_add(PHONE_PAGE_GAP_MS);
                    critical_section::with(|cs| PAGING.borrow(cs).borrow_mut().set(next));
                }
                // This window is out: on to the next one, if any.
                None => start(&next.text, next.origin, next.route, &response, 0),
            }
        }
    }
}
