use crate::RATE;
use crate::onset::{HOP, seconds};

/// How strictly beats keep to the tempo. If this is too low, they slide over to the
/// notes halfway between them wherever those are louder for a few bars.
const TIGHTNESS: f64 = 1000.0;

/// A beat with its exact position.
#[derive(Debug, Clone, Copy)]
pub struct Beat {
    pub time_s: f64,
    /// How clearly something starts here, from 0.
    pub weight: f64,
}

/// Picks the beats that hit the most onsets while keeping to the tempo
/// (dynamic programming after Ellis, 2007).
pub fn track(strength: &[f32], periods: &[f64]) -> Vec<usize> {
    let mut score: Vec<f64> = Vec::with_capacity(strength.len());
    let mut previous: Vec<Option<usize>> = Vec::with_capacity(strength.len());
    for (t, (s, period)) in strength.iter().zip(periods).enumerate() {
        let from = t.saturating_sub((2.0 * period) as usize);
        let to = t.saturating_sub((period / 2.0) as usize);
        let best = (from..to)
            .map(|at| {
                let off = ((t - at) as f64 / period).ln();
                (at, score[at] - TIGHTNESS * off * off)
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            // Beats may begin anywhere, so silence at the start costs nothing.
            .filter(|(_, value)| *value > 0.0);
        score.push(f64::from(*s) + best.map_or(0.0, |(_, value)| value));
        previous.push(best.map(|(at, _)| at));
    }
    let tail = periods.last().map_or(0, |p| (2.0 * p) as usize);
    let mut at = (strength.len().saturating_sub(tail)..strength.len())
        .max_by(|a, b| score[*a].total_cmp(&score[*b]));
    let mut beats = Vec::new();
    while let Some(t) = at {
        beats.push(t);
        at = previous[t];
    }
    beats.reverse();
    trim(strength, &beats)
}

/// Leaves out beats before the music starts and after it ends, which are only
/// guesses.
pub fn trim(strength: &[f32], beats: &[usize]) -> Vec<usize> {
    let real = |t: &usize| {
        let near = t.saturating_sub(3)..(t + 4).min(strength.len());
        strength[near].iter().any(|s| *s > 0.5)
    };
    let first = beats.iter().position(real).unwrap_or(0);
    let last = beats.iter().rposition(real).map_or(0, |i| i + 1);
    beats[first.min(last)..last].to_vec()
}

/// Whether the beats hit clearly more than chance would.
pub fn is_convincing(strength: &[f32], beats: &[usize]) -> bool {
    beats.len() >= 8 && ratio(strength, beats) > 2.6
}

/// How much more starts on the beats than at any other moment. About 2 for noise,
/// 5 and more for dance music.
pub fn ratio(strength: &[f32], beats: &[usize]) -> f32 {
    let hit = |t: &usize| {
        let near = t.saturating_sub(2)..(t + 3).min(strength.len());
        strength[near].iter().fold(0.0f32, |a, b| a.max(*b))
    };
    let on = beats.iter().map(hit).sum::<f32>() / beats.len() as f32;
    let span = beats[0]..beats[beats.len() - 1];
    let everywhere: Vec<usize> = span.step_by(5).collect();
    let anywhere = everywhere.iter().map(hit).sum::<f32>() / everywhere.len() as f32;
    on / anywhere.max(1e-6)
}

/// Moves each beat onto the attack next to it. Compares the loudness just after
/// and just before every millisecond, which has no delay of its own.
pub fn refine(samples: &[f32], beats: &[usize]) -> Vec<Beat> {
    const REACH_S: f64 = 0.035;
    let millisecond = RATE as usize / 1000;
    let side = 10 * millisecond;
    let mut squares = Vec::with_capacity(samples.len() + 1);
    let mut sum = 0.0f64;
    squares.push(sum);
    for s in samples {
        sum += f64::from(s * s);
        squares.push(sum);
    }
    let energy = |from: usize, to: usize| {
        let (from, to) = (from.min(samples.len()), to.min(samples.len()));
        (squares[to] - squares[from]) / side as f64
    };
    let quiet = 1e-4 * sum / samples.len() as f64 + 1e-9;
    beats
        .iter()
        .map(|frame| {
            let centre = frame * HOP;
            let reach = (REACH_S * f64::from(RATE)) as usize;
            let (at, rise) = (centre.saturating_sub(reach)..=centre + reach)
                .step_by(millisecond / 4)
                .map(|at| {
                    let after = energy(at, at + side) + quiet;
                    let before = energy(at.saturating_sub(side), at) + quiet;
                    (at, (after / before).ln())
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap_or((centre, 0.0));
            // Without a clear attack the coarse position has to do.
            let clear = rise.clamp(0.0, 4.0) / 4.0;
            if clear > 0.15 {
                Beat {
                    time_s: at as f64 / f64::from(RATE),
                    weight: clear,
                }
            } else {
                Beat {
                    time_s: seconds(*frame as f64),
                    weight: 0.02,
                }
            }
        })
        .collect()
}
