//! Songs that have been separated into stems: their files, and mixing them while
//! they play.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_model::{Stem, StemMix};

use crate::decode::{AudioError, Frame, Source};
use crate::flac::FlacFile;
use crate::mixdown::MixSound;

/// What plays.
#[derive(Debug, Clone, PartialEq)]
pub enum Sound {
    Song {
        file: PathBuf,
        stems: Option<StemFiles>,
    },
    /// Several songs, mixed while they play.
    Mix(Arc<MixSound>),
}

impl From<&Path> for Sound {
    fn from(file: &Path) -> Self {
        Self::Song {
            file: file.to_owned(),
            stems: None,
        }
    }
}

impl From<&PathBuf> for Sound {
    fn from(file: &PathBuf) -> Self {
        file.as_path().into()
    }
}

/// Three files. The fourth stem is whatever they lack to the original, so that
/// everything together sounds exactly like it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StemFiles {
    folder: PathBuf,
}

impl StemFiles {
    pub fn in_folder(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    /// Drums, bass and vocals.
    pub fn paths(&self) -> [PathBuf; 3] {
        ["drums", "bass", "vocals"].map(|name| self.folder.join(name).with_extension("flac"))
    }

    pub fn exist(&self) -> bool {
        self.paths().iter().all(|path| path.is_file())
    }
}

/// Writes the files of [`StemFiles`] bit by bit.
pub struct StemWriter {
    files: [FlacFile; 3],
}

impl StemWriter {
    pub fn create(files: &StemFiles, rate: u32) -> Result<Self, AudioError> {
        std::fs::create_dir_all(&files.folder).map_err(|e| AudioError::Write(e.to_string()))?;
        let [drums, bass, vocals] = files.paths();
        Ok(Self {
            files: [
                FlacFile::create(&drums, rate)?,
                FlacFile::create(&bass, rate)?,
                FlacFile::create(&vocals, rate)?,
            ],
        })
    }

    /// The next stretch of drums, bass and vocals.
    pub fn write(&mut self, stems: [&[Frame]; 3]) -> Result<(), AudioError> {
        let mut files = self.files.iter_mut().zip(stems);
        files.try_for_each(|(file, frames)| file.write(frames))
    }

    pub fn finish(self) -> Result<(), AudioError> {
        self.files.into_iter().try_for_each(FlacFile::finish)
    }
}

/// One moment of the original, drums, bass and vocals.
pub(crate) type Layers = [Frame; 4];

/// Reads a song together with its stems.
pub(crate) struct LayerSource {
    song: Source,
    stems: Option<[StemSource; 3]>,
    /// Frames still to be dropped after a start in the middle.
    skip: usize,
    chunk: Vec<Frame>,
}

struct StemSource {
    /// `None` after the end or an error; the rest then belongs to the fourth stem.
    source: Option<Source>,
    frames: Vec<Frame>,
}

impl LayerSource {
    /// Without its stems a song still plays.
    pub fn open(sound: &Sound, rate: u32, start_s: f64) -> Result<Self, AudioError> {
        let (file, stems) = match sound {
            Sound::Song { file, stems } => (file, stems.as_ref()),
            Sound::Mix(mix) => {
                return Ok(Self {
                    song: Source::mix(mix, rate, start_s)?,
                    stems: None,
                    skip: 0,
                    chunk: Vec::new(),
                });
            }
        };
        // Song and stems may have different sample rates. Here both have a sample at
        // the same time, elsewhere they would be up to one apart.
        const COMMON_S: f64 = 0.02;
        let from_s = if stems.is_some() {
            (start_s / COMMON_S).floor() * COMMON_S
        } else {
            start_s
        };
        let open = |path: &Path| {
            Source::open(path, rate, from_s).map(|source| StemSource {
                source: Some(source),
                frames: Vec::new(),
            })
        };
        let stems = stems.map(|files| {
            let [drums, bass, vocals] = files.paths();
            Ok::<_, AudioError>([open(&drums)?, open(&bass)?, open(&vocals)?])
        });
        Ok(Self {
            song: Source::open(file, rate, from_s)?,
            stems: stems.and_then(Result::ok),
            skip: ((start_s - from_s) * f64::from(rate)).round() as usize,
            chunk: Vec::new(),
        })
    }

    pub fn has_stems(&self) -> bool {
        self.stems.is_some()
    }

