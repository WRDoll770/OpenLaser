use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{LaserCue, ModelError, SongId, TempoMap, ensure};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisState {
    #[default]
    NotAnalyzed,
    Analyzing,
    Ready,
    Failed(String),
}

/// Stem separation is optional and only ever started by the user.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemState {
    #[default]
    None,
    Separating,
    Ready,
    Failed(String),
}

/// A playable library entry. A finished mix is stored as a song as well.
///
/// Neither state blocks playback: a song without analysis simply plays as audio
/// with no cues.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Song {
    pub id: SongId,
    pub title: String,
    #[serde(default)]
    pub artist: String,
    pub audio_file: PathBuf,
    pub duration_s: f64,
    #[serde(default)]
    pub analysis: AnalysisState,
    #[serde(default)]
    pub stems: StemState,
    /// Present once analysed or once the user has set a grid by hand.
    #[serde(default)]
    pub tempo_map: Option<TempoMap>,
    #[serde(default)]
    pub cues: Vec<LaserCue>,
}

impl Song {
    pub fn new(title: impl Into<String>, audio_file: impl Into<PathBuf>, duration_s: f64) -> Self {
        Self {
            id: SongId::new(),
            title: title.into(),
            artist: String::new(),
            audio_file: audio_file.into(),
            duration_s,
            analysis: AnalysisState::default(),
            stems: StemState::default(),
            tempo_map: None,
            cues: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        ensure(
            self.duration_s.is_finite() && self.duration_s > 0.0,
            "song",
            "duration must be positive",
        )?;
        ensure(
            self.cues.is_empty() || self.tempo_map.is_some(),
            "song",
            "cues need a tempo map",
        )?;
        self.cues.iter().try_for_each(LaserCue::validate)
    }
}
