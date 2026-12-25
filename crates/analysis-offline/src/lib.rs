//! Finds beats, tempo changes and bars of a whole song. Runs before the show, on
//! a background thread.
//!
//! 1. [`onset`]: how much new sound starts at each moment
//! 2. [`tempo`]: the most plausible tempo over time
//! 3. [`beats`]: beats that fit both, moved onto the exact attack
//! 4. [`grid`]: straight stretches of tempo through these beats
//! 5. [`bars`]: which of the beats is the "one"
//!
//! Apart from that, [`structure`] finds good places for a transition.

mod bars;
mod beats;
mod grid;
mod onset;
mod slips;
mod structure;
mod tempo;

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use core_model::{MeterChange, TempoMap, WarpMarker};

pub use structure::{Key, Profile, Structure, Transition};

/// Sample rate that everything here expects.
pub const RATE: u32 = 22_050;
/// Shorter pieces do not have enough beats to go by.
const MIN_LENGTH_S: f64 = 4.0;
/// How often the beats may be put back in place.
const MOST_SLIPS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AnalysisError {
    #[error("Kein durchgehender Takt gefunden.")]
    NoBeat,
    #[error("Abgebrochen.")]
    Cancelled,
}

/// Works out the tempo map of a song given as mono samples at [`RATE`].
pub fn tempo_map(samples: &[f32], cancel: &AtomicBool) -> Result<TempoMap, AnalysisError> {
    let go_on = || {
        if cancel.load(Relaxed) {
            Err(AnalysisError::Cancelled)
        } else {
            Ok(())
        }
    };
    if (samples.len() as f64) < MIN_LENGTH_S * f64::from(RATE) {
        return Err(AnalysisError::NoBeat);
    }
    let onsets = onset::Onsets::new(samples, cancel);
    go_on()?;
    let periods = tempo::periods(&onsets);
    go_on()?;
    let mut frames = beats::track(&onsets.strength, &periods);
    if !beats::is_convincing(&onsets.strength, &frames) {
        return Err(AnalysisError::NoBeat);
    }
    let mut beats = beats::refine(samples, &frames);
    let mut segments = grid::fit(&beats);
    // Each time two stretches become one.
    for _ in 0..MOST_SLIPS {
        go_on()?;
        let Some(mended) = slips::mend(&onsets.strength, &frames, &beats, &segments) else {
            break;
        };
        frames = mended;
        beats = beats::refine(samples, &frames);
        segments = grid::fit(&beats);
    }
    go_on()?;
    let bars = bars::find(&onsets, &frames);
    build(&segments, bars).ok_or(AnalysisError::NoBeat)
}

/// Numbers the beats so that beat 0 is the first "one" of the song.
fn build(knots: &[grid::Knot], bars: bars::Bars) -> Option<TempoMap> {
    let (first, second) = (knots.first()?, knots.get(1)?);
    let last = knots.last()?;
    let before = &knots[knots.len() - 2];
    let period_s = |a: &grid::Knot, b: &grid::Knot| (b.time_s - a.time_s) / (b.beat - a.beat);
    // Beats that fit in front of the first one that was found.
    let lead = ((first.time_s + 0.02) / period_s(first, second)).floor();
    let length = f64::from(bars.length);
    let one = f64::from(bars.first) + first.beat;
    let zero = one - ((one - first.beat + lead) / length).floor() * length;
    let markers = knots[..knots.len() - 1].iter().map(|k| WarpMarker {
        beat: k.beat - zero,
        time_s: k.time_s,
    });
    let meter = MeterChange {
        beat: 0.0,
        numerator: bars.length,
        denominator: 4,
    };
    TempoMap::new(
        markers.collect(),
        60.0 / period_s(before, last),
        vec![meter],
    )
    .ok()
}

#[cfg(test)]
mod tests;
