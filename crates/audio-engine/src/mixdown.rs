//! Renders a mix of several songs to a file, ahead of the show. What plays live
//! is then an ordinary song.

use std::collections::VecDeque;
use std::f64::consts::{PI, TAU};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use core_model::{Mix, PartGain, TempoMap};

use crate::decode::{AudioError, Frame, Source};

/// Sample rate of rendered mixes, the one of nearly all music.
const RATE: u32 = 44_100;
/// Speed and volume follow their curves in steps of this many frames, with
/// straight lines in between.
const BLOCK: usize = 64;

/// One song of the mix, in the order of [`Mix::parts`].
#[derive(Debug, Clone)]
pub struct MixInput {
    pub file: PathBuf,
    pub tempo_map: TempoMap,
}

/// Writes the mix as a WAV file and returns its length in seconds. `progress`
/// gets the finished share and ends the work with `false`; then the result is
/// `None` and no file is left. `tempo_map` is [`Mix::tempo_map`].
pub fn render_mix(
    mix: &Mix,
    inputs: &[MixInput],
    tempo_map: &TempoMap,
    file: &Path,
    progress: impl FnMut(f64) -> bool,
) -> Result<Option<f64>, AudioError> {
    let result = render(mix, inputs, tempo_map, file, progress);
    if !matches!(result, Ok(Some(_))) {
        let _ = std::fs::remove_file(file);
    }
    result
}

fn render(
    mix: &Mix,
    inputs: &[MixInput],
    tempo_map: &TempoMap,
    file: &Path,
    mut progress: impl FnMut(f64) -> bool,
) -> Result<Option<f64>, AudioError> {
    let maps: Vec<_> = inputs.iter().map(|i| &i.tempo_map).collect();
    let starts = mix.starts(&maps);
    let ends: Vec<_> = starts
        .iter()
        .zip(&mix.parts)
        .map(|(start, part)| start + part.length_beats)
        .collect();
    let end_s = tempo_map.time_at(ends.iter().copied().fold(0.0, f64::max));
    let blocks = (end_s * f64::from(RATE) / BLOCK as f64).ceil() as usize;
    let mut wav = WavFile::create(file)?;
    let mut limiter = Limiter::new();
    let sinc = Sinc::new();
    let mut voices: Vec<Voice> = Vec::new();
    let mut next = 0;
    for block in 0..blocks {
        let beat_at = |block: usize| {
            let frame = (block * BLOCK) as f64;
            tempo_map.beat_at(frame / f64::from(RATE))
        };
        let (from, to) = (beat_at(block), beat_at(block + 1));
        while starts.get(next).is_some_and(|start| *start < to) {
            let input = &inputs[next];
            let position = |beat: f64| {
                let beat = beat - starts[next] + mix.parts[next].from_beat;
                input.tempo_map.time_at(beat) * f64::from(RATE)
            };
            voices.push(Voice::open(next, &input.file, position(from))?);
            next += 1;
        }
        voices.retain(|voice| ends[voice.part] > from);
        let mut out = [[0.0; 2]; BLOCK];
        for voice in &mut voices {
            let part = voice.part;
            let state = |beat: f64| {
                let into = beat - starts[part];
                let source = into + mix.parts[part].from_beat;
                let frame = inputs[part].tempo_map.time_at(source) * f64::from(RATE);
                let inside = into >= -1e-9 && beat <= ends[part] + 1e-9;
                let silent = PartGain {
                    bass: 0.0,
                    rest: 0.0,
                };
                (frame, if inside { mix.gain(part, into) } else { silent })
            };
            voice.add(&sinc, state(from), state(to), &mut out)?;
        }
        if let Some(done) = limiter.push(out) {
            wav.write(&done)?;
        }
        if block % 1024 == 0 && !progress(block as f64 / blocks as f64) {
            return Ok(None);
        }
    }
    for _ in 0..Limiter::AHEAD {
        if let Some(done) = limiter.push([[0.0; 2]; BLOCK]) {
            wav.write(&done)?;
        }
    }
    wav.finish()?;
    Ok(Some((blocks * BLOCK) as f64 / f64::from(RATE)))
}

/// A song while it is heard in the mix. Reads the file bit by bit.
struct Voice {
    part: usize,
    source: Source,
    more: bool,
    samples: Vec<Frame>,
    /// Frame of the song at the start of `samples`.
    first: i64,
    bass: LowPass,
}

impl Voice {
    fn open(part: usize, file: &Path, position: f64) -> Result<Self, AudioError> {
        // Some sound before, for the filters to settle.
        let first = (position.floor() as i64 - 4096).max(0);
        let source = Source::open(file, RATE, first as f64 / f64::from(RATE))?;
        Ok(Self {
            part,
            source,
            more: true,
            samples: Vec::new(),
            first,
            bass: LowPass::new(180.0),
        })
    }

