// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Command replies, shaped like C++ Nexus replies.
//!
//! A command answers with up to two parts:
//!
//! - **The reply:** one text message, written with `write!`/[`Response::line`].
//!   Like the C++ 200-byte `replyMsg`, it is cut quietly at
//!   [`MAX_REPLY_BODY`] bytes. When sent it gets the signature prefix of the
//!   command packet (🔒/🟢/🟠/🔴) if that still fits.
//! - **The report:** optional paged output for lists that do not fit one
//!   message. [`Response::start_report`] writes the `OM <title>:` header, and
//!   [`Response::report`] the lines. When sent, the whole text is cut into
//!   `P<n>: ` messages, never inside a UTF-8 character.
//!
//! A command that wants a report usually also writes a short reply such as
//! `OM: Paging help categories...`, as C++ does.
//!
//! A report longer than one window ([`MAX_REPORT`] bytes, C++ `paging_buf`)
//! is sent window by window, as C++ `PagingWindow` does: the sender runs
//! the command again with [`Response::window`], the report skips what was
//! sent already, and the page numbers carry on.

use core::fmt::{self, Write as _};

use heapless::{String, Vec};

use crate::error::CommandError;

/// Longest reply text in bytes (C++ `NEXUS_MAX_REPLY_BODY`).
pub const MAX_REPLY_BODY: usize = 199;

/// Report text kept in RAM (C++ `paging_buf`, minus its 4 spare bytes).
pub const MAX_REPORT: usize = 2044;

/// Most messages one response can turn into: the reply and the report pages.
pub const MAX_MESSAGES: usize = 16;

/// One outgoing text message.
pub type Message = String<MAX_REPLY_BODY>;

/// Signature state of the command packet, shown in front of the reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signature {
    /// No signature on the packet. Every phone-local command is unsigned.
    Unsigned,
    /// A signature that failed to verify.
    Invalid,
    /// A valid signature from a key we do not trust.
    Verified,
    /// A valid signature from a trusted (admin) key.
    Trusted,
}

impl Signature {
    /// The emoji and space C++ puts in front of the reply.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Unsigned => "🔴 ",
            Self::Invalid => "🟠 ",
            Self::Verified => "🟢 ",
            Self::Trusted => "🔒 ",
        }
    }
}

/// Work a command handed to another task, whose result is the reply. C++
/// does this work before replying; OxiMesh's storage runs in its own task,
/// so the reply follows when the storage task reports back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deferred {
    /// `SAVE`: write `/nexus.bin` and read it back.
    SaveVault,
    /// `BSAVE`: copy the config files to the flash backup.
    Backup,
    /// `BLOAD`: restore them; the node reboots on success.
    Restore,
    /// `DBFLUSH`: write the node database; `freeze_flags` as when asked.
    FlushNodes {
        /// FREEZE flags at the time of the command.
        freeze_flags: u8,
    },
    /// A filesystem command, run by the storage task with
    /// [`crate::commands::files::run`].
    Files(crate::commands::files::FileJob),
    /// An `EXT` command, run by the board's external-flash task.
    Ext(crate::commands::ext::ExtJob),
    /// A command that shows a reading, once the sensors have been read.
    Reading(crate::commands::hardware::Reading),
}

impl Deferred {
    /// Writes the C++ reply for a save job's result. The other jobs write
    /// their own reply when they run.
    pub fn finish(&self, ok: bool, out: &mut Response) {
        let _ = match self {
            Deferred::SaveVault if ok => write!(out.reply, "OM: Nexus vault saved and verified."),
            Deferred::SaveVault => write!(out.reply, "OM: SAVE failed. Previous vault preserved."),
            Deferred::Backup if ok => write!(out.reply, "OM: Config snapshot saved to Flash."),
            Deferred::Backup => write!(out.reply, "OM: BSAVE Error - Flash write failed."),
            Deferred::Restore if ok => write!(out.reply, "OM: Config restored. Rebooting..."),
            Deferred::Restore => {
                write!(out.reply, "OM: BLOAD Error - Backup not found or invalid.")
            }
            Deferred::Files(_) | Deferred::Ext(_) | Deferred::Reading(_) => Ok(()),
            Deferred::FlushNodes { freeze_flags } => {
                let flag = |bit: u8| u8::from(freeze_flags & bit != 0);
                write!(
                    out.reply,
                    "OM: DBFLUSH {} (freeze flags unchanged: nodedb={} warm={} device={} config={}).",
                    if ok { "OK" } else { "FAILED" },
                    flag(0x01),
                    flag(0x02),
                    flag(0x04),
                    flag(0x08)
                )
            }
        };
    }
}

