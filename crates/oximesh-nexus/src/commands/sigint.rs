//! Last-packet signal reports.

use core::fmt::Write as _;

use crate::command::{Category, CommandSpec, Scope};
use crate::commands::format::snr_db;
use crate::context::{NexusContext, RxSummary};
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::Response;

/// `RSSI` / `RS`.
pub const RSSI: CommandSpec = CommandSpec {
    names: &["RSSI", "RS"],
    usage: "RSSI",
    summary: "Signal report for the last received packet",
    category: Category::Sigint,
    scope: Scope::Any,
    run: rssi,
};

/// `SHORTRSSI` / `SR`.
pub const SHORTRSSI: CommandSpec = CommandSpec {
    names: &["SHORTRSSI", "SR"],
    usage: "SHORTRSSI",
    summary: "Compact signal report for the last received packet",
    category: Category::Sigint,
    scope: Scope::Any,
    run: shortrssi,
};

fn rssi(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++ reports the signal of the command packet itself and stays silent
    // for one from this node (`isFromUs`), which every local command is.
    if invocation.is_local() {
        return Ok(());
    }
    let Some(rx) = context.last_rx() else {
        writeln!(out, "OM RSSI: no packet yet")?;
        return Ok(());
    };

    let hops = hops_used(&rx);
    writeln!(out, "OM RSSI:")?;
    write!(out, "📡 Hops:{}/{} ", hops, rx.hop_start)?;
    if hops == 0 {
        writeln!(out, "(Direct)")?;
    } else {
        writeln!(out)?;
        write!(out, "Relay:")?;
        let mut names = 0;
        for node in context.nodes() {
            if (node.num & 0xff) as u8 == rx.relay_node && !node.short_name.is_empty() {
                if names > 0 {
                    write!(out, ",")?;
                }
                write!(out, "{}", node.short_name)?;
                names += 1;
                if names == 5 {
                    break;
                }
            }
        }
        if names > 0 {
            writeln!(out, " (*{:02x})", rx.relay_node)?;
        } else {
            writeln!(out, "*{:02x}", rx.relay_node)?;
        }
    }

    writeln!(
        out,
        "📶 RSSI:{} SNR:{:.1}",
        rx.rssi_dbm,
        crate::fixed::Fixed(snr_of(&rx))
    )?;
    writeln!(
        out,
        "🔬 Δf: {:.0}Hz CR:{}",
        crate::fixed::Fixed(rx.frequency_error_hz.unwrap_or(0) as f32),
        rx.coding_rate.map(|value| value + 4).unwrap_or(0)
    )?;
    write!(
        out,
        "🌐 OM:{}{} MQTT:{}{} UDP:0 PKI:{}",
        u8::from(rx.ok_to_mqtt),
        if rx.ok_to_mqtt { "" } else { "⚠️" },
        u8::from(rx.via_mqtt),
        if rx.via_mqtt { "" } else { "⚠️" },
        u8::from(rx.pki)
    )?;
    write!(
        out,
        " S:{}",
        match rx.signature {
            Some(true) => "🟢",
            Some(false) => "🟠",
            None => "🔴",
        }
    )?;
    writeln!(out)?;
    Ok(())
}

fn shortrssi(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    // C++ reports the signal of the command packet itself and stays silent
    // for one from this node (`isFromUs`), which every local command is.
    if invocation.is_local() {
        return Ok(());
    }
    let Some(rx) = context.last_rx() else {
        writeln!(out, "OM SR: no packet yet")?;
        return Ok(());
    };

    let hops = hops_used(&rx);
    writeln!(out, "OM SR:")?;
    if hops == 0 {
        writeln!(out, "H:{}/{} relay:none", hops, rx.hop_start)?;
    } else {
        writeln!(
            out,
            "H:{}/{} relay:{:02x}",
            hops, rx.hop_start, rx.relay_node
        )?;
    }
    writeln!(
        out,
        "R:{} S:{:.1} F:{:.1}",
        rx.rssi_dbm,
        crate::fixed::Fixed(snr_of(&rx)),
        crate::fixed::Fixed(rx.frequency_error_hz.unwrap_or(0) as f32)
    )?;
    Ok(())
}

fn hops_used(rx: &RxSummary) -> u8 {
    rx.hop_start.saturating_sub(rx.hop_limit)
}

fn snr_of(rx: &RxSummary) -> f32 {
    rx.snr_q4.map(snr_db).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::{RSSI, SHORTRSSI};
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
        (spec.run)(&invocation, context, &mut response).unwrap();
        heapless::String::try_from(response.reply()).unwrap()
    }

    #[test]
    fn local_rssi_is_silent_like_cpp() {
        let mut context = TestContext::default();
        assert_eq!(run(RSSI, "/nexus-local RSSI", &mut context), "");
        assert_eq!(run(SHORTRSSI, "/nexus-local SR", &mut context), "");
    }

    #[test]
    fn rssi_renders_last_packet_metadata() {
        let mut context = TestContext::default();
        let text = run(RSSI, "/nexus RSSI", &mut context);
        assert!(text.contains("📡 Hops:2/3 "));
        assert!(text.contains("Relay:*3a"));
        assert!(text.contains("📶 RSSI:-80 SNR:9.0"));
        assert!(text.contains("🔬 Δf: 54Hz CR:5"));
        assert!(text.contains("🌐 OM:1 MQTT:0⚠️ UDP:0 PKI:0 S:🟢"));
    }

    #[test]
    fn shortrssi_is_compact() {
        let mut context = TestContext::default();
        let text = run(SHORTRSSI, "/nexus SR", &mut context);
        assert!(text.contains("H:2/3 relay:3a"));
        assert!(text.contains("R:-80 S:9.0 F:54.0"));
    }
}
