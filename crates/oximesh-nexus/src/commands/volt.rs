// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `VOLT`/`VOLTAGE`: voltage rules, as C++ `volt_rules` and
//! `runVoltageAutomations`. Four slots in the vault (RAM until `SAVE`),
//! each `<mV> <HIGH|LOW> <CMD|HIB|WAKE> [BAT|CH1..3] [command]`.
//!
//! Unlike C++, every form answers: C++ writes most replies and returns
//! before sending them.

use core::fmt::Write as _;

use heapless::{String, Vec};
use oximesh_store::nexus_vault::{fields, NexusVault};

use crate::args::{atof, int};
use crate::context::NexusContext;
use crate::error::CommandError;
use crate::invocation::Invocation;
use crate::response::{floor_char_boundary, Response};

command!(
    VOLT,
    ["VOLTAGE", "VOLT"],
    System,
    "VOLT [LIST|WAKE|<1-4> [OFF|<V|mV> <HIGH|LOW> <CMD|HIB|WAKE> [BAT|CH1..3] [cmd]]]",
    "Voltage rules: run a command, hibernate or wake",
    volt
);

/// What a rule does when it fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Slot unused.
    None,
    /// Run the command.
    Command,
    /// Hibernate (deep sleep, waking every 60 s to measure), then the command.
    Hibernate,
    /// End hibernation, then the command.
    Wake,
}

/// One vault rule (C++ `NexusVoltRule`, 38 bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Threshold in millivolts; 0 is unused.
    pub mv: u16,
    /// What it does.
    pub action: Action,
    /// True: fires at or above the threshold; false: at or below.
    pub high: bool,
    /// 0 battery (or the first power channel), 1 and 2 the other channels.
    pub channel: u8,
    /// Up to 31 bytes.
    pub command: String<32>,
}

const RULE_LEN: usize = 38;

/// Reads rule `slot` (0..4).
pub fn rule(vault: &NexusVault, slot: usize) -> Rule {
    let raw = &vault.bytes(fields::VOLT_RULES)[slot * RULE_LEN..slot * RULE_LEN + RULE_LEN];
    let end = raw[6..].iter().position(|&b| b == 0).unwrap_or(32);
    Rule {
        mv: u16::from_le_bytes([raw[0], raw[1]]),
        action: match raw[2] {
            1 => Action::Command,
            2 => Action::Hibernate,
            3 => Action::Wake,
            _ => Action::None,
        },
        high: raw[3] == 0,
        channel: raw[4],
        command: String::try_from(core::str::from_utf8(&raw[6..6 + end]).unwrap_or(""))
            .unwrap_or_default(),
    }
}

fn set_rule(vault: &mut NexusVault, slot: usize, rule: Option<&Rule>) {
    let mut all = [0u8; 4 * RULE_LEN];
    all.copy_from_slice(vault.bytes(fields::VOLT_RULES));
    let raw = &mut all[slot * RULE_LEN..slot * RULE_LEN + RULE_LEN];
    raw.fill(0);
    if let Some(rule) = rule {
        raw[..2].copy_from_slice(&rule.mv.to_le_bytes());
        raw[2] = match rule.action {
            Action::None => 0,
            Action::Command => 1,
            Action::Hibernate => 2,
            Action::Wake => 3,
        };
        raw[3] = u8::from(!rule.high);
        raw[4] = rule.channel;
        let command = &rule.command[..floor_char_boundary(&rule.command, 31)];
        raw[6..6 + command.len()].copy_from_slice(command.as_bytes());
    }
    vault.set_bytes(fields::VOLT_RULES, &all);
}

impl Rule {
    fn active(&self) -> bool {
        self.action != Action::None && self.mv != 0
    }
}

/// Debounce and trigger state (C++ `volt_debounce_count`,
/// `volt_triggered`); RAM only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Runtime {
    debounce: [u8; 4],
    triggered: [bool; 4],
}

impl Runtime {
    /// No rule debounced or fired yet.
    pub const fn new() -> Self {
        Self {
            debounce: [0; 4],
            triggered: [false; 4],
        }
    }

