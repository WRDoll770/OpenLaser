//! Turns hand-drawn strokes into clean vector paths.

use std::ops::Range;

use crate::{Color, Geometry, Point, Shape, VectorPath};

/// A turn at least this sharp is meant as a corner and stays one.
const CORNER_TURN: f32 = std::f32::consts::PI / 3.0;
/// Length of the pieces that make up a curve.
const CURVE_STEP: f32 = 0.04;
/// Longer strokes are thinned out first, so that smoothing never takes long
/// enough to be noticed while drawing.
const MAX_INPUT: usize = 3000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrokeSmoothing {
    /// How far the result may stray from the drawn line. Larger is smoother.
    pub tolerance: f32,
    /// Joins start and end if they are at most this far apart.
    pub close_within: Option<f32>,
}

impl Default for StrokeSmoothing {
    fn default() -> Self {
        Self {
            tolerance: 0.012,
            close_within: Some(0.1),
        }
    }
}

impl StrokeSmoothing {
    /// Converts the raw pointer positions of one stroke. A mere click becomes a
    /// single beam. `None` if there is no usable position at all.
    ///
    /// The result always passes [`Shape::validate`], given a valid colour.
    pub fn apply(&self, raw: &[Point], color: Color) -> Option<VectorPath> {
        let mut tolerance = self.tolerance.clamp(0.002, 0.2);
        let points = without_jitter(raw, tolerance / 2.0);
        let first = *points.first()?;
        if points.iter().all(|p| p.distance(first) < 0.01) {
            return Some(VectorPath {
                color,
                geometry: Geometry::BeamFan {
                    from: first,
                    to: first,
                    count: 1,
                },
            });
        }

        let length: f32 = points.windows(2).map(|w| w[0].distance(w[1])).sum();
        let last = points[points.len() - 1];
        let closed = self
            .close_within
            .is_some_and(|gap| last.distance(first) <= gap && length > 3.0 * gap)
            && points.len() >= 4;

        loop {
            let curve = if closed {
                closed_curve(&points, tolerance)
            } else {
                open_curve(&points, tolerance)
            };
            if curve.len() <= Shape::MAX_POINTS_PER_PATH {
                let geometry = if closed && curve.len() >= 3 {
                    Geometry::Polygon { points: curve }
                } else {
                    Geometry::Polyline { points: curve }
                };
                return Some(VectorPath { color, geometry });
            }
            tolerance *= 2.0;
        }
    }
}

/// Drops unusable positions and those that hardly moved.
fn without_jitter(raw: &[Point], min_distance: f32) -> Vec<Point> {
    let mut points: Vec<Point> = Vec::with_capacity(raw.len());
    let mut skipped = None;
    for p in raw {
        if !(p.x.is_finite() && p.y.is_finite()) {
            continue;
        }
        let p = Point::new(p.x.clamp(-1.0, 1.0), p.y.clamp(-1.0, 1.0));
        if points.last().is_none_or(|l| l.distance(p) >= min_distance) {
            points.push(p);
            skipped = None;
        } else {
            skipped = Some(p);
        }
    }
    // The stroke ends where the pointer was let go.
    if let (Some(end), true) = (skipped, points.len() > 1) {
        let at = points.len() - 1;
        points[at] = end;
    }
    if points.len() > MAX_INPUT {
        let last = points.len() - 1;
        points = (0..MAX_INPUT)
            .map(|i| points[i * last / (MAX_INPUT - 1)])
            .collect();
    }
    points
}

fn open_curve(points: &[Point], tolerance: f32) -> Vec<Point> {
    let kept = simplify(points, 0..points.len(), tolerance);
    let mut nodes: Vec<_> = kept
        .iter()
        .map(|&i| {
            let turn = turn_at(points, i, tolerance, false);
            (points[i], turn >= CORNER_TURN)
        })
        .collect();
    let last = nodes.len() - 1;
    nodes[0].1 = true;
    nodes[last].1 = true;
    let mut out = vec![nodes[0].0];
    for i in 0..last {
        let before = nodes[i.saturating_sub(1)].0;
        let after = nodes[(i + 2).min(last)].0;
        curve(before, nodes[i], nodes[i + 1], after, &mut out);
    }
    out
}

