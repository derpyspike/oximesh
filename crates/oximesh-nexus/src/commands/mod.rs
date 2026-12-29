// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The command registry.
//!
//! Add a command by defining a [`CommandSpec`] in the matching domain module
//! and adding one line here. This table is the only place that needs to know
//! the complete command surface; it contains data, not dispatch logic.

/// A command's `usage` or `summary`, which only `HELP` prints: nothing in an
/// image without it.
#[cfg(not(feature = "no-cmd-help"))]
macro_rules! help_text {
    ($text:expr) => {
        $text
    };
}
#[cfg(feature = "no-cmd-help")]
macro_rules! help_text {
    ($text:expr) => {
        ()
    };
}

/// Defines a [`CommandSpec`] constant answering on any interface:
/// `command!(NAME, ["NAME", "ALIAS"], Category, "usage", "summary", run)`.
macro_rules! command {
    ($name:ident, [$($alias:literal),+], $category:ident, $usage:literal, $summary:literal, $run:ident) => {
        #[doc = concat!("`", $usage, "`.")]
        pub const $name: $crate::command::CommandSpec = $crate::command::CommandSpec {
            names: &[$($alias),+],
            usage: help_text!($usage),
            summary: help_text!($summary),
            category: $crate::command::Category::$category,
            scope: $crate::command::Scope::Any,
            run: $run,
        };
    };
    ($name:ident, [$($alias:literal),+], $category:ident, $usage:literal, $summary:literal, $run:ident, $scope:ident) => {
        #[doc = concat!("`", $usage, "`.")]
        pub const $name: $crate::command::CommandSpec = $crate::command::CommandSpec {
            names: &[$($alias),+],
            usage: help_text!($usage),
            summary: help_text!($summary),
            category: $crate::command::Category::$category,
            scope: $crate::command::Scope::$scope,
            run: $run,
        };
    };
}

pub mod alerts;
pub mod automation;
pub mod ble;
pub mod build_info;
pub mod channel_edit;
pub mod channels;
pub mod drops;
pub mod ext;
pub mod files;
pub mod firewall;
pub mod firewall_stats;
pub(crate) mod format;
#[cfg(feature = "g3")]
pub mod g3;
#[cfg(not(feature = "no-gpio"))]
pub mod gpio;
pub mod hardware;
#[cfg(not(feature = "no-cmd-help"))]
pub mod help;
pub mod hop_masks;
pub mod hopscale;
#[cfg(any(test, feature = "jencore"))]
pub mod jencore;
#[cfg(any(test, feature = "jentag"))]
pub mod jentag;
#[cfg(feature = "jenwan")]
pub mod jenwan;
pub mod limits;
pub mod lists;
pub mod messaging;
pub mod mqtt;
pub mod node_admin;
pub mod node_lists;
pub mod nodes;
pub mod ota;
pub mod overview;
pub mod pping;
pub mod radio;
pub mod relay_stats;
pub mod relay_switches;
#[cfg(any(test, feature = "rnode"))]
pub mod rnode;
pub mod scan;
pub mod search;
pub mod security;
pub mod sigint;
pub mod signatures;
#[cfg(any(test, feature = "deep-sleep"))]
pub mod sleep;
pub mod stats;
pub mod storage;
pub mod system;
pub mod telemetry;
pub mod time;
pub mod trace;
pub mod traffic_stats;
pub mod transports;
pub mod volt;
pub mod watch;
pub mod zero_hop;

use crate::command::CommandSpec;

