use core_model::{Color, GeometricCorrection, Geometry, Point, ResolvedEffects, Shape};

const MAX_VERTICES: usize = 16_384;
pub(crate) const MAX_SPANS: usize = 1024;
const CIRCLE_SEGMENTS: u32 = 72;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SpanKind {
    Open,
    Closed,
    /// A single resting beam.
    Beam,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Span {
    start: usize,
    end: usize,
    pub kind: SpanKind,
    pub color: Color,
}

/// Straight-line paths of one frame in scanner space. Never reallocates.
pub(crate) struct PathBuffer {
    vertices: Vec<Point>,
    spans: Vec<Span>,
    overflowed: bool,
}

impl PathBuffer {
    pub fn new() -> Self {
        Self {
            vertices: Vec::with_capacity(MAX_VERTICES),
            spans: Vec::with_capacity(MAX_SPANS),
            overflowed: false,
        }
    }

    pub fn clear(&mut self) {
        self.vertices.clear();
        self.spans.clear();
        self.overflowed = false;
    }

    /// True if something was left out because the frame was too complex.
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn get(&self, index: usize) -> (Span, &[Point]) {
        let span = self.spans[index];
        (span, &self.vertices[span.start..span.end])
    }

    pub fn iter(&self) -> impl Iterator<Item = (Span, &[Point])> {
        self.spans
            .iter()
            .map(|s| (*s, &self.vertices[s.start..s.end]))
    }

    pub fn add_shape(
        &mut self,
        shape: &Shape,
        effects: &ResolvedEffects,
        correction: &GeometricCorrection,
    ) {
        if effects.is_dark() {
            return;
        }
        let (sin, cos) = (correction.rotation_turns * std::f32::consts::TAU).sin_cos();
        let place = |p: Point| {
            let p = effects.point(p);
            let (x, y) = (p.x * correction.scale_x, p.y * correction.scale_y);
            Point::new(
                x * cos - y * sin + correction.offset.x,
                x * sin + y * cos + correction.offset.y,
            )
        };
        for path in &shape.paths {
            let color = effects.color(path.color);
            if !color.is_lit() {
                continue;
            }
            match &path.geometry {
                Geometry::Polyline { points } => {
                    self.push(SpanKind::Open, color, points.iter().map(|p| place(*p)));
                }
                Geometry::Polygon { points } => {
                    self.push(SpanKind::Closed, color, points.iter().map(|p| place(*p)));
                }
                Geometry::Circle { center, radius } => {
                    let on_circle = |i| {
                        let angle = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
                        place(Point::new(
                            center.x + radius * angle.cos(),
                            center.y + radius * angle.sin(),
                        ))
                    };
                    self.push(SpanKind::Closed, color, (0..CIRCLE_SEGMENTS).map(on_circle));
                }
                Geometry::BeamFan { from, to, count } => {
                    for i in 0..*count {
                        let t = if *count == 1 {
                            0.5
                        } else {
                            f32::from(i) / f32::from(count - 1)
                        };
                        let p =
                            Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
                        self.push(SpanKind::Beam, color, std::iter::once(place(p)));
                    }
                }
            }
        }
    }

    fn push(&mut self, kind: SpanKind, color: Color, points: impl ExactSizeIterator<Item = Point>) {
        let start = self.vertices.len();
        if start + points.len() > MAX_VERTICES || self.spans.len() == MAX_SPANS {
            self.overflowed = true;
            return;
        }
        self.vertices.extend(points);
        self.spans.push(Span {
            start,
            end: self.vertices.len(),
            kind,
            color,
        });
    }
}
