// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Macro sequences and cron jobs, run from the radio loop's tick as in C++
//! `NexusModule::runOnce`.
//!
//! A sequence (`MACRO SET x A;B;C`, then `MR x`) runs one step every 10 s
//! and answers where the `MR` came from. Cron jobs are checked once a
//! second and answer to the phone only (C++ `toPhoneOnly`).

use core::cell::{Cell, RefCell};

use crate::slot::Slot;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use critical_section::Mutex;
use heapless::String;
use oximesh_nexus::commands::automation::{cron_job, daily_due, run_nested, set_cron_job};
use oximesh_nexus::{Origin, Response};

use super::deferred::{PhoneRoute, Route};
use super::Request;
use crate::state;

/// C++ waits 10 s between sequence steps.
const STEP_GAP_MS: u32 = 10_000;

struct Sequence {
    commands: String<128>,
    /// Byte offset of the next step.
    position: usize,
    due_ms: u32,
    request: Request,
}

static SEQUENCE: Mutex<RefCell<Slot<Sequence>>> = Mutex::new(RefCell::new(Slot::new()));
static STEP_RUNNING: AtomicBool = AtomicBool::new(false);

/// `cronLastRunMs`: when each job last ran (0: not set since boot).
static CRON_LAST_MS: Mutex<Cell<[u32; 8]>> = Mutex::new(Cell::new([0; 8]));
static CRON_CHECK_MS: AtomicU32 = AtomicU32::new(0);
static VOLT_CHECK_MS: AtomicU32 = AtomicU32::new(0);
/// End of the GPIO watch's quiet window (ms since boot; 0: none).
static GPIO_QUIET_UNTIL: Mutex<Cell<u64>> = Mutex::new(Cell::new(0));
/// The quiet window after a GPIO watch report: one alert per 2 s at most,
/// C++'s poll period.
const GPIO_QUIET_MS: u64 = 2_000;

/// C++ checks the voltage rules every 15 s.
const VOLT_CHECK_INTERVAL_MS: u32 = 15_000;
/// A hibernation sleep (C++ "sniff interval 60s").
const HIBERNATE_SLEEP_MS: u32 = 60_000;

/// Starts a macro sequence answering the current request. False while a
/// sequence step runs (C++ refuses nested sequences). A new sequence
/// replaces a running one, as C++ has one.
pub fn start_sequence(commands: &str) -> bool {
    if STEP_RUNNING.load(Ordering::Relaxed) {
        return false;
    }
    let Some(request) = super::current_request() else {
        return false;
    };
    let sequence = Sequence {
        commands: String::try_from(&commands[..floor(commands, 127)]).unwrap_or_default(),
        position: 0,
        due_ms: state::now_ms(),
        request,
    };
    critical_section::with(|cs| SEQUENCE.borrow(cs).borrow_mut().set(sequence));
    true
}

/// A cron job was added: its PER interval counts from now.
pub fn cron_added(slot: usize) {
    if slot < 8 {
        set_last_ms(slot, state::now_ms());
    }
}

/// The vault was loaded: every PER interval counts from now (C++ LOAD).
pub fn cron_reset() {
    let now = state::now_ms().max(1);
    critical_section::with(|cs| CRON_LAST_MS.borrow(cs).set([now; 8]));
}

fn floor(text: &str, max: usize) -> usize {
    oximesh_nexus::response::floor_char_boundary_pub(text, max)
}

/// Runs whatever is due. Out of line: its response is 2 KiB.
#[inline(never)]
pub fn tick(now: u32) {
    run_sequence_step(now);
    if now.wrapping_sub(CRON_CHECK_MS.load(Ordering::Relaxed)) >= 1_000 {
        CRON_CHECK_MS.store(now, Ordering::Relaxed);
        run_cron(now);
    }
    if now.wrapping_sub(VOLT_CHECK_MS.load(Ordering::Relaxed)) >= VOLT_CHECK_INTERVAL_MS {
        VOLT_CHECK_MS.store(now, Ordering::Relaxed);
        run_volt();
    }
}

