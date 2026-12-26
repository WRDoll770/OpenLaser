use std::sync::Arc;

use core_model::{BlockedArea, Color, InterfaceConfig, Point, SafetyZone};

use crate::frame::{DelayLine, LaserPoint, MAX_FRAME_POINTS};

/// Points that have passed the safety guard. Cannot be built anywhere else.
#[derive(Debug, Clone, Copy)]
pub struct SafeFrame<'a> {
    points: &'a [LaserPoint],
    points_per_second: u32,
    start_s: f64,
}

impl<'a> SafeFrame<'a> {
    pub fn points(&self) -> &'a [LaserPoint] {
        self.points
    }

    pub fn points_per_second(&self) -> u32 {
        self.points_per_second
    }

    /// Engine time at which the first point should leave the projector.
    pub fn start_s(&self) -> f64 {
        self.start_s
    }

    pub fn duration_s(&self) -> f64 {
        self.points.len() as f64 / f64::from(self.points_per_second)
    }
}

/// Exposure grid resolution. Each spot is judged over 3x3 cells, which is about
/// a tenth of the full scan width.
const GRID: usize = 64;

/// Last stage before the hardware. Trusts nothing the earlier stages did.
pub(crate) struct SafetyGuard {
    points: Vec<LaserPoint>,
    exposure: Vec<f32>,
    /// Allowed brightness factor per cell.
    allowance: Vec<f32>,
    /// Checked colours still waiting for the mirrors.
    pending: DelayLine<Color>,
    last: Point,
    /// Dark whatever the settings of the interface say.
    blocked: Arc<BlockedArea>,
    /// See [`Self::set_dimmer`].
    dimmer: f32,
}

impl SafetyGuard {
    pub fn new(blocked: Arc<BlockedArea>) -> Self {
        Self {
            points: Vec::with_capacity(MAX_FRAME_POINTS),
            exposure: vec![0.0; GRID * GRID],
            allowance: vec![1.0; GRID * GRID],
            pending: DelayLine::new(Color::BLACK),
            last: Point::default(),
            blocked,
            dimmer: 1.0,
        }
    }

    /// Counts from the next frame on. The caller keeps a reference to the old area,
    /// so that it is not freed here.
    pub fn block(&mut self, blocked: Arc<BlockedArea>) {
        self.blocked = blocked;
    }

    /// Where the galvos will be once everything checked so far has been played.
    pub fn last_position(&self) -> Point {
        self.last
    }

    /// Continues from where another guard has left the mirrors.
    pub fn follow(&mut self, other: &Self) {
        self.last = other.last;
    }

