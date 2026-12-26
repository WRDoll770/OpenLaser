use serde::{Deserialize, Serialize};

use crate::{CueId, Effects, InterfaceId, ModelError, ShapeId, SongId, ensure};

/// Which laser interfaces play something.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Targets {
    #[default]
    All,
    Only(Vec<InterfaceId>),
}

impl Targets {
    pub fn includes(&self, id: InterfaceId) -> bool {
        match self {
            Self::All => true,
            Self::Only(ids) => ids.contains(&id),
        }
    }
}

/// Where a cue in a mix was taken from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueOrigin {
    pub song: SongId,
    pub cue: CueId,
    /// It was changed in the mix, which then keeps it when it is computed again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
}

/// A cue that was taken from a song and then deleted in the mix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RemovedCue {
    pub origin: CueOrigin,
    /// Where it began in the mix.
    pub beat: f64,
}

/// MIDI note that other devices get while a cue lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CueNote {
    /// `0..=15`, shown as 1-16.
    pub channel: u8,
    pub note: u8,
}

/// A shape on the song timeline. Positions are beats, never milliseconds. When the
/// beat grid is corrected, [`crate::Song::with_grid`] decides whether the cue stays
/// in the music or on its beat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaserCue {
    pub id: CueId,
    pub start_beat: f64,
    pub length_beats: f64,
    pub shape: ShapeId,
    #[serde(default)]
    pub effects: Effects,
    #[serde(default)]
    pub targets: Targets,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<CueOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<CueNote>,
}

impl LaserCue {
    pub fn new(shape: ShapeId, start_beat: f64, length_beats: f64) -> Self {
        Self {
            id: CueId::new(),
            start_beat,
            length_beats,
            shape,
            effects: Effects::default(),
            targets: Targets::All,
            origin: None,
            note: None,
        }
    }

    /// Notes down that a cue from a song was changed by hand in a mix.
    pub fn edited(mut self) -> Self {
        if let Some(origin) = &mut self.origin {
            origin.edited = true;
        }
        self
    }

    pub fn is_active_at(&self, beat: f64) -> bool {
        beat >= self.start_beat && beat < self.start_beat + self.length_beats
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        ensure(self.start_beat.is_finite(), "cue", "start is not finite")?;
        ensure(
            self.length_beats.is_finite() && self.length_beats > 0.0,
            "cue",
            "length must be positive",
        )?;
        ensure(
            self.note.is_none_or(|n| n.channel < 16 && n.note < 128),
            "cue",
            "channel or note out of range",
        )?;
        self.effects.validate()
    }
}
