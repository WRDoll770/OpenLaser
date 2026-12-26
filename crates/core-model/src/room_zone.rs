//! Zones in the room that no beam may cross, and what they mean for each laser.

use serde::{Deserialize, Serialize};

use crate::{BlockedArea, ModelError, PlacedLaser, Point, Position, RoomZoneId, ensure};

/// A box in the room that no beam may cross, such as the one the audience is in.
/// Beams that would only reach it on their way further are dark, too. It counts
/// for all lasers, as far as they really stand and point where the project says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomZone {
    pub id: RoomZoneId,
    pub name: String,
    /// Middle of its underside.
    pub position: Position,
    /// Metres to the audience's right and left together.
    pub width: f32,
    pub height: f32,
    /// Metres towards the audience and away from it together.
    pub depth: f32,
    /// Degrees around the vertical, to the right like the pan of a laser.
    #[serde(default)]
    pub turn: f32,
    /// Metres around the box that stay dark, too.
    #[serde(default)]
    pub margin: f32,
}

type V = [f64; 3];

/// Clockwise from above by an angle given as sine and cosine, like the pan of a
/// laser; with a negative sine back again.
pub(crate) fn turned([x, y, z]: V, (sin, cos): (f64, f64)) -> V {
    [x * cos + z * sin, y, z * cos - x * sin]
}

impl RoomZone {
    pub const MIN_SIZE_M: f32 = 0.1;
    pub const MAX_SIZE_M: f32 = 400.0;
    pub const MAX_MARGIN_M: f32 = 10.0;

    /// Where the audience usually stands, up to well over their heads.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: RoomZoneId::new(),
            name: name.into(),
            position: Position {
                x: 0.0,
                y: 0.0,
                z: 12.0,
            },
            width: 20.0,
            height: 3.0,
            depth: 16.0,
            turn: 0.0,
            margin: 0.5,
        }
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        let check = |ok, why| ensure(ok, "room zone", why);
        let Position { x, y, z } = self.position;
        // Written so that anything that is not a number fails, too.
        let limit = PlacedLaser::MAX_DISTANCE_M;
        check(
            [x, y, z].iter().all(|v| v.abs() <= limit),
            "position more than 200 m away",
        )?;
        check(
            [self.width, self.height, self.depth]
                .iter()
                .all(|v| (Self::MIN_SIZE_M..=Self::MAX_SIZE_M).contains(v)),
            "size outside 0.1..400 m",
        )?;
        check(self.turn.abs() <= 180.0, "turn outside +/-180 degrees")?;
        check(
            (0.0..=Self::MAX_MARGIN_M).contains(&self.margin),
            "margin outside 0..10 m",
        )
    }

    /// Its corners without the margin. Each bit of the index stands for one
    /// direction: 1 to the right, 2 up, 4 towards the audience.
    pub fn corners(&self) -> [Position; 8] {
        self.corners_with(0.0).map(|[x, y, z]| Position {
            x: x as f32,
            y: y as f32,
            z: z as f32,
        })
    }

    fn corners_with(&self, margin: f64) -> [V; 8] {
        let turn = f64::from(self.turn).to_radians().sin_cos();
        let (w, d) = (f64::from(self.width) / 2.0, f64::from(self.depth) / 2.0);
        let middle = self.position;
        std::array::from_fn(|i| {
            let side = |bit: usize, half: f64| {
                let out = half + margin;
                if i & bit == 0 { -out } else { out }
            };
            let y = if i & 2 == 0 {
                -margin
            } else {
                f64::from(self.height) + margin
            };
            let [x, y, z] = turned([side(1, w), y, side(4, d)], turn);
            [
                x + f64::from(middle.x),
                y + f64::from(middle.y),
                z + f64::from(middle.z),
            ]
        })
    }

    /// Whether a place is in the zone or its margin.
    pub fn contains(&self, place: Position) -> bool {
        let (sin, cos) = f64::from(self.turn).to_radians().sin_cos();
        let away = [
            f64::from(place.x - self.position.x),
            f64::from(place.y - self.position.y),
            f64::from(place.z - self.position.z),
        ];
        let [x, y, z] = turned(away, (-sin, cos));
        let margin = f64::from(self.margin) + 1e-6;
        x.abs() <= f64::from(self.width) / 2.0 + margin
            && z.abs() <= f64::from(self.depth) / 2.0 + margin
            && (-margin..=f64::from(self.height) + margin).contains(&y)
    }

    /// Blocks every direction in which a beam of this laser would cross the zone.
    pub fn block_for(&self, laser: &PlacedLaser, area: &mut BlockedArea) {
        if self.contains(laser.position) {
            *area = BlockedArea::everything();
            return;
        }
        // Each beam that gets into the box goes through one of its faces. Seen from
        // the laser they are convex, and so are they after cutting off what lies
        // outside of its reach.
        const FACES: [[usize; 4]; 6] = [
            [0, 1, 3, 2],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 3, 7, 6],
            [0, 2, 6, 4],
            [1, 3, 7, 5],
        ];
        let half = f64::from(laser.spread / 2.0).to_radians();
        let corners = self
            .corners_with(f64::from(self.margin))
            .map(|corner| laser.seen(corner));
        // A bit more than the field, so that nothing gets lost by rounding.
        let edge = half.tan() * 1.001;
        for face in FACES {
            let mut face: Vec<V> = face.iter().map(|i| corners[*i]).collect();
            for inside in [
                |p: &V, edge: f64| p[2] * edge - p[0],
                |p: &V, edge: f64| p[2] * edge + p[0],
                |p: &V, edge: f64| p[2] * edge - p[1],
                |p: &V, edge: f64| p[2] * edge + p[1],
            ] {
                face = cut(&face, |p| inside(p, edge));
            }
            let flat = face.iter().filter(|p| p[2] > 0.0);
            block_face(
                &flat.map(|p| (p[0] / p[2], p[1] / p[2])).collect::<Vec<_>>(),
                half,
                area,
            );
        }
    }
}

