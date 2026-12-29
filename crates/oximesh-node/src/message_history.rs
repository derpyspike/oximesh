// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The received texts kept over a reboot (C++ `MessageStore`).
//!
//! The twenty newest go to the file of C++, at most once an hour and before
//! a reboot. At boot they fill the screen's two message lists again.

use heapless::{Deque, String};
use oximesh_store::lfs::Files;

use crate::state;

/// C++ `messageStore("default")`.
const FILE: &str = "/Messages_default.msgs";
/// C++ `MESSAGE_HISTORY_LIMIT` on the ESP32-S3.
const LIMIT: usize = 20;
/// C++ `MAX_MESSAGE_SIZE`, its closing zero included.
const TEXT: usize = 220;
/// C++ `StoredMessageRecord`.
const RECORD: usize = HEAD + TEXT;
const HEAD: usize = 4 + 4 + 1 + 4 + 1 + 1 + 1 + 1 + 2;
const FILE_MAX: usize = 1 + LIMIT * RECORD;
/// C++ `AckStatus::ACKED`, which it gives to every received text.
const ACKED: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Message {
    /// Epoch, or seconds since boot when `boot_relative`.
    time: u32,
    from: u32,
    to: u32,
    channel: u8,
    boot_relative: bool,
    ack: u8,
    signed: bool,
    text: String<TEXT>,
}

/// Oldest first.
struct Store {
    list: Deque<Message, LIMIT>,
    dirty: bool,
}

crate::psram_cell::psram_static! {
    static STORE: Store = Store {
        list: Deque::new(),
        dirty: false,
    };
}

/// Makes the room for the messages at boot.
pub fn place() {
    STORE.place();
}

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    critical_section::with(|cs| f(&mut STORE.borrow(cs).borrow_mut()))
}

/// A text the screen just listed.
pub fn on_text(from: u32, to: u32, channel: u8, signed: bool, text: &str) {
    let epoch = state::epoch_now();
    let message = Message {
        time: epoch.unwrap_or_else(|| embassy_time::Instant::now().as_secs() as u32),
        from,
        to,
        channel,
        boot_relative: epoch.is_none(),
        ack: ACKED,
        signed,
        text: fitting(text),
    };
    with(|store| store.push(message));
}

/// The start of `text` that fits a record.
fn fitting(text: &str) -> String<TEXT> {
    let mut out = String::new();
    // Like C++, which reads the record as a C string.
    for character in text.chars().take_while(|&character| character != '\0') {
        if out.len() + character.len_utf8() >= TEXT || out.push(character).is_err() {
            break;
        }
    }
    out
}

/// Asks for a save if anything changed since the last one.
pub fn flush_if_dirty() -> bool {
    let dirty = with(|store| core::mem::take(&mut store.dirty));
    if dirty {
        state::request_save(state::SaveRequest::Messages);
    }
    dirty
}

/// Reads the file at boot and fills the screen's lists.
pub fn load(files: &mut dyn Files) {
    let mut bytes = alloc::vec![0; FILE_MAX];
    let Some(len) = files.read(FILE, &mut bytes) else {
        return;
    };
    let list = decode_file(&bytes[..len.min(FILE_MAX)]);
    state::log(format_args!("messages: {} restored", list.len()));
    // A file of C++ has our own texts too; the screen lists received ones.
    let us = state::our_num();
    for message in list.iter().filter(|message| message.from != us) {
        if message.to == u32::MAX {
            state::restore_channel_message(message.from, &message.text, message.channel);
        } else {
            state::restore_direct_message(message.from, &message.text);
        }
    }
    with(|store| {
        // What arrived while the file was read is newer.
        let new = core::mem::replace(&mut store.list, list);
        for message in new {
            store.push(message);
        }
    });
}

/// Writes the file.
pub fn save(files: &mut dyn Files) -> bool {
    let mut bytes = alloc::vec::Vec::with_capacity(FILE_MAX);
    with(|store| encode_file(&store.list, &mut bytes));
    files.write(FILE, &bytes)
}

impl Store {
    fn push(&mut self, message: Message) {
        if self.list.is_full() {
            self.list.pop_front();
        }
        let _ = self.list.push_back(message);
        self.dirty = true;
    }
}

