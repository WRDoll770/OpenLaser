//! The venue in 3D: where the lasers stand, what they hang on, and their beams in
//! the air. Shows the same frames as the flat previews and never sends anything.

use std::collections::BTreeMap;
use std::ops::{Add, Mul, Sub};

use core_model::{Command, InterfaceId, LaserId, PlacedLaser, Point, Position, ScannerProfile};
use eframe::egui::epaint::{Mesh, Vertex, WHITE_UV};
use eframe::egui::{
    self, Align2, Button, Color32, ComboBox, CursorIcon, DragValue, FontId, Painter, PointerButton,
    Pos2, Rect, Response, Sense, Shape, Slider, Stroke, Ui, Vec2, vec2,
};
use laser_engine::LaserPoint;

use crate::preview::{blackout_badge, on_screen};
use crate::ui::App;

/// How far the beams can be seen, in metres.
const REACH_M: f32 = 45.0;
/// Nothing closer to the eye than this is drawn.
const NEAR_M: f32 = 0.1;
/// Height of the picture at a distance of one.
const LENS: f32 = 1.1;
/// How close to a laser the mouse has to be to take hold of it.
const GRIP: f32 = 14.0;
const SELECTED: Color32 = Color32::from_rgb(90, 160, 255);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct V3 {
    x: f32,
    y: f32,
    z: f32,
}

const fn v3(x: f32, y: f32, z: f32) -> V3 {
    V3 { x, y, z }
}

impl From<Position> for V3 {
    fn from(p: Position) -> Self {
        v3(p.x, p.y, p.z)
    }
}

impl Add for V3 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        v3(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Sub for V3 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        self + o * -1.0
    }
}

impl Mul<f32> for V3 {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        v3(self.x * k, self.y * k, self.z * k)
    }
}

impl V3 {
    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    fn cross(self, o: Self) -> Self {
        v3(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    fn normalized(self) -> Self {
        self * (1.0 / self.dot(self).sqrt())
    }
}

/// Looks at `target` from a distance, like a camera on a string.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Camera {
    target: V3,
    distance: f32,
    /// Degrees to the right of the audience's middle.
    yaw: f32,
    /// Degrees from above.
    pitch: f32,
}

const VIEWS: [(&str, Camera); 4] = [
    (
        "Schräg",
        Camera {
            target: v3(0.0, 8.0, 15.0),
            distance: 36.0,
            yaw: 58.0,
            pitch: 12.0,
        },
    ),
    (
        "Publikum",
        Camera {
            target: v3(0.0, 5.0, 0.0),
            distance: 20.0,
            yaw: 0.0,
            pitch: -9.0,
        },
    ),
    (
        "Seite",
        Camera {
            target: v3(0.0, 5.0, 8.0),
            distance: 30.0,
            yaw: 90.0,
            pitch: 3.0,
        },
    ),
    (
        "Oben",
        Camera {
            target: v3(0.0, 0.0, 6.0),
            distance: 32.0,
            yaw: 0.0,
            pitch: 89.0,
        },
    ),
];

/// The camera, ready for one picture.
struct Lens {
    eye: V3,
    right: V3,
    up: V3,
    forward: V3,
    middle: Pos2,
    /// Points on the screen for a metre at a distance of one metre.
    scale: f32,
}

impl Camera {
    fn lens(&self, rect: Rect) -> Lens {
        let yaw = self.yaw.to_radians();
        // Never below the floor.
        let lowest = ((0.3 - self.target.y) / self.distance)
            .clamp(-1.0, 1.0)
            .asin();
        let pitch = self.pitch.to_radians().max(lowest);
        let back = v3(
            yaw.sin() * pitch.cos(),
            pitch.sin(),
            yaw.cos() * pitch.cos(),
        );
        Lens {
            eye: self.target + back * self.distance,
            right: v3(yaw.cos(), 0.0, -yaw.sin()),
            up: v3(
                -yaw.sin() * pitch.sin(),
                pitch.cos(),
                -yaw.cos() * pitch.sin(),
            ),
            forward: back * -1.0,
            middle: rect.center(),
            scale: rect.height() / LENS,
        }
    }
}

/// A corner as the camera sees it, not yet on the screen.
#[derive(Clone, Copy)]
struct Corner {
    /// To the right, up, and away from the eye.
    at: V3,
    light: f32,
}

impl Lens {
    fn see(&self, p: V3, light: f32) -> Corner {
        let d = p - self.eye;
        let at = v3(d.dot(self.right), d.dot(self.up), d.dot(self.forward));
        Corner { at, light }
    }

    fn flat(&self, at: V3) -> Pos2 {
        self.middle + vec2(at.x, -at.y) * (self.scale / at.z)
    }

