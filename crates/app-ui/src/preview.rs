//! Draws what an interface really sends to its laser.

use core_model::{Color, Geometry, Point, SafetyZone, VectorPath};
use eframe::egui::{self, Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, StrokeKind};
use laser_engine::LaserPoint;

pub fn draw(
    painter: &Painter,
    rect: Rect,
    points: &[LaserPoint],
    zones: &[SafetyZone],
    selected: bool,
    notice: Option<&str>,
) {
    let painter = painter.with_clip_rect(rect);
    painter.rect_filled(rect, 4.0, Color32::BLACK);
    let place = |p: Point| {
        Pos2::new(
            rect.center().x + p.x * rect.width() / 2.0,
            rect.center().y - p.y * rect.height() / 2.0,
        )
    };

    for zone in zones {
        let mut outline: Vec<_> = zone.outline.iter().map(|p| place(*p)).collect();
        outline.extend(outline.first().copied());
        let color = Color32::from_rgb(200, 60, 60);
        painter.extend(Shape::dashed_line(
            &outline,
            Stroke::new(1.0, color),
            6.0,
            4.0,
        ));
    }

    for pair in points.windows(2) {
        let color = pair[1].color;
        if !color.is_lit() {
            continue;
        }
        let color = on_screen(color);
        let (from, to) = (place(pair[0].pos), place(pair[1].pos));
        if from == to {
            painter.circle_filled(to, 2.5, color);
        } else {
            painter.line_segment([from, to], Stroke::new(1.8, color));
        }
    }

    if let Some(text) = notice {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(16.0),
            Color32::from_gray(150),
        );
    }
    let border = if selected {
        Stroke::new(2.0, Color32::from_rgb(90, 160, 255))
    } else {
        Stroke::new(1.0, Color32::from_gray(70))
    };
    painter.rect_stroke(rect, 4.0, border, StrokeKind::Inside);
}

/// Dim light stays visible on a monitor.
fn on_screen(color: Color) -> Color32 {
    let channel = |v: f32| (v.sqrt() * 255.0) as u8;
    Color32::from_rgb(channel(color.r), channel(color.g), channel(color.b))
}

/// Small picture of a stored shape.
pub fn thumbnail(painter: &Painter, rect: Rect, shape: &core_model::Shape) {
    painter.rect_filled(rect, 3.0, Color32::BLACK);
    let painter = painter.with_clip_rect(rect);
    let half = rect.width().min(rect.height()) / 2.0 - 2.0;
    let place = |p: &Point| rect.center() + egui::vec2(p.x, -p.y) * half;
    for path in &shape.paths {
        draw_path(&painter, path, 1.3, place);
    }
}

/// Draws a path as stored, without going through the laser engine.
pub fn draw_path(painter: &Painter, path: &VectorPath, width: f32, place: impl Fn(&Point) -> Pos2) {
    let color = on_screen(path.color);
    let stroke = Stroke::new(width, color);
    match &path.geometry {
        Geometry::Polyline { points } => {
            painter.line(points.iter().map(place).collect(), stroke);
        }
        Geometry::Polygon { points } => {
            painter.add(Shape::closed_line(
                points.iter().map(place).collect(),
                stroke,
            ));
        }
        Geometry::BeamFan { from, to, count } => {
            let steps = f32::from(count.saturating_sub(1).max(1));
            for i in 0..*count {
                let at = f32::from(i) / steps;
                let point =
                    Point::new(from.x + (to.x - from.x) * at, from.y + (to.y - from.y) * at);
                painter.circle_filled(place(&point), width * 1.5, color);
            }
        }
        Geometry::Circle { center, radius } => {
            let edge = place(&Point::new(center.x + radius, center.y));
            painter.circle_stroke(place(center), place(center).distance(edge), stroke);
        }
    }
}