    /// Checks one frame. A frame that breaks a galvo limit or contains invalid
    /// numbers is replaced by darkness as a whole; the flag reports that.
    pub fn check<'a>(
        &'a mut self,
        raw: &[LaserPoint],
        config: &InterfaceConfig,
        dark: bool,
        start_s: f64,
    ) -> (SafeFrame<'a>, bool) {
        let fault = !self.is_drivable(raw, config);
        self.points.clear();
        if fault || dark {
            // Nothing held back may light up later.
            self.pending = DelayLine::new(Color::BLACK);
        }
        if fault {
            // Rest in the dark for as long as the frame would have lasted.
            let count = raw.len().clamp(1, MAX_FRAME_POINTS);
            let rest = LaserPoint {
                pos: self.last,
                color: Color::BLACK,
            };
            self.points.resize(count, rest);
        } else {
            self.points.extend_from_slice(raw);
            if dark {
                for p in &mut self.points {
                    p.color = Color::BLACK;
                }
            } else {
                self.limit_master(config.safety.max_intensity);
                self.limit_zones(config);
                self.limit_exposure(config.safety.max_spot_exposure);
                self.dim();
                self.delay_colors(config);
            }
            self.last = self.points[self.points.len() - 1].pos;
        }
        let frame = SafeFrame {
            points: &self.points,
            points_per_second: config.scanner.points_per_second,
            start_s,
        };
        (frame, fault)
    }

    fn is_drivable(&self, raw: &[LaserPoint], config: &InterfaceConfig) -> bool {
        let scanner = &config.scanner;
        let lit_limit = scanner.max_lit_step * 1.01 + 1e-4;
        let any_limit = scanner.max_lit_step.max(scanner.blank_step) * 1.01 + 1e-4;
        let mut from = self.last;
        !raw.is_empty()
            && raw.len() <= MAX_FRAME_POINTS
            && raw.iter().all(|p| {
                let c = p.color;
                let step = from.distance(p.pos);
                from = p.pos;
                p.pos.is_normalised()
                    && [c.r, c.g, c.b].iter().all(|v| (0.0..=1.0).contains(v))
                    && step <= if c.is_lit() { lit_limit } else { any_limit }
            })
    }

    /// Until here every colour was judged at the place where it should appear,
    /// which is where the mirrors are once they have caught up. Zones are applied
    /// a second time at the commanded place, in case the delay is set wrong.
    fn delay_colors(&mut self, config: &InterfaceConfig) {
        let delay = config.scanner.color_delay_points();
        for p in &mut self.points {
            p.color = self.pending.push(p.color, delay);
        }
        if delay > 0 {
            self.limit_zones(config);
        }
    }

    fn limit_zones(&mut self, config: &InterfaceConfig) {
        for zone in &config.safety.zones {
            self.limit_where(zone.max_intensity, |from, to| touches(zone, from, to));
        }
        let blocked = self.blocked.clone();
        if !blocked.is_empty() {
            self.limit_where(0.0, |from, to| blocked.crosses(from, to));
        }
    }

    /// Share of the light that the show lets through, from the next frame on. What
    /// is not a number is dark, and above 1 nothing gets brighter.
    pub fn set_dimmer(&mut self, dimmer: f32) {
        self.dimmer = if dimmer.is_nan() {
            0.0
        } else {
            dimmer.clamp(0.0, 1.0)
        };
    }

    /// Behind the limits. In front of them half the light would still be cut to the
    /// same limit, and a standing beam would look as bright as before.
    fn dim(&mut self) {
        if self.dimmer < 1.0 {
            for p in &mut self.points {
                p.color = p.color.scaled(self.dimmer);
            }
        }
    }

    fn limit_master(&mut self, max: f32) {
        for p in &mut self.points {
            p.color = capped(p.color, max);
        }
    }

    /// Also catches lines that cross a zone between two points outside of it.
    /// Both ends are dimmed, because colour and position are never perfectly
    /// aligned on real hardware.
    fn limit_where(&mut self, max: f32, touches: impl Fn(Point, Point) -> bool) {
        let mut from = self.last;
        for i in 0..self.points.len() {
            let to = self.points[i].pos;
            if touches(from, to) {
                self.points[i].color = capped(self.points[i].color, max);
                if i > 0 {
                    self.points[i - 1].color = capped(self.points[i - 1].color, max);
                }
            }
            from = to;
        }
    }

    /// Keeps the light on every spot at or below `max` of the frame's duration.
    fn limit_exposure(&mut self, max: f32) {
        self.exposure.fill(0.0);
        let share = 1.0 / self.points.len() as f32;
        for p in &self.points {
            self.exposure[cell(p.pos)] += p.color.level() * share;
        }
        // A cell's factor is the strictest of all spots it belongs to, so that
        // the sum over every 3x3 spot ends up within the limit.
        self.allowance.fill(1.0);
        for center in 0..GRID * GRID {
            let sum: f32 = neighbours(center).map(|c| self.exposure[c]).sum();
            if sum > max {
                let factor = max / sum;
                for c in neighbours(center) {
                    self.allowance[c] = self.allowance[c].min(factor);
                }
            }
        }
        for p in &mut self.points {
            p.color = p.color.scaled(self.allowance[cell(p.pos)]);
        }
    }
}