    fn point(&self, p: V3) -> Option<Pos2> {
        let at = self.see(p, 1.0).at;
        (at.z > NEAR_M).then(|| self.flat(at))
    }

    /// The visible part of a line.
    fn line(&self, a: V3, b: V3) -> Option<[Pos2; 2]> {
        let [a, b] = clip_line(self.see(a, 1.0), self.see(b, 1.0))?;
        Some([self.flat(a.at), self.flat(b.at)])
    }

    /// Direction in which a place on the screen lies.
    fn ray(&self, p: Pos2) -> V3 {
        let off = (p - self.middle) / self.scale;
        (self.forward + self.right * off.x + self.up * -off.y).normalized()
    }
}

/// Where the line crosses the plane right in front of the eye.
fn at_near(a: Corner, b: Corner) -> Corner {
    let t = (NEAR_M - a.at.z) / (b.at.z - a.at.z);
    Corner {
        at: a.at + (b.at - a.at) * t,
        light: a.light + (b.light - a.light) * t,
    }
}

fn clip_line(a: Corner, b: Corner) -> Option<[Corner; 2]> {
    match (a.at.z >= NEAR_M, b.at.z >= NEAR_M) {
        (true, true) => Some([a, b]),
        (true, false) => Some([a, at_near(a, b)]),
        (false, true) => Some([at_near(a, b), b]),
        (false, false) => None,
    }
}

/// Light adds up on the screen, as it does in the air.
fn additive(color: Color32, light: f32) -> Color32 {
    let part = |v: u8| (f32::from(v) * light).round().min(255.0) as u8;
    Color32::from_rgba_premultiplied(part(color.r()), part(color.g()), part(color.b()), 0)
}

fn push(mesh: &mut Mesh, corners: impl IntoIterator<Item = (Pos2, Color32)>) {
    let first = mesh.vertices.len() as u32;
    let vertex = |(pos, color)| Vertex {
        pos,
        uv: WHITE_UV,
        color,
    };
    mesh.vertices.extend(corners.into_iter().map(vertex));
    for i in first + 2..mesh.vertices.len() as u32 {
        mesh.add_triangle(first, i - 1, i);
    }
}

fn add_sheet(mesh: &mut Mesh, lens: &Lens, corners: [Corner; 3], color: Color32) {
    let mut shown = [None; 4];
    let mut n = 0;
    for i in 0..3 {
        let (a, b) = (corners[i], corners[(i + 1) % 3]);
        let (a_in, b_in) = (a.at.z >= NEAR_M, b.at.z >= NEAR_M);
        for corner in [a_in.then_some(a), (a_in != b_in).then(|| at_near(a, b))] {
            if corner.is_some() {
                shown[n] = corner;
                n += 1;
            }
        }
    }
    if n >= 3 {
        let on_screen = |c: Corner| (lens.flat(c.at), additive(color, c.light));
        push(mesh, shown.into_iter().flatten().map(on_screen));
    }
}

fn add_line(mesh: &mut Mesh, lens: &Lens, ends: [Corner; 2], width: f32, color: Color32) {
    let Some([a, b]) = clip_line(ends[0], ends[1]) else {
        return;
    };
    let (from, to) = (lens.flat(a.at), lens.flat(b.at));
    let side = (to - from).normalized().rot90() * width / 2.0;
    // Bright in the middle and soft at the edges.
    let (bright_a, bright_b) = (additive(color, a.light), additive(color, b.light));
    let dark = Color32::TRANSPARENT;
    for side in [side, -side] {
        push(
            mesh,
            [
                (from, bright_a),
                (to, bright_b),
                (to + side, dark),
                (from + side, dark),
            ],
        );
    }
}

/// Where a laser sends the light for a point of the picture. The mirrors turn by
/// an angle, so the edge of the picture is half the spread away from its middle.
fn direction(laser: &PlacedLaser, p: Point) -> V3 {
    let half = (laser.spread / 2.0).to_radians();
    // Right in the picture is right for the laser, and left for who faces it.
    let (x, y, z) = (-(p.x * half).tan(), (p.y * half).tan(), 1.0);
    let (sin, cos) = laser.roll.to_radians().sin_cos();
    let (x, y) = (x * cos - y * sin, x * sin + y * cos);
    let (sin, cos) = laser.tilt.to_radians().sin_cos();
    let (y, z) = (y * cos + z * sin, z * cos - y * sin);
    let (sin, cos) = laser.pan.to_radians().sin_cos();
    v3(x * cos + z * sin, y, z * cos - x * sin).normalized()
}

/// Where a beam ends: on the floor, or where it is too faint to be seen.
fn reach(from: V3, direction: V3) -> f32 {
    if direction.y < 0.0 && from.y > 0.0 {
        (from.y / -direction.y).min(REACH_M)
    } else {
        REACH_M
    }
}

/// The light of one laser. Slow or resting mirrors give bright beams, quick
/// movements thin sheets.
fn add_light(
    mesh: &mut Mesh,
    lens: &Lens,
    laser: &PlacedLaser,
    points: &[LaserPoint],
    strength: f32,
) {
    let from = V3::from(laser.position);
    let usual_step = ScannerProfile::default().lit_step;
    let source = |light| lens.see(from, light);
    let end = |p: Point, light: f32| {
        let direction = direction(laser, p);
        let far = reach(from, direction);
        let faded = light * (1.0 - 0.85 * far / REACH_M);
        lens.see(from + direction * far, faded)
    };
    let mut resting = 0;
    for (i, pair) in points.windows(2).enumerate() {
        let [a, b] = [pair[0], pair[1]];
        if !b.color.is_lit() {
            resting = 0;
            continue;
        }
        let color = on_screen(b.color);
        let (dx, dy) = (b.pos.x - a.pos.x, b.pos.y - a.pos.y);
        let step = dx.hypot(dy);
        if step < 1e-4 {
            resting += 1;
            // One beam for the whole rest, when it is over.
            let next = points.get(i + 2);
            let goes_on = next.is_some_and(|n| {
                n.color.is_lit() && (n.pos.x - b.pos.x).hypot(n.pos.y - b.pos.y) < 1e-4
            });
            if !goes_on {
                let light = strength * (0.3 + 0.08 * resting as f32).min(1.0);
                let ends = [source(light), end(b.pos, light)];
                add_line(mesh, lens, ends, 5.0, color);
                resting = 0;
            }
            continue;
        }
        resting = 0;
        // Seen along its surface a sheet of light is brighter than from the front.
        let (one, other) = (direction(laser, a.pos), direction(laser, b.pos));
        let across = one.cross(other);
        let look = from + one * 10.0 - lens.eye;
        let facing = across.dot(look) / (across.dot(across) * look.dot(look)).sqrt();
        let depth = (0.45 / facing.abs().max(0.1)).clamp(0.6, 3.0);
        let light = strength * 0.2 * depth * (usual_step / step).clamp(0.3, 1.0);
        let corners = [source(light), end(a.pos, light), end(b.pos, light)];
        add_sheet(mesh, lens, corners, color);
        // The outline, so that the shape can be seen at the far end.
        let light = strength * 0.7;
        add_line(
            mesh,
            lens,
            [end(a.pos, light), end(b.pos, light)],
            3.0,
            color,
        );
    }
}

pub struct Space {
    pub(crate) open: bool,
    camera: Camera,
    /// Where the picture is in the window.
    shown: Rect,
    selected: Option<LaserId>,
    held: Option<Held>,
    /// Edit in progress. Becomes one undo step when mouse and keyboard let go.
    draft: Option<PlacedLaser>,
}

struct Held {
    laser: PlacedLaser,
    /// Mouse position when it took hold.
    from: Pos2,
}

impl Default for Space {
    fn default() -> Self {
        Self {
            open: false,
            camera: VIEWS[0].1,
            shown: Rect::NOTHING,
            selected: None,
            held: None,
            draft: None,
        }
    }
}

/// Where a laser goes that is dragged with the mouse: over the floor at its
/// height, or up and down.
fn dragged(lens: &Lens, held: &Held, to: Pos2, upwards: bool) -> Position {
    let start = V3::from(held.laser.position);
    let depth = (start - lens.eye).dot(lens.forward).max(1.0);
    let (from, to) = (lens.ray(held.from), lens.ray(to));
    // At the depth of the laser, for looks from the side.
    let beside = |ray: V3| ray * (depth / ray.dot(lens.forward));
    let shift = beside(to) - beside(from);
    let mut end = start;
    if upwards {
        end.y += shift.y / lens.up.y.max(0.2);
    } else {
        let height = start.y - lens.eye.y;
        // From this flat a look the floor is hardly to be seen, and the smallest
        // movement would send the laser far away.
        let meets =
            |ray: V3| (ray.y.abs() > 0.15 && height / ray.y > 0.0).then(|| ray * (height / ray.y));
        let shift = match (meets(from), meets(to)) {
            (Some(from), Some(to)) => to - from,
            _ => lens.right * shift.dot(lens.right),
        };
        end = end + v3(shift.x, 0.0, shift.z);
    }
    let round = |v: f32| (v * 10.0).round() / 10.0;
    let limit = PlacedLaser::MAX_DISTANCE_M;
    let place = |old: f32, new: f32| {
        if old == new {
            old
        } else {
            round(new).clamp(-limit, limit)
        }
    };
    Position {
        x: place(start.x, end.x),
        y: place(start.y, end.y.max(0.0)),
        z: place(start.z, end.z),
    }
}

impl App {
    /// All lasers in the order they are shown, with the edit in progress.
    fn lasers(&self) -> Vec<PlacedLaser> {
        let mut lasers = self.session.project().lasers.clone();
        if let Some(draft) = &self.space.draft
            && let Some(laser) = lasers.get_mut(&draft.id)
        {
            laser.clone_from(draft);
        }
        let mut lasers: Vec<_> = lasers.into_values().collect();
        lasers.sort_by_cached_key(|l| (l.name.to_lowercase(), l.id));
        lasers
    }

