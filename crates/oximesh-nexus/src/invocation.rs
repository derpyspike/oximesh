// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Nexus invocation parsing.
//!
//! The C++ firmware accepts several roots and target suffixes. OxiMesh keeps
//! the same shape:
//!
//! ```text
//! /nexus <cmd>              broadcast
//! /nexus-local <cmd>        local interface only
//! /nexus-device !id <cmd>   targeted node id
//! /nexus-node SHORT <cmd>   targeted short name
//! /nexus-mac 1a2b <cmd>     targeted MAC suffix
//! /nexus-group grp <cmd>    group
//! /jent, /jentastic, /jt    equivalent roots
//! ```

use crate::args::parse_hex_u32;
use crate::command::Origin;

/// Command root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    /// `/nexus`
    Nexus,
    /// `/jent`
    Jent,
    /// `/jentastic`
    Jentastic,
    /// `/jt`
    Jt,
}

/// Where an invocation is addressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// No suffix: a mesh broadcast command.
    Broadcast,
    /// `-local`: phone/local interface only.
    Local,
    /// `-device !id`.
    Device(u32),
    /// `-node SHORT`.
    Node(&'a str),
    /// `-mac 1a2b`.
    Mac(u16),
    /// `-group NAME`.
    Group(&'a str),
}

/// One parsed command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invocation<'a> {
    /// Root the operator used.
    pub root: Root,
    /// Target suffix.
    pub target: Target<'a>,
    /// Command token, uppercased only for comparison by handlers.
    pub command: &'a str,
    /// Unparsed arguments after the command token.
    pub args: &'a str,
    /// The command token and its arguments as typed, for error replies.
    pub line: &'a str,
    /// Where the command really came from. `parse` says `Mesh`; the command
    /// table sets the dispatch origin, so a nested command (FW, R, MACRO)
    /// inherits it and can never become local by its text alone.
    pub origin: Origin,
}

impl<'a> Invocation<'a> {
    /// True when this invocation is a local/phone command.
    pub fn is_local(&self) -> bool {
        matches!(self.target, Target::Local)
    }

    /// True when this invocation came from the local interface or is addressed
    /// to this node.
    pub fn is_local_or_targeted(&self) -> bool {
        !matches!(self.target, Target::Broadcast | Target::Group(_))
    }
}

/// Roots in longest-first order so `/jentastic` wins over `/jent`.
const ROOTS: &[(&str, Root)] = &[
    ("jentastic", Root::Jentastic),
    ("nexus", Root::Nexus),
    ("jent", Root::Jent),
    ("jt", Root::Jt),
];

/// Parses a Nexus command line, returning `None` when it is not an invocation.
pub fn parse(text: &str) -> Option<Invocation<'_>> {
    // C++ roots carry the slash (`/nexus`, `/jt`, ...): chat that merely
    // starts with "nexus" is not a command (review NX-06).
    let text = text.trim().strip_prefix('/')?;
    let (root, rest) = split_root(text)?;

    // The target suffix must follow the root directly, as C++
    // `matchTargetedCmd`: `/nexus -local X` is not a local command (NX-02).
    let mut rest = rest;
    let mut target = Target::Broadcast;

    if let Some(after) = strip_suffix(rest, "-local") {
        target = Target::Local;
        rest = after.trim_start();
    } else if let Some(after) = strip_suffix(rest, "-device") {
        let (id, after) = take_token(after)?;
        target = Target::Device(parse_node_id(id)?);
        rest = after.trim_start();
    } else if let Some(after) = strip_suffix(rest, "-node") {
        let (node, after) = take_token(after)?;
        target = Target::Node(node);
        rest = after.trim_start();
    } else if let Some(after) = strip_suffix(rest, "-mac") {
        let (mac, after) = take_token(after)?;
        let mac = parse_hex_u32(mac).ok()?;
        target = Target::Mac(u16::try_from(mac).ok()?);
        rest = after.trim_start();
    } else if let Some(after) = strip_suffix(rest, "-group") {
        let (group, after) = take_token(after)?;
        target = Target::Group(group);
        rest = after.trim_start();
    } else {
        rest = rest.trim_start();
    }

    let (command, args) = take_token(rest).unwrap_or(("", ""));
    Some(Invocation {
        root,
        target,
        command,
        args: args.trim_start(),
        line: rest.trim(),
        origin: Origin::Mesh,
    })
}

