//! Safety zones of one interface, drawn with the mouse in its picture.

use core_model::{InterfaceConfig, Point, SafetyZone};
use eframe::egui::{
    Align2, Color32, CursorIcon, FontId, PointerButton, Pos2, Rect, Response, RichText, Ui, vec2,
};

use crate::ui::{App, new_zone, rectangle};

/// How close to a corner the mouse has to be to take hold of it.
const GRIP: f32 = 12.0;
/// Smaller ones are slips of the mouse.
const SMALLEST: f32 = 0.02;
const RED: Color32 = Color32::from_rgb(230, 70, 60);

#[derive(Default)]
pub(crate) struct ZoneDrawing {
    pub(crate) on: bool,
    held: Option<Held>,
    /// Where the picture is in the window.
    shown: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Grip {
    New,
    /// Number of the zone.
    Whole(usize),
    /// And of the corner.
    Corner(usize, usize),
}

struct Held {
    grip: Grip,
    from: Point,
    /// As they were before.
    zones: Vec<SafetyZone>,
}

fn on_screen(rect: Rect, p: Point) -> Pos2 {
    rect.center() + vec2(p.x, -p.y) * rect.size() / 2.0
}

/// Never outside of the picture.
fn in_picture(rect: Rect, p: Pos2) -> Point {
    let off = (p - rect.center()) * 2.0 / rect.size();
    Point::new(off.x.clamp(-1.0, 1.0), (-off.y).clamp(-1.0, 1.0))
}

fn between(a: Point, b: Point) -> Vec<Point> {
    rectangle(a.x.min(b.x), a.x.max(b.x), a.y.min(b.y), a.y.max(b.y))
}

fn is_inside(outline: &[Point], p: Point) -> bool {
    let next = outline.iter().cycle().skip(1);
    let crossed = outline.iter().zip(next).filter(|(a, b)| {
        (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x
    });
    crossed.count() % 2 == 1
}

/// What the mouse would take hold of. The zone drawn last lies on top.
fn grip_at(zones: &[SafetyZone], rect: Rect, at: Pos2) -> Grip {
    let corners = zones.iter().enumerate().flat_map(|(i, zone)| {
        let corners = zone.outline.iter().enumerate();
        corners.map(move |(k, p)| (on_screen(rect, *p).distance(at), Grip::Corner(i, k)))
    });
    let nearest = corners.min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((away, corner)) = nearest
        && away <= GRIP
    {
        return corner;
    }
    let p = in_picture(rect, at);
    let hit = zones.iter().rposition(|zone| is_inside(&zone.outline, p));
    hit.map_or(Grip::New, Grip::Whole)
}

impl Held {
    /// The zones after the mouse has gone to `to`. With `free` a corner of a
    /// rectangle goes alone.
    fn moved(&self, to: Point, free: bool) -> Vec<SafetyZone> {
        let mut zones = self.zones.clone();
        let (dx, dy) = (to.x - self.from.x, to.y - self.from.y);
        match self.grip {
            Grip::New => {
                if dx.abs() >= SMALLEST && dy.abs() >= SMALLEST {
                    let zone = new_zone(&zones, between(self.from, to));
                    zones.push(zone);
                }
            }
            Grip::Whole(i) => {
                let outline = &mut zones[i].outline;
                // As far as all of it stays in the picture.
                let limited = |by: f32, value: fn(&Point) -> f32| {
                    let ends = outline.iter().map(value);
                    let least = ends.clone().fold(f32::INFINITY, f32::min);
                    let most = ends.fold(f32::NEG_INFINITY, f32::max);
                    by.clamp((-1.0 - least).min(0.0), (1.0 - most).max(0.0))
                };
                let (dx, dy) = (limited(dx, |p| p.x), limited(dy, |p| p.y));
                for p in outline {
                    *p = Point::new(p.x + dx, p.y + dy);
                }
            }
            Grip::Corner(i, k) => {
                let outline = &mut zones[i].outline;
                let across = outline[(k + 2) % outline.len()];
                let upright = outline.len() == 4
                    && *outline
                        == rectangle(outline[0].x, outline[2].x, outline[0].y, outline[2].y);
                if upright && !free {
                    // Never without any area, where nobody could find it again.
                    let apart = |to: f32, across: f32, before: f32| {
                        let side = if before < across { -1.0 } else { 1.0 };
                        across + side * ((to - across) * side).max(SMALLEST)
                    };
                    let old = outline[k];
                    let to = Point::new(apart(to.x, across.x, old.x), apart(to.y, across.y, old.y));
                    *outline = between(across, to);
                } else {
                    outline[k] = to;
                }
            }
        }
        zones
    }
}

impl App {
    /// In show mode nothing that is stored can be changed.
    pub(crate) fn draws_zones(&self) -> bool {
        self.zone_drawing.on && !self.session.show_mode() && !self.space.open
    }

    pub(crate) fn zone_drawing_line(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Fertig").clicked() {
                self.zone_drawing.on = false;
            }
            ui.label(RichText::new("Sperrzonen zeichnen").strong());
            ui.weak(
                "Ziehen: neue Zone · in einer Zone: verschieben · an einer Ecke: Größe, \
                 mit Umschalt nur diese Ecke",
            );
        });
    }

    /// For the picture that `response` belongs to.
    pub(crate) fn draw_zones(&mut self, ui: &Ui, response: &Response, mut config: InterfaceConfig) {
        let rect = response.rect;
        self.zone_drawing.shown = Some(rect);
        let zones = &config.safety.zones;
        let painter = ui.painter_at(rect);
        for zone in zones {
            for p in &zone.outline {
                painter.circle_filled(on_screen(rect, *p), 4.0, RED);
            }
            let ends = zone.outline.iter().map(|p| on_screen(rect, *p));
            let middle = Rect::from_points(&ends.collect::<Vec<_>>()).center();
            let font = FontId::proportional(13.0);
            painter.text(middle, Align2::CENTER_CENTER, &zone.name, font, RED);
        }
        if let Some(at) = response.hover_pos()
            && self.zone_drawing.held.is_none()
        {
            ui.ctx().set_cursor_icon(match grip_at(zones, rect, at) {
                Grip::New => CursorIcon::Crosshair,
                Grip::Whole(_) => CursorIcon::Grab,
                Grip::Corner(..) => CursorIcon::Move,
            });
        }
        if response.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
        {
            self.zone_drawing.held = Some(Held {
                grip: grip_at(zones, rect, from),
                from: in_picture(rect, from),
                zones: zones.clone(),
            });
        }
        if let Some(held) = &self.zone_drawing.held
            && response.dragged_by(PointerButton::Primary)
            && let Some(to) = response.interact_pointer_pos()
        {
            let free = ui.input(|i| i.modifiers.shift);
            config.safety.zones = held.moved(in_picture(rect, to), free);
            self.session.edit_interface(config);
        }
        if !response.dragged() {
            self.zone_drawing.held = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use core_model::{Command, PlacedLaser};
    use eframe::egui::{Modifiers, Shape, Vec2};
    use egui_kittest::Harness;

    use super::*;
    use crate::space::tests::drag;
    use crate::ui::tests::{click, harness};

    fn close(a: &[Point], b: &[(f32, f32)]) -> bool {
        let near = |(a, b): (&Point, &(f32, f32))| (a.x - b.0).hypot(a.y - b.1) < 0.02;
        a.len() == b.len() && a.iter().zip(b).all(near)
    }

    #[test]
    fn zones_are_drawn_in_the_picture() {
        let mut h = harness();
        click(&mut h, "Zonen im Bild zeichnen");
        let zones = |h: &Harness<'_, App>| {
            let interfaces = &h.state().session.project().interfaces;
            interfaces.values().next().unwrap().safety.zones.clone()
        };
        let picture = h.state().zone_drawing.shown.unwrap();
        let at = |x, y| on_screen(picture, Point::new(x, y));

        drag(&mut h, at(-0.6, 0.6), at(0.2, -0.2), Modifiers::NONE);
        let drawn = zones(&h);
        assert_eq!(drawn.len(), 1);
        assert_eq!(drawn[0].max_intensity, 0.0);
        let first = [(-0.6, -0.2), (0.2, -0.2), (0.2, 0.6), (-0.6, 0.6)];
        assert!(close(&drawn[0].outline, &first), "{drawn:?}");

        // Up to the edge, but not past it.
        drag(&mut h, at(-0.2, 0.2), at(-0.9, 0.2), Modifiers::NONE);
        let moved = [(-1.0, -0.2), (-0.2, -0.2), (-0.2, 0.6), (-1.0, 0.6)];
        assert!(close(&zones(&h)[0].outline, &moved), "{:?}", zones(&h));

        drag(&mut h, at(-0.2, -0.2), at(0.5, -0.5), Modifiers::NONE);
        let larger = [(-1.0, -0.5), (0.5, -0.5), (0.5, 0.6), (-1.0, 0.6)];
        assert!(close(&zones(&h)[0].outline, &larger), "{:?}", zones(&h));

        drag(&mut h, at(0.5, 0.6), at(0.2, 0.3), Modifiers::SHIFT);
        let bent = [(-1.0, -0.5), (0.5, -0.5), (0.2, 0.3), (-1.0, 0.6)];
        assert!(close(&zones(&h)[0].outline, &bent), "{:?}", zones(&h));

        click(&mut h, "Rückgängig");
        assert!(close(&zones(&h)[0].outline, &larger), "one step each");
        drag(
            &mut h,
            at(0.7, 0.7),
            at(0.7, 0.7) + Vec2::splat(1.0),
            Modifiers::NONE,
        );
        assert_eq!(zones(&h).len(), 1, "a slip of the mouse");

        click(&mut h, "Fertig");
        drag(&mut h, at(0.6, 0.6), at(0.9, 0.9), Modifiers::NONE);
        assert_eq!(zones(&h).len(), 1);
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn zones_can_be_hidden_in_the_flat_picture() {
        let mut h = harness();
        let interfaces = &h.state().session.project().interfaces;
        let mut config = interfaces.values().next().unwrap().clone();
        let id = config.id;
        let outline = rectangle(-1.0, 1.0, -1.0, -0.4);
        config.safety.zones.push(new_zone(&[], outline));
        // Around the laser, so the whole picture is blocked.
        let mut zone = core_model::RoomZone::new("x");
        zone.position.z = 0.0;
        let commands = vec![
            Command::PutInterface(config),
            Command::PutLaser(PlacedLaser::new("A", Some(id))),
            Command::PutRoomZone(zone),
        ];
        let session = &mut h.state_mut().session;
        session.execute(Command::Batch(commands));
        h.run_steps(3);
        // Dashes of the outline, and the area of the zone in the room.
        let drawn = |h: &Harness<'_, App>| {
            let shapes = || h.output().shapes.iter().map(|s| &s.shape);
            let red = Color32::from_rgb(200, 60, 60);
            let dash =
                |s: &&Shape| matches!(s, Shape::LineSegment { stroke, .. } if stroke.color == red);
            let area = |s: &&Shape| matches!(s, Shape::Mesh(m) if m.vertices.iter().any(|v| v.color == Color32::from_rgb(70, 18, 18)));
            (shapes().any(|s| dash(&s)), shapes().any(|s| area(&s)))
        };
        assert_eq!(drawn(&h), (true, true));
        click(&mut h, "Sperrzonen");
        assert_eq!(drawn(&h), (false, false));
        let session = &h.state().session;
        assert_eq!(session.blocked(id).unwrap().share(), 1.0, "still dark");
        assert_eq!(session.interface(id).unwrap().safety.zones.len(), 1);

        // Whoever draws them sees them.
        click(&mut h, "Zonen im Bild zeichnen");
        assert_eq!(drawn(&h), (true, true));
        click(&mut h, "Fertig");
        assert_eq!(drawn(&h), (false, false));
        click(&mut h, "Sperrzonen");
        assert_eq!(drawn(&h), (true, true));
    }
}