fn encode_file(list: &Deque<Message, LIMIT>, out: &mut alloc::vec::Vec<u8>) {
    out.push(list.len() as u8);
    for message in list {
        let direct = message.to != u32::MAX;
        out.extend_from_slice(&message.time.to_le_bytes());
        out.extend_from_slice(&message.from.to_le_bytes());
        out.push(message.channel);
        out.extend_from_slice(&message.to.to_le_bytes());
        out.push(message.boot_relative.into());
        out.push(message.ack);
        out.push(direct.into());
        out.push(message.signed.into());
        out.extend_from_slice(&(message.text.len() as u16).to_le_bytes());
        out.extend_from_slice(message.text.as_bytes());
        out.resize(out.len() + TEXT - message.text.len(), 0);
    }
}

fn decode_file(bytes: &[u8]) -> Deque<Message, LIMIT> {
    let mut list = Deque::new();
    let Some((&count, records)) = bytes.split_first() else {
        return list;
    };
    for record in records.chunks_exact(RECORD).take(count.into()) {
        // The list holds as many as the file has.
        let _ = list.push_back(decode_record(record));
    }
    list
}

fn decode_record(record: &[u8]) -> Message {
    let word = |at: usize| u32::from_le_bytes(core::array::from_fn(|index| record[at + index]));
    let text = &record[HEAD..];
    let end = text.iter().position(|&byte| byte == 0).unwrap_or(TEXT);
    // C++ cuts a long text at a byte, maybe inside a character.
    let text = match core::str::from_utf8(&text[..end]) {
        Ok(text) => text,
        Err(error) => core::str::from_utf8(&text[..error.valid_up_to()]).unwrap_or(""),
    };
    Message {
        time: word(0),
        from: word(4),
        channel: record[8],
        to: word(9),
        boot_relative: record[13] != 0,
        ack: record[14],
        signed: record[16] != 0,
        text: fitting(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(from: u32, to: u32, text: &str) -> Message {
        Message {
            time: 1_798_135_509,
            from,
            to,
            channel: 1,
            boot_relative: false,
            ack: ACKED,
            signed: true,
            text: fitting(text),
        }
    }

    fn store() -> Store {
        Store {
            list: Deque::new(),
            dirty: false,
        }
    }

    #[test]
    fn the_newest_twenty_survive_the_file() {
        let mut store = store();
        for from in 1..=22 {
            store.push(message(from, u32::MAX, "hola ñ"));
        }
        assert!(store.dirty);
        let mut bytes = std::vec::Vec::new();
        encode_file(&store.list, &mut bytes);
        assert_eq!(bytes.len(), FILE_MAX);
        let list = decode_file(&bytes);
        assert_eq!(list, store.list);
        assert_eq!(list.front().unwrap().from, 3);
    }

    #[test]
    fn a_record_has_the_bytes_of_cpp() {
        let mut store = store();
        store.push(message(0x1122_3344, 0x5566_7788, "hey"));
        let mut bytes = std::vec::Vec::new();
        encode_file(&store.list, &mut bytes);
        assert_eq!(bytes.len(), 240);
        assert_eq!(
            bytes[5..23],
            [
                0x44, 0x33, 0x22, 0x11, 1, 0x88, 0x77, 0x66, 0x55, 0, ACKED, 1, 1, 3, 0, b'h',
                b'e', b'y'
            ]
        );
    }

    #[test]
    fn a_cut_file_and_a_cut_character_do_no_harm() {
        let mut store = store();
        store.push(message(1, u32::MAX, "uno"));
        store.push(message(2, u32::MAX, "dos"));
        let mut bytes = std::vec::Vec::new();
        encode_file(&store.list, &mut bytes);
        assert_eq!(decode_file(&bytes[..bytes.len() - 1]).len(), 1);
        assert_eq!(decode_file(&[]).len(), 0);
        // The first byte of a two-byte character is all that is left.
        bytes[1 + HEAD + 3] = 0xC3;
        assert_eq!(decode_file(&bytes).front().unwrap().text, "uno");
        let long = "ñ".repeat(150);
        assert_eq!(fitting(&long).len(), 218);
    }
}
