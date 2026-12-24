/// The part of MIDI that matters here. Channels are `0..=15`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    NoteOn {
        channel: u8,
        note: u8,
    },
    NoteOff {
        channel: u8,
        note: u8,
    },
    /// "All notes off" and "all sound off", sent by a sequencer that stops.
    AllNotesOff {
        channel: u8,
    },
}

impl Message {
    /// Reads one complete message. `None` for everything else and for garbage.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let [status, note, value] = *bytes else {
            return None;
        };
        if note > 127 || value > 127 {
            return None;
        }
        let channel = status & 0x0f;
        match (status & 0xf0, note) {
            (0x90, _) if value > 0 => Some(Self::NoteOn { channel, note }),
            // Many keyboards send a note-on with velocity 0 for the release.
            (0x80 | 0x90, _) => Some(Self::NoteOff { channel, note }),
            (0xb0, 120 | 123) => Some(Self::AllNotesOff { channel }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_bytes() {
        let (channel, note) = (2, 60);
        let on = Some(Message::NoteOn { channel, note });
        let off = Some(Message::NoteOff { channel, note });
        let all_off = Some(Message::AllNotesOff { channel });
        for (bytes, expected) in [
            (&[0x92, 60, 1][..], on),
            (&[0x92, 60, 0], off),
            (&[0x82, 60, 64], off),
            (&[0xb2, 123, 0], all_off),
            (&[0xb2, 120, 0], all_off),
            (&[0xb2, 7, 100], None),
            (&[0xe2, 0, 64], None),
            (&[0xf8], None),
            (&[0x92, 60], None),
            (&[0x92, 200, 1], None),
            (&[60, 60, 60], None),
            (&[], None),
        ] {
            assert_eq!(Message::parse(bytes), expected, "{bytes:x?}");
        }
    }
}
