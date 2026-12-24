use serde::{Deserialize, Serialize};

use crate::{Effects, FrameRate, ModelError, ShapeId, SongId, Targets, ensure};

/// Things that happen during a show. They do not change the project and are
/// therefore not part of undo/redo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ShowAction {
    /// Make a song or mix the current one, ready at its start.
    Load {
        song: SongId,
    },
    /// Get the next song or mix ready in the background while the current one
    /// keeps playing. A later `Load` of the same song is then immediate.
    Preload {
        song: SongId,
    },
    Play,
    Pause,
    TogglePlay,
    /// Jump to the start of the current song; keeps playing if it was playing.
    ReturnToStart,
    /// Shape stays on for as long as the note is held.
    HoldShape {
        shape: ShapeId,
        #[serde(default)]
        effects: Effects,
        #[serde(default)]
        targets: Targets,
    },
    /// All lasers dark at once. Stays dark until armed again in the app.
    Blackout,
}

/// Maps one MIDI note to an action. At most one binding per channel and note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MidiBinding {
    /// `0..=15`, shown as 1-16.
    pub channel: u8,
    pub note: u8,
    pub action: ShowAction,
}

impl MidiBinding {
    pub fn validate(&self) -> Result<(), ModelError> {
        ensure(
            self.channel < 16 && self.note < 128,
            "MIDI binding",
            "channel or note out of range",
        )?;
        match &self.action {
            ShowAction::HoldShape { effects, .. } => effects.validate(),
            _ => Ok(()),
        }
    }

    pub(crate) fn uses_song(&self, id: SongId) -> bool {
        matches!(&self.action,
            ShowAction::Load { song } | ShowAction::Preload { song } if *song == id)
    }

    pub(crate) fn uses_shape(&self, id: ShapeId) -> bool {
        matches!(&self.action, ShowAction::HoldShape { shape, .. } if *shape == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendTimecode {
    #[default]
    Off,
    /// Passes on what comes in.
    Thru,
    /// Position of the song in this app.
    Own,
}

/// How the app works together with other MIDI devices.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MidiSettings {
    /// Songs with a timecode start obey incoming timecode.
    pub follow: bool,
    pub send_timecode: SendTimecode,
    /// For showing, entering and sending times.
    pub frame_rate: FrameRate,
    /// Names of the devices that get timecode and notes.
    pub outputs: Vec<String>,
}
