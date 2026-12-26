use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    CueId, CueOrigin, LaserCue, MeterChange, ModelError, Project, Shelf, Song, SongId, Stem,
    StemSet, TempoMap, WarpMarker, ensure,
};

/// Several songs played into each other. The result is a [`Song`] of its own,
/// which keeps this recipe so that it can be changed later.
///
/// Every song keeps its own tempo unless [`MixPart::speed`] says otherwise. During a
/// transition the tempo glides from one to the other, so the beats of both stay
/// together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mix {
    pub parts: Vec<MixPart>,
    /// Songs keep their key at another speed. Otherwise they get higher and lower
    /// like a record.
    #[serde(default = "yes")]
    pub keep_key: bool,
}

/// A song, or a piece of one: a song that is cut in two becomes two parts without
/// overlap. Positions are beats of the song itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// `1.0` = as fast as the song.
    #[serde(default = "own_speed")]
    pub speed: f64,
    /// In the transition from the part before, the stems change over one after the
    /// other. Songs without stems fade as usual.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_stems: bool,
    /// What is heard of the song, if it has been separated.
    #[serde(default, skip_serializing_if = "StemSet::is_all")]
    pub stems: StemSet,
    /// Pieces that lie over this part and move along with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<MixLayer>,
}

/// A piece of a song that is heard on top of the mix, such as the melody of the next
/// song as a teaser. It follows the tempo of the mix and brings no cues.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MixLayer {
    pub song: SongId,
    /// Beat of the song below at which it begins.
    pub at_beat: f64,
    /// Beat of its own song at which it begins.
    pub from_beat: f64,
    /// In beats of the mix. It may last beyond the part below.
    pub length_beats: f64,
    /// Beats of its own song per beat of the mix. With `2.0` a song that was counted
    /// twice as fast as it feels goes along as if it had half its tempo.
    #[serde(default = "own_speed")]
    pub pace: f64,
    #[serde(default = "unchanged")]
    pub volume: f32,
    #[serde(default, skip_serializing_if = "StemSet::is_all")]
    pub stems: StemSet,
    /// How long it fades in and out.
    #[serde(default)]
    pub fade_beats: f64,
}

/// Where a [`MixLayer`] is heard. Beats of the mix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedLayer<'a> {
    pub layer: &'a MixLayer,
    pub start: f64,
    pub end: f64,
    /// Beat of its own song at `start`.
    pub from_beat: f64,
}

fn unchanged() -> f32 {
    1.0
}

fn own_speed() -> f64 {
    1.0
}

fn yes() -> bool {
    true
}

/// Volume of a part, separately for the bass and for everything above it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartGain {
    pub bass: f32,
    pub rest: f32,
}

impl Mix {
    pub fn new(parts: Vec<MixPart>) -> Self {
        Self {
            parts,
            keep_key: true,
        }
    }

