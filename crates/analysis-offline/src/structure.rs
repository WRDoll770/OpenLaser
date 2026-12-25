//! How a song is built: where it has got going, where it begins to run out, and
//! its key. From that follows how two songs are best played into each other.

use core_model::TempoMap;
use realfft::RealFftPlanner;

use crate::RATE;

/// Samples per value of a [`Profile`].
const STEP: usize = RATE as usize / 20;
/// Bass is what lies below.
const BASS_HZ: f32 = 150.0;
const WINDOW: usize = 8192;
/// Parts of songs nearly always last a multiple of this.
const PHRASE: u32 = 4;

/// What has to be known about the sound of a song. Independent of the tempo map,
/// which may still be corrected.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    /// Power of the bass and of everything above it over time.
    power: Vec<[f32; 2]>,
    pub key: Option<Key>,
}

/// Musical key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    /// Semitones above C.
    pub tonic: u8,
    pub minor: bool,
}

/// Lengths in bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Structure {
    pub bars: u32,
    /// Until everything plays for the first time.
    pub intro: u32,
    /// After everything has played for the last time.
    pub outro: u32,
}

/// Where one song goes over into the next, in beats. Places count from the first
/// bar line of each song.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transition {
    /// Up to where the first song is played. Always a bar line.
    pub to: f64,
    /// What is left out of the second song. Always a bar line.
    pub from: f64,
    pub overlap: f64,
}

impl Profile {
    /// `samples`: the whole song in mono at [`RATE`].
    pub fn new(samples: &[f32]) -> Self {
        // Two simple low-passes in a row.
        let share = 1.0 - (-std::f32::consts::TAU * BASS_HZ / RATE as f32).exp();
        let (mut first, mut bass) = (0.0f32, 0.0f32);
        let power = samples.chunks(STEP).map(|chunk| {
            let mut sum = [0.0f32; 2];
            for sample in chunk {
                first += share * (sample - first);
                bass += share * (first - bass);
                sum[0] += bass * bass;
                sum[1] += (sample - bass).powi(2);
            }
            sum.map(|s| s / chunk.len() as f32)
        });
        Self {
            power: power.collect(),
            key: key(samples),
        }
    }

    /// Average loudness of the bass and of the rest, and then of both what is there
    /// between the beats too. Drums alone leave nothing there.
    fn loudness(&self, from_s: f64, to_s: f64) -> [f32; 4] {
        let index = |s: f64| (s.max(0.0) * f64::from(RATE) / STEP as f64).round() as usize;
        let to = index(to_s).min(self.power.len());
        let part = &self.power[index(from_s).min(to)..to];
        let of = |band: usize| {
            let mut all: Vec<_> = part.iter().map(|p| p[band]).collect();
            all.sort_by(f32::total_cmp);
            let mean = all.iter().sum::<f32>() / all.len().max(1) as f32;
            let lasting = all.get(all.len() * 3 / 10).copied().unwrap_or(0.0);
            (mean.sqrt(), lasting.sqrt())
        };
        let (bass, rest) = (of(0), of(1));
        [bass.0, rest.0, bass.1, rest.1]
    }

