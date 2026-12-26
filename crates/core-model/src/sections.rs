//! A new "one" in the middle of a song or of a finished mix. From there on the
//! grid counts anew and can be corrected without touching what comes before.

use crate::{MeterChange, ModelError, TempoMap, WarpMarker, ensure};

/// Beats and seconds closer than this are the same.
const SAME: f64 = 1e-6;
/// A hair in front of a beat counts as the beat.
const HAIR: f64 = 0.02;

impl TempoMap {
    /// The time signature at `beat`; the first one also holds before it begins.
    pub fn meter_at(&self, beat: f64) -> MeterChange {
        self.meters()[self.section_of(beat)]
    }

    /// Index of the section around a moment. Every time signature begins one.
    pub fn section_at(&self, time_s: f64) -> usize {
        self.section_of(self.beat_at(time_s) + HAIR)
    }

    pub fn section_of(&self, beat: f64) -> usize {
        let begun = self.meters().partition_point(|m| m.beat <= beat + SAME);
        begun.saturating_sub(1)
    }

    /// The first bar line at `beat` or after it. In front of bar 1 the bars of the
    /// first section go on backwards.
    pub fn next_bar_line(&self, beat: f64) -> f64 {
        let section = self.section_of(beat);
        let meter = self.meters()[section];
        let length = meter.beats_per_bar();
        let line = meter.beat + ((beat - SAME - meter.beat) / length).ceil() * length;
        // A new section cuts the bar before it short.
        let next = self.meters().get(section + 1);
        next.map_or(line, |next| next.beat.min(line))
    }

    /// The last bar line at `beat` or before it.
    pub fn last_bar_line(&self, beat: f64) -> f64 {
        let meter = self.meter_at(beat);
        let length = meter.beats_per_bar();
        meter.beat + ((beat + SAME - meter.beat) / length).floor() * length
    }

    /// Where a bar begins, counted from zero as in [`Self::bar_at`].
    pub fn bar_line(&self, bar: u32) -> f64 {
        let mut left = f64::from(bar);
        for pair in self.meters().windows(2) {
            let length = pair[0].beats_per_bar();
            let bars = ((pair[1].beat - pair[0].beat) / length - SAME).ceil();
            if left < bars {
                return pair[0].beat + left * length;
            }
            left -= bars;
        }
        let last = self.meters()[self.meters().len() - 1];
        last.beat + left * last.beats_per_bar()
    }

    /// Makes the beat next to `time_s` the "one" of a bar in its section. Neither
    /// beats nor cues move, only the counting changes.
    pub fn with_one_at(&self, time_s: f64) -> Result<Self, ModelError> {
        let beat = self.beat_at(time_s).round();
        let meter = self.meter_at(beat);
        let length = meter.beats_per_bar();
        let mut zero = (beat - meter.beat).rem_euclid(length);
        // No more than a pick-up in front of bar 1.
        if self.time_at(meter.beat + zero - length) >= 0.0 {
            zero -= length;
        }
        self.renumbered(zero, 1.0)
    }

    /// Doubles (`2.0`) or halves (`0.5`) the tempo without moving the first beat.
    pub fn with_tempo_times(&self, factor: f64) -> Result<Self, ModelError> {
        let start = self.meters()[0].beat;
        self.renumbered(start - start / factor, factor)
    }

    /// Begins a new section at the beat next to `time_s`, which becomes the "one"
    /// of a bar. No beat moves; the bar before may end early.
    pub fn with_new_one(&self, time_s: f64) -> Result<Self, ModelError> {
        let beat = self.beat_at(time_s).round();
        let mut meters = self.meters().to_vec();
        ensure(
            beat > meters[0].beat + SAME,
            "tempo map",
            "a new one needs a bar before it",
        )?;
        let section = self.section_of(beat);
        if (meters[section].beat - beat).abs() > SAME {
            let meter = MeterChange {
                beat,
                ..meters[section]
            };
            meters.insert(section + 1, meter);
        }
        let map = Self::new(self.markers().to_vec(), self.tail_bpm(), meters)?;
        let lengths: Vec<_> = map.section_lengths().map(Some).collect();
        Self::join_with(map.sections()?, &lengths)
    }

