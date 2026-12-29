// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `JENCORE`/`JC`/`OC`: the OxiCore (MeshCore) persona. Replies say
//! `OXICORE` where C++ says `JENCORE`. Settings live in
//! the Nexus vault (`SAVE` keeps them); the policy (name override, blocks,
//! burners) is saved to `/jencore.bin` at once, as in C++.

use core::fmt::Write as _;

use oximesh_meshcore::policy::{
    Policy, FEATURE_BLOCK_DISC, FEATURE_BLOCK_PING, FEATURE_BLOCK_TRACE, FEATURE_BURNER_ON,
    FEATURE_NAME_SET, FEATURE_ROUTE_INTERVENE, FEATURE_TRACE_ALERT, NAME_LEN,
};

use crate::args::{int, skip_token};
use crate::context::{JenCoreView, NexusContext};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::jencore;
use crate::response::Response;

// `MC` is `MACRO`, matched first in C++ too.
command!(
    JENCORE,
    ["JENCORE", "JC", "OC", "JEN_CORE", "MESHCORE", "MCORE"],
    Personas,
    "JC [ON|OFF|STATUS|...]",
    "OxiCore (MeshCore) persona",
    run
);

#[cfg(not(feature = "no-cmd-help"))]
const USAGE: &str = "JC [ON/OFF|STATUS|POLICY|IDENTITY|NAME <name>|OFF|TRACEALERT ON/OFF|BLOCK TRACE|PING|DISC ON/OFF|RELAY ON/OFF|PATHSIZE <1-3>|ADVTYPE AUTO/COMPANION/REPEATER|ADVTAG ON/OFF|BRIDGE ON/OFF|FLOODMAX <gen> <unscoped> <advert>|DISCOVER|NEIGHBORS|TRACE [1|2|4] <hex>|PING <hex>|NEIGHBOR <n>|REGION ...|ADVERT ...|CONTACTS|ADMIN ...|GUEST ...|READONLY ...|BURNER <hex6>|OFF|MULTIBURNER <hex6>...|OFF|ROUTE ON/OFF|HYBRID ON/OFF|CHANNELS ...|STATS]";

const fn on_off(on: bool) -> &'static str {
    if on {
        "ON"
    } else {
        "OFF"
    }
}

/// `sub` is `word` alone or followed by a space (C++ `strncasecmp` + check).
fn word<'a>(sub: &'a str, word: &str) -> Option<&'a str> {
    let head = sub.get(..word.len())?;
    let rest = &sub[word.len()..];
    (head.eq_ignore_ascii_case(word) && (rest.is_empty() || rest.starts_with(' ')))
        .then(|| rest.trim_start_matches(' '))
}

fn effective_name<'a>(policy: &'a Policy, owner: &'a str) -> &'a str {
    policy.advert_name(owner)
}

fn run(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let sub = invocation.args.trim_matches(' ');
    let Some(view) = context.jencore() else {
        write!(out, "OM OXICORE: radio interface unavailable")?;
        return Ok(());
    };
    let owner = context.system().long_name;
    // Always overwritten; a default vault here took 2.7 KB of stack.
    let mut config = oximesh_meshcore::repeater::Config::default();
    context.with_vault(&mut |vault| config = jencore::config(vault));
    let policy = view.policy;
    let is = |name: &str| sub.eq_ignore_ascii_case(name);

    #[cfg(feature = "jencore-room")]
    if let Some(arg) = word(sub, "ROOM") {
        return room(arg, context, out);
    }
    #[cfg(feature = "jencore-admin")]
    if let Some((role, arg)) = word(sub, "ADMIN")
        .map(|arg| (Role::Admin, arg))
        .or_else(|| word(sub, "GUEST").map(|arg| (Role::Guest, arg)))
        .or_else(|| word(sub, "READONLY").map(|arg| (Role::ReadOnly, arg)))
    {
        return remote_admin(role, arg, context, out);
    }
    if sub.is_empty() || is("STATUS") {
        status(&view, &config, context, &owner, out)?;
    } else if is("POLICY") {
        let name = effective_name(&policy, &owner);
        write!(
            out,
            "OM OXICORE POLICY: block t={} p={} d={} | alert={} | name={}",
            u8::from(policy.has(FEATURE_BLOCK_TRACE)),
            u8::from(policy.has(FEATURE_BLOCK_PING)),
            u8::from(policy.has(FEATURE_BLOCK_DISC)),
            on_off(policy.has(FEATURE_TRACE_ALERT)),
            if name.is_empty() { "(owner)" } else { name }
        )?;
    } else if let Some(arg) = word(sub, "NAME") {
        name(arg, &policy, &owner, context, out)?;
    } else if is("ON") || is("OFF") {
        let on = is("ON");
        update(context, |config| config.enabled = on);
        write!(out, "OM OXICORE: {}", on_off(on))?;
    } else if let Some(arg) = word(sub, "PATHSIZE") {
        if arg.is_empty() {
            write!(
                out,
                "OM OXICORE: PathHash = {} byte(s)",
                config.path_hash_size
            )?;
        } else {
            let bytes = int(arg);
            if !(1..=3).contains(&bytes) {
                write!(out, "OM OXICORE: PATHSIZE must be 1, 2 or 3")?;
            } else {
                update(context, |config| config.set_path_hash_size(bytes as u8));
                write!(out, "OM OXICORE: PathHash = {bytes} byte(s)")?;
            }
        }
    } else if let Some(arg) = word(sub, "ADVTAG") {
        let on = if arg.eq_ignore_ascii_case("ON") {
            true
        } else if arg.eq_ignore_ascii_case("OFF") {
            false
        } else if arg.is_empty() {
            config.advert_tag
        } else {
            write!(out, "OM OXICORE: ADVTAG must be ON or OFF")?;
            return Ok(());
        };
        if !arg.is_empty() {
            update(context, |config| config.advert_tag = on);
        }
        let tag = oximesh_meshcore::repeater::OWN_FIRMWARE_TAG;
        if on {
            write!(
                out,
                "OM OXICORE: AdvTag = ON (0x{tag:04X}: OxiCore {} in the adverts)",
                env!("CARGO_PKG_VERSION")
            )?;
        } else {
            write!(out, "OM OXICORE: AdvTag = OFF")?;
        }
    } else if let Some(arg) = word(sub, "BRIDGE") {
        let on = match parse_on_off(arg) {
            Some(on) => {
                update(context, |config| config.bridge = on);
                on
            }
            None if arg.is_empty() => config.bridge,
            None => {
                write!(out, "OM OXICORE: BRIDGE must be ON or OFF")?;
                return Ok(());
            }
        };
        if on {
            write!(
                out,
                "OM OXICORE: Bridge = ON (MeshCore texts, DMs and nodes in the Meshtastic app)"
            )?;
        } else {
            write!(out, "OM OXICORE: Bridge = OFF (MeshCore app and JRAW only)")?;
        }
    } else if let Some(arg) = word(sub, "ADVTYPE") {
        use oximesh_meshcore::repeater::{ADV_TYPE_CHAT, ADV_TYPE_REPEATER};
        let wanted = [
            ("AUTO", 0),
            ("COMPANION", ADV_TYPE_CHAT),
            ("REPEATER", ADV_TYPE_REPEATER),
        ]
        .into_iter()
        .find(|(name, _)| arg.eq_ignore_ascii_case(name));
        let kind = match wanted {
            Some((_, kind)) => {
                update(context, |config| config.set_advert_type(kind));
                kind
            }
            None if arg.is_empty() => config.advert_type,
            None => {
                write!(
                    out,
                    "OM OXICORE: ADVTYPE must be AUTO, COMPANION or REPEATER"
                )?;
                return Ok(());
            }
        };
        write!(
            out,
            "OM OXICORE: AdvType = {}",
            match kind {
                ADV_TYPE_CHAT => "COMPANION",
                ADV_TYPE_REPEATER => "REPEATER",
                _ => "AUTO (by the Meshtastic role)",
            }
        )?;
    } else if is("IDENTITY") || is("ID") {
        match view.identity {
            None => write!(
                out,
                "OM OXICORE: identity not loaded yet (advertise once or run JC ON)"
            )?,
            Some(key) => {
                let name = effective_name(&policy, &owner);
                write!(
                    out,
                    "OM OXICORE: id={:02x}{:02x}{:02x}{:02x} type={} name={}\npub=",
                    key[0],
                    key[1],
                    key[2],
                    key[3],
                    view.node_type,
                    if name.is_empty() { "(none)" } else { name }
                )?;
                for byte in key {
                    write!(out, "{byte:02x}")?;
                }
            }
        }
    } else if let Some(arg) = word(sub, "FLOODMAX") {
        floodmax(arg, &config, context, out)?;
    } else if is("RELAY ON") || is("RELAY 1") {
        update(context, |config| {
            config.enabled = true;
            config.relay = true;
        });
        write!(out, "OM OXICORE: Relay ON (OxiCore enabled)")?;
    } else if is("RELAY OFF") || is("RELAY 0") {
        update(context, |config| config.relay = false);
        write!(out, "OM OXICORE: Relay OFF")?;
    } else if is("HYBRID ON") || is("HYBRID 1") || is("HYBRID OFF") || is("HYBRID 0") {
        let on = is("HYBRID ON") || is("HYBRID 1");
        if !context.set_jencore_hybrid(on) {
            write!(out, "OM OXICORE: HybridSync not supported on this radio")?;
        } else if on {
            write!(out, "OM OXICORE: HybridSync ON (0x14B4)")?;
        } else {
            write!(out, "OM OXICORE: HybridSync OFF (standard 0x2B)")?;
        }
    } else if is("DISCOVER") {
        if !config.enabled {
            write!(out, "OM OXICORE: OFF (use JC ON first)")?;
        } else if let Some(tag) = context.jencore_discover() {
            write!(
                out,
                "OM OXICORE: discover sent (tag={tag:08x}); replies in JC NEIGHBORS"
            )?;
        } else {
            write!(out, "OM OXICORE: discovery request could not be queued")?;
        }
    } else if is("NEIGHBORS") || is("NEIGHBOURS") {
        write!(
            out,
            "OM OXICORE: {} neighbour(s){}",
            view.neighbors.len(),
            if view.discovery_active {
                " (scan active)"
            } else {
                ""
            }
        )?;
        for neighbor in &view.neighbors {
            let key = &neighbor.public_key;
            write!(
                out,
                "\n!{:02x}{:02x}{:02x}{:02x} t={} snr={}",
                key[0],
                key[1],
                key[2],
                key[3],
                neighbor.node_type,
                i32::from(neighbor.snr_q4) / 4
            )?;
        }
    } else if let Some(arg) = word(sub, "TRACEALERT") {
        if arg.is_empty() {
            write!(
                out,
                "OM OXICORE: trace alert {}",
                on_off(policy.has(FEATURE_TRACE_ALERT))
            )?;
        } else if let Some(on) = parse_on_off(arg) {
            context.update_jencore_policy(&mut |policy| policy.set(FEATURE_TRACE_ALERT, on));
            write!(out, "OM OXICORE: trace alert {} (saved)", on_off(on))?;
        } else {
            write!(out, "OM OXICORE: usage: TRACEALERT [ON|OFF]")?;
        }
    } else if let Some(arg) = word(sub, "BLOCK") {
        block(arg, &policy, context, out)?;
    } else if let Some(arg) = word(sub, "BURNER") {
        burner(arg, &policy, context, out)?;
    } else if let Some(arg) = word(sub, "MULTIBURNER") {
        multiburner(arg, context, out)?;
    } else if let Some(arg) = word(sub, "ROUTE") {
        if arg.is_empty() {
            write!(
                out,
                "OM OXICORE: route claim {}",
                on_off(policy.has(FEATURE_ROUTE_INTERVENE))
            )?;
        } else if let Some(on) = parse_on_off(arg) {
            if on && policy.burner_count == 0 {
                write!(out, "OM OXICORE: set a burner first")?;
            } else {
                context
                    .update_jencore_policy(&mut |policy| policy.set(FEATURE_ROUTE_INTERVENE, on));
                write!(out, "OM OXICORE: route claim {} (saved)", on_off(on))?;
            }
        } else {
            write!(out, "OM OXICORE: usage: ROUTE [ON|OFF]")?;
        }
    } else if let Some(arg) = word(sub, "PING") {
        ping(arg, &config, &view, context, out)?;
    } else if let Some(arg) = word(sub, "TRACE") {
        trace(arg, &config, context, out)?;
    } else if let Some(arg) = word(sub, "REGION") {
        region(arg, context, out)?;
    } else if let Some(arg) = word(sub, "ADVERT") {
        advert(arg, &config, context, out)?;
    } else if is("CONTACTS") {
        contacts(&config, context, out)?;
    } else if let Some(arg) = word(sub, "CHANNELS") {
        channels(arg, context, out)?;
    } else if is("STATS") {
        stats(&view, out)?;
    } else {
        #[cfg(not(feature = "no-cmd-help"))]
        if is("HELP") {
            write!(out, "OM OXICORE: paging the usage...")?;
            out.start_report("OxiCore");
            write!(out.report(), "{USAGE}")?;
            return Ok(());
        }
        // One short message: the whole usage is four.
        write!(
            out,
            "OM OXICORE: '{sub}' is unknown or lacks a value (JC HELP)"
        )?;
    }
    Ok(())
}

