use serde::{Deserialize, Serialize};

use crate::{
    CueId, CueOrigin, LaserCue, MeterChange, ModelError, Project, Song, SongId, Stem, TempoMap,
    WarpMarker, ensure,
};

/// Several songs played into each other. The result is a [`Song`] of its own,
/// which keeps this recipe so that it can be changed later.
///
/// Every song keeps its own tempo. During a transition the tempo glides from one
/// to the other, so the beats of both stay together.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Mix {
    pub parts: Vec<MixPart>,
}

/// Positions are beats of the song itself.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MixPart {
    pub song: SongId,
    pub from_beat: f64,
    pub length_beats: f64,
    /// How long it plays together with the part before it. Without meaning for
    /// the first part.
    pub overlap_beats: f64,
    /// `1.0` = as in the song.
    #[serde(default = "unchanged")]
    pub volume: f32,
    /// In the transition from the part before, the stems change over one after the
    /// other. Songs without stems fade as usual.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_stems: bool,
}

fn unchanged() -> f32 {
    1.0
}

/// Volume of a part, separately for the bass and for everything above it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartGain {
    pub bass: f32,
    pub rest: f32,
}

impl Mix {
    /// Whole songs one after the other with the same length of transition, on bar
    /// lines throughout. All songs need a tempo map.
    pub fn of_whole_songs(songs: &[&Song], overlap_bars: u32) -> Result<Self, ModelError> {
        let part = |(i, song): (usize, &&Song)| {
            let map = song.tempo_map.as_ref().ok_or(NO_TEMPO)?;
            let bar = bar(map);
            let start = map.beat_at(0.0);
            // Only the first song brings its pick-up along.
            let from_beat = if i == 0 {
                start
            } else {
                next_bar_line(map, start, bar)
            };
            let end = map.beat_at(song.duration_s);
            let length_beats = last_bar_line(map, end, bar) - from_beat;
            Ok(MixPart {
                song: song.id,
                from_beat,
                length_beats,
                overlap_beats: 0.0,
                volume: 1.0,
                by_stems: false,
            })
        };
        let parts: Result<Vec<_>, ModelError> = songs.iter().enumerate().map(part).collect();
        let mut mix = Self { parts: parts? };
        for (i, song) in songs.iter().enumerate().skip(1) {
            let bar = song.tempo_map.as_ref().map_or(4.0, bar);
            // Half of the shorter song at most, so that no three play at once.
            let shorter = mix.parts[i - 1].length_beats.min(mix.parts[i].length_beats);
            let most = (shorter / 2.0 / bar).floor() * bar;
            mix.parts[i].overlap_beats = (f64::from(overlap_bars) * bar).min(most);
        }
        mix.validate()?;
        Ok(mix)
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        let check = |ok, why| ensure(ok, "mix", why);
        check(!self.parts.is_empty(), "needs at least one song")?;
        for part in &self.parts {
            check(
                part.from_beat.is_finite()
                    && part.length_beats.is_finite()
                    && part.length_beats > 0.0
                    && part.overlap_beats.is_finite()
                    && part.overlap_beats >= 0.0,
                "part has no valid length",
            )?;
            check(
                (0.0..=MixPart::MAX_VOLUME).contains(&part.volume),
                "volume is out of range",
            )?;
        }
        for i in 0..self.parts.len() {
            let before = if i > 0 {
                self.parts[i].overlap_beats
            } else {
                0.0
            };
            let after = self.parts.get(i + 1).map_or(0.0, |p| p.overlap_beats);
            check(
                before + after <= self.parts[i].length_beats + 1e-6,
                "transitions are longer than the song between them",
            )?;
        }
        Ok(())
    }

    /// Beat of the mix at which each part starts.
    pub fn starts(&self, maps: &[&TempoMap]) -> Vec<f64> {
        let mut starts = Vec::with_capacity(self.parts.len());
        let mut end = 0.0;
        for (i, part) in self.parts.iter().enumerate() {
            let start = if i == 0 {
                // Bar lines of the first song are bar lines of the mix.
                let (origin, bar) = maps.first().map_or((0.0, 4.0), |m| (origin(m), bar(m)));
                let start = (part.from_beat - origin).rem_euclid(bar);
                // A hair in front of a bar line is not a bar of its own.
                if start > bar - 0.05 {
                    start - bar
                } else {
                    start
                }
            } else {
                end - part.overlap_beats
            };
            starts.push(start);
            end = start + part.length_beats;
        }
        starts
    }