    /// `bars`: number of whole bars from the first bar line on. A bar that a new
    /// "one" cuts short counts as well.
    pub fn structure(&self, map: &TempoMap, bars: u32) -> Structure {
        let line = |bar: u32| map.time_at(map.bar_line(bar));
        let loudness: Vec<_> = (0..bars)
            .map(|bar| self.loudness(line(bar), line(bar + 1)))
            .collect();
        // As loud as in the loud parts, but not as in single loud bars.
        let usual = [0, 1, 2, 3].map(|i| {
            let mut all: Vec<_> = loudness.iter().map(|l| l[i]).collect();
            all.sort_by(f32::total_cmp);
            all.get(all.len() * 4 / 5).copied().unwrap_or(0.0)
        });
        let full: Vec<bool> = loudness
            .iter()
            .map(|l| {
                [0, 1].into_iter().all(|band| {
                    // Some music consists of drums only. The bar is far below usual
                    // only without bass or chords: a part with shorter notes or a kick
                    // less still plays in full.
                    let lasts = usual[band + 2] > 0.1 * usual[band];
                    l[band] >= 0.6 * usual[band] && (!lasts || l[band + 2] >= 0.3 * usual[band + 2])
                })
            })
            .collect();
        // Single bars are fills.
        let lasting = |i: &usize| full[*i..].iter().take(4).all(|f| *f);
        let ends = full.len().saturating_sub(3);
        let first = (0..ends).find(lasting);
        let last = (0..ends).rfind(lasting).map(|i| i + 4);
        // A section may begin with a new phrase or go on within the old one.
        let begins = map.meters().iter().filter_map(|m| map.bar_at(m.beat));
        let begins: Vec<_> = begins.map(|at| at.bar).collect();
        let on_phrase = |bar: usize| {
            let bar = bar as u32;
            let next = begins.partition_point(|begin| *begin <= bar);
            let mut begun = begins[..next].iter();
            if begun
                .clone()
                .any(|begin| (bar - begin).is_multiple_of(PHRASE))
            {
                return bar;
            }
            let begin = begun.next_back().copied().unwrap_or(0);
            let near = begin + (bar - begin + PHRASE / 2) / PHRASE * PHRASE;
            let near = match begins.get(next) {
                Some(end) if end.abs_diff(bar) < near.abs_diff(bar) => *end,
                Some(end) => near.min(*end),
                None => near,
            };
            if near.abs_diff(bar) <= 1 {
                near.min(bars)
            } else {
                bar
            }
        };
        Structure {
            bars,
            intro: first.map_or(0, on_phrase),
            outro: bars - last.map_or(bars, on_phrase),
        }
    }
}

impl Transition {
    /// The second song has got going exactly when the first one is over.
    /// `in_key`: both can be heard together for long.
    ///
    /// At most a quarter of each song is left out. If the intro or outro is longer,
    /// a part of it is heard alone.
    ///
    /// The transition begins and ends on bar lines of both songs. If their bars do
    /// not allow that, it at least does so with the song that begins or ends there.
    pub fn between(
        (first, first_map): (&Structure, &TempoMap),
        (second, second_map): (&Structure, &TempoMap),
        in_key: bool,
    ) -> Self {
        let longest = if in_key { 32 } else { 8 };
        let wanted = match (first.outro, second.intro) {
            (0..PHRASE, 0..PHRASE) => PHRASE,
            // One of them is thin enough to lie under the other for a while.
            (0..PHRASE, thin) | (thin, 0..PHRASE) => thin.min(16),
            (outro, intro) => outro.min(intro),
        };
        // Neither song may be playing into the next transition as well.
        let most = (first.bars / 3).min(second.bars / 3).min(longest);
        let most = wanted.min(most);
        // Whole phrases are put back, so that the parts of both songs still meet.
        let left_out = |thin: u32, overlap: u32, bars: u32| {
            let wanted = thin.saturating_sub(overlap);
            let excess = wanted.saturating_sub(bars / 4);
            wanted.saturating_sub(excess.next_multiple_of(PHRASE))
        };
        let place = |map: &TempoMap, bar: u32| map.bar_line(bar) - map.meters()[0].beat;
        let of_bars = |overlap: u32| {
            let to = first.bars - left_out(first.outro, overlap, first.bars);
            let from = left_out(second.intro, overlap, second.bars);
            let begin = place(second_map, from);
            Self {
                to: place(first_map, to),
                from: begin,
                overlap: place(second_map, from + overlap) - begin,
            }
        };
        // Where the second song comes in, a bar of the first one begins as well.
        let fits = |overlap: &u32| {
            let transition = of_bars(*overlap);
            let beat = first_map.meters()[0].beat + transition.to - transition.overlap;
            (first_map.next_bar_line(beat) - beat).abs() < 1e-6
        };
        let usual = |most: u32| most.checked_ilog2().map_or(0, |i| 1 << i);
        let changes = first_map.meters().len() + second_map.meters().len() > 2;
        let longest = (1..=most).rev().find(|bars| changes && fits(bars));
        let overlap = match longest {
            Some(bars) if fits(&usual(bars)) => usual(bars),
            Some(bars) => bars,
            None => usual(most),
        };
        of_bars(overlap)
    }
}