/// Which password `JC ADMIN` / `JC GUEST` / `JC READONLY` is about.
#[cfg(feature = "jencore-admin")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Admin,
    Guest,
    ReadOnly,
}

/// `ADMIN` / `GUEST` `[ON|OFF|PW [<password>]]`: MeshCore remote admin of
/// this node, as an upstream repeater's passwords, each with its enable
/// bit. `READONLY [PW [<password>]]` has none, as upstream's `ro.password`:
/// it is on while a password is set. Saved at once (its own file); any change logs every client out.
/// A reply never shows a password.
#[cfg(feature = "jencore-admin")]
fn remote_admin(
    role: Role,
    arg: &str,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some((mut access, clients)) = context.jencore_admin() else {
        write!(
            out,
            "OM OXICORE: remote admin is not built into this firmware"
        )?;
        return Ok(());
    };
    if arg.is_empty() {
        let password = |text: &str, none: &'static str| if text.is_empty() { none } else { "set" };
        write!(
            out,
            "OM OXICORE: remote admin: ADMIN {} (password {}) | GUEST {} (password {}) | READONLY (password {}) | {clients} client(s)",
            on_off(access.admin_enabled),
            password(&access.admin_password, "none"),
            on_off(access.guest_enabled),
            password(&access.guest_password, "none: open"),
            password(&access.ro_password, "none"),
        )?;
        return Ok(());
    }
    let name = match role {
        Role::Admin => "ADMIN",
        Role::Guest => "GUEST",
        Role::ReadOnly => "READONLY",
    };
    if let Some(on) = parse_on_off(arg).filter(|_| role != Role::ReadOnly) {
        if on && role == Role::Admin && access.admin_password.is_empty() {
            write!(
                out,
                "OM OXICORE: set a password first (ADMIN PW <password>)"
            )?;
            return Ok(());
        }
        match role {
            Role::Admin => access.admin_enabled = on,
            Role::Guest => access.guest_enabled = on,
            Role::ReadOnly => {}
        }
        context.set_jencore_admin(access);
        write!(out, "OM OXICORE: remote {name} {} (saved)", on_off(on))?;
    } else if let Some(text) = word(arg, "PW").or_else(|| word(arg, "PASSWORD")) {
        let Some(new) = oximesh_meshcore::admin::password(text) else {
            write!(out, "OM OXICORE: a password has at most 15 characters")?;
            return Ok(());
        };
        if new.is_empty() && role == Role::Admin {
            // No password, no admin logins.
            access.admin_enabled = false;
        }
        let cleared = new.is_empty();
        match role {
            Role::Admin => access.admin_password = new,
            Role::Guest => access.guest_password = new,
            Role::ReadOnly => access.ro_password = new,
        }
        if !access.passwords_differ() {
            write!(out, "OM OXICORE: not set: the passwords must differ")?;
            return Ok(());
        }
        let enabled = match role {
            Role::Admin => access.admin_enabled,
            Role::Guest => access.guest_enabled,
            Role::ReadOnly => !cleared,
        };
        context.set_jencore_admin(access);
        write!(
            out,
            "OM OXICORE: remote {name} password {} (saved); {name} is {}",
            if cleared { "cleared" } else { "set" },
            on_off(enabled)
        )?;
    } else {
        let switch = if role == Role::ReadOnly {
            ""
        } else {
            "ON|OFF|"
        };
        write!(out, "OM OXICORE: usage: {name} [{switch}PW [<password>]]")?;
    }
    Ok(())
}