    pub(crate) fn commit_laser(&mut self) {
        self.space.held = None;
        if let Some(draft) = self.space.draft.take()
            && let Some(before) = self.session.project().lasers.get(&draft.id)
            && *before != draft
        {
            self.session.execute(Command::PutLaser(draft));
        }
    }

    pub(crate) fn space_tools(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.space.open, false, "Vorschau");
            ui.selectable_value(&mut self.space.open, true, "3D");
            if self.space.open {
                ui.separator();
                for (name, camera) in VIEWS {
                    let shown = self.space.camera == camera;
                    if ui.selectable_label(shown, name).clicked() {
                        self.space.camera = camera;
                    }
                }
            }
        });
    }

    pub(crate) fn space_view(&mut self, ui: &mut Ui) {
        let sense = Sense::click_and_drag();
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), sense);
        self.space.shown = rect;
        let lasers = self.lasers();
        // In show mode only the camera moves.
        let locked = self.session.show_mode();
        self.move_things(ui, &response, if locked { &[] } else { &lasers });
        let lasers = self.lasers();
        let lens = self.space.camera.lens(rect);

        let mut armed = true;
        let mut frames: BTreeMap<InterfaceId, Vec<LaserPoint>> = BTreeMap::new();
        {
            let mut control = self.session.control();
            let engine = &mut control.rig.engine;
            armed &= engine.is_armed();
            for id in lasers.iter().filter_map(|l| l.interface) {
                if engine.stats(id).is_some_and(|s| s.connected) {
                    frames
                        .entry(id)
                        .or_insert_with(|| engine.preview(id).to_vec());
                }
            }
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::BLACK);
        draw_floor(&painter, &lens);
        let strongest = lasers.iter().map(|l| l.power_w).fold(0.0, f32::max);
        let mut mesh = Mesh::default();
        for laser in &lasers {
            let points = laser.interface.and_then(|id| frames.get(&id));
            // The eye sees a tenth of the light as about a third as bright.
            let strength = (laser.power_w / strongest).sqrt();
            let strength = if armed { strength } else { strength * 0.45 };
            add_light(&mut mesh, &lens, laser, points.map_or(&[], |p| p), strength);
        }
        painter.add(Shape::mesh(mesh));
        for laser in &lasers {
            let selected = !locked && self.space.selected == Some(laser.id);
            draw_laser(&painter, &lens, laser, selected);
        }
        if !armed && !lasers.is_empty() {
            blackout_badge(&painter, rect);
        }
        let hint = if locked {
            "Ziehen: drehen · Rechtsklick und Ziehen: Ausschnitt · Mausrad: Zoom"
        } else {
            "Laser ziehen: verschieben · mit Umschalt: Höhe · sonst Ziehen: drehen · Rechtsklick und Ziehen: Ausschnitt · Mausrad: Zoom"
        };
        let font = FontId::proportional(11.0);
        let place = rect.left_bottom() + vec2(8.0, -6.0);
        painter.text(
            place,
            Align2::LEFT_BOTTOM,
            hint,
            font,
            Color32::from_gray(120),
        );
        if lasers.is_empty() {
            let area = Rect::from_center_size(rect.center(), vec2(320.0, 60.0));
            ui.place(area, |ui: &mut Ui| {
                ui.vertical_centered(|ui| {
                    ui.label("Hier steht noch kein Laser.");
                    let place = "Für jedes Interface einen aufstellen";
                    if !locked && ui.button(place).clicked() {
                        self.place_all();
                    }
                })
                .response
            });
        }
    }

    /// One laser for each interface, side by side.
    fn place_all(&mut self) {
        let interfaces = self.interfaces();
        let middle = (interfaces.len() as f32 - 1.0) / 2.0;
        let lasers = interfaces.into_iter().enumerate().map(|(i, (id, name))| {
            let mut laser = PlacedLaser::new(name, Some(id));
            laser.position.x = (i as f32 - middle) * 3.0;
            Command::PutLaser(laser)
        });
        let lasers = lasers.collect();
        self.session.execute(Command::Batch(lasers));
    }

    fn move_things(&mut self, ui: &Ui, response: &Response, lasers: &[PlacedLaser]) {
        let rect = response.rect;
        let lens = self.space.camera.lens(rect);
        let near = |p: Pos2| {
            let away = |l: &PlacedLaser| Some(lens.point(l.position.into())?.distance(p));
            let all = lasers.iter().filter_map(|l| Some((away(l)?, l)));
            let nearest = all.min_by(|a, b| a.0.total_cmp(&b.0));
            nearest.filter(|(away, _)| *away <= GRIP).map(|(_, l)| l)
        };
        if self.space.held.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if response.hover_pos().is_some_and(|p| near(p).is_some()) {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            self.space.selected = near(p).map(|l| l.id);
        }
        let shift = ui.input(|i| i.modifiers.shift);
        if response.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
            && let Some(laser) = near(from).cloned()
        {
            self.space.selected = Some(laser.id);
            self.space.held = Some(Held { laser, from });
        }
        let camera = &mut self.space.camera;
        if response.dragged_by(PointerButton::Primary) {
            if let Some(held) = &self.space.held {
                if let Some(to) = response.interact_pointer_pos() {
                    self.space.draft = Some(PlacedLaser {
                        position: dragged(&lens, held, to, shift),
                        ..held.laser.clone()
                    });
                }
            } else {
                let delta = response.drag_delta() * 0.3;
                camera.yaw = (camera.yaw - delta.x + 180.0).rem_euclid(360.0) - 180.0;
                camera.pitch = (camera.pitch + delta.y).clamp(-60.0, 89.0);
            }
        } else if response.dragged_by(PointerButton::Secondary) {
            let delta = response.drag_delta() * (camera.distance / lens.scale);
            let limit = PlacedLaser::MAX_DISTANCE_M;
            let to = camera.target + lens.right * -delta.x + lens.up * delta.y;
            let inside = |v: f32| v.clamp(-limit, limit);
            camera.target = v3(inside(to.x), to.y.clamp(0.0, limit), inside(to.z));
        }
        if response.hovered() {
            let input = |i: &egui::InputState| (i.smooth_scroll_delta().y, i.zoom_delta());
            let (scroll, zoom) = ui.input(input);
            let zoom = zoom * (scroll / 300.0).exp();
            camera.distance = (camera.distance / zoom).clamp(2.0, 200.0);
        }
    }

    /// Settings of the lasers, next to those of the interfaces.
    pub(crate) fn laser_settings(&mut self, ui: &mut Ui) {
        let interfaces = self.interfaces();
        let lasers = self.lasers();
        ui.horizontal(|ui| {
            ui.heading("Laser im Raum");
            if ui.button("+ Neuer Laser").clicked() {
                self.add_laser(&lasers, &interfaces);
            }
        });
        ui.horizontal_wrapped(|ui| {
            for laser in &lasers {
                let selected = self.space.selected == Some(laser.id);
                if ui.selectable_label(selected, &laser.name).clicked() {
                    self.space.selected = Some(laser.id);
                }
            }
        });
        let selected = lasers.iter().find(|l| Some(l.id) == self.space.selected);
        let Some(before) = selected else {
            if !lasers.is_empty() {
                ui.weak("Klick auf einen Laser zeigt seine Einstellungen.");
            }
            return;
        };
        let mut laser = before.clone();
        ui.push_id(laser.id, |ui| laser_form(ui, &mut laser, &interfaces));
        if laser != *before {
            self.space.draft = Some(laser.clone());
        }
        ui.horizontal(|ui| {
            if ui.button("Verdoppeln").clicked() {
                let mut copy = laser.clone();
                copy.id = LaserId::new();
                copy.name = free_name(&lasers);
                copy.position.x = (copy.position.x + 1.5).min(PlacedLaser::MAX_DISTANCE_M);
                self.put_laser(copy);
            }
            if ui.button("Laser entfernen").clicked() {
                self.space.draft = None;
                self.session.execute(Command::RemoveLaser(laser.id));
            }
        });
    }

    fn add_laser(&mut self, lasers: &[PlacedLaser], interfaces: &[(InterfaceId, String)]) {
        let taken = |id: InterfaceId| lasers.iter().any(|l| l.interface == Some(id));
        let ids = || interfaces.iter().map(|(id, _)| *id);
        let interface = ids().find(|id| !taken(*id)).or(ids().next());
        let mut laser = PlacedLaser::new(free_name(lasers), interface);
        // Right of all others, so that it does not hide in one of them.
        let right = lasers.iter().map(|l| l.position.x).reduce(f32::max);
        laser.position.x = right.map_or(0.0, |x| (x + 3.0).min(PlacedLaser::MAX_DISTANCE_M));
        self.put_laser(laser);
    }

    fn put_laser(&mut self, laser: PlacedLaser) {
        self.commit_laser();
        self.space.selected = Some(laser.id);
        self.session.execute(Command::PutLaser(laser));
    }
}

