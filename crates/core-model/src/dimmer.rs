use serde::{Deserialize, Serialize};

use crate::{
    CurvePoint, InterfaceId, Mix, ModelError, Song, TempoMap, curve_at, ensure, stems::check_points,
};

/// How bright one interface is in the course of a song, from 0 to 1, with straight
/// lines between the points. In front of the first and behind the last it stands
/// still. Applies to all that the interface shows while the song is loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DimmerCurve {
    pub interface: InterfaceId,
    /// In order. None at all means full brightness.
    pub points: Vec<CurvePoint>,
    /// It was changed in the mix, which then keeps it when it is computed again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_hand: bool,
}

impl DimmerCurve {
    /// With the points in seconds, as pairs of time and value.
    pub fn in_seconds(&self, map: &TempoMap) -> Vec<(f64, f32)> {
        let points = self.points.iter();
        points.map(|p| (map.time_at(p.beat), p.value)).collect()
    }

    fn value_at(&self, beat: f64) -> f32 {
        let points: Vec<_> = self.points.iter().map(|p| (p.beat, p.value)).collect();
        curve_at(&points, beat).unwrap_or(1.0)
    }

    pub(crate) fn validate(&self) -> Result<(), ModelError> {
        check_points(&self.points, (0.0, 1.0), "dimmer curve")
    }
}

pub(crate) fn validate(curves: &[DimmerCurve]) -> Result<(), ModelError> {
    let is_first = |(i, curve): (usize, &DimmerCurve)| {
        curves[..i].iter().all(|c| c.interface != curve.interface)
    };
    ensure(
        curves.iter().enumerate().all(is_first),
        "dimmer curve",
        "there is more than one for an interface",
    )?;
    curves.iter().try_for_each(DimmerCurve::validate)
}

impl Song {
    /// Points of the curve of one interface, none if it is not dimmed.
    pub fn dimmer_of(&self, interface: InterfaceId) -> &[CurvePoint] {
        let mut curves = self.dimmers.iter();
        let curve = curves.find(|c| c.interface == interface);
        curve.map_or(&[], |c| &c.points)
    }

    /// The song after a change by hand. No points take the curve away.
    pub fn with_dimmer(&self, interface: InterfaceId, points: Vec<CurvePoint>) -> Self {
        let mut song = self.clone();
        song.dimmers.retain(|c| c.interface != interface);
        // A mix has to remember that there is none, or the one from its songs would
        // come back.
        let by_hand = self.mix.is_some();
        if by_hand || !points.is_empty() {
            song.dimmers.push(DimmerCurve {
                interface,
                points,
                by_hand,
            });
        }
        song
    }

    /// Takes over the curves that were changed by hand in the old mix. `place` tells
    /// where a beat of it is now.
    pub(crate) fn keep_dimmers_of(&mut self, old: &Song, place: impl Fn(f64) -> f64) {
        for curve in old.dimmers.iter().filter(|c| c.by_hand) {
            let mut curve = curve.clone();
            for point in &mut curve.points {
                point.beat = place(point.beat);
            }
            // Songs may have changed places.
            curve.points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
            self.dimmers.retain(|c| c.interface != curve.interface);
            self.dimmers.push(curve);
        }
    }
}