/// `ROOM [ON|OFF|OPEN ON|OFF|NAME <name>|PW [<password>]|ADMIN PW
/// [<password>]|POST <text>|ADVERT [LOCAL]|RESET]`: the OxiCore room
/// server, a MeshCore room on this node with an identity of its own.
/// Settings are saved at once (their own file). A reply never shows a
/// password.
#[cfg(feature = "jencore-room")]
fn room(arg: &str, context: &mut dyn NexusContext, out: &mut Response) -> Result<(), CommandError> {
    use oximesh_meshcore::room::StartError;

    let Some(view) = context.jencore_room() else {
        write!(
            out,
            "OM OXICORE: the room server is not built into this firmware"
        )?;
        return Ok(());
    };
    let mut settings = view.settings.clone();
    if arg.is_empty() {
        write!(out, "OM OXICORE: room {}", on_off(settings.on))?;
        if !settings.name.is_empty() {
            write!(out, " | name \"{}\"", settings.name)?;
        }
        match view.key {
            Some(key) => write!(
                out,
                " | key {:02x}{:02x}{:02x}{:02x}",
                key[0], key[1], key[2], key[3]
            )?,
            None => write!(out, " | no key yet")?,
        }
        let password = |text: &str| if text.is_empty() { "none" } else { "set" };
        write!(
            out,
            " | password {} | admin password {} | open {} | {} member(s) | {} post(s)",
            password(&settings.password),
            password(&settings.admin_password),
            if settings.open { "yes" } else { "no" },
            view.members,
            view.posts
        )?;
        return Ok(());
    }
    // What a change answers once it is stored.
    let mut done: heapless::String<96> = heapless::String::new();
    if let Some(on) = parse_on_off(arg) {
        settings.on = on;
        let _ = write!(done, "room {} (saved)", on_off(on));
    } else if let Some(on) = word(arg, "OPEN").and_then(parse_on_off) {
        settings.open = on;
        // A room that is neither open nor has a password lets nobody in.
        settings.on &= settings.can_switch_on();
        let _ = write!(
            done,
            "room open {} (saved); the room is {}",
            if on { "yes" } else { "no" },
            on_off(settings.on)
        );
    } else if let Some(text) = word(arg, "NAME") {
        let Some(name) = oximesh_meshcore::room::name(text).filter(|name| !name.is_empty()) else {
            write!(out, "OM OXICORE: a room name has 1 to 31 bytes")?;
            return Ok(());
        };
        settings.name = name;
        let _ = write!(done, "room name \"{}\" (saved)", settings.name);
    } else if let Some((admin, text)) = word(arg, "ADMIN")
        .and_then(|rest| word(rest, "PW").or_else(|| word(rest, "PASSWORD")))
        .map(|text| (true, text))
        .or_else(|| {
            word(arg, "PW")
                .or_else(|| word(arg, "PASSWORD"))
                .map(|text| (false, text))
        })
    {
        let Some(new) = oximesh_meshcore::admin::password(text) else {
            write!(out, "OM OXICORE: a password has at most 15 characters")?;
            return Ok(());
        };
        let cleared = new.is_empty();
        if admin {
            settings.admin_password = new;
        } else {
            settings.password = new;
            settings.on &= settings.can_switch_on();
        }
        let _ = write!(
            done,
            "room {}password {} (saved); the room is {}",
            if admin { "admin " } else { "" },
            if cleared { "cleared" } else { "set" },
            on_off(settings.on)
        );
    } else if let Some(text) = word(arg, "POST") {
        if text.is_empty() {
            write!(out, "OM OXICORE: usage: ROOM POST <text>")?;
        } else if context.jencore_room_post(text) {
            write!(out, "OM OXICORE: posted to the room")?;
        } else {
            write!(out, "OM OXICORE: the room is off")?;
        }
        return Ok(());
    } else if let Some(kind) = word(arg, "ADVERT") {
        let flood = !kind.eq_ignore_ascii_case("LOCAL");
        if !kind.is_empty() && flood {
            write!(out, "OM OXICORE: usage: ROOM ADVERT [LOCAL]")?;
        } else if context.jencore_room_advert(flood) {
            write!(
                out,
                "OM OXICORE: room {} ADVERT queued",
                if flood { "flood" } else { "local" }
            )?;
        } else {
            write!(
                out,
                "OM OXICORE: room ADVERT not queued (room off, no clock or queue full)"
            )?;
        }
        return Ok(());
    } else if arg.eq_ignore_ascii_case("RESET") {
        context.jencore_room_reset();
        write!(out, "OM OXICORE: room members and posts cleared")?;
        return Ok(());
    } else {
        write!(
            out,
            "OM OXICORE: usage: ROOM [ON|OFF|OPEN ON|OFF|NAME <name>|PW [<password>]|ADMIN PW [<password>]|POST <text>|ADVERT [LOCAL]|RESET]"
        )?;
        return Ok(());
    }
    match context.set_jencore_room(settings) {
        Ok(()) => write!(out, "OM OXICORE: {done}")?,
        Err(StartError::NoPassword) => write!(
            out,
            "OM OXICORE: set a room password first (ROOM PW <password>) or ROOM OPEN ON"
        )?,
        Err(StartError::NoMemory) => write!(out, "OM OXICORE: the room needs a board with PSRAM")?,
        Err(StartError::NoIdentity) => write!(out, "OM OXICORE: could not make the room's key")?,
    }
    Ok(())
}

fn parse_on_off(arg: &str) -> Option<bool> {
    if arg.eq_ignore_ascii_case("ON") {
        Some(true)
    } else if arg.eq_ignore_ascii_case("OFF") {
        Some(false)
    } else {
        None
    }
}

/// C++ `parseJenCoreHex`: hex pairs, spaces and `:` ignored.
fn parse_hex(arg: &str, out: &mut [u8]) -> Option<usize> {
    let mut len = 0;
    let mut digits = arg.bytes().filter(|&b| b != b' ' && b != b':');
    while let Some(hi) = digits.next() {
        let lo = digits.next()?;
        let value = |b: u8| (b as char).to_digit(16);
        let byte = ((value(hi)? << 4) | value(lo)?) as u8;
        *out.get_mut(len)? = byte;
        len += 1;
    }
    (len > 0).then_some(len)
}

/// C++ `parseJenCoreTraceSize`: a leading `1`/`2`/`4` token picks the hash
/// size (`Ok(None)` without one); `3`/`8` are refused. A lone token is a hash.
fn trace_size(arg: &str) -> Result<(Option<u8>, &str), ()> {
    let Some((token, rest)) = arg.split_once(' ') else {
        return Ok((None, arg));
    };
    match token {
        "1" | "2" | "4" => Ok((
            Some(token.as_bytes()[0] - b'0'),
            rest.trim_start_matches(' '),
        )),
        "3" | "8" => Err(()),
        _ => Ok((None, arg)),
    }
}

const SIZES_ONLY: &str = "OM OXICORE: only 1/2/4-byte trace paths are allowed";