/// Letters, because the interfaces have numbers.
fn free_name(lasers: &[PlacedLaser]) -> String {
    let letters = ('A'..='Z').map(|c| format!("Laser {c}"));
    let mut names = letters.chain((27..).map(|n| format!("Laser {n}")));
    let taken = |name: &String| lasers.iter().any(|l| l.name == *name);
    let free = names.find(|name| !taken(name));
    free.expect("an unused number always exists")
}

fn laser_form(ui: &mut Ui, laser: &mut PlacedLaser, interfaces: &[(InterfaceId, String)]) {
    ui.horizontal(|ui| {
        let label = ui.label("Bezeichnung");
        ui.text_edit_singleline(&mut laser.name)
            .labelled_by(label.id);
    });
    let name = |id| interfaces.iter().find(|(i, _)| Some(*i) == id);
    let shown = name(laser.interface).map_or("Kein Interface", |(_, name)| name);
    ComboBox::from_label("Hängt an")
        .selected_text(shown)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut laser.interface, None, "Kein Interface");
            for (id, name) in interfaces {
                ui.selectable_value(&mut laser.interface, Some(*id), name);
            }
        });
    ui.horizontal(|ui| {
        let label = ui.label("Leistung");
        let range = PlacedLaser::MIN_POWER_W..=PlacedLaser::MAX_POWER_W;
        let watts = DragValue::new(&mut laser.power_w).range(range).speed(0.1);
        ui.add(watts.max_decimals(2).suffix(" W"))
            .labelled_by(label.id);
        for watts in [1.0, 5.0, 10.0, 20.0] {
            let button = Button::new(format!("{watts}")).small();
            if ui.add(button).clicked() {
                laser.power_w = watts;
            }
        }
    });
    let limit = PlacedLaser::MAX_DISTANCE_M;
    let place = &mut laser.position;
    // An assistant may have put it below the floor.
    let lowest = place.y.min(0.0);
    egui::Grid::new("place").show(ui, |ui| {
        for (name, value, lowest) in [
            ("Nach rechts", &mut place.x, -limit),
            ("Höhe", &mut place.y, lowest),
            ("Zum Publikum", &mut place.z, -limit),
        ] {
            let label = ui.label(name);
            let field = DragValue::new(value).range(lowest..=limit).speed(0.05);
            ui.add(field.max_decimals(2).suffix(" m"))
                .labelled_by(label.id);
            ui.end_row();
        }
    });
    let spread = PlacedLaser::MIN_SPREAD..=PlacedLaser::MAX_SPREAD;
    for (name, value, range) in [
        ("Links / rechts drehen", &mut laser.pan, -180.0..=180.0),
        ("Neigen", &mut laser.tilt, -90.0..=90.0),
        ("Kippen", &mut laser.roll, -180.0..=180.0),
        ("Ablenkwinkel", &mut laser.spread, spread),
    ] {
        ui.add(
            Slider::new(value, range)
                .step_by(1.0)
                .suffix("°")
                .text(name),
        );
    }
    ui.weak("Aus Sicht des Publikums. Das ändert nur die 3D-Ansicht, nicht die Ausgabe.");
}

