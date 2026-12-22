// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Formatting helpers shared by command modules.

use core::fmt::Write as _;

use crate::error::CommandError;
use crate::response::Response;

/// Device role name as C++ `getRoleName` spells it (`MUTE`, not
/// `CLIENT_MUTE`).
pub fn role_name(role: u8) -> &'static str {
    const NAMES: [&str; 13] = [
        "CLIENT",
        "MUTE",
        "ROUTER",
        "ROUTER_CLIENT",
        "REPEATER",
        "TRACKER",
        "SENSOR",
        "TAK",
        "HIDDEN",
        "LOST",
        "TAK_TRACKER",
        "ROUTER_LATE",
        "BASE",
    ];
    NAMES.get(usize::from(role)).copied().unwrap_or("UNKNOWN")
}

/// Rebroadcast mode name as C++ `getRebroadcastModeName` spells it.
pub fn rebroadcast_mode_name(mode: u32) -> &'static str {
    const NAMES: [&str; 6] = [
        "ALL",
        "ALL_SKIP",
        "LOCAL_ONLY",
        "KNOWN_ONLY",
        "NONE",
        "CORE_ONLY",
    ];
    NAMES.get(mode as usize).copied().unwrap_or("UNKNOWN")
}

/// Writes `YYYY-MM-DD HH:MM:SS` for a Unix time (UTC), like C++
/// `strftime("%Y-%m-%d %H:%M:%S", gmtime(t))`.
pub fn write_date_time(out: &mut impl core::fmt::Write, epoch: u32) -> core::fmt::Result {
    let days = epoch / 86_400;
    let seconds = epoch % 86_400;
    // Days to civil date (Howard Hinnant's algorithm), valid for 1970..2106.
    let z = days as i64 + 719_468;
    let era = z / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    write!(
        out,
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        seconds / 3_600,
        (seconds % 3_600) / 60,
        seconds % 60
    )
}

/// Writes an uptime line (`1d 2h 3m 4s`).
pub fn write_uptime_line(out: &mut Response, seconds: u32) -> Result<(), CommandError> {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let seconds = seconds % 60;
    writeln!(out, "{days}d {hours}h {minutes}m {seconds}s")?;
    Ok(())
}

/// Converts Meshtastic quarter-decibel SNR to decibels.
pub fn snr_db(snr_q4: i16) -> f32 {
    f32::from(snr_q4) / 4.0
}

/// Writes an IPv4 address.
pub fn write_ipv4(out: &mut Response, ip: [u8; 4]) -> Result<(), CommandError> {
    writeln!(out, "{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])?;
    Ok(())
}

/// C++ `getRelayNames`: short names of up to 5 nodes ending in `id`, comma
/// separated, within an `N + 1`-byte C buffer.
pub fn relay_names<const N: usize>(
    context: &dyn crate::context::NexusContext,
    id: u8,
) -> heapless::String<N> {
    let mut names = heapless::String::<N>::new();
    let mut found = 0;
    let mut add = |num: u32, short: &str| {
        if found >= 5 || num as u8 != id || short.is_empty() {
            return;
        }
        if found > 0 {
            let _ = names.push(',');
        }
        for c in short.chars() {
            if names.push(c).is_err() {
                break;
            }
        }
        found += 1;
    };
    let system = context.system();
    add(system.node_num, &system.short_name);
    context.visit_nodes(&mut |node| add(node.num, &node.short_name));
    names
}
