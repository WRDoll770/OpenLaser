use crate::model::{BINS, STEPS};
use crate::model::{Network, PLANES, SEGMENT, SOURCES};
use crate::spectrum::Spectrum;
use crate::{Frame, StemError, Weights};

/// Neighbouring segments share a quarter, where one fades into the other.
const ADVANCE: usize = SEGMENT / 4 * 3;
/// Where the network puts drums, bass and vocals.
const KEPT: [usize; 3] = [0, 1, 3];

/// The next stretch of the song, all parts equally long. Whatever is missing for
/// the original is the remaining stem, so that all four always add up exactly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stems {
    pub drums: Vec<Frame>,
    pub bass: Vec<Frame>,
    pub vocals: Vec<Frame>,
}

pub struct Separator {
    network: Network,
    spectrum: Spectrum,
}

impl Separator {
    /// Needs about 1 GB of memory. `threads`: how many processor cores may be used
    /// at once.
    pub fn new(weights: &Weights, threads: usize) -> Result<Self, StemError> {
        Ok(Self {
            network: Network::new(&weights.read()?, threads)?,
            spectrum: Spectrum::new(),
        })
    }

    /// Separates a song at [`crate::RATE`]. `deliver` gets one stretch after the
    /// other and ends the work with an error.
    pub fn run(
        &self,
        song: &[Frame],
        deliver: impl FnMut(Stems) -> Result<(), StemError>,
    ) -> Result<(), StemError> {
        // The network is used to songs of average loudness.
        let (mean, deviation) = loudness(song);
        let scale = 1.0 / deviation;
        in_segments(song, deliver, |wave| {
            for sample in &mut *wave {
                *sample = (*sample - mean) * scale;
            }
            let spectrum = self.spectrum.of(wave);
            let mut output = self.network.run(wave.to_vec(), spectrum)?;
            let sources = output.wave.as_chunks_mut::<{ 2 * SEGMENT }>().0;
            for (wave, planes) in sources
                .iter_mut()
                .zip(output.spectrum.chunks(PLANES * BINS * STEPS))
            {
                self.spectrum.add_to(wave, planes);
                wave.iter_mut().for_each(|sample| *sample *= deviation);
            }
            Ok(output.wave)
        })
    }
}

/// Mean and standard deviation of both sides together.
fn loudness(song: &[Frame]) -> (f32, f32) {
    let count = song.len().max(1) as f64;
    let mono = || song.iter().map(|[l, r]| f64::from(l + r) / 2.0);
    let mean = mono().sum::<f64>() / count;
    let variance = mono().map(|s| (s - mean).powi(2)).sum::<f64>() / count;
    // Silence stays silence.
    (mean as f32, variance.sqrt().max(1e-5) as f32)
}

/// Gives `separate` one segment after the other (left, then right) and joins the
/// results.
fn in_segments(
    song: &[Frame],
    mut deliver: impl FnMut(Stems) -> Result<(), StemError>,
    mut separate: impl FnMut(&mut [f32]) -> Result<Vec<f32>, StemError>,
) -> Result<(), StemError> {
    // What the previous segment has left for the next one.
    let mut joined = vec![[[0.0f32; 2]; KEPT.len()]; SEGMENT];
    let mut weights = vec![0.0f32; SEGMENT];
    for start in (0..song.len()).step_by(ADVANCE) {
        let length = SEGMENT.min(song.len() - start);
        // A short piece lies in the middle, between what is really around it.
        let lead = (SEGMENT - length) / 2;
        let mut wave = vec![0.0; 2 * SEGMENT];
        let (left, right) = wave.split_at_mut(SEGMENT);
        for (i, (left, right)) in left.iter_mut().zip(right).enumerate() {
            let frame = (start + i).checked_sub(lead).and_then(|at| song.get(at));
            [*left, *right] = frame.copied().unwrap_or_default();
        }
        let sources = separate(&mut wave)?;
        debug_assert_eq!(sources.len(), SOURCES * 2 * SEGMENT);

        for i in 0..length {
            let weight = (i + 1).min(SEGMENT - i) as f32;
            weights[i] += weight;
            for (stem, source) in joined[i].iter_mut().zip(KEPT) {
                let at = source * 2 * SEGMENT + lead + i;
                stem[0] += sources[at] * weight;
                stem[1] += sources[at + SEGMENT] * weight;
            }
        }
        let done = ADVANCE.min(length);
        let stem = |n: usize| {
            let frames = joined[..done].iter().zip(&weights);
            frames.map(|(f, w)| f[n].map(|s| s / w)).collect()
        };
        deliver(Stems {
            drums: stem(0),
            bass: stem(1),
            vocals: stem(2),
        })?;
        joined.copy_within(ADVANCE.., 0);
        joined[SEGMENT - ADVANCE..].fill(Default::default());
        weights.copy_within(ADVANCE.., 0);
        weights[SEGMENT - ADVANCE..].fill(0.0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A network that only makes every source a little quieter than the one before.
    fn pretend(wave: &mut [f32]) -> Result<Vec<f32>, StemError> {
        let sources = (0..SOURCES).map(|n| 1.0 - n as f32 * 0.25);
        Ok(sources
            .flat_map(|gain| wave.iter().map(move |s| s * gain))
            .collect())
    }

    #[test]
    fn stretches_join_without_a_gap() {
        for length in [
            0,
            1,
            1000,
            ADVANCE,
            ADVANCE + 1,
            SEGMENT,
            2 * SEGMENT + 7777,
        ] {
            let song: Vec<Frame> = (0..length)
                .map(|i| [(i as f32 * 0.01).sin(), (i as f32 * 0.007).cos()])
                .collect();
            let mut all = Stems::default();
            let collect = |mut stems: Stems| {
                all.drums.append(&mut stems.drums);
                all.bass.append(&mut stems.bass);
                all.vocals.append(&mut stems.vocals);
                Ok(())
            };
            in_segments(&song, collect, pretend).unwrap();
            for (stem, gain) in [(all.drums, 1.0), (all.bass, 0.75), (all.vocals, 0.25)] {
                assert_eq!(stem.len(), length);
                for (a, b) in stem.iter().zip(&song) {
                    assert!((a[0] - b[0] * gain).abs() < 1e-5);
                    assert!((a[1] - b[1] * gain).abs() < 1e-5);
                }
            }
        }
    }

    #[test]
    fn work_can_be_stopped() {
        let song = vec![[0.1; 2]; 3 * SEGMENT];
        let mut stretches = 0;
        let stop = |_| {
            stretches += 1;
            Err(StemError::Cancelled)
        };
        let result = in_segments(&song, stop, pretend);
        assert_eq!((result, stretches), (Err(StemError::Cancelled), 1));
    }

    #[test]
    fn silence_has_no_division_by_zero() {
        assert_eq!(loudness(&[[0.0; 2]; 10]), (0.0, 1e-5));
        assert_eq!(loudness(&[]), (0.0, 1e-5));
    }
}
