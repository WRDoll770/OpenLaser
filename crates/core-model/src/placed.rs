use serde::{Deserialize, Serialize};

use crate::{InterfaceId, LaserId, ModelError, ensure};

/// Metres from the middle of the stage floor, as seen by the audience.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Position {
    /// To the right.
    pub x: f32,
    /// Up.
    pub y: f32,
    /// Towards the audience.
    pub z: f32,
}

/// A laser as it stands at the venue. Any number of them can hang on the same
/// interface and then show the same. What an interface sends only depends on this
/// if there is a [`crate::RoomZone`]: then place, angles and spread decide where it
/// stays dark.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedLaser {
    pub id: LaserId,
    pub name: String,
    #[serde(default)]
    pub position: Position,
    /// Degrees to the right, as seen by the audience. At 0 it points at them.
    #[serde(default)]
    pub pan: f32,
    /// Degrees upwards.
    #[serde(default)]
    pub tilt: f32,
    /// Degrees around its own beam, counter-clockwise as seen by the audience.
    #[serde(default)]
    pub roll: f32,
    /// Light output in watts.
    pub power_w: f32,
    /// Angle in degrees between the outermost beams, both ways.
    pub spread: f32,
    /// `None`, or an interface that was removed: it stays dark.
    #[serde(default)]
    pub interface: Option<InterfaceId>,
}

impl PlacedLaser {
    pub const MAX_DISTANCE_M: f32 = 200.0;
    pub const MIN_POWER_W: f32 = 0.05;
    pub const MAX_POWER_W: f32 = 500.0;
    pub const MIN_SPREAD: f32 = 1.0;
    pub const MAX_SPREAD: f32 = 120.0;

    /// On a stand, pointing over the heads of the audience.
    pub fn new(name: impl Into<String>, interface: Option<InterfaceId>) -> Self {
        Self {
            id: LaserId::new(),
            name: name.into(),
            position: Position {
                x: 0.0,
                y: 2.0,
                z: 0.0,
            },
            pan: 0.0,
            tilt: 30.0,
            roll: 0.0,
            power_w: 5.0,
            spread: 50.0,
            interface,
        }
    }

    /// Turns it so that the middle of its picture hits a place. Fails if it
    /// stands right there.
    pub fn aim_at(&mut self, place: Position) -> Result<(), ModelError> {
        let from = self.position;
        let (x, y, z) = (place.x - from.x, place.y - from.y, place.z - from.z);
        let along = x.hypot(z);
        ensure(along.hypot(y) > 1e-3, "laser", "aims at itself")?;
        self.tilt = y.atan2(along).to_degrees();
        // Straight up or down every pan is right, so it keeps the one it has.
        if along > 1e-3 {
            self.pan = x.atan2(z).to_degrees();
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        let check = |ok, why| ensure(ok, "laser", why);
        let Position { x, y, z } = self.position;
        // Written so that anything that is not a number fails, too.
        let within = |v: f32, limit: f32| v.abs() <= limit;
        check(
            [x, y, z].iter().all(|v| within(*v, Self::MAX_DISTANCE_M)),
            "position more than 200 m away",
        )?;
        check(
            within(self.pan, 180.0) && within(self.roll, 180.0),
            "pan or roll outside +/-180 degrees",
        )?;
        check(within(self.tilt, 90.0), "tilt outside +/-90 degrees")?;
        check(
            (Self::MIN_POWER_W..=Self::MAX_POWER_W).contains(&self.power_w),
            "power outside 0.05..500 W",
        )?;
        check(
            (Self::MIN_SPREAD..=Self::MAX_SPREAD).contains(&self.spread),
            "spread outside 1..120 degrees",
        )
    }
}
