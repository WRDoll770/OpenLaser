use std::sync::Arc;

use core_model::{BlockedArea, Effects, InterfaceConfig, Shape};

use crate::frame::LaserPoint;
use crate::optimizer::PointOptimizer;
use crate::paths::PathBuffer;
use crate::safety::SafetyGuard;

/// The frame an interface would show for these shapes at one moment, for a
/// picture. It goes through the same steps as the real output, including the
/// safety guard, but there is no device that could get it.
///
/// `beat` counts from the moment at which the shapes were switched on.
pub fn still_frame(
    config: &InterfaceConfig,
    blocked: &BlockedArea,
    shapes: &[(&Shape, &Effects)],
    beat: f64,
) -> Vec<LaserPoint> {
    let mut config = config.clone();
    // In a picture the light is where it belongs.
    config.scanner.color_delay_us = 0.0;
    let mut paths = PathBuffer::new();
    for (shape, effects) in shapes {
        paths.add_shape(shape, &effects.resolve(beat), &config.correction);
    }
    let mut guard = SafetyGuard::new(Arc::new(blocked.clone()));
    let mut optimizer = PointOptimizer::new();
    let (raw, _) = optimizer.render(&paths, &config.scanner, guard.last_position());
    let (frame, _) = guard.check(raw, &config, false, 0.0);
    frame.points().to_vec()
}

#[cfg(test)]
mod tests {
    use core_model::{Color, Geometry, Point, SafetyZone, VectorPath};

    use super::*;

    fn lit(config: &InterfaceConfig) -> Vec<Point> {
        let line = |x| VectorPath {
            color: Color::WHITE,
            geometry: Geometry::Polyline {
                points: vec![Point::new(x, -0.5), Point::new(x, 0.5)],
            },
        };
        let shape = Shape::new("x", vec![line(-0.5), line(0.5)]);
        let points = still_frame(
            config,
            &BlockedArea::default(),
            &[(&shape, &Effects::default())],
            0.0,
        );
        let lit = points.iter().filter(|p| p.color.is_lit());
        lit.map(|p| p.pos).collect()
    }

    #[test]
    fn still_shows_the_shape_as_far_as_the_zones_allow() {
        let mut config = InterfaceConfig::new("x");
        config.scanner.color_delay_us = 200.0;
        let points = lit(&config);
        assert!(points.iter().any(|p| p.x < -0.49) && points.iter().any(|p| p.x > 0.49));
        assert!(points.iter().all(|p| (p.x.abs() - 0.5).abs() < 0.01));

        let corner = Point::new;
        config.safety.zones.push(SafetyZone {
            name: "left".into(),
            outline: vec![
                corner(-1.0, -1.0),
                corner(0.0, -1.0),
                corner(0.0, 1.0),
                corner(-1.0, 1.0),
            ],
            max_intensity: 0.0,
            margin: 0.0,
        });
        let points = lit(&config);
        assert!(!points.is_empty() && points.iter().all(|p| p.x > 0.0));
    }
}