/// Every command implemented by OxiMesh.
///
/// Hardware-dependent commands from the C++ surface will be registered here as
/// explicit stubs once the framework is in place; an unknown name must never be
/// the answer for a command the oracle supports.
pub static COMMANDS: &[CommandSpec] = &[
    #[cfg(not(feature = "no-cmd-help"))]
    help::HELP,
    system::INFO,
    system::VERSION,
    system::SYS,
    system::UPTIME,
    system::ROLE,
    system::HEAP,
    system::RAM,
    system::CPU,
    system::FAULTS,
    system::FSFORMAT,
    system::AUTOFORMAT,
    system::OXIBACKUP,
    mqtt::MQTT,
    #[cfg(feature = "g3")]
    g3::G3,
    #[cfg(not(feature = "app-slots"))]
    ota::NO_SLOTS,
    #[cfg(feature = "app-slots")]
    ota::WIFIOTA,
    #[cfg(feature = "app-slots")]
    ota::OTAMODE,
    #[cfg(feature = "app-slots")]
    ota::ROLLBACK,
    #[cfg(feature = "radio-ota")]
    ota::OXIOTA,
    relay_switches::CLIENTALWAYS,
    relay_switches::BASETEXTS,
    relay_switches::SETREBROADCAST,
    hop_masks::HOPMASK,
    hop_masks::CHM,
    hop_masks::PHM,
    #[cfg(not(feature = "no-cmd-zerohop"))]
    zero_hop::ZH,
    build_info::HW,
    build_info::MCUINFO,
    build_info::COMPILATION,
    transports::PHONE,
    transports::WIFI,
    time::TIME,
    time::SETTIME,
    stats::STATS,
    sigint::RSSI,
    sigint::SHORTRSSI,
    #[cfg(not(feature = "no-cmd-packetstats"))]
    scan::RSSILOG,
    scan::RSSITEL,
    scan::SIGSTATS,
    scan::LCS,
    #[cfg(not(feature = "no-cmd-netscan"))]
    scan::NETSCAN,
    #[cfg(not(feature = "no-cmd-clientscan"))]
    scan::CLIENTSCAN,
    #[cfg(not(feature = "no-cmd-noise"))]
    scan::NOISE,
    #[cfg(not(feature = "no-cmd-presetscan"))]
    scan::FREQSCAN,
    #[cfg(not(feature = "no-cmd-presetscan"))]
    scan::PRESETSCAN,
    #[cfg(not(feature = "no-cmd-presetscan"))]
    scan::PRESETSWEEP,
    channels::CHASH,
    nodes::NODES,
    nodes::FNODE,
    nodes::NODEDB,
    nodes::DBINFO,
    nodes::NEIGHBORS,
    telemetry::POS,
    telemetry::TELEMETRY,
    telemetry::UTIL,
    radio::LORA,
    radio::TIER,
    radio::SPLIT,
    radio::APC,
    radio::SETFSK,
    radio::SETADSB,
    radio::CONVOLUTIONAL,
    radio::OKTOMQTT,
    firewall::FIREWALL,
    drops::DROP,
    drops::UNDROP,
    drops::DROPS,
    drops::HEXDROPS,
    drops::SETHEX,
    firewall::OUTDROP,
    firewall::UNOUTDROP,
    firewall::OUTDROPS,
    firewall::HEXOUTDROPS,
    firewall::SETHEXOUT,
    lists::PRALLOW,
    lists::PRBLOCK,
    lists::RDROP,
    lists::NIGN,
    lists::IDR,
    node_lists::FAV,
    node_lists::IGNORE,
    node_lists::DELNODE,
    node_lists::FAVS,
    node_lists::IGNORED,
    node_lists::INFRA,
    #[cfg(not(feature = "no-cmd-relaystats"))]
    relay_stats::RELAYS,
    #[cfg(not(feature = "no-cmd-relaystats"))]
    relay_stats::SRY,
    #[cfg(not(feature = "no-cmd-packetstats"))]
    relay_stats::HOPSTATS,
    #[cfg(not(feature = "no-cmd-packetstats"))]
    relay_stats::HOPMATRIX,
    #[cfg(not(feature = "no-cmd-packetstats"))]
    traffic_stats::PACKETSTATS,
    #[cfg(not(feature = "no-cmd-packetstats"))]
    traffic_stats::SPS,
    #[cfg(not(feature = "no-cmd-chs"))]
    traffic_stats::CHANNELSTATS,
    #[cfg(not(feature = "no-cmd-chs"))]
    traffic_stats::SCHS,
    traffic_stats::TRANSSTATS,
    traffic_stats::MQTTSTATS,
    traffic_stats::CRSTATS,
    traffic_stats::VERIFYSTATS,
    traffic_stats::CLRSTATS,
    search::SEARCHRELAY,
    search::SEARCHKEY,
    search::NODECRC,
    node_admin::REBOOT,
    #[cfg(not(feature = "no-cmd-bleota"))]
    node_admin::BLEOTA,
    node_admin::TX,
    node_admin::NAME,
    node_admin::OWNER,
    node_admin::FIXMYINFO,
    node_admin::FAKEHW,
    node_admin::GOODPRACTICES,
    node_admin::SETCONFIG,
    node_admin::BSAVE,
    node_admin::BLOAD,
    overview::CONFIG,
    #[cfg(feature = "cmd-full-config-dump")]
    overview::FULLCONFIGDUMP,
    overview::SETTINGS,
    overview::MODULES,
    overview::PSRAM,
    overview::METRICS,
    overview::ADMINS,
    overview::NODES28,
    radio::setters::SETROLE,
    #[cfg(not(feature = "no-cmd-sfrole"))]
    radio::SETROLESF,
    radio::CHUTIL,
    radio::MSF,
    #[cfg(not(feature = "no-cmd-sfrole"))]
    radio::SETREBROADCASTSF,
    radio::setters::SETPOWER,
    radio::setters::GETTXPOWER,
    radio::setters::IGNOREMQTT,
    radio::setters::SETPREAMBLE,
    radio::setters::SETSYNCWORD,
    radio::setters::SETLORA,
    radio::setters::PRESET,
    radio::setters::LORA_STATUS,
    #[cfg(not(feature = "no-cmd-lna"))]
    radio::setters::LNA,
    #[cfg(not(feature = "no-cmd-lna"))]
    radio::setters::SETLNA,
    channel_edit::ADDCH,
    channel_edit::DELCH,
    channel_edit::SETCHNAME,
    channel_edit::SETCHPSK,
    channel_edit::SHARE,
    channel_edit::DU,
    messaging::TEXT,
    messaging::TEXTC,
    messaging::TEXTSF,
    messaging::TEXTCSF,
    messaging::DM,
    messaging::DMTEST,
    messaging::DMF,
    messaging::SENDSTATUS,
    messaging::STATUSPS,
    messaging::SENDPOS,
    messaging::SENDNODE,
    automation::ALIAS,
    automation::MACRO,
    automation::GROUP,
    automation::CRON,
    alerts::REDIRECT,
    alerts::TRACE_ALERT,
    alerts::META_ALERT,
    alerts::BELL,
    alerts::PLAY,
    alerts::STARWARS,
    trace::TRACE,
    trace::TRACESF,
    ble::BLE,
    pping::PPING,
    #[cfg(not(feature = "no-cmd-watch"))]
    watch::WATCH,
    security::SECURITY,
    security::SKEY,
    security::TRUSTED,
    security::FEATURES,
    security::CHECKSIG,
    hardware::BRIGHTNESS,
    hardware::ENV,
    hardware::POWER,
    hardware::PMGT,
    #[cfg(any(test, feature = "jentag"))]
    jentag::JENTAG,
    #[cfg(feature = "jenwan")]
    jenwan::JW,
    #[cfg(any(test, feature = "deep-sleep"))]
    sleep::SDS,
    #[cfg(any(test, feature = "deep-sleep"))]
    sleep::BATSLEEP,
    #[cfg(any(test, feature = "deep-sleep"))]
    sleep::WINTER,
    hardware::INALM,
    hardware::SENSORS,
    hardware::TM,
    hardware::ACC,
    volt::VOLT,
    #[cfg(not(feature = "no-gpio"))]
    gpio::GPIO,
    ext::EXT,
    #[cfg(not(feature = "no-cmd-hopscale"))]
    hopscale::HOPSCALE,
    #[cfg(any(test, feature = "jencore"))]
    jencore::JENCORE,
    #[cfg(any(test, feature = "rnode"))]
    rnode::JRNODE,
    files::LS,
    files::FS,
    files::CAT,
    files::RM,
    files::LOAD,
    files::VAULT,
    files::VDF,
    storage::BD,
    #[cfg(not(feature = "no-cmd-ratelimit"))]
    limits::RATELIMIT,
    #[cfg(not(feature = "no-cmd-ratelimit"))]
    limits::RATELIMITSTAT,
    limits::INVALID,
    #[cfg(not(feature = "no-cmd-fsig"))]
    signatures::FSIG,
    #[cfg(not(feature = "no-cmd-fwstats"))]
    firewall_stats::FIREWALLSTATS,
    storage::SAVE,
    storage::FREEZE,
    storage::DBFLUSH,
];

