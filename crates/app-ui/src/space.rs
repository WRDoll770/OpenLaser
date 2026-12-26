//! The venue in 3D: where the lasers stand, what they hang on, and their beams in
//! the air. Shows the same frames as the flat previews and never sends anything.

pub(crate) mod room_zones;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Add, Mul, RangeInclusive, Sub};

use core_model::{
    Command, InterfaceId, LaserId, PlacedLaser, Point, Position, RoomZone, ScannerProfile,
};
use eframe::egui::epaint::{Mesh, Vertex, WHITE_UV};
use eframe::egui::{
    self, Align2, Button, Color32, ComboBox, CursorIcon, DragValue, FontId, Key, Modifiers,
    Painter, PointerButton, Pos2, Rect, Response, Sense, Shape, Slider, Stroke, StrokeKind, Ui,
    Vec2, vec2,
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
pub(crate) struct V3 {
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

/// Looks at `target` from a distance, like a camera on a string. Where the floor
/// stops it, it stays there and looks further up, past the target into the sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Camera {
    target: V3,
    distance: f32,
    /// Degrees to the right of the audience's middle.
    yaw: f32,
    /// Degrees from above, negative when looking up.
    pitch: f32,
}

pub(crate) const VIEWS: [(&str, Camera); 5] = [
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
    // Standing in the audience.
    (
        "Himmel",
        Camera {
            target: v3(0.0, 10.0, 2.0),
            distance: 10.8,
            yaw: 0.0,
            pitch: -50.0,
        },
    ),
];

/// Not quite straight up and down, where turning would only spin the picture.
const PITCH: std::ops::RangeInclusive<f32> = -89.0..=89.0;

/// The camera, ready for one picture.
pub(crate) struct Lens {
    eye: V3,
    right: V3,
    up: V3,
    forward: V3,
    middle: Pos2,
    /// Points on the screen for a metre at a distance of one metre.
    scale: f32,
}

impl Camera {
    pub(crate) fn lens(&self, rect: Rect) -> Lens {
        let yaw = self.yaw.to_radians();
        let back = |pitch: f32| {
            v3(
                yaw.sin() * pitch.cos(),
                pitch.sin(),
                yaw.cos() * pitch.cos(),
            )
        };
        // The eye is never below the floor, but may look up from there.
        let lowest = ((0.3 - self.target.y) / self.distance)
            .clamp(-1.0, 1.0)
            .asin();
        let pitch = self.pitch.to_radians();
        Lens {
            eye: self.target + back(pitch.max(lowest)) * self.distance,
            right: v3(yaw.cos(), 0.0, -yaw.sin()),
            up: v3(
                -yaw.sin() * pitch.sin(),
                pitch.cos(),
                -yaw.cos() * pitch.sin(),
            ),
            forward: back(pitch) * -1.0,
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
    /// From one place to another, which must not be the same. `opening` is the
    /// angle from the lower to the upper edge in degrees.
    pub(crate) fn looking(eye: V3, target: V3, opening: f32, rect: Rect) -> Self {
        let forward = (target - eye).normalized();
        // Level, unless it looks straight up or down.
        let level = v3(-forward.z, 0.0, forward.x);
        let right = if level.dot(level) > 1e-8 {
            level.normalized()
        } else {
            v3(1.0, 0.0, 0.0)
        };
        Self {
            eye,
            right,
            up: right.cross(forward),
            forward,
            middle: rect.center(),
            scale: rect.height() / 2.0 / (opening / 2.0).to_radians().tan(),
        }
    }

    fn see(&self, p: V3, light: f32) -> Corner {
        let d = p - self.eye;
        let at = v3(d.dot(self.right), d.dot(self.up), d.dot(self.forward));
        Corner { at, light }
    }

    fn flat(&self, at: V3) -> Pos2 {
        self.middle + vec2(at.x, -at.y) * (self.scale / at.z)
    }

    pub(crate) fn point(&self, p: V3) -> Option<Pos2> {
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

/// Where a laser sends the light for a point of the picture.
fn direction(laser: &PlacedLaser, p: Point) -> V3 {
    let [x, y, z] = laser.direction(p);
    v3(x, y, z).normalized()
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

/// Everything that is to be seen.
pub(crate) struct Venue<'a> {
    pub lasers: &'a [PlacedLaser],
    /// What the interfaces show.
    pub frames: &'a BTreeMap<InterfaceId, Vec<LaserPoint>>,
    /// Clearly weaker than real light.
    pub dimmed: bool,
    /// Names of the lasers and where the audience is.
    pub labels: bool,
    /// Those that are to be seen. The others count nevertheless.
    pub zones: &'a [RoomZone],
}

impl Venue<'_> {
    pub fn draw_floor(&self, painter: &Painter, lens: &Lens) {
        draw_floor(painter, lens, self.labels);
    }

    pub fn draw_light(&self, painter: &Painter, lens: &Lens) {
        let strongest = self.lasers.iter().map(|l| l.power_w).fold(0.0, f32::max);
        let mut mesh = Mesh::default();
        for laser in self.lasers {
            let points = laser.interface.and_then(|id| self.frames.get(&id));
            // The eye sees a tenth of the light as about a third as bright.
            let strength = (laser.power_w / strongest).sqrt();
            let strength = if self.dimmed {
                strength * 0.45
            } else {
                strength
            };
            add_light(&mut mesh, lens, laser, points.map_or(&[], |p| p), strength);
        }
        painter.add(Shape::mesh(mesh));
    }

    pub fn draw_housings(
        &self,
        painter: &Painter,
        lens: &Lens,
        selected: impl Fn(LaserId) -> bool,
    ) {
        for laser in self.lasers {
            draw_laser(painter, lens, laser, selected(laser.id));
            if self.labels {
                draw_name(painter, lens, laser, selected(laser.id));
            }
        }
    }
}

pub struct Space {
    pub(crate) open: bool,
    /// Whether anything is written in the picture.
    pub(crate) labels: bool,
    pub(crate) zones: room_zones::ZoneView,
    camera: Camera,
    /// Where the picture is in the window.
    shown: Rect,
    pub(crate) selected: BTreeSet<LaserId>,
    held: Option<Held>,
    /// Where a frame around several lasers begins that is being drawn.
    frame_from: Option<Pos2>,
    /// Edits in progress. Become one undo step when mouse and keyboard let go.
    drafts: BTreeMap<LaserId, PlacedLaser>,
}

struct Held {
    /// The one under the mouse.
    laser: PlacedLaser,
    /// All that move along, as they were before. The one under the mouse, too.
    group: Vec<PlacedLaser>,
    /// Mouse position when it took hold.
    from: Pos2,
}

impl Default for Space {
    fn default() -> Self {
        Self {
            open: false,
            labels: true,
            zones: Default::default(),
            camera: VIEWS[0].1,
            shown: Rect::NOTHING,
            selected: BTreeSet::new(),
            held: None,
            frame_from: None,
            drafts: BTreeMap::new(),
        }
    }
}

impl Space {
    /// With `more` the others stay selected, and a second time takes it out again.
    fn select(&mut self, laser: Option<LaserId>, more: bool) {
        if !more {
            self.selected.clear();
        }
        if let Some(id) = laser
            && !self.selected.remove(&id)
        {
            self.selected.insert(id);
        }
    }

    fn selected_of(&self, lasers: &[PlacedLaser]) -> Vec<PlacedLaser> {
        let selected = |l: &&PlacedLaser| self.selected.contains(&l.id);
        lasers.iter().filter(selected).cloned().collect()
    }
}

/// Whether a click adds to the selection instead of replacing it.
fn selects_more(ui: &Ui) -> bool {
    ui.input(|i| i.modifiers.shift || i.modifiers.command)
}

/// Where something goes that is dragged with the mouse: over the floor at its
/// height, or up and down.
fn dragged(lens: &Lens, start: Position, from: Pos2, to: Pos2, upwards: bool) -> Position {
    let start = V3::from(start);
    let depth = (start - lens.eye).dot(lens.forward).max(1.0);
    let (from, to) = (lens.ray(from), lens.ray(to));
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

impl Held {
    /// The group after the one under the mouse has gone to `to`. All go the same
    /// way, and only as far as the last of them can go.
    fn moved(&self, to: Position) -> Vec<PlacedLaser> {
        let from = self.laser.position;
        let limit = PlacedLaser::MAX_DISTANCE_M;
        let mut group = self.group.clone();
        type Axis = fn(&mut Position) -> &mut f32;
        let axes: [(Axis, f32, f32); 3] = [
            (|p| &mut p.x, to.x - from.x, -limit),
            (|p| &mut p.y, to.y - from.y, 0.0),
            (|p| &mut p.z, to.z - from.z, -limit),
        ];
        for (axis, by, lowest) in axes {
            shift(&mut group, |l| axis(&mut l.position), by, lowest..=limit);
        }
        group
    }
}

/// Changes a value of all lasers by the same amount, so that they keep their
/// differences. Stops where the first of them reaches the end of the range.
fn shift(
    lasers: &mut [PlacedLaser],
    value: impl Fn(&mut PlacedLaser) -> &mut f32,
    by: f32,
    range: RangeInclusive<f32>,
) {
    if by == 0.0 {
        return;
    }
    let (least, most) = extent(lasers, &value);
    // One of them may be outside already, then it only gets no further away.
    let down = (range.start() - least).min(0.0);
    let up = (range.end() - most).max(0.0);
    let by = by.clamp(down, up);
    for laser in lasers {
        let value = value(laser);
        // Without the noise of adding.
        *value = ((*value + by) * 1000.0).round() / 1000.0;
    }
}

/// The smallest and the largest value.
fn extent(lasers: &mut [PlacedLaser], value: impl Fn(&mut PlacedLaser) -> &mut f32) -> (f32, f32) {
    let ends = (f32::INFINITY, f32::NEG_INFINITY);
    let values = lasers.iter_mut().map(|l| *value(l));
    values.fold(ends, |(least, most), v| (least.min(v), most.max(v)))
}

impl App {
    /// All lasers in the order they are shown, with the edit in progress.
    fn lasers(&self) -> Vec<PlacedLaser> {
        let mut lasers = self.session.project().lasers.clone();
        for (id, draft) in &self.space.drafts {
            if let Some(laser) = lasers.get_mut(id) {
                laser.clone_from(draft);
            }
        }
        let mut lasers: Vec<_> = lasers.into_values().collect();
        lasers.sort_by_cached_key(|l| (l.name.to_lowercase(), l.id));
        lasers
    }

    pub(crate) fn commit_laser(&mut self) {
        self.space.held = None;
        let drafts = std::mem::take(&mut self.space.drafts);
        let before = &self.session.project().lasers;
        let changed = |l: &PlacedLaser| before.get(&l.id).is_some_and(|before| before != l);
        let changed: Vec<_> = drafts.into_values().filter(changed).collect();
        self.put_lasers(changed);
    }

    /// As a single undo step.
    fn put_lasers(&mut self, lasers: Vec<PlacedLaser>) {
        if !lasers.is_empty() {
            let commands = lasers.into_iter().map(Command::PutLaser).collect();
            self.session.execute(Command::Batch(commands));
        }
    }

    fn edit_lasers(&mut self, lasers: Vec<PlacedLaser>) {
        let drafts = lasers.into_iter().map(|l| (l.id, l));
        self.space.drafts.extend(drafts);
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
                ui.separator();
                ui.toggle_value(&mut self.space.labels, "Beschriftungen")
                    .on_hover_text("Namen der Laser und Hinweise im Bild zeigen");
                self.zones_switch(ui);
            } else if !self.draws_zones() {
                ui.separator();
                self.zones_switch(ui);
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
        let zones = self.shown_zones();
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
        let venue = Venue {
            lasers: &lasers,
            frames: &frames,
            dimmed: !armed,
            labels: self.space.labels,
            zones: &zones,
        };
        venue.draw_floor(&painter, &lens);
        venue.draw_zones(&painter, &lens, |id| {
            !locked && self.space.zones.is_selected(id)
        });
        venue.draw_light(&painter, &lens);
        venue.draw_housings(&painter, &lens, |id| {
            !locked && self.space.selected.contains(&id)
        });
        if let (Some(from), Some(to)) = (self.space.frame_from, response.interact_pointer_pos()) {
            let frame = Rect::from_two_pos(from, to);
            painter.rect_filled(frame, 0.0, SELECTED.gamma_multiply(0.15));
            let line = Stroke::new(1.0, SELECTED);
            painter.rect_stroke(frame, 0.0, line, StrokeKind::Inside);
        }
        if !armed && !lasers.is_empty() {
            blackout_badge(&painter, rect);
        }
        if self.space.labels {
            let hint = if locked {
                "Ziehen: drehen, nach oben bis in den Himmel · Rechtsklick und Ziehen: Ausschnitt · Mausrad: Zoom"
            } else {
                "Laser ziehen: verschieben · mit Umschalt: Höhe · Umschalt und Klick, oder daneben ziehen: mehrere auswählen\nSonst Ziehen: drehen, nach oben bis in den Himmel · Rechtsklick und Ziehen: Ausschnitt · Mausrad: Zoom"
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
        }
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
        if self.move_zones(ui, response, &lens, lasers) {
            return;
        }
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
            let more = selects_more(ui);
            self.space.select(near(p).map(|l| l.id), more);
        }
        let all = !lasers.is_empty()
            && !ui.ctx().text_edit_focused()
            && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A));
        if all {
            self.space.selected = lasers.iter().map(|l| l.id).collect();
        }
        let shift = ui.input(|i| i.modifiers.shift);
        if response.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
        {
            if let Some(laser) = near(from).cloned() {
                if !self.space.selected.contains(&laser.id) {
                    self.space.select(Some(laser.id), shift);
                }
                let group = self.space.selected_of(lasers);
                self.space.held = Some(Held { laser, group, from });
            } else if shift && !lasers.is_empty() {
                self.space.frame_from = Some(from);
            }
        }
        if response.drag_stopped()
            && let Some(from) = self.space.frame_from.take()
            && let Some(to) = response.interact_pointer_pos()
        {
            let frame = Rect::from_two_pos(from, to);
            let inside = |l: &&PlacedLaser| {
                let at = lens.point(l.position.into());
                at.is_some_and(|at| frame.contains(at))
            };
            let inside = lasers.iter().filter(inside).map(|l| l.id);
            self.space.selected.extend(inside);
        }
        if response.dragged_by(PointerButton::Primary) {
            if let Some(held) = &self.space.held {
                if let Some(to) = response.interact_pointer_pos() {
                    let moved =
                        held.moved(dragged(&lens, held.laser.position, held.from, to, shift));
                    self.edit_lasers(moved);
                }
            } else if self.space.frame_from.is_none() {
                let camera = &mut self.space.camera;
                let delta = response.drag_delta() * 0.3;
                camera.yaw = (camera.yaw - delta.x + 180.0).rem_euclid(360.0) - 180.0;
                camera.pitch = (camera.pitch + delta.y).clamp(*PITCH.start(), *PITCH.end());
            }
        } else if response.dragged_by(PointerButton::Secondary) {
            let camera = &mut self.space.camera;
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
            let camera = &mut self.space.camera;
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
                let selected = self.space.selected.contains(&laser.id);
                if ui.selectable_label(selected, &laser.name).clicked() {
                    let more = selects_more(ui);
                    self.space.select(Some(laser.id), more);
                }
            }
        });
        let mut selected = self.space.selected_of(&lasers);
        if lasers.len() > 1 && selected.len() < lasers.len() {
            let hint = "Einzelne kommen mit Umschalt und Klick dazu";
            let button = ui.button("Alle auswählen").on_hover_text(hint);
            if button.clicked() {
                self.space.selected = lasers.iter().map(|l| l.id).collect();
            }
        }
        if selected.is_empty() {
            if !lasers.is_empty() {
                ui.weak("Klick auf einen Laser zeigt seine Einstellungen.");
            }
            return;
        }
        let before = selected.clone();
        let ids: Vec<_> = selected.iter().map(|l| l.id).collect();
        ui.push_id(&ids, |ui| laser_form(ui, &mut selected, &interfaces));
        if selected != before {
            self.edit_lasers(selected.clone());
        }
        ui.horizontal(|ui| {
            if ui.button("Verdoppeln").clicked() {
                self.double(&lasers, selected);
            }
            let remove = match ids.len() {
                1 => "Laser entfernen".to_owned(),
                n => format!("{n} Laser entfernen"),
            };
            if ui.button(remove).clicked() {
                self.space.drafts.clear();
                let commands = ids.iter().map(|id| Command::RemoveLaser(*id)).collect();
                self.session.execute(Command::Batch(commands));
            }
        });
    }

    /// Puts copies to the right of the originals and selects them instead.
    fn double(&mut self, lasers: &[PlacedLaser], mut copies: Vec<PlacedLaser>) {
        self.commit_laser();
        let mut all = lasers.to_vec();
        for copy in &mut copies {
            copy.id = LaserId::new();
            copy.name = free_name(&all);
            all.push(copy.clone());
        }
        let (left, right) = extent(&mut copies, |l| &mut l.position.x);
        let limit = PlacedLaser::MAX_DISTANCE_M;
        let by = right - left + 1.5;
        shift(&mut copies, |l| &mut l.position.x, by, -limit..=limit);
        self.space.selected = copies.iter().map(|l| l.id).collect();
        self.put_lasers(copies);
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
        self.space.select(Some(laser.id), false);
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

/// Settings of all selected lasers at once.
fn laser_form(ui: &mut Ui, lasers: &mut [PlacedLaser], interfaces: &[(InterfaceId, String)]) {
    if let [laser] = lasers {
        ui.horizontal(|ui| {
            let label = ui.label("Bezeichnung");
            ui.text_edit_singleline(&mut laser.name)
                .labelled_by(label.id);
        });
    } else {
        ui.strong(format!("{} Laser ausgewählt", lasers.len()));
        ui.weak(
            "Angezeigt wird die Mitte. Beim Ändern behalten die Laser ihre Abstände \
             und Unterschiede, „=“ macht den Wert bei allen gleich.",
        );
    }
    let name = |id| {
        let known = interfaces.iter().find(|(i, _)| Some(*i) == id);
        known.map_or("Kein Interface", |(_, name)| name)
    };
    let first = lasers[0].interface;
    let same = lasers.iter().all(|l| l.interface == first);
    let mut chosen = same.then_some(first);
    ComboBox::from_label("Hängt an")
        .selected_text(chosen.map_or("Verschieden", name))
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut chosen, Some(None), "Kein Interface");
            for (id, name) in interfaces {
                ui.selectable_value(&mut chosen, Some(Some(*id)), name);
            }
        });
    if let Some(chosen) = chosen {
        for laser in &mut *lasers {
            laser.interface = chosen;
        }
    }
    ui.horizontal(|ui| {
        let label = ui.label("Leistung");
        let range = PlacedLaser::MIN_POWER_W..=PlacedLaser::MAX_POWER_W;
        for_all(
            ui,
            lasers,
            |l| &mut l.power_w,
            range,
            100.0,
            |ui, watts, range| {
                let field = DragValue::new(watts).range(range).speed(0.1);
                ui.add(field.max_decimals(2).suffix(" W"))
                    .labelled_by(label.id);
            },
        );
        for watts in [1.0, 5.0, 10.0, 20.0] {
            let button = Button::new(format!("{watts}")).small();
            if ui.add(button).clicked() {
                for laser in &mut *lasers {
                    laser.power_w = watts;
                }
            }
        }
    });
    let limit = PlacedLaser::MAX_DISTANCE_M;
    type Value = fn(&mut PlacedLaser) -> &mut f32;
    let places: [(&str, Value, f32); 3] = [
        ("Nach rechts", |l| &mut l.position.x, -limit),
        ("Höhe", |l| &mut l.position.y, 0.0),
        ("Zum Publikum", |l| &mut l.position.z, -limit),
    ];
    egui::Grid::new("place").show(ui, |ui| {
        for (name, value, lowest) in places {
            let label = ui.label(name);
            ui.horizontal(|ui| {
                for_all(
                    ui,
                    lasers,
                    value,
                    lowest..=limit,
                    100.0,
                    |ui, value, range| {
                        let field = DragValue::new(value).range(range).speed(0.05);
                        ui.add(field.max_decimals(2).suffix(" m"))
                            .labelled_by(label.id);
                    },
                );
            });
            ui.end_row();
        }
    });
    let spread = PlacedLaser::MIN_SPREAD..=PlacedLaser::MAX_SPREAD;
    let angles: [(&str, Value, _); 4] = [
        ("Links / rechts drehen", |l| &mut l.pan, -180.0..=180.0),
        ("Neigen", |l| &mut l.tilt, -90.0..=90.0),
        ("Kippen", |l| &mut l.roll, -180.0..=180.0),
        ("Ablenkwinkel", |l| &mut l.spread, spread),
    ];
    for (name, value, range) in angles {
        ui.horizontal(|ui| {
            for_all(ui, lasers, value, range, 10.0, |ui, value, range| {
                let slider = Slider::new(value, range).max_decimals(1);
                ui.add(slider.suffix("°").text(name));
            });
        });
    }
    ui.weak(
        "Aus Sicht des Publikums. Gibt es Sperrzonen im Raum, bestimmen Platz und Winkel \
         auch, wo der Laser dunkel bleibt.",
    );
}