fn ping(
    arg: &str,
    config: &oximesh_meshcore::repeater::Config,
    view: &JenCoreView,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if !config.enabled {
        write!(out, "OM OXICORE: OFF (use JC ON first)")?;
        return Ok(());
    }
    let mut hash = [0u8; 4];
    let mut name: Option<heapless::String<32>> = None;
    let size;
    if let Some(index) = arg
        .get(..9)
        .filter(|head| head.eq_ignore_ascii_case("NEIGHBOR "))
        .map(|_| &arg[9..])
    {
        let n = int(index);
        let wanted = skip_token(index);
        let wanted = if wanted.is_empty() { 4 } else { int(wanted) };
        if ![1, 2, 4].contains(&wanted) {
            write!(out, "{SIZES_ONLY}")?;
            return Ok(());
        }
        let Some(neighbor) = usize::try_from(n).ok().and_then(|n| view.neighbors.get(n)) else {
            write!(
                out,
                "OM OXICORE: no neighbour '{index}' (run DISCOVER first)"
            )?;
            return Ok(());
        };
        size = wanted as u8;
        hash.copy_from_slice(&neighbor.public_key[..4]);
    } else {
        let Ok((wanted, path)) = trace_size(arg) else {
            write!(out, "{SIZES_ONLY}")?;
            return Ok(());
        };
        match parse_hex(path, &mut hash) {
            None => {
                let Some((contact, key)) = context.jencore_contact(path) else {
                    write!(
                        out,
                        "OM OXICORE: usage: PING <hex6|hex8|hex4|name>|NEIGHBOR <n> [1|2|4]"
                    )?;
                    return Ok(());
                };
                size = wanted.unwrap_or(4);
                hash.copy_from_slice(&key[..4]);
                name = Some(contact);
            }
            Some(len) => match wanted {
                Some(wanted) if usize::from(wanted) != len => {
                    write!(out, "OM OXICORE: hash must be exactly {wanted} byte(s)")?;
                    return Ok(());
                }
                None if ![1, 2, 4].contains(&len) => {
                    write!(out, "{SIZES_ONLY}")?;
                    return Ok(());
                }
                _ => size = len as u8,
            },
        }
    }
    let mut label: heapless::String<56> = heapless::String::new();
    let hex = |label: &mut heapless::String<56>| {
        for byte in &hash[..usize::from(size)] {
            let _ = write!(label, "{byte:02x}");
        }
    };
    match &name {
        Some(name) => {
            let _ = write!(label, "{name}(!");
            hex(&mut label);
            let _ = label.push(')');
        }
        None => {
            let _ = label.push('!');
            hex(&mut label);
        }
    }
    if context.jencore_trace_active() {
        write!(out, "OM OXICORE: trace busy")?;
    } else if let Some(tag) = context.jencore_start_trace(true, &hash[..usize::from(size)], size, 1)
    {
        write!(
            out,
            "OM OXICORE: PING {label} {size}B tag={tag:08x} queued (60s)"
        )?;
    } else {
        write!(out, "OM OXICORE: PING could not be queued")?;
    }
    Ok(())
}

fn trace(
    arg: &str,
    config: &oximesh_meshcore::repeater::Config,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Ok((wanted, path)) = trace_size(arg) else {
        write!(out, "{SIZES_ONLY}")?;
        return Ok(());
    };
    if !config.enabled {
        write!(out, "OM OXICORE: OFF (use JC ON first)")?;
        return Ok(());
    }
    let mut bytes = [0u8; 175];
    let Some(len) = parse_hex(path, &mut bytes) else {
        write!(out, "OM OXICORE: usage: TRACE [1|2|4] <path-hashes-hex>")?;
        return Ok(());
    };
    // PATHSIZE 3 is valid on air but only 1/2/4 are originated: the largest
    // that divides the path.
    let size = wanted.unwrap_or(match config.path_hash_size {
        size @ (1 | 2 | 4) => size,
        _ if len.is_multiple_of(4) => 4,
        _ if len.is_multiple_of(2) => 2,
        _ => 1,
    });
    if !len.is_multiple_of(usize::from(size)) {
        write!(out, "OM OXICORE: path must be a multiple of {size} byte(s)")?;
    } else if len / usize::from(size) > 63 {
        write!(out, "OM OXICORE: trace path too long (max 63 hops)")?;
    } else if context.jencore_trace_active() {
        write!(out, "OM OXICORE: trace busy")?;
    } else {
        let hops = (len / usize::from(size)) as u8;
        match context.jencore_start_trace(false, &bytes[..len], size, hops) {
            Some(tag) => write!(
                out,
                "OM OXICORE: TRACE {size}B tag={tag:08x} hops={hops} queued (60s)"
            )?,
            None => write!(out, "OM OXICORE: TRACE could not be queued")?,
        }
    }
    Ok(())
}

fn contacts(
    config: &oximesh_meshcore::repeater::Config,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut count = 0;
    context.jencore_contacts(&mut |_, _, _| count += 1);
    out.start_report("JC Contacts");
    let _ = writeln!(
        out.report(),
        "{count} contact(s), path {} byte(s)",
        config.path_hash_size
    );
    context.jencore_contacts(&mut |num, name, key| {
        let _ = writeln!(
            out.report(),
            "!{num:08x} {name} [pk:{:02x}{:02x}]",
            key[0],
            key[1]
        );
    });
    write!(out, "OM OXICORE: paging contacts...")?;
    Ok(())
}

/// C++ `hasJenCoreChannelName`: the same name, or its legacy `MC:` twin.
fn same_channel(existing: &str, name: &str) -> bool {
    existing == name
        || (name.len() > 3
            && existing.starts_with("MC:")
            && name.starts_with("JC:")
            && existing[3..] == name[3..])
}

/// C++ `addJenCoreChannel`: the first free secondary slot after the
/// primary. `Err(-1)` full, `Err(-2)` present, `Err(-3)` invalid.
fn add_channel(context: &mut dyn NexusContext, name: &str, psk: Option<&[u8]>) -> Result<u8, i8> {
    if !name.starts_with("JC:") || name.len() >= 12 {
        return Err(-3);
    }
    let derived;
    let psk = match psk {
        Some(psk) => psk,
        None if name[3..].starts_with('#') => {
            derived = oximesh_meshcore::companion::hashtag_key(&name[3..]);
            &derived[..]
        }
        None => &oximesh_meshcore::companion::DEFAULT_CHANNELS[0].1[..],
    };
    if psk.len() != 16 && psk.len() != 32 {
        return Err(-3);
    }
    let slots: heapless::Vec<_, 8> = (0..8).filter_map(|i| context.channel_slot(i)).collect();
    if slots.iter().any(|slot| same_channel(&slot.name, name)) {
        return Err(-2);
    }
    let free = slots
        .iter()
        .find(|slot| slot.index >= 1 && slot.role == 0 && slot.name.is_empty())
        .map(|slot| slot.index)
        .ok_or(-1)?;
    let slot = crate::context::ChannelSlot {
        index: free,
        role: 2,
        name: heapless::String::try_from(name).map_err(|_| -3)?,
        psk: heapless::Vec::from_slice(psk).map_err(|_| -3)?,
    };
    if context.write_channel_slot(&slot) {
        Ok(free)
    } else {
        Err(-3)
    }
}

fn channels(
    arg: &str,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if arg.is_empty() {
        let mut added = 0;
        for (name, psk) in &oximesh_meshcore::companion::DEFAULT_CHANNELS {
            match add_channel(context, name, Some(psk)) {
                Ok(_) => added += 1,
                Err(-1) => break,
                Err(_) => {}
            }
        }
        if added > 0 {
            write!(
                out,
                "OM OXICORE: added {added} channel(s) (JC:Public, JC:#test, JC:#bot); saved"
            )?;
        } else {
            write!(
                out,
                "OM OXICORE: JC channels already present (or no free slot)"
            )?;
        }
        return Ok(());
    }
    let Some(rest) = word(arg, "ADD") else {
        write!(out, "OM OXICORE: usage: CHANNELS [ADD <name> [base64-psk]]")?;
        return Ok(());
    };
    let token = rest.split(' ').next().unwrap_or("");
    let psk_text = skip_token(rest);
    // C++ keeps 11 bytes of the name; more is "too long".
    let too_long = token.len() > 11;
    let name = crate::args::capped(token, 11);
    let bare = name
        .get(..3)
        .filter(|head| head.eq_ignore_ascii_case("JC:") || head.eq_ignore_ascii_case("MC:"))
        .map_or(name, |_| &name[3..]);
    let mut psk = [0u8; 48];
    let psk = if psk_text.is_empty() {
        Ok(None)
    } else {
        match crate::zero_hop::base64_decode(psk_text, &mut psk) {
            Some(len @ (16 | 32)) => Ok(Some(&psk[..len])),
            _ => Err(()),
        }
    };
    if name.is_empty() || bare.is_empty() {
        write!(out, "OM OXICORE: usage: CHANNELS [ADD <name> [base64-psk]]")?;
    } else if too_long || bare.len() + 3 >= 12 {
        write!(out, "OM OXICORE: name too long (max 11 chars incl. JC:)")?;
    } else if let Ok(psk) = psk {
        let mut full: heapless::String<12> = heapless::String::new();
        let _ = full.push_str("JC:");
        let _ = full.push_str(bare);
        match add_channel(context, &full, psk) {
            Ok(index) => write!(out, "OM OXICORE: added channel {index} '{full}'; saved")?,
            Err(-1) => write!(out, "OM OXICORE: no free channel slot")?,
            Err(-2) => write!(out, "OM OXICORE: channel '{full}' already present")?,
            Err(_) => write!(out, "OM OXICORE: invalid channel name or key")?,
        }
    } else {
        write!(out, "OM OXICORE: PSK must be base64 for 16 or 32 bytes")?;
    }
    Ok(())
}

