use crate::beats::{self, Beat};
use crate::grid::Knot;
use crate::onset::frames;

/// Beats that a stretch needs to count as steady.
const STEADY: usize = 16;
/// Longest way, in beats, on which the beats may slide over to the other side.
const SLIDE: f64 = 32.0;

/// A stretch of steady tempo.
struct Stretch {
    /// Indices of its first beat and of the first one after it.
    from: usize,
    to: usize,
    /// When these two are due, in seconds, going by this stretch alone.
    from_s: f64,
    to_s: f64,
    period: f64,
}

impl Stretch {
    /// `None` if it is too short.
    fn new(beats: &[Beat], from: usize, to: usize) -> Option<Self> {
        if to - from < STEADY {
            return None;
        }
        // Weighted line through the beats.
        let (mut w, mut x, mut y, mut xx, mut xy) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (i, beat) in beats[from..to].iter().enumerate() {
            let i = i as f64;
            w += beat.weight;
            x += beat.weight * i;
            y += beat.weight * beat.time_s;
            xx += beat.weight * i * i;
            xy += beat.weight * i * beat.time_s;
        }
        let period = (w * xy - x * y) / (w * xx - x * x);
        let from_s = (y - period * x) / w;
        (period > 0.0).then_some(Self {
            from,
            to,
            from_s,
            to_s: from_s + period * (to - from) as f64,
            period,
        })
    }

    /// How much less the beats would hit, half a beat later.
    fn loss(&self, strength: &[f32], beats: &[usize]) -> f32 {
        let hit = |t: usize| {
            let near = t.saturating_sub(2).min(strength.len())..(t + 3).min(strength.len());
            strength[near].iter().fold(0.0f32, |a, b| a.max(*b))
        };
        let own = beats[self.from..self.to].iter();
        own.map(|t| hit(*t) - hit(*t + self.half())).sum()
    }

    fn half(&self) -> usize {
        (frames(self.period) / 2.0).round() as usize
    }
}

/// Where the same tempo goes on half a beat off, the music has not changed: the
/// beats have slipped onto the notes in between. Moves the less convincing side
/// back in place. `None` if nothing has slipped.
///
/// `places` are the frames of the beats, `refined` their exact times and `knots` the
/// stretches found in them.
pub fn mend(
    strength: &[f32],
    places: &[usize],
    refined: &[Beat],
    knots: &[Knot],
) -> Option<Vec<usize>> {
    let stretches: Vec<_> = knots
        .windows(2)
        .filter_map(|k| {
            let (from, to) = (k[0].beat as usize, k[1].beat as usize);
            // The very last beat has no stretch of its own.
            let to = if to + 1 == refined.len() { to + 1 } else { to };
            Stretch::new(refined, from, to)
        })
        .collect();
    let slipped = |pair: &&[Stretch]| {
        let (a, b) = (&pair[0], &pair[1]);
        let way = (b.from_s - a.to_s) / ((a.period + b.period) / 2.0);
        let off = (way - way.floor() - 0.5).abs();
        (a.period / b.period - 1.0).abs() < 0.005 && way < SLIDE && off < 0.15
    };
    let pair = stretches.windows(2).find(slipped)?;
    let (a, b) = (&pair[0], &pair[1]);

    let mut before = places[..a.to].to_vec();
    let mut after = places[b.from..].to_vec();
    let moved = if a.loss(strength, places) < b.loss(strength, places) {
        (&mut before[a.from..], a.half())
    } else {
        (&mut after[..b.to - b.from], b.half())
    };
    for place in moved.0 {
        *place += moved.1;
    }
    // As many beats in between as there is room for.
    let (from, to) = (*before.last()?, *after.first()?);
    let way = to.checked_sub(from)? as f64;
    let count = (way / frames((a.period + b.period) / 2.0)).round();
    if count < 1.0 {
        after.remove(0);
    }
    before.extend((1..count as usize).map(|i| from + (way * i as f64 / count).round() as usize));
    before.append(&mut after);
    // The last beat may have been moved past the end.
    before.retain(|place| *place < strength.len());
    Some(beats::trim(strength, &before))
}