/// A control for one value of all lasers. It shows the middle between the
/// smallest and the largest, in steps of one `per_unit`th, and changes all by the
/// same amount.
fn for_all(
    ui: &mut Ui,
    lasers: &mut [PlacedLaser],
    value: impl Fn(&mut PlacedLaser) -> &mut f32,
    range: RangeInclusive<f32>,
    per_unit: f32,
    control: impl FnOnce(&mut Ui, &mut f32, RangeInclusive<f32>),
) {
    let (least, most) = extent(lasers, &value);
    let middle = (least + most) / 2.0;
    let shown = (middle * per_unit).round() / per_unit;
    // The outermost must stay in the range, too. What is shown always is in it:
    // otherwise the control would change it by itself.
    let from = (range.start() + (middle - least)).min(shown);
    let to = (range.end() - (most - middle)).max(shown);
    let mut wanted = shown;
    control(ui, &mut wanted, from..=to);
    if wanted != shown {
        shift(lasers, &value, wanted - shown, range);
    }
    if least != most {
        let button = Button::new("=").small();
        let hint = "Bei allen ausgewählten Lasern gleich";
        if ui.add(button).on_hover_text(hint).clicked() {
            for laser in lasers {
                *value(laser) = shown;
            }
        }
    }
}

fn draw_floor(painter: &Painter, lens: &Lens, labels: bool) {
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
    if labels && let Some(at) = lens.point(v3(0.0, 0.0, edge)) {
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

fn housing_color(laser: &PlacedLaser, selected: bool) -> Color32 {
    match (selected, laser.interface) {
        (true, _) => SELECTED,
        (false, Some(_)) => Color32::from_gray(190),
        (false, None) => Color32::from_gray(100),
    }
}

fn draw_laser(painter: &Painter, lens: &Lens, laser: &PlacedLaser, selected: bool) {
    let at = V3::from(laser.position);
    let Some(middle) = lens.point(at) else { return };
    let color = housing_color(laser, selected);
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
}

fn draw_name(painter: &Painter, lens: &Lens, laser: &PlacedLaser, selected: bool) {
    let Some(middle) = lens.point(laser.position.into()) else {
        return;
    };
    let color = housing_color(laser, selected);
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
pub(crate) mod tests {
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
    fn free_camera_sees_the_same_as_the_usual_one() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0));
        let opening = 2.0 * (LENS / 2.0).atan().to_degrees();
        for (name, camera) in VIEWS {
            let usual = camera.lens(rect);
            let free = Lens::looking(usual.eye, camera.target, opening, rect);
            for p in [v3(0.0, 3.0, 1.0), v3(-4.0, 6.0, 2.0), v3(3.0, 1.0, -2.0)] {
                let (a, b) = (usual.point(p).unwrap(), free.point(p).unwrap());
                assert!(a.distance(b) < 0.5, "{name}: {a} {b}");
            }
        }
        let down = Lens::looking(v3(0.0, 9.0, 0.0), v3(0.0, 0.0, 0.0), 50.0, rect);
        let ahead = down.point(v3(1.0, 0.0, 1.0)).unwrap() - rect.center();
        assert!(ahead.x > 0.0 && ahead.y > 0.0, "the audience is below");
    }

    #[test]
    fn camera_looks_up_from_the_floor() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 500.0));
        for (name, mut camera) in VIEWS {
            camera.pitch = *PITCH.end();
            let mut before = camera.lens(rect);
            while camera.pitch > *PITCH.start() {
                camera.pitch -= 1.0;
                let lens = camera.lens(rect);
                assert!(lens.eye.y > 0.29, "{name}: {} m", lens.eye.y);
                assert!(lens.forward.y > before.forward.y, "{name} looks up");
                let way = lens.eye - before.eye;
                let jump = way.dot(way).sqrt();
                assert!(jump < camera.distance * 0.02, "{name}: {jump} m");
                before = lens;
            }
            let above = before.point(before.eye + v3(0.0, 20.0, 0.0)).unwrap();
            assert!(above.distance(rect.center()) < 20.0, "{name}: {above}");
        }
    }

    #[test]
    fn aimed_lasers_hit_the_place() {
        let mut laser = PlacedLaser::new("x", None);
        laser.position = Position {
            x: -3.0,
            y: 5.0,
            z: 1.0,
        };
        for (x, y, z) in [(4.0, 0.0, 12.0), (-9.0, 8.0, -6.0), (-3.0, 0.0, 1.0)] {
            laser.aim_at(Position { x, y, z }).unwrap();
            laser.validate().unwrap();
            let to = (v3(x, y, z) - laser.position.into()).normalized();
            assert!(close(direction(&laser, Point::new(0.0, 0.0)), to));
        }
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

    #[test]
    fn writing_in_the_picture_can_be_hidden() {
        let mut h = harness();
        click(&mut h, "3D");
        click(&mut h, "Für jedes Interface einen aufstellen");
        let written = |h: &Harness<'_, App>| {
            let picture = h.state().space.shown;
            let inside =
                |shape: &&egui::epaint::ClippedShape| picture.contains_rect(shape.clip_rect);
            let shapes = h.output().shapes.iter().filter(inside);
            shapes
                .filter_map(|shape| match &shape.shape {
                    Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let has = |all: &[String], part: &str| all.iter().any(|text| text.contains(part));
        let before = written(&h);
        for part in [" W", "Publikum", "Mausrad", "BLACKOUT"] {
            assert!(has(&before, part), "{part}: {before:?}");
        }
        click(&mut h, "Beschriftungen");
        let after = written(&h);
        for part in [" W", "Publikum", "Mausrad"] {
            assert!(!has(&after, part), "{part}: {after:?}");
        }
        assert!(has(&after, "BLACKOUT"), "stays: {after:?}");
        click(&mut h, "Beschriftungen");
        assert_eq!(written(&h), before);
    }

    #[test]
    fn dragging_up_ends_in_the_sky() {
        let mut h = harness();
        click(&mut h, "3D");
        click(&mut h, "Publikum");
        let rect = h.state().space.shown;
        for _ in 0..3 {
            let (from, to) = (rect.center_bottom(), rect.center_top());
            let inside = vec2(0.0, 40.0);
            drag(&mut h, from - inside, to + inside, Modifiers::NONE);
        }
        let camera = h.state().space.camera;
        assert_eq!(camera.pitch, *PITCH.start());
        assert!(camera.lens(rect).forward.y > 0.99);
    }

    pub(crate) fn drag(h: &mut Harness<'_, App>, from: Pos2, to: Pos2, modifiers: Modifiers) {
        h.event(egui::Event::ModifiersChanged(modifiers));
        h.drag_at(from);
        h.step();
        for i in 1..=5 {
            h.hover_at(from + (to - from) * (i as f32 / 5.0));
            h.step();
        }
        h.drop_at(to);
        h.run_steps(3);
        h.event(egui::Event::ModifiersChanged(Modifiers::NONE));
    }

    #[test]
    fn several_lasers_are_edited_together() {
        let mut h = harness();
        click(&mut h, "+ Neues Interface");
        click(&mut h, "3D");
        click(&mut h, "Für jedes Interface einen aufstellen");
        click(&mut h, "Oben");
        let mut placed = lasers(&h);
        (placed[0].tilt, placed[1].tilt) = (22.5, 80.0);
        h.state_mut().put_lasers(placed.clone());
        h.run_steps(2);

        // A frame around both of them.
        let lens = h.state().space.camera.lens(h.state().space.shown);
        let at = |x, z| lens.point(v3(x, 2.0, z)).unwrap();
        drag(&mut h, at(-4.0, -2.0), at(4.0, 2.0), Modifiers::SHIFT);
        assert_eq!(h.state().space.selected.len(), 2);
        assert_eq!(lasers(&h), placed, "selecting changes nothing");

        // Taking hold of one moves both, in one undo step.
        drag(&mut h, at(-1.5, 0.0), at(0.5, 3.0), Modifiers::NONE);
        let places = |h: &Harness<'_, App>| -> Vec<_> {
            let place = |l: &PlacedLaser| (l.position.x, l.position.y, l.position.z);
            lasers(h).iter().map(place).collect()
        };
        assert_eq!(places(&h), [(0.5, 2.0, 3.0), (3.5, 2.0, 3.0)]);
        click(&mut h, "Rückgängig");
        assert_eq!(lasers(&h), placed);

        // The same power for all, then one of them is taken out of the selection.
        h.get_by_label("20").click();
        h.run_steps(3);
        assert!(lasers(&h).iter().all(|l| l.power_w == 20.0));
        h.event(egui::Event::ModifiersChanged(Modifiers::COMMAND));
        h.drag_at(at(1.5, 0.0));
        h.step();
        h.drop_at(at(1.5, 0.0));
        h.run_steps(3);
        h.event(egui::Event::ModifiersChanged(Modifiers::NONE));
        let first = BTreeSet::from([placed[0].id]);
        assert_eq!(h.state().space.selected, first);

        click(&mut h, "Alle auswählen");
        click(&mut h, "Verdoppeln");
        let xs: Vec<_> = places(&h).iter().map(|p| p.0).collect();
        assert_eq!(xs.len(), 4);
        assert!(xs.contains(&3.0) && xs.contains(&6.0), "{xs:?}");
        click(&mut h, "2 Laser entfernen");
        assert_eq!(lasers(&h).len(), 2);
        click(&mut h, "Rückgängig");
        assert_eq!(lasers(&h).len(), 4);
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn a_group_keeps_its_differences_at_the_end_of_the_range() {
        let mut lasers = [20.0, 80.0].map(|tilt| PlacedLaser {
            tilt,
            ..PlacedLaser::new("x", None)
        });
        let tilts = |lasers: &[PlacedLaser]| [lasers[0].tilt, lasers[1].tilt];
        shift(&mut lasers, |l| &mut l.tilt, 50.0, -90.0..=90.0);
        assert_eq!(tilts(&lasers), [30.0, 90.0]);
        shift(&mut lasers, |l| &mut l.tilt, -200.0, -90.0..=90.0);
        assert_eq!(tilts(&lasers), [-90.0, -30.0]);
        // One below the floor does not jump.
        lasers[0].position.y = -1.0;
        let all = |l: &[PlacedLaser]| [l[0].position.y, l[1].position.y];
        shift(&mut lasers, |l| &mut l.position.y, -0.5, 0.0..=200.0);
        assert_eq!(all(&lasers), [-1.0, 2.0]);
        shift(&mut lasers, |l| &mut l.position.y, 0.5, 0.0..=200.0);
        assert_eq!(all(&lasers), [-0.5, 2.5]);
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
        click(&mut h, "Alle auswählen");
        click(&mut h, "Scharf schalten");
        for name in ["Schräg", "Publikum", "Oben", "Himmel"] {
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
