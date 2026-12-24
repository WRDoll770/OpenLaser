//! Splits a finished song into drums, bass, vocals and everything else, with the
//! neural network "Hybrid Transformer Demucs" by Meta (MIT licence). Runs before
//! the show, on a background thread.
//!
//! 1. [`Weights`]: fetches what the network has learned, once
//! 2. [`model`]: builds the network from it
//! 3. [`spectrum`]: the network wants both the waveform and its spectrum
//! 4. [`Separator`]: works through the song in overlapping pieces

mod model;
mod separator;
mod spectrum;
mod weights;

pub use separator::{Separator, Stems};
pub use weights::Weights;

/// One stereo sample.
pub type Frame = [f32; 2];

/// Sample rate that the network expects.
pub const RATE: u32 = 44_100;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StemError {
    #[error("Das Modell ließ sich nicht laden: {0}")]
    Download(String),
    #[error("Die geladene Modelldatei ist beschädigt.")]
    Damaged,
    #[error("Fehler bei der Modelldatei: {0}")]
    File(String),
    #[error("Das Modell rechnet nicht: {0}")]
    Model(String),
    #[error("Abgebrochen.")]
    Cancelled,
}