fn run_sequence_step(now: u32) {
    let due = critical_section::with(|cs| {
        let mut slot = SEQUENCE.borrow(cs).borrow_mut();
        match slot.as_ref() {
            Some(next) if (now.wrapping_sub(next.due_ms) as i32) >= 0 => slot.take(),
            _ => None,
        }
    });
    let Some(mut sequence) = due else {
        return;
    };
    let rest = &sequence.commands[sequence.position..];
    let (step, more) = match rest.find(';') {
        Some(end) => (&rest[..end], true),
        None => (rest, false),
    };
    let step_len = step.len();
    let step = step.trim_start_matches(' ');
    if !step.is_empty() {
        let mut text = String::<128>::new();
        let _ = text.push_str(step);
        run(&text, &sequence.request, true);
    }
    if more {
        sequence.position += step_len + 1;
        sequence.due_ms = if step.is_empty() {
            now
        } else {
            now.wrapping_add(STEP_GAP_MS)
        };
        critical_section::with(|cs| SEQUENCE.borrow(cs).borrow_mut().set(sequence));
    }
}

fn last_ms(slot: usize) -> u32 {
    critical_section::with(|cs| CRON_LAST_MS.borrow(cs).get()[slot])
}

fn set_last_ms(slot: usize, ms: u32) {
    critical_section::with(|cs| {
        let cell = CRON_LAST_MS.borrow(cs);
        let mut last = cell.get();
        last[slot] = ms.max(1);
        cell.set(last);
    });
}

fn run_cron(now: u32) {
    let wall = state::epoch_now().unwrap_or(0);
    let uptime = now / 1_000;
    for slot in 0..8 {
        let mut last = last_ms(slot);
        if last == 0 {
            // Boot: intervals count from now, as C++ loads the vault.
            set_last_ms(slot, now);
            last = now;
        }
        let mut job = state::with_nexus_vault(|vault| cron_job(vault, slot));
        if !job.active {
            continue;
        }
        let trigger = match job.mode {
            0 => {
                job.value >= 60
                    && !job.command.is_empty()
                    && now.wrapping_sub(last) >= job.value.saturating_mul(1_000)
            }
            1 => wall > 1_700_000_000 && daily_due(wall, job.value, job.last_run),
            2 => wall > 1_700_000_000 && wall >= job.value && job.last_run < job.value,
            _ => false,
        };
        if !trigger {
            continue;
        }
        state::log(format_args!(
            "nexus: cron job {slot} runs '{}'",
            job.command
        ));
        set_last_ms(slot, now);
        job.last_run = if job.mode == 0 { uptime } else { wall };
        if job.mode == 2 {
            job.active = false;
        }
        state::with_nexus_vault(|vault| set_cron_job(vault, slot, &job));
        run(&job.command, &own_request(), false);
    }
}

/// The GPIO watch, driven by pin edges instead of C++'s 2 s poll: the
/// platform's watch task calls this with the watched pins' `levels` after
/// an edge and when the returned deadline (ms since boot) passes.
///
/// A change is reported at once, as C++ does ("OM: GPIO <pin> changed to
/// HIGH" to the first Nexus channel), then the watch stays quiet for 2 s;
/// at its end any pin whose level differs from what was last reported is
/// reported once. A bouncing input sends one alert and its settled level
/// rather than one per bounce; a short pulse between C++'s polls is no
/// longer missed.
pub fn gpio_watch_levels(levels: u64) -> Option<u64> {
    use core::fmt::Write as _;
    let mask = state::gpio_watch_mask();
    let now = state::now_ms64();
    let quiet_until = critical_section::with(|cs| GPIO_QUIET_UNTIL.borrow(cs).get());
    if now < quiet_until {
        return Some(quiet_until);
    }
    let changed = state::with_gpio_watch_prev(|reported| {
        let changed = (levels ^ *reported) & mask;
        *reported = (*reported & !mask) | (levels & mask);
        changed
    });
    if changed == 0 {
        return None;
    }
    for pin in (0..64u8).filter(|&pin| changed & (1 << pin) != 0) {
        let high = levels & (1 << pin) != 0;
        let mut alert = String::<48>::new();
        let _ = write!(
            alert,
            "OM: GPIO {pin} changed to {}",
            if high { "HIGH" } else { "LOW" }
        );
        state::log(format_args!("{alert}"));
        if let Some(channel) = super::first_nexus_channel() {
            super::context::send_broadcast_text(channel, &alert);
        }
    }
    let until = now + GPIO_QUIET_MS;
    critical_section::with(|cs| GPIO_QUIET_UNTIL.borrow(cs).set(until));
    Some(until)
}