fn draw_floor(painter: &Painter, lens: &Lens) {
    const HALF: i32 = 20;
    let edge = HALF as f32;
    let line = |a, b, color| {
        if let Some(ends) = lens.line(a, b) {
            painter.line_segment(ends, Stroke::new(1.0, color));
        }
    };
    for i in (-HALF..=HALF).step_by(2) {
        let at = i as f32;
        // The front edge of the stage and its middle stand out.
        let color = Color32::from_gray(if i == 0 { 75 } else { 32 });
        line(v3(at, 0.0, -edge), v3(at, 0.0, edge), color);
        line(v3(-edge, 0.0, at), v3(edge, 0.0, at), color);
    }
    if let Some(at) = lens.point(v3(0.0, 0.0, edge)) {
        let font = FontId::proportional(12.0);
        painter.text(
            at,
            Align2::CENTER_CENTER,
            "Publikum",
            font,
            Color32::from_gray(120),
        );
    }
}

fn draw_laser(painter: &Painter, lens: &Lens, laser: &PlacedLaser, selected: bool) {
    let at = V3::from(laser.position);
    let Some(middle) = lens.point(at) else { return };
    let color = match (selected, laser.interface) {
        (true, _) => SELECTED,
        (false, Some(_)) => Color32::from_gray(190),
        (false, None) => Color32::from_gray(100),
    };
    // Shows where above the floor it is.
    let foot = v3(at.x, 0.0, at.z);
    let faint = Stroke::new(1.0, color.gamma_multiply(0.4));
    let cross = [v3(0.3, 0.0, 0.0), v3(0.0, 0.0, 0.3)];
    let stand = [
        (foot, at),
        (foot - cross[0], foot + cross[0]),
        (foot - cross[1], foot + cross[1]),
    ];
    for (a, b) in stand {
        if let Some(ends) = lens.line(a, b) {
            painter.line_segment(ends, faint);
        }
    }
    // A box that is turned with the laser, its front where the light comes out.
    let forward = direction(laser, Point::new(0.0, 0.0));
    let ahead = PlacedLaser {
        spread: 90.0,
        ..laser.clone()
    };
    let up = direction(&ahead, Point::new(0.0, 1.0)) - direction(&ahead, Point::new(0.0, -1.0));
    let side = direction(&ahead, Point::new(1.0, 0.0)) - direction(&ahead, Point::new(-1.0, 0.0));
    let (up, side) = (up.normalized() * 0.18, side.normalized() * 0.25);
    let corner = |i: usize| {
        let sign = |bit: usize| if i & bit == 0 { -1.0 } else { 1.0 };
        let front = if i & 4 == 0 {
            forward * -0.7
        } else {
            v3(0.0, 0.0, 0.0)
        };
        at + side * sign(1) + up * sign(2) + front
    };
    for (a, b) in (0..8).flat_map(|i| [1, 2, 4].map(|bit| (i, i | bit))) {
        if a != b
            && let Some(ends) = lens.line(corner(a), corner(b))
        {
            painter.line_segment(ends, Stroke::new(1.5, color));
        }
    }
    painter.circle_filled(middle, if selected { 4.0 } else { 3.0 }, color);
    let text = format!(
        "{} · {} W",
        laser.name,
        (laser.power_w * 100.0).round() / 100.0
    );
    let font = FontId::proportional(12.0);
    painter.text(
        middle + Vec2::new(0.0, 18.0),
        Align2::CENTER_TOP,
        text,
        font,
        color,
    );
}