    /// The state as 8 bytes, to keep through a deep sleep. (C++ keeps it
    /// in RAM, so a deep sleep resets the debounce and a WAKE rule, which
    /// sees one sample per wake, never fires.)
    pub fn to_bytes(&self) -> [u8; 8] {
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&self.debounce);
        for (slot, &fired) in self.triggered.iter().enumerate() {
            bytes[4 + slot] = u8::from(fired);
        }
        bytes
    }

    /// The state kept by [`Self::to_bytes`].
    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        let mut runtime = Self::new();
        for slot in 0..4 {
            runtime.debounce[slot] = bytes[slot].min(3);
            runtime.triggered[slot] = bytes[4 + slot] != 0;
        }
        runtime
    }

    /// True when slot `slot` fired and has not re-armed.
    pub fn triggered(&self, slot: usize) -> bool {
        self.triggered[slot]
    }

    fn reset(&mut self, slot: usize) {
        self.debounce[slot] = 0;
        self.triggered[slot] = false;
    }
}

/// What the node does after a check (C++ `runVoltageAutomations`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Run a command (phone-only reply).
    Run(String<32>),
    /// Start hibernating, run the command, then sleep 60 s.
    Hibernate(String<32>),
    /// Stop hibernating and run the command.
    Wake(String<32>),
    /// Still hibernating: sleep 60 s again.
    SleepAgain,
    /// Voltage 100 mV over the highest HIB rule and no WAKE rule: awake.
    AutoWake,
}

/// One check of all rules (every 15 s, and on each hibernation wake).
/// `voltage(channel)` gives millivolts, 0 when unknown.
pub fn evaluate(
    rules: &[Rule; 4],
    runtime: &mut Runtime,
    hibernating: bool,
    voltage: &mut dyn FnMut(u8) -> u16,
) -> Vec<Step, 6> {
    let mut steps = Vec::new();
    if !rules.iter().any(Rule::active) && !hibernating {
        return steps;
    }
    let mut hibernating = hibernating;
    for (slot, rule) in rules.iter().enumerate() {
        if !rule.active() {
            continue;
        }
        let current = voltage(rule.channel);
        if current == 0 {
            continue;
        }
        let matched = if rule.high {
            current >= rule.mv
        } else {
            current <= rule.mv
        };
        if matched {
            runtime.debounce[slot] = (runtime.debounce[slot] + 1).min(3);
            if runtime.debounce[slot] >= 3 && !runtime.triggered[slot] {
                runtime.triggered[slot] = true;
                let command = rule.command.clone();
                match rule.action {
                    Action::Command if !command.is_empty() => {
                        let _ = steps.push(Step::Run(command));
                    }
                    Action::Hibernate => {
                        // C++ sleeps right here: later rules wait for the
                        // next wake.
                        let _ = steps.push(Step::Hibernate(command));
                        return steps;
                    }
                    Action::Wake => {
                        hibernating = false;
                        let _ = steps.push(Step::Wake(command));
                    }
                    _ => {}
                }
            }
        } else {
            runtime.debounce[slot] = 0;
            // Re-arm 50 mV past the threshold (hysteresis).
            let rearm = if rule.high {
                u32::from(current) + 50 <= u32::from(rule.mv)
            } else {
                u32::from(current) >= u32::from(rule.mv) + 50
            };
            if rearm {
                runtime.triggered[slot] = false;
            }
        }
    }
    if hibernating {
        let has_wake = rules
            .iter()
            .any(|rule| rule.action == Action::Wake && rule.mv > 0);
        if !has_wake {
            // The highest HIB rule, or 0 mV on the battery when none is
            // left (C++ too): 100 mV above it wakes.
            let (mv, channel) = rules
                .iter()
                .filter(|rule| rule.action == Action::Hibernate)
                .max_by_key(|rule| rule.mv)
                .map_or((0, 0), |rule| (rule.mv, rule.channel));
            if u32::from(voltage(channel)) >= u32::from(mv) + 100 {
                let _ = steps.push(Step::AutoWake);
                return steps;
            }
        }
        let _ = steps.push(Step::SleepAgain);
    }
    steps
}

fn volts(mv: u16) -> (u16, u16) {
    (mv / 1000, (mv % 1000) / 10)
}

fn names(rule: &Rule) -> (&'static str, &'static str, &'static str) {
    let action = match rule.action {
        Action::Command => "CMD",
        Action::Hibernate => "HIB",
        Action::Wake => "WAKE",
        Action::None => "UNK",
    };
    let direction = if rule.high { "HIGH" } else { "LOW" };
    let channel = match rule.channel {
        1 => "CH2",
        2 => "CH3",
        _ => "BAT",
    };
    (direction, action, channel)
}

