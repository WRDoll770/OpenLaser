//! The dimmer of each interface below its cues in the timeline: a curve that
//! changes how bright it is in the course of the song.

use core_model::{Command, CurvePoint, InterfaceId, Song, SongId, StemParam, TempoMap};
use eframe::egui::{
    Align2, Color32, CursorIcon, FontId, Painter, PointerButton, Pos2, Rect, Response, Shape, Ui,
    Vec2, pos2,
};

use crate::cues::{self, Lanes};
use crate::stem_lanes::{GRIP, draw_curve, inner, place, value};
use crate::timeline::View;
use crate::ui::App;

const COLOUR: Color32 = Color32::from_rgb(255, 200, 60);
/// Has the same range as the volume of a stem.
const PARAM: StemParam = StemParam::Volume;

#[derive(Default)]
pub struct DimmerLanes {
    pub open: bool,
    /// Point that the mouse holds: its interface and its number.
    held: Option<(InterfaceId, usize)>,
    /// Curve being dragged. Becomes one undo step when the mouse lets go.
    draft: Option<(SongId, InterfaceId, Vec<CurvePoint>)>,
}

impl DimmerLanes {
    pub fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    fn points(&self, song: &Song, interface: InterfaceId) -> Vec<CurvePoint> {
        match &self.draft {
            Some((id, of, points)) if (*id, *of) == (song.id, interface) => points.clone(),
            _ => song.dimmer_of(interface).to_vec(),
        }
    }
}

