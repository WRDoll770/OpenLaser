/// Song position as a function of engine time. Sent whenever playback starts,
/// stops, jumps or is corrected against the audio clock or MIDI timecode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transport {
    pub playing: bool,
    /// `song_s` is the audible position at engine time `engine_s`.
    pub engine_s: f64,
    pub song_s: f64,
    /// Playback speed, 1.0 = original.
    pub rate: f64,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            playing: false,
            engine_s: 0.0,
            song_s: 0.0,
            rate: 1.0,
        }
    }
}

impl Transport {
    pub fn is_valid(&self) -> bool {
        self.engine_s.is_finite()
            && self.song_s.is_finite()
            && self.rate.is_finite()
            && self.rate > 0.0
    }

    /// `None` while stopped, so that a paused song never leaves a beam standing.
    pub fn song_time(&self, engine_s: f64) -> Option<f64> {
        self.playing
            .then_some(self.song_s + (engine_s - self.engine_s) * self.rate)
    }
}
