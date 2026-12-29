// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Sending the owner's canned messages with the button (C++
//! `CannedMessageModule`, whose menus need more keys than most boards have).
//!
//! On the `SEND` page a long press opens the list. Then a short press goes to
//! the next message and a long one sends it to everybody on the channel the
//! message page shows. `[Exit]` or half a minute without a press closes it.

use heapless::{String, Vec};
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, PortNum};

use crate::state::{self, RadioCommand, RADIO_COMMANDS};

/// Rows of the page.
const ROWS: usize = 5;
/// Without a press for this long the list closes.
const IDLE_MS: u32 = 30_000;
/// How long the page says that a message went out.
const SENT_MS: u32 = 3_000;

/// The rows of the page.
pub type Lines = Vec<String<40>, ROWS>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    Closed,
    /// The message at the mark; one past the last is `[Exit]`.
    Open {
        index: usize,
        since: u32,
    },
    Sent {
        since: u32,
        queued: bool,
    },
}

/// What a press asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    /// The button does what it does on the other pages.
    NotOurs,
    Handled,
    Send(usize),
}

struct Page {
    shown: bool,
    menu: Menu,
}

static PAGE: critical_section::Mutex<core::cell::RefCell<Page>> =
    critical_section::Mutex::new(core::cell::RefCell::new(Page {
        shown: false,
        menu: Menu::Closed,
    }));

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> R {
    critical_section::with(|cs| f(&mut PAGE.borrow(cs).borrow_mut()))
}

fn split(messages: &str) -> impl Iterator<Item = &str> {
    messages
        .split('|')
        .map(str::trim)
        .filter(|message| !message.is_empty())
}

/// True when there is a message to send.
pub fn any() -> bool {
    split(&state::canned_messages()).next().is_some()
}

/// The page is the one on the screen.
pub fn set_shown(shown: bool) {
    with(|page| {
        page.shown = shown;
        if !shown {
            page.menu = Menu::Closed;
        }
    });
}

/// True while the page must stay: the list is open, or says what it did.
pub fn busy() -> bool {
    let now = state::now_ms();
    with(|page| {
        page.expire(now);
        page.menu != Menu::Closed
    })
}

/// A press of the button; true when it was for the list.
pub fn on_press(long: bool) -> bool {
    let messages = state::canned_messages();
    let count = split(&messages).count();
    let now = state::now_ms();
    match with(|page| page.press(long, count, now)) {
        Press::NotOurs => return false,
        Press::Handled => {}
        Press::Send(index) => {
            let queued = split(&messages).nth(index).is_some_and(send);
            with(|page| page.menu = Menu::Sent { since: now, queued });
        }
    }
    state::request_screen_wake();
    true
}

impl Page {
    fn expire(&mut self, now: u32) {
        let (since, limit) = match self.menu {
            Menu::Closed => return,
            Menu::Open { since, .. } => (since, IDLE_MS),
            Menu::Sent { since, .. } => (since, SENT_MS),
        };
        if now.wrapping_sub(since) >= limit {
            self.menu = Menu::Closed;
        }
    }

    fn press(&mut self, long: bool, count: usize, now: u32) -> Press {
        self.expire(now);
        if !self.shown || count == 0 {
            return Press::NotOurs;
        }
        match self.menu {
            Menu::Open { index, .. } if !long => {
                self.menu = Menu::Open {
                    index: (index + 1) % (count + 1),
                    since: now,
                };
            }
            Menu::Open { index, .. } if index < count => return Press::Send(index),
            Menu::Open { .. } => self.menu = Menu::Closed,
            _ if long => {
                self.menu = Menu::Open {
                    index: 0,
                    since: now,
                };
            }
            _ => return Press::NotOurs,
        }
        Press::Handled
    }
}

