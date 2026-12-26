//! Renders a mix of several songs to a file, ahead of the show. What plays live
//! is then an ordinary song.

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_model::{Mix, PartGain, TempoMap};

use crate::decode::{AudioError, Frame};
use crate::sinc::Sinc;
use crate::stems::{LayerSource, Layers, Mixer, Sound, StemFiles, StemPlay};

/// Sample rate of rendered mixes, the one of nearly all music.
const RATE: u32 = 44_100;
/// Speed and volume follow their curves in steps of this many frames, with
/// straight lines in between.
const BLOCK: usize = 64;

/// One song of the mix, in the order of [`Mix::parts`].
#[derive(Debug, Clone, PartialEq)]
pub struct MixInput {
    pub file: PathBuf,
    pub tempo_map: TempoMap,
    /// Only needed if the stems sound different from the original, in the song or
    /// in a transition.
    pub stems: Option<(StemFiles, StemPlay)>,
}

/// Everything that is needed to hear a mix.
#[derive(Debug, Clone, PartialEq)]
pub struct MixSound {
    pub mix: Mix,
    pub inputs: Vec<MixInput>,
    /// [`Mix::tempo_map`]
    pub tempo_map: TempoMap,
}

/// Writes the mix as a WAV file and returns its length in seconds. `progress`
/// gets the finished share and ends the work with `false`; then the result is
/// `None` and no file is left.
pub fn render_mix(
    sound: &Arc<MixSound>,
    file: &Path,
    progress: impl FnMut(f64) -> bool,
) -> Result<Option<f64>, AudioError> {
    let result = render(sound, file, progress);
    if !matches!(result, Ok(Some(_))) {
        let _ = std::fs::remove_file(file);
    }
    result
}

fn render(
    sound: &Arc<MixSound>,
    file: &Path,
    mut progress: impl FnMut(f64) -> bool,
) -> Result<Option<f64>, AudioError> {
    let mut mixer = MixReader::open(sound.clone(), 0.0);
    let mut wav = WavFile::create(file)?;
    while let Some(block) = mixer.next()? {
        wav.write(&block)?;
        if mixer.block.is_multiple_of(1024) && !progress(mixer.block as f64 / mixer.blocks as f64) {
            return Ok(None);
        }
    }
    wav.finish()?;
    Ok(Some(mixer.duration_s()))
}

/// Mixes the songs bit by bit, for a file or while it plays.
pub(crate) struct MixReader {
    sound: Arc<MixSound>,
    /// Beats of the mix.
    starts: Vec<f64>,
    ends: Vec<f64>,
    voices: Vec<Voice>,
    /// Next song to begin.
    next: usize,
    /// Next block to be mixed. The limiter gives it back a little later.
    block: usize,
    blocks: usize,
    limiter: Limiter,
    sinc: Sinc,
    /// Frames of the first block that lie before the start.
    skip: usize,
}

impl MixReader {
    pub const RATE: u32 = RATE;

    pub fn open(sound: Arc<MixSound>, start_s: f64) -> Self {
        let maps: Vec<_> = sound.inputs.iter().map(|i| &i.tempo_map).collect();
        let starts = sound.mix.starts(&maps);
        let ends: Vec<_> = starts
            .iter()
            .zip(&sound.mix.parts)
            .map(|(start, part)| start + part.length_beats)
            .collect();
        let end_s = sound
            .tempo_map
            .time_at(ends.iter().copied().fold(0.0, f64::max));
        let frame = (start_s.max(0.0) * f64::from(RATE)).round() as usize;
        Self {
            starts,
            ends,
            voices: Vec::new(),
            next: 0,
            block: frame / BLOCK,
            blocks: (end_s * f64::from(RATE) / BLOCK as f64).ceil() as usize,
            limiter: Limiter::new(),
            sinc: Sinc::new(),
            skip: frame % BLOCK,
            sound,
        }
    }

    pub fn duration_s(&self) -> f64 {
        (self.blocks * BLOCK) as f64 / f64::from(RATE)
    }

    /// Appends the next piece. `false` once there is nothing more to come.
    pub fn read(&mut self, out: &mut Vec<Frame>) -> Result<bool, AudioError> {
        let Some(block) = self.next()? else {
            return Ok(false);
        };
        out.extend_from_slice(&block[std::mem::take(&mut self.skip)..]);
        Ok(true)
    }

    fn next(&mut self) -> Result<Option<[Frame; BLOCK]>, AudioError> {
        while self.block < self.blocks + Limiter::AHEAD {
            let block = if self.block < self.blocks {
                self.mix()?
            } else {
                [[0.0; 2]; BLOCK]
            };
            self.block += 1;
            if let Some(done) = self.limiter.push(block) {
                return Ok(Some(done));
            }
        }
        Ok(None)
    }