    /// Whole songs one after the other with the same length of transition, on bar
    /// lines throughout. All songs need a tempo map.
    pub fn of_whole_songs(songs: &[&Song], overlap_bars: u32) -> Result<Self, ModelError> {
        let part = |(i, song): (usize, &&Song)| {
            let map = song.tempo_map.as_ref().ok_or(NO_TEMPO)?;
            let start = map.beat_at(0.0);
            let end = map.beat_at(song.duration_s);
            // A bar that lacks no more than this counts as a whole one.
            let hair = |beat| 0.05 * map.meter_at(beat).beats_per_bar();
            // Only the first song brings its pick-up along.
            let from_beat = if i == 0 {
                start
            } else {
                map.next_bar_line(start - hair(start))
            };
            let length_beats = map.last_bar_line(end + hair(end)) - from_beat;
            Ok(MixPart {
                song: song.id,
                from_beat,
                length_beats,
                overlap_beats: 0.0,
                volume: 1.0,
                speed: 1.0,
                by_stems: false,
                stems: StemSet::ALL,
                layers: Vec::new(),
            })
        };
        let parts: Result<Vec<_>, ModelError> = songs.iter().enumerate().map(part).collect();
        let mut mix = Self::new(parts?);
        for (i, song) in songs.iter().enumerate().skip(1) {
            let meter = |map: &TempoMap| map.meter_at(mix.parts[i].from_beat);
            let bar = song.tempo_map.as_ref().map(meter);
            let bar = bar.map_or(4.0, |meter| meter.beats_per_bar());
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
            check(
                MixPart::SPEEDS.contains(&part.speed),
                "speed is out of range",
            )?;
            for layer in &part.layers {
                check(
                    layer.at_beat.is_finite()
                        && layer.from_beat.is_finite()
                        && layer.length_beats.is_finite()
                        && layer.length_beats > 0.0
                        && layer.fade_beats.is_finite()
                        && layer.fade_beats >= 0.0,
                    "layer has no valid length",
                )?;
                check(
                    (0.0..=MixPart::MAX_VOLUME).contains(&layer.volume),
                    "volume of a layer is out of range",
                )?;
                check(
                    MixLayer::PACES.contains(&layer.pace),
                    "pace of a layer is out of range",
                )?;
            }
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
                let place = |m: &&TempoMap| place_in_bar(m.meters()[0], part.from_beat);
                maps.first().map_or(0.0, place)
            } else {
                end - part.overlap_beats
            };
            starts.push(start);
            end = start + part.length_beats;
        }
        starts
    }

    /// All pieces that lie over the songs, part by part.
    pub fn layers(&self) -> impl Iterator<Item = &MixLayer> {
        self.parts.iter().flat_map(|part| &part.layers)
    }

    /// The same with their place, for the [`Self::starts`] of the parts. What would be
    /// heard before or after the mix is cut off.
    pub fn placed_layers<'a>(&'a self, starts: &[f64]) -> Vec<PlacedLayer<'a>> {
        let ends = starts.iter().zip(&self.parts);
        let end = ends.map(|(s, p)| s + p.length_beats).fold(0.0, f64::max);
        let first = starts.first().copied().unwrap_or(0.0);
        let parts = self.parts.iter().zip(starts);
        parts
            .flat_map(|(part, start)| {
                let shift = start - part.from_beat;
                part.layers.iter().map(move |layer| {
                    let wanted = layer.at_beat + shift;
                    let start = wanted.clamp(first, end);
                    PlacedLayer {
                        layer,
                        start,
                        end: (wanted + layer.length_beats).clamp(start, end),
                        from_beat: layer.from_beat + (start - wanted) * layer.pace,
                    }
                })
            })
            .collect()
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
            let length = maps[part].time_at(to + shift) - maps[part].time_at(from + shift);
            length / self.parts[part].speed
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
        TempoMap::new(markers, last_rate, self.meters(maps, &starts, &ends))
    }

    /// The time signatures of all songs at their place in the mix. Up to the middle
    /// of a transition the old song counts, then the new one from its next bar line
    /// on.
    fn meters(&self, maps: &[&TempoMap], starts: &[f64], ends: &[f64]) -> Vec<MeterChange> {
        const SAME: f64 = 1e-6;
        let from_beat = self.parts[0].from_beat;
        // The song may begin in a later section, a hair in front of it included.
        let meter = maps[0].meter_at(from_beat + HAIR);
        let mut meters = vec![MeterChange {
            beat: (starts[0] - place_in_bar(meter, from_beat)).round(),
            ..meter
        }];
        let middle = |part: usize| starts[part] + self.parts[part].overlap_beats / 2.0;
        for (i, map) in maps.iter().enumerate() {
            // A mix counts in whole beats, also where a song lies beside them.
            let origin = map.meters()[0].beat;
            let shift = (origin + starts[i] - self.parts[i].from_beat).round() - origin;
            let mut from = meters[0].beat + SAME;
            let to = if i + 1 < maps.len() {
                middle(i + 1)
            } else {
                ends[i]
            } - SAME;
            if i > 0 {
                let line = map.next_bar_line(middle(i) - shift);
                let last = meters[meters.len() - 1];
                let new = MeterChange {
                    beat: line + shift,
                    ..map.meter_at(line)
                };
                let same_bars =
                    (new.numerator, new.denominator) == (last.numerator, last.denominator);
                // Songs that never change the bars are counted through, even if one
                // was not placed on a bar line.
                let counted_through = meters.len() == 1 && map.meters().len() == 1;
                let fits = counted_through || place_in_bar(last, new.beat).abs() < SAME;
                if new.beat < to && !(same_bars && fits) {
                    push_meter(&mut meters, new);
                    from = new.beat + SAME;
                } else {
                    from = new.beat - SAME;
                }
            }
            for change in &map.meters()[1..] {
                let beat = change.beat + shift;
                if beat > from && beat < to {
                    push_meter(&mut meters, MeterChange { beat, ..*change });
                }
            }
        }
        meters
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

impl MixLayer {
    pub const PACES: std::ops::RangeInclusive<f64> = 0.25..=4.0;
}

impl PlacedLayer<'_> {
    /// Volume at a beat of the mix.
    pub fn gain(&self, beat: f64) -> f32 {
        // At least about 10 ms, or it would click.
        let most = (self.end - self.start) / 2.0;
        let length = self.layer.fade_beats.max(0.02).min(most);
        let inside = (beat - self.start).min(self.end - beat);
        if length <= 0.0 {
            return 0.0;
        }
        let share = (inside / length).clamp(0.0, 1.0);
        (share * std::f64::consts::FRAC_PI_2).sin() as f32 * self.layer.volume
    }
}

