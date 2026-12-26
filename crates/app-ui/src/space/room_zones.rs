//! Zones in the room that no beam may cross: how they look in the 3D view, and
//! how they are set up there and next to it.

use core_model::RoomZoneId;

use super::*;

const RED: Color32 = Color32::from_rgb(230, 70, 60);

/// Zones as far as the window is concerned.
pub(crate) struct ZoneView {
    /// Whether they are drawn. They count either way.
    pub(crate) shown: bool,
    selected: Option<RoomZoneId>,
    held: Option<HeldZone>,
    /// Edit in progress. Becomes one undo step when mouse and keyboard let go.
    draft: Option<RoomZone>,
}

impl Default for ZoneView {
    fn default() -> Self {
        Self {
            shown: true,
            selected: None,
            held: None,
            draft: None,
        }
    }
}

impl ZoneView {
    pub(super) fn is_selected(&self, id: RoomZoneId) -> bool {
        self.selected == Some(id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Grip {
    Middle,
    /// As in [`RoomZone::corners`], one of those on the underside.
    Corner(usize),
}

struct HeldZone {
    /// As it was before.
    zone: RoomZone,
    grip: Grip,
    from: Pos2,
}

fn place_of(zone: &RoomZone, grip: Grip) -> Position {
    match grip {
        Grip::Corner(i) => zone.corners()[i],
        Grip::Middle => Position {
            y: zone.position.y + zone.height / 2.0,
            ..zone.position
        },
    }
}

impl HeldZone {
    fn moved(&self, lens: &Lens, to: Pos2, upwards: bool) -> RoomZone {
        let start = place_of(&self.zone, self.grip);
        let mut zone = self.zone.clone();
        let limit = PlacedLaser::MAX_DISTANCE_M;
        let Grip::Corner(corner) = self.grip else {
            let end = dragged(lens, start, self.from, to, upwards);
            let place = &mut zone.position;
            // Without the noise of adding.
            let by = |v: f32, from: f32, to: f32| ((v + to - from) * 1000.0).round() / 1000.0;
            place.x = by(place.x, start.x, end.x).clamp(-limit, limit);
            place.y = by(place.y, start.y, end.y).clamp(place.y.min(0.0), limit);
            place.z = by(place.z, start.z, end.z).clamp(-limit, limit);
            return zone;
        };
        // The corner across stays where it is.
        let end = dragged(lens, start, self.from, to, false);
        let across = self.zone.corners()[corner ^ 5];
        let (sin, cos) = zone.turn.to_radians().sin_cos();
        let (x, z) = (end.x - across.x, end.z - across.z);
        let away = [x * cos - z * sin, x * sin + z * cos];
        let sign = |bit: usize| if corner & bit == 0 { -1.0 } else { 1.0 };
        let size = |away: f32, sign: f32| {
            let size = (away * sign * 10.0).round() / 10.0;
            size.clamp(RoomZone::MIN_SIZE_M, RoomZone::MAX_SIZE_M)
        };
        zone.width = size(away[0], sign(1));
        zone.depth = size(away[1], sign(4));
        let (x, z) = (zone.width * sign(1) / 2.0, zone.depth * sign(4) / 2.0);
        zone.position.x = (across.x + x * cos + z * sin).clamp(-limit, limit);
        zone.position.z = (across.z + z * cos - x * sin).clamp(-limit, limit);
        zone
    }
}

impl Venue<'_> {
    pub fn draw_zones(
        &self,
        painter: &Painter,
        lens: &Lens,
        selected: impl Fn(RoomZoneId) -> bool,
    ) {
        for zone in self.zones {
            let selected = selected(zone.id);
            draw_zone(painter, lens, zone, selected);
            if self.labels
                && let Some(at) = lens.point(place_of(zone, Grip::Middle).into())
            {
                let font = FontId::proportional(12.0);
                let below = at + vec2(0.0, 10.0);
                painter.text(below, Align2::CENTER_TOP, &zone.name, font, RED);
            }
        }
    }
}

fn draw_zone(painter: &Painter, lens: &Lens, zone: &RoomZone, selected: bool) {
    let corners = zone.corners().map(V3::from);
    let mut mesh = Mesh::default();
    for [a, b, c, d] in [
        [0, 1, 3, 2],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 2, 6, 4],
        [1, 3, 7, 5],
    ] {
        for triangle in [[a, b, c], [a, c, d]] {
            let seen = triangle.map(|i| lens.see(corners[i], 0.09));
            add_sheet(&mut mesh, lens, seen, RED);
        }
    }
    painter.add(Shape::mesh(mesh));
    let line = Stroke::new(if selected { 2.0 } else { 1.0 }, RED);
    for (i, bit) in (0..8).flat_map(|i| [1, 2, 4].map(|bit| (i, bit))) {
        if i & bit == 0
            && let Some(ends) = lens.line(corners[i], corners[i | bit])
        {
            painter.line_segment(ends, line);
        }
    }
    let grips = [
        Grip::Corner(0),
        Grip::Corner(1),
        Grip::Corner(4),
        Grip::Corner(5),
    ];
    let grips = grips.iter().filter(|_| selected);
    for grip in grips.chain([&Grip::Middle]) {
        if let Some(at) = lens.point(place_of(zone, *grip).into()) {
            painter.circle_filled(at, 4.0, RED);
        }
    }
}

impl App {
    /// All zones in the order they are shown, with the edit in progress.
    fn room_zones(&self) -> Vec<RoomZone> {
        let zones = self.session.project().room_zones.values();
        let draft = self.space.zones.draft.as_ref();
        let newest = |z: &RoomZone| draft.filter(|d| d.id == z.id).unwrap_or(z).clone();
        let mut zones: Vec<_> = zones.map(newest).collect();
        zones.sort_by_cached_key(|z| (z.name.to_lowercase(), z.id));
        zones
    }