/// A command's reply and optional report.
#[derive(Clone, Debug, Default)]
pub struct Response {
    reply: Text<MAX_REPLY_BODY>,
    report: Report,
    deferred: Option<Deferred>,
    first_page: u16,
    redirect: Option<Redirect>,
    bare: bool,
    answered_elsewhere: bool,
    silent: bool,
}

/// Where `R`/`REDIRECT` sends the reply instead of back to the requester
/// (C++ re-runs the command with a mock packet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Redirect {
    /// A node for a DM on channel 0, or broadcast (`0xFFFFFFFF`).
    pub to: u32,
    /// Channel slot of the reply.
    pub channel: u8,
}

impl Response {
    /// Creates an empty response.
    pub const fn new() -> Self {
        Self {
            reply: Text::new(),
            report: Report::new(0),
            deferred: None,
            first_page: 1,
            redirect: None,
            bare: false,
            answered_elsewhere: false,
            silent: false,
        }
    }

    /// A response for a later report window: the first `skip` report bytes
    /// were sent already, and the pages go on from `first_page`. Only the
    /// first window sends the reply.
    pub const fn window(skip: usize, first_page: u16) -> Self {
        Self {
            reply: Text::new(),
            report: Report::new(skip),
            deferred: None,
            first_page,
            redirect: None,
            bare: false,
            answered_elsewhere: false,
            silent: false,
        }
    }

    /// Where the next report window starts (bytes to skip, first page),
    /// when the report did not fit this one.
    pub fn next_window(&self) -> Option<(usize, u16)> {
        if self.report.produced <= self.report.skip + self.report.text.len() {
            return None;
        }
        let pages = self.report_pages().count() as u16;
        Some((
            self.report.skip + self.report.text.len(),
            self.first_page + pages,
        ))
    }

    /// Marks the reply as coming later, from `job`'s result.
    pub fn defer(&mut self, job: Deferred) {
        self.deferred = Some(job);
    }

    /// Sends the reply without the signature emoji, as C++ answers from a
    /// callback (`sendReply`, e.g. a TRACE result).
    pub fn set_bare(&mut self) {
        self.bare = true;
    }

    /// The command answered by its own message (C++ `CLIENTSCAN` sends its
    /// start text itself), so an empty reply is not a silent command.
    pub fn set_answered_elsewhere(&mut self) {
        self.answered_elsewhere = true;
    }

    /// Whether the command answered by its own message.
    pub fn answered_elsewhere(&self) -> bool {
        self.answered_elsewhere
    }

    /// The command stays silent on purpose, as C++ does (a signal report
    /// for our own broadcast): no "done" goes out for it.
    pub fn set_silent(&mut self) {
        self.silent = true;
    }

    /// Whether the command chose to stay silent.
    pub fn is_silent(&self) -> bool {
        self.silent
    }

    /// Sends the reply to `redirect` instead of the requester.
    pub fn set_redirect(&mut self, redirect: Redirect) {
        self.redirect = Some(redirect);
    }

    /// Where the reply goes instead of the requester, if redirected.
    pub fn redirect(&self) -> Option<Redirect> {
        self.redirect
    }

    /// The job whose result is still to be replied, if any.
    pub fn deferred(&self) -> Option<&Deferred> {
        self.deferred.as_ref()
    }

    /// The reply text, without the signature prefix.
    pub fn reply(&self) -> &str {
        self.reply.as_str()
    }

    /// The report text, including its `OM <title>:` header.
    pub fn report_text(&self) -> &str {
        self.report.text.as_str()
    }

    /// True when the command produced nothing to send.
    pub fn is_empty(&self) -> bool {
        self.reply.is_empty() && self.report.text.is_empty()
    }

