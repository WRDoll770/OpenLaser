use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{LaserCue, Mix, ModelError, SongId, StemCurve, StemMix, TempoMap, ensure};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisState {
    #[default]
    NotAnalyzed,
    Analyzing,
    Ready,
    Failed(String),
}

const NO_TEMPO: ModelError = ModelError::NotFound("tempo map");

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
    /// How the stems are played once the song has been separated. Their files are
    /// found by the song's id.
    #[serde(default)]
    pub stem_mix: StemMix,
    /// At most one for each setting of each stem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stem_curves: Vec<StemCurve>,
    /// Present once analysed or once the user has set a grid by hand.
    #[serde(default)]
    pub tempo_map: Option<TempoMap>,
    #[serde(default)]
    pub cues: Vec<LaserCue>,
    /// How the audio file was made, if it is a mix of other songs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix: Option<Mix>,
    /// Timecode at which the song begins, when another device sets the pace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timecode_start_s: Option<f64>,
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
            stem_mix: StemMix::default(),
            stem_curves: Vec::new(),
            tempo_map: None,
            cues: Vec::new(),
            mix: None,
            timecode_start_s: None,
        }
    }

    /// Doubles (`2.0`) or halves (`0.5`) the tempo. Cues stay where they are in
    /// the music.
    pub fn with_tempo_times(&self, factor: f64) -> Result<Self, ModelError> {
        self.renumbered(0.0, factor)
    }

    /// Makes the beat next to `time_s` the "one" of a bar. Neither beats nor cues
    /// move, only the counting changes.
    pub fn with_one_at(&self, time_s: f64) -> Result<Self, ModelError> {
        let map = self.tempo_map.as_ref().ok_or(NO_TEMPO)?;
        let beat = map.beat_at(time_s).round();
        let (from, length) = match map.meters().iter().rev().find(|m| m.beat <= beat) {
            Some(meter) => (meter.beat, meter.beats_per_bar()),
            None => (map.meters()[0].beat, map.meters()[0].beats_per_bar()),
        };
        let mut zero = (beat - from).rem_euclid(length);
        // No more than a pick-up in front of bar 1.
        if map.time_at(from + zero - length) >= 0.0 {
            zero -= length;
        }
        self.renumbered(zero, 1.0)
    }

    fn renumbered(&self, zero: f64, factor: f64) -> Result<Self, ModelError> {
        let map = self.tempo_map.as_ref().ok_or(NO_TEMPO)?;
        let mut song = self.clone();
        song.tempo_map = Some(map.renumbered(zero, factor)?);
        for cue in &mut song.cues {
            cue.start_beat = (cue.start_beat - zero) * factor;
            cue.length_beats *= factor;
        }
        for point in song.stem_curves.iter_mut().flat_map(|c| &mut c.points) {
            point.beat = (point.beat - zero) * factor;
        }
        Ok(song)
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
        ensure(
            self.stem_curves.is_empty() || self.tempo_map.is_some(),
            "song",
            "stem curves need a tempo map",
        )?;
        self.stem_curves.iter().try_for_each(StemCurve::validate)?;
        ensure(
            self.timecode_start_s
                .is_none_or(|s| (0.0..=24.0 * 3600.0).contains(&s)),
            "song",
            "timecode start must be within a day",
        )?;
        self.mix.as_ref().map_or(Ok(()), Mix::validate)?;
        self.stem_mix.validate()?;
        self.cues.iter().try_for_each(LaserCue::validate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShapeId;

    fn song() -> Song {
        let mut song = Song::new("Test", "a.wav", 100.0);
        song.tempo_map = Some(TempoMap::constant(60.0, 0.5).unwrap());
        song.cues = vec![LaserCue::new(ShapeId::new(), 8.0, 4.0)];
        song.stem_curves = vec![StemCurve {
            stem: crate::Stem::Bass,
            param: crate::StemParam::Volume,
            points: vec![crate::CurvePoint {
                beat: 8.0,
                value: 0.0,
            }],
        }];
        song
    }

    fn cue_times(song: &Song) -> (f64, f64) {
        let (map, cue) = (song.tempo_map.as_ref().unwrap(), &song.cues[0]);
        let end = cue.start_beat + cue.length_beats;
        (map.time_at(cue.start_beat), map.time_at(end))
    }

    #[test]
    fn cues_stay_in_the_music_when_the_counting_changes() {
        let song = song();
        for changed in [
            song.with_tempo_times(2.0),
            song.with_tempo_times(0.5),
            song.with_one_at(10.6),
        ] {
            let changed = changed.unwrap();
            assert_eq!(cue_times(&changed), cue_times(&song));
            let point = |s: &Song| s.stem_curves[0].in_seconds(s.tempo_map.as_ref().unwrap());
            assert_eq!(point(&changed), point(&song));
        }
    }

    #[test]
    fn beat_at_the_playhead_becomes_a_one() {
        let song = song();
        for time_s in [1.4, 2.4, 3.6, 40.5] {
            let map = song.with_one_at(time_s).unwrap().tempo_map.unwrap();
            let beat = map.beat_at(time_s).round();
            let at = map.bar_at(beat).unwrap();
            assert_eq!(at.beat_in_bar, 0.0, "{time_s}");
            assert!(map.time_at(-4.0) < 0.0, "bar 1 is the first whole one");
        }
        assert_eq!(song.with_one_at(4.4).unwrap(), song);
    }
}
