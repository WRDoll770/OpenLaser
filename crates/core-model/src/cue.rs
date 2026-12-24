use serde::{Deserialize, Serialize};

use crate::{CueId, Effects, InterfaceId, ModelError, ShapeId, ensure};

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

/// A shape on the song timeline. Positions are beats, never milliseconds, so a
/// corrected beat grid moves the cue along with the music.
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
        }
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
        self.effects.validate()
    }
}
