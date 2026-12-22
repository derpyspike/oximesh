// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! RTTTL melodies, read as the C++ NonBlockingRtttl library reads them
//! (the PWM buzzer path of ExternalNotificationModule), and the one-melody
//! slot a board's buzzer task plays from.
//!
//! `name:d=4,o=5,b=63:8c6,p,4e.` — the header gives the default duration,
//! octave and tempo; each note is `[duration]<c..b|p>[#][.][octave][.]`.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use heapless::String;

/// Arduino `pitches.h` for octaves 4 to 7 (C++ `notes[]`, index 1..48).
const NOTES: [u16; 48] = [
    262, 277, 294, 311, 330, 349, 370, 392, 415, 440, 466, 494, // 4
    523, 554, 587, 622, 659, 698, 740, 784, 831, 880, 932, 988, // 5
    1047, 1109, 1175, 1245, 1319, 1397, 1480, 1568, 1661, 1760, 1865, 1976, // 6
    2093, 2217, 2349, 2489, 2637, 2794, 2960, 3136, 3322, 3520, 3729, 3951, // 7
];

/// One step of a melody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    /// Tone in hertz; 0 is a pause.
    pub freq_hz: u16,
    /// How long the step lasts in milliseconds (C++ waits one more after a
    /// tone).
    pub ms: u32,
}

/// The notes of an RTTTL text, in order.
pub struct Melody<'a> {
    text: &'a [u8],
    pos: usize,
    default_dur: u32,
    default_oct: u8,
    wholenote: u32,
}

impl<'a> Melody<'a> {
    /// Reads the header as C++ `rtttl::begin` does.
    pub fn new(text: &'a str) -> Self {
        let text = text.as_bytes();
        let mut melody = Self {
            text,
            pos: text.len(),
            default_dur: 4,
            default_oct: 6,
            wholenote: 0,
        };
        let Some(colon) = text.iter().position(|&b| b == b':') else {
            return melody;
        };
        let at = |pos: usize| text.get(pos).copied().unwrap_or(0);
        let mut pos = colon + 1;
        let number = |pos: &mut usize| {
            let mut value = 0u32;
            while at(*pos).is_ascii_digit() {
                value = value
                    .saturating_mul(10)
                    .saturating_add(u32::from(at(*pos) - b'0'));
                *pos += 1;
            }
            value
        };
        if at(pos) == b'd' {
            pos += 2;
            let value = number(&mut pos);
            if value > 0 {
                melody.default_dur = value;
            }
            pos += 1;
        }
        if at(pos) == b'o' {
            pos += 2;
            let value = at(pos).wrapping_sub(b'0');
            pos += 1;
            if (3..=7).contains(&value) {
                melody.default_oct = value;
            }
            pos += 1;
        }
        let mut bpm = 63;
        if at(pos) == b'b' {
            pos += 2;
            bpm = number(&mut pos);
            pos += 1;
        } else if at(pos) == b':' {
            // No tempo: the notes start after this colon (C++ reads the
            // colon as a pause).
            pos += 1;
        }
        // C++ divides by zero for b=0; here the melody is just empty.
        if let Some(beat_ms) = 60_000u32.checked_div(bpm) {
            melody.wholenote = beat_ms * 4;
            melody.pos = pos.min(text.len());
        }
        melody
    }

    fn at(&self, pos: usize) -> u8 {
        self.text.get(pos).copied().unwrap_or(0)
    }
}

impl Iterator for Melody<'_> {
    type Item = Note;

    /// C++ `rtttl::nextnote`.
    fn next(&mut self) -> Option<Note> {
        if self.pos >= self.text.len() || self.at(self.pos) == 0 {
            return None;
        }
        let mut value = 0u32;
        while self.at(self.pos).is_ascii_digit() {
            value = value
                .saturating_mul(10)
                .saturating_add(u32::from(self.at(self.pos) - b'0'));
            self.pos += 1;
        }
        let mut duration = self.wholenote / if value > 0 { value } else { self.default_dur };
        let mut note: usize = match self.at(self.pos) {
            b'c' => 1,
            b'd' => 3,
            b'e' => 5,
            b'f' => 6,
            b'g' => 8,
            b'a' => 10,
            b'b' => 12,
            _ => 0,
        };
        self.pos += 1;
        if self.at(self.pos) == b'#' {
            // A sharp pause stays a pause (C++ plays a C).
            if note > 0 {
                note += 1;
            }
            self.pos += 1;
        }
        if self.at(self.pos) == b'.' {
            duration += duration / 2;
            self.pos += 1;
        }
        let scale = if self.at(self.pos).is_ascii_digit() {
            let scale = self.at(self.pos) - b'0';
            self.pos += 1;
            scale
        } else {
            self.default_oct
        };
        if self.at(self.pos) == b'.' {
            duration += duration / 2;
            self.pos += 1;
        }
        if self.at(self.pos) == b',' {
            self.pos += 1;
        }
        // Outside octaves 4-7 C++ reads past its table; silent here.
        let freq_hz = if note == 0 || !(4..=7).contains(&scale) {
            0
        } else {
            NOTES
                .get((usize::from(scale) - 4) * 12 + note - 1)
                .copied()
                .unwrap_or(0)
        };
        Some(Note {
            freq_hz,
            ms: if freq_hz == 0 { duration } else { duration + 1 },
        })
    }
}

