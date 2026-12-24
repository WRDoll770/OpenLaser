//! Laser cues on the timeline: when which shape is shown.

use core_model::{
    Color, Command, CueId, CueNote, LaserCue, MeterChange, Project, Shape, ShapeId, Song, SongId,
    Targets, TempoMap,
};
use eframe::egui::containers::menu::{MenuButton, MenuConfig};
use eframe::egui::{
    Align2, Color32, ComboBox, CornerRadius, CursorIcon, DragValue, FontId, Key, Painter,
    PopupCloseBehavior, Rect, Response, Stroke, StrokeKind, Ui, Vec2, pos2,
};

use crate::midi::note_name;
use crate::preview;
use crate::session::QuickEffects;
use crate::timeline::View;
use crate::ui::App;

const ROW: f32 = 26.0;
/// How far from its end a cue can be taken to change its length.
const EDGE: f32 = 7.0;

#[derive(Default)]
pub struct CueEditor {
    selected: Option<CueId>,
    held: Option<Held>,
    /// Edit in progress. Becomes one undo step when the mouse lets go.
    draft: Option<LaserCue>,
}

struct Held {
    part: Part,
    /// Beat under the mouse when it took hold.
    from: f64,
    before: LaserCue,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Start,
    Middle,
    End,
}

impl CueEditor {
    pub fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    /// The cues of the song including the one being edited.
    fn cues(&self, song: &Song) -> Vec<LaserCue> {
        let mut cues = song.cues.clone();
        if let Some(draft) = &self.draft
            && let Some(cue) = cues.iter_mut().find(|c| c.id == draft.id)
        {
            *cue = draft.clone();
        }
        cues.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        cues
    }
}

/// Height the cues need below the sound.
pub fn height(song: &Song) -> f32 {
    let mut cues: Vec<_> = song.cues.iter().collect();
    cues.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    let rows = rows(cues.into_iter()).into_iter().max().unwrap_or(0) + 1;
    rows as f32 * ROW + 6.0
}

/// Puts cues that overlap below each other. They have to come sorted by start.
fn rows<'a>(cues: impl Iterator<Item = &'a LaserCue>) -> Vec<usize> {
    let mut ends: Vec<f64> = Vec::new();
    cues.map(|cue| {
        let end = cue.start_beat + cue.length_beats;
        // A little overlap from rounding does not count.
        match ends.iter().position(|e| *e <= cue.start_beat + 1e-6) {
            Some(row) => {
                ends[row] = end;
                row
            }
            None => {
                ends.push(end);
                ends.len() - 1
            }
        }
    })
    .collect()
}

/// Beats between the positions that cues snap to, finer when zoomed in.
pub(crate) fn step(view: &View, map: &TempoMap, at_s: f64) -> f64 {
    let beat = map.beat_at(at_s);
    let width = view.x(map.time_at(beat + 1.0)) - view.x(map.time_at(beat));
    match width {
        w if w < 12.0 => map.meters().first().map_or(4.0, MeterChange::beats_per_bar),
        w if w < 60.0 => 1.0,
        w if w < 120.0 => 0.5,
        _ => 0.25,
    }
}

pub(crate) fn snap(beat: f64, step: f64) -> f64 {
    (beat / step).round() * step
}

impl App {
    /// Adds a cue of one bar at the playhead.
    pub(crate) fn add_cue_at_playhead(&mut self, shape: ShapeId) {
        let status = self.player_status();
        if let Some(song) = status.song
            && let Some(song) = self.session.project().songs.get(&song)
            && let Some(map) = &song.tempo_map
        {
            let cue = self.new_cue(shape, map.beat_at(status.position_s).round(), map);
            self.put_cue(song.id, cue);
        }
    }

    /// Whether the loaded song can take cues.
    pub(crate) fn takes_cues(&self) -> bool {
        let songs = &self.session.project().songs;
        let song = self.player_status().song.and_then(|id| songs.get(&id));
        song.is_some_and(|s| s.tempo_map.is_some())
    }

    /// A new cue looks like the shape does live at the moment.
    fn new_cue(&self, shape: ShapeId, beat: f64, map: &TempoMap) -> LaserCue {
        LaserCue {
            effects: self.session.look().effects(),
            ..LaserCue::new(shape, beat, map.meters()[0].beats_per_bar())
        }
    }

    fn put_cue(&mut self, song: SongId, cue: LaserCue) {
        self.cues.selected = Some(cue.id);
        self.session.execute(Command::PutCue { song, cue });
    }