    /// Appends one line to the reply. Text past the reply limit is dropped,
    /// as in C++, so this never fails; the `Result` keeps handlers uniform.
    pub fn line(&mut self, text: &str) -> Result<(), CommandError> {
        let _ = writeln!(self.reply, "{text}");
        Ok(())
    }

    /// Starts the paged report with its `OM <title>:` header line.
    pub fn start_report(&mut self, title: &str) {
        let _ = writeln!(self.report, "OM {title}:");
    }

    /// The report text, for `write!`. Text past [`MAX_REPORT`] is dropped.
    pub fn report(&mut self) -> &mut impl fmt::Write {
        &mut self.report
    }

    /// The messages to send: the prefixed reply, then the report pages.
    pub fn messages(&self, signature: Signature) -> Vec<Message, MAX_MESSAGES> {
        self.pages(signature).collect()
    }

    /// The same messages, built one at a time: senders deep in the radio
    /// path keep one page (200 B) on the stack instead of all 16 (3.3 KiB).
    pub fn pages(&self, signature: Signature) -> impl Iterator<Item = Message> + '_ {
        let reply = (!self.reply.is_empty() && self.report.skip == 0).then(|| {
            let prefix = if self.bare { "" } else { signature.prefix() };
            prefixed_reply(self.reply.as_str(), prefix)
        });
        reply
            .into_iter()
            .chain(self.report_pages())
            .take(MAX_MESSAGES)
    }

    /// The `P<n>: ` pages of this window's report.
    fn report_pages(&self) -> impl Iterator<Item = Message> + '_ {
        let mut rest = self.report.text.as_str();
        let mut page = self.first_page;
        core::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            let mut message = Message::new();
            let _ = write!(message, "P{page}: ");
            page += 1;
            let take = floor_char_boundary(rest, MAX_REPLY_BODY - message.len());
            let _ = message.push_str(&rest[..take]);
            rest = &rest[take..];
            Some(message)
        })
    }
}

impl fmt::Write for Response {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.reply.write_str(text)
    }
}

/// The reply with the signature prefix, when both fit in one C++ reply
/// buffer (`NEXUS_MAX_REPLY`, 200 bytes with its terminator).
fn prefixed_reply(reply: &str, prefix: &str) -> Message {
    // Handlers end lines with `writeln!`; C++ replies carry no final newline.
    let reply = reply.trim_end_matches('\n');
    let mut message = Message::new();
    if reply.len() + prefix.len() < MAX_REPLY_BODY + 1 {
        let _ = message.push_str(prefix);
    }
    let _ = message.push_str(&reply[..floor_char_boundary(reply, MAX_REPLY_BODY - message.len())]);
    message
}

/// [`floor_char_boundary`] for other crates.
pub fn floor_char_boundary_pub(text: &str, max: usize) -> usize {
    floor_char_boundary(text, max)
}

