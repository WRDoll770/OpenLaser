//! Plays a song at another speed without changing its key.
//!
//! The song is taken apart into what sounds on (tones) and what is struck (hits).
//! The tones are put together anew from their spectra, turned so that every
//! frequency goes on where it was. That would smear the hits, which are therefore
//! cut into short pieces that are moved as they are. The method is the one of
//! Driedger, Müller and Ewert, "Improving Time-Scale Modification of Music Signals
//! Using Harmonic-Percussive Separation" (2014).
//!
//! Where the song is played at its own speed, exactly the original comes out.

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::decode::{AudioError, Frame};

type Bins = Vec<Complex<f32>>;

const ONE: Complex<f32> = Complex::new(1.0, 0.0);
const ZERO: Complex<f32> = Complex::new(0.0, 0.0);
/// Between two spectra, for taking apart as well as for putting together.
const HOP: usize = 512;

/// Appends some more of the song. `false` once there is nothing more to come.
pub(crate) type Read<'a> = dyn FnMut(&mut Vec<Frame>) -> Result<bool, AudioError> + 'a;
/// Which frame of the song is heard at a frame of the output. Never goes back.
pub(crate) type Course<'a> = dyn Fn(i64) -> f64 + 'a;

pub(crate) struct Stretcher {
    split: Split,
    tones: Tones,
    hits: Hits,
}

impl Stretcher {
    /// `start` is the first frame of the output. The song has to be read from
    /// [`Self::first_needed`] on.
    pub fn new(start: i64, course: &Course) -> Self {
        Self {
            split: Split::new(Self::first_needed(start, course)),
            tones: Tones::new(start),
            hits: Hits::new(start),
        }
    }

    /// First frame of the song that has to be known, or zero.
    pub fn first_needed(start: i64, course: &Course) -> i64 {
        let before = (Tones::SIZE / 2 + HOP) as i64;
        let first = nearest(course(start - before)) - before - Split::SETTLES as i64;
        // Taken apart at the same places, wherever it begins.
        (first - first.rem_euclid(HOP as i64)).max(0)
    }

    /// Fills the next part of the output.
    pub fn fill(
        &mut self,
        course: &Course,
        read: &mut Read,
        out: &mut [Frame],
    ) -> Result<(), AudioError> {
        let end = self.tones.out.start + out.len() as i64;
        while self.tones.next - (Tones::SIZE as i64 / 2) < end {
            let place = nearest(course(self.tones.next));
            self.split.read_to(place + Tones::SIZE as i64 / 2, read)?;
            self.tones.add(place, &self.split.tones);
        }
        while self.hits.next - (Hits::SIZE as i64 / 2) < end {
            // The right place for the end of the piece, where the next hit comes in.
            let half = Hits::SIZE as i64 / 2;
            let place = nearest(course(self.hits.next + half)) - half;
            let margin = Hits::LATE + Hits::SIZE as i64;
            self.split.read_to(place + margin, read)?;
            self.hits.add(place, &self.split.hits);
        }
        // Neither of them goes back.
        self.split.drop_before(self.tones.first_used());
        out.fill(Frame::default());
        self.tones.out.take(out);
        self.hits.out.take(out);
        Ok(())
    }
}

/// Rounds the same way everywhere, although computed places differ by a hair.
pub(crate) fn nearest(place: f64) -> i64 {
    ((place * 1024.0).round() / 1024.0).round() as i64
}

/// A stretch of sound with silence around it.
struct Stretch {
    start: i64,
    frames: Vec<Frame>,
}

impl Stretch {
    fn new(start: i64) -> Self {
        Self {
            start,
            frames: Vec::new(),
        }
    }

    fn at(&self, place: i64) -> Frame {
        let index = usize::try_from(place - self.start).ok();
        let frame = index.and_then(|i| self.frames.get(i));
        frame.copied().unwrap_or_default()
    }

    /// Adds to a place. What lies in front of the start is lost.
    fn add(&mut self, place: i64, frame: Frame) {
        let Ok(index) = usize::try_from(place - self.start) else {
            return;
        };
        if self.frames.len() <= index {
            self.frames.resize(index + 1, Frame::default());
        }
        for (sum, sample) in self.frames[index].iter_mut().zip(frame) {
            *sum += sample;
        }
    }