    pub fn duration_s(&self) -> Option<f64> {
        self.song.duration_s
    }

    /// Appends the next piece. `false` once there is nothing more to come.
    pub fn read(&mut self, out: &mut Vec<Layers>) -> Result<bool, AudioError> {
        self.chunk.clear();
        let more = self.song.read(&mut self.chunk)?;
        let start = out.len();
        let silence = Frame::default();
        out.extend(self.chunk.iter().map(|f| [*f, silence, silence, silence]));
        for (n, stem) in self.stems.iter_mut().flatten().enumerate() {
            stem.fill(self.chunk.len());
            let count = self.chunk.len().min(stem.frames.len());
            for (layers, frame) in out[start..].iter_mut().zip(stem.frames.drain(..count)) {
                layers[n + 1] = frame;
            }
        }
        let skipped = self.skip.min(out.len() - start);
        out.drain(start..start + skipped);
        self.skip -= skipped;
        Ok(more)
    }
}

impl StemSource {
    fn fill(&mut self, frames: usize) {
        while self.frames.len() < frames
            && let Some(source) = &mut self.source
        {
            if !matches!(source.read(&mut self.frames), Ok(true)) {
                self.source = None;
            }
        }
    }
}

/// Mixes the stems inside the sound card callback.
pub(crate) struct Mixer {
    goal: [(f32, f32); 4],
    gain: [f32; 4],
    filters: [Filter; 4],
    /// Nothing is changed, so the original can be played as it is.
    neutral: bool,
    step: f32,
}

impl Mixer {
    /// Time to go from silence to full volume.
    const FADE_S: f32 = 0.01;

    pub fn new(mix: &StemMix, rate: u32) -> Self {
        let mut mixer = Self {
            goal: [(1.0, 0.0); 4],
            gain: [1.0; 4],
            filters: [Filter::new(rate); 4],
            neutral: true,
            step: 1.0 / (Self::FADE_S * rate as f32),
        };
        mixer.set(mix);
        // No fade at the beginning of a song.
        for ((gain, filter), goal) in mixer
            .gain
            .iter_mut()
            .zip(&mut mixer.filters)
            .zip(mixer.goal)
        {
            *gain = goal.0;
            filter.position = goal.1;
        }
        mixer
    }

    pub fn set(&mut self, mix: &StemMix) {
        self.goal = Stem::ALL.map(|stem| (mix.gain(stem), mix.get(stem).filter));
        self.neutral = false;
    }

    pub fn run(&mut self, [song, drums, bass, vocals]: Layers) -> Frame {
        if self.neutral {
            return song;
        }
        let other = [0, 1].map(|side| song[side] - drums[side] - bass[side] - vocals[side]);
        let mut out = Frame::default();
        for (n, stem) in [drums, bass, vocals, other].into_iter().enumerate() {
            let (gain, filter) = self.goal[n];
            self.gain[n] += (gain - self.gain[n]).clamp(-self.step, self.step);
            let sound = self.filters[n].run(stem, filter);
            for side in 0..2 {
                out[side] += sound[side] * self.gain[n];
            }
        }
        let untouched = |filter: &Filter| filter.position == 0.0;
        self.neutral = self.goal == [(1.0, 0.0); 4]
            && self.gain == [1.0; 4]
            && self.filters.iter().all(untouched);
        out
    }
}

/// Low-pass to the left, high-pass to the right, as on a DJ mixer. It keeps its
/// shape while it is being turned (state variable filter by Andrew Simper).
#[derive(Clone, Copy)]
struct Filter {
    rate: f32,
    position: f32,
    /// Frames until the coefficients are worked out again.
    wait: u32,
    a: [f32; 3],
    state: [[f32; 2]; 2],
}

impl Filter {
    const EVERY: u32 = 32;
    /// Distance from the middle within which the filter fades in.
    const FADE: f32 = 0.05;
    /// 1 / Q; a slight peak at the corner.
    const DAMPING: f32 = 1.2;

    fn new(rate: u32) -> Self {
        Self {
            rate: rate as f32,
            position: 0.0,
            wait: 0,
            a: [0.0; 3],
            state: [[0.0; 2]; 2],
        }
    }