    /// Goes on counting from the section before. The beats stay where they are.
    pub fn without_section(&self, section: usize) -> Result<Self, ModelError> {
        let mut meters = self.meters().to_vec();
        if section > 0 && section < meters.len() {
            meters.remove(section);
        }
        Self::new(self.markers().to_vec(), self.tail_bpm(), meters)
    }

    /// Changes one section as if it was a song of its own. Everything before it
    /// stays as it is. The sections after it keep their times as well, only the
    /// number of beats up to them may change.
    pub fn with_section(
        &self,
        section: usize,
        change: impl FnOnce(&Self) -> Result<Self, ModelError>,
    ) -> Result<Self, ModelError> {
        if self.meters().len() == 1 {
            return change(self);
        }
        let mut sections = self.sections()?;
        let mut lengths: Vec<_> = self.section_lengths().map(Some).collect();
        if let Some(map) = sections.get_mut(section) {
            let start_s = map.markers()[0].time_s;
            *map = change(map)?;
            if let Some(length) = lengths.get_mut(section) {
                *length = None;
            }
            // The section before only ends elsewhere if this one begins elsewhere.
            if section > 0 && (map.markers()[0].time_s - start_s).abs() >= SAME {
                lengths[section - 1] = None;
            }
        }
        Self::join_with(sections, &lengths)
    }

    /// Beats in each section but the last, which has no end.
    fn section_lengths(&self) -> impl Iterator<Item = f64> {
        let pairs = self.meters().windows(2);
        pairs.map(|pair| pair[1].beat - pair[0].beat)
    }

    /// Each section with its own tempo going on forever.
    pub(crate) fn sections(&self) -> Result<Vec<Self>, ModelError> {
        let meters = self.meters();
        let ends = meters[1..].iter().map(|m| Some(m.beat)).chain([None]);
        let cut = |(i, (meter, end)): (usize, (&MeterChange, Option<f64>))| {
            let inside = |m: &&WarpMarker| {
                (i == 0 || m.beat >= meter.beat - SAME) && end.is_none_or(|e| m.beat < e - SAME)
            };
            let mut markers: Vec<_> = self.markers().iter().filter(inside).copied().collect();
            let starts = markers
                .first()
                .is_some_and(|m| i == 0 || (m.beat - meter.beat).abs() <= SAME);
            if !starts {
                let time_s = self.time_at(meter.beat);
                let beat = meter.beat;
                markers.insert(0, WarpMarker { beat, time_s });
            }
            let mut tail_bpm = self.tail_bpm();
            if let Some(end) = end {
                let last = markers[markers.len() - 1];
                // The last beat of a section only fills the gap to the next one
                // and says nothing about the tempo. Within that beat the tempo only
                // changes if it was meant to.
                if markers.len() > 1 && (last.beat - (end - 1.0)).abs() <= SAME {
                    markers.pop();
                    let before = markers[markers.len() - 1];
                    tail_bpm = (last.beat - before.beat) / (last.time_s - before.time_s) * 60.0;
                } else {
                    let until_s = self.time_at(end);
                    tail_bpm = (end - last.beat) / (until_s - last.time_s) * 60.0;
                }
            }
            Self::new(markers, tail_bpm, vec![*meter])
        };
        meters.iter().zip(ends).enumerate().map(cut).collect()
    }

    /// Puts sections in a row. Where one does not end on a beat, its last beat
    /// becomes longer or shorter.
    pub(crate) fn join(sections: Vec<Self>) -> Result<Self, ModelError> {
        Self::join_with(sections, &[])
    }