    pub(crate) fn commit_cue(&mut self, song: SongId) {
        self.cues.held = None;
        if let Some(cue) = self.cues.draft.take()
            && let Some(before) = self.session.project().songs.get(&song)
            && before.cues.iter().any(|c| c.id == cue.id && *c != cue)
        {
            self.put_cue(song, cue);
        }
    }

    /// Settings of the selected cue.
    pub(crate) fn cue_row(&mut self, ui: &mut Ui, song: &Song) {
        let cues = self.cues.cues(song);
        let selected = cues.into_iter().find(|c| Some(c.id) == self.cues.selected);
        ui.horizontal(|ui| {
            ui.set_min_height(22.0);
            self.pass_on_cues(ui, song.id);
            let Some(cue) = selected else {
                ui.weak("Laser: Formen aus der Liste in die Timeline ziehen. Klick auf einen Cue wählt ihn aus.");
                return;
            };
            let mut edited = cue.clone();
            self.cue_form(ui, &mut edited);
            if edited != cue {
                self.cues.draft = Some(edited);
            }
            if ui
                .button("Noch einmal")
                .on_hover_text("Denselben Cue direkt dahinter anfügen")
                .clicked()
            {
                let next = LaserCue {
                    id: CueId::new(),
                    start_beat: cue.start_beat + cue.length_beats,
                    ..cue.clone()
                };
                self.put_cue(song.id, next);
            }
            let ctx = ui.ctx();
            let key = !ctx.text_edit_focused()
                && ctx.input(|i| i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace));
            let button = ui.button("Cue löschen").on_hover_text("Taste Entf");
            if button.clicked() || key {
                self.cues.draft = None;
                let (song, cue) = (song.id, cue.id);
                self.session.execute(Command::RemoveCue { song, cue });
            }
        });
    }

    fn cue_form(&self, ui: &mut Ui, cue: &mut LaserCue) {
        let shapes = &self.session.project().shapes;
        let mut names: Vec<_> = shapes.values().map(|s| (&s.name, s.id)).collect();
        names.sort();
        let name = shapes.get(&cue.shape).map_or("", |s| &s.name);
        ComboBox::from_id_salt("cue shape")
            .selected_text(name)
            .show_ui(ui, |ui| {
                for (name, id) in names {
                    ui.selectable_value(&mut cue.shape, id, name);
                }
            });
        let label = ui.label("Länge");
        let length = DragValue::new(&mut cue.length_beats)
            .range(0.25..=1024.0)
            .speed(0.05)
            .max_decimals(2)
            .suffix(" Schläge");
        ui.add(length).labelled_by(label.id);
        let before = QuickEffects::of(&cue.effects);
        let mut effects = before;
        ui.checkbox(&mut effects.rotate, "Dreht");
        ui.checkbox(&mut effects.pulse, "Pulsiert");
        ui.checkbox(&mut effects.strobe, "Blitzt");
        if effects != before {
            effects.apply(&mut cue.effects);
        }
        self.targets(ui, &mut cue.targets);
        note_menu(ui, &mut cue.note);
    }

    fn targets(&self, ui: &mut Ui, targets: &mut Targets) {
        let interfaces = self.interfaces();
        let text = match &targets {
            Targets::All => "Alle Laser".to_owned(),
            Targets::Only(ids) => {
                let names: Vec<_> = interfaces
                    .iter()
                    .filter(|(id, _)| ids.contains(id))
                    .map(|(_, name)| name.as_str())
                    .collect();
                match names[..] {
                    [] => "Kein Laser".to_owned(),
                    _ => names.join(", "),
                }
            }
        };
        ui.menu_button(text, |ui| {
            for (id, name) in &interfaces {
                let mut on = targets.includes(*id);
                if ui.checkbox(&mut on, name).changed() {
                    let ids = interfaces.iter().map(|(id, _)| *id);
                    let chosen: Vec<_> = ids
                        .filter(|i| if i == id { on } else { targets.includes(*i) })
                        .collect();
                    // Interfaces added later then take part as well.
                    *targets = if chosen.len() == interfaces.len() {
                        Targets::All
                    } else {
                        Targets::Only(chosen)
                    };
                }
            }
        });
    }

    /// Selecting, moving and stretching, and shapes dropped from the list.
    pub(crate) fn cue_lane(
        &mut self,
        ui: &Ui,
        response: &Response,
        view: &View,
        song: &Song,
        map: &TempoMap,
    ) {
        let cues = self.cues.cues(song);
        let boxes = boxes(&cues, response.rect, view, map);
        let take = |x: f32, y: f32| {
            let (at, frame) = boxes
                .iter()
                .enumerate()
                .rev()
                .find(|(_, r)| r.contains(pos2(x, y)))?;
            // Short cues still need a middle to be moved by.
            let edge = EDGE.min(frame.width() / 4.0);
            let part = match x {
                x if x < frame.left() + edge => Part::Start,
                x if x > frame.right() - edge => Part::End,
                _ => Part::Middle,
            };
            Some((at, part))
        };
        let part = match (&self.cues.held, response.hover_pos()) {
            (Some(held), _) => Some(held.part),
            (None, Some(p)) => take(p.x, p.y).map(|(_, part)| part),
            _ => None,
        };
        match part {
            Some(Part::Middle) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
            Some(_) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
            None => {}
        }
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            self.cues.selected = take(p.x, p.y).map(|(at, _)| cues[at].id);
        }
        if response.drag_started()
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
            && let Some((at, part)) = take(p.x, p.y)
        {
            self.cues.selected = Some(cues[at].id);
            self.cues.held = Some(Held {
                part,
                from: map.beat_at(view.time(p.x)),
                before: cues[at].clone(),
            });
        }
        if response.dragged()
            && let Some(held) = &self.cues.held
            && let Some(p) = response.interact_pointer_pos()
        {
            let time_s = view.time(p.x);
            let step = step(view, map, time_s);
            let free = ui.input(|i| i.modifiers.alt);
            let snapped = |beat: f64| if free { beat } else { snap(beat, step) };
            let moved = map.beat_at(time_s) - held.from;
            let mut cue = held.before.clone();
            let (start, end) = (cue.start_beat, cue.start_beat + cue.length_beats);
            match held.part {
                Part::Middle => cue.start_beat = snapped(start + moved),
                Part::End => cue.length_beats = snapped(end + moved).max(start + 0.25) - start,
                Part::Start => {
                    cue.start_beat = snapped(start + moved).min(end - 0.25);
                    cue.length_beats = end - cue.start_beat;
                }
            }
            self.cues.draft = Some(cue);
        }
    }

    /// Shows where a shape would land that is being dragged here, and adds it.
    pub(crate) fn drop_shape(
        &mut self,
        ui: &Ui,
        area: &Response,
        view: &View,
        song: &Song,
        map: &TempoMap,
    ) {
        let Some(p) = ui.input(|i| i.pointer.latest_pos()) else {
            return;
        };
        let time_s = view.time(p.x);
        let beat = snap(map.beat_at(time_s), step(view, map, time_s).max(1.0));
        if area.dnd_hover_payload::<ShapeId>().is_some() {
            let x = view.x(map.time_at(beat));
            let line = [pos2(x, area.rect.top()), pos2(x, area.rect.bottom())];
            ui.painter()
                .line_segment(line, Stroke::new(2.0, Color32::WHITE));
        }
        if let Some(shape) = area.dnd_release_payload::<ShapeId>() {
            self.put_cue(song.id, self.new_cue(*shape, beat, map));
        }
    }

    pub(crate) fn draw_cues(
        &self,
        painter: &Painter,
        lane: Rect,
        view: &View,
        song: &Song,
        map: &TempoMap,
    ) {
        let cues = self.cues.cues(song);
        let project = self.session.project();
        for (cue, frame) in cues.iter().zip(boxes(&cues, lane, view, map)) {
            if frame.right() < lane.left() || frame.left() > lane.right() {
                continue;
            }
            let selected = self.cues.selected == Some(cue.id);
            draw_cue(painter, cue, frame, project, selected);
        }
    }
}

