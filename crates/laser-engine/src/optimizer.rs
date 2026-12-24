use core_model::{Color, Point, ScannerProfile};

use crate::frame::{LaserPoint, MAX_FRAME_POINTS};
use crate::paths::{PathBuffer, SpanKind};

/// Turns paths into evenly spaced points the galvos can follow.
pub(crate) struct PointOptimizer {
    points: Vec<LaserPoint>,
    pos: Point,
    full: bool,
}

impl PointOptimizer {
    pub fn new() -> Self {
        Self {
            points: Vec::with_capacity(MAX_FRAME_POINTS),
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
        for (span, vertices) in paths.iter() {
            // Beams outside the scan field are dropped, not pushed to its edge.
            if span.kind == SpanKind::Beam && !vertices[0].is_normalised() {
                continue;
            }
            self.travel(clamp(vertices[0]), scanner);
            match span.kind {
                SpanKind::Beam => self.rest(scanner.beam_dwell, span.color),
                kind => self.draw(
                    vertices,
                    kind == SpanKind::Closed,
                    span.color,
                    lit_step,
                    scanner,
                ),
            }
        }
        let min_points = (scanner.points_per_second / u32::from(scanner.max_fps)) as usize;
        while self.points.len() < min_points.max(1) {
            self.push(self.pos, Color::BLACK);
        }
        (&self.points, self.full)
    }

    /// Moves in the dark and waits until the galvos have settled.
    fn travel(&mut self, to: Point, scanner: &ScannerProfile) {
        self.line(self.pos, to, Color::BLACK, scanner.blank_step);
        self.rest(scanner.settle_points, Color::BLACK);
    }

    fn draw(
        &mut self,
        vertices: &[Point],
        closed: bool,
        color: Color,
        step: f32,
        scanner: &ScannerProfile,
    ) {
        let n = vertices.len();
        let targets = if closed { n } else { n - 1 };
        for i in 1..=targets {
            let (prev, here) = (vertices[i - 1], vertices[i % n]);
            self.line(prev, here, color, step);
            let next = if closed || i < targets {
                vertices[(i + 1) % n]
            } else {
                continue;
            };
            if here.is_normalised() {
                let dwell = f32::from(scanner.corner_dwell) * turn(prev, here, next);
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
