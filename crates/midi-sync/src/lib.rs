//! MIDI input: keeps all connected devices open and reports their notes.
//!
//! What a note does is decided elsewhere. Timecode follows later.

mod inputs;
mod message;
mod timecode;

pub use inputs::{Event, InputInfo, MidiInputs};
pub use message::Message;
pub use timecode::{Anchor, Follower, FrameRate, Tick, Timecode, TimecodeReader, TimecodeWriter};