fn boxes(cues: &[LaserCue], lane: Rect, view: &View, map: &TempoMap) -> Vec<Rect> {
    let rows = rows(cues.iter());
    let place = |(cue, row): (&LaserCue, usize)| {
        let left = view.x(map.time_at(cue.start_beat));
        let right = view.x(map.time_at(cue.start_beat + cue.length_beats));
        let top = lane.top() + 3.0 + row as f32 * ROW;
        Rect::from_min_max(
            pos2(left + 0.5, top),
            pos2(right.max(left + 4.0) - 0.5, top + ROW - 3.0),
        )
    };
    cues.iter().zip(rows).map(place).collect()
}

fn draw_cue(painter: &Painter, cue: &LaserCue, frame: Rect, project: &Project, selected: bool) {
    let shape = project.shapes.get(&cue.shape);
    let round = CornerRadius::same(3);
    painter.rect_filled(frame, round, dimmed(shape));
    let border = if selected {
        Stroke::new(2.0, Color32::WHITE)
    } else {
        Stroke::new(1.0, Color32::from_gray(120))
    };
    painter.rect_stroke(frame, round, border, StrokeKind::Inside);
    let Some(shape) = shape else { return };
    // Long cues keep picture and name in sight while their start is not.
    let clip = painter.clip_rect().intersect(frame);
    let inside = painter.with_clip_rect(clip);
    let size = frame.height() - 4.0;
    let mut left = clip.left() + 2.0;
    if clip.width() > size + 4.0 {
        let picture = Rect::from_min_size(pos2(left, frame.top() + 2.0), Vec2::splat(size));
        preview::thumbnail(&inside, picture, shape);
        left += size + 4.0;
    }
    inside.text(
        pos2(left, frame.center().y),
        Align2::LEFT_CENTER,
        &shape.name,
        FontId::proportional(12.0),
        Color32::WHITE,
    );
}