/// The C++ default ringtone (`USERPREFS_RINGTONE_RTTTL`).
pub const DEFAULT_RINGTONE: &str = "24:d=32,o=5,b=565:f6,p,f6,4p,p,f6,p,f6,2p,p,b6,p,b6,p,b6,p,b6,p,b,p,b,p,b,p,b,p,b,p,b,p,b,1p.,2p.,p";

static BUZZER_PRESENT: AtomicBool = AtomicBool::new(false);
static PLAYING: AtomicBool = AtomicBool::new(false);
static MELODY: Mutex<RefCell<Option<String<256>>>> = Mutex::new(RefCell::new(None));

/// Called by a board that drives a buzzer, before it plays anything.
pub fn set_buzzer_present() {
    BUZZER_PRESENT.store(true, Ordering::Relaxed);
}

/// True when this board drives a buzzer.
pub fn buzzer_present() -> bool {
    BUZZER_PRESENT.load(Ordering::Relaxed)
}

/// Plays `melody` on the buzzer, replacing one still playing (C++
/// `rtttl::begin`). Longer melodies are cut at 256 bytes.
pub fn play(melody: &str) {
    let mut end = melody.len().min(256);
    while !melody.is_char_boundary(end) {
        end -= 1;
    }
    let text = String::try_from(&melody[..end]).unwrap_or_default();
    critical_section::with(|cs| *MELODY.borrow(cs).borrow_mut() = Some(text));
}

/// The melody to start now, if one was asked for; it counts as playing
/// until the buzzer calls [`finished`].
pub fn take() -> Option<String<256>> {
    let melody = critical_section::with(|cs| MELODY.borrow(cs).borrow_mut().take());
    if melody.is_some() {
        PLAYING.store(true, Ordering::Relaxed);
    }
    melody
}

/// The buzzer finished the melody it took (or was silenced).
pub fn finished() {
    PLAYING.store(false, Ordering::Relaxed);
}

/// A melody is playing or waiting to start (C++ `rtttl::isPlaying`).
pub fn is_playing() -> bool {
    PLAYING.load(Ordering::Relaxed)
        || critical_section::with(|cs| MELODY.borrow(cs).borrow().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_like_cpp() {
        // 60_000 / 45 * 4 = 5332 ms per whole note.
        let mut melody = Melody::new("StarWars:d=4,o=5,b=45:32p,32f#,8b.,8f#.6,1c");
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 0,
                ms: 166
            })
        );
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 740,
                ms: 167
            })
        );
        // Dotted eighth: 666 + 333.
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 988,
                ms: 1000
            })
        );
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 1480,
                ms: 1000
            })
        );
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 523,
                ms: 5333
            })
        );
        assert_eq!(melody.next(), None);
    }

    #[test]
    fn defaults_and_bad_input() {
        // No header values: d=4, o=6, b=63 → 3808 ms whole, 952 ms quarter.
        let mut melody = Melody::new("x:a");
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 1760,
                ms: 953
            })
        );
        // Without b= the notes still start after the second colon, and a
        // sharp pause stays a pause.
        let mut melody = Melody::new("x::a,p#");
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 1760,
                ms: 953
            })
        );
        assert_eq!(
            melody.next(),
            Some(Note {
                freq_hz: 0,
                ms: 952
            })
        );
        assert_eq!(Melody::new("no colon").next(), None);
        assert_eq!(Melody::new("x:b=0:c").next(), None);
        // Octave 3 has no C++ table entry: silent.
        assert_eq!(Melody::new("x:d=4,o=5,b=60:c3").next().unwrap().freq_hz, 0);
        assert_eq!(Melody::new(DEFAULT_RINGTONE).count(), 34);
    }
}