/// What is left of a convex face where `inside` is not negative.
fn cut(face: &[V], inside: impl Fn(&V) -> f64) -> Vec<V> {
    let mut left = Vec::with_capacity(face.len() + 1);
    for (i, a) in face.iter().enumerate() {
        let b = &face[(i + 1) % face.len()];
        let (at_a, at_b) = (inside(a), inside(b));
        if at_a >= 0.0 {
            left.push(*a);
        }
        if (at_a >= 0.0) != (at_b >= 0.0) {
            let t = at_a / (at_a - at_b);
            left.push(std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t));
        }
    }
    left
}

/// `face` is convex and given as tangents of the angles. The mirrors turn by an
/// angle, so a row of the field is a strip here, and a column as well.
fn block_face(face: &[(f64, f64)], half: f64, area: &mut BlockedArea) {
    const CELLS: usize = BlockedArea::CELLS;
    let cell = |tangent: f64| {
        let place = (tangent.atan() / half + 1.0) / 2.0 * CELLS as f64;
        place.clamp(0.0, (CELLS - 1) as f64) as usize
    };
    let tangent = |line: usize| ((line as f64 / CELLS as f64 * 2.0 - 1.0) * half).tan();
    let ends = |values: &mut dyn Iterator<Item = f64>| {
        values.fold((f64::INFINITY, f64::NEG_INFINITY), |(least, most), v| {
            (least.min(v), most.max(v))
        })
    };
    let (lowest, highest) = ends(&mut face.iter().map(|p| p.1));
    if lowest > highest {
        return; // Out of reach.
    }
    let (first, last) = (cell(lowest), cell(highest));
    for row in first..=last {
        // The outermost rows also take what rounding has put outside.
        let from = if row == first { lowest } else { tangent(row) };
        let to = if row == last {
            highest
        } else {
            tangent(row + 1)
        };
        let (mut left, mut right) = (f64::INFINITY, f64::NEG_INFINITY);
        for (i, a) in face.iter().enumerate() {
            let b = face[(i + 1) % face.len()];
            let (low, high) = if a.1 <= b.1 { (*a, b) } else { (b, *a) };
            if high.1 < from || low.1 > to {
                continue;
            }
            for at in [low.1.max(from), high.1.min(to)] {
                let rise = high.1 - low.1;
                // Level, both of its ends count.
                let xs = if rise > 0.0 {
                    let x = low.0 + (high.0 - low.0) * ((at - low.1) / rise);
                    [x, x]
                } else {
                    [low.0, high.0]
                };
                left = left.min(xs[0].min(xs[1]));
                right = right.max(xs[0].max(xs[1]));
            }
        }
        if left <= right {
            area.block(row, (cell(left), cell(right)));
        }
    }
}

impl PlacedLaser {
    /// Direction in which it sends the light for a point of the picture, as a
    /// vector of any length. The mirrors turn by an angle, so the edge of the
    /// picture is half the spread away from its middle.
    pub fn direction(&self, p: Point) -> [f32; 3] {
        let half = (self.spread / 2.0).to_radians();
        // Right in the picture is right for the laser, and left for who faces it.
        let (x, y, z) = (-(p.x * half).tan(), (p.y * half).tan(), 1.0);
        let (sin, cos) = self.roll.to_radians().sin_cos();
        let (x, y) = (x * cos - y * sin, x * sin + y * cos);
        let (sin, cos) = self.tilt.to_radians().sin_cos();
        let (y, z) = (y * cos + z * sin, z * cos - y * sin);
        let (sin, cos) = self.pan.to_radians().sin_cos();
        [x * cos + z * sin, y, z * cos - x * sin]
    }

