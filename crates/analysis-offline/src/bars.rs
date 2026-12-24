use crate::onset::{BANDS, Onsets};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bars {
    /// Beats per bar.
    pub length: u8,
    /// Index of the first beat that is a "one".
    pub first: u8,
}

/// Guesses the bars: on the "one" the bass is strongest and the sound changes
/// most, for example when a new part begins.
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

    let best = |length: usize| {
        (0..length)
            .map(|first| {
                let ones = accent.iter().skip(first).step_by(length);
                let count = ones.len().max(1) as f32;
                // Longer bars have fewer ones, whose average scatters more.
                (first, ones.sum::<f32>() / count.sqrt())
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((0, 0.0))
    };
    let (four, three) = (best(4), best(3));
    // Nearly everything is in 4/4, so 3/4 has to be obvious.
    let (length, first) = if three.1 > 1.5 * four.1 && three.1 > 3.0 {
        (3, three.0)
    } else {
        (4, four.0)
    };
    Bars {
        length,
        first: first as u8,
    }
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