    /// Adds the beginning to `out` and removes it.
    fn take(&mut self, out: &mut [Frame]) {
        let count = out.len().min(self.frames.len());
        for (out, frame) in out.iter_mut().zip(self.frames.drain(..count)) {
            *out = [out[0] + frame[0], out[1] + frame[1]];
        }
        self.start += out.len() as i64;
    }

    fn drop_before(&mut self, place: i64) {
        // In large pieces, because the rest has to move up every time.
        let count = (place - self.start).clamp(0, self.frames.len() as i64);
        if count > 1 << 15 {
            self.frames.drain(..count as usize);
            self.start += count;
        }
    }
}

fn hann(size: usize) -> Vec<f32> {
    let turn = |i| 2.0 * PI * i as f32 / size as f32;
    (0..size).map(|i| 0.5 - 0.5 * turn(i).cos()).collect()
}

/// Spectra of windows of one size, and sound from them.
struct Fourier {
    window: Vec<f32>,
    forward: Arc<dyn RealToComplex<f32>>,
    backward: Arc<dyn ComplexToReal<f32>>,
    samples: Vec<f32>,
    scratch: Bins,
    /// Makes up for the windows, which are applied twice and overlap.
    scale: f32,
}

impl Fourier {
    fn new(size: usize) -> Self {
        let mut planner = RealFftPlanner::new();
        let forward = planner.plan_fft_forward(size);
        let backward = planner.plan_fft_inverse(size);
        let scratch = forward.get_scratch_len().max(backward.get_scratch_len());
        let window = hann(size);
        let squares: f32 = window.iter().map(|w| w * w).sum();
        Self {
            scale: HOP as f32 / squares / size as f32,
            window,
            samples: vec![0.0; size],
            scratch: vec![ZERO; scratch],
            forward,
            backward,
        }
    }

    fn silence(&self) -> [Bins; 2] {
        [(); 2].map(|()| vec![ZERO; self.window.len() / 2 + 1])
    }

    /// Of the window that begins at `start`.
    fn spectrum(&mut self, song: &Stretch, start: i64, out: &mut [Bins; 2]) {
        for (side, bins) in out.iter_mut().enumerate() {
            let windowed = self.samples.iter_mut().zip(&self.window);
            for ((sample, window), place) in windowed.zip(start..) {
                *sample = song.at(place)[side] * window;
            }
            self.forward
                .process_with_scratch(&mut self.samples, bins, &mut self.scratch)
                .expect("buffers have the right length");
        }
    }

    /// Adds the sound of a spectrum, which is used up by that.
    fn add_to(&mut self, out: &mut Stretch, start: i64, spectrum: &mut [Bins; 2]) {
        for (side, bins) in spectrum.iter_mut().enumerate() {
            let last = bins.len() - 1;
            // These two have no phase.
            bins[0].im = 0.0;
            bins[last].im = 0.0;
            self.backward
                .process_with_scratch(bins, &mut self.samples, &mut self.scratch)
                .expect("buffers have the right length");
            let windowed = self.samples.iter().zip(&self.window);
            for ((sample, window), place) in windowed.zip(start..) {
                let mut frame = Frame::default();
                frame[side] = sample * window * self.scale;
                out.add(place, frame);
            }
        }
    }
}

/// Takes the song apart. A tone lasts for some time at one frequency, a hit takes
/// many frequencies for a short time.
struct Split {
    fourier: Fourier,
    song: Stretch,
    more: bool,
    /// Start of the next window to be looked at.
    next: i64,
    /// The latest spectra, and how loud they are. The one in the middle is next.
    spectra: VecDeque<([Bins; 2], Vec<f32>)>,
    tones: Stretch,
    hits: Stretch,
    /// Everything before this is finished.
    done: i64,
}

impl Split {
    const SIZE: usize = 2048;
    /// How many spectra, and how many frequencies of one, are compared.
    const NEAR: usize = 17;
    /// It takes this many frames until everything is as if the song had been read
    /// from its beginning.
    const SETTLES: usize = Self::SIZE * 2 + Self::NEAR / 2 * HOP;

    fn new(start: i64) -> Self {
        let fourier = Fourier::new(Self::SIZE);
        let silence = (fourier.silence(), vec![0.0; Self::SIZE / 2 + 1]);
        let first = start - Self::SIZE as i64;
        Self {
            song: Stretch::new(start),
            more: true,
            next: first,
            spectra: vec![silence; Self::NEAR / 2].into(),
            tones: Stretch::new(first),
            hits: Stretch::new(first),
            done: first,
            fourier,
        }
    }

