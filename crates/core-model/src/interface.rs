use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{InterfaceId, ModelError, Point, ensure};

/// Largest sync correction per interface, in either direction.
pub const MAX_SYNC_OFFSET_MS: f32 = 500.0;

/// Settings of one physical laser interface. Any number can run side by side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterfaceConfig {
    pub id: InterfaceId,
    pub name: String,
    #[serde(default)]
    pub driver: DriverSettings,
    /// Positive: this laser fires later. Negative: earlier. Range +/-500 ms.
    #[serde(default)]
    pub sync_offset_ms: f32,
    #[serde(default)]
    pub correction: GeometricCorrection,
    #[serde(default)]
    pub scanner: ScannerProfile,
    #[serde(default)]
    pub safety: SafetyConfig,
}

impl InterfaceConfig {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: InterfaceId::new(),
            name: name.into(),
            driver: DriverSettings::default(),
            sync_offset_ms: 0.0,
            correction: GeometricCorrection::default(),
            scanner: ScannerProfile::default(),
            safety: SafetyConfig::default(),
        }
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        ensure(
            self.sync_offset_ms.abs() <= MAX_SYNC_OFFSET_MS,
            "interface",
            "sync offset outside +/-500 ms",
        )?;
        self.correction.validate()?;
        self.scanner.validate()?;
        self.safety.validate()
    }
}

/// Selects the output driver of an interface. Each interface chooses its own, so
/// different hardware can be mixed in one show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverSettings {
    /// Id under which the driver is registered in the laser engine.
    pub id: String,
    /// Driver-specific settings such as `address`. Checked by the driver itself.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

impl Default for DriverSettings {
    fn default() -> Self {
        Self {
            id: "simulated".into(),
            options: BTreeMap::new(),
        }
    }
}

/// Aligns a projector to the venue. Negative scale mirrors an axis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeometricCorrection {
    pub scale_x: f32,
    pub scale_y: f32,
    pub rotation_turns: f32,
    pub offset: Point,
}

impl Default for GeometricCorrection {
    fn default() -> Self {
        Self {
            scale_x: 1.0,
            scale_y: 1.0,
            rotation_turns: 0.0,
            offset: Point::new(0.0, 0.0),
        }
    }
}

impl GeometricCorrection {
    fn validate(&self) -> Result<(), ModelError> {
        ensure(
            [
                self.scale_x,
                self.scale_y,
                self.rotation_turns,
                self.offset.x,
                self.offset.y,
            ]
            .iter()
            .all(|v| v.is_finite()),
            "correction",
            "value is not finite",
        )
    }
}

/// What the galvos can take. Distances are in normalised units (full width = 2.0).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScannerProfile {
    pub points_per_second: u32,
    /// Point spacing on drawn lines when there is room in the frame.
    pub lit_step: f32,
    /// Widest spacing on drawn lines the galvos tolerate.
    pub max_lit_step: f32,
    /// Spacing while travelling dark between paths.
    pub blank_step: f32,
    /// Extra points at a full reversal; shallower corners get proportionally fewer.
    pub corner_dwell: u16,
    /// Dark points to let the galvos settle before switching the light on.
    pub settle_points: u16,
    /// How much later the light follows the mirrors, in microseconds. Makes up for
    /// galvos lagging behind their commands while laser diodes react at once.
    pub color_delay_us: f32,
    /// Points a single beam rests in place.
    pub beam_dwell: u16,
    /// Frames are padded with dark points so that they never repeat faster.
    pub max_fps: u16,
    /// Below this rate line spacing is widened up to `max_lit_step`.
    pub min_fps: u16,
}

impl Default for ScannerProfile {
    /// Cautious values for a common 30 kpps scanner set.
    fn default() -> Self {
        Self {
            points_per_second: 30_000,
            lit_step: 0.02,
            max_lit_step: 0.05,
            blank_step: 0.06,
            corner_dwell: 8,
            settle_points: 6,
            color_delay_us: 0.0,
            beam_dwell: 10,
            max_fps: 100,
            min_fps: 30,
        }
    }
}

impl ScannerProfile {
    pub const MAX_COLOR_DELAY_US: f32 = 500.0;

    /// [`Self::color_delay_us`] in points.
    pub fn color_delay_points(&self) -> usize {
        (self.color_delay_us * self.points_per_second as f32 / 1e6).round() as usize
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        let check = |ok, why| ensure(ok, "scanner profile", why);
        check(
            (1_000..=100_000).contains(&self.points_per_second),
            "point rate outside 1000..100000",
        )?;
        check(
            self.lit_step >= 0.001 && self.lit_step <= self.max_lit_step,
            "line step outside 0.001..max",
        )?;
        check(self.max_lit_step <= 0.5, "maximum line step above 0.5")?;
        check(
            (0.001..=0.5).contains(&self.blank_step),
            "blank step outside 0.001..0.5",
        )?;
        check(
            self.corner_dwell <= 100 && self.settle_points <= 100,
            "more than 100 dwell points",
        )?;
        check(
            (0.0..=Self::MAX_COLOR_DELAY_US).contains(&self.color_delay_us),
            "colour delay outside 0..500 microseconds",
        )?;
        check(
            (1..=100).contains(&self.beam_dwell),
            "beam dwell outside 1..100",
        )?;
        check(
            self.min_fps >= 10 && self.min_fps <= self.max_fps && self.max_fps <= 200,
            "frame rate outside 10..200",
        )
    }
}

/// Area in scanner space (after geometric correction) with limited brightness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafetyZone {
    pub name: String,
    /// Closed outline.
    pub outline: Vec<Point>,
    /// `0.0` keeps the zone fully dark.
    pub max_intensity: f32,
    /// Extra distance around the outline that is treated as inside.
    #[serde(default)]
    pub margin: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    /// Master brightness limit.
    pub max_intensity: f32,
    /// Highest share of a frame's light that may land on one small spot. This is
    /// what tames standing beams.
    pub max_spot_exposure: f32,
    pub zones: Vec<SafetyZone>,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            max_intensity: 1.0,
            max_spot_exposure: 0.1,
            zones: Vec::new(),
        }
    }
}

impl SafetyConfig {
    pub fn validate(&self) -> Result<(), ModelError> {
        let check = |ok, why| ensure(ok, "safety settings", why);
        let unit = 0.0..=1.0;
        check(
            unit.contains(&self.max_intensity) && unit.contains(&self.max_spot_exposure),
            "limit outside 0..1",
        )?;
        for zone in &self.zones {
            check(
                zone.outline.len() >= 3,
                "zone outline needs three points or more",
            )?;
            check(
                zone.outline
                    .iter()
                    .all(|p| p.x.is_finite() && p.y.is_finite()),
                "zone outline is not finite",
            )?;
            check(
                unit.contains(&zone.max_intensity),
                "zone limit outside 0..1",
            )?;
            check(unit.contains(&zone.margin), "zone margin outside 0..1")?;
        }
        Ok(())
    }
}
