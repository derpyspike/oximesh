// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! When our own telemetry goes out, as C++'s telemetry modules decide it
//! once a minute (`DeviceTelemetryModule::runOnce`, and the same in the
//! environment and power modules): the broadcast to the mesh when its
//! interval has passed (the phone gets a copy), and otherwise, while a
//! phone is connected, the metrics for the phone only. Device telemetry
//! adds LocalStats for the phone every 15 minutes.

use oximesh_mesh::payload::encode_telemetry;
use oximesh_mesh::NodeNum;
use oximesh_proto::meshtastic::{Data, MeshPacket, MeshPacket_, Telemetry};

use crate::state::{self, RadioCommand, RADIO_COMMANDS};

/// C++ `sendToPhoneIntervalMs`: how often [`Schedule::step`] is asked.
pub const TICK_SECS: u64 = 60;
/// C++ `sendStatsToPhoneIntervalMs`.
const STATS_SECS: u32 = 15 * 60;

/// What one tick sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The metrics to the mesh, and a copy to the phone.
    Mesh,
    /// The metrics to the phone only.
    Phone {
        /// Time for LocalStats too (device telemetry).
        stats: bool,
    },
    /// No phone, and not yet time for the mesh.
    Nothing,
}

/// One tick of the environment or power telemetry: `reading` is the
/// latest one, `None` while the measurement is off or no sensor answered.
pub fn sensor_tick(
    schedule: &mut Schedule,
    interval_s: u32,
    reading: Option<oximesh_proto::meshtastic::Telemetry_::Variant>,
) {
    let Some(variant) = reading else {
        return;
    };
    let telemetry = Telemetry {
        r#time: state::epoch_now().unwrap_or(0),
        r#variant: Some(variant),
    };
    let now_s = (state::now_ms64() / 1000) as u32;
    match schedule.step(now_s, interval_s, state::phone_streaming()) {
        Step::Mesh => send_to_mesh(&telemetry),
        Step::Phone { .. } => send_to_phone(&telemetry),
        Step::Nothing => {}
    }
}

/// The times of the last mesh broadcast and the last LocalStats.
#[derive(Default)]
pub struct Schedule {
    last_mesh_s: u32,
    last_stats_s: Option<u32>,
}

impl Schedule {
    /// Whether the next tick broadcasts to the mesh.
    pub fn due(&self, now_s: u32, interval_s: u32) -> bool {
        interval_s != 0 && now_s.wrapping_sub(self.last_mesh_s) >= interval_s
    }

    /// Before a sensor's tick: reads the sensors anew for a broadcast, as
    /// C++ reads them for each telemetry it sends.
    pub async fn prepare(&self, interval_s: u32) {
        if self.due((state::now_ms64() / 1000) as u32, interval_s) {
            crate::sensors::refresh().await;
        }
    }

    /// One tick at uptime `now_s`. `interval_s` is the configured broadcast
    /// interval (0: no broadcasts); `phone` says a phone is connected (C++
    /// takes an empty phone queue for that).
    pub fn step(&mut self, now_s: u32, interval_s: u32, phone: bool) -> Step {
        if self.due(now_s, interval_s) {
            self.last_mesh_s = now_s;
            return Step::Mesh;
        }
        if !phone {
            return Step::Nothing;
        }
        let stats = self
            .last_stats_s
            .is_none_or(|last| now_s.wrapping_sub(last) >= STATS_SECS);
        if stats {
            self.last_stats_s = Some(now_s);
        }
        Step::Phone { stats }
    }
}

/// Queues `telemetry` as a broadcast to the mesh, and a copy for the phone
/// (C++ `sendToMesh` with `ccToPhone`).
pub fn send_to_mesh(telemetry: &Telemetry) {
    let mut data = Data::default();
    if encode_telemetry(telemetry, &mut data).is_ok() {
        let _ = RADIO_COMMANDS.try_send(RadioCommand::SendBroadcast(data.clone()));
        queue_for_phone(data);
    }
}

/// Queues `telemetry` from our node for the phone only.
pub fn send_to_phone(telemetry: &Telemetry) {
    let mut data = Data::default();
    if encode_telemetry(telemetry, &mut data).is_ok() {
        queue_for_phone(data);
    }
}

/// Queues a broadcast of ours for the phone only.
pub(crate) fn queue_for_phone(data: Data) {
    state::queue_phone_packet(MeshPacket {
        r#from: state::our_num(),
        r#to: NodeNum::BROADCAST.as_u32(),
        r#id: state::next_packet_id(),
        r#payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    });
}

#[cfg(test)]
mod tests {
    use super::{Schedule, Step};

    #[test]
    fn a_connected_phone_gets_metrics_every_tick_and_stats_every_15_minutes() {
        let mut schedule = Schedule::default();
        // 30 minutes between broadcasts, a phone connected from the start.
        assert_eq!(schedule.step(60, 1800, true), Step::Phone { stats: true });
        for minute in 2..=15 {
            assert_eq!(
                schedule.step(minute * 60, 1800, true),
                Step::Phone { stats: false },
                "minute {minute}"
            );
        }
        assert_eq!(
            schedule.step(16 * 60, 1800, true),
            Step::Phone { stats: true }
        );
        // The broadcast's tick sends no LocalStats (C++'s else branch).
        for minute in 17..30 {
            assert_eq!(
                schedule.step(minute * 60, 1800, true),
                Step::Phone { stats: false }
            );
        }
        assert_eq!(schedule.step(30 * 60, 1800, true), Step::Mesh);
        assert_eq!(
            schedule.step(31 * 60, 1800, true),
            Step::Phone { stats: true }
        );
        assert_eq!(schedule.step(60 * 60, 1800, true), Step::Mesh);
    }

    #[test]
    fn without_a_phone_only_the_broadcasts_go_out() {
        let mut schedule = Schedule::default();
        for minute in 1..30 {
            assert_eq!(schedule.step(minute * 60, 1800, false), Step::Nothing);
        }
        assert_eq!(schedule.step(30 * 60, 1800, false), Step::Mesh);
        assert_eq!(schedule.step(31 * 60, 1800, false), Step::Nothing);
        // A phone that connects later gets LocalStats on its first tick.
        assert_eq!(
            schedule.step(32 * 60, 1800, true),
            Step::Phone { stats: true }
        );
        // Interval 0: no broadcasts, the phone is still served.
        let mut off = Schedule::default();
        assert_eq!(off.step(86_400, 0, false), Step::Nothing);
        assert_eq!(off.step(86_460, 0, true), Step::Phone { stats: true });
    }
}