    /// `position` in beats since the start of the part. With `has_stems` without
    /// what [`Self::stem_fades`] does.
    pub fn gain(&self, part: usize, position: f64, has_stems: bool) -> PartGain {
        let MixPart {
            length_beats: length,
            volume,
            ..
        } = self.parts[part];
        let overlap = |part: usize| match self.parts.get(part) {
            Some(part) if !(has_stems && part.by_stems) => part.overlap_beats,
            _ => 0.0,
        };
        let fade_in = if part > 0 { overlap(part) } else { 0.0 };
        let fade_out = overlap(part + 1);
        let up = fade(position, fade_in);
        let down = fade(length - position, fade_out);
        PartGain {
            bass: up.bass * down.bass * volume,
            rest: up.rest * down.rest * volume,
        }
    }

    /// Volume of every stem of a part over the beats since its start, as pairs of
    /// both. Empty if no transition goes by stems.
    pub fn stem_fades(&self, part: usize) -> [Vec<(f64, f32)>; 4] {
        // The new beat comes first and the old singer leaves last.
        let window = |stem| match stem {
            Stem::Drums => (0.0, 0.25),
            Stem::Other => (0.25, 0.75),
            Stem::Bass => (0.45, 0.55),
            Stem::Vocals => (0.6, 0.9),
        };
        let length = |part: usize| {
            let part = self.parts.get(part).filter(|p| p.by_stems);
            part.map(|p| p.overlap_beats).filter(|beats| *beats > 0.0)
        };
        let fade_in = length(part).filter(|_| part > 0);
        let fade_out = length(part + 1);
        let end = self.parts[part].length_beats;
        const STEPS: u32 = 12;
        Stem::ALL.map(|stem| {
            let (from, to) = window(stem);
            let steps = (0..=STEPS).map(|i| f64::from(i) / f64::from(STEPS));
            let points = |start: f64, length: f64, down: bool| {
                steps.clone().map(move |x| {
                    let beat = start + (from + (to - from) * x) * length;
                    // The sum of both songs stays equally loud.
                    let x = if down { 1.0 - x } else { x };
                    (beat, (x * std::f64::consts::FRAC_PI_2).sin() as f32)
                })
            };
            let up = fade_in.map(|length| points(0.0, length, false));
            let down = fade_out.map(|length| points(end - length, length, true));
            up.into_iter()
                .flatten()
                .chain(down.into_iter().flatten())
                .collect()
        })
    }

    /// Tempo of the whole mix, with the start of the first part at time 0.
    /// `maps` holds the tempo map of each part's song.
    pub fn tempo_map(&self, maps: &[&TempoMap]) -> Result<TempoMap, ModelError> {
        self.validate()?;
        ensure(maps.len() == self.parts.len(), "mix", "song is missing")?;
        let starts = self.starts(maps);
        let ends: Vec<f64> = self
            .parts
            .iter()
            .zip(&starts)
            .map(|(p, s)| s + p.length_beats)
            .collect();
        // Everywhere between two of these the tempo stands still.
        let mut corners = starts.clone();
        corners.extend(&ends);
        for (i, map) in maps.iter().enumerate() {
            let shift = starts[i] - self.parts[i].from_beat;
            let inside = map.markers().iter().map(|m| m.beat + shift);
            corners.extend(inside.filter(|b| *b > starts[i] && *b < ends[i]));
            if i > 0 {
                let mut beat = starts[i].ceil();
                while beat < ends[i - 1] {
                    corners.push(beat);
                    beat += 1.0;
                }
            }
        }
        corners.sort_by(f64::total_cmp);
        corners.dedup_by(|a, b| (*a - *b).abs() < 1e-6);

        let seconds = |part: usize, from: f64, to: f64| {
            let shift = self.parts[part].from_beat - starts[part];
            maps[part].time_at(to + shift) - maps[part].time_at(from + shift)
        };
        let mut time_s = 0.0;
        let mut markers = Vec::with_capacity(corners.len());
        let mut last_rate = 120.0;
        for pair in corners.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let middle = (from + to) / 2.0;
            // The later of the parts playing here, and the one it replaces.
            let part = starts.iter().rposition(|s| *s <= middle).unwrap_or(0);
            let mut length = seconds(part, from, to);
            if part > 0 && middle < ends[part - 1] {
                let share = (middle - starts[part]) / self.parts[part].overlap_beats;
                length = length * share + seconds(part - 1, from, to) * (1.0 - share);
            }
            markers.push(WarpMarker { beat: from, time_s });
            time_s += length;
            last_rate = (to - from) / length * 60.0;
        }
        let meter = MeterChange {
            beat: 0.0,
            ..maps[0].meters()[0]
        };
        TempoMap::new(markers, last_rate, vec![meter])
    }

    /// The cues of all songs at their place in the mix. What lies outside the
    /// used part of a song is cut off.
    pub fn cues(&self, songs: &[&Song]) -> Vec<LaserCue> {
        let maps: Vec<_> = songs.iter().filter_map(|s| s.tempo_map.as_ref()).collect();
        if maps.len() != self.parts.len() {
            return Vec::new();
        }
        let parts = self.parts.iter().zip(self.starts(&maps)).zip(songs);
        parts
            .flat_map(|((part, start), song)| part.cues(song, start))
            .collect()
    }
}

