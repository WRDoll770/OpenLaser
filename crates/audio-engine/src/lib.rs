//! Plays songs without gaps or clicks and tells everyone else exactly where the
//! music is.
//!
//! ```text
//! file -> decoder thread -> ring buffer -> Renderer (sound card callback)
//!                                              │ position reports
//!          UI, MIDI -> AudioPlayer <───────────┘ -> Transport for the lasers
//! ```
//!
//! The callback never allocates, locks or waits. The first seconds of every
//! loaded song stay in memory, so starting it or jumping back to the start does
//! not depend on the disk.

mod clock;
mod decode;
mod flac;
mod mixdown;
mod output;
mod player;
mod renderer;
mod sinc;
mod stems;
mod stretch;
mod track;

pub use decode::{AudioError, AudioInfo, probe, read_mono, read_stereo};
pub use mixdown::{MixInput, MixSound, render_mix};
pub use player::{AudioPlayer, DeckState, ManualOutput, PlayerEvent, PlayerStatus, PreloadState};
pub use stems::{Sound, StemFiles, StemPlay, StemWriter};