    fn read_to(&mut self, end: i64, read: &mut Read) -> Result<(), AudioError> {
        while self.done < end {
            let needed = self.next + Self::SIZE as i64;
            while self.more && self.song.start + (self.song.frames.len() as i64) < needed {
                self.more = read(&mut self.song.frames)?;
            }
            self.step();
        }
        Ok(())
    }

    fn step(&mut self) {
        // The oldest one is used again.
        let (mut bins, mut loud) = if self.spectra.len() == Self::NEAR {
            self.spectra.pop_front().unwrap_or_default()
        } else {
            (self.fourier.silence(), vec![0.0; Self::SIZE / 2 + 1])
        };
        self.fourier.spectrum(&self.song, self.next, &mut bins);
        for (i, loud) in loud.iter_mut().enumerate() {
            *loud = (bins[0][i].norm_sqr() + bins[1][i].norm_sqr()).sqrt();
        }
        self.spectra.push_back((bins, loud));
        let window = self.next;
        self.next += HOP as i64;
        if self.spectra.len() < Self::NEAR {
            return;
        }

        const HALF: usize = Split::NEAR / 2;
        let start = window - (HALF * HOP) as i64;
        let (bins, loud) = &self.spectra[HALF];
        let mut tones = bins.clone();
        for i in 0..loud.len() {
            let over_time = median(std::array::from_fn(|n| self.spectra[n].1[i]));
            let last = loud.len() - 1;
            let across = median(std::array::from_fn(|n| {
                loud[(i + n).saturating_sub(HALF).min(last)]
            }));
            let (tone, hit) = (over_time * over_time, across * across);
            let share = if tone + hit > 0.0 {
                tone / (tone + hit)
            } else {
                1.0
            };
            tones.iter_mut().for_each(|side| side[i] *= share);
        }
        self.fourier.add_to(&mut self.tones, start, &mut tones);
        // The next window begins here, so nothing more is added before it.
        for place in start..start + HOP as i64 {
            let (all, tone) = (self.song.at(place), self.tones.at(place));
            self.hits.add(place, [all[0] - tone[0], all[1] - tone[1]]);
        }
        self.done = start + HOP as i64;
        self.song.drop_before(self.done);
    }

    fn drop_before(&mut self, place: i64) {
        self.tones.drop_before(place);
        self.hits.drop_before(place);
    }
}

fn median(mut values: [f32; Split::NEAR]) -> f32 {
    *values
        .select_nth_unstable_by(Split::NEAR / 2, f32::total_cmp)
        .1
}

/// Puts the tones together at another speed.
struct Tones {
    fourier: Fourier,
    out: Stretch,
    /// Middle of the next window in the output, and of the last one in the song.
    next: i64,
    last: Option<i64>,
    /// Spectrum of the last window, and of the one that comes [`HOP`] before the
    /// present one in the song.
    before: [Bins; 2],
    back: [Bins; 2],
    /// By how much each frequency is turned against the song.
    turns: Bins,
}

impl Tones {
    const SIZE: usize = 4096;
    /// Back to the original by so much per window, in radians.
    const RETURN: f32 = 0.1;

    fn new(start: i64) -> Self {
        let fourier = Fourier::new(Self::SIZE);
        // Always at the same places of the output, the first one before the start.
        let first = start - Self::SIZE as i64 / 2;
        Self {
            out: Stretch::new(start),
            next: first - first.rem_euclid(HOP as i64),
            last: None,
            before: fourier.silence(),
            back: fourier.silence(),
            turns: vec![ONE; Self::SIZE / 2 + 1],
            fourier,
        }
    }

    fn first_used(&self) -> i64 {
        let margin = Self::SIZE as i64 / 2 + HOP as i64;
        self.last.map_or(i64::MIN, |last| last - margin)
    }

    fn add(&mut self, place: i64, song: &Stretch) {
        let (half, hop) = (Self::SIZE as i64 / 2, HOP as i64);
        let mut now = self.fourier.silence();
        self.fourier.spectrum(song, place - half, &mut now);
        if let Some(last) = self.last {
            let original = place - hop == last;
            if !original {
                let start = place - hop - half;
                self.fourier.spectrum(song, start, &mut self.back);
            }
            self.turn(&now, original);
        }
        let mut turned = now.clone();
        for side in &mut turned {
            for (bin, turn) in side.iter_mut().zip(&self.turns) {
                *bin *= turn;
            }
        }
        self.fourier
            .add_to(&mut self.out, self.next - half, &mut turned);
        self.before = now;
        self.last = Some(place);
        self.next += hop;
    }

