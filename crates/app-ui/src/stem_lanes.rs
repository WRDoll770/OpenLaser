//! The stems of the loaded song below each other in the timeline, each with a
//! curve that changes its volume or filter in the course of the song.

use core_model::{CurvePoint, Song, Stem, StemCurve, StemParam, TempoMap, curve_at};
use eframe::egui::{
    Align2, Color32, CursorIcon, FontId, Painter, PointerButton, Pos2, Rect, Response, Stroke, Ui,
    Vec2, lerp, pos2, remap_clamp,
};

use crate::analysis::Loudness;
use crate::cues;
use crate::stems::{StemEdit, colour, name};
use crate::timeline::View;
use crate::ui::App;

/// How close to a point the mouse has to be to take hold of it.
pub const GRIP: f32 = 9.0;
const GAP: f32 = 2.0;
/// Bar numbers have the uppermost part of the timeline to themselves.
const NUMBERS: f32 = 16.0;

pub struct StemLanes {
    pub open: bool,
    pub param: StemParam,
    /// Point that the mouse holds: its stem and its number.
    held: Option<(Stem, usize)>,
    /// Where the lanes were drawn.
    pub area: Rect,
}

impl Default for StemLanes {
    fn default() -> Self {
        Self {
            open: false,
            param: StemParam::Volume,
            held: None,
            area: Rect::ZERO,
        }
    }
}

impl StemLanes {
    pub fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    pub fn let_go(&mut self) {
        self.held = None;
    }
}

pub fn lane(area: Rect, n: usize) -> Rect {
    let area = area.with_min_y(area.top() + NUMBERS);
    let height = area.height() / Stem::ALL.len() as f32;
    let top = area.top() + n as f32 * height;
    Rect::from_min_max(
        pos2(area.left(), top),
        pos2(area.right(), top + height - GAP),
    )
}

/// Place of a point on the screen.
pub fn place(view: &View, lane: Rect, map: &TempoMap, param: StemParam, point: CurvePoint) -> Pos2 {
    let (least, most) = param.range();
    let y = remap_clamp(
        point.value,
        least..=most,
        inner(lane).bottom()..=inner(lane).top(),
    );
    pos2(view.x(map.time_at(point.beat)), y)
}

/// Points at the very edge still have to be seen.
pub fn inner(lane: Rect) -> Rect {
    lane.shrink2(Vec2::new(0.0, 5.0))
}

pub fn value(lane: Rect, param: StemParam, y: f32) -> f32 {
    let (least, most) = param.range();
    let value = remap_clamp(y, inner(lane).bottom()..=inner(lane).top(), least..=most);
    // The middle of the filter and the ends have to be easy to hit.
    [least, param.neutral(), most]
        .into_iter()
        .find(|easy| (value - easy).abs() < 0.05 * (most - least))
        .unwrap_or(value)
}

/// The points of a curve, made if there is none yet.
fn points(edit: &mut StemEdit, stem: Stem, param: StemParam) -> &mut Vec<CurvePoint> {
    let same = |c: &StemCurve| c.stem == stem && c.param == param;
    let at = edit.curves.iter().position(same).unwrap_or_else(|| {
        edit.curves.push(StemCurve {
            stem,
            param,
            points: Vec::new(),
        });
        edit.curves.len() - 1
    });
    &mut edit.curves[at].points
}

/// Draws a curve, given as pairs of time and value, with its points. Returns the
/// line across the whole lane.
pub fn draw_curve(
    painter: &Painter,
    lane: Rect,
    view: &View,
    param: StemParam,
    points: &[(f64, f32)],
) -> Vec<Pos2> {
    let (least, most) = param.range();
    let y = |value: f32| {
        let part = (value - least) / (most - least);
        lerp(inner(lane).bottom()..=inner(lane).top(), part)
    };
    let at = |x: f32| curve_at(points, view.time(x)).unwrap_or(param.neutral());
    let mut line = vec![pos2(lane.left(), y(at(lane.left())))];
    for (time_s, value) in points {
        let x = view.x(*time_s);
        if lane.x_range().contains(x) {
            line.push(pos2(x, y(*value)));
        }
    }
    line.push(pos2(lane.right(), y(at(lane.right()))));
    let strength = if points.is_empty() { 70 } else { 230 };
    let stroke = Stroke::new(1.5, Color32::from_white_alpha(strength));
    painter.line(line.clone(), stroke);
    for (time_s, value) in points {
        let centre = pos2(view.x(*time_s), y(*value));
        painter.circle(
            centre,
            4.0,
            Color32::WHITE,
            Stroke::new(1.0, Color32::BLACK),
        );
    }
    line
}

impl App {
    /// The switches above the timeline.
    pub(crate) fn stem_lane_tools(&mut self, ui: &mut Ui) {
        let lanes = &mut self.stem_lanes;
        ui.toggle_value(&mut lanes.open, "Stems einzeln");
        if lanes.open {
            ui.selectable_value(&mut lanes.param, StemParam::Volume, "Lautstärke-Kurve");
            ui.selectable_value(&mut lanes.param, StemParam::Filter, "Filter-Kurve");
            ui.weak("Doppelklick: Punkt setzen. Rechtsklick: Punkt löschen.");
        }
    }

