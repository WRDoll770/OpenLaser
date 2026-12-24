use serde::{Deserialize, Serialize};

use crate::{ModelError, ensure};

/// Pins a beat to a moment in the audio file.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WarpMarker {
    /// Position in quarter notes from the start of the grid.
    pub beat: f64,
    pub time_s: f64,
}

/// Time signature valid from `beat` on. `beat` must fall on a bar line.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeterChange {
    pub beat: f64,
    pub numerator: u8,
    pub denominator: u8,
}

impl MeterChange {
    pub fn beats_per_bar(&self) -> f64 {
        f64::from(self.numerator) * 4.0 / f64::from(self.denominator)
    }
}

/// Zero-based bar and the quarter-note position inside it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarPosition {
    pub bar: u32,
    pub beat_in_bar: f64,
}

/// Converts between audio time and musical position.
///
/// Tempo is constant between two markers. After the last marker (and before a
/// single one) `tail_bpm` applies; before the first marker the first segment is
/// extended backwards. Invariants are enforced on construction and on
/// deserialisation, so lookups never fail and never allocate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "TempoMapData", into = "TempoMapData")]
pub struct TempoMap {
    markers: Vec<WarpMarker>,
    tail_bpm: f64,
    meters: Vec<MeterChange>,
}

#[derive(Serialize, Deserialize)]
struct TempoMapData {
    markers: Vec<WarpMarker>,
    tail_bpm: f64,
    meters: Vec<MeterChange>,
}

impl From<TempoMap> for TempoMapData {
    fn from(m: TempoMap) -> Self {
        Self {
            markers: m.markers,
            tail_bpm: m.tail_bpm,
            meters: m.meters,
        }
    }
}

impl TryFrom<TempoMapData> for TempoMap {
    type Error = ModelError;
    fn try_from(d: TempoMapData) -> Result<Self, ModelError> {
        Self::new(d.markers, d.tail_bpm, d.meters)
    }
}

impl TempoMap {
    pub fn new(
        markers: Vec<WarpMarker>,
        tail_bpm: f64,
        meters: Vec<MeterChange>,
    ) -> Result<Self, ModelError> {
        let check = |ok, why| ensure(ok, "tempo map", why);
        check(!markers.is_empty(), "needs at least one marker")?;
        check(
            markers
                .iter()
                .all(|m| m.beat.is_finite() && m.time_s.is_finite()),
            "marker is not finite",
        )?;
        check(
            markers
                .windows(2)
                .all(|w| w[1].beat > w[0].beat && w[1].time_s > w[0].time_s),
            "markers must rise in both beat and time",
        )?;
        check(
            tail_bpm.is_finite() && tail_bpm > 0.0,
            "tempo must be positive",
        )?;
        check(!meters.is_empty(), "needs a time signature")?;
        check(
            meters.iter().all(|m| {
                m.beat.is_finite() && m.numerator > 0 && [1, 2, 4, 8, 16].contains(&m.denominator)
            }),
            "unsupported time signature",
        )?;
        check(
            meters.windows(2).all(|w| {
                let bars = (w[1].beat - w[0].beat) / w[0].beats_per_bar();
                bars > 0.5 && (bars - bars.round()).abs() < 1e-6
            }),
            "time signature must change on a bar line",
        )?;
        Ok(Self {
            markers,
            tail_bpm,
            meters,
        })
    }

    /// Steady tempo in 4/4 with beat 0 at `first_beat_s`.
    pub fn constant(bpm: f64, first_beat_s: f64) -> Result<Self, ModelError> {
        Self::new(
            vec![WarpMarker {
                beat: 0.0,
                time_s: first_beat_s,
            }],
            bpm,
            vec![MeterChange {
                beat: 0.0,
                numerator: 4,
                denominator: 4,
            }],
        )
    }

    pub fn markers(&self) -> &[WarpMarker] {
        &self.markers
    }

    pub fn meters(&self) -> &[MeterChange] {
        &self.meters
    }