#[cfg(test)]
mod tests {
    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::ui::tests::{click, harness};

    fn close(a: V3, b: V3) -> bool {
        let d = a - b;
        d.dot(d).sqrt() < 1e-3
    }

    #[test]
    fn beams_go_where_the_laser_points() {
        let mut laser = PlacedLaser::new("x", None);
        (laser.tilt, laser.spread) = (0.0, 90.0);
        let to = |l: &PlacedLaser, x, y| direction(l, Point::new(x, y));
        let half = 0.5f32.sqrt();
        assert!(close(to(&laser, 0.0, 0.0), v3(0.0, 0.0, 1.0)));
        // Its right is the left of the audience it points at.
        assert!(close(to(&laser, 1.0, 0.0), v3(-half, 0.0, half)));
        assert!(close(to(&laser, 0.0, 1.0), v3(0.0, half, half)));
        laser.pan = 90.0;
        assert!(close(to(&laser, 0.0, 0.0), v3(1.0, 0.0, 0.0)));
        (laser.pan, laser.tilt) = (0.0, 90.0);
        assert!(close(to(&laser, 0.0, 0.0), v3(0.0, 1.0, 0.0)));
        (laser.tilt, laser.roll) = (0.0, 90.0);
        assert!(close(to(&laser, 1.0, 0.0), v3(0.0, -half, half)));
    }

