use super::*;

/// Drum machine: kick on every beat, snare on 2 and 4, hi-hat in between and a
/// tone that changes with every bar or so.
struct Machine {
    samples: Vec<f32>,
    seed: u32,
}

impl Machine {
    fn new(seconds: f64) -> Self {
        Self {
            samples: vec![0.0; (seconds * f64::from(RATE)) as usize],
            seed: 1,
        }
    }

    fn noise(&mut self) -> f32 {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.seed >> 16) as f32 / 32_768.0 - 1.0
    }

    fn hit(&mut self, time_s: f64, length_s: f32, level: f32, hz: Option<f32>) {
        let start = (time_s * f64::from(RATE)).round() as usize;
        for i in 0..(length_s * RATE as f32) as usize {
            let t = i as f32 / RATE as f32;
            let wave = match hz {
                Some(hz) => (std::f32::consts::TAU * hz * t).cos(),
                None => self.noise(),
            };
            if let Some(sample) = self.samples.get_mut(start + i) {
                *sample += level * wave * (-5.0 * t / length_s).exp();
            }
        }
    }

    /// Plays 4/4 (or `bar`/4) with beats at the given times.
    fn play(&mut self, beats: &[f64], bar: usize) {
        for (i, time_s) in beats.iter().enumerate() {
            let in_bar = i % bar;
            self.hit(
                *time_s,
                0.15,
                if in_bar == 0 { 0.8 } else { 0.6 },
                Some(55.0),
            );
            if in_bar % 2 == 1 {
                self.hit(*time_s, 0.12, 0.3, None);
            }
            if let Some(next) = beats.get(i + 1) {
                self.hit((time_s + next) / 2.0, 0.03, 0.15, None);
                if in_bar == 0 {
                    let hz = [220.0, 330.0, 262.0, 392.0][(i / bar) % 4];
                    self.hit(*time_s, (next - time_s) as f32 * bar as f32, 0.2, Some(hz));
                }
            }
        }
    }
}

/// Beat times for a list of (number of beats, bpm).
fn beats(first_s: f64, parts: &[(usize, f64)]) -> Vec<f64> {
    let mut time_s = first_s;
    let mut all = Vec::new();
    for (count, bpm) in parts {
        for _ in 0..*count {
            all.push(time_s);
            time_s += 60.0 / bpm;
        }
    }
    all
}

/// Largest distance between a real beat and the closest one in the map, and
/// whether every bar starts with its "one".
fn check(map: &TempoMap, beats: &[f64], bar: usize) -> (f64, bool) {
    let mut worst: f64 = 0.0;
    let mut ones = true;
    for (i, time_s) in beats.iter().enumerate() {
        let beat = map.beat_at(*time_s);
        worst = worst.max((map.time_at(beat.round()) - time_s).abs());
        let expected = (i % bar) as f64;
        ones &= (beat.round() - expected).rem_euclid(bar as f64) == 0.0;
    }
    (worst, ones)
}

fn analyze(machine: &Machine) -> TempoMap {
    tempo_map(&machine.samples, &AtomicBool::new(false)).unwrap()
}

#[test]
fn steady_tempo_gives_one_exact_marker() {
    for bpm in [90.0, 124.0, 128.03, 140.0, 174.0] {
        let beats = beats(0.37, &[((bpm * 1.5) as usize, bpm)]);
        let mut machine = Machine::new(92.0);
        machine.play(&beats, 4);
        let map = analyze(&machine);
        let (error, ones) = check(&map, &beats, 4);
        assert!(error < 0.004, "{bpm}: {error}");
        assert!(ones, "{bpm}");
        assert_eq!(map.markers().len(), 1, "{bpm}");
        assert!((map.bpm_at(30.0) - bpm).abs() < 0.01, "{bpm}");
        assert_eq!(map.markers()[0].beat.rem_euclid(1.0), 0.0);
        assert!(map.time_at(0.0) >= -0.02 && map.time_at(-4.0) < 0.0);
    }
}