    /// Anchor marker and beats per second of the segment with the given index,
    /// where index = number of markers at or before the position.
    fn segment(&self, following: usize) -> (WarpMarker, f64) {
        let i = following.saturating_sub(1);
        let from = self.markers[i];
        let rate = match self.markers.get(i + 1) {
            Some(to) => (to.beat - from.beat) / (to.time_s - from.time_s),
            None => self.tail_bpm / 60.0,
        };
        (from, rate)
    }

    /// The same grid, `seconds` later.
    pub fn moved(&self, seconds: f64) -> Result<Self, ModelError> {
        let mut markers = self.markers.clone();
        for marker in &mut markers {
            marker.time_s += seconds;
        }
        Self::new(markers, self.tail_bpm, self.meters.clone())
    }

    /// Puts one beat at another time. Its neighbours among the markers stay where
    /// they are, the tempo in between follows. The only marker takes the whole
    /// grid along.
    pub fn with_beat_at(&self, beat: f64, time_s: f64) -> Result<Self, ModelError> {
        const SAME: f64 = 1e-6;
        let mut markers = self.markers.clone();
        let moved = WarpMarker { beat, time_s };
        match markers.iter_mut().find(|m| (m.beat - beat).abs() < SAME) {
            Some(marker) => *marker = moved,
            None => {
                let at = markers.partition_point(|m| m.beat < beat);
                markers.insert(at, moved);
            }
        }
        let is_last = markers.last() == Some(&moved);
        let tail_bpm = match markers.len().checked_sub(2).map(|i| markers[i]) {
            Some(from) if is_last => (beat - from.beat) / (time_s - from.time_s) * 60.0,
            _ => self.tail_bpm,
        };
        Self::new(markers, tail_bpm, self.meters.clone())
    }

    /// One steady tempo from the first marker to the last one, for music made on
    /// a computer. `bpm` replaces the average that comes out.
    pub fn steady(&self, bpm: Option<f64>) -> Result<Self, ModelError> {
        let (first, last) = (self.markers[0], self.markers[self.markers.len() - 1]);
        let average = if last.beat > first.beat {
            (last.beat - first.beat) / (last.time_s - first.time_s) * 60.0
        } else {
            self.tail_bpm
        };
        Self::new(vec![first], bpm.unwrap_or(average), self.meters.clone())
    }

    /// Bars of `beats` quarter notes throughout.
    pub fn with_bars_of(&self, beats: u8) -> Result<Self, ModelError> {
        let meter = MeterChange {
            beat: self.meters[0].beat,
            numerator: beats,
            denominator: 4,
        };
        Self::new(self.markers.clone(), self.tail_bpm, vec![meter])
    }

    /// Counts differently without moving the sound: a beat `b` is called
    /// `(b - zero) * factor` afterwards.
    pub(crate) fn renumbered(&self, zero: f64, factor: f64) -> Result<Self, ModelError> {
        let markers = self.markers.iter().map(|m| WarpMarker {
            beat: (m.beat - zero) * factor,
            time_s: m.time_s,
        });
        // The first bar line may move against the beats, the lengths of the bars
        // may not.
        let first = self.meters[0].beat;
        let meters = self.meters.iter().map(|m| MeterChange {
            beat: first + (m.beat - first) * factor,
            ..*m
        });
        Self::new(markers.collect(), self.tail_bpm * factor, meters.collect())
    }

    pub fn beat_at(&self, time_s: f64) -> f64 {
        let (from, rate) = self.segment(self.markers.partition_point(|m| m.time_s <= time_s));
        from.beat + (time_s - from.time_s) * rate
    }

    pub fn time_at(&self, beat: f64) -> f64 {
        let (from, rate) = self.segment(self.markers.partition_point(|m| m.beat <= beat));
        from.time_s + (beat - from.beat) / rate
    }

    pub fn bpm_at(&self, time_s: f64) -> f64 {
        self.segment(self.markers.partition_point(|m| m.time_s <= time_s))
            .1
            * 60.0
    }