fn starts(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn token(text: &str) -> (&str, &str) {
    let end = text.find(' ').unwrap_or(text.len());
    let take = floor_char_boundary(&text[..end], 15);
    (&text[..take], text[end..].trim_start_matches(' '))
}

fn volt(
    invocation: &Invocation<'_>,
    context: &mut dyn NexusContext,
    out: &mut Response,
) -> Result<(), CommandError> {
    let p = invocation.args.trim_start_matches(' ');
    let mut rules: [Rule; 4] = core::array::from_fn(|_| Rule {
        mv: 0,
        action: Action::None,
        high: true,
        channel: 0,
        command: String::new(),
    });
    context.with_vault(&mut |vault| rules = core::array::from_fn(|slot| rule(vault, slot)));
    let mut runtime = Runtime::default();
    context.with_volt_runtime(&mut |state| runtime = *state);

    if p.is_empty() || p.eq_ignore_ascii_case("LIST") || p.eq_ignore_ascii_case("STATUS") {
        out.start_report("VOLT Rules");
        let battery = context.voltage_mv(0);
        let hibernating = context.hibernating();
        let (v, c) = volts(battery);
        let _ = writeln!(
            out.report(),
            "OM VOLT (Bat: {v}.{c:02}V, Hib: {}):",
            if hibernating { "YES" } else { "NO" }
        );
        for (slot, rule) in rules.iter().enumerate() {
            if !rule.active() {
                let _ = writeln!(out.report(), "[{}] OFF", slot + 1);
                continue;
            }
            let (direction, action, channel) = names(rule);
            let (v, c) = volts(rule.mv);
            let (rv, rc) = volts(context.voltage_mv(rule.channel));
            let command = &rule.command[..floor_char_boundary(&rule.command, 20)];
            let _ = writeln!(
                out.report(),
                "[{}] {v}.{c:02}V {direction} {action} [{channel}] ({}, cur {rv}.{rc:02}V){}{command}",
                slot + 1,
                if runtime.triggered(slot) { "TRIGGERED" } else { "ARMED" },
                if command.is_empty() { "" } else { " : " },
            );
        }
        write!(out, "OM: Paging VOLT rules...")?;
        return Ok(());
    }
    if p.eq_ignore_ascii_case("WAKE") {
        context.set_hibernating(false);
        write!(out, "OM: Hibernation cleared in RAM.")?;
        return Ok(());
    }
    let slot = match p.as_bytes()[0] {
        digit @ b'1'..=b'4' => usize::from(digit - b'1'),
        _ => {
            write!(out, "OM VOLT: Invalid slot '{p}'. Use 1..4.")?;
            return Ok(());
        }
    };
    let p = p[1..].trim_start_matches(' ');
    if p.is_empty() {
        let rule = &rules[slot];
        if !rule.active() {
            write!(out, "OM VOLT [{}]: OFF", slot + 1)?;
        } else {
            let (direction, action, channel) = names(rule);
            let (v, c) = volts(rule.mv);
            write!(
                out,
                "OM VOLT [{}]: {v}.{c:02}V {direction} {action} [{channel}] {}{}",
                slot + 1,
                if runtime.triggered(slot) {
                    "[TRIG] "
                } else {
                    "[ARMED] "
                },
                rule.command
            )?;
        }
        return Ok(());
    }
    if ["OFF", "CLEAR", "NONE"]
        .iter()
        .any(|word| p.eq_ignore_ascii_case(word))
        || p == "0"
    {
        context.with_vault(&mut |vault| set_rule(vault, slot, None));
        context.with_volt_runtime(&mut |state| state.reset(slot));
        write!(
            out,
            "OM: Volt slot [{}] cleared (RAM). /nexus SAVE to persist.",
            slot + 1
        )?;
        return Ok(());
    }
    let (volt_text, rest) = token(p);
    let (direction_text, rest) = token(rest);
    let (action_text, mut rest) = token(rest);
    if direction_text.is_empty() || action_text.is_empty() {
        write!(
            out,
            "OM VOLT: Usage: VOLT <1..4> <V|mV> <HIGH|LOW> <CMD|HIB|WAKE> [CH1..3] [cmd...]"
        )?;
        return Ok(());
    }
    let mv = if volt_text.contains('.') {
        let volts = atof(volt_text);
        if volts > 0.0 {
            (volts * 1000.0 + 0.5) as u32
        } else {
            0
        }
    } else {
        match int(volt_text) {
            value @ 1..=30 => value as u32 * 1000,
            value if value > 30 => value as u32,
            _ => 0,
        }
    };
    if !(500..=30_000).contains(&mv) {
        write!(
            out,
            "OM VOLT: Invalid voltage '{volt_text}' (range 500..30000 mV)"
        )?;
        return Ok(());
    }
    let high = if ["HIGH", "HI", "RISE", "UP"]
        .iter()
        .any(|w| direction_text.eq_ignore_ascii_case(w))
        || direction_text == ">="
    {
        true
    } else if ["LOW", "LO", "FALL", "DOWN"]
        .iter()
        .any(|w| direction_text.eq_ignore_ascii_case(w))
        || direction_text == "<="
    {
        false
    } else {
        write!(
            out,
            "OM VOLT: Invalid direction '{direction_text}' (HIGH or LOW)"
        )?;
        return Ok(());
    };
    let action =
        if action_text.eq_ignore_ascii_case("CMD") || action_text.eq_ignore_ascii_case("COMMAND") {
            Action::Command
        } else if ["HIB", "HIBERNATE", "SLEEP"]
            .iter()
            .any(|w| action_text.eq_ignore_ascii_case(w))
        {
            Action::Hibernate
        } else if action_text.eq_ignore_ascii_case("WAKE") {
            Action::Wake
        } else {
            write!(
                out,
                "OM VOLT: Invalid action '{action_text}' (CMD, HIB, or WAKE)"
            )?;
            return Ok(());
        };
    let mut channel = 0;
    for (name, number) in [("CH1", 0), ("CH2", 1), ("CH3", 2), ("BAT", 0)] {
        if starts(rest, name) && rest.as_bytes().get(3).is_none_or(|&b| b == b' ') {
            channel = number;
            rest = rest[3..].trim_start_matches(' ');
            break;
        }
    }
    let command = &rest[..floor_char_boundary(rest, 31)];
    // The rule's command runs later as the node itself: refuse what the
    // creator could not run now (review NX-02).
    if !command.is_empty() {
        if let Some(reason) = crate::command::CommandTable::new(crate::commands::COMMANDS)
            .refuse_stored(command, invocation, context)
        {
            write!(out, "OM VOLT: {reason}")?;
            return Ok(());
        }
    }
    if command.is_empty() && matches!(action, Action::Command) {
        write!(out, "OM VOLT: CMD needs a command. Not set.")?;
        return Ok(());
    }
    let rule = Rule {
        mv: mv as u16,
        action,
        high,
        channel,
        command: String::try_from(command).unwrap_or_default(),
    };
    context.with_vault(&mut |vault| set_rule(vault, slot, Some(&rule)));
    context.with_volt_runtime(&mut |state| state.reset(slot));
    let (direction, action, channel) = names(&rule);
    let (v, c) = volts(rule.mv);
    let shown = &command[..floor_char_boundary(command, 16)];
    write!(
        out,
        "OM VOLT: [{}] {v}.{c:02}V {direction} {action} [{channel}]{}{shown} configured (RAM). Run /nexus SAVE to persist.",
        slot + 1,
        if command.is_empty() { "" } else { " : " }
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::String as StdString;

    use super::*;
    use crate::command::{CommandTable, Origin};
    use crate::context::TestContext;
    use crate::invocation::parse;

    fn run(context: &mut TestContext, line: &str) -> (StdString, StdString) {
        let invocation = parse(line).unwrap();
        let mut response = Response::new();
        let table = CommandTable::new(crate::commands::COMMANDS);
        let _ = table.dispatch(&invocation, Origin::Local, context, &mut response);
        (response.reply().into(), response.report_text().into())
    }

    #[test]
    fn rules_and_texts() {
        let mut context = TestContext::default();
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 1").0,
            "OM VOLT [1]: OFF"
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 9").0,
            "OM VOLT: Invalid slot '9'. Use 1..4."
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 1 3.3 LOW HIB BAT UPTIME").0,
            "OM VOLT: [1] 3.30V LOW HIB [BAT] : UPTIME configured (RAM). Run /nexus SAVE to persist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 2 12 >= CMD CH2").0,
            "OM VOLT: CMD needs a command. Not set."
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 2 12 >= HIB CH2").0,
            "OM VOLT: [2] 12.00V HIGH HIB [CH2] configured (RAM). Run /nexus SAVE to persist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 1 5 SIDEWAYS CMD").0,
            "OM VOLT: Invalid direction 'SIDEWAYS' (HIGH or LOW)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 1 99999 LOW CMD").0,
            "OM VOLT: Invalid voltage '99999' (range 500..30000 mV)"
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 1").0,
            "OM VOLT [1]: 3.30V LOW HIB [BAT] [ARMED] UPTIME"
        );
        let (reply, report) = run(&mut context, "/nexus-local VOLTAGE");
        assert_eq!(reply, "OM: Paging VOLT rules...");
        assert_eq!(
            report,
            "OM VOLT Rules:\nOM VOLT (Bat: 0.00V, Hib: NO):\n[1] 3.30V LOW HIB [BAT] (ARMED, cur 0.00V) : UPTIME\n[2] 12.00V HIGH HIB [CH2] (ARMED, cur 0.00V)\n[3] OFF\n[4] OFF\n"
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT 2 off").0,
            "OM: Volt slot [2] cleared (RAM). /nexus SAVE to persist."
        );
        assert_eq!(
            run(&mut context, "/nexus-local VOLT WAKE").0,
            "OM: Hibernation cleared in RAM."
        );
    }

    fn rule_of(mv: u16, action: Action, high: bool, command: &str) -> Rule {
        Rule {
            mv,
            action,
            high,
            channel: 0,
            command: String::try_from(command).unwrap(),
        }
    }

    #[test]
    fn evaluation_as_cpp() {
        let none = rule_of(0, Action::None, true, "");
        let mut rules = [
            rule_of(3300, Action::Hibernate, false, "UPTIME"),
            none.clone(),
            none.clone(),
            none,
        ];
        let mut runtime = Runtime::default();
        let mut battery = 3200u16;
        // Three matching checks before it fires (debounce).
        for _ in 0..2 {
            assert!(evaluate(&rules, &mut runtime, false, &mut |_| battery).is_empty());
        }
        let steps = evaluate(&rules, &mut runtime, false, &mut |_| battery);
        assert_eq!(
            steps.as_slice(),
            &[Step::Hibernate(String::try_from("UPTIME").unwrap())]
        );
        // Hibernating, still low: sleep again.
        assert_eq!(
            evaluate(&rules, &mut runtime, true, &mut |_| battery).as_slice(),
            &[Step::SleepAgain]
        );
        // 100 mV over the rule and no WAKE rule: awake again.
        battery = 3400;
        assert_eq!(
            evaluate(&rules, &mut runtime, true, &mut |_| battery).as_slice(),
            &[Step::AutoWake]
        );
        // With a WAKE rule, only that rule ends it.
        rules[1] = rule_of(3600, Action::Wake, true, "");
        battery = 3700;
        let mut runtime = Runtime::default();
        for _ in 0..2 {
            evaluate(&rules, &mut runtime, true, &mut |_| battery);
        }
        assert_eq!(
            evaluate(&rules, &mut runtime, true, &mut |_| battery).as_slice(),
            &[Step::Wake(String::new())]
        );
        // The state survives a deep sleep as bytes.
        assert_eq!(Runtime::from_bytes(runtime.to_bytes()), runtime);
    }
}