/// The bass drum plays between the beats as well, so that much repeats after one
/// and a half beats too.
#[test]
fn broken_beats_are_not_taken_for_slower_or_faster_ones() {
    for bpm in [100.0, 170.0, 174.0, 180.0] {
        let beats = beats(0.2, &[((bpm * 0.7) as usize, bpm)]);
        let length = 60.0 / bpm;
        let mut machine = Machine::new(45.0);
        for bar in beats.chunks(4) {
            for eighth in 0..8 {
                machine.hit(bar[0] + f64::from(eighth) * length / 2.0, 0.03, 0.2, None);
            }
            for kick in [0.0, 1.5, 2.5] {
                machine.hit(bar[0] + kick * length, 0.12, 0.8, Some(55.0));
            }
            for snare in [1.0, 3.0] {
                machine.hit(bar[0] + snare * length, 0.12, 0.5, None);
            }
        }
        let found = analyze(&machine).bpm_at(20.0);
        assert!((found - bpm).abs() < 0.1, "{bpm}: {found}");
    }
}

/// Plays most of a song as usual, but in `parts` mainly between the beats.
fn syncopated(parts: &[std::ops::Range<usize>]) -> (Machine, Vec<f64>) {
    let beats = beats(0.3, &[(240, 150.0)]);
    let mut machine = Machine::new(97.0);
    for (i, time_s) in beats.iter().enumerate() {
        let between = parts.iter().any(|part| part.contains(&i));
        let (on, off) = if between { (0.1, 0.8) } else { (0.8, 0.1) };
        machine.hit(*time_s, 0.12, on, Some(55.0));
        machine.hit(*time_s, 0.05, on / 3.0, None);
        machine.hit(time_s + 0.2, 0.12, off, Some(55.0));
        machine.hit(time_s + 0.2, 0.05, off / 3.0, None);
    }
    (machine, beats)
}

#[test]
fn a_few_syncopated_bars_do_not_shift_the_grid() {
    let (machine, beats) = syncopated(&[64..88, 140..160]);
    let map = analyze(&machine);
    let (error, _) = check(&map, &beats, 4);
    assert!(error < 0.01, "{error} {map:?}");
    assert_eq!(map.markers().len(), 1, "{map:?}");
}

#[test]
fn a_long_syncopated_part_is_put_back_in_place() {
    for part in [0..60, 100..150, 190..240] {
        let (machine, beats) = syncopated(std::slice::from_ref(&part));
        let map = analyze(&machine);
        let (error, _) = check(&map, &beats, 4);
        assert!(error < 0.03, "{part:?}: {error} {map:?}");
    }
}

/// Moving the last beat back in place can move it past the end.
#[test]
fn a_song_may_stop_in_the_middle_of_a_syncopated_part() {
    let (mut machine, beats) = syncopated(std::slice::from_ref(&(190..240)));
    let length = (95.4 * f64::from(RATE)) as usize;
    machine.samples.truncate(length);
    let map = analyze(&machine);
    let (error, _) = check(&map, &beats[..238], 4);
    assert!(error < 0.03, "{error} {map:?}");
}

#[test]
fn tempo_changes_are_followed() {
    let beats = beats(1.0, &[(64, 120.0), (64, 128.0), (64, 100.0)]);
    let mut machine = Machine::new(105.0);
    machine.play(&beats, 4);
    let map = analyze(&machine);
    let (error, ones) = check(&map, &beats, 4);
    assert!(error < 0.02 && ones, "{error} {ones} {map:?}");
    assert!(map.markers().len() <= 5, "{map:?}");
    for (time_s, bpm) in [(15.0, 120.0), (50.0, 128.0), (85.0, 100.0)] {
        assert!((map.bpm_at(time_s) - bpm).abs() < 0.1, "{map:?}");
    }
}

#[test]
fn gradual_speeding_up_is_followed() {
    let mut time_s = 0.5;
    let beats: Vec<f64> = (0..150)
        .map(|i| {
            let now = time_s;
            time_s += 60.0 / (110.0 + 0.15 * f64::from(i));
            now
        })
        .collect();
    let mut machine = Machine::new(time_s + 1.0);
    machine.play(&beats, 4);
    let (error, _) = check(&analyze(&machine), &beats, 4);
    assert!(error < 0.02, "{error}");
}

#[test]
fn break_without_drums_does_not_lose_the_beat() {
    let beats = beats(0.2, &[(192, 126.0)]);
    let mut machine = Machine::new(93.0);
    machine.play(&beats[..64], 4);
    machine.play(&beats[96..], 4);
    let map = analyze(&machine);
    let (error, ones) = check(&map, &beats, 4);
    assert!(error < 0.006 && ones, "{error} {ones} {map:?}");
}