    /// Adds one block. Both states are the frame of the song and its volume.
    fn add(
        &mut self,
        sinc: &Sinc,
        from: (f64, PartGain),
        to: (f64, PartGain),
        out: &mut [Frame; BLOCK],
    ) -> Result<(), AudioError> {
        let needed = to.0.ceil() as i64 + Sinc::TAPS as i64 - self.first;
        while self.more && (self.samples.len() as i64) < needed {
            self.more = self.source.read(&mut self.samples)?;
        }
        for (i, out) in out.iter_mut().enumerate() {
            let share = i as f64 / BLOCK as f64;
            let position = from.0 + (to.0 - from.0) * share - self.first as f64;
            let sound = sinc.at(&self.samples, position);
            let low = self.bass.run(sound);
            let mixed = |a: f32, b: f32| a + (b - a) * share as f32;
            let bass = mixed(from.1.bass, to.1.bass);
            let rest = mixed(from.1.rest, to.1.rest);
            for side in 0..2 {
                // Exactly the original while both are at full volume.
                out[side] += sound[side] * rest + low[side] * (bass - rest);
            }
        }
        // Dropping in large pieces is cheaper than after every block.
        let done = (to.0.floor() as i64 - Sinc::TAPS as i64 - self.first).max(0) as usize;
        if done > 1 << 16 {
            let done = done.min(self.samples.len());
            self.samples.drain(..done);
            self.first += done as i64;
        }
        Ok(())
    }
}

/// Sound between two samples (windowed sinc).
struct Sinc {
    table: Vec<[f32; Self::TAPS]>,
}

impl Sinc {
    const TAPS: usize = 32;
    const STEPS: usize = 512;

    fn new() -> Self {
        let half = (Self::TAPS / 2) as f64;
        let row = |step: usize| {
            let shift = step as f64 / Self::STEPS as f64;
            let mut row = [0.0f32; Self::TAPS];
            for (i, value) in row.iter_mut().enumerate() {
                let x = i as f64 - (half - 1.0) - shift;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (PI * x).sin() / (PI * x)
                };
                let window = 0.42 + 0.5 * (PI * x / half).cos() + 0.08 * (TAU * x / half).cos();
                *value = if x.abs() < half {
                    (sinc * window) as f32
                } else {
                    0.0
                };
            }
            row
        };
        Self {
            table: (0..=Self::STEPS).map(row).collect(),
        }
    }

    /// Silence outside of `samples`.
    fn at(&self, samples: &[Frame], position: f64) -> Frame {
        let whole = position.floor();
        let part = position - whole;
        let whole = whole as i64;
        let get = |i: i64| {
            let index = usize::try_from(i).ok();
            index.and_then(|i| samples.get(i)).copied()
        };
        if !(1e-6..=1.0 - 1e-6).contains(&part) {
            return get(position.round() as i64).unwrap_or_default();
        }
        let step = part * Self::STEPS as f64;
        let (row, between) = (step as usize, step.fract() as f32);
        let (a, b) = (&self.table[row], &self.table[(row + 1).min(Self::STEPS)]);
        let first = whole - (Self::TAPS as i64 / 2 - 1);
        let mut sum = [0.0; 2];
        for i in 0..Self::TAPS {
            let Some(sample) = get(first + i as i64) else {
                continue;
            };
            let weight = a[i] + (b[i] - a[i]) * between;
            sum[0] += sample[0] * weight;
            sum[1] += sample[1] * weight;
        }
        sum
    }
}

/// Second-order Butterworth filter.
struct LowPass {
    b: f64,
    a1: f64,
    a2: f64,
    state: [[f64; 2]; 2],
}

impl LowPass {
    fn new(frequency: f64) -> Self {
        let k = (PI * frequency / f64::from(RATE)).tan();
        let norm = 1.0 / (1.0 + std::f64::consts::SQRT_2 * k + k * k);
        Self {
            b: k * k * norm,
            a1: 2.0 * (k * k - 1.0) * norm,
            a2: (1.0 - std::f64::consts::SQRT_2 * k + k * k) * norm,
            state: [[0.0; 2]; 2],
        }
    }

    fn run(&mut self, input: Frame) -> Frame {
        let mut out = [0.0; 2];
        for side in 0..2 {
            let x = f64::from(input[side]);
            let state = &mut self.state[side];
            let y = self.b * x + state[0];
            state[0] = 2.0 * self.b * x - self.a1 * y + state[1];
            state[1] = self.b * x - self.a2 * y;
            out[side] = y as f32;
        }
        out
    }
}