fn capped(color: Color, max: f32) -> Color {
    let level = color.level();
    if level > max {
        color.scaled(max / level)
    } else {
        color
    }
}

fn cell(p: Point) -> usize {
    let index = |v: f32| (((v + 1.0) * 0.5 * GRID as f32) as usize).min(GRID - 1);
    index(p.y) * GRID + index(p.x)
}

fn neighbours(center: usize) -> impl Iterator<Item = usize> {
    let (row, col) = (center / GRID, center % GRID);
    let range = |i: usize| i.saturating_sub(1)..=(i + 1).min(GRID - 1);
    range(row).flat_map(move |r| range(col).map(move |c| r * GRID + c))
}

fn touches(zone: &SafetyZone, a: Point, b: Point) -> bool {
    let mut inside = false;
    let outline = &zone.outline;
    let mut from = outline[outline.len() - 1];
    for &to in outline {
        if segment_distance(a, b, from, to) <= zone.margin {
            return true;
        }
        // Even-odd ray cast. One end is enough: with no edge crossed, both ends
        // are on the same side.
        if (from.y > a.y) != (to.y > a.y)
            && a.x < (to.x - from.x) * (a.y - from.y) / (to.y - from.y) + from.x
        {
            inside = !inside;
        }
        from = to;
    }
    inside
}

fn segment_distance(a: Point, b: Point, c: Point, d: Point) -> f32 {
    let side = |p: Point, q: Point, r: Point| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    if side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0 {
        return 0.0;
    }
    point_distance(a, c, d)
        .min(point_distance(b, c, d))
        .min(point_distance(c, a, b))
        .min(point_distance(d, a, b))
}