impl MixPart {
    /// Louder songs would only be squeezed by the limiter.
    pub const MAX_VOLUME: f32 = 2.0;
    /// Beyond that hardly anything is left of a song.
    pub const SPEEDS: std::ops::RangeInclusive<f64> = 0.5..=2.0;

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
                    edited: false,
                }),
                ..cue.clone()
            })
        });
        cues.collect()
    }
}

impl Song {
    /// The songs that a mix is made of, also those that lie over others. The same one
    /// can come several times.
    pub fn sources(&self) -> impl Iterator<Item = SongId> {
        let mixes = self.mix.iter();
        mixes.flat_map(|mix| {
            let parts = mix.parts.iter().map(|part| part.song);
            parts.chain(mix.layers().map(|layer| layer.song))
        })
    }
}

impl Project {
    /// If `song` is heard in `mix`, also as part of a mix in it, or is the same.
    pub fn plays(&self, mix: SongId, song: SongId) -> bool {
        let mut seen = BTreeSet::new();
        let mut open = vec![mix];
        while let Some(id) = open.pop() {
            if id == song {
                return true;
            }
            if seen.insert(id) {
                open.extend(self.songs.get(&id).into_iter().flat_map(Song::sources));
            }
        }
        false
    }

    /// The part of the library to which a song belongs. A single piece of a song, such
    /// as the same song at another tempo, stays beside that song.
    pub fn shelf_of(&self, song: &Song) -> Shelf {
        let mut song = song;
        loop {
            if let Some(shelf) = song.shelf {
                return shelf;
            }
            let Some(mix) = &song.mix else {
                return Shelf::Songs;
            };
            match mix.parts.as_slice() {
                [part] if part.layers.is_empty() => match self.songs.get(&part.song) {
                    Some(source) => song = source,
                    None => return Shelf::Songs,
                },
                _ => return Shelf::Mixes,
            }
        }
    }

    /// Everything in one part of the library, by title.
    pub fn on_shelf(&self, shelf: Shelf) -> Vec<&Song> {
        let songs = self.songs.values();
        let mut songs: Vec<_> = songs.filter(|s| self.shelf_of(s) == shelf).collect();
        songs.sort_by(|a, b| (&a.title, a.id).cmp(&(&b.title, b.id)));
        songs
    }