    pub(super) fn shown_zones(&self) -> Vec<RoomZone> {
        match self.space.zones.shown {
            true => self.room_zones(),
            false => Vec::new(),
        }
    }

    pub(super) fn zones_switch(&mut self, ui: &mut Ui) {
        ui.toggle_value(&mut self.space.zones.shown, "Sperrzonen")
            .on_hover_text("Zonen im Bild zeigen. Ausgeblendet bleiben sie genauso gesperrt.");
    }

    /// For the flat pictures. Whoever draws zones has to see them.
    pub(crate) fn shows_flat_zones(&self) -> bool {
        self.space.zones.shown || self.draws_zones()
    }

    pub(crate) fn commit_zone(&mut self) {
        self.space.zones.held = None;
        if let Some(draft) = self.space.zones.draft.take() {
            let before = self.session.project().room_zones.get(&draft.id);
            if before.is_some_and(|before| *before != draft) {
                self.session.execute(Command::PutRoomZone(draft));
            }
        }
    }

    /// Lets the mouse take hold of zones. `true` if it has to do with one of them
    /// and with nothing else.
    pub(super) fn move_zones(
        &mut self,
        ui: &Ui,
        response: &Response,
        lens: &Lens,
        lasers: &[PlacedLaser],
    ) -> bool {
        if self.session.show_mode() || self.space.held.is_some() {
            return false;
        }
        if let Some(held) = &self.space.zones.held {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            if response.dragged_by(PointerButton::Primary)
                && let Some(to) = response.interact_pointer_pos()
            {
                let upwards = ui.input(|i| i.modifiers.shift);
                self.space.zones.draft = Some(held.moved(lens, to, upwards));
            }
            return true;
        }
        let zones = self.shown_zones();
        let away = |place: Position, p: Pos2| Some(lens.point(place.into())?.distance(p));
        let near = |p: Pos2| {
            // A laser in the same place comes first.
            if lasers
                .iter()
                .any(|l| away(l.position, p).is_some_and(|away| away <= GRIP))
            {
                return None;
            }
            let grips = zones.iter().flat_map(|zone| {
                let corners = [0, 1, 4, 5].map(Grip::Corner);
                let selected = self.space.zones.is_selected(zone.id);
                let corners = corners.into_iter().filter(move |_| selected);
                let grips = corners.chain([Grip::Middle]);
                grips.map(move |grip| (zone, grip))
            });
            let all = grips.filter_map(|(z, grip)| Some((away(place_of(z, grip), p)?, z, grip)));
            let nearest = all.min_by(|a, b| a.0.total_cmp(&b.0));
            let nearest = nearest.filter(|(away, ..)| *away <= GRIP);
            nearest.map(|(_, zone, grip)| (zone.clone(), grip))
        };
        if response.hover_pos().is_some_and(|p| near(p).is_some()) {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let hit = near(p);
            self.space.zones.selected = hit.as_ref().map(|(zone, _)| zone.id);
            return hit.is_some();
        }
        if response.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
            && let Some((zone, grip)) = near(from)
        {
            self.space.zones.selected = Some(zone.id);
            self.space.zones.held = Some(HeldZone { zone, grip, from });
            return true;
        }
        false
    }