/// Dark enough for white text on top.
fn dimmed(shape: Option<&Shape>) -> Color32 {
    let color = shape.and_then(|s| s.paths.first()).map(|p| p.color);
    let Color { r, g, b } = color.unwrap_or(Color::new(0.5, 0.5, 0.5));
    let part = |v: f32| (30.0 + v.clamp(0.0, 1.0) * 70.0) as u8;
    Color32::from_rgb(part(r), part(g), part(b))
}

/// MIDI note that goes to other devices while the cue lasts.
fn note_menu(ui: &mut Ui, note: &mut Option<CueNote>) {
    let text = match note {
        Some(n) => format!("Sendet {}", note_name(n.channel, n.note)),
        None => "Sendet keine Note".to_owned(),
    };
    let menu = MenuButton::new(text)
        .config(MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside));
    menu.ui(ui, |ui| {
        let mut on = note.is_some();
        ui.checkbox(&mut on, "MIDI-Note senden, solange der Cue läuft");
        let mut chosen = note.unwrap_or(CueNote {
            channel: 0,
            note: 60,
        });
        ui.horizontal(|ui| {
            let label = ui.label("Note");
            ui.add_enabled(on, DragValue::new(&mut chosen.note).range(0..=127))
                .labelled_by(label.id);
            let label = ui.label("Kanal");
            let mut channel = chosen.channel + 1;
            ui.add_enabled(on, DragValue::new(&mut channel).range(1..=16))
                .labelled_by(label.id);
            chosen.channel = channel - 1;
        });
        ui.weak("Welche Geräte sie bekommen, steht im Fenster „Timecode“.");
        *note = on.then_some(chosen);
    });
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Modifiers, Pos2};
    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::session::Session;
    use crate::timeline::tests::{song, wait, with_song};
    use crate::ui::tests::click;

    fn cues(h: &Harness<'_, App>) -> Vec<(f64, f64)> {
        let cues = h.state().cues.cues(song(h.state()));
        cues.iter()
            .map(|c| (c.start_beat, c.length_beats))
            .collect()
    }

    fn drag(h: &mut Harness<'_, App>, from: Pos2, to: Pos2) {
        h.hover_at(from);
        h.step();
        h.drag_at(from);
        h.step();
        for i in 1..=8 {
            h.hover_at(from + (to - from) * (i as f32 / 8.0));
            h.step();
        }
        h.drop_at(to);
        h.run_steps(3);
    }

    /// Where a beat is in the lane of the cues. The picture spans 12 s and has
    /// position 0 at a fifth.
    fn place(h: &Harness<'_, App>, beat: f64) -> Pos2 {
        let map = song(h.state()).tempo_map.as_ref().unwrap();
        let x = 16.0 + 1248.0 * (0.2 + map.time_at(beat) / 12.0);
        let player = h.get_by_label("Play").rect().top();
        pos2(x as f32, player - 25.0)
    }

    #[test]
    fn shape_dragged_into_the_timeline_becomes_a_cue() {
        let (mut h, _dir) = with_song();
        let from = h.get_by_label("Tunnel").rect().center();
        let to = place(&h, 4.1);
        drag(&mut h, from, to);
        assert_eq!(cues(&h), [(4.0, 4.0)]);
        assert!(!h.state().session.is_live(song(h.state()).cues[0].shape));

        // Moved, stretched at both ends, each one undo step.
        let (from, to) = (place(&h, 6.0), place(&h, 9.1));
        drag(&mut h, from, to);
        assert_eq!(cues(&h), [(7.0, 4.0)]);
        let (from, to) = (place(&h, 11.0), place(&h, 13.0));
        drag(&mut h, from - Vec2::new(3.0, 0.0), to - Vec2::new(3.0, 0.0));
        assert_eq!(cues(&h), [(7.0, 6.0)]);
        let (from, to) = (place(&h, 7.0), place(&h, 8.0));
        drag(&mut h, from + Vec2::new(3.0, 0.0), to + Vec2::new(3.0, 0.0));
        assert_eq!(cues(&h), [(8.0, 5.0)]);
        for expected in [(7.0, 6.0), (7.0, 4.0), (4.0, 4.0)] {
            click(&mut h, "Rückgängig");
            assert_eq!(cues(&h), [expected]);
        }
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn selected_cue_can_be_changed_repeated_and_deleted() {
        let (mut h, _dir) = with_song();
        let shapes = &h.state().session.project().shapes;
        let shape = shapes.values().find(|s| s.name == "Welle").unwrap().id;
        h.state_mut().add_cue_at_playhead(shape);
        h.run_steps(2);
        click(&mut h, "Dreht");
        click(&mut h, "Noch einmal");
        assert_eq!(cues(&h).len(), 2);
        for cue in &song(h.state()).cues {
            assert!(cue.effects.rotation.lfo.is_some());
        }
        h.key_press_modifiers(Modifiers::NONE, Key::Delete);
        h.run_steps(2);
        assert_eq!(cues(&h).len(), 1);
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn exported_song_comes_back_with_its_cues() {
        let (mut h, _dir) = with_song();
        let dir = tempfile::tempdir().unwrap();
        let shape = *h.state().session.project().shapes.keys().next().unwrap();
        h.state_mut().add_cue_at_playhead(shape);
        let before = song(h.state()).clone();
        let session = &mut h.state_mut().session;
        session.export(before.id, dir.path().join("Klicks"));
        wait(&mut h, |app| app.session.exporting() == 0);
        assert_eq!(h.state().session.error, None);

        let library = dir.path().join("neu/library.sqlite");
        h.state_mut().session = Session::open(&library);
        let session = &mut h.state_mut().session;
        session.import(vec![dir.path().join("Klicks.olsong")]);
        wait(&mut h, |app| app.session.importing() == 0);
        assert_eq!(h.state().session.error, None);
        let after = song(h.state());
        assert_eq!(after.tempo_map, before.tempo_map);
        assert_eq!(after.cues, before.cues);
        assert!(after.audio_file.starts_with(dir.path().join("neu/Songs")));
        wait(&mut h, |app| app.session.analyses_left() == 0);
        assert_eq!(song(h.state()).cues, before.cues);
    }

    #[test]
    fn backup_brings_everything_back() {
        let (mut h, _dir) = with_song();
        let dir = tempfile::tempdir().unwrap();
        let before = h.state().session.project().clone();
        h.state_mut().session.save_backup(dir.path().join("alles"));
        wait(&mut h, |app| !app.session.is_saving_backup());
        assert_eq!(h.state().session.error, None);

        h.state_mut().session = Session::open(&dir.path().join("neu/library.sqlite"));
        let other = h.state().session.project().clone();
        click(&mut h, "Scharf schalten");
        let file = dir.path().join("alles.olbackup");
        h.state_mut().session.restore_backup(file);
        wait(&mut h, |app| !app.session.is_saving_backup());
        assert_eq!(h.state().session.error, None);
        assert_eq!(h.state().session.project(), &before);
        assert!(!h.state().session.control().rig.engine.is_armed());
        click(&mut h, "Rückgängig");
        assert_eq!(h.state().session.project(), &other);
    }

    #[test]
    fn overlapping_cues_are_drawn_below_each_other() {
        let cue = |start, length| LaserCue::new(ShapeId::new(), start, length);
        let cues = [cue(0.0, 4.0), cue(2.0, 4.0), cue(4.0, 1.0), cue(6.0, 1.0)];
        assert_eq!(rows(cues.iter()), [0, 1, 0, 0]);
    }
}
