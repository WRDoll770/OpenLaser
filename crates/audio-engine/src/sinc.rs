use std::f64::consts::{PI, TAU};

use crate::decode::Frame;

/// Sound between two samples (windowed sinc).
pub(crate) struct Sinc {
    table: Vec<[f32; Self::TAPS]>,
}

impl Sinc {
    pub const TAPS: usize = 32;
    const STEPS: usize = 512;

    pub fn new() -> Self {
        let half = (Self::TAPS / 2) as f64;
        let row = |step: usize| {
            let shift = step as f64 / Self::STEPS as f64;
            let mut row = [0.0f32; Self::TAPS];
            for (i, value) in row.iter_mut().enumerate() {
                let x = i as f64 - (half - 1.0) - shift;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (PI * x).sin() / (PI * x)
                };
                let window = 0.42 + 0.5 * (PI * x / half).cos() + 0.08 * (TAU * x / half).cos();
                *value = if x.abs() < half {
                    (sinc * window) as f32
                } else {
                    0.0
                };
            }
            row
        };
        Self {
            table: (0..=Self::STEPS).map(row).collect(),
        }
    }

    /// Silence outside of `samples`.
    pub fn at(&self, samples: &[Frame], position: f64) -> Frame {
        let whole = position.floor();
        let part = position - whole;
        let whole = whole as i64;
        let get = |i: i64| {
            let index = usize::try_from(i).ok();
            index.and_then(|i| samples.get(i)).copied()
        };
        if !(1e-6..=1.0 - 1e-6).contains(&part) {
            return get(position.round() as i64).unwrap_or_default();
        }
        let step = part * Self::STEPS as f64;
        let (row, between) = (step as usize, step.fract() as f32);
        let (a, b) = (&self.table[row], &self.table[(row + 1).min(Self::STEPS)]);
        let first = whole - (Self::TAPS as i64 / 2 - 1);
        let mut sum = [0.0; 2];
        for i in 0..Self::TAPS {
            let Some(sample) = get(first + i as i64) else {
                continue;
            };
            let weight = a[i] + (b[i] - a[i]) * between;
            sum[0] += sample[0] * weight;
            sum[1] += sample[1] * weight;
        }
        sum
    }
}