    /// Both sides are turned alike, so that everything stays at its place between
    /// left and right. The same goes for a peak and all that belongs to it.
    fn turn(&mut self, now: &[Bins; 2], original: bool) {
        let loud: Vec<f32> = (0..self.turns.len())
            .map(|i| now[0][i].norm_sqr() + now[1][i].norm_sqr())
            .collect();
        let count = loud.len();
        let is_peak = |i: &usize| {
            let near = i.saturating_sub(2)..(i + 3).min(count);
            loud[*i] > 0.0 && near.into_iter().all(|n| n == *i || loud[n] < loud[*i])
        };
        let peaks: Vec<usize> = (0..count).filter(is_peak).collect();
        let mut turns = Vec::with_capacity(count);
        for (n, &peak) in peaks.iter().enumerate() {
            let old = self.turns[peak];
            let turn = if original {
                let away = old.arg();
                Complex::from_polar(1.0, away - away.clamp(-Self::RETURN, Self::RETURN))
            } else {
                // In the song it went on by the angle between `back` and `now`, in
                // the output it has to be the same after the last window.
                let gone = |side: usize| self.before[side][peak] * self.back[side][peak].conj();
                let turn = old * (gone(0) + gone(1));
                let length = turn.norm();
                if length > 1e-12 { turn / length } else { old }
            };
            // Up to the quietest place before the next peak.
            let end = peaks.get(n + 1).map_or(count, |&next| {
                let between = (peak..next).min_by(|a, b| loud[*a].total_cmp(&loud[*b]));
                between.unwrap_or(peak) + 1
            });
            turns.resize(end, turn);
        }
        // Without any peak there is silence.
        turns.resize(count, ONE);
        self.turns = turns;
    }
}

/// Moves the hits as they are.
struct Hits {
    window: Vec<f32>,
    out: Stretch,
    /// Middle of the next piece in the output, and of the last one in the song.
    next: i64,
    last: Option<i64>,
    /// How loud the hits were lately.
    level: f32,
    /// How far the song is behind its place, and for how many pieces it has been
    /// exactly that far.
    behind: (i64, u32),
}

impl Hits {
    const SIZE: usize = 256;
    /// At most so far beside its place, about 6 ms.
    const LATE: i64 = 256;
    /// What is quieter than this share of the last hit lies between two of them.
    const QUIET: f32 = 0.05;
    const FORGET: f32 = 0.98;
    /// At its own speed the song gets to its place after so many pieces at the
    /// latest, about a third of a second.
    const PATIENCE: u32 = 100;

    fn new(start: i64) -> Self {
        let first = start - Self::SIZE as i64 / 2;
        Self {
            window: hann(Self::SIZE),
            out: Stretch::new(start),
            next: first - first.rem_euclid(Self::SIZE as i64 / 2),
            last: None,
            level: 0.0,
            behind: (0, 0),
        }
    }

