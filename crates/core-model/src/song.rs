use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    Command, CueId, DimmerCurve, LaserCue, Mix, ModelError, RemovedCue, SongId, StemCurve, StemMix,
    TempoMap, ensure,
};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisState {
    #[default]
    NotAnalyzed,
    Analyzing,
    Ready,
    Failed(String),
}

/// The two parts of the library. Entries of both can be played and mixed alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shelf {
    Songs,
    Mixes,
}

impl Shelf {
    pub const ALL: [Self; 2] = [Self::Songs, Self::Mixes];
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
    /// At most one for each interface.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimmers: Vec<DimmerCurve>,
    /// Cues of its songs that a mix does not take over any more.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_cues: Vec<RemovedCue>,
    /// How the audio file was made, if it is a mix of other songs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix: Option<Mix>,
    /// The grid that a mix was rendered with. What differs from it in `tempo_map`
    /// was changed by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix_grid: Option<TempoMap>,
    /// Where the user has put it. Otherwise see [`crate::Project::shelf_of`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf: Option<Shelf>,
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
            dimmers: Vec::new(),
            removed_cues: Vec::new(),
            mix: None,
            mix_grid: None,
            shelf: None,
            timecode_start_s: None,
        }
    }

    /// Another beat grid. With `hold`, cues and curves stay where they are in
    /// the music. Otherwise they stay on their beats and move with the grid.
    pub fn with_grid(&self, map: TempoMap, hold: bool) -> Self {
        let mut song = self.clone();
        let Some(old) = song.tempo_map.replace(map.clone()) else {
            return song;
        };
        let same_sections = old.meters().len() == map.meters().len();
        let moved = |beat: f64| {
            if !hold && same_sections {
                let section = old.section_of(beat);
                return beat + map.meters()[section].beat - old.meters()[section].beat;
            }
            let beat = map.beat_at(old.time_at(beat));
            // Rounding errors must not pile up.
            let tidy = (beat * 4.0).round() / 4.0;
            if (beat - tidy).abs() < 1e-6 {
                tidy
            } else {
                beat
            }
        };
        for cue in &mut song.cues {
            let (from_s, end) = (
                old.time_at(cue.start_beat),
                cue.start_beat + cue.length_beats,
            );
            cue.start_beat = moved(cue.start_beat);
            if hold {
                cue.length_beats = moved(end) - cue.start_beat;
                // Counted twice as fast or half as fast, it still looks the same.
                let times = map.bpm_at(from_s) / old.bpm_at(from_s);
                if let Some(factor) = [0.5, 2.0]
                    .into_iter()
                    .find(|f| (times / f - 1.0).abs() < 0.02)
                {
                    cue.effects = cue.effects.with_periods_times(factor as f32);
                }
            }
        }
        let stems = song.stem_curves.iter_mut().flat_map(|c| &mut c.points);
        let dimmers = song.dimmers.iter_mut().flat_map(|c| &mut c.points);
        for point in stems.chain(dimmers) {
            point.beat = moved(point.beat);
        }
        for cue in &mut song.removed_cues {
            cue.beat = moved(cue.beat);
        }
        song
    }

    /// Removes one of the cues. A mix remembers it, so that the cue does not come
    /// back from its song when the mix is computed again.
    pub fn command_without_cue(&self, id: CueId) -> Command {
        let cue = self.cues.iter().find(|c| c.id == id);
        let origin = cue.and_then(|cue| Some((cue.origin?, cue.start_beat)));
        let Some((origin, beat)) = origin.filter(|_| self.mix.is_some()) else {
            return Command::RemoveCue {
                song: self.id,
                cue: id,
            };
        };
        let mut song = self.clone();
        song.cues.retain(|c| c.id != id);
        song.removed_cues.push(RemovedCue { origin, beat });
        Command::PutSong(Box::new(song))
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
            self.dimmers.is_empty() || self.tempo_map.is_some(),
            "song",
            "dimmer curves need a tempo map",
        )?;
        crate::dimmer::validate(&self.dimmers)?;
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
    fn cues_stay_in_the_music_when_the_grid_changes() {
        let song = song();
        let map = song.tempo_map.as_ref().unwrap();
        for changed in [
            map.with_tempo_times(2.0),
            map.with_tempo_times(0.5),
            map.with_one_at(10.6),
            map.moved(0.123),
            map.steady(Some(61.3)),
            map.with_new_one(5.5),
        ] {
            let changed = song.with_grid(changed.unwrap(), true);
            changed.validate().unwrap();
            let (now, before) = (cue_times(&changed), cue_times(&song));
            assert!((now.0 - before.0).abs() < 1e-6 && (now.1 - before.1).abs() < 1e-6);
            let point = |s: &Song| {
                let map = s.tempo_map.as_ref().unwrap();
                map.time_at(s.stem_curves[0].points[0].beat)
            };
            assert!((point(&changed) - point(&song)).abs() < 1e-6);
        }
    }

    #[test]
    fn effects_keep_their_speed_when_the_tempo_is_counted_twice() {
        let mut song = song();
        song.cues[0].effects.strobe = Some(crate::Strobe {
            period_beats: 0.5,
            duty: 0.5,
        });
        let map = song.tempo_map.as_ref().unwrap().with_tempo_times(2.0);
        let period = |s: &Song| s.cues[0].effects.strobe.unwrap().period_beats;
        assert_eq!(period(&song.with_grid(map.unwrap(), true)), 1.0);
        let map = song.tempo_map.as_ref().unwrap().steady(Some(61.0));
        assert_eq!(period(&song.with_grid(map.unwrap(), true)), 0.5);
    }

    #[test]
    fn cues_follow_the_grid_on_request() {
        let song = song();
        let map = song.tempo_map.as_ref().unwrap();
        let moved = song.with_grid(map.moved(0.2).unwrap(), false);
        assert_eq!(moved.cues, song.cues);
        // Cues behind the changed section stay on their beats, whatever these are
        // called now.
        let map = map.with_new_one(4.5).unwrap().with_new_one(7.5).unwrap();
        let song = song.with_grid(map.clone(), true);
        let map = map.with_section(1, |s| s.with_tempo_times(2.0)).unwrap();
        let faster = song.with_grid(map, false);
        assert_eq!(faster.cues[0].start_beat, 11.0);
        assert!((cue_times(&faster).0 - cue_times(&song).0).abs() < 1e-9);
    }

    #[test]
    fn beat_at_the_playhead_becomes_a_one() {
        let map = song().tempo_map.unwrap();
        for time_s in [1.4, 2.4, 3.6, 40.5] {
            let map = map.with_one_at(time_s).unwrap();
            let beat = map.beat_at(time_s).round();
            let at = map.bar_at(beat).unwrap();
            assert_eq!(at.beat_in_bar, 0.0, "{time_s}");
            assert!(map.time_at(-4.0) < 0.0, "bar 1 is the first whole one");
        }
        assert_eq!(map.with_one_at(4.4).unwrap(), map);
    }
}