    /// The same, but sections with a known length keep it. Their last beat may be so
    /// long or short that another number of beats would fit better.
    fn join_with(sections: Vec<Self>, lengths: &[Option<f64>]) -> Result<Self, ModelError> {
        let mut lengths = lengths.iter().copied();
        let mut sections = sections.into_iter();
        let mut before = sections.next().ok_or(ModelError::NotFound("section"))?;
        let mut markers = Vec::new();
        let mut meters = before.meters().to_vec();
        for section in sections {
            let start = section.markers()[0];
            let first = before.markers()[0].beat.max(before.meters()[0].beat);
            let beat = match lengths.next().flatten() {
                Some(length) => before.meters()[0].beat + length,
                None => before.beat_at(start.time_s).round().max(first + 1.0),
            };
            let fits = (before.time_at(beat) - start.time_s).abs() < SAME;
            let last = if fits { beat } else { beat - 1.0 };
            let kept = before.markers().iter().filter(|m| m.beat < last - SAME);
            markers.extend(kept);
            if !fits {
                let time_s = before.time_at(last);
                markers.push(WarpMarker { beat: last, time_s });
            }
            before = section.renumbered_from(beat)?;
            meters.extend(before.meters());
        }
        markers.extend(before.markers());
        Self::new(markers, before.tail_bpm(), meters)
    }

