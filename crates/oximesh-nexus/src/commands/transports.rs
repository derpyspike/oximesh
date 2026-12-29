// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Phone, BLE and WiFi status commands.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::write_ipv4;
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `PHONE`.
pub const PHONE: CommandSpec = CommandSpec {
    names: &["PHONE"],
    usage: help_text!("PHONE"),
    summary: help_text!("USB, BLE and WiFi phone transport state"),
    category: Category::System,
    scope: Scope::Any,
    run: phone,
};

/// `WIFI`.
pub const WIFI: CommandSpec = CommandSpec {
    names: &["WIFI"],
    usage: help_text!("WIFI"),
    summary: help_text!("WiFi association and IP address"),
    category: Category::System,
    scope: Scope::Any,
    run: wifi,
};

fn phone(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let transports = context.transports();
    let yes_no = |value: bool| if value { "YES" } else { "NO" };
    writeln!(out, "OM PHONE:")?;
    // C++ reads the BLE link RSSI; OxiMesh does not track it yet, and C++
    // prints 0 too when it has none.
    writeln!(out, "BT:{} RSSI:0", yes_no(transports.ble_connected))?;
    writeln!(out, "Serial:{}", yes_no(transports.serial_active))?;
    write!(out, "WiFi:{}", yes_no(transports.wifi_connected))?;
    if transports.wifi_present {
        match transports.wifi_app {
            Some((ip, port)) => write!(
                out,
                " App:YES ({}.{}.{}.{}:{port})",
                ip[0], ip[1], ip[2], ip[3]
            )?,
            None => write!(out, " App:NO")?,
        }
    }
    writeln!(out)?;
    Ok(())
}

fn wifi(
    _invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let transports = context.transports();
    if !transports.wifi_present {
        writeln!(out, "OM WIFI: N/A (No WiFi Hardware)")?;
        return Ok(());
    }
    if !transports.wifi_connected {
        // Arduino WL_DISCONNECTED; OxiMesh has no finer WiFi status.
        writeln!(out, "OM WIFI: Not Connected (Status:6)")?;
        return Ok(());
    }
    writeln!(out, "OM WIFI:")?;
    writeln!(out, "SSID:{}", transports.wifi_ssid)?;
    match transports.wifi_rssi {
        Some(rssi) => write!(out, "RSSI:{rssi} BSSID:")?,
        None => write!(out, "RSSI:-- BSSID:")?,
    }
    match transports.wifi_bssid {
        Some(b) => writeln!(
            out,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            b[0], b[1], b[2], b[3], b[4], b[5]
        )?,
        None => writeln!(out, "--")?,
    }
    write!(out, "IP:")?;
    write_ipv4(out, transports.wifi_ip)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{PHONE, WIFI};
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    fn run(
        spec: crate::command::CommandSpec,
        line: &str,
        context: &mut TestContext,
    ) -> heapless::String<1024> {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        spec.answer(&invocation, context, &mut response).unwrap();
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn phone_and_wifi_report_transport_state() {
        let mut context = TestContext::default();
        let text = run(PHONE, "/nexus-local PHONE", &mut context);
        assert_eq!(
            text,
            "OM PHONE:\nBT:YES RSSI:0\nSerial:YES\nWiFi:YES App:NO\n"
        );

        let text = run(WIFI, "/nexus-local WIFI", &mut context);
        assert_eq!(
            text,
            "OM WIFI:\nSSID:TestNet\nRSSI:-61 BSSID:02:00:00:00:00:01\nIP:192.168.1.50\n"
        );
    }
}
