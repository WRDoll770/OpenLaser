//! MIDI in and out: keeps the devices open, reports incoming notes and timecode,
//! and sends both in time with the music.
//!
//! What a note does is decided elsewhere.

mod inputs;
mod message;
mod outputs;
mod sequencer;
mod timecode;

pub use inputs::{Event, InputInfo, MidiInputs, NAME};
pub use message::Message;
pub use outputs::{MidiOutputs, Thru};
pub use sequencer::{Note, Song};
pub use timecode::{Anchor, Follower, Tick, TimecodeReader, TimecodeWriter};
