//! What was changed by hand in the grid of a finished mix, when it is computed anew.
//! Such changes belong to a place in one of the songs, not to a time in the mix.

use crate::{
    CueOrigin, LaserCue, MeterChange, Mix, MixPart, ModelError, RemovedCue, Song, SongId, TempoMap,
    WarpMarker, mix::keep_ids,
};

/// Beats closer than this are the same, or lie on the grid.
const SAME: f64 = 1e-4;

/// A beat of one of the songs. `nth` tells apart several parts with the same song.
#[derive(Clone, Copy, PartialEq)]
struct Place {
    song: SongId,
    nth: usize,
    beat: f64,
}

/// A recipe with the grid that comes out of it.
struct Computed<'a> {
    mix: &'a Mix,
    grid: &'a TempoMap,
    starts: Vec<f64>,
}

impl<'a> Computed<'a> {
    fn new(mix: &'a Mix, grid: &'a TempoMap) -> Self {
        // The first marker is where the first song begins.
        let mut start = grid.markers()[0].beat;
        let next = mix.parts.iter().skip(1).map(|p| p.overlap_beats);
        let overlaps = next.chain([0.0]);
        let starts = mix.parts.iter().zip(overlaps).map(|(part, overlap)| {
            let begins = start;
            start += part.length_beats - overlap;
            begins
        });
        let starts = starts.collect();
        Self { mix, grid, starts }
    }

    /// Up to where a part counts: the middle of the next transition.
    fn limit(&self, part: usize) -> f64 {
        match self.mix.parts.get(part + 1) {
            Some(next) => self.starts[part + 1] + next.overlap_beats / 2.0,
            None => self.end(),
        }
    }

    fn end(&self) -> f64 {
        let last = self.starts.len() - 1;
        self.starts[last] + self.mix.parts[last].length_beats
    }

    /// The song that counts at a beat of the mix.
    fn place(&self, beat: f64) -> Place {
        let before = |part: &usize| self.limit(*part) <= beat + SAME;
        let last = self.starts.len() - 1;
        let part = (0..last).take_while(before).count();
        let song = self.mix.parts[part].song;
        let earlier = self.mix.parts[..part].iter().filter(|p| p.song == song);
        Place {
            song,
            nth: earlier.count(),
            beat: beat - self.starts[part] + self.mix.parts[part].from_beat,
        }
    }

    /// Where a place lies in this mix. `None` if it is cut off, or if the next song
    /// has taken over by then.
    fn beat_of(&self, place: Place) -> Option<f64> {
        let in_part = |(i, part): (usize, &MixPart)| {
            let beat = place.beat - part.from_beat + self.starts[i];
            (beat >= self.starts[i] - SAME && beat < self.limit(i) - SAME).then_some(beat)
        };
        let parts = self.mix.parts.iter().enumerate();
        let mut parts = parts.filter(|p| p.1.song == place.song);
        // A song that was cut in the meantime has the place in another part.
        let same = parts.clone().nth(place.nth).and_then(in_part);
        same.or_else(|| parts.find_map(in_part))
    }

    fn is_like(&self, other: &Self) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        let (a, b) = (self.grid, other.grid);
        self.mix.parts.len() == other.mix.parts.len()
            && a.markers().len() == b.markers().len()
            && a.meters().len() == b.meters().len()
            && self.mix.parts.iter().zip(&other.mix.parts).all(|(a, b)| {
                a.song == b.song
                    && near(a.from_beat, b.from_beat)
                    && near(a.length_beats, b.length_beats)
                    && near(a.overlap_beats, b.overlap_beats)
            })
            && a.markers()
                .iter()
                .zip(b.markers())
                .all(|(a, b)| near(a.beat, b.beat) && near(a.time_s, b.time_s))
            && a.meters()
                .iter()
                .zip(b.meters())
                .all(|(a, b)| near(a.beat, b.beat) && same_bars(a, b))
    }
}