    fn mix(&mut self) -> Result<[Frame; BLOCK], AudioError> {
        let MixSound {
            mix,
            inputs,
            tempo_map,
        } = &*self.sound;
        let (starts, ends) = (&self.starts, &self.ends);
        let beat_at = |block: usize| {
            let frame = (block * BLOCK) as f64;
            tempo_map.beat_at(frame / f64::from(RATE))
        };
        let (from, to) = (beat_at(self.block), beat_at(self.block + 1));
        while starts.get(self.next).is_some_and(|start| *start < to) {
            let part = self.next;
            self.next += 1;
            if ends[part] <= from {
                continue; // Over before the place where the playback began.
            }
            let input = &inputs[part];
            let beat = from - starts[part] + mix.parts[part].from_beat;
            let position = input.tempo_map.time_at(beat) * f64::from(RATE);
            self.voices.push(Voice::open(part, mix, input, position)?);
        }
        self.voices.retain(|voice| ends[voice.part] > from);
        let mut out = [[0.0; 2]; BLOCK];
        for voice in &mut self.voices {
            let part = voice.part;
            let has_stems = voice.stems.is_some();
            let state = |beat: f64| {
                let into = beat - starts[part];
                let source = into + mix.parts[part].from_beat;
                let frame = inputs[part].tempo_map.time_at(source) * f64::from(RATE);
                let inside = into >= -1e-9 && beat <= ends[part] + 1e-9;
                let silent = PartGain {
                    bass: 0.0,
                    rest: 0.0,
                };
                (
                    frame,
                    if inside {
                        mix.gain(part, into, has_stems)
                    } else {
                        silent
                    },
                )
            };
            voice.add(&self.sinc, state(from), state(to), &mut out)?;
        }
        Ok(out)
    }
}

/// A song while it is heard in the mix. Reads the file bit by bit.
struct Voice {
    part: usize,
    source: LayerSource,
    /// How the stems are mixed, if the song has any.
    stems: Option<(StemPlay, Mixer)>,
    chunk: Vec<Layers>,
    more: bool,
    samples: Vec<Frame>,
    /// Frame of the song at the start of `samples`.
    first: i64,
    bass: LowPass,
}