    /// The reverse of [`Self::direction`]: a place in the room as the laser sees
    /// it, to the right in its picture, up, and ahead.
    fn seen(&self, [x, y, z]: V) -> V {
        let at = self.position;
        let away = [
            x - f64::from(at.x),
            y - f64::from(at.y),
            z - f64::from(at.z),
        ];
        let angle = |degrees: f32| f64::from(degrees).to_radians().sin_cos();
        let (sin, cos) = angle(self.pan);
        let [x, y, z] = turned(away, (-sin, cos));
        let (sin, cos) = angle(self.tilt);
        let (y, z) = (y * cos - z * sin, y * sin + z * cos);
        let (sin, cos) = angle(self.roll);
        let (x, y) = (x * cos + y * sin, y * cos - x * sin);
        [-x, y, z]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether a beam gets into the box, step by step instead of by formula.
    fn hits(zone: &RoomZone, laser: &PlacedLaser, p: Point) -> bool {
        let [x, y, z] = laser.direction(p);
        let length = (x * x + y * y + z * z).sqrt();
        let from = laser.position;
        (0..4000).any(|i| {
            let far = i as f32 * 0.02 / length;
            zone.contains(Position {
                x: from.x + x * far,
                y: from.y + y * far,
                z: from.z + z * far,
            })
        })
    }

    /// Numbers that look random but are the same every time.
    fn numbers() -> impl FnMut(f32, f32) -> f32 {
        let mut state = 7u32;
        move |from, to| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            from + (to - from) * ((state >> 8) as f32 / (1 << 24) as f32)
        }
    }

    #[test]
    fn exactly_the_beams_that_cross_the_zone_are_blocked() {
        let mut number = numbers();
        let (mut blocked, mut free, mut nearly) = (0, 0, 0);
        for case in 0..60 {
            let mut place = |far: f32| Position {
                x: number(-far, far),
                y: number(0.0, 8.0),
                z: number(-far, far),
            };
            let (at, stands) = (place(12.0), place(12.0));
            let zone = RoomZone {
                position: at,
                width: number(0.5, 12.0),
                height: number(0.5, 5.0),
                depth: number(0.5, 12.0),
                turn: number(-180.0, 180.0),
                margin: number(0.0, 1.0),
                ..RoomZone::new("x")
            };
            let mut laser = PlacedLaser::new("x", None);
            laser.position = stands;
            // Roughly towards it, so that there is something to see.
            if laser.aim_at(at).is_err() {
                continue;
            }
            laser.pan = (laser.pan + number(-40.0, 40.0)).clamp(-180.0, 180.0);
            laser.tilt = (laser.tilt + number(-40.0, 40.0)).clamp(-90.0, 90.0);
            laser.roll = number(-180.0, 180.0);
            laser.spread = number(5.0, 120.0);
            let mut area = BlockedArea::default();
            zone.block_for(&laser, &mut area);
            for _ in 0..60 {
                let p = Point::new(number(-1.0, 1.0), number(-1.0, 1.0));
                if hits(&zone, &laser, p) {
                    assert!(area.crosses(p, p), "{case}: {p:?} {laser:?} {zone:?}");
                    blocked += 1;
                } else if area.crosses(p, p) {
                    // Only right beside it: the border of a cell, twice for safety.
                    let step = 3.0 * 2.0 / BlockedArea::CELLS as f32;
                    let beside = |i: i32| {
                        let (dx, dy) = ((i % 7 - 3) as f32 / 3.0, (i / 7 - 3) as f32 / 3.0);
                        Point::new(p.x + dx * step, p.y + dy * step)
                    };
                    let near = (0..49).any(|i| hits(&zone, &laser, beside(i)));
                    assert!(near, "{case}: {p:?} {laser:?} {zone:?}");
                    nearly += 1;
                } else {
                    free += 1;
                }
            }
        }
        assert!(blocked > 300 && free > 300, "{blocked} {free} {nearly}");
    }

    #[test]
    fn laser_in_the_zone_or_its_margin_is_all_dark() {
        let zone = RoomZone::new("Publikum");
        let mut laser = PlacedLaser::new("x", None);
        let blocked = |laser: &PlacedLaser| {
            let mut area = BlockedArea::default();
            zone.block_for(laser, &mut area);
            area.share()
        };
        laser.position.z = 12.0;
        assert_eq!(blocked(&laser), 1.0);
        laser.position.z = 3.6;
        assert_eq!(blocked(&laser), 1.0, "in the margin");
        // Outside, looking away from it.
        laser.position.z = 3.0;
        (laser.pan, laser.tilt) = (180.0, 0.0);
        assert_eq!(blocked(&laser), 0.0);
        // Over the heads, straight up.
        (laser.position.y, laser.position.z, laser.tilt) = (6.0, 12.0, 90.0);
        assert_eq!(blocked(&laser), 0.0);
        laser.tilt = -90.0;
        assert_eq!(blocked(&laser), 1.0);
    }

    #[test]
    fn nonsense_is_refused() {
        let good = RoomZone::new("x");
        good.validate().unwrap();
        type Break = fn(&mut RoomZone);
        let broken: [Break; 5] = [
            |z| z.width = 0.0,
            |z| z.height = f32::NAN,
            |z| z.position.x = f32::INFINITY,
            |z| z.turn = 200.0,
            |z| z.margin = -0.1,
        ];
        for (i, damage) in broken.iter().enumerate() {
            let mut zone = good.clone();
            damage(&mut zone);
            assert!(zone.validate().is_err(), "{i}");
        }
    }
}