/// Number of the point under the mouse.
fn hit(points: &[CurvePoint], lane: Rect, view: &View, map: &TempoMap, at: Pos2) -> Option<usize> {
    let away = |p: &CurvePoint| place(view, lane, map, PARAM, *p).distance(at);
    let points = points.iter().map(away).enumerate();
    let near = points.filter(|(_, distance)| *distance <= GRIP);
    near.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

impl App {
    /// The switch above the timeline.
    pub(crate) fn dimmer_tools(&mut self, ui: &mut Ui, song: &Song) {
        let open = self.dimmers.open;
        let is_dimmed = song.dimmers.iter().any(|c| !c.points.is_empty());
        // Otherwise nobody would know why the lasers are not bright.
        let text = match is_dimmed && !open {
            true => "Dimmer (aktiv)",
            false => "Dimmer",
        };
        ui.toggle_value(&mut self.dimmers.open, text).on_hover_text(
            "Zeigt für jedes Interface eine Kurve, wie hell es im Lauf des Songs ist. Sie gilt \
             für alles, was es zeigt. Bei Pause gilt der Wert an der Abspielposition.",
        );
        if open {
            ui.weak("Doppelklick: Punkt setzen. Rechtsklick: Punkt löschen.");
        }
        ui.separator();
    }

    /// Changes the curves with the mouse. `true` if it was meant for them and not
    /// for the cues.
    pub(crate) fn edit_dimmers(
        &mut self,
        ui: &Ui,
        response: &Response,
        (lanes, top): (&Lanes, f32),
        view: &View,
        song: &Song,
        map: &TempoMap,
    ) -> bool {
        if self.cues.is_holding() {
            return false;
        }
        let places = lanes.dimmers(response.rect, top);
        let lane_at = |at: Pos2| places.iter().copied().find(|(_, lane)| lane.contains(at));
        let snapped = |x: f32| {
            let time_s = view.time(x).clamp(0.0, song.duration_s);
            cues::snap(map.beat_at(time_s), cues::step(view, map, time_s), map)
        };
        let hovered = response.hover_pos().and_then(lane_at);
        if self.dimmers.held.is_some()
            || response
                .hover_pos()
                .zip(hovered)
                .is_some_and(|(at, (id, lane))| {
                    hit(&self.dimmers.points(song, id), lane, view, map, at).is_some()
                })
        {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        let clicked = response.interact_pointer_pos();
        if let Some(at) = clicked
            && let Some((id, lane)) = lane_at(at)
        {
            let mut points = self.dimmers.points(song, id);
            let found = hit(&points, lane, view, map, at);
            if response.double_clicked() && found.is_none() {
                let (beat, value) = (snapped(at.x), value(lane, PARAM, at.y));
                let next = points.partition_point(|p| p.beat <= beat);
                points.insert(next, CurvePoint { beat, value });
                self.put_dimmer(song.id, id, points);
            } else if response.secondary_clicked()
                && let Some(i) = found
            {
                points.remove(i);
                self.put_dimmer(song.id, id, points);
            }
        }
        // Where the button went down, not where the mouse is by now.
        let origin = ui.input(|i| i.pointer.press_origin());
        let began = origin.and_then(lane_at);
        if response.drag_started_by(PointerButton::Primary)
            && let Some((at, (id, lane))) = origin.zip(began)
        {
            let points = self.dimmers.points(song, id);
            self.dimmers.held = hit(&points, lane, view, map, at).map(|i| (id, i));
            if self.dimmers.held.is_some() {
                // The point must not run away from under the mouse.
                self.timeline.stand_still(view);
            }
        }
        if response.dragged()
            && let Some((id, i)) = self.dimmers.held
            && let Some(at) = clicked
            && let Some((_, lane)) = places.iter().find(|(of, _)| *of == id)
        {
            let mut points = self.dimmers.points(song, id);
            // It cannot pass its neighbours.
            let least = i.checked_sub(1).map_or(f64::MIN, |i| points[i].beat);
            let most = points.get(i + 1).map_or(f64::MAX, |p| p.beat);
            if let Some(point) = points.get_mut(i) {
                point.beat = snapped(at.x).max(least).min(most);
                point.value = value(*lane, PARAM, at.y);
                self.dimmers.draft = Some((song.id, id, points));
            }
        }
        self.dimmers.held.is_some() || began.or(hovered).is_some()
    }

    fn put_dimmer(&mut self, song: SongId, interface: InterfaceId, points: Vec<CurvePoint>) {
        let song = self.session.project().songs.get(&song);
        if let Some(song) = song.filter(|s| s.dimmer_of(interface) != points) {
            let song = song.with_dimmer(interface, points);
            self.session.execute(Command::PutSong(Box::new(song)));
        }
    }

    /// Makes an undo step of what was dragged.
    pub(crate) fn commit_dimmer(&mut self) {
        self.dimmers.held = None;
        if let Some((song, interface, points)) = self.dimmers.draft.take() {
            self.put_dimmer(song, interface, points);
        }
    }

    pub(crate) fn draw_dimmers(
        &self,
        painter: &Painter,
        (lanes, area, top): (&Lanes, Rect, f32),
        view: &View,
        song: &Song,
        map: &TempoMap,
        mouse: Option<Pos2>,
    ) {
        let painter = painter.with_clip_rect(painter.clip_rect().intersect(area));
        for (id, lane) in lanes.dimmers(area, top) {
            let points = self.dimmers.points(song, id);
            painter.rect_filled(lane, 0.0, Color32::from_gray(18));
            let seconds: Vec<_> = points
                .iter()
                .map(|p| (map.time_at(p.beat), p.value))
                .collect();
            // How much light is left.
            let line = draw_curve(&painter, lane, view, PARAM, &seconds);
            let bottom = inner(lane).bottom();
            for pair in line.windows(2) {
                let corners = vec![
                    pair[0],
                    pair[1],
                    pos2(pair[1].x, bottom),
                    pos2(pair[0].x, bottom),
                ];
                let fill = COLOUR.gamma_multiply(0.15);
                painter.add(Shape::convex_polygon(
                    corners,
                    fill,
                    eframe::egui::Stroke::NONE,
                ));
            }
            let font = FontId::proportional(11.0);
            let grey = Color32::from_gray(190);
            // In the middle, where the line of an undimmed interface is not.
            let left = lane.left_center() + Vec2::new(5.0, 0.0);
            painter.text(left, Align2::LEFT_CENTER, "Dimmer", font.clone(), grey);
            let held = self.dimmers.held.filter(|(of, _)| *of == id);
            let near = || mouse.and_then(|at| hit(&points, lane, view, map, at));
            let shown = held.map(|(_, i)| i).or_else(near);
            if let Some(point) = shown.and_then(|i| points.get(i)) {
                let at = place(view, lane, map, PARAM, *point);
                let text = format!("{:.0} %", point.value * 100.0);
                let beside = pos2(at.x + 8.0, lane.center().y);
                painter.text(beside, Align2::LEFT_CENTER, text, font, Color32::WHITE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::PointerButton;
    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::timeline::tests::{song, with_song};
    use crate::ui::tests::click;

    /// Beat and height, from 0 to 1, in the lane at the very bottom.
    fn at(h: &Harness<'_, App>, beat: f64, value: f32) -> Pos2 {
        let map = song(h.state()).tempo_map.as_ref().unwrap();
        let names = if h.state().interfaces().len() > 1 {
            96.0
        } else {
            0.0
        };
        let width = 1248.0 - names;
        let x = 1264.0 - width + width * (0.2 + map.time_at(beat) / 12.0);
        let bottom = h.get_by_label("Play").rect().top() - 15.0;
        pos2(x as f32, bottom - value * 32.0)
    }

    fn press(h: &mut Harness<'_, App>, at: Pos2, button: PointerButton, times: usize) {
        // A step takes a quarter of a second here.
        h.ctx
            .options_mut(|o| o.input_options.max_double_click_delay = 1.0);
        h.hover_at(at);
        h.step();
        for _ in 0..times {
            for pressed in [true, false] {
                h.event(eframe::egui::Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers: Default::default(),
                });
            }
            h.step();
        }
        h.run_steps(3);
    }

    fn points(h: &Harness<'_, App>, interface: InterfaceId) -> Vec<(f64, f32)> {
        let points = song(h.state()).dimmer_of(interface).iter();
        points
            .map(|p| (p.beat, (p.value * 100.0).round() / 100.0))
            .collect()
    }

    fn near(found: &[(f64, f32)], expected: &[(f64, f32)]) {
        assert_eq!(found.len(), expected.len(), "{found:?}");
        for (a, b) in found.iter().zip(expected) {
            assert!(a.0 == b.0 && (a.1 - b.1).abs() < 0.06, "{found:?}");
        }
    }

    #[test]
    fn dimmer_is_drawn_point_by_point() {
        let (mut h, _dir) = with_song();
        let laser = h.state().interfaces()[0].0;
        click(&mut h, "Dimmer");
        for (beat, value) in [(4.1, 0.5), (8.0, 1.0)] {
            let place = at(&h, beat, value);
            press(&mut h, place, PointerButton::Primary, 2);
        }
        near(&points(&h, laser), &[(4.0, 0.5), (8.0, 1.0)]);

        // Dragged down to the bottom, and never past the next one.
        let (from, to) = (at(&h, 4.0, 0.5), at(&h, 12.0, 0.0));
        h.hover_at(from);
        h.step();
        h.drag_at(from);
        h.step();
        for i in 1..=8 {
            h.hover_at(from + (to - from) * (i as f32 / 8.0));
            h.step();
        }
        near(&points(&h, laser), &[(4.0, 0.5), (8.0, 1.0)]);
        h.drop_at(to);
        h.run_steps(3);
        near(&points(&h, laser), &[(8.0, 0.0), (8.0, 1.0)]);
        click(&mut h, "Rückgängig");
        near(&points(&h, laser), &[(4.0, 0.5), (8.0, 1.0)]);

        click(&mut h, "Dimmer");
        click(&mut h, "Dimmer (aktiv)");
        for beat in [4.0, 8.0] {
            let value = points(&h, laser)[0].1;
            let place = at(&h, beat, value);
            press(&mut h, place, PointerButton::Secondary, 1);
        }
        assert!(song(h.state()).dimmers.is_empty());
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn every_interface_has_a_dimmer_of_its_own() {
        let (mut h, _dir) = with_song();
        click(&mut h, "+ Neues Interface");
        click(&mut h, "Dimmer");
        let ids: Vec<_> = h.state().interfaces().iter().map(|(id, _)| *id).collect();
        let place = at(&h, 4.0, 0.5);
        press(&mut h, place, PointerButton::Primary, 2);
        near(&points(&h, ids[1]), &[(4.0, 0.5)]);
        assert!(points(&h, ids[0]).is_empty());
        assert_eq!(h.state().session.error, None);
    }

    /// `OPENLASER_SCREENSHOT=dimmer.png cargo test -p app-ui dimmer_picture -- --ignored`
    #[test]
    #[ignore = "needs a graphics driver"]
    fn dimmer_picture() {
        let path = std::env::var("OPENLASER_SCREENSHOT").expect("OPENLASER_SCREENSHOT is set");
        let (loaded, _dir) = with_song();
        let app = loaded.into_state();
        let mut h = Harness::builder()
            .with_size(Vec2::new(1280.0, 800.0))
            .with_pixels_per_point(2.0)
            .wgpu()
            .build_ui_state(|ui, app: &mut App| app.frame(ui), app);
        click(&mut h, "+ Neues Interface");
        click(&mut h, "Dimmer");
        let ids: Vec<_> = h.state().interfaces().iter().map(|(id, _)| *id).collect();
        let shapes = &h.state().session.project().shapes;
        let shapes: Vec<_> = shapes.keys().copied().collect();
        let mut new = song(h.state()).clone();
        for (i, start) in [0.0, 4.0, 8.0, 12.0].into_iter().enumerate() {
            let cue = core_model::LaserCue::new(shapes[i % shapes.len()], start, 4.0);
            let targets = core_model::Targets::Only(vec![ids[i % 2]]);
            new.cues.push(core_model::LaserCue { targets, ..cue });
        }
        let point = |(beat, value)| CurvePoint { beat, value };
        let first = [(0.0, 0.2), (8.0, 1.0), (12.0, 1.0), (12.0, 0.4)].map(point);
        let second = [(2.0, 1.0), (6.0, 0.3), (14.0, 0.8)].map(point);
        let new = new.with_dimmer(ids[0], first.into());
        let new = new.with_dimmer(ids[1], second.into());
        let session = &mut h.state_mut().session;
        session.execute(Command::PutSong(Box::new(new)));
        h.run_steps(5);
        h.render().unwrap().save(path).unwrap();
    }
}