    /// `None` before the first time signature (pick-up audio before bar 1).
    pub fn bar_at(&self, beat: f64) -> Option<BarPosition> {
        let mut bar = 0.0;
        for (i, meter) in self.meters.iter().enumerate() {
            let len = meter.beats_per_bar();
            match self.meters.get(i + 1) {
                Some(next) if next.beat <= beat => {
                    bar += ((next.beat - meter.beat) / len).round();
                }
                _ => {
                    let into = beat - meter.beat;
                    return (into >= 0.0).then(|| BarPosition {
                        bar: (bar + (into / len).floor()) as u32,
                        beat_in_bar: into.rem_euclid(len),
                    });
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changing() -> TempoMap {
        // 120 bpm for 8 beats, then 60 bpm for 4 beats, then 180 bpm.
        TempoMap::new(
            vec![
                WarpMarker {
                    beat: 0.0,
                    time_s: 1.0,
                },
                WarpMarker {
                    beat: 8.0,
                    time_s: 5.0,
                },
                WarpMarker {
                    beat: 12.0,
                    time_s: 9.0,
                },
            ],
            180.0,
            vec![
                MeterChange {
                    beat: 0.0,
                    numerator: 4,
                    denominator: 4,
                },
                MeterChange {
                    beat: 8.0,
                    numerator: 6,
                    denominator: 8,
                },
            ],
        )
        .unwrap()
    }

    #[test]
    fn follows_tempo_changes_in_both_directions() {
        let map = changing();
        for (time, beat, bpm) in [
            (0.0, -2.0, 120.0),
            (1.0, 0.0, 120.0),
            (3.0, 4.0, 120.0),
            (6.0, 9.0, 60.0),
            (10.0, 15.0, 180.0),
        ] {
            assert!((map.beat_at(time) - beat).abs() < 1e-9);
            assert!((map.time_at(beat) - time).abs() < 1e-9);
            assert!((map.bpm_at(time) - bpm).abs() < 1e-9);
        }
    }

    #[test]
    fn counts_bars_across_a_meter_change() {
        let map = changing();
        assert_eq!(map.bar_at(-0.5), None);
        let at = |b| map.bar_at(b).map(|p| (p.bar, p.beat_in_bar));
        assert_eq!(at(7.0), Some((1, 3.0)));
        assert_eq!(at(8.0), Some((2, 0.0)));
        assert_eq!(at(11.5), Some((3, 0.5))); // 6/8 = 3 quarter notes per bar
    }

    #[test]
    fn broken_maps_are_rejected_even_from_json() {
        assert!(TempoMap::constant(0.0, 0.0).is_err());
        assert!(TempoMap::constant(f64::NAN, 0.0).is_err());
        let json = r#"{"markers":[{"beat":4,"time_s":1},{"beat":2,"time_s":2}],
            "tail_bpm":120,"meters":[{"beat":0,"numerator":4,"denominator":4}]}"#;
        assert!(serde_json::from_str::<TempoMap>(json).is_err());
    }

    #[test]
    fn beat_moved_by_hand_changes_only_the_tempo_around_it() {
        let map = changing().with_beat_at(4.0, 3.5).unwrap();
        for (beat, time) in [
            (0.0, 1.0),
            (4.0, 3.5),
            (8.0, 5.0),
            (12.0, 9.0),
            (15.0, 10.0),
        ] {
            assert!((map.time_at(beat) - time).abs() < 1e-9, "{beat}");
        }
        // Behind the last marker the whole rest follows.
        let map = TempoMap::constant(120.0, 1.0).unwrap();
        let map = map.with_beat_at(100.0, 101.0).unwrap();
        assert!((map.bpm_at(500.0) - 60.0).abs() < 1e-9);
        // The only marker takes everything along.
        let map = TempoMap::constant(120.0, 1.0).unwrap();
        assert_eq!(map.with_beat_at(0.0, 1.2), map.moved(0.2));
        assert!(changing().with_beat_at(4.0, 0.5).is_err());
    }

    #[test]
    fn steady_grid_goes_through_first_and_last_marker() {
        let map = changing().steady(None).unwrap();
        assert!((map.time_at(0.0) - 1.0).abs() < 1e-9);
        assert!((map.time_at(12.0) - 9.0).abs() < 1e-9);
        assert_eq!(changing().steady(Some(128.0)).unwrap().bpm_at(77.0), 128.0);
    }
}
