//! MIDI input: keeps all connected devices open and reports their notes.
//!
//! What a note does is decided elsewhere. Timecode follows later.

mod inputs;
mod message;

pub use inputs::{Event, InputInfo, MidiInputs};
pub use message::Message;