impl Song {
    /// `self` is a mix that was just computed, `old` the same mix from before. Takes
    /// over the cues and dimmers made or changed in the old mix itself and all that was changed
    /// by hand in its grid. Changes in what is no longer played are dropped.
    ///
    /// `guess` is what the old recipe gives today. Mixes from before
    /// [`Song::mix_grid`] existed need it.
    pub fn with_edits_of(&self, old: &Song, guess: Option<TempoMap>) -> Self {
        let grids = self.tempo_map.as_ref().zip(old.tempo_map.as_ref());
        let recipes = self.mix.as_ref().zip(old.mix.as_ref());
        let (Some((grid, edited)), Some((mix, old_mix))) = (grids, recipes) else {
            return self.clone().with_cues_of(old, |beat| beat);
        };
        let known = old.mix_grid.is_some();
        let old_grid = old.rendered_grid(guess).unwrap_or_else(|| edited.clone());
        let old_mix = Computed::new(old_mix, &old_grid);
        let new = Computed::new(mix, grid);
        if known && new.is_like(&old_mix) {
            let song = self.with_grid(edited.clone(), true);
            return song.with_cues_of(old, |beat| beat);
        }
        let change = Change {
            old: old_mix,
            edited,
            known,
            new,
        };
        // Impossible grids do not come up, but the mix is worth more than its bars.
        let result = change.grid().unwrap_or_else(|_| grid.clone());
        let song = self.with_grid(result.clone(), true);
        song.with_cues_of(old, |beat| {
            let from_s = edited.time_at(beat);
            let beat = result.beat_at(change.time(from_s).unwrap_or(from_s));
            let tidy = (beat * 4.0).round() / 4.0;
            let is_tidy = (beat - tidy).abs() < 1e-6;
            if is_tidy { tidy } else { beat }
        })
    }

    /// Takes over all that was done to the cues and dimmers of the old mix by hand. `place` tells
    /// where a beat of it is now.
    fn with_cues_of(mut self, old: &Song, place: impl Fn(f64) -> f64) -> Self {
        let parts = self.mix.iter().flat_map(|mix| &mix.parts);
        let songs: Vec<_> = parts.map(|p| p.song).collect();
        let is_played = |origin: &CueOrigin| songs.contains(&origin.song);
        for removed in &old.removed_cues {
            let beat = place(removed.beat);
            if is_played(&removed.origin) {
                self.drop_nearest(removed.origin, beat);
            }
            self.removed_cues.push(RemovedCue { beat, ..*removed });
        }
        let by_hand = |cue: &&LaserCue| cue.origin.is_none_or(|o| o.edited && is_played(&o));
        let by_hand = old.cues.iter().filter(by_hand).map(|cue| LaserCue {
            start_beat: place(cue.start_beat),
            ..cue.clone()
        });
        let by_hand: Vec<_> = by_hand.collect();
        for cue in &by_hand {
            if let Some(origin) = cue.origin {
                self.drop_nearest(origin, cue.start_beat);
            }
        }
        let computed = old.cues.iter();
        let computed = computed.filter(|cue| cue.origin.is_some_and(|o| !o.edited));
        keep_ids(&mut self.cues, computed.map(|c| (c, place(c.start_beat))));
        self.cues.extend(by_hand);
        self.keep_dimmers_of(old, place);
        self
    }

    /// Takes out the computed cue with this origin. There are several if the mix
    /// plays the song more than once.
    fn drop_nearest(&mut self, origin: CueOrigin, beat: f64) {
        let same = |cue: &LaserCue| {
            let its = cue.origin.filter(|its| !its.edited);
            its.is_some_and(|its| (its.song, its.cue) == (origin.song, origin.cue))
        };
        let away = |cue: &LaserCue| (cue.start_beat - beat).abs();
        let cues = self.cues.iter().enumerate().filter(|(_, cue)| same(cue));
        let nearest = cues.min_by(|a, b| away(a.1).total_cmp(&away(b.1)));
        if let Some((at, _)) = nearest {
            self.cues.remove(at);
        }
    }

    /// The grid that a mix was rendered with. `guess` is what its recipe gives today,
    /// for mixes from before [`Song::mix_grid`] existed.
    pub(crate) fn rendered_grid(&self, guess: Option<TempoMap>) -> Option<TempoMap> {
        self.mix_grid.clone().or_else(|| {
            let edited = self.tempo_map.as_ref()?;
            Some(likely_grid(self.mix.as_ref()?, edited, guess, self))
        })
    }
}