impl Key {
    /// Place on the circle of fifths, as DJs write it: 8A is A minor, 8B C major.
    pub fn camelot(self) -> (u8, char) {
        let major = if self.minor {
            (self.tonic + 3) % 12
        } else {
            self.tonic
        };
        let number = (major * 7 + 7) % 12 + 1;
        (number, if self.minor { 'A' } else { 'B' })
    }

    /// Whether both sound good together: the same or neighbours on the circle.
    pub fn fits(self, other: Self) -> bool {
        let ((a, mode), (b, other_mode)) = (self.camelot(), other.camelot());
        let apart = a.abs_diff(b).min(12 - a.abs_diff(b));
        apart == 0 || (apart == 1 && mode == other_mode)
    }
}

/// `None` without anything that plays notes. Drums ring at some pitch as well, but
/// only for a moment and not in tune with each other.
fn key(samples: &[f32]) -> Option<Key> {
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(WINDOW);
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let hz = |bin: usize| bin as f32 * RATE as f32 / WINDOW as f32;
    // Below that a bin is wider than a semitone.
    let bins = (1..WINDOW / 2).filter(|bin| (100.0..2000.0).contains(&hz(*bin)));
    let bins: Vec<_> = bins
        .map(|bin| {
            let semitone = 12.0 * (hz(bin) / 261.626).log2();
            (bin, semitone.round().rem_euclid(12.0) as usize % 12)
        })
        .collect();
    let mut chroma = [0.0f32; 12];
    // Loudness of the tones and of everything.
    let (mut tones, mut total) = (0.0f32, 0.0f32);
    // How far the tones are from a semitone, as directions on a circle. They point
    // the same way if the tones are in tune, whatever A is tuned to.
    let (mut tuning, mut parts) = ([0.0f32; 2], 0);
    for part in samples.as_chunks::<WINDOW>().0 {
        for (i, (x, sample)) in input.iter_mut().zip(part).enumerate() {
            let turn = std::f32::consts::TAU * i as f32 / WINDOW as f32;
            *x = sample * (0.5 - 0.5 * turn.cos());
        }
        // Lengths always match, so this cannot fail.
        let _ = fft.process_with_scratch(&mut input, &mut output, &mut scratch);
        let mut here = [0.0f32; 12];
        let mut direction = [0.0f32; 2];
        for (bin, note) in &bins {
            let level = |bin: usize| output[bin].norm();
            let value = level(*bin);
            total += value;
            // Tones are peaks, drums are not.
            if value > level(bin - 1) && value >= level(bin + 1) {
                let around = level(bin - 2) + level(bin + 2);
                let tone = (value - around).max(0.0);
                here[*note] += tone;
                let place = *bin as f32 + between(level(bin - 1), value, level(bin + 1));
                let hz = place * RATE as f32 / WINDOW as f32;
                let turn = std::f32::consts::TAU * 12.0 * hz.log2();
                direction[0] += tone * turn.cos();
                direction[1] += tone * turn.sin();
            }
        }
        // Loud passages do not decide alone.
        let sum: f32 = here.iter().sum();
        tones += sum;
        if sum > 1.0 {
            for (all, here) in tuning.iter_mut().zip(direction) {
                *all += here / sum;
            }
            parts += 1;
            for (all, here) in chroma.iter_mut().zip(here) {
                *all += here / sum.sqrt();
            }
        }
    }
    let in_tune = tuning[0].hypot(tuning[1]) / parts.max(1) as f32;
    let share = tones / total.max(1e-6);
    // Distorted guitars are hardly in tune but full of tones. Short notes under loud
    // drums are few but in tune. Of 88 recordings of drums those that seem to be in a
    // key stay below 0.45, 27 of 28 songs lie above 0.5.
    if in_tune + 10.0 * share < 0.47 {
        return None;
    }
    best_key(&chroma)
}

/// How far the top of a peak lies from its middle bin, from -0.5 to 0.5.
fn between(before: f32, top: f32, after: f32) -> f32 {
    let [before, top, after] = [before, top, after].map(|v| v.max(1e-9).ln());
    let bend = (2.0 * top - before - after).max(1e-9);
    (0.5 * (after - before) / bend).clamp(-0.5, 0.5)
}