fn block(
    arg: &str,
    policy: &Policy,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if arg.is_empty() {
        write!(
            out,
            "OM OXICORE: block trace={} ping={} disc={}",
            u8::from(policy.has(FEATURE_BLOCK_TRACE)),
            u8::from(policy.has(FEATURE_BLOCK_PING)),
            u8::from(policy.has(FEATURE_BLOCK_DISC))
        )?;
        return Ok(());
    }
    let what = arg.split(' ').next().unwrap_or("");
    let bit = if what.eq_ignore_ascii_case("TRACE") {
        Some(FEATURE_BLOCK_TRACE)
    } else if what.eq_ignore_ascii_case("PING") {
        Some(FEATURE_BLOCK_PING)
    } else if what.eq_ignore_ascii_case("DISC") || what.eq_ignore_ascii_case("DISCOVERY") {
        Some(FEATURE_BLOCK_DISC)
    } else {
        None
    };
    match (bit, parse_on_off(skip_token(arg))) {
        (Some(bit), Some(on)) => {
            context.update_jencore_policy(&mut |policy| policy.set(bit, on));
            // C++ echoes the value twice ("block TRACE ON ON").
            write!(out, "OM OXICORE: block {what} {} (saved)", on_off(on))?;
        }
        _ => write!(out, "OM OXICORE: usage: BLOCK TRACE|PING|DISC ON|OFF")?,
    }
    Ok(())
}

fn burner(
    arg: &str,
    policy: &Policy,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if arg.is_empty() {
        write!(out, "OM OXICORE: {} burner(s):", policy.burner_count)?;
        for alias in &policy.burners[..usize::from(policy.burner_count)] {
            write!(out, " {:02x}{:02x}{:02x}", alias[0], alias[1], alias[2])?;
        }
    } else if arg.eq_ignore_ascii_case("OFF") {
        context.update_jencore_policy(&mut clear_burners);
        write!(out, "OM OXICORE: burner cleared (saved)")?;
    } else {
        let mut alias = [0u8; 3];
        if parse_hex(arg, &mut alias) != Some(3) {
            write!(out, "OM OXICORE: usage: BURNER <hex6>|OFF")?;
        } else {
            context.update_jencore_policy(&mut |policy| {
                policy.burners[0] = [alias[0], alias[1], alias[2], 0];
                policy.burner_count = 1;
                policy.set(FEATURE_BURNER_ON, true);
                policy.set(FEATURE_ROUTE_INTERVENE, true);
            });
            write!(
                out,
                "OM OXICORE: burner {:02x}{:02x}{:02x}, stamping (saved)",
                alias[0], alias[1], alias[2]
            )?;
        }
    }
    Ok(())
}

fn clear_burners(policy: &mut Policy) {
    policy.burner_count = 0;
    policy.burners = [[0; 4]; 8];
    policy.set(FEATURE_BURNER_ON, false);
    policy.set(FEATURE_ROUTE_INTERVENE, false);
}

fn multiburner(
    arg: &str,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if arg.eq_ignore_ascii_case("OFF") {
        context.update_jencore_policy(&mut clear_burners);
        write!(out, "OM OXICORE: multiburner cleared (saved)")?;
        return Ok(());
    }
    let mut aliases = [[0u8; 4]; 8];
    let mut count = 0;
    for token in arg.split(' ').filter(|token| !token.is_empty()) {
        let mut alias = [0u8; 3];
        if token.len() != 6 || count >= 8 || parse_hex(token, &mut alias) != Some(3) {
            count = 0;
            break;
        }
        aliases[count][..3].copy_from_slice(&alias);
        count += 1;
    }
    if count == 0 {
        write!(out, "OM OXICORE: usage: MULTIBURNER <hex6> [<hex6>...]|OFF")?;
        return Ok(());
    }
    context.update_jencore_policy(&mut |policy| {
        policy.burners = aliases;
        policy.burner_count = count as u8;
        policy.set(FEATURE_BURNER_ON, true);
        policy.set(FEATURE_ROUTE_INTERVENE, true);
    });
    write!(
        out,
        "OM OXICORE: {count} aliases, random stamp + claim-any (saved)"
    )?;
    Ok(())
}

fn region(
    arg: &str,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut regions = oximesh_meshcore::repeater::Regions::new();
    context.with_vault(&mut |vault| regions = jencore::regions(vault));
    let named = |prefix: &str| {
        arg.get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| arg[prefix.len()..].trim_start_matches(' '))
    };
    let mut changed = true;
    if arg.is_empty() || arg.eq_ignore_ascii_case("STATUS") {
        changed = false;
        let home = regions
            .names()
            .nth(usize::from(regions.home()))
            .unwrap_or("none");
        write!(
            out,
            "OM OXICORE: regions={} home={home} unscoped={}",
            regions.count(),
            on_off(regions.allow_unscoped)
        )?;
        for (i, name) in regions.names().enumerate() {
            let sep = if i == 0 { " | " } else { ", " };
            let star = if i == usize::from(regions.home()) {
                "*"
            } else {
                ""
            };
            write!(out, "{sep}{star}{name}")?;
        }
    } else if let Some(name) = named("ADD ") {
        if regions.add(name) {
            write!(out, "OM OXICORE: region '{name}' added")?;
        } else {
            changed = false;
            write!(out, "OM OXICORE: region add failed (invalid/full)")?;
        }
    } else if let Some(name) = named("DEL ") {
        if regions.remove(name) {
            write!(out, "OM OXICORE: region '{name}' removed")?;
        } else {
            changed = false;
            write!(out, "OM OXICORE: region not found")?;
        }
    } else if let Some(name) = named("HOME ") {
        if regions.set_home(name) {
            write!(out, "OM OXICORE: home region '{name}'")?;
        } else {
            changed = false;
            write!(out, "OM OXICORE: region not found")?;
        }
    } else if arg.eq_ignore_ascii_case("UNSCOPED ON") || arg.eq_ignore_ascii_case("UNSCOPED OFF") {
        regions.allow_unscoped = arg.eq_ignore_ascii_case("UNSCOPED ON");
        write!(
            out,
            "OM OXICORE: unscoped floods {}",
            on_off(regions.allow_unscoped)
        )?;
    } else if arg.eq_ignore_ascii_case("OFF") {
        regions.clear();
        write!(out, "OM OXICORE: region scoping OFF")?;
    } else {
        changed = false;
        write!(
            out,
            "OM OXICORE: usage: REGION [STATUS|ADD <name>|DEL <name>|HOME <name>|UNSCOPED ON/OFF|OFF]"
        )?;
    }
    if changed {
        context.with_vault(&mut |vault| jencore::set_regions(vault, &regions));
    }
    Ok(())
}

fn advert(
    arg: &str,
    config: &oximesh_meshcore::repeater::Config,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let Some(interval) = word(arg, "INTERVAL") else {
        let flood = arg.is_empty() || arg.eq_ignore_ascii_case("FLOOD");
        if !flood && !arg.eq_ignore_ascii_case("LOCAL") && arg != "0" {
            write!(out, "OM OXICORE: usage: ADVERT [FLOOD|LOCAL|INTERVAL ...]")?;
        } else if !config.enabled {
            write!(out, "OM OXICORE: OFF (use JC ON first)")?;
        } else if context.jencore_advert(flood) {
            write!(
                out,
                "OM OXICORE: {} ADVERT queued",
                if flood { "flood" } else { "local" }
            )?;
        } else {
            write!(
                out,
                "OM OXICORE: ADVERT failed (no identity/time or queue full)"
            )?;
        }
        return Ok(());
    };
    if interval.is_empty() {
        write!(
            out,
            "OM OXICORE: advert local={}min flood={}min (0=off)",
            config.advert_local_min, config.advert_flood_min
        )?;
        return Ok(());
    }
    let flood_arg = skip_token(interval);
    if flood_arg.is_empty() {
        write!(
            out,
            "OM OXICORE: usage: ADVERT INTERVAL <local-min> <flood-min>"
        )?;
        return Ok(());
    }
    let (local, flood) = (int(interval), int(flood_arg));
    if !(0..=10_080).contains(&local) || !(0..=10_080).contains(&flood) {
        write!(out, "OM OXICORE: intervals must be 0..10080 minutes")?;
        return Ok(());
    }
    update(context, |config| {
        config.set_advert_intervals(local as u16, flood as u16)
    });
    context.jencore_advert_schedule_changed();
    write!(out, "OM OXICORE: advert local={local}min flood={flood}min")?;
    Ok(())
}