fn closed_curve(points: &[Point], tolerance: f32) -> Vec<Point> {
    // Start and end nearly meet; keep one of them.
    let points = &points[..points.len() - 1];
    // Two halves between the start and the point farthest from it.
    let far = (0..points.len())
        .max_by(|a, b| {
            let d = |i: &usize| points[*i].distance(points[0]);
            d(a).total_cmp(&d(b))
        })
        .unwrap_or(0);
    let mut around = points.to_vec();
    around.push(points[0]);
    let mut kept = simplify(&around, 0..far + 1, tolerance);
    kept.pop();
    kept.extend(simplify(&around, far..around.len(), tolerance));
    kept.pop();

    let mut nodes: Vec<_> = kept
        .iter()
        .map(|&i| {
            let turn = turn_at(points, i, tolerance, true);
            (points[i], turn >= CORNER_TURN)
        })
        .collect();
    // The drawing started somewhere on a side; that is not a feature.
    if nodes.len() > 3 {
        let n = nodes.len();
        let straight = segment_distance(nodes[0].0, nodes[n - 1].0, nodes[1].0) <= tolerance;
        if straight && !nodes[0].1 {
            nodes.remove(0);
        }
    }
    let n = nodes.len();
    let mut out = vec![nodes[0].0];
    for i in 0..n {
        let before = nodes[(i + n - 1) % n].0;
        let after = nodes[(i + 2) % n].0;
        curve(before, nodes[i], nodes[(i + 1) % n], after, &mut out);
    }
    out.pop();
    out
}

/// Ramer-Douglas-Peucker without recursion. Returns the indices to keep.
fn simplify(points: &[Point], range: Range<usize>, tolerance: f32) -> Vec<usize> {
    let mut kept = vec![range.start, range.end - 1];
    let mut open = vec![(range.start, range.end - 1)];
    while let Some((a, b)) = open.pop() {
        let farthest = (a + 1..b)
            .map(|i| (i, segment_distance(points[i], points[a], points[b])))
            .max_by(|x, y| x.1.total_cmp(&y.1));
        if let Some((i, distance)) = farthest
            && distance > tolerance
        {
            kept.push(i);
            open.extend([(a, i), (i, b)]);
        }
    }
    kept.sort_unstable();
    kept.dedup();
    kept
}

/// Change of direction around a drawn point, judged from a little further away
/// so that a trembling hand does not count.
fn turn_at(points: &[Point], i: usize, tolerance: f32, closed: bool) -> f32 {
    let reach = tolerance * 4.0;
    let (before, after) = (
        neighbour(points, i, reach, closed, false),
        neighbour(points, i, reach, closed, true),
    );
    let here = points[i];
    let (ax, ay) = (here.x - before.x, here.y - before.y);
    let (bx, by) = (after.x - here.x, after.y - here.y);
    (ax * by - ay * bx).atan2(ax * bx + ay * by).abs()
}

/// First point at least `reach` away from point `i`, or the end of the stroke.
fn neighbour(points: &[Point], i: usize, reach: f32, closed: bool, forward: bool) -> Point {
    let n = points.len();
    let mut at = i;
    for _ in 1..n {
        at = match (forward, closed) {
            (true, false) if at == n - 1 => break,
            (false, false) if at == 0 => break,
            (true, _) => (at + 1) % n,
            (false, _) => (at + n - 1) % n,
        };
        if points[at].distance(points[i]) >= reach {
            break;
        }
    }
    points[at]
}

/// Appends the way from `from` to `to`, without the start. The flag marks corners.
fn curve(
    before: Point,
    from: (Point, bool),
    to: (Point, bool),
    after: Point,
    out: &mut Vec<Point>,
) {
    let ((a, a_corner), (b, b_corner)) = (from, to);
    let length = a.distance(b);
    let chord = unit(a, b);
    let blend = |p: (f32, f32), q: (f32, f32)| {
        let (x, y) = (p.0 + q.0, p.1 + q.1);
        let len = x.hypot(y);
        if len > 1e-3 {
            (x / len, y / len)
        } else {
            chord
        }
    };
    let start = if a_corner {
        chord
    } else {
        blend(unit(before, a), chord)
    };
    let end = if b_corner {
        chord
    } else {
        blend(chord, unit(b, after))
    };
    let bend = |d: (f32, f32)| (d.0 * chord.1 - d.1 * chord.0).abs();
    if bend(start) > 0.02 || bend(end) > 0.02 {
        let steps = (length / CURVE_STEP).ceil().max(4.0) as u32;
        for i in 1..steps {
            let t = i as f32 / steps as f32;
            // Cubic Hermite curve.
            let (t2, t3) = (t * t, t * t * t);
            let (h_a, h_b) = (2.0 * t3 - 3.0 * t2 + 1.0, 3.0 * t2 - 2.0 * t3);
            let (h_start, h_end) = ((t3 - 2.0 * t2 + t) * length, (t3 - t2) * length);
            let x = h_a * a.x + h_b * b.x + h_start * start.0 + h_end * end.0;
            let y = h_a * a.y + h_b * b.y + h_start * start.1 + h_end * end.1;
            out.push(Point::new(x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0)));
        }
    }
    out.push(b);
}

fn unit(a: Point, b: Point) -> (f32, f32) {
    let len = a.distance(b);
    if len > 0.0 {
        ((b.x - a.x) / len, (b.y - a.y) / len)
    } else {
        (0.0, 0.0)
    }
}