/// How well the notes fit each key, after Krumhansl and Kessler.
fn best_key(chroma: &[f32; 12]) -> Option<Key> {
    const MAJOR: [f32; 12] = [
        6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
    ];
    const MINOR: [f32; 12] = [
        6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
    ];
    let centred = |values: &[f32; 12]| {
        let mean = values.iter().sum::<f32>() / 12.0;
        let values = values.map(|v| v - mean);
        let length = values.iter().map(|v| v * v).sum::<f32>().sqrt();
        (length > 1e-6).then(|| values.map(|v| v / length))
    };
    let notes = centred(chroma)?;
    let keys = [(false, MAJOR), (true, MINOR)];
    let all = keys.iter().flat_map(|(minor, profile)| {
        let profile = centred(profile).unwrap_or_default();
        (0..12u8).map(move |tonic| {
            let at = |i: usize| notes[(i + usize::from(tonic)) % 12];
            let fit: f32 = (0..12).map(|i| profile[i] * at(i)).sum();
            let minor = *minor;
            (Key { tonic, minor }, fit)
        })
    });
    let best = all.max_by(|a, b| a.1.total_cmp(&b.1))?;
    (best.1 > 0.4).then_some(best.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 120 bpm, 2 s per bar. Each part: bars, loudness of kick and chords.
    fn song(parts: &[(usize, f32, f32)], chords: &[[f32; 3]]) -> Vec<f32> {
        let mut samples = Vec::new();
        let mut bar = 0;
        for (bars, kick, chord) in parts {
            for _ in 0..*bars {
                let notes = chords[bar % chords.len()];
                for i in 0..RATE as usize * 2 {
                    let t = i as f32 / RATE as f32;
                    let into = t % 0.5;
                    let wave = |hz: f32, t: f32| (std::f32::consts::TAU * hz * t).sin();
                    let tones: f32 = notes.iter().map(|hz| wave(*hz, t)).sum();
                    samples
                        .push(kick * wave(50.0, into) * (-8.0 * into).exp() + chord * tones / 3.0);
                }
                bar += 1;
            }
        }
        samples
    }

    const A_MINOR: [f32; 3] = [220.0, 261.63, 329.63];
    const F: [f32; 3] = [174.61, 220.0, 261.63];
    const G: [f32; 3] = [196.0, 246.94, 293.66];
    const C: [f32; 3] = [261.63, 329.63, 392.0];
    const E: [f32; 3] = [164.81, 207.65, 246.94];

    #[test]
    fn intro_and_outro_are_found() {
        let parts = [
            (16, 0.8, 0.05),
            (17, 0.8, 0.4),
            // A break in the middle is neither.
            (8, 0.0, 0.4),
            (15, 0.8, 0.4),
            (8, 0.8, 0.02),
        ];
        let profile = Profile::new(&song(&parts, &[A_MINOR]));
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let found = profile.structure(&map, 64);
        let expected = Structure {
            bars: 64,
            intro: 16,
            outro: 8,
        };
        assert_eq!(found, expected);
        // Drums as loud as everything together are an intro as well.
        let loud = [(8, 1.0, 0.0), (24, 0.8, 0.3)];
        let found = Profile::new(&song(&loud, &[A_MINOR])).structure(&map, 32);
        assert_eq!((found.intro, found.outro), (8, 0));
        // The same all the time, and nothing at all.
        for level in [0.4, 0.0] {
            let same = Profile::new(&song(&[(12, level, level)], &[C]));
            let found = same.structure(&map, 12);
            assert_eq!((found.intro, found.outro), (0, 0));
        }
    }

    #[test]
    fn second_song_gets_going_when_the_first_is_over() {
        let song = |bars, intro, outro| Structure { bars, intro, outro };
        let between = |a, b, in_key| {
            let map = TempoMap::constant(120.0, 0.0).unwrap();
            let t = Transition::between((&a, &map), (&b, &map), in_key);
            let bars = |beats: f64| (beats / 4.0) as u32;
            (bars(t.to), bars(t.from), bars(t.overlap))
        };
        let (long, short) = (song(128, 32, 32), song(96, 16, 8));
        assert_eq!(between(long, long, true), (128, 0, 32));
        assert_eq!(between(long, short, true), (112, 0, 16));
        assert_eq!(between(short, long, true), (96, 24, 8));
        assert_eq!(between(long, long, false), (104, 24, 8), "short if off key");
        let hard = song(80, 0, 0);
        assert_eq!(between(hard, hard, true), (80, 0, 4));
        assert_eq!(between(long, hard, true), (112, 0, 16));
        assert_eq!(between(hard, long, true), (80, 16, 16));
        assert_eq!(between(song(1, 0, 0), hard, true), (1, 0, 0));
    }

    #[test]
    fn at_most_a_quarter_of_a_song_is_left_out() {
        let song = |bars, intro, outro| Structure { bars, intro, outro };
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        // Two of them are songs that lost about half of their length.
        let songs = [
            song(120, 58, 0),
            song(87, 44, 3),
            song(132, 28, 54),
            song(64, 64, 0),
            song(3, 3, 0),
            song(96, 0, 0),
        ];
        for a in &songs {
            for b in &songs {
                for in_key in [true, false] {
                    let t = Transition::between((a, &map), (b, &map), in_key);
                    let cut = f64::from(a.bars) - t.to / 4.0;
                    assert!(
                        (0.0..=f64::from(a.bars) / 4.0).contains(&cut),
                        "{a:?} {t:?}"
                    );
                    assert!((0.0..=f64::from(b.bars) / 4.0).contains(&(t.from / 4.0)));
                    assert!(on_bars(&t, &map, &map));
                }
            }
        }
        // Without the limit 50 bars would be left out.
        let t = Transition::between((&songs[5], &map), (&songs[0], &map), false);
        assert_eq!((t.from / 4.0, t.overlap / 4.0), (30.0, 8.0));
    }

    #[test]
    fn shorter_bass_notes_are_no_outro() {
        // Every other bar the bass is muted early, up to the very end.
        let mut samples = song(&[(8, 0.8, 0.0), (56, 0.8, 0.4)], &[A_MINOR]);
        for (i, sample) in samples.iter_mut().enumerate().skip(16 * RATE as usize) {
            let t = i as f32 / RATE as f32;
            let short = t > 64.0 && t % 4.0 < 2.0;
            let level = if short && t % 0.5 > 0.2 { 0.1 } else { 0.3 };
            *sample += level * (std::f32::consts::TAU * 60.0 * t).sin();
        }
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let found = Profile::new(&samples).structure(&map, 64);
        assert_eq!((found.intro, found.outro), (8, 0));
    }

    /// Whether all four ends of a transition are bar lines.
    fn on_bars(t: &Transition, first: &TempoMap, second: &TempoMap) -> bool {
        let is_line = |map: &TempoMap, place: f64| {
            let beat = map.meters()[0].beat + place;
            (map.next_bar_line(beat) - beat).abs() < 1e-6
        };
        is_line(first, t.to)
            && is_line(first, t.to - t.overlap)
            && is_line(second, t.from)
            && is_line(second, t.from + t.overlap)
    }

    #[test]
    fn intro_and_outro_are_counted_in_the_bars_of_each_section() {
        // Two beats are missing at 16 s, in bar 9. The song gets going at 31 s, where
        // bar 17 begins, and runs out at 95 s.
        let mut samples = song(&[(16, 0.8, 0.05), (32, 0.8, 0.4), (8, 0.8, 0.02)], &[C]);
        samples.drain(16 * RATE as usize..17 * RATE as usize);
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let map = map.with_new_one(17.0).unwrap();
        let bars = map.bar_at(map.beat_at(111.0)).unwrap().bar;
        let found = Profile::new(&samples).structure(&map, bars);
        assert_eq!((found.bars, found.intro, found.outro), (56, 16, 8));
        assert_eq!(map.time_at(map.bar_line(found.intro)), 31.0);
        assert_eq!(map.time_at(map.bar_line(bars - found.outro)), 95.0);
    }

    #[test]
    fn transitions_begin_and_end_on_bar_lines_of_every_section() {
        let song = |bars, intro, outro| Structure { bars, intro, outro };
        let same = TempoMap::constant(120.0, 0.0).unwrap();
        // A new one two beats into bar 7, and one in bar 57.
        let early = same.with_new_one(13.0).unwrap();
        let late = same.with_new_one(113.0).unwrap();
        let (long, thin) = (song(65, 0, 16), song(65, 16, 0));
        let between = |a: &TempoMap, b: &TempoMap| {
            let t = Transition::between((&long, a), (&thin, b), true);
            assert!(on_bars(&t, a, b), "{t:?}");
            (t.to, t.from, t.overlap)
        };
        assert_eq!(between(&same, &same), (260.0, 0.0, 64.0));
        // The second song comes in at the outro. Seven bars later lies the cut, behind
        // which the bars of both would no longer meet.
        let (to, _, overlap) = between(&late, &same);
        assert_eq!((to - overlap, overlap), (196.0, 16.0));
        // What is cut lies in the intro of the second song.
        assert_eq!(between(&same, &early).2, 32.0);

        // Bars of three beats at the end of the first song or of the second one.
        let waltz = same.with_new_one(64.0).unwrap();
        let waltz = waltz.with_section(1, |s| s.with_bars_of(3)).unwrap();
        let (_, _, overlap) = between(&waltz, &same);
        assert_eq!(overlap % 12.0, 0.0);
        assert!(overlap > 24.0);
        between(&same, &waltz);
        between(&waltz, &waltz);
    }

    #[test]
    fn songs_that_never_change_their_bars_get_the_usual_transitions() {
        let map = |beats| {
            let map = TempoMap::constant(120.0, 0.0).unwrap();
            map.with_bars_of(beats).unwrap()
        };
        for (first, second) in [(4, 4), (4, 3), (3, 4), (3, 3), (5, 4)] {
            for (outro, intro) in [(0, 0), (9, 0), (0, 5), (32, 16), (2, 8)] {
                let a = Structure {
                    bars: 96,
                    intro: 0,
                    outro,
                };
                let b = Structure {
                    bars: 96,
                    intro,
                    outro: 0,
                };
                let (first_map, second_map) = (map(first), map(second));
                let t = Transition::between((&a, &first_map), (&b, &second_map), true);
                let bars = t.overlap / f64::from(second);
                assert!([4.0, 8.0, 16.0].contains(&bars), "{bars}");
                let to = if f64::from(outro) >= bars {
                    f64::from(96 - outro) + bars
                } else {
                    96.0
                };
                assert_eq!(t.to, to * f64::from(first));
                let from = (f64::from(intro) - bars).max(0.0);
                assert_eq!(t.from, from * f64::from(second));
            }
        }
    }

    #[test]
    fn key_is_recognised() {
        let key = |chords: &[[f32; 3]]| Profile::new(&song(&[(8, 0.5, 0.4)], chords)).key;
        let a_minor = key(&[A_MINOR, F, E, A_MINOR]).unwrap();
        assert_eq!(a_minor.camelot(), (8, 'A'));
        let c_major = key(&[C, F, G, C]).unwrap();
        assert_eq!(c_major.camelot(), (8, 'B'));
        assert!(a_minor.fits(c_major));
        let up = |tonic| Key { tonic, minor: true };
        assert_eq!(up(4).camelot(), (9, 'A'));
        assert!(a_minor.fits(up(4)) && !a_minor.fits(up(10)));
        // 12 and 1 are neighbours.
        assert!(up(1).fits(up(8)));
        assert_eq!(key(&[[0.0; 3]]), None);
    }

    #[test]
    fn drums_alone_have_no_key() {
        // Bass drum, snare drum and two toms: noise with a ring at some pitch.
        let drums = [(0.0, 65.0), (0.5, 196.0), (1.0, 135.0), (1.5, 105.0)];
        let mut seed = 1u32;
        let samples: Vec<f32> = (0..RATE as usize * 60)
            .map(|i| {
                let t = i as f32 / RATE as f32 % 2.0;
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 16) as f32 / 32_768.0 - 1.0;
                let hits = drums.iter().filter(|(at, _)| t >= *at).map(|(at, hz)| {
                    let into = t - at;
                    let ring = (std::f32::consts::TAU * hz * into).sin();
                    0.4 * ring * (-15.0 * into).exp() + 0.4 * noise * (-12.0 * into).exp()
                });
                hits.sum()
            })
            .collect();
        assert_eq!(Profile::new(&samples).key, None);
    }
}