    /// Mixes that contain a song.
    pub fn mixes_with(&self, song: SongId) -> impl Iterator<Item = &Song> {
        let contains = move |mix: &Mix| mix.parts.iter().any(|p| p.song == song);
        self.songs
            .values()
            .filter(move |s| s.mix.as_ref().is_some_and(contains))
    }

    /// The mix with the present cues of one of its songs, also in place of those
    /// that were changed or deleted in the mix. Cues from other songs and those made
    /// in the mix itself stay as they are. The dimmers come along, from all of its
    /// songs, except for those that were changed in the mix.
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
        // The beats of the mix itself may have been changed by hand.
        let map = |part: &MixPart| self.songs.get(&part.song)?.tempo_map.as_ref();
        let maps: Option<Vec<_>> = recipe.parts.iter().map(map).collect();
        let guess = maps.and_then(|maps| recipe.tempo_map(&maps).ok());
        let songs = recipe.parts.iter().map(|part| self.songs.get(&part.song));
        let songs: Option<Vec<_>> = songs.collect();
        let mut dimmers = songs.map(|songs| recipe.dimmers(&songs));
        if let (Some(grid), Some(edited)) = (result.rendered_grid(guess), &result.tempo_map) {
            // Without one of its songs the dimmers stay as they are.
            let is_whole = dimmers.is_some();
            let cues = Song {
                tempo_map: Some(grid),
                cues: new,
                dimmers: dimmers.take().unwrap_or_default(),
                ..Song::new("", "", 1.0)
            };
            let moved = cues.with_grid(edited.clone(), true);
            new = moved.cues;
            dimmers = is_whole.then_some(moved.dimmers);
        }
        if let Some(dimmers) = dimmers {
            let old = result.clone();
            result.dimmers = dimmers;
            result.keep_dimmers_of(&old, |beat| beat);
        }
        keep_ids(&mut new, result.cues.iter().map(|c| (c, c.start_beat)));
        result
            .cues
            .retain(|c| c.origin.is_none_or(|o| o.song != song.id));
        result.cues.extend(new);
        result.removed_cues.retain(|c| c.origin.song != song.id);
        Ok(result)
    }
}

/// Cues that were computed anew from the same cue of a song keep the id they had in the
/// `old` mix, given with their present place. Mixes that contain this one know them by it.
pub(crate) fn keep_ids<'a>(
    new: &mut [LaserCue],
    old: impl IntoIterator<Item = (&'a LaserCue, f64)>,
) {
    let mut waiting: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, cue) in new.iter().enumerate() {
        if let Some(origin) = cue.origin.filter(|o| !o.edited) {
            let same = waiting.entry((origin.song, origin.cue)).or_default();
            same.push(i);
        }
    }
    for (cue, beat) in old {
        let same = cue
            .origin
            .and_then(|o| waiting.get_mut(&(o.song, o.cue)))
            .filter(|same| !same.is_empty());
        let Some(same) = same else { continue };
        // There are several if the mix plays the song more than once.
        let away = |i: &usize| (new[*i].start_beat - beat).abs();
        let nearest = (0..same.len()).min_by(|a, b| away(&same[*a]).total_cmp(&away(&same[*b])));
        if let Some(at) = nearest {
            new[same.swap_remove(at)].id = cue.id;
        }
    }
}

const NO_TEMPO: ModelError = ModelError::NotFound("tempo map");

/// In beats. Less than this in front of a bar line is not a bar of its own.
const HAIR: f64 = 0.05;

/// Beats since the last bar line, or a hair less than zero in front of one.
fn place_in_bar(meter: MeterChange, beat: f64) -> f64 {
    let bar = meter.beats_per_bar();
    let place = (beat - meter.beat).rem_euclid(bar);
    if place > bar - HAIR {
        place - bar
    } else {
        place
    }
}

