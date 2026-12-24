//! Decides which message is due when. Knows neither threads nor devices.

use core_model::{CueNote, FrameRate, Transport};

use crate::TimecodeWriter;

/// A note for other devices, in song time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Note {
    pub start_s: f64,
    pub end_s: f64,
    pub key: CueNote,
}

/// What the current song has to send.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Song {
    /// Timecode at its beginning.
    pub start_s: f64,
    pub notes: Vec<Note>,
}

/// Further off than any correction of the clock: the song has jumped.
const JUMP_S: f64 = 0.05;

#[derive(Default)]
pub(crate) struct Sequencer {
    song: Song,
    transport: Transport,
    /// Everything before this position has been dealt with.
    done_s: Option<f64>,
    sounding: Vec<Note>,
    timecode: Option<TimecodeWriter>,
}

impl Sequencer {
    /// `None` sends no timecode.
    pub fn send_timecode(&mut self, rate: Option<FrameRate>) {
        self.timecode = rate.map(TimecodeWriter::new);
    }

    pub fn set_transport(&mut self, transport: Transport, send: &mut impl FnMut(&[u8])) {
        self.transport = transport;
        if !transport.playing {
            self.release(|_| true, send);
            self.done_s = None;
            let position_s = self.song.start_s + transport.song_s;
            if let Some(writer) = &mut self.timecode {
                writer.locate(position_s, send);
            }
        }
    }

    pub fn set_song(&mut self, song: Song, send: &mut impl FnMut(&[u8])) {
        if song != self.song {
            self.song = song;
            let left: Vec<_> = self.song.notes.iter().map(|n| (n.key, n.end_s)).collect();
            // Notes whose cue was removed or moved while they sounded.
            self.release(|n| !left.contains(&(n.key, n.end_s)), send);
        }
    }

    pub fn is_running(&self) -> bool {
        self.transport.playing
    }

    /// Sends what is due. Call it every millisecond while running.
    pub fn run(&mut self, now_s: f64, send: &mut impl FnMut(&[u8])) {
        let Some(at_s) = self.transport.song_time(now_s) else {
            return;
        };
        let from_s = match self.done_s {
            Some(done_s) if (at_s - done_s).abs() < JUMP_S => done_s,
            _ => {
                self.release(|_| true, send);
                // Joins notes that have begun before, like the lasers do.
                f64::NEG_INFINITY
            }
        };
        let to_s = at_s.max(from_s);
        self.done_s = Some(to_s);
        self.release(|n| n.end_s <= to_s, send);
        for note in &self.song.notes {
            if note.start_s > from_s && note.start_s <= to_s && note.end_s > to_s {
                send(&[0x90 | note.key.channel, note.key.note, 100]);
                self.sounding.push(*note);
            }
        }
        if let Some(writer) = &mut self.timecode {
            writer.run(self.song.start_s + at_s, send);
        }
    }

    pub fn release_all(&mut self, send: &mut impl FnMut(&[u8])) {
        self.release(|_| true, send);
    }

    fn release(&mut self, ends: impl Fn(&Note) -> bool, send: &mut impl FnMut(&[u8])) {
        let (ended, sounding): (Vec<_>, _) = self.sounding.drain(..).partition(ends);
        self.sounding = sounding;
        for note in ended {
            // Another cue may hold the same note.
            if !self.sounding.iter().any(|n| n.key == note.key) {
                send(&[0x80 | note.key.channel, note.key.note, 0]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Tick, TimecodeReader};

    fn note(start_s: f64, end_s: f64, note: u8) -> Note {
        let key = CueNote { channel: 1, note };
        Note {
            start_s,
            end_s,
            key,
        }
    }

    fn transport(playing: bool, engine_s: f64, song_s: f64) -> Transport {
        Transport {
            playing,
            engine_s,
            song_s,
            rate: 1.0,
        }
    }

    /// Runs from one time to another and writes down note, on or off, and time
    /// in milliseconds.
    fn run(s: &mut Sequencer, from_ms: i32, to_ms: i32) -> Vec<(u8, bool, i32)> {
        let mut log = Vec::new();
        for ms in from_ms..to_ms {
            s.run(f64::from(ms) / 1000.0, &mut |m: &[u8]| {
                log.push((m[1], m[0] == 0x91, ms))
            });
        }
        log
    }

    #[test]
    fn notes_follow_the_song() {
        let mut s = Sequencer::default();
        let mut quiet = |m: &[u8]| panic!("{m:?}");
        let notes = vec![
            note(0.0, 0.5, 1),
            note(0.5, 1.0, 1),
            note(0.7, 2.0, 2),
            note(0.9, 1.5, 1),
        ];
        let song = Song {
            start_s: 0.0,
            notes,
        };
        s.set_song(song.clone(), &mut quiet);
        assert_eq!(run(&mut s, 0, 100), []);
        s.set_transport(transport(true, 0.0, 0.0), &mut quiet);
        assert_eq!(
            run(&mut s, 0, 800),
            [
                (1, true, 0),
                (1, false, 500),
                (1, true, 500),
                (2, true, 700)
            ]
        );
        // The clock is corrected back and forth a little.
        s.set_transport(transport(true, 0.8, 0.797), &mut quiet);
        assert_eq!(run(&mut s, 800, 850), []);
        s.set_transport(transport(true, 0.85, 0.86), &mut quiet);
        // 1 is held by two cues until the later one ends.
        assert_eq!(run(&mut s, 850, 1200), [(1, true, 890)]);
        // Jump back into the middle of a note.
        s.set_transport(transport(true, 1.2, 0.2), &mut quiet);
        assert_eq!(
            run(&mut s, 1200, 1300),
            [(2, false, 1200), (1, false, 1200), (1, true, 1200)]
        );
        // Its cue is deleted.
        let mut off = Vec::new();
        s.set_song(Song::default(), &mut |m: &[u8]| off.push(m.to_vec()));
        assert_eq!(off, [[0x81, 1, 0]]);
        s.set_song(song, &mut quiet);
        s.set_transport(transport(true, 2.0, 0.6), &mut quiet);
        run(&mut s, 2000, 2010);
        s.set_transport(transport(false, 2.01, 0.61), &mut |m: &[u8]| {
            assert_eq!(m, [0x81, 1, 0]);
        });
        assert_eq!(run(&mut s, 2010, 2500), []);
    }

    #[test]
    fn timecode_shows_the_song_position() {
        let mut s = Sequencer::default();
        s.send_timecode(Some(FrameRate::Fps30));
        let song = Song {
            start_s: 3600.0,
            notes: Vec::new(),
        };
        s.set_song(song, &mut |_: &[u8]| {});
        let mut reader = TimecodeReader::default();
        s.set_transport(transport(false, 0.0, 10.0), &mut |m: &[u8]| {
            assert_eq!(reader.read(m), Some(Tick::Located(3610.0)));
        });
        s.set_transport(transport(true, 5.0, 10.0), &mut |_: &[u8]| {});
        let mut ticks = 0;
        for ms in 0..1000 {
            let into = f64::from(ms) / 1000.0;
            s.run(5.0 + into, &mut |m: &[u8]| {
                if let Some(Tick::Running(at)) = reader.read(m) {
                    assert!((at - 3610.0 - into).abs() < 0.0011, "{at} {into}");
                    ticks += 1;
                }
            });
        }
        assert!(ticks > 100, "{ticks}");
    }
}