/// The grid that an old mix was rendered with, if nobody wrote it down. Bars that
/// it does not have are then not taken as removed by hand.
fn likely_grid(mix: &Mix, edited: &TempoMap, guess: Option<TempoMap>, old: &Song) -> TempoMap {
    // Its songs may have got another tempo since.
    let fits = |guess: &TempoMap| {
        let end = Computed::new(mix, guess).end();
        (guess.time_at(end) - old.duration_s).abs() < 0.05
    };
    let grid = guess.filter(fits).unwrap_or_else(|| edited.clone());
    let first = edited.meters()[0];
    let beat = grid.beat_at(edited.time_at(first.beat)).round();
    let meters = vec![MeterChange { beat, ..first }];
    let markers = grid.markers().to_vec();
    TempoMap::new(markers, grid.tail_bpm(), meters).unwrap_or(grid)
}

fn same_bars(a: &MeterChange, b: &MeterChange) -> bool {
    (a.numerator, a.denominator) == (b.numerator, b.denominator)
}

/// From one computed grid to the next, with the changes made by hand in between.
struct Change<'a> {
    old: Computed<'a>,
    edited: &'a TempoMap,
    /// Whether `old` is what the mix was really rendered with.
    known: bool,
    new: Computed<'a>,
}

/// How a section of the old mix came about.
#[derive(Clone, Copy, PartialEq)]
enum Section {
    /// From the songs.
    Computed,
    /// Counted by hand, on the beats of the songs.
    Counted,
    /// Its beats were moved or have another tempo.
    Moved,
}

/// Beats that were moved by hand, at their new times.
struct Stretch {
    meter: MeterChange,
    markers: Vec<WarpMarker>,
    end_s: f64,
}

