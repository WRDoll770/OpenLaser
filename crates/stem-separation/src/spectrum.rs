use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::model::{BINS, PLANES, SEGMENT, STEPS};

const WINDOW: usize = 4096;
const HOP: usize = 1024;
/// The first window begins this much before the segment.
const LEAD: usize = 1536;
/// Hann windows, squared and overlapping four times, add up to this.
const OVERLAP: f32 = 1.5;

/// Turns the sound of a segment into its spectrum and back, the way the network
/// was trained.
pub struct Spectrum {
    forward: Arc<dyn RealToComplex<f32>>,
    backward: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
}

impl Spectrum {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::new();
        let turn = |i| std::f32::consts::TAU * i as f32 / WINDOW as f32;
        Self {
            forward: planner.plan_fft_forward(WINDOW),
            backward: planner.plan_fft_inverse(WINDOW),
            window: (0..WINDOW).map(|i| 0.5 - 0.5 * turn(i).cos()).collect(),
        }
    }

    /// `wave`: left, then right. The highest frequency is left out.
    pub fn of(&self, wave: &[f32]) -> Vec<f32> {
        let mut planes = vec![0.0; PLANES * BINS * STEPS];
        let mut input = self.forward.make_input_vec();
        let mut output = self.forward.make_output_vec();
        let mut scratch = self.forward.make_scratch_vec();
        let scale = 1.0 / (WINDOW as f32).sqrt();
        let sides = wave.as_chunks::<SEGMENT>().0.iter();
        let planes_of = planes.as_chunks_mut::<{ 2 * BINS * STEPS }>().0;
        for (side, planes) in sides.zip(planes_of) {
            let (real, imaginary) = planes.split_at_mut(BINS * STEPS);
            for step in 0..STEPS {
                for (i, (sample, window)) in input.iter_mut().zip(&self.window).enumerate() {
                    *sample = side[mirrored(step * HOP + i)] * window * scale;
                }
                self.forward
                    .process_with_scratch(&mut input, &mut output, &mut scratch)
                    .expect("buffers have the right length");
                for (bin, value) in output[..BINS].iter().enumerate() {
                    real[bin * STEPS + step] = value.re;
                    imaginary[bin * STEPS + step] = value.im;
                }
            }
        }
        planes
    }

    /// Adds the sound of a spectrum to `wave`.
    pub fn add_to(&self, wave: &mut [f32], planes: &[f32]) {
        let mut input = self.backward.make_input_vec();
        let mut output = self.backward.make_output_vec();
        let mut scratch = self.backward.make_scratch_vec();
        let scale = 1.0 / ((WINDOW as f32).sqrt() * OVERLAP);
        let sides = wave.as_chunks_mut::<SEGMENT>().0.iter_mut();
        for (side, planes) in sides.zip(planes.as_chunks::<{ 2 * BINS * STEPS }>().0) {
            let (real, imaginary) = planes.split_at(BINS * STEPS);
            for step in 0..STEPS {
                for (bin, value) in input[..BINS].iter_mut().enumerate() {
                    let at = bin * STEPS + step;
                    *value = Complex::new(real[at], imaginary[at]);
                }
                // Neither of the two can have an imaginary part.
                input[0].im = 0.0;
                input[BINS] = Complex::default();
                self.backward
                    .process_with_scratch(&mut input, &mut output, &mut scratch)
                    .expect("buffers have the right length");
                for (i, (sample, window)) in output.iter().zip(&self.window).enumerate() {
                    if let Some(at) = (step * HOP + i).checked_sub(LEAD)
                        && let Some(out) = side.get_mut(at)
                    {
                        *out += sample * window * scale;
                    }
                }
            }
        }
    }
}

/// Place in the segment. Beyond its ends the sound continues backwards.
fn mirrored(i: usize) -> usize {
    let i = i.abs_diff(LEAD);
    if i < SEGMENT {
        i
    } else {
        2 * (SEGMENT - 1) - i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back_changes_nothing() {
        let wave: Vec<f32> = (0..2 * SEGMENT)
            .map(|i| (i as f32 * 0.05).sin() * 0.5 + (i as f32 * 0.31).cos() * 0.2)
            .collect();
        let spectrum = Spectrum::new();
        let mut back = vec![0.0; wave.len()];
        spectrum.add_to(&mut back, &spectrum.of(&wave));
        // The first and last moments miss a window beyond the segment.
        for side in 0..2 {
            for i in WINDOW..SEGMENT - WINDOW {
                let i = side * SEGMENT + i;
                assert!((wave[i] - back[i]).abs() < 1e-4, "{i}");
            }
        }
    }
}
