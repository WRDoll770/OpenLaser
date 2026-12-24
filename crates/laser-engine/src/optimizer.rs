use core_model::{Color, Point, ScannerProfile};

use crate::frame::{LaserPoint, MAX_FRAME_POINTS};
use crate::paths::{MAX_SPANS, PathBuffer, SpanKind};

/// Turns paths into evenly spaced points the galvos can follow.
pub(crate) struct PointOptimizer {
    points: Vec<LaserPoint>,
    /// Paths of this frame that are not drawn yet.
    waiting: Vec<usize>,
    pos: Point,
    full: bool,
}

impl PointOptimizer {
    pub fn new() -> Self {
        Self {
            points: Vec::with_capacity(MAX_FRAME_POINTS),
            waiting: Vec::with_capacity(MAX_SPANS),
            pos: Point::default(),
            full: false,
        }
    }

    /// Renders one frame starting from the galvo position `from`. The flag is
    /// true if the frame had to be cut off because it was too complex.
    pub fn render(
        &mut self,
        paths: &PathBuffer,
        scanner: &ScannerProfile,
        from: Point,
    ) -> (&[LaserPoint], bool) {
        self.points.clear();
        self.pos = from;
        self.full = false;

        let lit_step = lit_step(paths, scanner);
        self.waiting.clear();
        self.waiting.extend(0..paths.len());
        while let Some((index, reversed)) = self.take_nearest(paths) {
            let (span, vertices) = paths.get(index);
            // Beams outside the scan field are dropped, not pushed to its edge.
            if span.kind == SpanKind::Beam && !vertices[0].is_normalised() {
                continue;
            }
            let route = Route {
                vertices,
                start: match span.kind {
                    SpanKind::Closed => nearest_vertex(vertices, self.pos),
                    _ => 0,
                },
                reversed,
                closed: span.kind == SpanKind::Closed,
            };
            self.travel(clamp(route.at(0)), scanner);
            match span.kind {
                SpanKind::Beam => self.rest(scanner.beam_dwell, span.color),
                _ => self.draw(&route, span.color, lit_step, scanner),
            }
        }
        let min_points = (scanner.points_per_second / u32::from(scanner.max_fps)) as usize;
        while self.points.len() < min_points.max(1) {
            self.push(self.pos, Color::BLACK);
        }
        (&self.points, self.full)
    }

    /// Picks the path that begins closest to the current position, so that dark
    /// ways stay short. The flag says to draw it from its end.
    fn take_nearest(&mut self, paths: &PathBuffer) -> Option<(usize, bool)> {
        let mut best = None;
        let mut best_distance = f32::INFINITY;
        for (place, &index) in self.waiting.iter().enumerate() {
            let (span, v) = paths.get(index);
            let to_start = self.pos.distance(v[0]);
            // Closed paths can begin anywhere; the exact place is looked up only
            // for the chosen one to keep this quick.
            let (distance, reversed) = match span.kind {
                SpanKind::Open => {
                    let to_end = self.pos.distance(v[v.len() - 1]);
                    (to_start.min(to_end), to_end < to_start)
                }
                _ => (to_start, false),
            };
            // The first one also counts if its distance is not a number, so that
            // every path gets its turn.
            if best.is_none() || distance < best_distance {
                best = Some((place, reversed));
                best_distance = distance;
            }
        }
        best.map(|(place, reversed)| (self.waiting.swap_remove(place), reversed))
    }

    /// Moves in the dark and waits until the galvos have settled.
    fn travel(&mut self, to: Point, scanner: &ScannerProfile) {
        self.line(self.pos, to, Color::BLACK, scanner.blank_step);
        self.rest(scanner.settle_points, Color::BLACK);
    }

    fn draw(&mut self, route: &Route<'_>, color: Color, step: f32, scanner: &ScannerProfile) {
        let n = route.vertices.len();
        let targets = if route.closed { n } else { n - 1 };
        for i in 1..=targets {
            let (prev, here) = (route.at(i - 1), route.at(i));
            self.line(prev, here, color, step);
            let has_next = route.closed || i < targets;
            if has_next && here.is_normalised() {
                let turn = turn(prev, here, route.at(i + 1));
                let dwell = f32::from(scanner.corner_dwell) * turn;
                self.rest(dwell.round() as u16, color);
            }
        }
    }