/// Sends `text` to everybody on the selected channel; false when the radio
/// queue is full.
fn send(text: &str) -> bool {
    let mut data = Data::default();
    data.set_portnum(PortNum::TextMessageApp);
    let _ = data.payload.extend_from_slice(text.as_bytes());
    let bell = state::canned_message_bell();
    if bell {
        let _ = data.payload.push(7);
    }
    let packet = MeshPacket {
        from: state::our_num(),
        to: u32::MAX,
        id: state::next_packet_id(),
        channel: state::selected_channel(),
        hop_limit: state::hop_limit(),
        want_ack: true,
        payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    let queued = RADIO_COMMANDS
        .try_send(RadioCommand::SendPacket(packet.clone()))
        .is_ok();
    if queued {
        // The app lists it with the messages it sent itself.
        state::queue_phone_packet(packet);
    }
    queued
}

/// The page.
pub fn lines() -> Lines {
    let messages = state::canned_messages();
    let menu = with(|page| page.menu);
    let channel = state::channel_name_for(state::selected_channel().into());
    lines_of(menu, &messages, &channel)
}

fn lines_of(menu: Menu, messages: &str, channel: &str) -> Lines {
    let mut lines = Lines::new();
    let mut add = |parts: &[&str]| {
        let mut line = String::new();
        for character in parts.iter().flat_map(|part| part.chars()) {
            let _ = line.push(character);
        }
        let _ = lines.push(line);
    };
    match menu {
        Menu::Closed => {
            add(&["Hold the button to"]);
            add(&["send a message to"]);
            add(&[channel]);
        }
        Menu::Sent { queued: true, .. } => add(&["Sending to ", channel]),
        Menu::Sent { queued: false, .. } => add(&["Not sent: busy"]),
        Menu::Open { index, .. } => {
            let rows = split(messages).chain(["[Exit]"]);
            // The mark stays in view.
            let first = (index + 1).saturating_sub(ROWS);
            for (row, text) in rows.enumerate().skip(first).take(ROWS) {
                add(&[if row == index { "> " } else { "  " }, text]);
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGES: &str = "Hi|Bye||Yes| No |Ok";

    fn page() -> Page {
        Page {
            shown: true,
            menu: Menu::Closed,
        }
    }

    #[test]
    fn a_long_press_opens_and_a_second_one_sends() {
        let count = split(MESSAGES).count();
        assert_eq!(count, 5);
        let mut page = page();
        assert_eq!(page.press(false, count, 0), Press::NotOurs);
        assert_eq!(page.press(true, count, 0), Press::Handled);
        assert_eq!(page.press(false, count, 1), Press::Handled);
        assert_eq!(page.press(true, count, 2), Press::Send(1));
    }

    #[test]
    fn exit_comes_after_the_last_message_and_then_the_first() {
        let mut page = page();
        page.press(true, 2, 0);
        page.press(false, 2, 0);
        page.press(false, 2, 0);
        assert_eq!(page.menu, Menu::Open { index: 2, since: 0 });
        page.press(false, 2, 0);
        assert_eq!(page.menu, Menu::Open { index: 0, since: 0 });
        page.press(false, 2, 0);
        page.press(false, 2, 0);
        assert_eq!(page.press(true, 2, 0), Press::Handled);
        assert_eq!(page.menu, Menu::Closed);
    }

    #[test]
    fn another_page_or_no_messages_leave_the_button_alone() {
        let mut page = page();
        assert_eq!(page.press(true, 0, 0), Press::NotOurs);
        page.shown = false;
        assert_eq!(page.press(true, 3, 0), Press::NotOurs);
    }

    #[test]
    fn a_forgotten_list_closes_and_sends_nothing() {
        let mut page = page();
        page.press(true, 3, 0);
        assert_eq!(page.press(true, 3, IDLE_MS), Press::Handled);
        assert_eq!(
            page.menu,
            Menu::Open {
                index: 0,
                since: IDLE_MS
            }
        );
    }

    #[test]
    fn the_mark_stays_in_view() {
        let lines = lines_of(Menu::Open { index: 5, since: 0 }, MESSAGES, "x");
        assert_eq!(lines.len(), ROWS);
        assert_eq!(lines[0], "  Bye");
        assert_eq!(lines[3], "  Ok");
        assert_eq!(lines[4], "> [Exit]");
    }
}