/// Turns the volume down shortly before anything would clip. Leaves everything
/// else exactly as it is.
struct Limiter {
    waiting: VecDeque<([Frame; BLOCK], f32)>,
    /// Volume at the start of the next block to leave.
    gain: f32,
}

impl Limiter {
    const AHEAD: usize = 8;
    /// Steepest change per block, down and up again (about a second).
    const DOWN: f32 = 1.0 / Self::AHEAD as f32;
    const UP: f32 = BLOCK as f32 / RATE as f32;

    fn new() -> Self {
        Self {
            waiting: VecDeque::new(),
            gain: 1.0,
        }
    }

    fn push(&mut self, block: [Frame; BLOCK]) -> Option<[Frame; BLOCK]> {
        let peak = block.iter().flatten().fold(0.0f32, |a, s| a.max(s.abs()));
        let allowed = if peak > 1.0 { 1.0 / peak } else { 1.0 };
        self.waiting.push_back((block, allowed));
        if self.waiting.len() <= Self::AHEAD {
            return None;
        }
        let (mut block, now) = self.waiting.pop_front()?;
        // At the end of this block, which is the start of the next one.
        let ahead = self.waiting.iter().enumerate();
        let soon = ahead.map(|(i, (_, allowed))| allowed + i as f32 * Self::DOWN);
        let target = soon.fold((self.gain + Self::UP).min(now), f32::min);
        let start = self.gain.min(now);
        if start < 1.0 || target < 1.0 {
            for (i, frame) in block.iter_mut().enumerate() {
                let gain = start + (target - start) * i as f32 / BLOCK as f32;
                *frame = frame.map(|s| (s * gain).clamp(-1.0, 1.0));
            }
        }
        self.gain = target;
        Some(block)
    }
}

/// 16 bit stereo.
struct WavFile {
    file: BufWriter<File>,
    frames: u64,
    noise: u32,
}

impl WavFile {
    const HEADER: u64 = 44;

    fn create(path: &Path) -> Result<Self, AudioError> {
        let mut file = BufWriter::new(File::create(path).map_err(failed)?);
        file.write_all(&[0; Self::HEADER as usize])
            .map_err(failed)?;
        Ok(Self {
            file,
            frames: 0,
            noise: 0x9E37_79B9,
        })
    }

    fn write(&mut self, frames: &[Frame]) -> Result<(), AudioError> {
        for sample in frames.iter().flatten() {
            // Silence stays silent. Everything else gets a trace of noise, which
            // sounds better than rounding errors that follow the music.
            let noise = if *sample == 0.0 {
                0.0
            } else {
                self.random() - self.random()
            };
            let value = (sample * 32_768.0 + noise).round();
            let value = value.clamp(-32_768.0, 32_767.0) as i16;
            self.file.write_all(&value.to_le_bytes()).map_err(failed)?;
        }
        self.frames += frames.len() as u64;
        Ok(())
    }

    /// From 0 to 1.
    fn random(&mut self) -> f32 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 17;
        self.noise ^= self.noise << 5;
        self.noise as f32 / u32::MAX as f32
    }

    fn finish(mut self) -> Result<(), AudioError> {
        let bytes = self.frames * 4;
        let size = u32::try_from(bytes + Self::HEADER - 8)
            .map_err(|_| AudioError::Write("Der Mix ist länger als 6 Stunden.".into()))?;
        let mut header = b"RIFF".to_vec();
        header.extend(size.to_le_bytes());
        header.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        header.extend(RATE.to_le_bytes());
        header.extend((RATE * 4).to_le_bytes());
        header.extend(b"\x04\0\x10\0data");
        header.extend((bytes as u32).to_le_bytes());
        self.file.seek(SeekFrom::Start(0)).map_err(failed)?;
        self.file.write_all(&header).map_err(failed)?;
        let file = self.file.into_inner().map_err(|e| failed(e.into_error()))?;
        file.sync_all().map_err(failed)
    }
}

fn failed(error: std::io::Error) -> AudioError {
    AudioError::Write(error.to_string())
}

#[cfg(test)]
mod tests {
    use core_model::Song;

    use super::*;

    const LENGTH_S: f64 = 40.0;