    /// Parts outside the scan field run along its edge in the dark.
    fn line(&mut self, from: Point, to: Point, color: Color, step: f32) {
        let steps = steps(from, to, step);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            let visible = p.is_normalised();
            self.push(clamp(p), if visible { color } else { Color::BLACK });
        }
    }

    fn rest(&mut self, count: u16, color: Color) {
        for _ in 0..count {
            self.push(self.pos, color);
        }
    }

    fn push(&mut self, pos: Point, color: Color) {
        if self.points.len() < MAX_FRAME_POINTS {
            self.points.push(LaserPoint { pos, color });
            self.pos = pos;
        } else {
            self.full = true;
        }
    }
}

/// Order in which the vertices of one path are visited.
struct Route<'a> {
    vertices: &'a [Point],
    start: usize,
    reversed: bool,
    closed: bool,
}

impl Route<'_> {
    fn at(&self, i: usize) -> Point {
        let n = self.vertices.len();
        let i = (self.start + i) % n;
        self.vertices[if self.reversed { n - 1 - i } else { i }]
    }
}

fn nearest_vertex(vertices: &[Point], to: Point) -> usize {
    let distance = |i: &usize| vertices[*i].distance(to);
    (0..vertices.len())
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .unwrap_or(0)
}

/// Uses the fine spacing if the frame stays above the minimum rate, otherwise
/// widens it as far as the galvos allow.
fn lit_step(paths: &PathBuffer, scanner: &ScannerProfile) -> f32 {
    let mut length = 0.0;
    for (span, v) in paths.iter() {
        length += v.windows(2).map(|w| w[0].distance(w[1])).sum::<f32>();
        if span.kind == SpanKind::Closed {
            length += v[v.len() - 1].distance(v[0]);
        }
    }
    let budget = scanner.points_per_second as f32 / f32::from(scanner.min_fps);
    (length / budget).clamp(scanner.lit_step, scanner.max_lit_step)
}

fn steps(from: Point, to: Point, step: f32) -> u32 {
    // Saturates for absurd or non-finite input; the frame limit then applies.
    ((from.distance(to) / step).ceil() as u32).min(MAX_FRAME_POINTS as u32 + 1)
}

/// Change of direction, 0 = straight on, 1 = reversal.
fn turn(prev: Point, here: Point, next: Point) -> f32 {
    let (ax, ay) = (here.x - prev.x, here.y - prev.y);
    let (bx, by) = (next.x - here.x, next.y - here.y);
    let angle = (ax * by - ay * bx).atan2(ax * bx + ay * by);
    angle.abs() / std::f32::consts::PI
}

fn clamp(p: Point) -> Point {
    Point::new(p.x.clamp(-1.0, 1.0), p.y.clamp(-1.0, 1.0))
}

#[cfg(test)]
mod tests {
    use core_model::{Effects, GeometricCorrection, Geometry, Param, Shape, VectorPath};

    use super::*;

    fn paths(geometries: Vec<Geometry>, effects: Effects) -> PathBuffer {
        let shape = Shape::new(
            "s",
            geometries
                .into_iter()
                .map(|geometry| VectorPath {
                    color: Color::WHITE,
                    geometry,
                })
                .collect(),
        );
        let mut buffer = PathBuffer::new();
        buffer.add_shape(
            &shape,
            &effects.resolve(0.0),
            &GeometricCorrection::default(),
        );
        buffer
    }

    fn square(half: f32) -> Geometry {
        Geometry::Polygon {
            points: [(-half, -half), (half, -half), (half, half), (-half, half)]
                .map(|(x, y)| Point::new(x, y))
                .to_vec(),
        }
    }

    fn assert_steps(points: &[LaserPoint], scanner: &ScannerProfile) {
        let mut from = Point::default();
        for p in points {
            let limit = if p.color.is_lit() {
                scanner.max_lit_step
            } else {
                scanner.max_lit_step.max(scanner.blank_step)
            };
            assert!(from.distance(p.pos) <= limit + 1e-4);
            from = p.pos;
        }
    }

    #[test]
    fn travels_dark_and_rests_at_corners() {
        let scanner = ScannerProfile::default();
        let mut optimizer = PointOptimizer::new();
        let buffer = paths(vec![square(0.5)], Effects::default());
        let (points, cut) = optimizer.render(&buffer, &scanner, Point::default());
        assert!(!cut);
        assert_steps(points, &scanner);
        let first_lit = points.iter().position(|p| p.color.is_lit()).unwrap();
        assert!(first_lit > usize::from(scanner.settle_points));
        let corner = Point::new(0.5, 0.5);
        let resting = points.iter().filter(|p| p.pos.distance(corner) < 1e-4);
        // Arrival plus half of the reversal dwell for a right angle.
        assert_eq!(resting.count(), 1 + usize::from(scanner.corner_dwell) / 2);
    }

