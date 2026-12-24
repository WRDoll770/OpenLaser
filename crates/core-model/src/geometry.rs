use serde::{Deserialize, Serialize};

use crate::{ModelError, ShapeId, ensure};

/// Position in normalised projection space, `-1.0..=1.0` on both axes, y up.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn is_normalised(self) -> bool {
        // NaN fails `contains`, so this also rejects non-finite values.
        (-1.0..=1.0).contains(&self.x) && (-1.0..=1.0).contains(&self.y)
    }

    pub fn distance(self, other: Self) -> f32 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

/// Linear RGB, each channel `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl Color {
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0);
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0);

    pub const fn new(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b }
    }

    /// Strongest channel; used as the brightness measure throughout.
    pub fn level(self) -> f32 {
        self.r.max(self.g).max(self.b)
    }

    pub fn is_lit(self) -> bool {
        self.level() > 0.0
    }

    pub fn scaled(self, factor: f32) -> Self {
        Self::new(self.r * factor, self.g * factor, self.b * factor)
    }

    /// Rotates the hue by `turns` (1.0 = full circle), keeping value and saturation.
    pub fn hue_shifted(self, turns: f32) -> Self {
        let max = self.level();
        let min = self.r.min(self.g).min(self.b);
        let chroma = max - min;
        if chroma <= f32::EPSILON || turns == 0.0 {
            return self;
        }
        let sextant = if max == self.r {
            (self.g - self.b) / chroma
        } else if max == self.g {
            (self.b - self.r) / chroma + 2.0
        } else {
            (self.r - self.g) / chroma + 4.0
        };
        let hue = (sextant + turns * 6.0).rem_euclid(6.0);
        let channel = |shift: f32| {
            let k = (shift + hue).rem_euclid(6.0);
            max - chroma * k.min(4.0 - k).clamp(0.0, 1.0)
        };
        Self::new(channel(5.0), channel(3.0), channel(1.0))
    }

    fn is_valid(self) -> bool {
        [self.r, self.g, self.b]
            .iter()
            .all(|c| (0.0..=1.0).contains(c))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Geometry {
    /// Open line through all points.
    Polyline {
        points: Vec<Point>,
    },
    /// Closed outline through all points.
    Polygon {
        points: Vec<Point>,
    },
    Circle {
        center: Point,
        radius: f32,
    },
    /// `count` separate beams, evenly spread from `from` to `to`.
    BeamFan {
        from: Point,
        to: Point,
        count: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorPath {
    pub color: Color,
    pub geometry: Geometry,
}

/// A named, resolution-independent drawing in the shape library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub id: ShapeId,
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub paths: Vec<VectorPath>,
}

impl Shape {
    pub const MAX_PATHS: usize = 256;
    pub const MAX_POINTS_PER_PATH: usize = 4096;
    pub const MAX_BEAMS: u16 = 128;

    pub fn new(name: impl Into<String>, paths: Vec<VectorPath>) -> Self {
        Self {
            id: ShapeId::new(),
            name: name.into(),
            tags: Vec::new(),
            paths,
        }
    }

    /// Applies to every shape, whether drawn by hand, imported or sent by an AI client.
    pub fn validate(&self) -> Result<(), ModelError> {
        let check = |ok, why| ensure(ok, "shape", why);
        check(!self.name.trim().is_empty(), "name is empty")?;
        check(!self.paths.is_empty(), "has no paths")?;
        check(self.paths.len() <= Self::MAX_PATHS, "too many paths")?;
        for path in &self.paths {
            check(path.color.is_valid(), "colour channel outside 0..1")?;
            match &path.geometry {
                Geometry::Polyline { points } | Geometry::Polygon { points } => {
                    let min = match path.geometry {
                        Geometry::Polygon { .. } => 3,
                        _ => 2,
                    };
                    check(points.len() >= min, "path has too few points")?;
                    check(
                        points.len() <= Self::MAX_POINTS_PER_PATH,
                        "path has too many points",
                    )?;
                    check(
                        points.iter().all(|p| p.is_normalised()),
                        "coordinate outside -1..1",
                    )?;
                }
                Geometry::Circle { center, radius } => {
                    check(center.is_normalised(), "coordinate outside -1..1")?;
                    check(*radius > 0.0 && *radius <= 1.0, "radius outside 0..1")?;
                }
                Geometry::BeamFan { from, to, count } => {
                    check(
                        from.is_normalised() && to.is_normalised(),
                        "coordinate outside -1..1",
                    )?;
                    check(
                        (1..=Self::MAX_BEAMS).contains(count),
                        "beam count outside 1..128",
                    )?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hue_shift_walks_the_primaries() {
        let red = Color::new(1.0, 0.0, 0.0);
        let close =
            |a: Color, b: Color| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 1e-4;
        assert!(close(red.hue_shifted(1.0 / 3.0), Color::new(0.0, 1.0, 0.0)));
        assert!(close(red.hue_shifted(2.0 / 3.0), Color::new(0.0, 0.0, 1.0)));
        assert!(close(red.hue_shifted(1.0), red));
        assert_eq!(Color::WHITE.hue_shifted(0.4), Color::WHITE);
    }

    #[test]
    fn invalid_shapes_are_rejected() {
        let shape = |geometry| {
            Shape::new(
                "s",
                vec![VectorPath {
                    color: Color::WHITE,
                    geometry,
                }],
            )
        };
        let ok = Point::new(0.0, 0.0);
        for bad in [
            Geometry::Polyline { points: vec![ok] },
            Geometry::Polygon {
                points: vec![ok, ok],
            },
            Geometry::Polyline {
                points: vec![ok, Point::new(f32::NAN, 0.0)],
            },
            Geometry::Polyline {
                points: vec![ok, Point::new(1.5, 0.0)],
            },
            Geometry::Circle {
                center: ok,
                radius: 0.0,
            },
            Geometry::BeamFan {
                from: ok,
                to: ok,
                count: 0,
            },
        ] {
            assert!(shape(bad.clone()).validate().is_err(), "{bad:?}");
        }
        assert!(
            shape(Geometry::Circle {
                center: ok,
                radius: 0.5
            })
            .validate()
            .is_ok()
        );
    }
}
