use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use realfft::RealFftPlanner;

use crate::RATE;

/// 5.8 ms per frame.
pub const HOP: usize = 128;
const WINDOW: usize = 1024;
pub const BANDS: usize = 24;
/// Bands up to about 150 Hz, where the bass drum is.
pub const LOW_BANDS: usize = 5;
/// Sound is compared with how it was this many frames ago.
const LAG: usize = 3;

pub fn frames(seconds: f64) -> f64 {
    seconds * f64::from(RATE) / HOP as f64
}

pub fn seconds(frame: f64) -> f64 {
    frame * HOP as f64 / f64::from(RATE)
}

pub struct Onsets {
    /// Rise in loudness over all bands; about 1 on average where it is loud.
    pub strength: Vec<f32>,
    /// The same for the bass alone.
    pub low: Vec<f32>,
    /// Logarithmic loudness per band.
    pub spectrum: Vec<[f32; BANDS]>,
}

impl Onsets {
    pub fn new(samples: &[f32], cancel: &AtomicBool) -> Self {
        let spectrum = spectrum(samples, cancel);
        let mut strength = vec![0.0; spectrum.len()];
        let mut low = vec![0.0; spectrum.len()];
        for t in LAG..spectrum.len() {
            let bands = spectrum[t].iter().zip(&spectrum[t - LAG]);
            for (band, (now, before)) in bands.enumerate() {
                let rise = (now - before).max(0.0);
                strength[t] += rise;
                if band < LOW_BANDS {
                    low[t] += rise;
                }
            }
        }
        level(&mut strength);
        level(&mut low);
        Self {
            strength,
            low,
            spectrum,
        }
    }
}

fn spectrum(samples: &[f32], cancel: &AtomicBool) -> Vec<[f32; BANDS]> {
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(WINDOW);
    let window: Vec<f32> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
        .collect();
    // Which band every frequency belongs to, from 30 Hz to 10 kHz.
    let band_of: Vec<Option<usize>> = (0..=WINDOW / 2)
        .map(|bin| {
            let hz = bin as f32 * RATE as f32 / WINDOW as f32;
            let band = (hz / 30.0).log2() / (10_000.0f32 / 30.0).log2() * BANDS as f32;
            (band >= 0.0 && band < BANDS as f32).then_some(band as usize)
        })
        .collect();
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let count = samples.len() / HOP;
    let mut result = Vec::with_capacity(count);
    let mut loudest = 0.0f32;
    for frame in 0..count {
        if frame % 1024 == 0 && cancel.load(Relaxed) {
            break;
        }
        // Centred, so that frame t stands for the moment t * HOP.
        let start = (frame * HOP) as isize - WINDOW as isize / 2;
        for (i, (x, w)) in input.iter_mut().zip(&window).enumerate() {
            let sample = usize::try_from(start + i as isize)
                .ok()
                .and_then(|at| samples.get(at));
            *x = sample.copied().unwrap_or(0.0) * w;
        }
        // Lengths always match, so this cannot fail.
        let _ = fft.process_with_scratch(&mut input, &mut output, &mut scratch);
        let mut bands = [0.0; BANDS];
        for (value, band) in output.iter().zip(&band_of) {
            if let Some(band) = band {
                bands[*band] += value.norm_sqr();
            }
        }
        for band in &mut bands {
            *band = band.sqrt();
            loudest = loudest.max(*band);
        }
        result.push(bands);
    }
    let scale = 1000.0 / loudest.max(1e-6);
    for band in result.iter_mut().flatten() {
        *band = (1.0 + *band * scale).ln();
    }
    result
}

/// Takes off the local average and evens out loud and quiet parts, but leaves
/// silence silent.
fn level(values: &mut [f32]) {
    let radius = frames(1.5) as usize;
    let mean = average(values, radius);
    for (v, m) in values.iter_mut().zip(&mean) {
        *v = (*v - m).max(0.0);
    }
    let squares: Vec<f32> = values.iter().map(|v| v * v).collect();
    let local = average(&squares, radius * 2);
    let overall = squares.iter().sum::<f32>() / squares.len().max(1) as f32;
    for (v, local) in values.iter_mut().zip(&local) {
        *v /= (local + 0.1 * overall).sqrt().max(1e-6);
    }
}

/// Average over `radius` values on either side.
fn average(values: &[f32], radius: usize) -> Vec<f32> {
    let mut sums = Vec::with_capacity(values.len() + 1);
    let mut sum = 0.0f64;
    sums.push(sum);
    for v in values {
        sum += f64::from(*v);
        sums.push(sum);
    }
    (0..values.len())
        .map(|i| {
            let (from, to) = (i.saturating_sub(radius), (i + radius + 1).min(values.len()));
            ((sums[to] - sums[from]) / (to - from) as f64) as f32
        })
        .collect()
}