    /// Clicks on the beat over a quiet tone.
    fn song(dir: &Path, name: &str, bpm: f64, volume: f64) -> (Song, MixInput) {
        let file = dir.join(name);
        let mut wav = WavFile::create(&file).unwrap();
        let frames: Vec<Frame> = (0..(LENGTH_S * f64::from(RATE)) as usize)
            .map(|i| {
                let time_s = i as f64 / f64::from(RATE);
                let into = (time_s - 0.2).rem_euclid(60.0 / bpm);
                let click = (into * 3000.0 * TAU).cos() * (-into * 300.0).exp();
                let tone = 0.05 * (time_s * 700.0 * TAU).sin();
                [((click * 0.9 + tone) * volume) as f32; 2]
            })
            .collect();
        wav.write(&frames).unwrap();
        wav.finish().unwrap();
        let tempo_map = TempoMap::constant(bpm, 0.2).unwrap();
        let mut song = Song::new(name, &file, LENGTH_S);
        song.tempo_map = Some(tempo_map.clone());
        (song, MixInput { file, tempo_map })
    }

    fn render(songs: &[&(Song, MixInput)], bars: u32, dir: &Path) -> (Mix, TempoMap, Vec<Frame>) {
        let (list, inputs): (Vec<_>, Vec<_>) = songs.iter().map(|(s, i)| (s, i.clone())).unzip();
        let mix = Mix::of_whole_songs(&list, bars).unwrap();
        let maps: Vec<_> = inputs.iter().map(|i| &i.tempo_map).collect();
        let map = mix.tempo_map(&maps).unwrap();
        let file = dir.join("mix.wav");
        let length_s = render_mix(&mix, &inputs, &map, &file, |_| true)
            .unwrap()
            .unwrap();
        let mut source = Source::open(&file, RATE, 0.0).unwrap();
        let mut frames = Vec::new();
        while source.read(&mut frames).unwrap() {}
        assert!((frames.len() as f64 / f64::from(RATE) - length_s).abs() < 1e-6);
        (mix, map, frames)
    }

    #[test]
    fn beats_of_both_songs_fall_together() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (
            song(dir.path(), "a.wav", 120.0, 0.6),
            song(dir.path(), "b.wav", 127.0, 0.6),
        );
        let (mix, map, frames) = render(&[&a, &b], 4, dir.path());
        let start = mix.starts(&[&a.1.tempo_map, &b.1.tempo_map])[1];
        let last = (start + mix.parts[1].length_beats) as usize;
        assert!(last > 100);
        for beat in 5..last - 1 {
            let at = map.time_at(beat as f64) * f64::from(RATE);
            let near = at as usize - 200..at as usize + 200;
            let loud = |f: &Frame| f[0].abs() > 0.25;
            let first = near.clone().find(|i| loud(&frames[*i])).unwrap();
            assert!(
                (first as f64 - at).abs() < 25.0,
                "beat {beat}: {first} {at}"
            );
            // Nothing in between, so no song is out of step.
            let after = first + 1000..first + 15_000;
            assert!(!frames[after].iter().any(loud), "beat {beat}");
        }
    }

    #[test]
    fn single_song_comes_out_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let a = song(dir.path(), "a.wav", 120.0, 1.0);
        let (_, _, frames) = render(&[&a], 4, dir.path());
        let mut original = Vec::new();
        let mut source = Source::open(&a.1.file, RATE, 0.0).unwrap();
        while source.read(&mut original).unwrap() {}
        for (i, (a, b)) in frames.iter().zip(&original).enumerate() {
            // It fades out at the very end.
            let end = i + BLOCK >= frames.len();
            assert!(
                end || (a[0] - b[0]).abs() < 2.0 / 32_768.0,
                "{i}: {a:?} {b:?}"
            );
        }
    }

    #[test]
    fn loud_transitions_do_not_clip() {
        let mut limiter = Limiter::new();
        let mut out = Vec::new();
        for i in 0..2000 {
            let volume = if (500..600).contains(&i) { 1.7 } else { 0.9 };
            let block: Vec<Frame> = (0..BLOCK)
                .map(|n| [volume * (n as f32 / 10.0).sin(); 2])
                .collect();
            out.extend(limiter.push(block.try_into().unwrap()));
        }
        let peak = |blocks: &[[Frame; BLOCK]]| {
            let all = blocks.iter().flatten().flatten();
            all.fold(0.0f32, |a, s| a.max(s.abs()))
        };
        assert!(peak(&out) <= 1.0);
        assert!(peak(&out[520..590]) > 0.95);
        assert!((peak(&out[..400]) - 0.9).abs() < 0.01, "untouched before");
        assert!((peak(&out[1900..]) - 0.9).abs() < 0.01, "and long after");
    }

    #[test]
    fn stopped_rendering_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let (song, input) = song(dir.path(), "a.wav", 120.0, 1.0);
        let mix = Mix::of_whole_songs(&[&song], 4).unwrap();
        let map = mix.tempo_map(&[&input.tempo_map]).unwrap();
        let file = dir.path().join("mix.wav");
        let result = render_mix(&mix, &[input], &map, &file, |_| false);
        assert_eq!(result, Ok(None));
        assert!(!file.exists());
    }
}
