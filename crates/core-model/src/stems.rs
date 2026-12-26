use serde::{Deserialize, Serialize};

use crate::{ModelError, TempoMap, ensure};

/// How loud one part of a song is, and how it is filtered.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StemLevel {
    /// `1.0` = as in the original, `0.0` = silent.
    pub volume: f32,
    pub mute: bool,
    /// While any stem is solo, only those are heard.
    pub solo: bool,
    /// From `-1.0`, only the lowest sounds, to `1.0`, only the highest. `0.0` =
    /// off.
    pub filter: f32,
}

impl Default for StemLevel {
    fn default() -> Self {
        Self {
            volume: 1.0,
            mute: false,
            solo: false,
            filter: 0.0,
        }
    }
}

/// The parts of a song that has been separated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stem {
    Drums,
    Bass,
    Vocals,
    /// Everything else.
    Other,
}

impl Stem {
    pub const ALL: [Self; 4] = [Self::Drums, Self::Bass, Self::Vocals, Self::Other];
}

/// Some of the stems of a song. Kept as a list of their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<Stem>", into = "Vec<Stem>")]
pub struct StemSet([bool; 4]);

impl StemSet {
    pub const ALL: Self = Self([true; 4]);

    pub fn has(self, stem: Stem) -> bool {
        self.0[stem as usize]
    }

    pub fn is_all(&self) -> bool {
        *self == Self::ALL
    }

    pub fn toggle(&mut self, stem: Stem) {
        self.0[stem as usize] ^= true;
    }

    pub fn iter(self) -> impl Iterator<Item = Stem> {
        Stem::ALL.into_iter().filter(move |stem| self.has(*stem))
    }
}

impl Default for StemSet {
    fn default() -> Self {
        Self::ALL
    }
}

impl From<Vec<Stem>> for StemSet {
    fn from(stems: Vec<Stem>) -> Self {
        Self(Stem::ALL.map(|stem| stems.contains(&stem)))
    }
}

impl From<StemSet> for Vec<Stem> {
    fn from(set: StemSet) -> Self {
        set.iter().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StemMix {
    pub drums: StemLevel,
    pub bass: StemLevel,
    pub vocals: StemLevel,
    pub other: StemLevel,
}

impl StemMix {
    pub fn get(&self, stem: Stem) -> &StemLevel {
        match stem {
            Stem::Drums => &self.drums,
            Stem::Bass => &self.bass,
            Stem::Vocals => &self.vocals,
            Stem::Other => &self.other,
        }
    }

    pub fn get_mut(&mut self, stem: Stem) -> &mut StemLevel {
        match stem {
            Stem::Drums => &mut self.drums,
            Stem::Bass => &mut self.bass,
            Stem::Vocals => &mut self.vocals,
            Stem::Other => &mut self.other,
        }
    }

    /// The same, but the other stems are silent.
    pub fn only(mut self, stems: StemSet) -> Self {
        for stem in Stem::ALL {
            self.get_mut(stem).mute |= !stems.has(stem);
        }
        self
    }

    /// Volume that is left after mute and solo.
    pub fn gain(&self, stem: Stem) -> f32 {
        let any_solo = Stem::ALL.iter().any(|s| self.get(*s).solo);
        let level = self.get(stem);
        // Mute wins, so that a click on it always silences.
        if level.mute || (any_solo && !level.solo) {
            0.0
        } else {
            level.volume
        }
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        Stem::ALL.iter().try_for_each(|stem| {
            let level = self.get(*stem);
            ensure(
                (0.0..=1.0).contains(&level.volume),
                "stem",
                "volume must be between 0 and 1",
            )?;
            ensure(
                (-1.0..=1.0).contains(&level.filter),
                "stem",
                "filter must be between -1 and 1",
            )
        })
    }
}

/// What a [`StemCurve`] changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemParam {
    /// From 0 to 1, multiplied with the volume of the [`StemMix`].
    Volume,
    /// From -1 to 1, added to the filter of the [`StemMix`].
    Filter,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub beat: f64,
    pub value: f32,
}

/// Changes one setting of a stem in the course of the song, with straight lines
/// between the points. In front of the first and behind the last it stands still.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StemCurve {
    pub stem: Stem,
    pub param: StemParam,
    /// In order.
    pub points: Vec<CurvePoint>,
}

impl StemParam {
    /// Smallest and largest value.
    pub fn range(self) -> (f32, f32) {
        match self {
            Self::Volume => (0.0, 1.0),
            Self::Filter => (-1.0, 1.0),
        }
    }

    /// Value without any curve.
    pub fn neutral(self) -> f32 {
        match self {
            Self::Volume => 1.0,
            Self::Filter => 0.0,
        }
    }
}

impl StemCurve {
    /// With the points in seconds, as pairs of time and value.
    pub fn in_seconds(&self, map: &TempoMap) -> Vec<(f64, f32)> {
        let points = self.points.iter();
        points.map(|p| (map.time_at(p.beat), p.value)).collect()
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        check_points(&self.points, self.param.range(), "stem curve")
    }
}

pub(crate) fn check_points(
    points: &[CurvePoint],
    (least, most): (f32, f32),
    what: &'static str,
) -> Result<(), ModelError> {
    let valid = |p: &CurvePoint| p.beat.is_finite() && (least..=most).contains(&p.value);
    ensure(points.iter().all(valid), what, "point is out of range")?;
    ensure(
        points.is_sorted_by(|a, b| a.beat <= b.beat),
        what,
        "points must be in order",
    )
}

/// Value of a curve given as pairs of position and value; `None` without points.
pub fn curve_at(points: &[(f64, f32)], at: f64) -> Option<f32> {
    let next = points.partition_point(|p| p.0 <= at);
    let Some(before) = next.checked_sub(1).map(|i| points[i]) else {
        return points.first().map(|p| p.1);
    };
    let Some(after) = points.get(next) else {
        return Some(before.1);
    };
    let share = (at - before.0) / (after.0 - before.0);
    Some(before.1 + (after.1 - before.1) * share as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_goes_straight_from_point_to_point() {
        let points = [(1.0, 0.0), (3.0, 1.0), (3.0, 0.5), (4.0, 0.5)];
        let at = |x| curve_at(&points, x);
        assert_eq!(
            [at(0.0), at(1.0), at(2.0)],
            [Some(0.0), Some(0.0), Some(0.5)]
        );
        assert_eq!([at(3.0), at(3.5), at(9.0)], [Some(0.5); 3]);
        assert_eq!(curve_at(&[], 1.0), None);
    }

    #[test]
    fn mute_and_solo_work_together() {
        let mut mix = StemMix::default();
        let gains = |mix: &StemMix| Stem::ALL.map(|s| mix.gain(s));
        assert_eq!(gains(&mix), [1.0; 4]);
        mix.bass.volume = 0.5;
        mix.drums.mute = true;
        assert_eq!(gains(&mix), [0.0, 0.5, 1.0, 1.0]);
        mix.bass.solo = true;
        mix.drums.solo = true;
        assert_eq!(gains(&mix), [0.0, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn impossible_levels_are_refused() {
        let mut mix = StemMix::default();
        assert!(mix.validate().is_ok());
        mix.vocals.volume = f32::NAN;
        assert!(mix.validate().is_err());
        mix = StemMix::default();
        mix.other.filter = -1.5;
        assert!(mix.validate().is_err());
    }
}
