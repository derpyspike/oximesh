// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! The buzzer's system sounds: boot, shutdown, GPS on and off. C++ plays
//! them (`buzz.cpp` `playStartMelody`, `playShutdownMelody`,
//! `playGPSEnableBeep`, `playGPSDisableBeep`) at the same moments; the
//! melodies here are OxiMesh's own (Jenny, 2026-12-02), the rules C++'s.
//!
//! As C++ `playTones`: silent with `buzzer_mode` DISABLED or
//! NOTIFICATIONS_ONLY. They go through the buzzer's one-melody slot
//! (`oximesh_module::rtttl`), so a newer melody replaces one playing.

use oximesh_module::rtttl::{self, Melody};
use oximesh_proto::meshtastic::Config_::DeviceConfig_::{BuzzerMode, Role};

use crate::state;

/// A system sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    /// Up, a step back, up to the octave.
    Boot,
    /// The same, falling.
    Shutdown,
    /// Two quick notes up.
    GpsOn,
    /// Two quick notes down.
    GpsOff,
}

impl Sound {
    /// The melody, RTTTL.
    pub const fn melody(self) -> &'static str {
        match self {
            Sound::Boot => "OxiBoot:d=16,o=6,b=200:c,g,e,8c7",
            Sound::Shutdown => "OxiOff:d=16,o=6,b=200:c7,g,e,8c",
            Sound::GpsOn => "OxiGpsOn:d=16,o=6,b=200:e,8b",
            Sound::GpsOff => "OxiGpsOff:d=16,o=6,b=200:b,8e",
        }
    }

    /// How long it plays.
    pub fn length_ms(self) -> u32 {
        Melody::new(self.melody()).map(|note| note.ms).sum()
    }
}

/// C++ `playTones`: system tones sound unless the buzzer is off or kept for
/// notifications.
fn allowed() -> bool {
    let mode = state::config()
        .device()
        .map(|device| device.buzzer_mode)
        .unwrap_or_default();
    mode != BuzzerMode::Disabled && mode != BuzzerMode::NotificationsOnly
}

/// Plays `sound` when the board has a buzzer and the mode allows it; true
/// when it was started.
pub fn play(sound: Sound) -> bool {
    if !rtttl::buzzer_present() || !allowed() {
        return false;
    }
    rtttl::play(sound.melody());
    true
}

/// The boot sound, from a board that drives a buzzer, right after it starts
/// the buzzer task (which may not have run yet, so presence is not asked).
/// C++ `setup`: not for a tracker or sensor in power-saving mode.
pub fn boot() {
    let quiet_role = matches!(
        crate::routing::role(),
        Role::Tracker | Role::TakTracker | Role::Sensor
    );
    if (state::power_saving() && quiet_role) || !allowed() {
        return;
    }
    rtttl::play(Sound::Boot.melody());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_melodies_read_and_are_short() {
        // b=200: a whole note is 1200 ms, a 16th 75 ms, an 8th 150 ms.
        let boot: heapless::Vec<u16, 4> = Melody::new(Sound::Boot.melody())
            .map(|note| note.freq_hz)
            .collect();
        assert_eq!(boot.len(), 4);
        assert!(boot[0] < boot[2] && boot[2] < boot[1] && boot[1] < boot[3]);
        let off: heapless::Vec<u16, 4> = Melody::new(Sound::Shutdown.melody())
            .map(|note| note.freq_hz)
            .collect();
        assert!(off.windows(2).all(|pair| pair[0] > pair[1]));
        for sound in [Sound::Boot, Sound::Shutdown, Sound::GpsOn, Sound::GpsOff] {
            let ms = sound.length_ms();
            assert!((200..=450).contains(&ms), "{sound:?}: {ms} ms");
        }
    }
}