impl Change<'_> {
    /// When the music from a moment of the old mix is played in the new one.
    fn time(&self, old_s: f64) -> Option<f64> {
        let beat = self.new_beat(self.old.grid.beat_at(old_s))?;
        Some(self.new.grid.time_at(beat))
    }

    fn new_beat(&self, old_beat: f64) -> Option<f64> {
        self.new.beat_of(self.old.place(old_beat))
    }

    /// Beat of the old computed grid at a beat of the edited one.
    fn computed(&self, edited: f64) -> f64 {
        self.old.grid.beat_at(self.edited.time_at(edited))
    }

    /// The whole beats of an edited section that are played.
    fn beats(&self, section: usize) -> impl Iterator<Item = f64> {
        let first = self.edited.meters()[section].beat;
        let begin = self.edited.beat_at(0.0);
        // Only the first section may begin before its bar 1.
        let least = if section == 0 { f64::MIN } else { 0.0 };
        let from = first + (begin - first - SAME).ceil().max(least);
        let end_s = self.old.grid.time_at(self.old.end());
        let end = self.edited.beat_at(end_s);
        let next = self.edited.meters().get(section + 1);
        let to = next.map_or(end, |next| next.beat.min(end)) - SAME;
        (0u32..)
            .map(move |i| from + f64::from(i))
            .take_while(move |b| *b < to)
    }

    fn section(&self, section: usize) -> Section {
        let mut before = None;
        for beat in self.beats(section) {
            let at = self.computed(beat);
            let follows = before.is_none_or(|b: f64| (at - b - 1.0).abs() < SAME);
            if (at - at.round()).abs() > SAME || !follows {
                return Section::Moved;
            }
            before = Some(at.round());
        }
        let meter = &self.edited.meters()[section];
        let at = self.computed(meter.beat);
        let computed = self.old.grid.meters();
        let is_computed = if section == 0 {
            let place = (at - computed[0].beat).rem_euclid(meter.beats_per_bar());
            same_bars(meter, &computed[0]) && place.min(meter.beats_per_bar() - place) < SAME
        } else {
            let mut others = computed[1..].iter();
            others.any(|m| same_bars(m, meter) && (m.beat - at).abs() < SAME)
        };
        if is_computed {
            Section::Computed
        } else {
            Section::Counted
        }
    }

    fn grid(&self) -> Result<TempoMap, ModelError> {
        let sections: Vec<_> = (0..self.edited.meters().len())
            .map(|i| self.section(i))
            .collect();
        let mut meters = self.new.grid.meters().to_vec();
        let mut nth = 0;
        meters.retain(|meter| {
            nth += 1;
            nth == 1 || self.keeps(meter, &sections)
        });
        for (i, section) in sections.iter().enumerate() {
            if *section == Section::Counted {
                self.count(i, &mut meters);
            }
        }
        let new = self.new.grid;
        let with = |meters| TempoMap::new(new.markers().to_vec(), new.tail_bpm(), meters);
        let moved = (0..sections.len()).filter(|i| sections[*i] == Section::Moved);
        let stretches: Vec<_> = moved.flat_map(|i| self.stretches(i)).collect();
        let counted = with(meters.clone())?;
        if stretches.is_empty() {
            return Ok(counted);
        }

        // The computed grid goes on where the moved beats end, unless something else
        // begins there.
        let end_s = new.time_at(self.new.end());
        for stretch in &stretches {
            let line = counted.next_bar_line(new.beat_at(stretch.end_s) - 0.5);
            let line_s = new.time_at(line);
            let bar_s = new.time_at(line + 4.0) - line_s;
            let follows = |s: &Stretch| {
                let from_s = s.markers[0].time_s;
                from_s > stretch.markers[0].time_s && from_s < line_s + bar_s
            };
            if line_s < end_s - bar_s / 4.0 && !stretches.iter().any(follows) {
                let meter = counted.meter_at(line);
                insert(
                    &mut meters,
                    MeterChange {
                        beat: line,
                        ..meter
                    },
                );
            }
        }
        let half_s = |beat: f64| new.time_at(beat + 0.5) - new.time_at(beat);
        let mut all = Vec::new();
        for map in with(meters)?.sections()? {
            let start = map.markers()[0];
            let covered = |s: &Stretch| {
                let from_s = s.markers[0].time_s - half_s(start.beat);
                (from_s..s.end_s - half_s(start.beat)).contains(&start.time_s)
            };
            if !stretches.iter().any(covered) {
                all.push(map);
            }
        }
        for stretch in stretches {
            all.push(stretch.map()?);
        }
        all.sort_by(|a, b| {
            let start_s = |map: &TempoMap| map.markers()[0].time_s;
            start_s(a).total_cmp(&start_s(b))
        });
        TempoMap::join(all)
    }

    /// Whether a time signature of the new computed grid counts. It does not where
    /// the old mix was counted differently by hand at the same place.
    fn keeps(&self, meter: &MeterChange, sections: &[Section]) -> bool {
        let place = self.new.place(meter.beat);
        let parts = self.old.mix.parts.iter().zip(&self.old.starts);
        let mut parts = parts.filter(|(part, _)| part.song == place.song);
        let Some((part, start)) = parts.nth(place.nth) else {
            return true; // A new song.
        };
        let old = place.beat - part.from_beat + start;
        let edited = self.edited.beat_at(self.old.grid.time_at(old));
        let is_near = |beat: f64| move |m: &MeterChange| (m.beat - beat).abs() < 0.5;
        if self.edited.meters().iter().any(is_near(edited)) {
            return true;
        }
        let by_hand = sections[self.edited.section_of(edited)] != Section::Computed;
        let removed = self.known && self.old.grid.meters()[1..].iter().any(is_near(old));
        !by_hand && !removed
    }

    /// Puts a section that only counts anew at its place among the others.
    fn count(&self, section: usize, meters: &mut Vec<MeterChange>) {
        let meter = self.edited.meters()[section];
        // The first section may begin in front of the music.
        let line = if section == 0 {
            self.edited.next_bar_line(self.edited.beat_at(0.0))
        } else {
            meter.beat
        };
        let Some(beat) = self.new_beat(self.computed(line)).map(f64::round) else {
            return;
        };
        if section == 0 && self.old.mix.parts[0].song == self.new.mix.parts[0].song {
            let bar = meter.beats_per_bar();
            let start = self.new.starts[0];
            let beat = beat - ((beat - start) / bar - SAME).ceil() * bar;
            meters[0] = MeterChange { beat, ..meter };
        } else {
            insert(meters, MeterChange { beat, ..meter });
        }
    }

    /// The moved beats of a section at their places in the new mix. Where songs were
    /// moved against each other, it falls apart.
    fn stretches(&self, section: usize) -> Vec<Stretch> {
        let meter = self.edited.meters()[section];
        let mut stretches: Vec<Stretch> = Vec::new();
        // Old and new time of the beat before, if it is still played.
        let mut before: Option<(f64, f64)> = None;
        for beat in self.beats(section) {
            let old_s = self.edited.time_at(beat);
            let new_s = self.time(old_s);
            let step_s = self.edited.time_at(beat + 1.0) - old_s;
            let follows = before.zip(new_s).is_some_and(|((old, new), new_s)| {
                (0.8..1.25).contains(&((new_s - new) / (old_s - old)))
            });
            before = new_s.map(|new_s| (old_s, new_s));
            let Some(time_s) = new_s else { continue };
            let marker = WarpMarker { beat, time_s };
            match stretches.last_mut() {
                Some(stretch) if follows => {
                    stretch.markers.push(marker);
                    stretch.end_s = time_s + step_s;
                }
                _ => {
                    let line = self.edited.last_bar_line(beat);
                    let at_start = section == 0 && time_s < step_s;
                    if (line - beat).abs() < SAME || at_start {
                        stretches.push(Stretch {
                            meter: MeterChange {
                                beat: line,
                                ..meter
                            },
                            markers: vec![marker],
                            end_s: time_s + step_s,
                        });
                    } else {
                        before = None;
                    }
                }
            }
        }
        stretches
    }
}

