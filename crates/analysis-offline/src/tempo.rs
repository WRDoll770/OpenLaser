use crate::onset::{Onsets, frames};

const SLOWEST_BPM: f64 = 55.0;
const FASTEST_BPM: f64 = 215.0;
/// Tempos tried, 1 % apart.
const STEP: f64 = 1.01;
const WINDOW_S: f64 = 10.0;
const HOP_S: f64 = 1.0;

/// Frames per beat, for every frame.
pub fn periods(onsets: &Onsets) -> Vec<f64> {
    let strength = &onsets.strength;
    let count = ((FASTEST_BPM / SLOWEST_BPM).ln() / STEP.ln()) as usize + 1;
    let bpms: Vec<f64> = (0..count)
        .map(|i| SLOWEST_BPM * STEP.powi(i as i32))
        .collect();
    let hop = frames(HOP_S);
    let windows = (strength.len() as f64 / hop).ceil().max(1.0) as usize;
    let scores: Vec<Vec<f64>> = (0..windows)
        .map(|w| {
            let centre = (w as f64 + 0.5) * hop;
            let half = frames(WINDOW_S) / 2.0;
            let from = (centre - half).max(0.0) as usize;
            let to = ((centre + half) as usize).min(strength.len());
            let range = from.min(to)..to;
            let all = score(&strength[range.clone()], &bpms);
            // The bass tells beats from the hi-hats halfway between them.
            let low = score(&onsets.low[range], &bpms);
            all.iter().zip(&low).map(|(a, b)| a + b).collect()
        })
        .collect();
    let path = smoothest(&scores);
    (0..strength.len())
        .map(|t| {
            let window = ((t as f64 / hop) as usize).min(windows - 1);
            frames(60.0 / bpms[path[window]])
        })
        .collect()
}

/// How well each tempo explains a stretch of sound.
fn score(strength: &[f32], bpms: &[f64]) -> Vec<f64> {
    let longest = (frames(60.0 / SLOWEST_BPM) * 4.0) as usize + 2;
    let energy: f64 = strength.iter().map(|v| f64::from(v * v)).sum();
    let correlation: Vec<f64> = (0..=longest)
        .map(|lag| {
            let shifted = strength.get(lag..).unwrap_or(&[]);
            let sum: f64 = shifted
                .iter()
                .zip(strength)
                .map(|(a, b)| f64::from(a * b))
                .sum();
            sum / energy.max(1e-9)
        })
        .collect();
    // Playing is never exact to the frame, so neighbours count as well.
    let near = |lag: f64| {
        let i = lag.round() as usize;
        (i.saturating_sub(1)..=i + 1)
            .filter_map(|i| correlation.get(i))
            .fold(0.0f64, |a, b| a.max(*b))
    };
    bpms.iter()
        .map(|bpm| {
            let period = frames(60.0 / bpm);
            // A beat repeats after one, two and four beats; halfway between
            // beats less should happen than on them.
            let fit = near(period) + 0.5 * near(2.0 * period) + 0.5 * near(4.0 * period)
                - 0.3 * near(1.5 * period);
            // Off by a third, some of the same places are hit. But then two or four
            // real beats, after which music repeats best, last this many thirds.
            let thirds = 0.3 * near(4.0 / 3.0 * period) + 0.5 * near(8.0 / 3.0 * period);
            // People mostly tap along at about 125 bpm.
            let octaves = (bpm / 125.0).log2();
            (fit - thirds).max(0.0) * (-0.5 * (octaves / 0.7).powi(2)).exp()
        })
        .collect()
}

/// Best way through the scores that does not jump about (Viterbi). Real tempo
/// changes stay possible at a fixed price.
fn smoothest(scores: &[Vec<f64>]) -> Vec<usize> {
    const JUMP: f64 = 6.0;
    let count = scores[0].len();
    let price = |a: usize, b: usize| (0.25 * (a.abs_diff(b) as f64)).min(JUMP);
    let mut total = scores[0].clone();
    let mut from = Vec::with_capacity(scores.len());
    for row in &scores[1..] {
        let mut next = Vec::with_capacity(count);
        let mut origin = Vec::with_capacity(count);
        for (to, score) in row.iter().enumerate() {
            let best = (0..count)
                .map(|at| (at, total[at] - price(at, to)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap_or((to, 0.0));
            origin.push(best.0);
            next.push(best.1 + score);
        }
        total = next;
        from.push(origin);
    }
    let mut at = (0..count)
        .max_by(|a, b| total[*a].total_cmp(&total[*b]))
        .unwrap_or(0);
    let mut path = vec![at];
    for origin in from.iter().rev() {
        at = origin[at];
        path.push(at);
    }
    path.reverse();
    path
}
