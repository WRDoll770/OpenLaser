use crate::beats::Beat;

/// Usual scatter of a beat around a steady tempo.
const SCATTER_S: f64 = 0.006;
/// What another change of tempo has to be worth.
const PRICE: f64 = 25.0;
const SHORTEST: usize = 4;
/// Longest stretch looked at in one go. Longer ones are joined afterwards.
const LONGEST: usize = 600;

/// A point where the tempo changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Knot {
    pub beat: f64,
    pub time_s: f64,
}

/// Running sums for fitting a line through any stretch of beats at once.
#[derive(Clone, Copy, Default)]
struct Sums {
    w: f64,
    x: f64,
    y: f64,
    xx: f64,
    xy: f64,
    yy: f64,
}

impl Sums {
    fn add(self, x: f64, beat: &Beat) -> Self {
        let (w, y) = (beat.weight, beat.time_s);
        Self {
            w: self.w + w,
            x: self.x + w * x,
            y: self.y + w * y,
            xx: self.xx + w * x * x,
            xy: self.xy + w * x * y,
            yy: self.yy + w * y * y,
        }
    }

    /// Squared distance of the stretch between two sums from its best line.
    fn error(self, from: Self) -> f64 {
        let w = self.w - from.w;
        let (x, y) = (self.x - from.x, self.y - from.y);
        let sxx = self.xx - from.xx - x * x / w;
        let sxy = self.xy - from.xy - x * y / w;
        let syy = self.yy - from.yy - y * y / w;
        (syy - sxy * sxy / sxx.max(1e-12)).max(0.0)
    }
}

/// Finds as few stretches of steady tempo as the beats allow. Needs at least two
/// beats and returns at least two knots, the last one on the last beat.
pub fn fit(beats: &[Beat]) -> Vec<Knot> {
    let corners = corners(beats);
    let mut times = solve(beats, &corners);
    // Stretches that contradict each other fall back to the beats themselves.
    if !times.windows(2).all(|t| t[1] > t[0]) {
        times = corners.iter().map(|i| beats[*i].time_s).collect();
    }
    corners
        .iter()
        .zip(times)
        .map(|(i, time_s)| Knot {
            beat: *i as f64,
            time_s,
        })
        .collect()
}

fn corners(beats: &[Beat]) -> Vec<usize> {
    let last = beats.len() - 1;
    let mut sums = vec![Sums::default()];
    for (i, beat) in beats.iter().enumerate() {
        sums.push(sums[i].add(i as f64, beat));
    }
    // best[i]: cheapest way to describe all beats up to i, and where its last
    // stretch starts.
    let mut best = vec![(0.0, 0)];
    for end in 1..=last {
        let shortest = SHORTEST.min(end);
        let choice = (end.saturating_sub(LONGEST)..=end - shortest)
            .filter(|start| *start == 0 || *start >= SHORTEST)
            .map(|start| {
                let error = sums[end + 1].error(sums[start]) / (SCATTER_S * SCATTER_S);
                (best[start].0 + error + PRICE, start)
            })
            .min_by(|a: &(f64, usize), b| a.0.total_cmp(&b.0));
        best.push(choice.unwrap_or((f64::INFINITY, 0)));
    }
    let mut corners = vec![last];
    let mut at = last;
    while at > 0 {
        at = best[at].1;
        corners.push(at);
    }
    corners.reverse();
    corners
}

/// Times of the corners so that the connected line runs as close to the beats as
/// possible (least squares, tridiagonal).
fn solve(beats: &[Beat], corners: &[usize]) -> Vec<f64> {
    let n = corners.len();
    let (mut diagonal, mut beside, mut right) = (vec![1e-9; n], vec![0.0; n], vec![0.0; n]);
    for (k, pair) in corners.windows(2).enumerate() {
        let (from, to) = (pair[0], pair[1]);
        // The beat on an inner corner counts for the stretch it starts.
        let end = if k + 2 == n { to + 1 } else { to };
        for (i, beat) in beats[from..end].iter().enumerate() {
            let b = i as f64 / (to - from) as f64;
            let a = 1.0 - b;
            diagonal[k] += beat.weight * a * a;
            diagonal[k + 1] += beat.weight * b * b;
            beside[k] += beat.weight * a * b;
            right[k] += beat.weight * a * beat.time_s;
            right[k + 1] += beat.weight * b * beat.time_s;
        }
    }
    for k in 1..n {
        let factor = beside[k - 1] / diagonal[k - 1];
        diagonal[k] -= factor * beside[k - 1];
        right[k] -= factor * right[k - 1];
    }
    let mut times = vec![0.0; n];
    for k in (0..n).rev() {
        let next = if k + 1 < n {
            beside[k] * times[k + 1]
        } else {
            0.0
        };
        times[k] = (right[k] - next) / diagonal[k];
    }
    times
}