    fn run(&mut self, input: Frame, goal: f32) -> Frame {
        // The whole way takes a tenth of a second.
        let step = 20.0 / self.rate;
        let before = self.position;
        self.position += (goal - before).clamp(-step, step);
        // Both kinds begin afresh in the middle, where neither is heard.
        if before * self.position <= 0.0 && before != 0.0 {
            self.position = 0.0;
        }
        if self.position == 0.0 {
            self.state = [[0.0; 2]; 2];
            self.wait = 0;
            return input;
        }
        if self.wait == 0 {
            self.wait = Self::EVERY;
            self.prepare();
        }
        self.wait -= 1;
        let [a1, a2, a3] = self.a;
        let share = (self.position.abs() / Self::FADE).min(1.0);
        let mut out = input;
        for (side, state) in self.state.iter_mut().enumerate() {
            let v3 = input[side] - state[1];
            let v1 = a1 * state[0] + a2 * v3;
            let v2 = state[1] + a2 * state[0] + a3 * v3;
            // Too small to hear, but slow to calculate with.
            *state = [2.0 * v1 - state[0], 2.0 * v2 - state[1]]
                .map(|s| if s.abs() < 1e-20 { 0.0 } else { s });
            let filtered = if self.position < 0.0 {
                v2
            } else {
                input[side] - Self::DAMPING * v1 - v2
            };
            out[side] += (filtered - input[side]) * share;
        }
        out
    }

    fn prepare(&mut self) {
        let hz = if self.position < 0.0 {
            // From 18 kHz down to 80 Hz.
            18_000.0 * (80.0f32 / 18_000.0).powf(-self.position)
        } else {
            // From 20 Hz up to 8 kHz.
            20.0 * (8_000.0f32 / 20.0).powf(self.position)
        };
        let g = (std::f32::consts::PI * (hz / self.rate).min(0.49)).tan();
        let a1 = 1.0 / (1.0 + g * (g + Self::DAMPING));
        self.a = [a1, g * a1, g * g * a1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn tone(hz: f32) -> impl Iterator<Item = f32> {
        (0..RATE as usize).map(move |i| (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin())
    }

    /// How loud a tone in the drums still is.
    fn through(mix: &StemMix, hz: f32) -> f32 {
        let mut mixer = Mixer::new(mix, RATE);
        let out = tone(hz).map(|s| mixer.run([[s; 2], [s; 2], [0.0; 2], [0.0; 2]])[0]);
        let late: Vec<f32> = out.skip(RATE as usize / 2).collect();
        late.iter().fold(0.0, |max, s| max.max(s.abs()))
    }

    #[test]
    fn filter_takes_away_one_end() {
        let mut mix = StemMix::default();
        mix.drums.filter = -0.6;
        assert!(through(&mix, 60.0) > 0.9);
        assert!(through(&mix, 8_000.0) < 0.02);
        mix.drums.filter = 0.6;
        assert!(through(&mix, 60.0) < 0.02);
        assert!(through(&mix, 8_000.0) > 0.9);
    }

    #[test]
    fn untouched_mix_is_exactly_the_original() {
        let mut mixer = Mixer::new(&StemMix::default(), RATE);
        for s in tone(300.0) {
            let layers = [[s, -s], [s * 0.3; 2], [0.123; 2], [-s * 0.7; 2]];
            let out = mixer.run(layers);
            assert!((out[0] - s).abs() < 1e-6 && (out[1] + s).abs() < 1e-6);
        }
        assert!(mixer.neutral);
        assert_eq!(
            mixer.run([[0.1, 0.2], [0.7; 2], [0.9; 2], [0.3; 2]]),
            [0.1, 0.2]
        );
    }

    #[test]
    fn turning_and_muting_does_not_click() {
        let mut mixer = Mixer::new(&StemMix::default(), RATE);
        let mut mix = StemMix::default();
        let mut before = 0.0;
        for (i, s) in tone(100.0).enumerate() {
            match i {
                10_000 => mix.drums.filter = 1.0,
                20_000 => mix.drums.filter = -1.0,
                30_000 => mix.drums.filter = 0.0,
                40_000 => mix.drums.mute = true,
                _ => {}
            }
            if i % 10_000 == 0 {
                mixer.set(&mix);
            }
            let out = mixer.run([[s; 2], [s; 2], [0.0; 2], [0.0; 2]])[0];
            assert!((out - before).abs() < 0.04, "{i}: {before} {out}");
            before = out;
        }
        assert_eq!(before, 0.0);
    }
}
