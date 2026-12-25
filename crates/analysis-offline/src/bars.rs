use crate::onset::{BANDS, Onsets};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bars {
    /// Beats per bar.
    pub length: u8,
    /// Index of the first beat that is a "one".
    pub first: u8,
}

/// Guesses the bars: on the "one" the bass is strong, the sound changes, and new
/// parts begin.
pub fn find(onsets: &Onsets, beats: &[usize]) -> Bars {
    let near = |values: &[f32], t: usize| {
        let range = t.saturating_sub(3)..(t + 4).min(values.len());
        values[range].iter().fold(0.0f32, |a, b| a.max(*b))
    };
    let bass: Vec<f32> = beats.iter().map(|t| near(&onsets.low, *t)).collect();
    let colours: Vec<[f32; BANDS]> = beats
        .iter()
        .enumerate()
        .map(|(i, from)| {
            let to = beats.get(i + 1).copied().unwrap_or(onsets.spectrum.len());
            mean(&onsets.spectrum[*from..to.max(from + 1)])
        })
        .collect();
    // Compared over two beats, so that the alternation of bass and snare drum
    // does not count as change.
    let change: Vec<f32> = (0..beats.len())
        .map(|i| {
            if i < 2 || i + 1 >= beats.len() {
                return 0.0;
            }
            (0..BANDS)
                .map(|b| {
                    let after = colours[i][b] + colours[i + 1][b];
                    let before = colours[i - 1][b] + colours[i - 2][b];
                    (after - before).abs()
                })
                .sum()
        })
        .collect();
    let (bass, change) = (normal(&bass), normal(&change));
    let accent: Vec<f32> = bass.iter().zip(&change).map(|(b, c)| b + 1.5 * c).collect();

    let (four, three) = (strongest(&sums(&accent, 4)), strongest(&sums(&accent, 3)));
    // Nearly everything is in 4/4, so 3/4 has to be obvious.
    let length = if three > 1.5 * four && three > 3.0 {
        3
    } else {
        4
    };
    let first = first_one(&bass, &change, &normal(&breaks(&colours, length)), length);
    Bars {
        length: length as u8,
        first: first as u8,
    }
}

/// The place of the "one" in a bar of `length` beats.
///
/// The bass alone is often just as strong in the middle of the bar. What tells
/// the two apart is that new parts begin on a "one", mostly every eight bars.
fn first_one(bass: &[f32], change: &[f32], breaks: &[f32], length: usize) -> usize {
    let accent: Vec<f32> = bass.iter().zip(change).map(|(b, c)| b + 0.5 * c).collect();
    let phrases = sums(breaks, 8 * length);
    let scores: Vec<f32> = sums(&accent, length)
        .iter()
        .enumerate()
        .map(|(first, accent)| {
            let places = phrases.iter().skip(first).step_by(length);
            accent + 1.5 * strongest(places)
        })
        .collect();
    (0..length)
        .max_by(|a, b| scores[*a].total_cmp(&scores[*b]))
        .unwrap_or(0)
}

/// How much every beat looks like the start of a new part: the bar after it
/// differs from the bar before it, while each of the two is even in itself.
fn breaks(colours: &[[f32; BANDS]], length: usize) -> Vec<f32> {
    // The mean colour of a bar and how far its beats are from it.
    let bar = |beats: &[[f32; BANDS]]| {
        let middle = mean(beats);
        let spread: f32 = beats.iter().map(|beat| distance(beat, &middle)).sum();
        (middle, spread / beats.len() as f32)
    };
    (0..colours.len())
        .map(|i| {
            if i < length || i + length > colours.len() {
                return 0.0;
            }
            let (before, restless) = bar(&colours[i - length..i]);
            let (after, restless_after) = bar(&colours[i..i + length]);
            // The constant keeps silence and single held notes from winning.
            distance(&before, &after) / (restless + restless_after + 0.05)
        })
        .collect()
}

fn distance(a: &[f32; BANDS], b: &[f32; BANDS]) -> f32 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
}

/// Adds up every `length`-th value, once for every place to start from. More
/// places leave fewer values for each, whose average scatters more.
fn sums(values: &[f32], length: usize) -> Vec<f32> {
    (0..length)
        .map(|first| {
            let ones = values.iter().skip(first).step_by(length);
            let count = ones.len().max(1) as f32;
            ones.sum::<f32>() / count.sqrt()
        })
        .collect()
}

fn strongest<'a>(values: impl IntoIterator<Item = &'a f32>) -> f32 {
    values.into_iter().fold(f32::NEG_INFINITY, |a, b| a.max(*b))
}

fn mean(frames: &[[f32; BANDS]]) -> [f32; BANDS] {
    let mut sum = [0.0; BANDS];
    for frame in frames {
        for (s, v) in sum.iter_mut().zip(frame) {
            *s += v / frames.len() as f32;
        }
    }
    sum
}

/// Mean 0 and spread 1.
fn normal(values: &[f32]) -> Vec<f32> {
    let count = values.len().max(1) as f32;
    let mean = values.iter().sum::<f32>() / count;
    let spread = (values.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / count).sqrt();
    values
        .iter()
        .map(|v| (v - mean) / spread.max(1e-6))
        .collect()
}