fn point_distance(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    p.distance(Point::new(a.x + t * dx, a.y + t * dy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(x: f32, y: f32) -> LaserPoint {
        LaserPoint {
            pos: Point::new(x, y),
            color: Color::WHITE,
        }
    }

    fn config() -> InterfaceConfig {
        let mut c = InterfaceConfig::new("test");
        c.safety.max_spot_exposure = 1.0;
        c
    }

    /// Horizontal line through the centre, starting at the origin.
    fn line() -> Vec<LaserPoint> {
        (0..=50).map(|i| lit(i as f32 * 0.02, 0.0)).collect()
    }

    #[test]
    fn standing_beam_is_dimmed_to_the_exposure_limit() {
        let mut c = config();
        c.safety.max_spot_exposure = 0.1;
        let mut guard = SafetyGuard::new(Arc::default());
        for count in [1, 10, 1000] {
            let raw = vec![lit(0.0, 0.0); count];
            let (frame, fault) = guard.check(&raw, &c, false, 0.0);
            assert!(!fault);
            let mean: f32 =
                frame.points().iter().map(|p| p.color.level()).sum::<f32>() / count as f32;
            assert!(mean <= 0.1001, "{count} points: {mean}");
        }
    }

    #[test]
    fn dimmer_works_on_standing_beams_and_never_adds_light() {
        let mut c = config();
        c.safety.max_spot_exposure = 0.1;
        c.safety.max_intensity = 0.5;
        let level = |raw: &[LaserPoint], dimmer: f32| {
            let mut guard = SafetyGuard::new(Arc::default());
            guard.set_dimmer(dimmer);
            let (frame, fault) = guard.check(raw, &c, false, 0.0);
            assert!(!fault);
            let levels = frame.points().iter().map(|p| p.color.level());
            levels.fold(0.0, f32::max)
        };
        // One is held down by the limit for spots, the other by the one for all.
        for raw in [vec![lit(0.0, 0.0); 100], line()] {
            let full = level(&raw, 1.0);
            assert!(full > 0.0);
            for dimmer in [0.0, 0.25, 0.8] {
                assert!((level(&raw, dimmer) - full * dimmer).abs() < 1e-6);
            }
            assert_eq!(level(&raw, 7.0), full);
            for dark in [-1.0, f32::NAN, f32::NEG_INFINITY] {
                assert_eq!(level(&raw, dark), 0.0);
            }
        }
    }

    #[test]
    fn exposure_limit_holds_on_every_spot() {
        let mut c = config();
        c.safety.max_spot_exposure = 0.05;
        // A line that gets slower and slower: neighbouring spots differ a lot.
        let raw: Vec<_> = (0..200).map(|i| lit(1.0 - 0.97f32.powi(i), 0.0)).collect();
        let mut guard = SafetyGuard::new(Arc::default());
        let (frame, fault) = guard.check(&raw, &c, false, 0.0);
        assert!(!fault);
        let mut grid = vec![0.0; GRID * GRID];
        for p in frame.points() {
            grid[cell(p.pos)] += p.color.level() / 200.0;
        }
        for i in 0..GRID * GRID {
            let sum: f32 = neighbours(i).map(|c| grid[c]).sum();
            assert!(sum <= 0.0501, "{sum}");
        }
    }

    #[test]
    fn zone_is_dark_even_when_points_jump_across_it() {
        let mut c = config();
        // Narrower than the point spacing, lying between two points.
        c.safety.zones.push(SafetyZone {
            name: "thin".into(),
            outline: vec![
                Point::new(0.505, -0.5),
                Point::new(0.515, -0.5),
                Point::new(0.515, 0.5),
                Point::new(0.505, 0.5),
            ],
            max_intensity: 0.0,
            margin: 0.0,
        });
        let mut guard = SafetyGuard::new(Arc::default());
        let (frame, _) = guard.check(&line(), &c, false, 0.0);
        let dark: Vec<f32> = frame
            .points()
            .iter()
            .filter(|p| !p.color.is_lit())
            .map(|p| p.pos.x)
            .collect();
        assert_eq!(dark.len(), 2, "{dark:?}");
        assert!(dark[0] < 0.505 && dark[1] > 0.515);
    }

    #[test]
    fn zone_margin_and_partial_dimming_apply() {
        let mut c = config();
        c.safety.zones.push(SafetyZone {
            name: "audience".into(),
            outline: vec![
                Point::new(-1.0, -1.0),
                Point::new(1.0, -1.0),
                Point::new(1.0, -0.1),
                Point::new(-1.0, -0.1),
            ],
            max_intensity: 0.2,
            margin: 0.15,
        });
        let mut guard = SafetyGuard::new(Arc::default());
        let (frame, _) = guard.check(&line(), &c, false, 0.0);
        assert!(frame.points().iter().all(|p| p.color.level() <= 0.2001));
    }

    #[test]
    fn light_follows_the_mirrors_across_frames() {
        let mut c = config();
        c.scanner.color_delay_us = 200.0; // 6 points at 30 kpps
        let mut guard = SafetyGuard::new(Arc::default());
        let mut raw = line();
        for p in &mut raw[..20] {
            p.color = Color::BLACK;
        }
        let first_lit = |points: &[LaserPoint]| points.iter().position(|p| p.color.is_lit());
        let (frame, _) = guard.check(&raw, &c, false, 0.0);
        assert_eq!(first_lit(frame.points()), Some(26));

        // The last six colours come with the next frame, and then it is dark.
        let end = LaserPoint {
            pos: raw[50].pos,
            color: Color::BLACK,
        };
        let (frame, _) = guard.check(&[end; 20], &c, false, 0.0);
        let lit: Vec<_> = frame.points().iter().map(|p| p.color.is_lit()).collect();
        assert_eq!(lit.iter().filter(|l| **l).count(), 6);
        assert!(lit[..6].iter().all(|l| *l));
    }

    #[test]
    fn blackout_also_drops_delayed_light() {
        let mut c = config();
        c.scanner.color_delay_us = 500.0;
        let mut guard = SafetyGuard::new(Arc::default());
        guard.check(&line(), &c, false, 0.0);
        let rest = [LaserPoint {
            pos: Point::new(1.0, 0.0),
            color: Color::BLACK,
        }; 30];
        for dark in [true, false] {
            let (frame, fault) = guard.check(&rest, &c, dark, 0.0);
            assert!(!fault);
            assert!(frame.points().iter().all(|p| !p.color.is_lit()));
        }
    }

    #[test]
    fn delayed_light_stays_out_of_zones() {
        let mut c = config();
        c.scanner.color_delay_us = 200.0;
        c.safety.zones.push(SafetyZone {
            name: "right".into(),
            outline: vec![
                Point::new(0.5, -1.0),
                Point::new(1.0, -1.0),
                Point::new(1.0, 1.0),
                Point::new(0.5, 1.0),
            ],
            max_intensity: 0.0,
            margin: 0.0,
        });
        let mut guard = SafetyGuard::new(Arc::default());
        let (frame, _) = guard.check(&line(), &c, false, 0.0);
        let points = frame.points();
        for (i, p) in points.iter().enumerate().filter(|(_, p)| p.color.is_lit()) {
            assert!(p.pos.x < 0.5, "commanded place {:?}", p.pos);
            assert!(points[i - 6].pos.x < 0.5, "real place");
        }
        assert!(points.iter().any(|p| p.color.is_lit()));
    }

    #[test]
    fn blocked_area_is_dark_whatever_the_zones_allow() {
        // A single cell, and a border as wide as one: narrower than the steps of
        // the line.
        let column = BlockedArea::cell(Point::new(0.51, 0.0)).1;
        let mut area = BlockedArea::default();
        for row in 0..BlockedArea::CELLS {
            area.block(row, (column, column));
        }
        for delay_us in [0.0, 200.0] {
            let mut c = config();
            c.scanner.color_delay_us = delay_us;
            let mut guard = SafetyGuard::new(Arc::new(area.clone()));
            let (frame, fault) = guard.check(&line(), &c, false, 0.0);
            assert!(!fault);
            let points = frame.points();
            let delay = c.scanner.color_delay_points();
            assert!(points.iter().any(|p| p.color.is_lit()));
            for i in 1..points.len() {
                // Where it is sent, and where it appears.
                for at in [Some(i), i.checked_sub(delay)] {
                    let Some(at) = at.filter(|at| *at > 0) else {
                        continue;
                    };
                    if points[i].color.is_lit() {
                        assert!(!area.crosses(points[at - 1].pos, points[at].pos), "{i}");
                    }
                }
            }
            guard.block(Arc::new(BlockedArea::everything()));
            let back: Vec<_> = line().into_iter().rev().collect();
            let (frame, _) = guard.check(&back, &c, false, 0.0);
            assert!(frame.points().iter().all(|p| !p.color.is_lit()));
        }
    }

    #[test]
    fn bad_frames_become_darkness_and_the_next_good_one_plays() {
        let c = config();
        let mut guard = SafetyGuard::new(Arc::default());
        for bad in [
            vec![],
            vec![lit(f32::NAN, 0.0)],
            vec![lit(0.9, 0.9)],
            vec![LaserPoint {
                pos: Point::default(),
                color: Color::new(f32::INFINITY, 0.0, 0.0),
            }],
        ] {
            let (frame, fault) = guard.check(&bad, &c, false, 0.0);
            assert!(fault);
            assert!(!frame.points().is_empty());
            assert!(frame.points().iter().all(|p| !p.color.is_lit()));
            assert_eq!(guard.last_position(), Point::default());
        }
        let (frame, fault) = guard.check(&line(), &c, false, 0.0);
        assert!(!fault && frame.points().iter().any(|p| p.color.is_lit()));
    }
}