fn update(
    context: &mut dyn NexusContext,
    change: impl Fn(&mut oximesh_meshcore::repeater::Config),
) {
    context.with_vault(&mut |vault| jencore::update(vault, &change));
}

fn status(
    view: &JenCoreView,
    config: &oximesh_meshcore::repeater::Config,
    context: &mut dyn NexusContext,
    owner: &str,
    out: &mut Response,
) -> Result<(), CommandError> {
    let mut regions = 0;
    context.with_vault(&mut |vault| regions = jencore::regions(vault).count());
    let policy = &view.policy;
    let name = effective_name(policy, owner);
    write!(
        out,
        "OM OXICORE: {} relay={} path={}B reg={regions}\n adv={}/{}min hybrid={} (0x14B4) bridge={}\n rx={} dup={} tx={} contacts={}\n name={} alert={} block=t{}p{}d{}",
        on_off(config.enabled),
        on_off(config.relay),
        config.path_hash_size,
        config.advert_local_min,
        config.advert_flood_min,
        on_off(view.hybrid),
        on_off(config.bridge),
        view.counters.rx_seen,
        view.counters.rx_dup,
        view.counters.tx_relayed,
        view.contacts,
        if name.is_empty() { "(none)" } else { name },
        on_off(policy.has(FEATURE_TRACE_ALERT)),
        u8::from(policy.has(FEATURE_BLOCK_TRACE)),
        u8::from(policy.has(FEATURE_BLOCK_PING)),
        u8::from(policy.has(FEATURE_BLOCK_DISC)),
    )?;
    if policy.burner_count > 0 {
        write!(
            out,
            " burner={} route={}",
            policy.burner_count,
            on_off(policy.has(FEATURE_ROUTE_INTERVENE))
        )?;
    }
    Ok(())
}

fn name(
    arg: &str,
    policy: &Policy,
    owner: &str,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if arg.is_empty() {
        let name = effective_name(policy, owner);
        write!(
            out,
            "OM OXICORE: name={} ({})",
            if name.is_empty() { "(none)" } else { name },
            if policy.has(FEATURE_NAME_SET) {
                "override"
            } else {
                "owner"
            }
        )?;
    } else if arg.eq_ignore_ascii_case("OFF") || arg.eq_ignore_ascii_case("CLEAR") {
        context.update_jencore_policy(&mut |policy| {
            policy.name = [0; NAME_LEN];
            policy.set(FEATURE_NAME_SET, false);
        });
        write!(out, "OM OXICORE: name override cleared")?;
    } else if arg.len() >= NAME_LEN {
        write!(
            out,
            "OM OXICORE: name too long (max {} bytes)",
            NAME_LEN - 1
        )?;
    } else {
        context.update_jencore_policy(&mut |policy| {
            policy.name = [0; NAME_LEN];
            policy.name[..arg.len()].copy_from_slice(arg.as_bytes());
            policy.set(FEATURE_NAME_SET, true);
        });
        write!(out, "OM OXICORE: name='{arg}' (saved)")?;
    }
    Ok(())
}

fn floodmax(
    arg: &str,
    config: &oximesh_meshcore::repeater::Config,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    if arg.is_empty() {
        write!(
            out,
            "OM OXICORE: flood_max={} unscoped={} advert={}",
            config.flood_max, config.flood_max_unscoped, config.flood_max_advert
        )?;
        return Ok(());
    }
    let max = int(arg);
    let second = skip_token(arg);
    let unscoped = int(second);
    let third = skip_token(second);
    let advert = int(third);
    let valid = |n: i32| (1..=64).contains(&n);
    if !valid(max) || !valid(unscoped) || !valid(advert) || !skip_token(third).is_empty() {
        write!(
            out,
            "OM OXICORE: usage: FLOODMAX <1-64 general> <1-64 unscoped> <1-64 advert>"
        )?;
    } else {
        update(context, |config| {
            config.set_flood_limits(max as u8, unscoped as u8, advert as u8)
        });
        write!(
            out,
            "OM OXICORE: flood_max={max} unscoped={unscoped} advert={advert}"
        )?;
    }
    Ok(())
}