impl MixPart {
    /// Louder songs would only be squeezed by the limiter.
    pub const MAX_VOLUME: f32 = 2.0;

    /// The cues of the song in a mix where this part begins at `start`.
    fn cues(&self, song: &Song, start: f64) -> Vec<LaserCue> {
        let cues = song.cues.iter().filter_map(|cue| {
            let from = cue.start_beat.max(self.from_beat);
            let to = (cue.start_beat + cue.length_beats).min(self.from_beat + self.length_beats);
            (to > from + 1e-6).then(|| LaserCue {
                id: CueId::new(),
                start_beat: from - self.from_beat + start,
                length_beats: to - from,
                origin: Some(CueOrigin {
                    song: song.id,
                    cue: cue.id,
                }),
                ..cue.clone()
            })
        });
        cues.collect()
    }
}

impl Project {
    /// Mixes that contain a song.
    pub fn mixes_with(&self, song: SongId) -> impl Iterator<Item = &Song> {
        let contains = move |mix: &Mix| mix.parts.iter().any(|p| p.song == song);
        self.songs
            .values()
            .filter(move |s| s.mix.as_ref().is_some_and(contains))
    }

    /// The mix with the present cues of one of its songs. Cues from other songs
    /// and those made in the mix itself stay as they are.
    pub fn mix_with_cues_of(&self, mix: SongId, song: SongId) -> Result<Song, ModelError> {
        const MISSING: ModelError = ModelError::NotFound("song");
        let mut result = self.songs.get(&mix).ok_or(MISSING)?.clone();
        let song = self.songs.get(&song).ok_or(MISSING)?;
        let recipe = result.mix.as_ref().ok_or(MISSING)?;
        // The first song decides where the bars of the mix begin.
        let first = recipe.parts.first().and_then(|p| self.songs.get(&p.song));
        let map = first.and_then(|s| s.tempo_map.as_ref()).ok_or(NO_TEMPO)?;
        let mut new = Vec::new();
        for (part, start) in recipe.parts.iter().zip(recipe.starts(&[map])) {
            if part.song == song.id {
                new.extend(part.cues(song, start));
            }
        }
        result
            .cues
            .retain(|c| c.origin.is_none_or(|o| o.song != song.id));
        result.cues.extend(new);
        Ok(result)
    }
}

const NO_TEMPO: ModelError = ModelError::NotFound("tempo map");

/// Beats per bar. Songs that change it count as if they did not.
fn bar(map: &TempoMap) -> f64 {
    map.meters()[0].beats_per_bar()
}

fn origin(map: &TempoMap) -> f64 {
    map.meters()[0].beat
}

fn next_bar_line(map: &TempoMap, beat: f64, bar: f64) -> f64 {
    let bars = (beat - origin(map)) / bar;
    origin(map) + (bars - 0.05).ceil() * bar
}

fn last_bar_line(map: &TempoMap, beat: f64, bar: f64) -> f64 {
    let bars = (beat - origin(map)) / bar;
    origin(map) + (bars + 0.05).floor() * bar
}

