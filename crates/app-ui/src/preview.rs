//! Draws what an interface really sends to its laser.

use core_model::{Point, SafetyZone};
use eframe::egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, StrokeKind};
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
        // Dim light stays visible on a monitor.
        let channel = |v: f32| (v.sqrt() * 255.0) as u8;
        let color = Color32::from_rgb(channel(color.r), channel(color.g), channel(color.b));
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