impl Voice {
    fn open(part: usize, mix: &Mix, input: &MixInput, position: f64) -> Result<Self, AudioError> {
        // Some sound before, for the filters to settle.
        let first = (position.floor() as i64 - 4096).max(0);
        let sound = Sound::Song {
            file: input.file.clone(),
            stems: input.stems.as_ref().map(|(files, _)| files.clone()),
        };
        let source = LayerSource::open(&sound, RATE, first as f64 / f64::from(RATE))?;
        let stems = input.stems.as_ref().filter(|_| source.has_stems());
        let stems = stems.map(|(_, play)| {
            let from = mix.parts[part].from_beat;
            let fades = mix.stem_fades(part).map(|fade| {
                let seconds = |(beat, gain)| (input.tempo_map.time_at(from + beat), gain);
                fade.into_iter().map(seconds).collect()
            });
            let play = play.clone().with_fades(fades);
            let mixer = Mixer::new(&play, RATE, first as u64);
            (play, mixer)
        });
        Ok(Self {
            part,
            source,
            stems,
            chunk: Vec::new(),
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
            self.chunk.clear();
            self.more = self.source.read(&mut self.chunk)?;
            let start = self.first as u64 + self.samples.len() as u64;
            let layers = (start..).zip(self.chunk.drain(..));
            match &mut self.stems {
                Some((play, mixer)) => self
                    .samples
                    .extend(layers.map(|(frame, layers)| mixer.run(play, frame, layers))),
                None => self.samples.extend(layers.map(|(_, layers)| layers[0])),
            }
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
    use core_model::{CurvePoint, Song, Stem, StemCurve, StemLevel, StemMix, StemParam};
    use std::f64::consts::TAU;

    use super::*;
    use crate::decode::Source;
    use crate::stems::StemWriter;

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
        let input = MixInput {
            file,
            tempo_map,
            stems: None,
        };
        (song, input)
    }

    fn render(songs: &[&(Song, MixInput)], bars: u32, dir: &Path) -> (Mix, TempoMap, Vec<Frame>) {
        let (list, inputs): (Vec<_>, Vec<_>) = songs.iter().map(|(s, i)| (s, i.clone())).unzip();
        let mix = Mix::of_whole_songs(&list, bars).unwrap();
        let maps: Vec<_> = inputs.iter().map(|i| &i.tempo_map).collect();
        let map = mix.tempo_map(&maps).unwrap();
        let file = dir.join("mix.wav");
        let sound = Arc::new(MixSound {
            mix: mix.clone(),
            inputs,
            tempo_map: map.clone(),
        });
        let length_s = render_mix(&sound, &file, |_| true).unwrap().unwrap();
        let mut source = Source::open(&file, RATE, 0.0).unwrap();
        let mut frames = Vec::new();
        while source.read(&mut frames).unwrap() {}
        assert!((frames.len() as f64 / f64::from(RATE) - length_s).abs() < 1e-6);
        // The same is heard live, from anywhere and at any sample rate.
        for start_s in [0.0, 12.34, length_s - 20.0] {
            let mut live = Vec::new();
            let mut source = Source::mix(&sound, RATE, start_s).unwrap();
            while live.len() < 200_000 && source.read(&mut live).unwrap() {}
            let first = (start_s * f64::from(RATE)).round() as usize;
            for (a, b) in live.iter().zip(&frames[first..]).skip(500) {
                assert!((a[0] - b[0]).abs() < 0.001, "{a:?} {b:?}");
            }
        }
        let mut live = Vec::new();
        let mut source = Source::mix(&sound, 48_000, 0.0).unwrap();
        while source.read(&mut live).unwrap() {}
        assert!((live.len() as f64 / 48_000.0 - length_s).abs() < 1e-3);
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
    fn stems_of_the_songs_are_mixed_as_in_the_song() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = song(dir.path(), "a.wav", 120.0, 0.6);
        // The drums are the whole song, and fade out from beat 20 to 24.
        let mut frames = Vec::new();
        let mut source = Source::open(&a.1.file, RATE, 0.0).unwrap();
        while source.read(&mut frames).unwrap() {}
        let silence = vec![Frame::default(); frames.len()];
        let files = StemFiles::in_folder(dir.path().join("stems"));
        let mut writer = StemWriter::create(&files, RATE).unwrap();
        writer.write([&frames, &silence, &silence]).unwrap();
        writer.finish().unwrap();
        let points = [(20.0, 1.0), (24.0, 0.0)];
        let curve = StemCurve {
            stem: Stem::Drums,
            param: StemParam::Volume,
            points: points
                .map(|(beat, value)| CurvePoint { beat, value })
                .to_vec(),
        };
        let play = StemPlay::new(StemMix::default(), &[curve], Some(&a.1.tempo_map));
        a.1.stems = Some((files, play));
        let b = song(dir.path(), "b.wav", 120.0, 0.6);
        let (_, map, mixed) = render(&[&a, &b], 4, dir.path());
        let loudest = |from: f64, to: f64| {
            // The pick-up of the first song is in bar 1 of the mix.
            let frame = |beat: f64| (map.time_at(beat) * f64::from(RATE)) as usize;
            let part = mixed[frame(from)..frame(to)].iter();
            part.fold(0.0f32, |max, f| max.max(f[0].abs()))
        };
        assert!(loudest(8.0, 23.5) > 0.5);
        assert!((0.2..0.4).contains(&loudest(25.5, 26.5)));
        assert!(loudest(28.1, 50.0) < 0.001);
        // The second song has kept its sound.
        assert!(loudest(90.0, 100.0) > 0.5);

        // Drums change over in the first quarter of a transition by stems.
        let mut inputs = [a.1.clone(), a.1.clone()];
        for input in &mut inputs {
            input.stems.as_mut().unwrap().1 = StemPlay::default();
        }
        // Different, to tell them apart.
        inputs[1].stems.as_mut().unwrap().1 = StemPlay::new(
            StemMix {
                drums: StemLevel {
                    mute: true,
                    ..StemLevel::default()
                },
                ..StemMix::default()
            },
            &[],
            None,
        );
        let mut mix = Mix::of_whole_songs(&[&a.0, &a.0], 4).unwrap();
        mix.parts[1].by_stems = true;
        let maps = [&a.1.tempo_map; 2];
        let map = mix.tempo_map(&maps).unwrap();
        let start = mix.starts(&maps)[1];
        let sound = Arc::new(MixSound {
            mix,
            inputs: inputs.into(),
            tempo_map: map.clone(),
        });
        let mut mixed = Vec::new();
        let mut source = Source::mix(&sound, RATE, 0.0).unwrap();
        while source.read(&mut mixed).unwrap() {}
        let loudest = |from: f64, to: f64| {
            let frame = |beat: f64| (map.time_at(beat) * f64::from(RATE)) as usize;
            let part = mixed[frame(from)..frame(to)].iter();
            part.fold(0.0f32, |max, f| max.max(f[0].abs()))
        };
        assert!(loudest(start - 4.0, start - 0.5) > 0.5);
        assert!((0.3..0.45).contains(&loudest(start + 1.5, start + 2.5)));
        assert!(loudest(start + 4.1, start + 16.0) < 0.001);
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
        let sound = Arc::new(MixSound {
            mix,
            inputs: vec![input],
            tempo_map: map,
        });
        let result = render_mix(&sound, &file, |_| false);
        assert_eq!(result, Ok(None));
        assert!(!file.exists());
    }
}