fn split_root(text: &str) -> Option<(Root, &str)> {
    for (name, root) in ROOTS {
        let Some(prefix) = text.get(..name.len()) else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case(name) {
            continue;
        }
        let rest = &text[name.len()..];
        if rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with('-') {
            return Some((*root, rest));
        }
    }
    None
}

fn strip_suffix<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let prefix = text.get(..suffix.len())?;
    if !prefix.eq_ignore_ascii_case(suffix) {
        return None;
    }
    let rest = &text[suffix.len()..];
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest)
    } else {
        None
    }
}

fn take_token(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if text.is_empty() {
        return None;
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    Some((&text[..end], &text[end..]))
}

fn parse_node_id(token: &str) -> Option<u32> {
    let token = token.strip_prefix('!').unwrap_or(token);
    u32::from_str_radix(token, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::{parse, Root, Target};

    #[test]
    fn parses_roots_and_targets() {
        let invocation = parse("/nexus INFO").unwrap();
        assert_eq!(invocation.root, Root::Nexus);
        assert_eq!(invocation.target, Target::Broadcast);
        assert_eq!(invocation.command, "INFO");
        assert_eq!(invocation.args, "");

        let invocation = parse("/jent-local TIER STATUS").unwrap();
        assert_eq!(invocation.root, Root::Jent);
        assert_eq!(invocation.target, Target::Local);
        assert_eq!(invocation.command, "TIER");
        assert_eq!(invocation.args, "STATUS");

        // C++ roots carry the slash; chat starting with a root word is no
        // command (review NX-06), and a suffix must follow the root directly.
        assert!(parse("jentastic-device !1b2c3de4 FIREWALL").is_none());
        assert!(parse("nexus is down again").is_none());
        let spaced = parse("/nexus -local SETADSB ON").unwrap();
        assert_eq!(spaced.target, Target::Broadcast);
        assert_eq!(spaced.command, "-local");

        let invocation = parse("/jentastic-device !1b2c3de4 FIREWALL").unwrap();
        assert_eq!(invocation.root, Root::Jentastic);
        assert_eq!(invocation.target, Target::Device(0x1b2c_3de4));
        assert_eq!(invocation.command, "FIREWALL");

        let invocation = parse("/nexus-node JNT1 INFO").unwrap();
        assert_eq!(invocation.target, Target::Node("JNT1"));
        assert_eq!(invocation.command, "INFO");

        let invocation = parse("/nexus-mac 1A2B INFO").unwrap();
        assert_eq!(invocation.target, Target::Mac(0x1a2b));

        let invocation = parse("/nexus-group ops SAVE").unwrap();
        assert_eq!(invocation.target, Target::Group("ops"));
        assert_eq!(invocation.command, "SAVE");
    }

    #[test]
    fn empty_command_stays_empty() {
        let invocation = parse("/nexus").unwrap();
        assert_eq!(invocation.command, "");
        assert_eq!(invocation.target, Target::Broadcast);

        let invocation = parse("/nexus-local").unwrap();
        assert_eq!(invocation.command, "");
        assert_eq!(invocation.target, Target::Local);
    }

    #[test]
    fn line_keeps_the_command_and_arguments() {
        let invocation = parse("/nexus-local  TIER STATUS ").unwrap();
        assert_eq!(invocation.line, "TIER STATUS");
    }

    #[test]
    fn rejects_non_nexus_text_and_bad_targets() {
        assert!(parse("hello").is_none());
        assert!(parse("/nexusfoo INFO").is_none());
        assert!(parse("/nexus-device INFO").is_none());
        assert!(parse("/nexus-device !xyz INFO").is_none());
        assert!(parse("/nexus-mac 12345 INFO").is_none());
    }
}
