use serde::{Deserialize, Serialize};

use crate::{Color, ModelError, Point, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waveform {
    Sine,
    Triangle,
    /// Rises linearly and jumps back; use it for continuous rotation.
    Saw,
    Square,
}

/// Beat-synchronous modulation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Lfo {
    pub wave: Waveform,
    pub period_beats: f32,
    pub amount: f32,
    /// Start phase in turns, `0.0..1.0`.
    #[serde(default)]
    pub phase: f32,
}

impl Lfo {
    fn value(&self, beat: f64) -> f32 {
        let turn =
            (beat / f64::from(self.period_beats) + f64::from(self.phase)).rem_euclid(1.0) as f32;
        let unit = match self.wave {
            Waveform::Sine => (turn * std::f32::consts::TAU).sin(),
            Waveform::Triangle => 1.0 - 4.0 * (turn - 0.5).abs(),
            Waveform::Saw => turn,
            Waveform::Square => {
                if turn < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
        };
        unit * self.amount
    }
}

/// A value that is fixed or moves with the beat.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub base: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lfo: Option<Lfo>,
}

impl Param {
    pub const fn fixed(base: f32) -> Self {
        Self { base, lfo: None }
    }

    pub const fn modulated(base: f32, lfo: Lfo) -> Self {
        Self {
            base,
            lfo: Some(lfo),
        }
    }

    pub fn at(&self, beat: f64) -> f32 {
        self.base + self.lfo.map_or(0.0, |lfo| lfo.value(beat))
    }

    fn is_valid(&self) -> bool {
        self.base.is_finite()
            && self.lfo.is_none_or(|l| {
                l.period_beats.is_finite()
                    && l.period_beats > 0.0
                    && l.amount.is_finite()
                    && l.phase.is_finite()
            })
    }
}

/// Light is on for the first `duty` share of every period.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Strobe {
    pub period_beats: f32,
    pub duty: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    /// In turns, counter-clockwise.
    pub rotation: Param,
    pub zoom: Param,
    pub offset_x: Param,
    pub offset_y: Param,
    /// In turns around the colour wheel.
    pub hue_shift: Param,
    pub intensity: Param,
    pub strobe: Option<Strobe>,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            rotation: Param::fixed(0.0),
            zoom: Param::fixed(1.0),
            offset_x: Param::fixed(0.0),
            offset_y: Param::fixed(0.0),
            hue_shift: Param::fixed(0.0),
            intensity: Param::fixed(1.0),
            strobe: None,
        }
    }
}

impl Effects {
    pub fn validate(&self) -> Result<(), ModelError> {
        let params = [
            &self.rotation,
            &self.zoom,
            &self.offset_x,
            &self.offset_y,
            &self.hue_shift,
            &self.intensity,
        ];
        ensure(
            params.iter().all(|p| p.is_valid()),
            "effects",
            "value is not finite or LFO period is not positive",
        )?;
        ensure(
            self.strobe.is_none_or(|s| {
                s.period_beats.is_finite() && s.period_beats > 0.0 && (0.0..=1.0).contains(&s.duty)
            }),
            "effects",
            "strobe period must be positive and duty within 0..1",
        )
    }

    /// Everything that repeats takes `factor` times as many beats.
    pub fn with_periods_times(&self, factor: f32) -> Self {
        let mut effects = *self;
        for param in [
            &mut effects.rotation,
            &mut effects.zoom,
            &mut effects.offset_x,
            &mut effects.offset_y,
            &mut effects.hue_shift,
            &mut effects.intensity,
        ] {
            if let Some(lfo) = &mut param.lfo {
                lfo.period_beats *= factor;
            }
        }
        if let Some(strobe) = &mut effects.strobe {
            strobe.period_beats *= factor;
        }
        effects
    }

    /// Evaluates all parameters for one moment. Allocation-free.
    pub fn resolve(&self, beat: f64) -> ResolvedEffects {
        let strobe_on = self
            .strobe
            .is_none_or(|s| (beat / f64::from(s.period_beats)).rem_euclid(1.0) < f64::from(s.duty));
        let (sin, cos) = (self.rotation.at(beat) * std::f32::consts::TAU).sin_cos();
        ResolvedEffects {
            sin,
            cos,
            zoom: self.zoom.at(beat),
            offset: Point::new(self.offset_x.at(beat), self.offset_y.at(beat)),
            hue_shift: self.hue_shift.at(beat),
            intensity: if strobe_on {
                self.intensity.at(beat).clamp(0.0, 1.0)
            } else {
                0.0
            },
        }
    }
}

/// [`Effects`] frozen at one moment.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedEffects {
    sin: f32,
    cos: f32,
    zoom: f32,
    offset: Point,
    hue_shift: f32,
    intensity: f32,
}

impl ResolvedEffects {
    pub fn is_dark(&self) -> bool {
        self.intensity <= 0.0
    }

    pub fn point(&self, p: Point) -> Point {
        let (x, y) = (p.x * self.zoom, p.y * self.zoom);
        Point::new(
            x * self.cos - y * self.sin + self.offset.x,
            x * self.sin + y * self.cos + self.offset.y,
        )
    }

    pub fn color(&self, c: Color) -> Color {
        c.hue_shifted(self.hue_shift).scaled(self.intensity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarter_turn_moves_x_axis_to_y_axis() {
        let fx = Effects {
            rotation: Param::fixed(0.25),
            zoom: Param::fixed(0.5),
            ..Effects::default()
        };
        let p = fx.resolve(0.0).point(Point::new(1.0, 0.0));
        assert!(p.x.abs() < 1e-6 && (p.y - 0.5).abs() < 1e-6, "{p:?}");
    }

    #[test]
    fn saw_rotation_and_strobe_follow_the_beat() {
        let fx = Effects {
            rotation: Param::modulated(
                0.0,
                Lfo {
                    wave: Waveform::Saw,
                    period_beats: 4.0,
                    amount: 1.0,
                    phase: 0.0,
                },
            ),
            strobe: Some(Strobe {
                period_beats: 1.0,
                duty: 0.5,
            }),
            ..Effects::default()
        };
        assert!((fx.rotation.at(1.0) - 0.25).abs() < 1e-6);
        assert!(!fx.resolve(7.25).is_dark());
        assert!(fx.resolve(7.75).is_dark());
    }
}
