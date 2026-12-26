//! Draws what an interface sends to its laser, or would send if it were armed.

use core_model::{BlockedArea, Color, Geometry, Point, SafetyZone, VectorPath};
use eframe::egui::{
    self, Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2,
};
use laser_engine::LaserPoint;

#[derive(Clone, Copy, PartialEq)]
pub enum State<'a> {
    /// The laser shows exactly this.
    Live,
    /// The laser is dark. This is what arming would switch on.
    Blackout,
    Unavailable(&'a str),
}

pub fn draw(
    painter: &Painter,
    rect: Rect,
    points: &[LaserPoint],
    zones: &[SafetyZone],
    blocked: Option<&BlockedArea>,
    selected: bool,
    state: State,
) {
    let painter = painter.with_clip_rect(rect);
    painter.rect_filled(rect, 4.0, Color32::BLACK);
    let place = |p: Point| {
        Pos2::new(
            rect.center().x + p.x * rect.width() / 2.0,
            rect.center().y - p.y * rect.height() / 2.0,
        )
    };

    if let Some(area) = blocked {
        painter.add(Shape::mesh(blocked_mesh(area, rect)));
    }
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
        // Clearly weaker than real light.
        let strength = if state == State::Live { 1.0 } else { 0.45 };
        let color = on_screen(color).gamma_multiply(strength);
        let (from, to) = (place(pair[0].pos), place(pair[1].pos));
        if from == to {
            painter.circle_filled(to, 2.5, color);
        } else {
            painter.line_segment([from, to], Stroke::new(1.8, color));
        }
    }

    match state {
        State::Live => {}
        State::Blackout => {
            blackout_badge(&painter, rect);
        }
        State::Unavailable(why) => {
            let gray = Color32::from_gray(150);
            let font = FontId::proportional(16.0);
            painter.text(rect.center(), Align2::CENTER_CENTER, why, font, gray);
        }
    }
    let border = if selected {
        Stroke::new(2.0, Color32::from_rgb(90, 160, 255))
    } else {
        Stroke::new(1.0, Color32::from_gray(70))
    };
    painter.rect_stroke(rect, 4.0, border, StrokeKind::Inside);
}

/// What the zones in the room keep dark.
fn blocked_mesh(area: &BlockedArea, rect: Rect) -> Mesh {
    const CELLS: usize = BlockedArea::CELLS;
    let mut mesh = Mesh::default();
    let size = rect.size() / CELLS as f32;
    let spans = |row: usize| {
        let mut spans = Vec::new();
        let mut column = 0;
        while column < CELLS {
            let from = column;
            let blocked = area.is_blocked(row, from);
            while column < CELLS && area.is_blocked(row, column) == blocked {
                column += 1;
            }
            if blocked {
                spans.push((from, column));
            }
        }
        spans
    };
    let mut row = 0;
    while row < CELLS {
        // Equal rows become one piece.
        let (first, here) = (row, spans(row));
        row += 1;
        while row < CELLS && spans(row) == here {
            row += 1;
        }
        for (from, to) in here {
            let left_top = rect.left_bottom() + Vec2::new(from as f32, -(row as f32)) * size;
            let right_bottom = rect.left_bottom() + Vec2::new(to as f32, -(first as f32)) * size;
            let color = Color32::from_rgb(70, 18, 18);
            mesh.add_colored_rect(Rect::from_min_max(left_top, right_bottom), color);
        }
    }
    mesh
}

/// Says that the lasers are dark, whatever the picture in `rect` shows.
pub(crate) fn blackout_badge(painter: &Painter, rect: Rect) {
    let galley = painter.layout_no_wrap(
        "BLACKOUT · nur Vorschau".into(),
        FontId::proportional(14.0),
        Color32::WHITE,
    );
    let size = galley.size() + Vec2::new(16.0, 8.0);
    let badge = Rect::from_min_size(rect.min + Vec2::splat(8.0), size);
    painter.rect_filled(badge, 4.0, Color32::from_rgb(150, 30, 30));
    painter.galley(badge.min + Vec2::new(8.0, 4.0), galley, Color32::WHITE);
}

/// Dim light stays visible on a monitor.
pub(crate) fn on_screen(color: Color) -> Color32 {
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