    #[test]
    fn dark_ways_stay_short() {
        let scanner = ScannerProfile {
            max_fps: 200,
            ..ScannerProfile::default()
        };
        // Vertical lines from left to right, given in a scattered order.
        let lines: Vec<_> = (0..16)
            .map(|i| {
                let x = (i * 7 % 16) as f32 / 8.0 - 0.95;
                Geometry::Polyline {
                    points: vec![Point::new(x, -0.8), Point::new(x, 0.8)],
                }
            })
            .collect();
        let as_given: f32 = {
            let mut pos = Point::default();
            let mut sum = 0.0;
            for line in &lines {
                let Geometry::Polyline { points } = line else {
                    unreachable!()
                };
                sum += pos.distance(points[0]);
                pos = points[1];
            }
            sum
        };
        let buffer = paths(lines, Effects::default());
        let mut optimizer = PointOptimizer::new();
        let (points, _) = optimizer.render(&buffer, &scanner, Point::default());
        assert_steps(points, &scanner);
        let (mut dark, mut lit, mut from) = (0.0, 0.0, Point::default());
        for p in points {
            let way = from.distance(p.pos);
            if p.color.is_lit() {
                lit += way
            } else {
                dark += way
            }
            from = p.pos;
        }
        assert!((lit - 16.0 * 1.6).abs() < 1e-3, "all lines drawn: {lit}");
        assert!(dark < as_given / 4.0, "{dark} instead of {as_given}");
    }

    #[test]
    fn closed_paths_begin_at_the_nearest_corner() {
        let scanner = ScannerProfile::default();
        let buffer = paths(vec![square(0.5)], Effects::default());
        let mut optimizer = PointOptimizer::new();
        let near = Point::new(0.6, 0.6);
        let (points, _) = optimizer.render(&buffer, &scanner, near);
        let first = points.iter().position(|p| p.color.is_lit()).unwrap();
        assert!(points[first - 1].pos.distance(Point::new(0.5, 0.5)) < 1e-4);
    }

    #[test]
    fn parts_outside_the_field_are_dark() {
        let scanner = ScannerProfile::default();
        let zoomed = Effects {
            zoom: Param::fixed(1.0),
            offset_x: Param::fixed(0.8),
            ..Effects::default()
        };
        let buffer = paths(vec![square(0.5)], zoomed);
        let mut optimizer = PointOptimizer::new();
        let (points, _) = optimizer.render(&buffer, &scanner, Point::default());
        assert_steps(points, &scanner);
        assert!(points.iter().all(|p| p.pos.is_normalised()));
        // The right edge would be at x = 1.3 and must not show up at x = 1.
        assert!(
            points
                .iter()
                .all(|p| !(p.color.is_lit() && p.pos.x > 0.999 && p.pos.y.abs() < 0.49))
        );
    }

    #[test]
    fn widens_spacing_for_large_frames_but_respects_the_galvo_limit() {
        let scanner = ScannerProfile::default();
        let mut optimizer = PointOptimizer::new();
        let one = paths(vec![square(0.9)], Effects::default());
        let many = paths(vec![square(0.9); 12], Effects::default());
        let (points, _) = optimizer.render(&one, &scanner, Point::default());
        let fine = points.len();
        let (points, cut) = optimizer.render(&many, &scanner, Point::default());
        assert!(!cut);
        assert!(points.len() < fine * 8, "{} vs {fine}", points.len());
        assert_steps(points, &scanner);
    }

    #[test]
    fn empty_scene_is_a_dark_frame_of_minimum_length() {
        let scanner = ScannerProfile::default();
        let mut optimizer = PointOptimizer::new();
        let at = Point::new(0.3, 0.3);
        let (points, _) = optimizer.render(&PathBuffer::new(), &scanner, at);
        assert_eq!(points.len(), 300);
        assert!(points.iter().all(|p| p.pos == at && !p.color.is_lit()));
    }

    #[test]
    fn overload_is_cut_off_instead_of_growing() {
        let scanner = ScannerProfile::default();
        let mut optimizer = PointOptimizer::new();
        let buffer = paths(vec![square(1.0); 200], Effects::default());
        let (points, cut) = optimizer.render(&buffer, &scanner, Point::default());
        assert!(cut);
        assert_eq!(points.len(), MAX_FRAME_POINTS);
    }
}
