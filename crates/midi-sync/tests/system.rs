//! Through the MIDI system of the computer. Only macOS always has one; a
//! container or a build server with Linux or Windows has none.
#![cfg(target_os = "macos")]

use std::sync::mpsc::channel;
use std::time::Duration;

use midi_sync::{Event, Message, MidiInputs};
use midir::MidiOutput;

#[test]
fn other_programs_can_play_to_us() {
    let (tx, rx) = channel();
    let _inputs = MidiInputs::start(move |event| drop(tx.send(event))).unwrap();
    let out = MidiOutput::new("test").unwrap();
    let ports = out.ports();
    let port = ports
        .iter()
        .find(|p| out.port_name(p).is_ok_and(|n| n.contains("OpenLaser")))
        .expect("our input is visible");
    let mut out = out.connect(port, "test").unwrap();
    out.send(&[0x91, 60, 100]).unwrap();
    out.send(&[0x81, 60, 0]).unwrap();
    let mut messages = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(10)).ok())
        .filter(|e| matches!(e, Event::Message(_)));
    let (channel, note) = (1, 60);
    let on = Message::NoteOn { channel, note };
    let off = Message::NoteOff { channel, note };
    assert_eq!(messages.next(), Some(Event::Message(on)));
    assert_eq!(messages.next(), Some(Event::Message(off)));
}