/// The largest length `<= max` that does not split a UTF-8 character.
pub(crate) fn floor_char_boundary(text: &str, max: usize) -> usize {
    if text.len() <= max {
        return text.len();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// One report window (C++ `PagingWindow`): the bytes after `skip`, as many
/// as fit, and a count of everything the command produced.
#[derive(Clone, Debug, Default)]
struct Report {
    text: String<MAX_REPORT>,
    skip: usize,
    produced: usize,
    full: bool,
}

impl Report {
    const fn new(skip: usize) -> Self {
        Self {
            text: String::new(),
            skip,
            produced: 0,
            full: false,
        }
    }
}

impl fmt::Write for Report {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let start = self.produced;
        self.produced += text.len();
        if self.full || self.produced <= self.skip {
            return Ok(());
        }
        // Window starts are character boundaries of the whole report.
        let from = self.skip.saturating_sub(start);
        let part = text.get(from..).unwrap_or("");
        let room = MAX_REPORT - self.text.len();
        let take = floor_char_boundary(part, room);
        let _ = self.text.push_str(&part[..take]);
        if take < part.len() {
            self.full = true;
        }
        Ok(())
    }
}

/// Text that keeps what fits and quietly drops the rest, like `snprintf`.
#[derive(Clone, Debug, Default)]
struct Text<const N: usize>(String<N>);

impl<const N: usize> Text<N> {
    const fn new() -> Self {
        Self(String::new())
    }

    fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<const N: usize> fmt::Write for Text<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let room = N - self.0.len();
        let _ = self.0.push_str(&text[..floor_char_boundary(text, room)]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;

    #[test]
    fn reply_gets_the_signature_prefix() {
        let mut response = Response::new();
        write!(response, "OM UPTIME: 0d 0h 1m 2s").unwrap();
        let messages = response.messages(Signature::Unsigned);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].as_str(), "🔴 OM UPTIME: 0d 0h 1m 2s");
        assert_eq!(
            response.messages(Signature::Trusted)[0].as_str(),
            "🔒 OM UPTIME: 0d 0h 1m 2s"
        );
    }

    #[test]
    fn a_long_reply_is_cut_quietly_and_loses_the_prefix() {
        let mut response = Response::new();
        write!(response, "{}", "x".repeat(300)).unwrap();
        assert_eq!(response.reply().len(), MAX_REPLY_BODY);
        let message = &response.messages(Signature::Unsigned)[0];
        assert_eq!(message.as_str(), "x".repeat(MAX_REPLY_BODY));
    }

    #[test]
    fn the_prefix_is_kept_while_it_fits() {
        let mut response = Response::new();
        let body = "y".repeat(MAX_REPLY_BODY - "🔴 ".len());
        write!(response, "{body}").unwrap();
        let message = &response.messages(Signature::Unsigned)[0];
        assert_eq!(message.as_str(), StdString::from("🔴 ") + &body);
    }

    #[test]
    fn a_report_is_sent_as_numbered_pages_after_the_reply() {
        let mut response = Response::new();
        response.line("OM: Paging neighbors to mesh...").unwrap();
        response.start_report("Neighbors (0-hop)");
        for index in 0..40 {
            write!(response.report(), "{index:08x}:Node({index}) ").unwrap();
        }
        let messages = response.messages(Signature::Unsigned);
        assert_eq!(messages[0].as_str(), "🔴 OM: Paging neighbors to mesh...");
        assert!(messages[1].starts_with("P1: OM Neighbors (0-hop):\n"));
        assert!(messages[2].starts_with("P2: "));
        assert!(messages.iter().all(|m| m.len() <= MAX_REPLY_BODY));
        let joined: StdString = messages[1..]
            .iter()
            .map(|m| m.split_once(": ").unwrap().1)
            .collect();
        assert_eq!(joined, response.report_text());
    }

    #[test]
    fn pages_never_split_a_character() {
        let mut response = Response::new();
        response.start_report("X");
        for _ in 0..200 {
            write!(response.report(), "é").unwrap();
        }
        for message in response.messages(Signature::Unsigned) {
            assert!(core::str::from_utf8(message.as_bytes()).is_ok());
        }
    }

    #[test]
    fn an_empty_response_sends_nothing() {
        assert!(Response::new().messages(Signature::Unsigned).is_empty());
    }

    #[test]
    fn long_reports_come_in_windows() {
        // A report about 5 KB long, with multi-byte characters across the
        // window edges.
        fn render(out: &mut Response) {
            out.start_report("Long");
            for line in 0..200 {
                let _ = writeln!(out.report(), "line {line:03} ✓ abcdefghij");
            }
            let _ = write!(out, "OM: Paging long...");
        }
        let mut full = StdString::new();
        let mut response = Response::new();
        render(&mut response);
        let mut pages = 0u16;
        let mut windows = 0;
        loop {
            windows += 1;
            full.push_str(response.report_text());
            let messages = response.messages(Signature::Unsigned);
            if windows == 1 {
                assert_eq!(messages[0].as_str(), "🔴 OM: Paging long...");
            } else {
                assert!(messages[0].starts_with(&std::format!("P{}: ", pages + 1)));
            }
            pages += messages.iter().filter(|m| m.starts_with('P')).count() as u16;
            let Some((skip, first)) = response.next_window() else {
                break;
            };
            assert_eq!(first, pages + 1);
            response = Response::window(skip, first);
            render(&mut response);
        }
        assert_eq!(windows, 3);
        let mut expected = StdString::from("OM Long:\n");
        for line in 0..200 {
            expected.push_str(&std::format!("line {line:03} ✓ abcdefghij\n"));
        }
        assert_eq!(full, expected);
    }
}
