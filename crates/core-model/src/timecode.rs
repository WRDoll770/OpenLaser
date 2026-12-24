//! Timecode as other devices show it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// How the app works together with devices that send or need timecode.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TimecodeSettings {
    /// Songs with a timecode start obey incoming timecode.
    pub follow: bool,
    /// For showing and entering times.
    pub frame_rate: FrameRate,
}

/// Frames per second of the timecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameRate {
    Fps24,
    #[default]
    Fps25,
    /// 29.97 per second. Some frame numbers are left out, so that the timecode
    /// stays with the real time.
    Fps30Drop,
    Fps30,
}

impl FrameRate {
    /// In the order of their numbers in MIDI.
    pub const ALL: [Self; 4] = [Self::Fps24, Self::Fps25, Self::Fps30Drop, Self::Fps30];

    pub fn frames_per_second(self) -> f64 {
        match self {
            Self::Fps24 => 24.0,
            Self::Fps25 => 25.0,
            Self::Fps30Drop => 30_000.0 / 1001.0,
            Self::Fps30 => 30.0,
        }
    }

    /// Frame numbers per second.
    fn count(self) -> u32 {
        match self {
            Self::Fps24 => 24,
            Self::Fps25 => 25,
            Self::Fps30Drop | Self::Fps30 => 30,
        }
    }

    /// Numbered as in MIDI.
    pub fn from_number(number: u8) -> Self {
        Self::ALL[usize::from(number & 3)]
    }
}

const DAY_H: u32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timecode {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
    pub rate: FrameRate,
}

impl Timecode {
    /// Number of the frame since midnight.
    pub fn frame(self) -> u32 {
        let minutes = u32::from(self.hours) * 60 + u32::from(self.minutes);
        let seconds = minutes * 60 + u32::from(self.seconds);
        let frame = seconds * self.rate.count() + u32::from(self.frames);
        match self.rate {
            // Two numbers are left out every minute, except every tenth.
            FrameRate::Fps30Drop => frame - 2 * (minutes - minutes / 10),
            _ => frame,
        }
    }

    pub fn from_frame(frame: u32, rate: FrameRate) -> Self {
        let mut number = frame;
        if rate == FrameRate::Fps30Drop {
            const TEN_MINUTES: u32 = 17_982;
            const MINUTE: u32 = 1_798;
            let (tens, rest) = (frame / TEN_MINUTES, frame % TEN_MINUTES);
            number += 18 * tens + 2 * (rest.saturating_sub(2) / MINUTE);
        }
        let count = rate.count();
        let seconds = number / count;
        Self {
            hours: (seconds / 3600 % DAY_H) as u8,
            minutes: (seconds / 60 % 60) as u8,
            seconds: (seconds % 60) as u8,
            frames: (number % count) as u8,
            rate,
        }
    }

    /// Position in seconds, rounded down to a whole frame.
    pub fn at(seconds: f64, rate: FrameRate) -> Self {
        let frame = seconds.max(0.0) * rate.frames_per_second() + 1e-3;
        Self::from_frame(frame as u32, rate)
    }

    /// Reads `hours:minutes:seconds:frames`. With fewer numbers there are no
    /// frames: `minutes:seconds` or `hours:minutes:seconds`.
    pub fn parse(text: &str, rate: FrameRate) -> Option<Self> {
        let numbers: Result<Vec<u8>, _> = text.trim().split(':').map(str::parse).collect();
        let (hours, minutes, seconds, frames) = match *numbers.ok()? {
            [s] => (0, 0, s, 0),
            [m, s] => (0, m, s, 0),
            [h, m, s] => (h, m, s, 0),
            [h, m, s, f] => (h, m, s, f),
            _ => return None,
        };
        let timecode = Self {
            hours,
            minutes,
            seconds,
            frames,
            rate,
        };
        timecode.is_valid().then_some(timecode)
    }

    pub fn seconds(self) -> f64 {
        f64::from(self.frame()) / self.rate.frames_per_second()
    }

    pub fn is_valid(self) -> bool {
        let skipped = self.rate == FrameRate::Fps30Drop
            && self.frames < 2
            && self.seconds == 0
            && !self.minutes.is_multiple_of(10);
        self.hours < 24
            && self.minutes < 60
            && self.seconds < 60
            && u32::from(self.frames) < self.rate.count()
            && !skipped
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (h, m, s, frames) = (self.hours, self.minutes, self.seconds, self.frames);
        write!(f, "{h:02}:{m:02}:{s:02}:{frames:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_frames_match_for_a_whole_day() {
        for rate in FrameRate::ALL {
            let day = (86_400.0 * rate.frames_per_second()) as u32 - 100;
            let mut before = None;
            for frame in (0..day).step_by(7) {
                let timecode = Timecode::from_frame(frame, rate);
                assert!(timecode.is_valid(), "{timecode:?}");
                assert_eq!(timecode.frame(), frame, "{timecode:?}");
                assert_ne!(before.replace(timecode), Some(timecode));
            }
        }
        // Drop frame stays with the clock on the wall.
        let hour = Timecode {
            hours: 1,
            minutes: 0,
            seconds: 0,
            frames: 0,
            rate: FrameRate::Fps30Drop,
        };
        assert!((hour.seconds() - 3600.0).abs() < 0.01);
    }

    #[test]
    fn typed_times() {
        let read = |text| Timecode::parse(text, FrameRate::Fps25).map(|t| t.to_string());
        for (text, expected) in [
            ("1:02:03:04", Some("01:02:03:04")),
            ("02:03", Some("00:02:03:00")),
            (" 1:00:00 ", Some("01:00:00:00")),
            ("5", Some("00:00:05:00")),
            ("0:0:0:25", None),
            ("1:60:00", None),
            ("1:2:3:4:5", None),
            ("abc", None),
            ("", None),
        ] {
            assert_eq!(read(text).as_deref(), expected, "{text}");
        }
    }
}