    /// Settings of the zones, next to those of the lasers.
    pub(crate) fn zone_settings(&mut self, ui: &mut Ui) {
        let zones = self.room_zones();
        ui.horizontal(|ui| {
            ui.heading("Sperrzonen im Raum");
            if ui.button("+ Zone im Raum").clicked() {
                self.commit_zone();
                let zone = RoomZone::new(free_zone_name(&zones));
                self.space.zones.selected = Some(zone.id);
                self.space.zones.shown = true;
                self.session.execute(Command::PutRoomZone(zone));
            }
        });
        if zones.is_empty() {
            ui.weak(
                "Kein Strahl geht durch so eine Zone. Für jedes Interface wird berechnet, \
                 was dafür dunkel bleiben muss.",
            );
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for zone in &zones {
                let selected = self.space.zones.is_selected(zone.id);
                if ui.selectable_label(selected, &zone.name).clicked() {
                    self.space.zones.selected = Some(zone.id);
                }
            }
        });
        if !self.space.zones.shown {
            ui.weak("Die Zonen sind im Bild ausgeblendet, aber weiter gesperrt.");
        }
        let selected = |z: &&RoomZone| self.space.zones.is_selected(z.id);
        if let Some(before) = zones.iter().find(selected).cloned() {
            let mut zone = before.clone();
            ui.push_id(zone.id, |ui| zone_form(ui, &mut zone));
            if zone != before {
                self.space.zones.draft = Some(zone);
            }
            if ui.button("Zone im Raum löschen").clicked() {
                self.space.zones.draft = None;
                self.session.execute(Command::RemoveRoomZone(before.id));
            }
        }
        self.zone_effects(ui, &zones);
    }

    /// What the zones mean for each interface.
    fn zone_effects(&self, ui: &mut Ui, zones: &[RoomZone]) {
        let warn = ui.visuals().warn_fg_color;
        let lasers = self.lasers();
        let mut without = Vec::new();
        for (id, name) in self.interfaces() {
            let mut here = lasers.iter().filter(|l| l.interface == Some(id)).peekable();
            if here.peek().is_none() {
                without.push(name);
                continue;
            }
            let inside = here.find(|l| zones.iter().any(|z| z.contains(l.position)));
            if let Some(laser) = inside {
                let text = format!(
                    "{name}: ganz dunkel, weil {} in einer Zone oder ihrem Abstand steht",
                    laser.name
                );
                ui.colored_label(warn, text);
            } else {
                let share = self.session.blocked(id).map_or(0.0, |area| area.share());
                ui.label(format!("{name}: {:.0} % des Bilds gesperrt", share * 100.0));
            }
        }
        if !without.is_empty() {
            let text = format!(
                "Hier wirken die Zonen nicht, weil kein Laser im Raum steht: {}",
                without.join(", ")
            );
            ui.colored_label(warn, text);
        }
        ui.weak(
            "Hängen mehrere Laser an einem Interface, bleibt bei allen dunkel, was einer von \
             ihnen nicht darf. Die Zonen stimmen nur, wenn Platz, Winkel und Ablenkwinkel der \
             Laser hier der Wirklichkeit entsprechen. Spiegelungen an Wänden oder Traversen \
             sind nicht berücksichtigt. Eine Laserschutz-Abnahme ersetzt das nicht.",
        );
    }
}