    /// The same section with another number for its first beat.
    fn renumbered_from(&self, beat: f64) -> Result<Self, ModelError> {
        let shift = beat - self.markers()[0].beat;
        let markers = self.markers().iter().map(|m| WarpMarker {
            beat: m.beat + shift,
            ..*m
        });
        let meters = self.meters().iter().map(|m| MeterChange {
            beat: m.beat + shift,
            ..*m
        });
        Self::new(markers.collect(), self.tail_bpm(), meters.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_lines_follow_every_section() {
        // Bar lines at 0, 4, 6, 10, 14, 18, 21, 25, ...
        let map = mix();
        let lines = [0.0, 4.0, 6.0, 10.0, 14.0, 18.0, 21.0, 25.0, 29.0];
        for (bar, line) in (0u32..).zip(lines) {
            assert_eq!(map.bar_line(bar), line);
            assert_eq!(map.bar_at(line).unwrap().bar, bar);
            assert_eq!(
                (map.last_bar_line(line), map.next_bar_line(line)),
                (line, line)
            );
        }
        for pair in lines.windows(2) {
            let between = pair[0] + 0.7;
            assert_eq!(map.last_bar_line(between), pair[0]);
            assert_eq!(map.next_bar_line(between), pair[1]);
        }
        let before = (map.last_bar_line(-1.0), map.next_bar_line(-5.0));
        assert_eq!(before, (-4.0, -4.0));
    }

    /// 120 bpm from 1 s on, with a new one at beat 6 (4 s) and at beat 21 (11.5 s).
    fn mix() -> TempoMap {
        let map = TempoMap::constant(120.0, 1.0).unwrap();
        let map = map.with_new_one(4.1).unwrap();
        map.with_new_one(11.4).unwrap()
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} is not {b}");
    }

    #[test]
    fn new_one_changes_only_the_counting_after_it() {
        let map = mix();
        let old = TempoMap::constant(120.0, 1.0).unwrap();
        for i in 0..100 {
            let time_s = f64::from(i) * 0.3;
            close(map.beat_at(time_s), old.beat_at(time_s));
        }
        let at = |b| map.bar_at(b).map(|p| (p.bar, p.beat_in_bar)).unwrap();
        assert_eq!(at(5.0), (1, 1.0));
        assert_eq!(at(6.0), (2, 0.0));
        assert_eq!(at(20.0), (5, 2.0));
        assert_eq!(at(21.0), (6, 0.0));
        assert_eq!(map.with_new_one(4.0).unwrap(), map, "it is one already");
        assert!(map.with_new_one(0.9).is_err());
        assert_eq!(
            [3.0, 3.995, 11.0, 12.0].map(|t| map.section_at(t)),
            [0, 1, 1, 2]
        );
        assert_eq!(map.without_section(1).unwrap().meters().len(), 2);
    }

    #[test]
    fn moved_section_leaves_the_others_alone() {
        let old = mix();
        for seconds in [0.1, -0.1, 0.2] {
            let map = old.with_section(1, |s| s.moved(seconds)).unwrap();
            for beat in 0..=5 {
                close(map.time_at(f64::from(beat)), old.time_at(f64::from(beat)));
            }
            close(map.time_at(6.0), 4.0 + seconds);
            close(map.time_at(19.0), 10.5 + seconds);
            close(map.time_at(map.meters()[2].beat), 11.5);
            close(map.bpm_at(20.0), 120.0);
            // And back, as if nothing had happened.
            let back = map.with_section(1, |s| s.moved(-seconds)).unwrap();
            for i in 0..100 {
                let time_s = f64::from(i) * 0.3;
                close(back.beat_at(time_s), old.beat_at(time_s));
            }
        }
    }

    #[test]
    fn section_gets_its_own_tempo() {
        let old = mix();
        let map = old.with_section(1, |s| s.steady(Some(150.0))).unwrap();
        close(map.bpm_at(2.0), 120.0);
        close(map.bpm_at(6.0), 150.0);
        close(map.bpm_at(20.0), 120.0);
        // 7.5 s are 18.75 beats: the last one is cut short.
        close(map.meters()[2].beat, 25.0);
        close(map.time_at(25.0), 11.5);
        close(map.time_at(24.0), 4.0 + 18.0 * 0.4);
        // Half the tempo of 15 beats is 7 and a half.
        let map = old.with_section(1, |s| s.with_tempo_times(0.5)).unwrap();
        close(map.bpm_at(6.0), 60.0);
        close(map.time_at(map.meters()[2].beat), 11.5);
        let last = old.with_section(2, |s| s.steady(Some(90.0))).unwrap();
        close(last.bpm_at(100.0), 90.0);
        close(last.time_at(20.0), 11.0);
    }

    /// The last beat of the first two sections lasts as long as 1.8 or 0.4 others.
    fn uneven() -> TempoMap {
        let at = |beat, time_s| WarpMarker { beat, time_s };
        let markers = vec![
            at(0.0, 0.0),
            at(7.0, 3.5),
            at(8.0, 4.4),
            at(15.0, 7.9),
            at(16.0, 8.1),
            at(24.0, 12.1),
        ];
        let one = |beat| MeterChange {
            beat,
            numerator: 4,
            denominator: 4,
        };
        TempoMap::new(markers, 120.0, [0.0, 8.0, 16.0, 24.0].map(one).to_vec()).unwrap()
    }

    #[test]
    fn changes_leave_the_beats_of_all_earlier_sections_alone() {
        let old = uneven();
        let changed = [
            old.with_new_one(14.1).unwrap(),
            old.with_section(3, |s| s.steady(Some(90.0))).unwrap(),
            old.with_section(3, |s| s.moved(0.1)).unwrap(),
            old.with_section(2, |s| s.steady(Some(150.0))).unwrap(),
        ];
        for map in changed {
            assert_eq!(map.meters()[..3], old.meters()[..3]);
            for i in 0..=80 {
                close(
                    map.beat_at(f64::from(i) * 0.1),
                    old.beat_at(f64::from(i) * 0.1),
                );
            }
        }
        // The number of beats after a change follows from it, but not further on.
        let map = old.with_section(0, |s| s.steady(Some(150.0))).unwrap();
        let starts: Vec<_> = map.meters().iter().map(|m| m.beat).collect();
        assert_eq!(starts, [0.0, 11.0, 19.0, 27.0]);
    }

    #[test]
    fn new_one_moves_no_beat_when_the_tempo_changes_between_beats() {
        // Half the tempo puts the changes at 3.5 and 6.25 beats.
        let at = |beat, time_s| WarpMarker { beat, time_s };
        let markers = vec![at(0.0, 0.0), at(7.0, 3.5), at(12.5, 7.0)];
        let one = TempoMap::constant(120.0, 0.0).unwrap().meters().to_vec();
        let map = TempoMap::new(markers, 90.0, one).unwrap();
        let old = map.with_tempo_times(0.5).unwrap();
        for beat in [4.0, 7.0] {
            let map = old.with_new_one(old.time_at(beat)).unwrap();
            assert_eq!(map.meters()[1].beat, beat);
            for i in 0..=120 {
                let time_s = f64::from(i) * 0.1;
                close(map.beat_at(time_s), old.beat_at(time_s));
            }
        }
    }
}