/// The bass drum is a little louder on the three and the melody comes in there.
/// Only the chords, which change every eight bars, show the "one".
#[test]
fn new_parts_show_the_one() {
    let beats = beats(0.5, &[(256, 125.0)]);
    let mut machine = Machine::new(124.0);
    for (i, time_s) in beats.iter().enumerate() {
        let in_bar = i % 4;
        let level = if in_bar == 2 { 0.65 } else { 0.6 };
        machine.hit(*time_s, 0.15, level, Some(55.0));
        if in_bar % 2 == 1 {
            machine.hit(*time_s, 0.12, 0.3, None);
        }
        if in_bar == 2 {
            machine.hit(*time_s, 0.9, 0.1, Some(880.0));
        }
        if in_bar == 0 {
            let chord = [220.0, 330.0, 262.0, 392.0][(i / 32) % 4];
            machine.hit(*time_s, 1.92, 0.2, Some(chord));
        }
    }
    let map = analyze(&machine);
    let (error, ones) = check(&map, &beats, 4);
    assert!(error < 0.01 && ones, "{error} {ones} {map:?}");
}

#[test]
fn waltz() {
    let beats = beats(0.1, &[(150, 110.0)]);
    let mut machine = Machine::new(83.0);
    machine.play(&beats, 3);
    let map = analyze(&machine);
    assert_eq!(map.meters()[0].numerator, 3);
    assert!(check(&map, &beats, 3).1);
}

/// A waltz with four even strokes in every bar, which sound like 4/4 a third faster.
/// `loud`: in which bars they are louder than the snare drum.
fn four_over_three(bpm: f64, bars: usize, loud: std::ops::Range<usize>) -> (Machine, Vec<f64>) {
    let beats = beats(0.4, &[(3 * bars, bpm)]);
    let mut machine = Machine::new(beats[beats.len() - 1] + 2.0);
    for (i, bar) in beats.chunks(3).enumerate() {
        let (snare, strokes) = if loud.contains(&i) {
            (0.15, 0.3)
        } else {
            (0.3, 0.05)
        };
        machine.hit(bar[0], 0.15, 0.8, Some(55.0));
        for beat in &bar[1..] {
            machine.hit(*beat, 0.12, snare, None);
        }
        for stroke in 0..4 {
            let time_s = bar[0] + f64::from(stroke) * 45.0 / bpm;
            machine.hit(time_s, 0.05, strokes, None);
        }
    }
    (machine, beats)
}

#[test]
fn four_strokes_over_three_beats_are_still_a_waltz() {
    let (machine, beats) = four_over_three(125.0, 50, 0..50);
    let map = analyze(&machine);
    let (error, ones) = check(&map, &beats, 3);
    assert!(error < 0.01 && ones, "{error} {ones} {map:?}");
}

#[test]
fn a_rhythm_that_hides_the_beat_for_a_while_does_not_change_the_tempo() {
    let (machine, beats) = four_over_three(100.0, 60, 0..25);
    let map = analyze(&machine);
    let (error, ones) = check(&map, &beats, 3);
    assert!(error < 0.01 && ones, "{error} {ones} {map:?}");
}

#[test]
fn a_part_that_is_really_a_third_faster_is_followed() {
    let beats = beats(1.0, &[(64, 120.0), (64, 160.0), (64, 120.0)]);
    let mut machine = Machine::new(91.0);
    machine.play(&beats, 4);
    let map = analyze(&machine);
    let (error, _) = check(&map, &beats, 4);
    assert!(error < 0.02, "{error} {map:?}");
}

#[test]
fn no_beat_is_said_so() {
    let run = |samples: &[f32]| tempo_map(samples, &AtomicBool::new(false));
    assert_eq!(run(&[]), Err(AnalysisError::NoBeat));
    assert_eq!(run(&vec![0.0; 500_000]), Err(AnalysisError::NoBeat));
    let mut machine = Machine::new(30.0);
    for i in 0..machine.samples.len() {
        machine.samples[i] = 0.3 * machine.noise();
    }
    assert_eq!(run(&machine.samples), Err(AnalysisError::NoBeat));
    let cancelled = tempo_map(&machine.samples, &AtomicBool::new(true));
    assert_eq!(cancelled, Err(AnalysisError::Cancelled));
}