#[cfg(test)]
mod bench_case {
    use super::*;

    #[test]
    fn hib_then_wake_and_rules_cleared() {
        let mut context = crate::context::TestContext::default();
        let mut response = Response::new();
        let table = crate::command::CommandTable::new(crate::commands::COMMANDS);
        for line in [
            "/nexus-local VOLT 1 4.5 LOW HIB BAT",
            "/nexus-local VOLT 2 3 HIGH WAKE BAT",
        ] {
            let invocation = crate::invocation::parse(line).unwrap();
            let _ = table.dispatch(
                &invocation,
                crate::command::Origin::Local,
                &mut context,
                &mut response,
            );
        }
        let rules: [Rule; 4] = core::array::from_fn(|slot| rule(&context.vault, slot));
        let mut runtime = Runtime::default();
        // The bench V3 at 3.983 V: HIB (slot 1) fires on the third check.
        assert!(evaluate(&rules, &mut runtime, false, &mut |_| 3983).is_empty());
        assert!(evaluate(&rules, &mut runtime, false, &mut |_| 3983).is_empty());
        assert_eq!(
            evaluate(&rules, &mut runtime, false, &mut |_| 3983).as_slice(),
            &[Step::Hibernate(String::new())]
        );
        // After the wake (state kept), WAKE reaches its third match.
        let mut runtime = Runtime::from_bytes(runtime.to_bytes());
        assert_eq!(
            evaluate(&rules, &mut runtime, true, &mut |_| 3983).as_slice(),
            &[Step::Wake(String::new())]
        );
        // Hibernating with every rule gone: awake as soon as it measures.
        let empty: [Rule; 4] = core::array::from_fn(|_| Rule {
            mv: 0,
            action: Action::None,
            high: true,
            channel: 0,
            command: String::new(),
        });
        assert_eq!(
            evaluate(&empty, &mut Runtime::default(), true, &mut |_| 3983).as_slice(),
            &[Step::AutoWake]
        );
    }
}