/// A request from us to us, answering the phone only (C++ runs cron jobs
/// and voltage rules that way).
fn own_request() -> Request {
    let ours = state::our_num();
    let mut packet = oximesh_proto::meshtastic::MeshPacket::default();
    packet.set_from(ours).set_to(ours);
    Request {
        from: ours,
        channel: 0,
        to_us: true,
        redirected_to_us: None,
        origin: Origin::Local,
        route: Route::Phone(PhoneRoute::of(&packet)),
        signature: Default::default(),
    }
}

/// C++ `runVoltageAutomations`: the rules, then hibernation's next sleep.
/// Where the platform cannot deep sleep (nRF52) hibernation keeps the
/// receiver off instead (radio task) and the rules keep checking.
fn run_volt() {
    use oximesh_nexus::commands::volt::{evaluate, rule, Step};
    use oximesh_nexus::NexusContext;
    let rules = state::with_nexus_vault(|vault| core::array::from_fn(|slot| rule(vault, slot)));
    let hibernating = state::hibernating();
    let steps = state::with_volt_runtime(|runtime| {
        evaluate(&rules, runtime, hibernating, &mut |channel| {
            super::NodeContext.voltage_mv(channel)
        })
    });
    let sleep = || {
        if state::deep_sleep_supported() {
            state::request_deep_sleep(HIBERNATE_SLEEP_MS);
        }
    };
    for step in steps {
        match step {
            Step::Run(command) => run(&command, &own_request(), false),
            Step::Hibernate(command) => {
                state::set_hibernating(true);
                state::log(format_args!("nexus: VOLT hibernating"));
                if !command.is_empty() {
                    run(&command, &own_request(), false);
                }
                sleep();
            }
            Step::Wake(command) => {
                state::set_hibernating(false);
                state::log(format_args!("nexus: VOLT woke from hibernation"));
                if !command.is_empty() {
                    run(&command, &own_request(), false);
                }
            }
            Step::SleepAgain => sleep(),
            Step::AutoWake => {
                state::set_hibernating(false);
                state::log(format_args!("nexus: VOLT auto-woke from hibernation"));
            }
        }
    }
}

/// Runs one stored command as nested under `request` and sends its reply.
fn run(command: &str, request: &Request, sequence_step: bool) {
    super::set_request(request.clone());
    let mut response = Response::new();
    STEP_RUNNING.store(sequence_step, Ordering::Relaxed);
    // Jobs run as the node itself (`Local`); a mesh-origin step is no more
    // than a broadcast, so it gets no target to inherit.
    let target = match request.origin {
        Origin::Local => oximesh_nexus::Target::Local,
        Origin::Mesh => oximesh_nexus::Target::Broadcast,
    };
    run_nested(
        command,
        request.origin,
        target,
        &mut super::NodeContext,
        &mut response,
    );
    STEP_RUNNING.store(false, Ordering::Relaxed);
    super::deferred::deliver(request.route.clone(), &response);
    if let Some(job) = response.deferred().cloned() {
        super::deferred::wait(job, request.route.clone());
    }
}