    #[test]
    fn beams_end_on_the_floor() {
        let down = v3(0.0, -0.5, 0.75f32.sqrt());
        assert!((reach(v3(0.0, 2.0, 0.0), down) - 4.0).abs() < 1e-4);
        assert_eq!(reach(v3(0.0, 2.0, 0.0), v3(0.0, 0.0, 1.0)), REACH_M);
    }

    #[test]
    fn beams_past_the_eye_are_cut_off() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(500.0));
        for (_, camera) in VIEWS {
            let lens = camera.lens(rect);
            let mut mesh = Mesh::default();
            for i in 0..360 {
                let angle = (i as f32).to_radians();
                let end = |a: f32| lens.see(v3(a.sin() * 60.0, 3.0, a.cos() * 60.0), 0.2);
                let corners = [
                    lens.see(v3(0.0, 2.0, 0.0), 1.0),
                    end(angle),
                    end(angle + 0.02),
                ];
                add_sheet(&mut mesh, &lens, corners, Color32::WHITE);
                add_line(
                    &mut mesh,
                    &lens,
                    [corners[0], corners[1]],
                    2.0,
                    Color32::WHITE,
                );
            }
            assert!(mesh.is_valid() && !mesh.is_empty());
            assert!(mesh.vertices.iter().all(|v| v.pos.is_finite()));
        }
    }

    fn lasers(h: &Harness<'_, App>) -> Vec<PlacedLaser> {
        h.state().lasers()
    }

    #[test]
    fn lasers_are_placed_moved_and_hung_on_another_interface() {
        let mut h = harness();
        click(&mut h, "+ Neues Interface");
        click(&mut h, "3D");
        click(&mut h, "Für jedes Interface einen aufstellen");
        let ids: Vec<_> = h.state().interfaces().iter().map(|(id, _)| *id).collect();
        let hang_on =
            |h: &Harness<'_, App>| -> Vec<_> { lasers(h).iter().map(|l| l.interface).collect() };
        assert_eq!(hang_on(&h), [Some(ids[0]), Some(ids[1])]);

        // From above, moving with the mouse is moving over the floor.
        click(&mut h, "Oben");
        let before = lasers(&h);
        let rect = h.state().space.shown;
        let lens = h.state().space.camera.lens(rect);
        let from = lens.point(before[0].position.into()).unwrap();
        let to = lens.point(v3(-5.0, 2.0, 4.0)).unwrap();
        h.drag_at(from);
        h.step();
        for i in 1..=5 {
            h.hover_at(from + (to - from) * (i as f32 / 5.0));
            h.step();
        }
        assert_eq!(h.state().session.project().lasers[&before[0].id], before[0]);
        h.drop_at(to);
        h.run_steps(3);
        let after = &h.state().session.project().lasers[&before[0].id];
        let expected = Position {
            x: -5.0,
            y: 2.0,
            z: 4.0,
        };
        assert!(close(after.position.into(), expected.into()), "{after:?}");
        click(&mut h, "Rückgängig");
        assert_eq!(lasers(&h), before, "one undo step");

        click(&mut h, "+ Neuer Laser");
        let placed = lasers(&h);
        assert_eq!(placed[2].name, "Laser A");
        h.get_by_label("20").click();
        h.run_steps(3);
        assert_eq!(lasers(&h)[2].power_w, 20.0);
        click(&mut h, "Verdoppeln");
        assert_eq!(lasers(&h)[3].power_w, 20.0);
        click(&mut h, "Laser entfernen");
        assert_eq!(lasers(&h).len(), 3);
        assert_eq!(h.state().session.error, None);
    }

    /// `OPENLASER_SCREENSHOT=out/3d.png cargo test -p app-ui -- --ignored space`
    #[test]
    #[ignore = "needs a graphics driver"]
    fn picture() {
        let path = std::env::var("OPENLASER_SCREENSHOT").expect("OPENLASER_SCREENSHOT is set");
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(crate::session::Session::open(&dir.path().join("l.sqlite")));
        let mut h = Harness::builder()
            .with_size(Vec2::new(1440.0, 900.0))
            .wgpu()
            .build_ui_state(|ui, app: &mut App| app.show(ui), app);
        click(&mut h, "+ Neues Interface");
        click(&mut h, "+ Neues Interface");
        click(&mut h, "3D");
        click(&mut h, "Für jedes Interface einen aufstellen");
        let shapes = &h.state().session.project().shapes;
        let shape = |name| shapes.values().find(|s| s.name == name).unwrap().clone();
        let shown = ["Tunnel", "Fächer", "Welle"].map(shape);
        let placed = lasers(&h);
        for (i, (mut laser, shape)) in placed.into_iter().zip(shown).enumerate() {
            laser.position.x *= 2.0;
            laser.power_w = [3.0, 20.0, 8.0][i];
            laser.pan = [20.0, 0.0, -20.0][i];
            let targets = core_model::Targets::Only(laser.interface.into_iter().collect());
            let live = |control: &mut crate::stage::Control| {
                let engine = &mut control.rig.engine;
                engine.live_on(i, shape, Default::default(), &targets)
            };
            live(&mut h.state().session.control()).unwrap();
            h.state_mut().put_laser(laser);
        }
        click(&mut h, "Scharf schalten");
        for name in ["Schräg", "Publikum", "Oben"] {
            click(&mut h, name);
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(16));
                h.step();
            }
            let path = path.replace(".png", &format!("-{name}.png"));
            h.render().unwrap().save(path).unwrap();
        }
    }
}