/// Volume `position` beats after a fade-in of `length` beats began. The bass
/// changes over quickly in the middle: two bass lines at once sound muddy.
fn fade(position: f64, length: f64) -> PartGain {
    if length <= 0.0 {
        return PartGain {
            bass: 1.0,
            rest: 1.0,
        };
    }
    // The sum of both songs stays equally loud.
    let curve = |x: f64| (x.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2).sin() as f32;
    let swap = length.min(1.0);
    PartGain {
        bass: curve((position - length / 2.0) / swap + 0.5),
        rest: curve(position / length),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShapeId;

    /// 100 s with a "one" at 0.5 s.
    fn song(bpm: f64) -> Song {
        let mut song = Song::new(format!("{bpm}"), "a.wav", 100.0);
        song.tempo_map = Some(TempoMap::constant(bpm, 0.5).unwrap());
        song
    }

    fn maps<'a>(songs: &[&'a Song]) -> Vec<&'a TempoMap> {
        songs
            .iter()
            .map(|s| s.tempo_map.as_ref().unwrap())
            .collect()
    }

    #[test]
    fn songs_keep_their_tempo_and_glide_in_between() {
        let (a, b) = (song(120.0), song(132.0));
        let songs = [&a, &b];
        let mix = Mix::of_whole_songs(&songs, 4).unwrap();
        let map = mix.tempo_map(&maps(&songs)).unwrap();
        assert!((map.bpm_at(10.0) - 120.0).abs() < 1e-6);
        // 199 beats of the first song hold 49 whole bars, plus the pick-up.
        let starts = mix.starts(&maps(&songs));
        assert_eq!(starts[1] % 4.0, 0.0);
        let (from, to) = (map.time_at(starts[1]), map.time_at(starts[1] + 16.0));
        assert!((from - (0.5 + (196.0 - 16.0) / 2.0)).abs() < 1e-6, "{from}");
        let mut before = 120.0;
        for i in 1..16 {
            let bpm = map.bpm_at(from + (to - from) * f64::from(i) / 16.0);
            assert!(bpm >= before && bpm < 132.0);
            before = bpm;
        }
        assert!((map.bpm_at(to + 1.0) - 132.0).abs() < 1e-6);
        // The pick-up of the first song is still there.
        assert!((map.time_at(4.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn stems_change_over_one_after_the_other() {
        let songs = [song(120.0), song(120.0), song(120.0)];
        let mut mix = Mix::of_whole_songs(&songs.each_ref(), 4).unwrap();
        assert!(mix.stem_fades(0).iter().all(Vec::is_empty));
        mix.parts[1].by_stems = true;
        let length = mix.parts[0].length_beats;
        let (old, new) = (mix.stem_fades(0), mix.stem_fades(1));
        let at = |beat: f64| {
            let gain = |fades: &[Vec<_>; 4], beat| {
                fades.each_ref().map(|f| crate::curve_at(f, beat).unwrap())
            };
            (gain(&old, length - 16.0 + beat), gain(&new, beat))
        };
        // Drums, bass, vocals, other.
        assert_eq!(at(0.0), ([1.0; 4], [0.0; 4]));
        assert_eq!(at(4.0).1, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(at(9.0).1[..3], [1.0, 1.0, 0.0]);
        let end = at(16.0).0;
        assert!(end.iter().all(|g| *g < 1e-6));
        for i in 0..=32 {
            let (old, new) = at(f64::from(i) / 2.0);
            for (a, b) in old.iter().zip(new) {
                assert!((a.hypot(b) - 1.0).abs() < 0.01);
            }
        }
        // The usual fade then does nothing, except for songs without stems and in
        // the next transition.
        assert_eq!(mix.gain(1, 3.0, true).rest, 1.0);
        assert!(mix.gain(1, 3.0, false).rest < 0.5);
        let last = mix.parts[1].length_beats;
        assert!(mix.gain(1, last, true).rest < 1e-6);
        // Kept in the library, and older mixes can still be read.
        let text = serde_json::to_string(&mix).unwrap();
        assert_eq!(serde_json::from_str::<Mix>(&text).unwrap(), mix);
        let old = text.replace(",\"by_stems\":true", "");
        assert!(!serde_json::from_str::<Mix>(&old).unwrap().parts[1].by_stems);
    }

    #[test]
    fn mix_counts_from_bar_one_if_the_song_starts_on_the_beat() {
        // Found a hair late, so the song starts at beat -0.000136.
        let mut first = song(120.0);
        first.tempo_map = Some(TempoMap::constant(120.0, 0.000068).unwrap());
        let second = song(120.0);
        let songs = [&first, &second];
        let mix = Mix::of_whole_songs(&songs, 4).unwrap();
        assert!(mix.parts[0].from_beat < 0.0);
        let map = mix.tempo_map(&maps(&songs)).unwrap();
        assert_eq!(map.bar_at(map.beat_at(0.001)).unwrap().bar, 0);
        assert!((map.time_at(0.0) - 0.000068).abs() < 1e-6);
        assert!(map.time_at(mix.starts(&maps(&songs))[0]).abs() < 1e-9);
    }

    #[test]
    fn transition_is_equally_loud_and_has_one_bass() {
        let (a, b) = (song(120.0), song(120.0));
        let mix = Mix::of_whole_songs(&[&a, &b], 4).unwrap();
        let length = mix.parts[0].length_beats;
        assert_eq!(mix.gain(0, 0.0, false).rest, 1.0);
        assert_eq!(mix.gain(1, 100.0, false).bass, 1.0);
        for i in 0..=16 {
            let beat = f64::from(i);
            let (old, new) = (
                mix.gain(0, length - 16.0 + beat, false),
                mix.gain(1, beat, false),
            );
            assert!((old.rest.hypot(new.rest) - 1.0).abs() < 1e-5);
            assert!((old.bass.hypot(new.bass) - 1.0).abs() < 1e-5);
            if i != 8 {
                assert!(old.bass.min(new.bass) < 1e-5, "{beat}");
            }
        }
    }

    #[test]
    fn cues_keep_their_place_in_the_music() {
        let (mut a, mut b) = (song(120.0), song(140.0));
        let shape = ShapeId::new();
        a.cues = vec![LaserCue::new(shape, 8.0, 4.0)];
        b.cues = vec![
            LaserCue::new(shape, 40.0, 4.0),
            LaserCue::new(shape, -1.0, 3.0),
            LaserCue::new(shape, 1000.0, 3.0),
        ];
        let songs = [&a, &b];
        let mix = Mix::of_whole_songs(&songs, 8).unwrap();
        let start = mix.starts(&maps(&songs))[1];
        let map = mix.tempo_map(&maps(&songs)).unwrap();
        let cues = mix.cues(&songs);
        let places: Vec<_> = cues
            .iter()
            .map(|c| (c.start_beat, c.length_beats))
            .collect();
        assert_eq!(places[1..], [(start + 40.0, 4.0), (start, 2.0)]);
        // The mix starts with the song, so the times are the same as well.
        let time = |song: &Song, beat| song.tempo_map.as_ref().unwrap().time_at(beat);
        assert!((map.time_at(places[0].0) - time(&a, 8.0)).abs() < 1e-6);
        assert_eq!(cues[1].origin.unwrap().cue, b.cues[0].id);
    }

    #[test]
    fn changed_cues_reach_the_mix_without_touching_the_others() {
        let (mut a, mut b) = (song(120.0), song(140.0));
        let shape = ShapeId::new();
        a.cues = vec![LaserCue::new(shape, 8.0, 4.0)];
        b.cues = vec![LaserCue::new(shape, 40.0, 4.0)];
        let recipe = Mix::of_whole_songs(&[&a, &b], 8).unwrap();
        let mut mix = Song::new("Mix", "mix.wav", 180.0);
        let own = LaserCue::new(shape, 1.0, 1.0);
        mix.tempo_map = Some(recipe.tempo_map(&maps(&[&a, &b])).unwrap());
        mix.cues = recipe.cues(&[&a, &b]);
        mix.cues.push(own.clone());
        mix.mix = Some(recipe);
        let before = mix.clone();

        b.cues[0].length_beats = 2.0;
        b.cues.push(LaserCue::new(shape, 60.0, 1.0));
        let songs = [&a, &b, &mix].map(|s| (s.id, s.clone()));
        let project = Project {
            songs: songs.into(),
            ..Project::default()
        };
        let found: Vec<_> = project.mixes_with(b.id).map(|s| s.id).collect();
        assert_eq!(found, [mix.id]);
        let after = project.mix_with_cues_of(mix.id, b.id).unwrap();
        assert_eq!(after.cues.len(), 4);
        assert!(after.cues.contains(&own));
        assert!(after.cues.contains(&before.cues[0]));
        let changed = after.cues.iter().find(|c| c.length_beats == 2.0).unwrap();
        assert_eq!(changed.start_beat, before.cues[1].start_beat);
    }

    #[test]
    fn short_songs_get_shorter_transitions() {
        let mut short = song(120.0);
        short.duration_s = 9.0;
        let long = song(120.0);
        let mix = Mix::of_whole_songs(&[&long, &short, &long], 16).unwrap();
        assert_eq!(mix.parts[1].overlap_beats, 8.0);
        assert_eq!(mix.parts[2].overlap_beats, 8.0);
        let mut none = song(120.0);
        none.tempo_map = None;
        assert!(Mix::of_whole_songs(&[&none], 4).is_err());
        assert!(Mix::default().validate().is_err());
    }
}