fn free_zone_name(zones: &[RoomZone]) -> String {
    let mut names =
        std::iter::once("Publikum".to_owned()).chain((2..).map(|n| format!("Sperrzone {n}")));
    let free = names.find(|name| !zones.iter().any(|z| z.name == *name));
    free.expect("an unused number always exists")
}

fn zone_form(ui: &mut Ui, zone: &mut RoomZone) {
    ui.horizontal(|ui| {
        let label = ui.label("Name der Zone");
        ui.text_edit_singleline(&mut zone.name)
            .labelled_by(label.id);
    });
    let far = PlacedLaser::MAX_DISTANCE_M;
    let place = -far..=far;
    let size = RoomZone::MIN_SIZE_M..=RoomZone::MAX_SIZE_M;
    egui::Grid::new("zone").show(ui, |ui| {
        for (name, value, range) in [
            ("Mitte nach rechts", &mut zone.position.x, place.clone()),
            ("Mitte zum Publikum", &mut zone.position.z, place.clone()),
            ("Unterkante", &mut zone.position.y, place),
            ("Zonenbreite", &mut zone.width, size.clone()),
            ("Zonentiefe", &mut zone.depth, size.clone()),
            ("Zonenhöhe", &mut zone.height, size),
            (
                "Abstand rundum",
                &mut zone.margin,
                0.0..=RoomZone::MAX_MARGIN_M,
            ),
        ] {
            let label = ui.label(name);
            let field = DragValue::new(value).range(range).speed(0.05);
            ui.add(field.max_decimals(2).suffix(" m"))
                .labelled_by(label.id);
            ui.end_row();
        }
    });
    let turn = Slider::new(&mut zone.turn, -180.0..=180.0).max_decimals(1);
    ui.add(turn.suffix("°").text("Zone drehen"));
    ui.weak("Im Bild: Mitte ziehen verschiebt, mit Umschalt die Höhe. Ecken ändern die Größe.");
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;

    use super::super::tests::drag;
    use super::*;
    use crate::ui::tests::{click, harness};

    #[test]
    fn zones_are_set_up_moved_and_hidden() {
        let mut h = harness();
        click(&mut h, "3D");
        click(&mut h, "Für jedes Interface einen aufstellen");
        click(&mut h, "+ Zone im Raum");
        click(&mut h, "Oben");
        let zone = |h: &egui_kittest::Harness<'_, App>| {
            let zones = &h.state().session.project().room_zones;
            assert_eq!(zones.len(), 1);
            zones.values().next().unwrap().clone()
        };
        let before = zone(&h);
        let id = h.state().interfaces()[0].0;
        let share =
            |h: &egui_kittest::Harness<'_, App>| h.state().session.blocked(id).unwrap().share();
        let blocked = share(&h);
        assert!(blocked > 0.0);

        let screen = |h: &egui_kittest::Harness<'_, App>, p: Position| {
            let lens = h.state().space.camera.lens(h.state().space.shown);
            lens.point(p.into()).unwrap()
        };
        let middle = place_of(&before, Grip::Middle);
        let to = Position {
            x: 3.0,
            z: 14.0,
            ..middle
        };
        let (from, to) = (screen(&h, middle), screen(&h, to));
        drag(&mut h, from, to, Modifiers::NONE);
        let moved = zone(&h);
        assert_eq!((moved.position.x, moved.position.z), (3.0, 14.0));
        assert_eq!((moved.width, moved.depth), (before.width, before.depth));
        assert_ne!(share(&h), blocked);

        // The corner at the back left, the one at the front right stays.
        let corner = moved.corners()[0];
        let to = Position {
            x: corner.x + 4.0,
            z: corner.z + 2.0,
            ..corner
        };
        let (from, to) = (screen(&h, corner), screen(&h, to));
        drag(&mut h, from, to, Modifiers::NONE);
        let smaller = zone(&h);
        assert_eq!((smaller.width, smaller.depth), (16.0, 14.0));
        let (a, b) = (moved.corners()[5], smaller.corners()[5]);
        assert!((a.x - b.x).hypot(a.z - b.z) < 0.01, "{a:?} {b:?}");

        // Hidden, it cannot be taken hold of, but is still dark.
        let blocked = share(&h);
        click(&mut h, "Sperrzonen");
        assert!(h.state().shown_zones().is_empty());
        let from = screen(&h, place_of(&smaller, Grip::Middle));
        drag(&mut h, from, from + vec2(60.0, 0.0), Modifiers::NONE);
        assert_eq!(zone(&h), smaller);
        assert_eq!(share(&h), blocked);
        click(&mut h, "Sperrzonen");

        click(&mut h, "Rückgängig");
        assert_eq!(zone(&h), moved, "one undo step each");
        click(&mut h, "Rückgängig");
        assert_eq!(zone(&h), before);
        click(&mut h, "Zone im Raum löschen");
        assert!(h.state().session.project().room_zones.is_empty());
        assert_eq!(share(&h), 0.0);
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn corners_of_turned_zones_keep_the_one_across() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(600.0));
        let lens = VIEWS[3].1.lens(rect);
        let mut zone = RoomZone::new("x");
        (zone.turn, zone.position.z, zone.width, zone.depth) = (35.0, 6.0, 8.0, 6.0);
        for corner in [0, 1, 4, 5] {
            let from = lens.point(zone.corners()[corner].into()).unwrap();
            let held = HeldZone {
                zone: zone.clone(),
                grip: Grip::Corner(corner),
                from,
            };
            let to = from + vec2(17.0, -23.0);
            let after = held.moved(&lens, to, false);
            let (a, b) = (zone.corners()[corner ^ 5], after.corners()[corner ^ 5]);
            assert!((a.x - b.x).hypot(a.z - b.z) < 0.01, "{corner}");
            let there = lens.point(after.corners()[corner].into()).unwrap();
            assert!(there.distance(to) < 4.0, "{corner}: {there} {to}");
        }
    }

    /// `OPENLASER_SCREENSHOT=out/zones.png cargo test -p app-ui -- --ignored room_zones`
    #[test]
    #[ignore = "needs a graphics driver"]
    fn picture_of_zones() {
        let path = std::env::var("OPENLASER_SCREENSHOT").expect("OPENLASER_SCREENSHOT is set");
        let dir = tempfile::tempdir().unwrap();
        let session = crate::session::Session::open(&dir.path().join("l.sqlite"));
        let mut h = egui_kittest::Harness::builder()
            .with_size(Vec2::new(1440.0, 900.0))
            .wgpu()
            .build_ui_state(|ui, app: &mut App| app.show(ui), App::new(session));
        click(&mut h, "+ Neues Interface");
        let ids: Vec<_> = h.state().interfaces().iter().map(|(id, _)| *id).collect();
        // A circle that looks inwards, half of it on each interface.
        let lasers = (0..12).map(|i| {
            let angle = (i as f32 * 30.0).to_radians();
            let mut laser = PlacedLaser::new(format!("L{i}"), Some(ids[i / 6]));
            let (x, z) = (angle.sin() * 12.0, 8.0 + angle.cos() * 12.0);
            laser.position = Position { x, y: 3.5, z };
            let to = Position {
                x: 0.0,
                y: 5.0,
                z: 8.0,
            };
            laser.aim_at(to).unwrap();
            Command::PutLaser(laser)
        });
        let lasers = lasers.collect();
        h.state_mut().session.execute(Command::Batch(lasers));
        click(&mut h, "3D");
        click(&mut h, "+ Zone im Raum");
        let zones = &h.state().session.project().room_zones;
        let mut zone = zones.values().next().unwrap().clone();
        (zone.width, zone.depth, zone.position.z) = (10.0, 10.0, 8.0);
        h.state_mut().session.execute(Command::PutRoomZone(zone));
        click(&mut h, "Tunnel");
        click(&mut h, "Scharf schalten");
        for (name, view) in [("3d", "Schräg"), ("flach", "Vorschau")] {
            click(&mut h, view);
            if name == "flach" {
                click(&mut h, "Zonen im Bild zeichnen");
                let picture = h.get_by_label("Fertig").rect();
                let from = picture.center_bottom() + vec2(330.0, 330.0);
                drag(&mut h, from, from + vec2(150.0, 90.0), Modifiers::NONE);
            }
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(16));
                h.step();
            }
            let path = path.replace(".png", &format!("-{name}.png"));
            h.render().unwrap().save(path).unwrap();
        }
    }
}