    /// Changes the curves with the mouse. `true` if the click was meant for them
    /// and not for the position in the song, which is set in the row of bar numbers.
    pub(crate) fn edit_curves(
        &mut self,
        ui: &Ui,
        response: &Response,
        view: &View,
        song: &Song,
        map: &TempoMap,
    ) -> bool {
        self.stem_lanes.area = response.rect;
        let param = self.stem_lanes.param;
        let mut edit = self.stem_edit(song);
        let hit = |edit: &mut StemEdit, at: Pos2| {
            let n = (0..Stem::ALL.len()).find(|n| lane(response.rect, *n).contains(at))?;
            let (stem, lane) = (Stem::ALL[n], lane(response.rect, n));
            let near = points(edit, stem, param)
                .iter()
                .enumerate()
                .map(|(i, p)| (i, place(view, lane, map, param, *p).distance(at)))
                .filter(|(_, distance)| *distance <= GRIP)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            Some((stem, lane, near.map(|(i, _)| i)))
        };
        let snapped = |x: f32| {
            let time_s = view.time(x).clamp(0.0, song.duration_s);
            cues::snap(map.beat_at(time_s), cues::step(view, map, time_s), map)
        };
        let hovered = response.hover_pos().and_then(|at| hit(&mut edit, at));
        let over_point = matches!(hovered, Some((_, _, Some(_))));
        if over_point || self.stem_lanes.held.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }

        let mut changed = false;
        if response.double_clicked()
            && let Some(at) = response.interact_pointer_pos()
            && let Some((stem, lane, None)) = hit(&mut edit, at)
        {
            let point = CurvePoint {
                beat: snapped(at.x),
                value: value(lane, param, at.y),
            };
            let points = points(&mut edit, stem, param);
            points.push(point);
            points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
            changed = true;
        }
        if response.secondary_clicked()
            && let Some(at) = response.interact_pointer_pos()
            && let Some((stem, _, Some(i))) = hit(&mut edit, at)
        {
            points(&mut edit, stem, param).remove(i);
            changed = true;
        }
        if response.drag_started_by(PointerButton::Primary)
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
        {
            let held = hit(&mut edit, at).and_then(|(stem, _, i)| Some((stem, i?)));
            self.stem_lanes.held = held;
            if held.is_some() {
                // The point must not run away from under the mouse.
                self.timeline.stand_still(view);
            }
        }
        if response.dragged()
            && let Some((stem, i)) = self.stem_lanes.held
            && let Some(at) = response.interact_pointer_pos()
            && let Some(n) = Stem::ALL.iter().position(|s| *s == stem)
        {
            let points = points(&mut edit, stem, param);
            // It cannot pass its neighbours.
            let least = i.checked_sub(1).map_or(f64::MIN, |i| points[i].beat);
            let most = points.get(i + 1).map_or(f64::MAX, |p| p.beat);
            if let Some(point) = points.get_mut(i) {
                point.beat = snapped(at.x).max(least).min(most);
                point.value = value(lane(response.rect, n), param, at.y);
                changed = true;
            }
        }
        if changed {
            edit.curves.retain(|curve| !curve.points.is_empty());
            self.set_stem_edit(song, edit);
        }
        hovered.is_some() || self.stem_lanes.held.is_some()
    }

    pub(crate) fn draw_stem_lanes(
        &self,
        painter: &Painter,
        area: Rect,
        view: &View,
        song: &Song,
        map: &TempoMap,
        loudness: &Loudness,
    ) {
        let edit = self.stem_edit(song);
        let param = self.stem_lanes.param;
        for (n, stem) in Stem::ALL.into_iter().enumerate() {
            let lane = lane(area, n);
            let colour = colour(stem);
            painter.rect_filled(lane, 0.0, Color32::from_gray(18));
            let curve = |param| {
                let curve = edit
                    .curves
                    .iter()
                    .find(|c| c.stem == stem && c.param == param);
                curve.map(|c| c.in_seconds(map)).unwrap_or_default()
            };
            let (volume, shown) = (curve(StemParam::Volume), curve(param));
            let gain = edit.mix.gain(stem);
            let (left, right) = (view.x(0.0), view.x(song.duration_s));
            let mut x = lane.left().max(left);
            while x < lane.right().min(right) {
                let (from_s, to_s) = (view.time(x), view.time(x + 1.0));
                let peak = loudness.stems(from_s, to_s).map_or(0.0, |p| p[n]);
                let height = peak * gain * curve_at(&volume, from_s).unwrap_or(1.0);
                let height = (height * lane.height() / 2.0).max(0.5);
                let middle = lane.center().y;
                let stroke = Stroke::new(1.0, colour);
                painter.vline(x, middle - height..=middle + height, stroke);
                x += 1.0;
            }
            // The curve lies over the sound, with its points.
            draw_curve(painter, lane, view, param, &shown);
            let font = FontId::proportional(12.0);
            let corner = lane.min + Vec2::new(5.0, 2.0);
            painter.text(corner, Align2::LEFT_TOP, name(stem), font, Color32::WHITE);
        }
    }
}