impl Mix {
    /// The dimmers of all songs at their place in the mix. In a transition the old
    /// song decides up to the middle, as with the bars.
    pub fn dimmers(&self, songs: &[&Song]) -> Vec<DimmerCurve> {
        let maps: Vec<_> = songs.iter().filter_map(|s| s.tempo_map.as_ref()).collect();
        if maps.len() != self.parts.len() {
            return Vec::new();
        }
        let starts = self.starts(&maps);
        let begins = |i: usize| match i {
            0 => starts[0],
            _ => starts[i] + self.parts[i].overlap_beats / 2.0,
        };
        let mut interfaces: Vec<InterfaceId> = Vec::new();
        for curve in songs.iter().flat_map(|s| &s.dimmers) {
            if !curve.points.is_empty() && !interfaces.contains(&curve.interface) {
                interfaces.push(curve.interface);
            }
        }
        let curve = |interface: InterfaceId| {
            let mut points = Vec::new();
            for (i, (part, song)) in self.parts.iter().zip(songs).enumerate() {
                let from = begins(i);
                let to = match i + 1 < self.parts.len() {
                    true => begins(i + 1),
                    false => starts[i] + part.length_beats,
                };
                let curve = song.dimmers.iter().find(|c| c.interface == interface);
                let shift = starts[i] - part.from_beat;
                let mut add = |beat, value| points.push(CurvePoint { beat, value });
                let edge = |beat: f64| curve.map_or(1.0, |c| c.value_at(beat - shift));
                add(from, edge(from));
                for point in curve.iter().flat_map(|c| &c.points) {
                    let beat = point.beat + shift;
                    if beat > from && beat < to {
                        add(beat, point.value);
                    }
                }
                add(to, edge(to));
            }
            DimmerCurve {
                interface,
                points: tidy(points),
                by_hand: false,
            }
        };
        let curves = interfaces.into_iter().map(curve);
        curves.filter(|c| !c.points.is_empty()).collect()
    }
}

