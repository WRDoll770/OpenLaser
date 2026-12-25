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
    let mut path = smoothest(&scores);
    while join_thirds(&mut path, &scores) {}
    (0..strength.len())
        .map(|t| {
            let window = ((t as f64 / hop) as usize).min(windows - 1);
            frames(60.0 / bpms[path[window]])
        })
        .collect()
}

/// How well each tempo explains a stretch of sound.
fn score(strength: &[f32], bpms: &[f64]) -> Vec<f64> {
    let longest = (frames(60.0 / SLOWEST_BPM) * 6.0) as usize + 2;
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
            // A beat repeats after one beat; halfway between beats less should happen
            // than on them.
            let fit = near(period) - 0.3 * near(1.5 * period);
            // It also repeats after two and four beats, or after three and six. Then
            // two and four have to be worse, or it may be a slower beat of the others.
            let [two, three, four, six] = [2.0, 3.0, 4.0, 6.0].map(|n| near(n * period));
            let in_twos = 0.5 * (two + four);
            let in_threes = 0.85 * three + 0.3 * six - 0.3 * (two + four);
            let bars = in_twos.max(in_threes);
            // Off by a third, some of the same places are hit. But then two or four
            // real beats, after which music repeats best, last this many thirds.
            let thirds = 0.3 * near(4.0 / 3.0 * period) + 0.5 * near(8.0 / 3.0 * period);
            // People mostly tap along at about 125 bpm.
            let octaves = (bpm / 125.0).log2();
            (fit + bars - thirds).max(0.0) * (-0.5 * (octaves / 0.7).powi(2)).exp()
        })
        .collect()
}

/// Best way through the scores that does not jump about (Viterbi). Real tempo
/// changes stay possible at a fixed price.
fn smoothest(scores: &[Vec<f64>]) -> Vec<usize> {
    const JUMP: f64 = 8.0;
    let count = scores[0].len();
    let price = |a: usize, b: usize| (0.5 * (a.abs_diff(b) as f64)).min(JUMP);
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

/// Steps between tempos that differ by a third (4:3) or by half (3:2).
const THIRDS: [i32; 2] = [29, 41];

/// Some rhythms hide the beat for a while, for example four strokes over three
/// beats. A part that is off by just that from the part next to it takes over the
/// tempo of the other one if that explains it nearly as well. After real changes the
/// old tempo explains less than half. Returns whether something was changed.
fn join_thirds(path: &mut [usize], scores: &[Vec<f64>]) -> bool {
    // How well a part is explained, a number of steps away from its tempo.
    let fit = |part: std::ops::Range<usize>, steps: i32| -> f64 {
        let windows = path[part.clone()].iter().zip(&scores[part]);
        windows
            .map(|(at, row)| {
                let near = (-1..=1).filter_map(|i| at.checked_add_signed((steps + i) as isize));
                let near = near.filter_map(|at| row.get(at));
                near.fold(0.0f64, |a, b| a.max(*b))
            })
            .sum()
    };
    let step = |i: usize| path[i] as i32 - path[i - 1] as i32;
    let jumps = (1..path.len()).filter(|i| step(*i).abs() > 10);
    let ends: Vec<usize> = std::iter::once(0)
        .chain(jumps)
        .chain([path.len()])
        .collect();
    let found = ends.array_windows().find_map(|[from, middle, to]| {
        let steps = step(*middle);
        if !THIRDS.iter().any(|third| (steps.abs() - third).abs() <= 3) {
            return None;
        }
        let (before, after) = (*from..*middle, *middle..*to);
        let (first, first_joined) = (fit(before.clone(), 0), fit(before.clone(), steps));
        let (second, second_joined) = (fit(after.clone(), 0), fit(after.clone(), -steps));
        // The tempo that explains both parts better is the right one.
        if first_joined + second >= first + second_joined {
            (first_joined >= 0.6 * first).then_some((before, steps))
        } else {
            (second_joined >= 0.6 * second).then_some((after, -steps))
        }
    });
    let Some((part, steps)) = found else {
        return false;
    };
    let last = scores[0].len() as i32 - 1;
    for at in &mut path[part] {
        *at = (*at as i32 + steps).clamp(0, last) as usize;
    }
    true
}