/// The later one counts if two are too close to each other for a [`TempoMap`].
fn push_meter(meters: &mut Vec<MeterChange>, meter: MeterChange) {
    while meters.last().is_some_and(|m| meter.beat - m.beat <= 0.5) {
        meters.pop();
    }
    meters.push(meter);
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
    use crate::{Command, History, ShapeId};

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
    fn songs_play_at_the_chosen_tempo() {
        let (a, b) = (song(120.0), song(180.0));
        let songs = [&a, &b];
        let mut mix = Mix::of_whole_songs(&songs, 4).unwrap();
        let start = mix.starts(&maps(&songs))[1];
        mix.parts[1].speed = 120.0 / 180.0;
        let map = mix.tempo_map(&maps(&songs)).unwrap();
        // The beats stay, only the time between them changes.
        assert_eq!(mix.starts(&maps(&songs))[1], start);
        for time_s in [10.0, map.time_at(start + 5.0), map.time_at(start + 50.0)] {
            assert!((map.bpm_at(time_s) - 120.0).abs() < 1e-6);
        }
        for wrong in [0.0, 3.0, f64::NAN] {
            mix.parts[1].speed = wrong;
            assert!(mix.validate().is_err());
        }
    }

    #[test]
    fn layers_move_with_the_song_below() {
        let (a, b) = (song(120.0), song(120.0));
        let songs = [&a, &b];
        let mut mix = Mix::of_whole_songs(&songs, 4).unwrap();
        let layer = MixLayer {
            song: a.id,
            at_beat: 40.0,
            from_beat: 8.0,
            length_beats: 16.0,
            pace: 0.5,
            volume: 0.8,
            stems: vec![Stem::Vocals].into(),
            fade_beats: 4.0,
        };
        mix.parts[1].layers = vec![
            layer.clone(),
            // Reaches beyond the end of the mix.
            MixLayer {
                at_beat: mix.parts[1].length_beats - 4.0,
                ..layer.clone()
            },
        ];
        // Begins before the mix does.
        mix.parts[0].layers = vec![MixLayer {
            at_beat: -5.0,
            ..layer.clone()
        }];
        mix.validate().unwrap();
        let starts = mix.starts(&maps(&songs));
        let placed = mix.placed_layers(&starts);
        let first = starts[0];
        let shift = first - mix.parts[0].from_beat;
        assert_eq!(placed[0].start, first);
        assert!((placed[0].end - (11.0 + shift)).abs() < 1e-9);
        let cut = first - (shift - 5.0);
        assert!((placed[0].from_beat - (8.0 + cut * 0.5)).abs() < 1e-9);
        let on = starts[1] + 40.0;
        assert_eq!((placed[1].start, placed[1].end), (on, on + 16.0));
        assert_eq!(placed[2].end, starts[1] + mix.parts[1].length_beats);
        // Fades in and out.
        let gain = |beat: f64| placed[1].gain(on + beat);
        assert_eq!((gain(-1.0), gain(0.0), gain(8.0)), (0.0, 0.0, 0.8));
        assert!((0.5..0.6).contains(&gain(2.0)) && (0.5..0.6).contains(&gain(14.0)));

        let text = serde_json::to_string(&mix).unwrap();
        assert!(text.contains(r#""stems":["vocals"]"#));
        assert_eq!(serde_json::from_str::<Mix>(&text).unwrap(), mix);
        for wrong in [
            MixLayer {
                length_beats: 0.0,
                ..layer.clone()
            },
            MixLayer {
                pace: 0.0,
                ..layer.clone()
            },
            MixLayer {
                volume: 9.0,
                ..layer.clone()
            },
            MixLayer {
                fade_beats: -1.0,
                ..layer
            },
        ] {
            mix.parts[0].layers = vec![wrong];
            assert!(mix.validate().is_err());
        }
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
        let old = old.replace(",\"speed\":1.0", "");
        let old: Mix = serde_json::from_str(&old.replace(",\"keep_key\":true", "")).unwrap();
        assert!(!old.parts[1].by_stems && old.keep_key);
        assert_eq!(old.parts[1].speed, 1.0);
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

    /// Beats of the mix on which the count begins anew, with the length of the bars.
    fn counts(mix: &Mix, songs: &[&Song]) -> Vec<(f64, f64)> {
        let map = mix.tempo_map(&maps(songs)).unwrap();
        let meters = map.meters().iter();
        meters.map(|m| (m.beat, m.beats_per_bar())).collect()
    }

    fn part(song: &Song, from_beat: f64, length_beats: f64, overlap_beats: f64) -> MixPart {
        MixPart {
            song: song.id,
            from_beat,
            length_beats,
            overlap_beats,
            volume: 1.0,
            speed: 1.0,
            by_stems: false,
            stems: StemSet::ALL,
            layers: Vec::new(),
        }
    }

    /// Like [`song`], with new ones at these beats.
    fn with_ones(bpm: f64, beats: &[f64]) -> Song {
        let mut song = song(bpm);
        for beat in beats {
            let map = song.tempo_map.take().unwrap();
            let time_s = map.time_at(*beat);
            song.tempo_map = Some(map.with_new_one(time_s).unwrap());
        }
        song
    }

    #[test]
    fn new_ones_of_the_songs_count_in_the_mix() {
        let (a, b) = (with_ones(120.0, &[21.0]), with_ones(132.0, &[42.0]));
        let songs = [&a, &b];
        // The first song ends on one of its later bar lines, at 197.
        let mix = Mix::of_whole_songs(&songs, 4).unwrap();
        assert_eq!(mix.parts[0].from_beat + mix.parts[0].length_beats, 197.0);
        // Its pick-up fills the end of bar 1, so everything is one bar later.
        let start = mix.starts(&maps(&songs))[1];
        assert_eq!(start, 197.0 + 4.0 - 16.0);
        let expected = [(0.0, 4.0), (25.0, 4.0), (start + 42.0, 4.0)];
        assert_eq!(counts(&mix, &songs), expected);
        let map = mix.tempo_map(&maps(&songs)).unwrap();
        let one = map.time_at(25.0);
        let in_song = a.tempo_map.as_ref().unwrap().time_at(21.0);
        assert!((one - in_song).abs() < 1e-6);
        assert_eq!(map.bar_at(start).unwrap().beat_in_bar, 0.0);
    }

    #[test]
    fn songs_with_other_bars_begin_to_count_in_the_middle_of_the_transition() {
        let (a, mut b) = (song(120.0), song(120.0));
        let map = b.tempo_map.as_ref().unwrap();
        b.tempo_map = Some(map.with_bars_of(3).unwrap());
        let c = song(120.0);
        let songs = [&a, &b, &c];
        let parts = vec![
            part(&a, 0.0, 64.0, 0.0),
            part(&b, 0.0, 60.0, 12.0),
            part(&c, 8.0, 64.0, 12.0),
        ];
        // The second song starts at 52, the third one at 100. The middle at 106 lies
        // within a bar of the third song, which begins its next one at 108.
        let counted = [(0.0, 4.0), (58.0, 3.0), (108.0, 4.0)];
        assert_eq!(counts(&Mix::new(parts), &songs), counted);
    }

    #[test]
    fn only_the_used_part_of_a_song_counts() {
        let a = with_ones(120.0, &[21.0, 50.0, 95.0]);
        let b = with_ones(120.0, &[6.0, 41.0, 83.0]);
        let songs = [&a, &b];
        // From 30 on the bars of the first song begin at 29, 33, ...
        let parts = vec![part(&a, 30.0, 70.0, 0.0), part(&b, 2.0, 80.0, 16.0)];
        let mix = Mix::new(parts);
        let starts = mix.starts(&maps(&songs));
        assert_eq!(starts, [2.0, 56.0]);
        // The middle of the transition is beat 92 of the first song and 10 of the
        // second one, where a bar begins. So 95 and 6 do not count, nor does 83,
        // which comes after the end.
        let expected = [(1.0, 4.0), (22.0, 4.0), (64.0, 4.0), (95.0, 4.0)];
        assert_eq!(counts(&mix, &songs), expected);
        // Cues stay where they were in earlier versions.
        assert_eq!(starts[0], 30.0 % 4.0);
    }

    #[test]
    fn songs_beside_the_beat_still_have_bar_lines_on_whole_beats() {
        let (a, b) = (song(120.0), with_ones(120.0, &[42.0]));
        let songs = [&a, &b];
        let parts = vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 64.0, 15.75)];
        // The second song starts at 48.25.
        let expected = [(0.0, 4.0), (90.0, 4.0)];
        assert_eq!(counts(&Mix::new(parts), &songs), expected);
    }

    #[test]
    fn songs_that_never_change_the_bars_are_counted_through() {
        let (a, b) = (song(120.0), song(132.0));
        let songs = [&a, &b];
        for overlap in [0.0, 15.0, 15.75, 16.0] {
            let parts = vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 64.0, overlap)];
            assert_eq!(counts(&Mix::new(parts), &songs), [(0.0, 4.0)]);
        }
        // With a new one before it, a song brings its own bar lines along.
        let a = with_ones(120.0, &[21.0]);
        let parts = vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 64.0, 16.0)];
        let expected = [(0.0, 4.0), (21.0, 4.0), (56.0, 4.0)];
        assert_eq!(counts(&Mix::new(parts), &[&a, &b]), expected);
    }

    #[test]
    fn cues_reach_a_mix_whose_beats_were_changed_by_hand() {
        let (mut a, b) = (song(120.0), song(140.0));
        a.cues = vec![LaserCue::new(ShapeId::new(), 60.0, 4.0)];
        let recipe = Mix::of_whole_songs(&[&a, &b], 8).unwrap();
        let grid = recipe.tempo_map(&maps(&[&a, &b])).unwrap();
        let end = recipe.starts(&maps(&[&a, &b]))[1] + recipe.parts[1].length_beats;
        let mut mix = Song::new("Mix", "mix.wav", grid.time_at(end));
        mix.mix = Some(recipe);
        mix.mix_grid = Some(grid.clone());
        // The first song begins on time 0 of the mix.
        let expected_s = a.tempo_map.as_ref().unwrap().time_at(60.0);
        let counted = grid.with_new_one(10.0).unwrap();
        let faster = counted.with_section(1, |s| s.with_tempo_times(2.0));
        let shifted = counted.with_section(0, |s| s.with_one_at(1.0));
        for (map, length) in [
            (counted, 4.0),
            (faster.unwrap(), 8.0),
            (shifted.unwrap(), 4.0),
        ] {
            mix.tempo_map = Some(map.clone());
            // Also if an older version of the program made the mix.
            for mix_grid in [Some(grid.clone()), None] {
                mix.mix_grid = mix_grid;
                let songs = [&a, &b, &mix].map(|s| (s.id, s.clone()));
                let project = Project {
                    songs: songs.into(),
                    ..Project::default()
                };
                let cues = project.mix_with_cues_of(mix.id, a.id).unwrap().cues;
                let from_s = map.time_at(cues[0].start_beat);
                assert!((from_s - expected_s).abs() < 1e-6, "{from_s}");
                assert!((cues[0].length_beats - length).abs() < 1e-6);
            }
        }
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
        assert!(Mix::new(Vec::new()).validate().is_err());
    }

    fn mix_of(title: &str, songs: &[&Song]) -> Song {
        let mix = Mix::of_whole_songs(songs, 4).unwrap();
        Song {
            mix: Some(mix),
            ..Song {
                title: title.into(),
                ..song(120.0)
            }
        }
    }

    fn put(history: &mut History, song: &Song) -> Result<(), ModelError> {
        history.execute(Command::PutSong(Box::new(song.clone())))
    }

    #[test]
    fn mixes_can_be_mixed_but_never_contain_themselves() {
        let (a, b, c) = (song(120.0), song(125.0), song(130.0));
        let inner = mix_of("Inner", &[&a, &b]);
        let outer = mix_of("Outer", &[&inner, &c]);
        let mut h = History::default();
        // Also in this order, as in a library file.
        for song in [&outer, &inner, &a, &b, &c] {
            put(&mut h, song).unwrap();
        }
        let project = h.project();
        assert!(project.plays(outer.id, a.id) && project.plays(outer.id, outer.id));
        assert!(!project.plays(inner.id, c.id));

        let itself = Song {
            mix: mix_of("", &[&a, &inner]).mix,
            ..inner.clone()
        };
        assert!(put(&mut h, &itself).is_err());
        let around = Song {
            mix: mix_of("", &[&a, &outer]).mix,
            ..inner.clone()
        };
        assert!(put(&mut h, &around).is_err());
        let mut above = inner.clone();
        above.mix.as_mut().unwrap().parts[0].layers = vec![MixLayer {
            song: outer.id,
            at_beat: 0.0,
            from_beat: 0.0,
            length_beats: 4.0,
            pace: 1.0,
            volume: 1.0,
            stems: StemSet::ALL,
            fade_beats: 0.0,
        }];
        assert!(put(&mut h, &above).is_err());
        assert_eq!(h.project().songs[&inner.id], inner);
    }

    #[test]
    fn library_is_split_into_songs_and_mixes() {
        let (a, b) = (song(120.0), song(125.0));
        let mix = mix_of("Mix", &[&a, &b]);
        let faster = mix_of("Faster", &[&a]);
        let faster_mix = mix_of("Faster mix", &[&mix]);
        // A finished mix that was imported as a file.
        let mut file = song(128.0);
        let mut h = History::default();
        for song in [&a, &b, &mix, &faster, &faster_mix, &file] {
            put(&mut h, song).unwrap();
        }
        let titles = |h: &History, shelf| -> Vec<String> {
            let songs = h.project().on_shelf(shelf).into_iter();
            songs.map(|s| s.title.clone()).collect()
        };
        assert_eq!(titles(&h, Shelf::Songs), ["120", "125", "128", "Faster"]);
        assert_eq!(titles(&h, Shelf::Mixes), ["Faster mix", "Mix"]);
        file.shelf = Some(Shelf::Mixes);
        put(&mut h, &file).unwrap();
        assert_eq!(titles(&h, Shelf::Mixes), ["128", "Faster mix", "Mix"]);
        h.undo();
        assert_eq!(titles(&h, Shelf::Mixes), ["Faster mix", "Mix"]);
    }

    #[test]
    fn cues_keep_their_ids_when_a_mix_is_computed_again() {
        let mut a = song(120.0);
        a.cues = [8.0, 40.0]
            .map(|beat| LaserCue::new(ShapeId::new(), beat, 4.0))
            .into();
        let b = song(120.0);
        // The first song is heard twice.
        let songs = [&a, &b, &a];
        let computed = || {
            let mut mix = mix_of("Mix", &songs);
            let recipe = mix.mix.as_ref().unwrap();
            mix.tempo_map = Some(recipe.tempo_map(&maps(&songs)).unwrap());
            mix.mix_grid = mix.tempo_map.clone();
            mix.cues = recipe.cues(&songs);
            mix
        };
        let ids = |song: &Song| -> Vec<_> {
            let mut cues: Vec<_> = song.cues.iter().map(|c| (c.start_beat, c.id)).collect();
            cues.sort_by(|a, b| a.0.total_cmp(&b.0));
            cues.into_iter().map(|c| c.1).collect()
        };
        let (old, new) = (computed(), computed());
        assert_eq!(old.cues.len(), 4);
        assert_ne!(ids(&old), ids(&new));
        assert_eq!(ids(&new.with_edits_of(&old, None)), ids(&old));

        let songs = [&a, &b, &old].map(|song| (song.id, song.clone()));
        let project = Project {
            songs: songs.into(),
            ..Project::default()
        };
        let passed_on = project.mix_with_cues_of(old.id, a.id).unwrap();
        assert_eq!(ids(&passed_on), ids(&old));
    }
}