fn stats(view: &JenCoreView, out: &mut Response) -> Result<(), CommandError> {
    let mt = &view.meshtastic;
    let mc = &view.counters;
    write!(
        out,
        "OM JC STATS: MT rx {} bad {} tx {} cad {} | MC seen {} dup {} relay {} drop {} busy {}+{} | air s MT {}/{} MC {}/{} | ch {:.0}% tx {:.1}%",
        mt.rx_good,
        mt.rx_bad,
        mt.tx_good,
        mt.cad_busy,
        mc.rx_seen,
        mc.rx_dup,
        mc.tx_relayed,
        mc.tx_dropped,
        mc.defer_channel,
        mc.defer_radio,
        mt.tx_airtime_ms / 1000,
        mt.rx_airtime_ms / 1000,
        mc.tx_airtime_ms / 1000,
        mc.rx_airtime_ms / 1000,
        crate::fixed::Fixed(mt.channel_util),
        crate::fixed::Fixed(mt.tx_util),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::JENCORE;
    use crate::command::CommandSpec;
    use crate::context::{JenCoreView, TestContext};
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(context: &mut TestContext, spec: &CommandSpec, line: &str) -> StdString {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = spec.answer(&invocation, context, &mut response);
        response.reply().into()
    }

    fn context() -> TestContext {
        TestContext {
            jencore: Some(JenCoreView {
                hybrid: true,
                ..JenCoreView::default()
            }),
            ..TestContext::default()
        }
    }

    #[test]
    fn bridge_is_off_by_default_and_switches() {
        let mut context = context();
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC BRIDGE"),
            "OM OXICORE: Bridge = OFF (MeshCore app and JRAW only)"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC BRIDGE ON"),
            "OM OXICORE: Bridge = ON (MeshCore texts, DMs and nodes in the Meshtastic app)"
        );
        assert!(run(&mut context, &JENCORE, "/nexus-local JC").contains("bridge=ON"));
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC BRIDGE maybe"),
            "OM OXICORE: BRIDGE must be ON or OFF"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local jc bridge off"),
            "OM OXICORE: Bridge = OFF (MeshCore app and JRAW only)"
        );
    }

    #[test]
    fn status_matches_phantump_layout() {
        let mut context = context();
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC"),
            "OM OXICORE: OFF relay=ON path=3B reg=0\n adv=0/0min hybrid=ON (0x14B4) bridge=OFF\n rx=0 dup=0 tx=0 contacts=0\n name=OxiMesh alert=OFF block=t0p0d0"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ON"),
            "OM OXICORE: ON"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC PATHSIZE 4"),
            "OM OXICORE: PATHSIZE must be 1, 2 or 3"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC PATHSIZE 1"),
            "OM OXICORE: PathHash = 1 byte(s)"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE"),
            "OM OXICORE: AdvType = AUTO (by the Meshtastic role)"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE repeater"),
            "OM OXICORE: AdvType = REPEATER"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE"),
            "OM OXICORE: AdvType = REPEATER"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE ROOM"),
            "OM OXICORE: ADVTYPE must be AUTO, COMPANION or REPEATER"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE COMPANION"),
            "OM OXICORE: AdvType = COMPANION"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE AUTO"),
            "OM OXICORE: AdvType = AUTO (by the Meshtastic role)"
        );
        assert!(run(&mut context, &JENCORE, "/nexus-local JC ADVTAG")
            .starts_with("OM OXICORE: AdvTag = ON (0x"));
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTAG maybe"),
            "OM OXICORE: ADVTAG must be ON or OFF"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTAG off"),
            "OM OXICORE: AdvTag = OFF"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTAG"),
            "OM OXICORE: AdvTag = OFF"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE REPEATER"),
            "OM OXICORE: AdvType = REPEATER"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTAG"),
            "OM OXICORE: AdvTag = OFF"
        );
        assert!(run(&mut context, &JENCORE, "/nexus-local JC ADVTAG ON")
            .starts_with("OM OXICORE: AdvTag = ON (0x"));
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE"),
            "OM OXICORE: AdvType = REPEATER"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ADVTYPE AUTO"),
            "OM OXICORE: AdvType = AUTO (by the Meshtastic role)"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC FLOODMAX 10 20"),
            "OM OXICORE: usage: FLOODMAX <1-64 general> <1-64 unscoped> <1-64 advert>"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC FLOODMAX 10 20 3"),
            "OM OXICORE: flood_max=10 unscoped=20 advert=3"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC NAME Oxi Core"),
            "OM OXICORE: name='Oxi Core' (saved)"
        );
        assert!(run(&mut context, &JENCORE, "/nexus-local JC").starts_with(
            "OM OXICORE: ON relay=ON path=1B reg=0\n adv=0/0min hybrid=ON (0x14B4) bridge=OFF\n rx=0 dup=0 tx=0 contacts=0\n name=Oxi Core"
        ));
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC HYBRID OFF"),
            "OM OXICORE: HybridSync OFF (standard 0x2B)"
        );
        assert!(run(&mut context, &JENCORE, "/nexus-local JC BOGUS")
            .starts_with("OM OXICORE: 'BOGUS' is unknown"));
        assert!(run(&mut context, &JENCORE, "/nexus-local JC ADVERT foo")
            .starts_with("OM OXICORE: usage: ADVERT"));
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus-local JC ID"),
            "OM OXICORE: identity not loaded yet (advertise once or run JC ON)"
        );
    }
    #[test]
    fn policy_region_and_advert_subcommands() {
        let mut context = context();
        let mut run = |line: &str| run(&mut context, &JENCORE, line);
        assert_eq!(
            run("/nexus-local JC DISCOVER"),
            "OM OXICORE: OFF (use JC ON first)"
        );
        run("/nexus-local JC ON");
        assert_eq!(
            run("/nexus-local JC DISCOVER"),
            "OM OXICORE: discover sent (tag=12345678); replies in JC NEIGHBORS"
        );
        assert_eq!(
            run("/nexus-local JC NEIGHBORS"),
            "OM OXICORE: 0 neighbour(s)"
        );
        assert_eq!(
            run("/nexus-local JC BLOCK PING ON"),
            "OM OXICORE: block PING ON (saved)"
        );
        assert_eq!(
            run("/nexus-local JC BLOCK"),
            "OM OXICORE: block trace=0 ping=1 disc=0"
        );
        assert_eq!(
            run("/nexus-local JC BLOCK NOPE ON"),
            "OM OXICORE: usage: BLOCK TRACE|PING|DISC ON|OFF"
        );
        assert_eq!(
            run("/nexus-local JC ROUTE ON"),
            "OM OXICORE: set a burner first"
        );
        assert_eq!(
            run("/nexus-local JC BURNER a1:b2:c3"),
            "OM OXICORE: burner a1b2c3, stamping (saved)"
        );
        assert_eq!(
            run("/nexus-local JC BURNER"),
            "OM OXICORE: 1 burner(s): a1b2c3"
        );
        assert_eq!(run("/nexus-local JC ROUTE"), "OM OXICORE: route claim ON");
        assert_eq!(
            run("/nexus-local JC MULTIBURNER 010203 0a0b0c"),
            "OM OXICORE: 2 aliases, random stamp + claim-any (saved)"
        );
        assert_eq!(
            run("/nexus-local JC MULTIBURNER 0102"),
            "OM OXICORE: usage: MULTIBURNER <hex6> [<hex6>...]|OFF"
        );
        assert!(run("/nexus-local JC").ends_with(" burner=2 route=ON"));
        assert_eq!(
            run("/nexus-local JC MULTIBURNER OFF"),
            "OM OXICORE: multiburner cleared (saved)"
        );
        assert_eq!(
            run("/nexus-local JC TRACEALERT ON"),
            "OM OXICORE: trace alert ON (saved)"
        );
        assert_eq!(
            run("/nexus-local JC REGION ADD #madrid"),
            "OM OXICORE: region '#madrid' added"
        );
        assert_eq!(
            run("/nexus-local JC REGION ADD es-west"),
            "OM OXICORE: region 'es-west' added"
        );
        assert_eq!(
            run("/nexus-local JC REGION HOME es-west"),
            "OM OXICORE: home region 'es-west'"
        );
        assert_eq!(
            run("/nexus-local JC REGION"),
            "OM OXICORE: regions=2 home=es-west unscoped=ON | madrid, *es-west"
        );
        assert_eq!(
            run("/nexus-local JC REGION DEL nowhere"),
            "OM OXICORE: region not found"
        );
        assert_eq!(
            run("/nexus-local JC REGION OFF"),
            "OM OXICORE: region scoping OFF"
        );
        assert_eq!(
            run("/nexus-local JC REGION"),
            "OM OXICORE: regions=0 home=none unscoped=ON"
        );
        assert_eq!(
            run("/nexus-local JC ADVERT INTERVAL 60"),
            "OM OXICORE: usage: ADVERT INTERVAL <local-min> <flood-min>"
        );
        assert_eq!(
            run("/nexus-local JC ADVERT INTERVAL 60 99999"),
            "OM OXICORE: intervals must be 0..10080 minutes"
        );
        assert_eq!(
            run("/nexus-local JC ADVERT INTERVAL 60 720"),
            "OM OXICORE: advert local=60min flood=720min"
        );
        assert_eq!(
            run("/nexus-local JC ADVERT INTERVAL"),
            "OM OXICORE: advert local=60min flood=720min (0=off)"
        );
        assert_eq!(
            run("/nexus-local JC ADVERT LOCAL"),
            "OM OXICORE: local ADVERT queued"
        );
        assert_eq!(
            run("/nexus-local JC ADVERT"),
            "OM OXICORE: flood ADVERT queued"
        );
    }

    #[cfg(feature = "jencore-admin")]
    #[test]
    fn remote_admin_passwords_and_enable_bits() {
        let mut context = context();
        assert!(run(&mut context, &JENCORE, "/nexus JC ADMIN").contains("not built"));
        context.jencore_admin = Some(Default::default());
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ADMIN"),
            "OM OXICORE: remote admin: ADMIN OFF (password none) | GUEST OFF (password none: open) | READONLY (password none) | 2 client(s)"
        );
        // No admin logins without a password.
        assert!(run(&mut context, &JENCORE, "/nexus JC ADMIN ON").contains("set a password first"));
        assert!(run(
            &mut context,
            &JENCORE,
            "/nexus JC ADMIN PW 0123456789abcdef"
        )
        .contains("at most 15"));
        let reply = run(&mut context, &JENCORE, "/nexus JC ADMIN PW secreto");
        assert_eq!(
            reply,
            "OM OXICORE: remote ADMIN password set (saved); ADMIN is OFF"
        );
        assert!(!reply.contains("secreto"));
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ADMIN ON"),
            "OM OXICORE: remote ADMIN ON (saved)"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC GUEST ON"),
            "OM OXICORE: remote GUEST ON (saved)"
        );
        assert!(run(&mut context, &JENCORE, "/nexus JC guest pw hola").contains("GUEST is ON"));
        let access = context.jencore_admin.clone().unwrap();
        assert!(access.admin_enabled && access.guest_enabled);
        assert_eq!(access.admin_password.as_str(), "secreto");
        assert_eq!(access.guest_password.as_str(), "hola");
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC GUEST"),
            "OM OXICORE: remote admin: ADMIN ON (password set) | GUEST ON (password set) | READONLY (password none) | 2 client(s)"
        );
        // Read-only: on while it has a password, and never another's.
        for taken in ["secreto", "hola"] {
            let line = std::format!("/nexus JC READONLY PW {taken}");
            assert!(run(&mut context, &JENCORE, &line).contains("must differ"));
        }
        assert!(run(&mut context, &JENCORE, "/nexus JC READONLY PW mirar")
            .contains("set (saved); READONLY is ON"));
        let saved = context.jencore_admin.clone().unwrap();
        assert_eq!(saved.ro_password.as_str(), "mirar");
        assert!(run(&mut context, &JENCORE, "/nexus JC GUEST PW mirar").contains("must differ"));
        assert!(
            run(&mut context, &JENCORE, "/nexus JC READONLY OFF").contains("usage: READONLY [PW")
        );
        assert!(run(&mut context, &JENCORE, "/nexus JC READONLY PW")
            .contains("cleared (saved); READONLY is OFF"));
        // Clearing the admin password switches admin off.
        assert!(run(&mut context, &JENCORE, "/nexus JC ADMIN PW")
            .contains("cleared (saved); ADMIN is OFF"));
        assert!(!context.jencore_admin.clone().unwrap().admin_enabled);
        assert!(run(&mut context, &JENCORE, "/nexus JC ADMIN MAYBE").contains("usage: ADMIN"));
    }

    #[cfg(feature = "jencore-room")]
    #[test]
    fn the_room_needs_a_password_or_open_and_never_shows_one() {
        let mut context = context();
        assert!(run(&mut context, &JENCORE, "/nexus JC ROOM").contains("not built"));
        context.jencore_room = Some(Default::default());
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM"),
            "OM OXICORE: room OFF | no key yet | password none | admin password none | open no | 0 member(s) | 0 post(s)"
        );
        assert!(
            run(&mut context, &JENCORE, "/nexus JC ROOM ON").contains("set a room password first")
        );
        assert!(
            run(&mut context, &JENCORE, "/nexus JC ROOM PW 0123456789abcdef")
                .contains("at most 15")
        );
        let reply = run(&mut context, &JENCORE, "/nexus JC ROOM PW hola");
        assert_eq!(
            reply,
            "OM OXICORE: room password set (saved); the room is OFF"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM ON"),
            "OM OXICORE: room ON (saved)"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC room admin pw secreto"),
            "OM OXICORE: room admin password set (saved); the room is ON"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM NAME Sala de Jenny"),
            "OM OXICORE: room name \"Sala de Jenny\" (saved)"
        );
        assert!(run(&mut context, &JENCORE, "/nexus JC ROOM NAME").contains("1 to 31"));
        let status = run(&mut context, &JENCORE, "/nexus JC ROOM");
        assert_eq!(
            status,
            "OM OXICORE: room ON | name \"Sala de Jenny\" | key 01020304 | password set | admin password set | open no | 0 member(s) | 0 post(s)"
        );
        assert!(!status.contains("hola") && !status.contains("secreto"));
        // Without its password a room that is not open goes off.
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM PW"),
            "OM OXICORE: room password cleared (saved); the room is OFF"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM OPEN ON"),
            "OM OXICORE: room open yes (saved); the room is OFF"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM ON"),
            "OM OXICORE: room ON (saved)"
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM OPEN OFF"),
            "OM OXICORE: room open no (saved); the room is OFF"
        );
        let settings = context.jencore_room.clone().unwrap().settings;
        assert!(!settings.on && !settings.open && settings.password.is_empty());
        assert_eq!(settings.admin_password.as_str(), "secreto");

        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM POST hola a todos"),
            "OM OXICORE: the room is off"
        );
        run(&mut context, &JENCORE, "/nexus JC ROOM OPEN ON");
        run(&mut context, &JENCORE, "/nexus JC ROOM ON");
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM POST hola a todos"),
            "OM OXICORE: posted to the room"
        );
        assert_eq!(context.jencore_room.clone().unwrap().posts, 1);
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM ADVERT LOCAL"),
            "OM OXICORE: room local ADVERT queued"
        );
        assert!(
            run(&mut context, &JENCORE, "/nexus JC ROOM ADVERT NOW").contains("usage: ROOM ADVERT")
        );
        assert_eq!(
            run(&mut context, &JENCORE, "/nexus JC ROOM RESET"),
            "OM OXICORE: room members and posts cleared"
        );
        assert_eq!(context.jencore_room.clone().unwrap().posts, 0);
        assert!(run(&mut context, &JENCORE, "/nexus JC ROOM MAYBE").contains("usage: ROOM ["));
        // A board without PSRAM says so.
        context.jencore_room_no_memory = true;
        run(&mut context, &JENCORE, "/nexus JC ROOM OFF");
        assert!(
            run(&mut context, &JENCORE, "/nexus JC ROOM ON").contains("needs a board with PSRAM")
        );
    }

    #[test]
    fn trace_and_ping_arguments() {
        let mut context = context();
        let mut run = |line: &str| run(&mut context, &JENCORE, line);
        assert_eq!(
            run("/nexus-local JC TRACE 3 aabb"),
            "OM OXICORE: only 1/2/4-byte trace paths are allowed"
        );
        assert_eq!(
            run("/nexus-local JC TRACE aabb"),
            "OM OXICORE: OFF (use JC ON first)"
        );
        run("/nexus-local JC ON");
        assert_eq!(
            run("/nexus-local JC TRACE zz"),
            "OM OXICORE: usage: TRACE [1|2|4] <path-hashes-hex>"
        );
        // PATHSIZE 3: the largest size that divides the path.
        assert_eq!(
            run("/nexus-local JC TRACE aabb"),
            "OM OXICORE: TRACE 2B tag=0badcafe hops=1 queued (60s)"
        );
        assert_eq!(
            run("/nexus-local JC TRACE 2 aabbcc"),
            "OM OXICORE: path must be a multiple of 2 byte(s)"
        );
        assert_eq!(
            run("/nexus-local JC TRACE 1 a1:b2:c3"),
            "OM OXICORE: TRACE 1B tag=0badcafe hops=3 queued (60s)"
        );
        assert_eq!(
            run("/nexus-local JC PING a1b2c3"),
            "OM OXICORE: only 1/2/4-byte trace paths are allowed"
        );
        assert_eq!(
            run("/nexus-local JC PING 2 a1b2c3"),
            "OM OXICORE: hash must be exactly 2 byte(s)"
        );
        assert_eq!(
            run("/nexus-local JC PING a1b2c3d4"),
            "OM OXICORE: PING !a1b2c3d4 4B tag=0badcafe queued (60s)"
        );
        assert_eq!(
            run("/nexus-local JC PING Somebody"),
            "OM OXICORE: usage: PING <hex6|hex8|hex4|name>|NEIGHBOR <n> [1|2|4]"
        );
        assert_eq!(
            run("/nexus-local JC PING NEIGHBOR 0"),
            "OM OXICORE: no neighbour '0' (run DISCOVER first)"
        );
        assert_eq!(
            run("/nexus-local JC PING NEIGHBOR 0 3"),
            "OM OXICORE: only 1/2/4-byte trace paths are allowed"
        );
    }

    #[test]
    fn channels_are_added_like_cpp() {
        let mut context = context();
        let mut run = |line: &str| run(&mut context, &JENCORE, line);
        assert_eq!(
            run("/nexus-local JC CHANNELS"),
            "OM OXICORE: added 3 channel(s) (JC:Public, JC:#test, JC:#bot); saved"
        );
        assert_eq!(
            run("/nexus-local JC CHANNELS"),
            "OM OXICORE: JC channels already present (or no free slot)"
        );
        assert_eq!(
            run("/nexus-local JC CHANNELS ADD #madrid"),
            "OM OXICORE: added channel 5 'JC:#madrid'; saved"
        );
        assert_eq!(
            run("/nexus-local JC CHANNELS ADD MC:#madrid"),
            "OM OXICORE: channel 'JC:#madrid' already present"
        );
        assert_eq!(
            run("/nexus-local JC CHANNELS ADD averylongname"),
            "OM OXICORE: name too long (max 11 chars incl. JC:)"
        );
        assert_eq!(
            run("/nexus-local JC CHANNELS ADD x notbase64!"),
            "OM OXICORE: PSK must be base64 for 16 or 32 bytes"
        );
        assert_eq!(
            run("/nexus-local JC CHANNELS ADD x AAAAAAAAAAAAAAAAAAAAAA=="),
            "OM OXICORE: added channel 6 'JC:x'; saved"
        );
        assert_eq!(
            run("/nexus-local JC CHANNELS FOO"),
            "OM OXICORE: usage: CHANNELS [ADD <name> [base64-psk]]"
        );
        assert_eq!(
            run("/nexus-local JC CONTACTS"),
            "OM OXICORE: paging contacts..."
        );
    }
}