impl Stretch {
    /// Without the markers between which the tempo does not change.
    fn map(self) -> Result<TempoMap, ModelError> {
        let step = |pair: &[WarpMarker]| pair[1].time_s - pair[0].time_s;
        let mut markers = vec![self.markers[0]];
        for three in self.markers.windows(3) {
            let from = markers[markers.len() - 1];
            let expected = (three[1].time_s - from.time_s) / (three[1].beat - from.beat);
            if (step(&three[1..]) - expected).abs() > 1e-7 {
                markers.push(three[1]);
            }
        }
        // The last beat may only fill the gap to what comes next.
        let last = self.markers.len() - 1;
        let step_s = match last {
            0 => self.end_s - self.markers[0].time_s,
            _ => step(&self.markers[last - 1..]),
        };
        let tail_bpm = 60.0 / step_s;
        TempoMap::new(markers, tail_bpm, vec![self.meter])
    }
}

/// Takes the place of what is less than a beat away.
fn insert(meters: &mut Vec<MeterChange>, meter: MeterChange) {
    meters.retain(|m| (m.beat - meter.beat).abs() > 0.5);
    let at = meters.partition_point(|m| m.beat < meter.beat);
    meters.insert(at, meter);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LaserCue, ShapeId};

    /// 100 s with a "one" at 0.5 s.
    fn song(bpm: f64, beats: u8) -> Song {
        let mut song = Song::new(format!("{bpm}"), "a.wav", 100.0);
        let map = TempoMap::constant(bpm, 0.5).unwrap();
        song.tempo_map = Some(map.with_bars_of(beats).unwrap());
        song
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
            stems: Default::default(),
            layers: Vec::new(),
        }
    }

    fn computed(songs: &[&Song], parts: Vec<MixPart>) -> Song {
        let mix = Mix::new(parts);
        let map = |part: &MixPart| {
            let song = songs.iter().find(|s| s.id == part.song).unwrap();
            song.tempo_map.as_ref().unwrap()
        };
        let maps: Vec<_> = mix.parts.iter().map(map).collect();
        let grid = mix.tempo_map(&maps).unwrap();
        let end = Computed::new(&mix, &grid).end();
        let mut song = Song::new("Mix", "mix.wav", grid.time_at(end));
        song.mix_grid = Some(grid.clone());
        song.tempo_map = Some(grid);
        song.mix = Some(mix);
        song
    }

    fn map(song: &Song) -> &TempoMap {
        song.tempo_map.as_ref().unwrap()
    }

    /// `mix` with another grid and a cue of its own at `beat` of it.
    fn edited(mix: &Song, grid: TempoMap, beat: f64) -> Song {
        let mut mix = mix.clone();
        mix.tempo_map = Some(grid);
        mix.cues.push(LaserCue::new(ShapeId::new(), beat, 2.0));
        mix
    }

    /// Beat of the second song at a moment of a mix of two.
    fn in_second_song(mix: &Song, time_s: f64) -> f64 {
        let recipe = mix.mix.as_ref().unwrap();
        let grid = mix.mix_grid.as_ref().unwrap();
        let starts = Computed::new(recipe, grid).starts;
        grid.beat_at(time_s) - starts[1] + recipe.parts[1].from_beat
    }

    fn ones(mix: &Song) -> Vec<f64> {
        map(mix).meters().iter().map(|m| m.beat).collect()
    }

    #[test]
    fn mix_computed_again_unchanged_stays_as_it_was() {
        let (a, b) = (song(120.0, 4), song(132.0, 4));
        let parts = vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 96.0, 16.0)];
        let new = computed(&[&a, &b], parts);
        let grid = map(&new);
        let counted = grid.with_new_one(grid.time_at(90.0)).unwrap();
        let moved = counted.with_section(1, |s| s.moved(0.05)).unwrap();
        let faster = moved.with_section(1, |s| s.with_tempo_times(2.0)).unwrap();
        for grid in [counted, moved, faster] {
            let old = edited(&new, grid, 91.5);
            let again = new.with_edits_of(&old, None);
            assert_eq!(again.tempo_map, old.tempo_map);
            assert_eq!(again.cues, old.cues);
            assert_eq!(again.mix_grid, new.mix_grid);
        }
    }

    #[test]
    fn new_one_keeps_its_place_in_the_song() {
        let (a, b) = (song(120.0, 4), song(132.0, 4));
        let parts = |overlap| vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 96.0, overlap)];
        let new = computed(&[&a, &b], parts(16.0));
        // Beat 42 of the second song, which starts at 48.
        let grid = map(&new).with_new_one(map(&new).time_at(90.0)).unwrap();
        let old = edited(&new, grid, 91.5);
        // Also if a mix from before does not know what it was rendered with.
        let mut unknown = old.clone();
        unknown.mix_grid = None;
        for overlap in [0.0, 4.0, 7.0, 24.0, 32.0] {
            let new = computed(&[&a, &b], parts(overlap));
            let guess = old.mix_grid.clone();
            for (old, guess) in [(&old, None), (&unknown, guess), (&unknown, None)] {
                let again = new.with_edits_of(old, guess);
                let one = 64.0 - overlap + 42.0;
                assert_eq!(ones(&again), [0.0, one], "{overlap}");
                let place = in_second_song(&again, map(&again).time_at(one));
                assert!((place - 42.0).abs() < 1e-6);
                // The cue made in the mix as well.
                assert_eq!(again.cues[0].start_beat, one + 1.5);
                assert_eq!(map(&again).markers(), map(&new).markers());
            }
        }
    }

    #[test]
    fn cues_of_the_songs_stay_as_they_were_changed_in_the_mix() {
        let (mut a, mut b) = (song(120.0, 4), song(132.0, 4));
        let cue = |beat| LaserCue::new(ShapeId::new(), beat, 4.0);
        a.cues = vec![cue(8.0), cue(16.0)];
        b.cues = vec![cue(40.0)];
        // The first song is played twice.
        let mix = |overlap| {
            let parts = vec![
                part(&a, 0.0, 64.0, 0.0),
                part(&b, 0.0, 96.0, overlap),
                part(&a, 0.0, 64.0, 0.0),
            ];
            let mut song = computed(&[&a, &b], parts);
            let recipe = song.mix.clone().unwrap();
            song.cues = recipe.cues(&[&a, &b, &a]);
            song
        };
        let places = |song: &Song| {
            let mut places: Vec<_> = song.cues.iter().map(|c| c.start_beat).collect();
            places.sort_by(f64::total_cmp);
            places
        };
        let mut old = mix(16.0);
        assert_eq!(places(&old), [8.0, 16.0, 88.0, 152.0, 160.0]);
        let at = |song: &Song, beat| {
            let mut cues = song.cues.iter();
            cues.find(|c| c.start_beat == beat).unwrap().clone()
        };
        // One is moved, one gets another length, one is deleted.
        let moved = LaserCue {
            start_beat: 10.0,
            ..at(&old, 8.0).edited()
        };
        let longer = LaserCue {
            length_beats: 7.0,
            ..at(&old, 88.0).edited()
        };
        let deleted = at(&old, 160.0).id;
        for cue in [&moved, &longer] {
            let slot = old.cues.iter_mut().find(|c| c.id == cue.id).unwrap();
            slot.clone_from(cue);
        }
        let mut history = crate::History::new(crate::Project::default());
        let shapes = old.cues.iter().map(|c| crate::Shape {
            id: c.shape,
            ..crate::Shape::new(
                "Strahl",
                vec![crate::VectorPath {
                    color: crate::Color::new(1.0, 1.0, 1.0),
                    geometry: crate::Geometry::Circle {
                        center: crate::Point::default(),
                        radius: 0.5,
                    },
                }],
            )
        });
        for shape in shapes.collect::<Vec<_>>() {
            history.execute(crate::Command::PutShape(shape)).unwrap();
        }
        let put = crate::Command::PutSong(Box::new(old.clone()));
        history.execute(put).unwrap();
        history.execute(old.command_without_cue(deleted)).unwrap();
        let old = history.project().songs[&old.id].clone();

        let again = mix(16.0).with_edits_of(&old, None);
        assert_eq!(places(&again), [10.0, 16.0, 88.0, 152.0]);
        assert_eq!(at(&again, 88.0).length_beats, 7.0);
        // Also a second time, with another transition.
        let again = mix(8.0).with_edits_of(&again, None);
        assert_eq!(places(&again), [10.0, 16.0, 96.0, 160.0]);
        assert_eq!(
            at(&again, 96.0),
            LaserCue {
                start_beat: 96.0,
                ..longer
            }
        );
        // Without the song its cues are gone as well.
        let parts = vec![part(&a, 0.0, 64.0, 0.0)];
        let mut alone = computed(&[&a], parts);
        alone.cues = alone.mix.clone().unwrap().cues(&[&a]);
        assert_eq!(places(&alone.with_edits_of(&again, None)), [10.0]);
    }

    #[test]
    fn new_one_goes_with_the_music_it_belongs_to() {
        let (a, b, c) = (song(120.0, 4), song(120.0, 4), song(120.0, 3));
        let songs = [&a, &b, &c];
        let new = computed(
            &songs,
            vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 96.0, 16.0)],
        );
        let grid = map(&new).with_new_one(map(&new).time_at(90.0)).unwrap();
        let old = edited(&new, grid, 10.0);
        let again = |parts| ones(&computed(&songs, parts).with_edits_of(&old, None));
        // Cut off at the end, at the beginning, and with the whole song.
        let first = || part(&a, 0.0, 64.0, 0.0);
        assert_eq!(again(vec![first(), part(&b, 0.0, 40.0, 16.0)]), [0.0]);
        assert_eq!(again(vec![first(), part(&b, 44.0, 40.0, 16.0)]), [0.0]);
        assert_eq!(again(vec![first()]), [0.0]);
        // Now the song comes first, and the next one has bars of its own.
        let parts = vec![part(&b, 0.0, 96.0, 0.0), part(&c, 0.0, 60.0, 0.0)];
        assert_eq!(again(parts), [0.0, 42.0, 96.0]);
        // It still counts when the transition reaches beyond it.
        let parts = vec![first(), part(&b, 36.0, 60.0, 16.0)];
        assert_eq!(again(parts), [0.0, 48.0 + 6.0]);
    }

    #[test]
    fn other_changes_of_the_count_stay_as_well() {
        let (a, mut b) = (song(120.0, 4), song(120.0, 4));
        b.tempo_map = Some(map(&b).with_new_one(map(&b).time_at(42.0)).unwrap());
        let parts = |overlap| vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 96.0, overlap)];
        let new = computed(&[&a, &b], parts(16.0));
        assert_eq!(ones(&new), [0.0, 90.0]);
        let longer = computed(&[&a, &b], parts(24.0));
        assert_eq!(ones(&longer), [0.0, 82.0]);
        // The one of the song was removed in the mix.
        let removed = map(&new).without_section(1).unwrap();
        let again = longer.with_edits_of(&edited(&new, removed, 1.0), None);
        assert_eq!(ones(&again), [0.0]);
        // It got other bars.
        let bars = map(&new).with_section(1, |s| s.with_bars_of(3)).unwrap();
        let again = longer.with_edits_of(&edited(&new, bars, 1.0), None);
        assert_eq!(ones(&again), [0.0, 82.0]);
        assert_eq!(map(&again).meters()[1].numerator, 3);
        // The whole mix counts from another beat.
        let shifted = map(&new).with_section(0, |s| s.with_one_at(1.0)).unwrap();
        let old = edited(&new, shifted, 1.0);
        let again = longer.with_edits_of(&old, None);
        for time_s in [1.0, 11.0, 60.0] {
            let bar = |mix: &Song, time_s| {
                let at = map(mix).bar_at(map(mix).beat_at(time_s) + 0.01);
                at.map(|at| at.beat_in_bar.floor())
            };
            let later = if time_s > 30.0 { -4.0 } else { 0.0 };
            assert_eq!(bar(&again, time_s + later), bar(&old, time_s), "{time_s}");
        }
    }

    #[test]
    fn moved_beats_stay_at_the_music() {
        let (a, b) = (song(120.0, 4), song(132.0, 4));
        let parts = |overlap| vec![part(&a, 0.0, 64.0, 0.0), part(&b, 0.0, 96.0, overlap)];
        let new = computed(&[&a, &b], parts(16.0));
        let grid = map(&new).with_new_one(map(&new).time_at(90.0)).unwrap();
        let moved = grid.with_section(1, |s| s.moved(0.1)).unwrap();
        let faster = moved.with_section(1, |s| s.with_tempo_times(2.0)).unwrap();
        for (grid, bpm) in [(moved, 132.0), (faster, 264.0)] {
            let one_s = grid.time_at(grid.meters()[1].beat);
            let old = edited(&new, grid, 100.0);
            let place = in_second_song(&new, one_s);
            let cue = in_second_song(&new, map(&old).time_at(100.0));
            for overlap in [8.0, 24.0] {
                let longer = computed(&[&a, &b], parts(overlap));
                let again = longer.with_edits_of(&old, None);
                assert_eq!(map(&again).meters().len(), 2);
                let one_s = map(&again).time_at(map(&again).meters()[1].beat);
                assert!((in_second_song(&again, one_s) - place).abs() < 1e-4);
                assert!((map(&again).bpm_at(one_s + 5.0) - bpm).abs() < 1e-3);
                let cue_s = map(&again).time_at(again.cues[0].start_beat);
                assert!((in_second_song(&again, cue_s) - cue).abs() < 1e-4);
            }
        }
    }

    /// Every edit survives the long way as well, not only by keeping the old grid.
    #[test]
    fn nothing_is_lost_on_the_way() {
        let songs = [song(120.0, 4), song(128.0, 3), song(140.0, 4)];
        let [a, b, c] = &songs;
        let mut state = 7u64;
        let mut random = |most: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) % most
        };
        for round in 0..300 {
            let mut parts = vec![
                part(a, 0.0, 64.0, 0.0),
                part(b, 3.0, 60.0, random(5) as f64 * 4.0),
                part(c, 0.0, 64.0, random(5) as f64 * 4.0),
            ];
            let new = computed(&songs.each_ref(), parts.clone());
            let mut grid = map(&new).clone();
            for _ in 0..=random(3) {
                let time_s = 3.0 + random(700) as f64 / 10.0;
                let Ok(next) = grid.with_new_one(time_s) else {
                    continue;
                };
                grid = next;
                let section = grid.section_at(time_s);
                let changed = match random(4) {
                    0 => grid.with_section(section, |s| s.moved(0.03)),
                    1 => grid.with_section(section, |s| s.with_bars_of(3)),
                    2 => grid.with_section(section, |s| s.with_tempo_times(2.0)),
                    _ => Ok(grid.clone()),
                };
                grid = changed.unwrap_or(grid);
            }
            let change = Change {
                old: Computed::new(new.mix.as_ref().unwrap(), map(&new)),
                edited: &grid,
                known: true,
                new: Computed::new(new.mix.as_ref().unwrap(), map(&new)),
            };
            let again = change.grid().unwrap();
            let end_s = new.duration_s - 2.0;
            for i in 0..100 {
                let time_s = end_s * f64::from(i) / 100.0;
                let at = |grid: &TempoMap| {
                    let at = grid.bar_at(grid.beat_at(time_s) + 1e-3);
                    // Moved beats may begin after the music.
                    at.map_or((0, 0.0), |at| (at.bar, at.beat_in_bar))
                };
                let (old, new) = (at(&grid), at(&again));
                assert_eq!(old.0, new.0, "{round}, {time_s}: {grid:?} {again:?}");
                assert!((old.1 - new.1).abs() < 0.02, "{round}, {time_s}");
            }
            // Any other recipe at least gives a grid.
            let old = edited(&new, grid, random(100) as f64);
            parts[1].overlap_beats = random(5) as f64 * 5.0;
            parts[2].from_beat = random(20) as f64;
            let (i, j) = (random(3) as usize, random(3) as usize);
            parts.swap(i, j);
            let new = computed(&songs.each_ref(), parts);
            let grid = map(&new).clone();
            let change = Change {
                old: Computed::new(old.mix.as_ref().unwrap(), old.mix_grid.as_ref().unwrap()),
                edited: map(&old),
                known: true,
                new: Computed::new(new.mix.as_ref().unwrap(), &grid),
            };
            assert!(change.grid().is_ok(), "{round}");
        }
    }
}
