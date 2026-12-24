//! Through the MIDI system of the computer. Only macOS always has one; a
//! container or a build server with Linux or Windows has none.
#![cfg(target_os = "macos")]

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use core_model::{CueNote, MidiSettings, SendTimecode, Transport};
use midi_sync::{Event, Message, MidiInputs, MidiOutputs, Note, Song, Tick, TimecodeReader};
use midir::{Ignore, MidiInput, MidiOutput};

/// Never the one of an app that is open on the same computer.
fn own_name(what: &str) -> String {
    format!("{} Test {what} {}", midi_sync::NAME, std::process::id())
}

#[test]
fn other_programs_can_play_to_us() {
    let name = own_name("in");
    let (tx, rx) = channel();
    let _inputs = MidiInputs::start(&name, move |event| drop(tx.send(event)), None).unwrap();
    let out = MidiOutput::new("test").unwrap();
    let ports = out.ports();
    let port = ports
        .iter()
        .find(|p| out.port_name(p).is_ok_and(|n| n.contains(&name)))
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

#[test]
fn other_programs_can_listen_to_us() {
    let name = own_name("out");
    let epoch = Instant::now();
    let mut outputs = MidiOutputs::start(&name, epoch, |_| {}).unwrap();
    let mut listener = MidiInput::new("test").unwrap();
    listener.ignore(Ignore::None);
    let ports = listener.ports();
    let port = ports
        .iter()
        .find(|p| listener.port_name(p).is_ok_and(|n| n.contains(&name)))
        .expect("our output is visible");
    let (tx, rx) = channel();
    let hear =
        move |_: u64, bytes: &[u8], (): &mut ()| drop(tx.send((epoch.elapsed(), bytes.to_vec())));
    let _connection = listener.connect(port, "test", hear, ()).unwrap();

    outputs.set_settings(&MidiSettings {
        send_timecode: SendTimecode::Own,
        ..Default::default()
    });
    let key = CueNote {
        channel: 2,
        note: 61,
    };
    outputs.set_song(Song {
        start_s: 60.0,
        notes: vec![Note {
            start_s: 0.3,
            end_s: 0.6,
            key,
        }],
    });
    let start_s = epoch.elapsed().as_secs_f64();
    outputs.set_transport(Transport {
        playing: true,
        engine_s: start_s,
        song_s: 0.0,
        rate: 1.0,
    });
    let (mut notes, mut ticks) = (Vec::new(), 0);
    let mut reader = TimecodeReader::default();
    while notes.len() < 2 {
        let (at, bytes) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let song_s = at.as_secs_f64() - start_s;
        // Generous, because build servers are slow at times.
        if let Some(Tick::Running(position)) = reader.read(&bytes) {
            assert!(
                (position - 60.0 - song_s).abs() < 0.2,
                "{position} {song_s}"
            );
            ticks += 1;
        } else if matches!(bytes[0], 0x82 | 0x92) {
            notes.push((bytes[0], bytes[1], song_s));
        }
    }
    assert!(ticks > 10, "{ticks}");
    let (on, off) = (notes[0], notes[1]);
    assert_eq!((on.0, on.1, off.0, off.1), (0x92, 61, 0x82, 61));
    assert!(on.2 >= 0.29 && off.2 >= 0.59, "{notes:?}");
}