fn segment_distance(p: Point, a: Point, b: Point) -> f32 {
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

    /// Repeatable stand-in for a trembling hand, at most `size` per axis.
    fn shaky(points: impl IntoIterator<Item = (f32, f32)>, size: f32) -> Vec<Point> {
        let mut seed = 12345u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 16) as f32 / 65535.0 * 2.0 - 1.0) * size
        };
        points
            .into_iter()
            .map(|(x, y)| Point::new(x + noise(), y + noise()))
            .collect()
    }

    fn circle(radius: f32) -> Vec<Point> {
        let points = (0..200).map(|i| {
            let angle = i as f32 / 200.0 * std::f32::consts::TAU;
            (radius * angle.cos(), radius * angle.sin())
        });
        shaky(points, 0.004)
    }

    fn rectangle() -> Vec<Point> {
        // Starts in the middle of the lower side.
        let corners = [
            (0.0, -0.4),
            (0.6, -0.4),
            (0.6, 0.4),
            (-0.6, 0.4),
            (-0.6, -0.4),
            (0.0, -0.4),
        ];
        let sides = corners.windows(2).flat_map(|w| {
            let ((ax, ay), (bx, by)) = (w[0], w[1]);
            (0..60).map(move |i| {
                let t = i as f32 / 60.0;
                (ax + (bx - ax) * t, ay + (by - ay) * t)
            })
        });
        shaky(sides.collect::<Vec<_>>(), 0.004)
    }

    fn apply(raw: &[Point]) -> Geometry {
        let path = StrokeSmoothing::default().apply(raw, Color::WHITE).unwrap();
        let shape = Shape::new("s", vec![path.clone()]);
        assert_eq!(shape.validate(), Ok(()));
        path.geometry
    }

    fn sharpest_turn(points: &[Point]) -> f32 {
        let n = points.len();
        (0..n)
            .map(|i| {
                let (ax, ay) = unit(points[(i + n - 1) % n], points[i]);
                let (bx, by) = unit(points[i], points[(i + 1) % n]);
                (ax * by - ay * bx).atan2(ax * bx + ay * by).abs()
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn shaky_circles_become_round_and_closed() {
        for radius in [0.12, 0.5, 0.9] {
            let Geometry::Polygon { points } = apply(&circle(radius)) else {
                panic!("not closed");
            };
            for p in &points {
                let error = (p.distance(Point::default()) - radius).abs();
                assert!(error < 0.02, "radius {radius}: off by {error}");
            }
            assert!(sharpest_turn(&points) < 0.7, "radius {radius} has corners");
        }
    }

    #[test]
    fn rectangle_keeps_its_corners_and_straight_sides() {
        let Geometry::Polygon { points } = apply(&rectangle()) else {
            panic!("not closed");
        };
        for (x, y) in [(0.6, -0.4), (0.6, 0.4), (-0.6, 0.4), (-0.6, -0.4)] {
            let corner = Point::new(x, y);
            let nearest = points
                .iter()
                .map(|p| p.distance(corner))
                .fold(9.0, f32::min);
            assert!(nearest < 0.02, "corner {corner:?} missed by {nearest}");
        }
        assert!(points.len() <= 8, "{} points for a rectangle", points.len());
    }

    #[test]
    fn line_stays_open_and_ends_where_drawn() {
        let raw = shaky((0..100).map(|i| (i as f32 / 100.0 - 0.5, 0.2)), 0.003);
        let Geometry::Polyline { points } = apply(&raw) else {
            panic!("closed");
        };
        assert_eq!((points[0], *points.last().unwrap()), (raw[0], raw[99]));
        assert!(points.len() <= 4, "{}", points.len());
    }

    #[test]
    fn closing_can_be_switched_off() {
        let smoothing = StrokeSmoothing {
            close_within: None,
            ..StrokeSmoothing::default()
        };
        let path = smoothing.apply(&circle(0.5), Color::WHITE).unwrap();
        assert!(matches!(path.geometry, Geometry::Polyline { .. }));
    }

    #[test]
    fn click_is_a_beam_and_nothing_is_nothing() {
        let p = Point::new(0.3, -0.2);
        for raw in [vec![p], vec![p; 20]] {
            assert!(matches!(
                apply(&raw),
                Geometry::BeamFan { from, count: 1, .. } if from == p
            ));
        }
        let smoothing = StrokeSmoothing::default();
        assert_eq!(smoothing.apply(&[], Color::WHITE), None);
        let nan = Point::new(f32::NAN, 0.0);
        assert_eq!(smoothing.apply(&[nan], Color::WHITE), None);
    }

    #[test]
    fn wild_input_still_gives_a_valid_path() {
        // Far outside the field and longer than a path may be.
        let raw = shaky((0..60_000).map(|_| (0.0, 0.0)), 3.0);
        apply(&raw);
        // Back and forth on the same line, and very short strokes.
        apply(&shaky((0..100).map(|i| ((i % 20) as f32 / 20.0, 0.0)), 0.0));
        for n in 2..8 {
            apply(&shaky((0..n).map(|i| (i as f32 * 0.02, 0.0)), 0.01));
        }
    }
}