#[cfg(test)]
mod tests {
    extern crate std;

    use core::fmt::Write as _;

    use super::COMMANDS;
    use crate::command::CommandTable;
    use crate::context::TestContext;
    use crate::invocation::parse;
    use crate::response::Response;

    /// A command that exists never says it does not; only those of hardware
    /// the board lacks do.
    #[test]
    fn a_bare_command_is_never_unknown() {
        for spec in super::COMMANDS {
            if ["EXT", "TIER"].contains(&spec.name()) {
                continue;
            }
            for name in spec.names {
                let line = std::format!("/nexus-local {}", name.trim_end_matches('*'));
                let invocation = crate::invocation::parse(&line).unwrap();
                let mut response = crate::response::Response::new();
                let mut context = crate::context::TestContext::default();
                let _ = spec.answer(&invocation, &mut context, &mut response);
                assert!(!response.reply().contains("Unknown command"), "{line}");
            }
        }
    }

    #[test]
    fn names_and_aliases_are_unique() {
        for (index, spec) in COMMANDS.iter().enumerate() {
            for name in spec.names {
                for other in &COMMANDS[index + 1..] {
                    assert!(
                        !other
                            .names
                            .iter()
                            .any(|candidate| candidate.eq_ignore_ascii_case(name)),
                        "duplicate command name or alias: {name}"
                    );
                }
            }
        }
    }