    /// Two copies of a hit beside each other would sound hollow. So the song goes
    /// on at its own speed during a hit, and what is missing is made up between two.
    fn add(&mut self, place: i64, song: &Stretch) {
        let half = Self::SIZE as i64 / 2;
        let loud = |middle: i64| {
            let frames = (middle - half..middle + half).map(|i| song.at(i));
            frames.map(|f| f[0] * f[0] + f[1] * f[1]).sum::<f32>()
        };
        let on = self.last.map_or(place, |last| last + half);
        let now = loud(on);
        self.level = now.max(self.level * Self::FORGET);
        let quiet = now.max(loud(place)) <= self.level * Self::QUIET;
        let behind = place - on;
        self.behind = match self.behind {
            (before, pieces) if before == behind => (before, pieces + 1),
            _ => (behind, 0),
        };
        let too_long = self.behind.1 > Self::PATIENCE;
        let middle = if quiet || too_long || behind.abs() > Self::LATE {
            place
        } else {
            on
        };
        for (window, i) in self.window.iter().zip(-half..) {
            let frame = song.at(middle + i).map(|sample| sample * window);
            self.out.add(self.next + i, frame);
        }
        self.last = Some(middle);
        self.next += half;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 44_100.0;

    /// A tone of 440 Hz, louder on the left, and a click every 10,000 frames.
    fn song() -> Vec<Frame> {
        let sample = |i: usize| {
            let tone = 0.3 * (2.0 * PI * 440.0 * i as f32 / RATE).sin();
            let into = (i % 10_000) as f32;
            let click = 0.6 * (into * 0.4).cos() * (-into / 60.0).exp();
            [tone + click, 0.5 * tone + click]
        };
        (0..200_000).map(sample).collect()
    }

    fn play(song: &[Frame], start: i64, count: usize, course: &Course) -> Vec<Frame> {
        let mut stretcher = Stretcher::new(start, course);
        let mut place = Stretcher::first_needed(start, course) as usize;
        let mut read = |out: &mut Vec<Frame>| {
            let end = (place + 1000).min(song.len());
            out.extend_from_slice(song.get(place..end).unwrap_or_default());
            place += 1000;
            Ok(end < song.len())
        };
        let mut out = vec![Frame::default(); count];
        for block in out.chunks_mut(64) {
            stretcher.fill(course, &mut read, block).unwrap();
        }
        out
    }

    /// How much of a frequency is in the sound.
    fn strength(sound: &[Frame], side: usize, hz: f32) -> f32 {
        let window = hann(sound.len());
        let sum: Complex<f32> = sound
            .iter()
            .zip(window)
            .enumerate()
            .map(|(i, (frame, window))| {
                let turn = -2.0 * PI * (hz * i as f32 / RATE).fract();
                Complex::from_polar(frame[side] * window, turn)
            })
            .sum();
        4.0 * sum.norm() / sound.len() as f32
    }

    #[test]
    fn key_and_place_stay_at_another_speed() {
        let song = song();
        for speed in [0.7, 0.94, 1.06, 1.4] {
            let out = play(&song, 0, 120_000, &|i| i as f64 * speed);
            // Neither the pitch of a record nor quieter, and still on the left.
            let part = &out[30_000..70_000];
            let left = strength(part, 0, 440.0);
            assert!((0.26..0.33).contains(&left), "{speed}: {left}");
            let right = strength(part, 1, 440.0);
            assert!((right / left - 0.5).abs() < 0.03, "{speed}: {right}");
            let record = strength(part, 0, 440.0 * speed as f32);
            assert!(record < 0.02, "{speed}: {record}");
            // Clicks are still short and come at the right time.
            for click in 1..8 {
                let at = (f64::from(click) * 10_000.0 / speed) as usize;
                if at + 2000 > out.len() {
                    break;
                }
                let loud = |f: &Frame| f[1].abs() > 0.35;
                let near = at - 1500..at + 1500;
                let first = near.clone().find(|i| loud(&out[*i]));
                let first = first.unwrap_or_else(|| panic!("{speed}: no click {click}"));
                let last = near.rev().find(|i| loud(&out[*i])).unwrap();
                assert!(first.abs_diff(at) < 60, "{speed}: {first} {at}");
                assert!(last - first < 200, "{speed}: {first} {last}");
            }
        }
    }

    #[test]
    fn original_comes_out_at_its_own_speed() {
        let song = song();
        let from = |shift: i64, out: &[Frame], range: std::ops::Range<usize>| {
            for i in range {
                let (a, b) = (out[i], song[(i as i64 + shift) as usize]);
                let same = (0..2).all(|side| (a[side] - b[side]).abs() < 1e-4);
                assert!(same, "{i}: {a:?} {b:?}");
            }
        };
        let out = play(&song, 0, 60_000, &|i| i as f64);
        from(0, &out, 0..60_000);
        let out = play(&song, 40_000, 20_000, &|i| i as f64 + 20_000.0);
        from(60_000, &out, 0..20_000);
        // Also some time after it was played faster.
        let course = |i: i64| i as f64 + 0.1 * (i as f64).min(30_000.0);
        let out = play(&song, 0, 100_000, &course);
        from(3000, &out, 60_000..100_000);
        // Behind the end there is silence.
        let out = play(&song, 190_000, 30_000, &|i| i as f64);
        assert!(out[15_000..].iter().all(|f| f[0].abs() < 1e-4));
    }
}