/// Without the points that change nothing.
fn tidy(points: Vec<CurvePoint>) -> Vec<CurvePoint> {
    let mut kept: Vec<CurvePoint> = Vec::new();
    for point in points {
        // The one before stands on a level stretch, or is the very first on it.
        while let [.., last] = kept[..]
            && last.value == point.value
            && (kept.len() == 1 || kept[kept.len() - 2].value == last.value)
        {
            kept.pop();
        }
        if kept.last() != Some(&point) {
            kept.push(point);
        }
    }
    if let [.., before, last] = kept[..]
        && before.value == last.value
    {
        kept.pop();
    }
    match kept[..] {
        [only] if only.value == 1.0 => Vec::new(),
        _ => kept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, History, MixPart, Project};

    fn point(beat: f64, value: f32) -> CurvePoint {
        CurvePoint { beat, value }
    }

    fn song(interface: InterfaceId, points: &[CurvePoint]) -> Song {
        let mut song = Song::new("Test", "a.wav", 200.0);
        song.tempo_map = Some(TempoMap::constant(120.0, 0.0).unwrap());
        song.with_dimmer(interface, points.to_vec())
    }

    fn part(song: &Song, from_beat: f64, length_beats: f64, overlap_beats: f64) -> MixPart {
        let mix = Mix::of_whole_songs(&[song], 0).unwrap();
        MixPart {
            from_beat,
            length_beats,
            overlap_beats,
            ..mix.parts[0].clone()
        }
    }

    fn mixed(songs: &[&Song], parts: Vec<MixPart>) -> Song {
        let mix = Mix::new(parts);
        let maps: Vec<_> = songs
            .iter()
            .map(|s| s.tempo_map.as_ref().unwrap())
            .collect();
        let map = mix.tempo_map(&maps).unwrap();
        let mut song = Song::new("Mix", "m.wav", 100.0);
        song.dimmers = mix.dimmers(songs);
        song.tempo_map = Some(map.clone());
        song.mix_grid = Some(map);
        song.mix = Some(mix);
        song.validate().unwrap();
        song
    }

    #[test]
    fn dimmers_of_the_songs_reach_the_mix() {
        let laser = InterfaceId::new();
        let a = song(laser, &[point(0.0, 0.0), point(100.0, 1.0)]);
        let b = song(InterfaceId::new(), &[point(0.0, 0.5)]);
        // A is cut at both ends and leaves in the middle of 8 beats.
        let songs = [&a, &b];
        let mix = mixed(
            &songs,
            vec![part(&a, 40.0, 40.0, 0.0), part(&b, 0.0, 60.0, 8.0)],
        );
        let near = |a: &[CurvePoint], b: &[CurvePoint]| {
            assert_eq!(a.len(), b.len(), "{a:?}");
            for (a, b) in a.iter().zip(b) {
                let same = (a.beat - b.beat).abs() < 1e-9 && (a.value - b.value).abs() < 1e-6;
                assert!(same, "{a:?} {b:?}");
            }
        };
        let expected = [point(0.0, 0.4), point(36.0, 0.76), point(36.0, 1.0)];
        near(mix.dimmer_of(laser), &expected);
        let other = b.dimmers[0].interface;
        near(mix.dimmer_of(other), &[point(36.0, 1.0), point(36.0, 0.5)]);

        // A song in two pieces is dimmed as if it were in one.
        let parts = vec![part(&a, 40.0, 20.0, 0.0), part(&a, 60.0, 20.0, 0.0)];
        let cut = mixed(&[&a, &a], parts);
        let whole = mixed(&[&a], vec![part(&a, 40.0, 40.0, 0.0)]);
        let value = |song: &Song, beat| song.dimmers[0].value_at(beat);
        for beat in [0.0, 13.0, 20.0, 39.0] {
            assert!((value(&cut, beat) - value(&whole, beat)).abs() < 1e-6);
        }
    }

    #[test]
    fn dimmers_changed_in_the_mix_stay_at_the_music() {
        let (one, two) = (InterfaceId::new(), InterfaceId::new());
        let a = song(one, &[point(0.0, 0.5)]);
        let b = song(two, &[point(0.0, 0.5)]);
        let songs = [&a, &b];
        let old = mixed(
            &songs,
            vec![part(&a, 0.0, 40.0, 0.0), part(&b, 0.0, 40.0, 0.0)],
        );
        let old = old.with_dimmer(one, vec![point(48.0, 0.2)]);
        let old = old.with_dimmer(two, Vec::new());
        // The first song gets 8 beats shorter.
        let new = mixed(
            &songs,
            vec![part(&a, 0.0, 32.0, 0.0), part(&b, 0.0, 40.0, 0.0)],
        );
        assert!(!new.dimmer_of(two).is_empty());
        let new = new.with_edits_of(&old, None);
        assert_eq!(new.dimmer_of(one), [point(40.0, 0.2)]);
        assert!(new.dimmer_of(two).is_empty(), "taken away by hand");
        new.validate().unwrap();

        // Passing on a change in a song spares what was done in the mix.
        let mix = mixed(
            &songs,
            vec![part(&a, 0.0, 40.0, 0.0), part(&b, 0.0, 40.0, 0.0)],
        );
        let mix = mix.with_dimmer(two, vec![point(3.0, 0.1)]);
        let a = a.with_dimmer(one, vec![point(0.0, 0.9)]);
        let songs = [&a, &b, &mix].map(|s| (s.id, s.clone()));
        let project = Project {
            songs: songs.into(),
            ..Project::default()
        };
        let after = project.mix_with_cues_of(mix.id, a.id).unwrap();
        assert_eq!(after.dimmer_of(one)[0].value, 0.9);
        assert_eq!(after.dimmer_of(two), [point(3.0, 0.1)]);
    }

    #[test]
    fn dimmers_stay_in_the_music_when_the_grid_changes() {
        let laser = InterfaceId::new();
        let song = song(laser, &[point(8.0, 0.5)]);
        let map = song.tempo_map.as_ref().unwrap();
        let faster = song.with_grid(map.with_tempo_times(2.0).unwrap(), true);
        assert_eq!(faster.dimmer_of(laser), [point(16.0, 0.5)]);
    }

    #[test]
    fn impossible_curves_are_refused() {
        let laser = InterfaceId::new();
        let good = song(laser, &[point(1.0, 0.5), point(1.0, 1.0)]);
        good.validate().unwrap();
        let mut twice = good.clone();
        twice.dimmers.push(good.dimmers[0].clone());
        let mut no_beats = good.clone();
        no_beats.tempo_map = None;
        for wrong in [
            twice,
            no_beats,
            song(laser, &[point(1.0, 1.1)]),
            song(laser, &[point(1.0, f32::NAN)]),
            song(laser, &[point(f64::NAN, 1.0)]),
            song(laser, &[point(2.0, 1.0), point(1.0, 1.0)]),
        ] {
            assert!(wrong.validate().is_err(), "{:?}", wrong.dimmers);
        }
        assert!(good.with_dimmer(laser, Vec::new()).dimmers.is_empty());

        let mut history = History::default();
        let id = good.id;
        history.execute(Command::PutSong(Box::new(good))).unwrap();
        let without = Command::SetTempoMap {
            song: id,
            tempo_map: None,
        };
        assert!(history.execute(without).is_err());
    }
}