    /// Review NX-01: no command may panic on a multi-byte character at any
    /// byte offset of its arguments, including after a subcommand word from
    /// its usage line.
    #[test]
    fn no_command_panics_on_multibyte_arguments() {
        extern crate std;
        use std::string::String as StdString;
        use std::vec::Vec;

        let mut failures = Vec::new();
        for spec in COMMANDS {
            let name = spec.names[0].trim_end_matches('*');
            let mut prefixes = Vec::from([StdString::new()]);
            for word in spec
                .usage
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            {
                if word.len() > 1
                    && word
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                {
                    prefixes.push(std::format!("{word} "));
                }
            }
            for prefix in &prefixes {
                for wide in ["\u{e9}", "\u{20ac}", "\u{1f600}"] {
                    for n in 0..34 {
                        let args = std::format!("{prefix}{}{wide} x{wide}y 1", "a".repeat(n));
                        let line = std::format!("/nexus-local {name} {args}");
                        let result = std::panic::catch_unwind(|| {
                            let invocation = parse(&line).unwrap();
                            let mut context = TestContext::default();
                            let mut response = Response::new();
                            let _ = CommandTable::new(COMMANDS).dispatch(
                                &invocation,
                                crate::command::Origin::Local,
                                &mut context,
                                &mut response,
                            );
                        });
                        if result.is_err() {
                            failures.push(line);
                        }
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} panics, first: {:?}",
            failures.len(),
            &failures[..failures.len().min(10)]
        );
    }

    fn mesh(line: &str, to_us: bool) -> std::string::String {
        let mut context = TestContext {
            to_us,
            ..TestContext::default()
        };
        run_as(&mut context, crate::command::Origin::Mesh, line)
    }

    fn run_as(
        context: &mut TestContext,
        origin: crate::command::Origin,
        line: &str,
    ) -> std::string::String {
        extern crate std;
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let _ = CommandTable::new(COMMANDS).dispatch(&invocation, origin, context, &mut response);
        std::string::String::from(response.reply())
    }

    /// Review C-02: a broadcast `R DM` is still a broadcast.
    #[test]
    fn a_broadcast_redirect_does_not_make_a_targeted_request() {
        let refused = mesh("/nexus R DM Uxie REBOOT", false);
        assert!(refused.contains("not as a broadcast"), "{refused}");
        let allowed = mesh("/nexus R DM Uxie REBOOT", true);
        assert!(!allowed.contains("broadcast"), "{allowed}");
    }

    /// Review C-02: what a stored job wraps is checked too.
    #[test]
    fn stored_jobs_are_checked_through_tabs_wrappers_and_macros() {
        for line in [
            "/nexus CRON ADD PER 60 SETADSB\tON",
            "/nexus CRON ADD PER 60 R CH 0 SETADSB ON",
            "/nexus CRON ADD PER 60 UPTIME;SETADSB ON",
            "/nexus MACRO SET x SETADSB ON",
        ] {
            let refused = mesh(line, false);
            assert!(refused.contains("local only"), "{line}: {refused}");
        }
        let refused = mesh("/nexus CRON ADD PER 60 NOSUCHTHING", false);
        assert!(refused.contains("unknown command"), "{refused}");
        let refused = mesh("/nexus CRON ADD PER 60 CRON ADD PER 60 SETADSB ON", false);
        assert!(refused.contains("cannot make jobs"), "{refused}");
        let refused = mesh("/nexus CRON ADD PER 60 R CH 0 REBOOT", false);
        assert!(refused.contains("targeted"), "{refused}");

        // A macro the phone stored may hold anything; a mesh job may not run it.
        let mut context = TestContext::default();
        let local = run_as(
            &mut context,
            crate::command::Origin::Local,
            "/nexus-local MACRO SET adsb SETADSB ON",
        );
        assert!(local.contains("stored"), "{local}");
        let refused = run_as(
            &mut context,
            crate::command::Origin::Mesh,
            "/nexus CRON ADD PER 60 MR adsb",
        );
        assert!(refused.contains("local only"), "{refused}");
        let fine = run_as(
            &mut context,
            crate::command::Origin::Mesh,
            "/nexus CRON ADD PER 60 UPTIME",
        );
        assert!(fine.contains("ADDED"), "{fine}");
    }

    /// Jenny 2026-12-05: REBOOT, SDS and FSFORMAT never run from a plain
    /// mesh broadcast; any target suffix or a DM is fine, TX OFF stays open.
    #[test]
    fn reboot_sds_and_fsformat_need_a_target_from_the_mesh() {
        for command in ["REBOOT", "BLEOTA", "SDS 60", "FSFORMAT CONFIRM"] {
            let refused = mesh(&std::format!("/nexus {command}"), false);
            assert!(
                refused.contains("not as a broadcast"),
                "{command}: {refused}"
            );
            for line in [
                std::format!("/nexus-device !00000001 {command}"),
                std::format!("/nexus-group G {command}"),
            ] {
                assert!(!mesh(&line, false).contains("broadcast"), "{line}");
            }
            assert!(!mesh(&std::format!("/nexus {command}"), true).contains("broadcast"));
        }
        assert!(!mesh("/nexus TX OFF", false).contains("broadcast"));
    }

    /// Review NX-02: no nesting turns a mesh command into a local one.
    #[test]
    fn nested_commands_keep_the_mesh_origin() {
        assert!(mesh("/nexus FW SETADSB ON", false).contains("unknown section"));
        let cron = mesh("/nexus CRON ADD PER 60 SETADSB ON", false);
        assert!(cron.contains("local only"), "{cron}");
        let cron = mesh("/nexus CRON ADD PER 60 REBOOT", false);
        assert!(cron.contains("targeted"), "{cron}");
        let cron = mesh("/nexus-device !00000001 CRON ADD PER 60 REBOOT", false);
        assert!(
            !cron.contains("targeted") && !cron.contains("local only"),
            "{cron}"
        );
        let volt = mesh("/nexus VOLT 1 3.3 LOW CMD SETADSB ON", false);
        assert!(volt.contains("local only"), "{volt}");
    }

    #[test]
    fn every_command_has_help_metadata() {
        for spec in COMMANDS {
            assert!(!spec.names.is_empty());
            assert!(!spec.usage.is_empty());
            assert!(!spec.summary.is_empty());
        }
    }

    #[test]
    fn shortrssi_is_registered() {
        let table = CommandTable::new(COMMANDS);
        let mut context = TestContext::default();
        let invocation = parse("/nexus SR").expect("shortrssi invocation");
        let mut response = Response::new();
        table
            .dispatch(
                &invocation,
                crate::command::Origin::Local,
                &mut context,
                &mut response,
            )
            .unwrap();
        assert!(response.reply().starts_with("OM SR:"));
    }

    #[test]
    fn every_command_resolves_through_help() {
        let table = CommandTable::new(COMMANDS);
        let mut context = TestContext::default();
        for spec in COMMANDS {
            let mut line = heapless::String::<64>::new();
            core::write!(&mut line, "/nexus-local HELP {}", spec.name()).unwrap();
            let invocation = parse(&line).expect("help invocation");
            let mut response = Response::new();
            table
                .dispatch(
                    &invocation,
                    crate::command::Origin::Local,
                    &mut context,
                    &mut response,
                )
                .unwrap();
            assert!(
                response.reply().contains(spec.name()),
                "help did not mention {}",
                spec.name()
            );
        }
    }
}
