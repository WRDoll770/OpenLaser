//! Sound of the loaded song with its beats, and the corrections to them.

use audio_engine::DeckState;
use core_model::{
    AnalysisState, Command, MeterChange, ModelError, ShowAction, Song, SongId, StemMix, TempoMap,
};
use eframe::egui::{
    Align2, Button, Color32, ComboBox, CursorIcon, DragValue, FontId, Painter, Panel, Rect,
    Response, Sense, Stroke, TextEdit, Ui, Vec2, lerp, pos2, remap,
};

use crate::analysis::Loudness;
use crate::cues::Lanes;
use crate::stems;
use crate::ui::App;

const SOUND: Color32 = Color32::from_rgb(70, 110, 150);
const BAR: Color32 = Color32::from_rgb(200, 200, 200);
const BEAT: Color32 = Color32::from_rgb(95, 95, 95);
/// Where the counting begins anew in the middle of a song.
const NEW_ONE: Color32 = Color32::from_rgb(255, 200, 60);
pub(crate) const PLAYHEAD: Color32 = Color32::from_rgb(255, 90, 60);
/// How close to a beat line the mouse has to be to take hold of it.
const GRIP: f32 = 6.0;
const NUDGE_S: f64 = 0.005;

/// How the show mode keeps the playhead visible.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Cursor {
    /// It stands in the middle and the song passes below it.
    #[default]
    Middle,
    /// It moves to the right edge, then the next part of the song appears.
    Pages,
}

pub struct Timeline {
    /// Seconds across the whole width.
    span_s: f64,
    /// Time in the middle; `None` follows the playback.
    centre_s: Option<f64>,
    /// In show mode the playhead is always visible, wherever the view was before.
    locked: bool,
    cursor: Cursor,
    /// Time at the left edge with [`Cursor::Pages`].
    page_s: f64,
    editing: bool,
    song: Option<SongId>,
    /// Beat held with the mouse, and how far beside its line it was taken.
    held: Option<(f64, f32)>,
    /// Edit in progress. Becomes one undo step when mouse and keyboard let go.
    draft: Option<TempoMap>,
    /// Cues stay in the music when the grid changes.
    hold: bool,
    /// Title while it is being typed.
    title: Option<String>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            span_s: 12.0,
            centre_s: None,
            locked: false,
            cursor: Cursor::default(),
            page_s: f64::NEG_INFINITY,
            editing: false,
            song: None,
            held: None,
            draft: None,
            hold: true,
            title: None,
        }
    }
}

impl Timeline {
    /// Time at the left edge. While following, most of what is visible is still
    /// to come.
    fn left_s(&self, position_s: f64) -> f64 {
        if self.locked {
            return match self.cursor {
                Cursor::Middle => position_s - self.span_s / 2.0,
                Cursor::Pages => self.page_s,
            };
        }
        match self.centre_s {
            Some(centre_s) => centre_s - self.span_s / 2.0,
            None => position_s - self.span_s / 5.0,
        }
    }

    /// Call it before every picture.
    fn follow(&mut self, position_s: f64, locked: bool) {
        if locked {
            self.centre_s = None;
        } else {
            self.page_s = f64::NEG_INFINITY;
        }
        self.locked = locked;
        // Also after a jump. A little stays free, so that the line can be seen.
        if !(self.page_s..self.page_s + self.span_s).contains(&position_s) {
            self.page_s = position_s - self.span_s * 0.02;
        }
    }

    pub(crate) fn stand_still(&mut self, view: &View) {
        self.centre_s = Some((view.from_s + view.to_s) / 2.0);
    }

    fn view(&self, rect: Rect, position_s: f64) -> View {
        let from_s = self.left_s(position_s);
        View {
            rect,
            from_s,
            to_s: from_s + self.span_s,
        }
    }
}

impl App {
    /// Only there while a song is loaded.
    pub(crate) fn timeline(&mut self, ui: &mut Ui) {
        let status = self.player_status();
        if self.timeline.song != status.song {
            self.commit_grid();
            self.timeline = Timeline {
                span_s: self.timeline.span_s,
                cursor: self.timeline.cursor,
                editing: self.timeline.editing,
                song: status.song,
                ..Timeline::default()
            };
        }
        let song = status.song.and_then(|id| {
            let song = self.session.project().songs.get(&id)?;
            Some(song.clone())
        });
        let Some(mut song) = song else { return };
        if let Some(draft) = &self.timeline.draft {
            song = song.with_grid(draft.clone(), self.timeline.hold);
        }
        // The stems below each other need more height, which is remembered apart.
        let has_stems = |song| self.session.loudness(song).is_some_and(|l| l.has_stems());
        let (id, height, range) = match self.stem_lanes.open && has_stems(song.id) {
            true => ("stem timeline", 360.0, 260.0..=600.0),
            false => ("timeline", 190.0, 130.0..=500.0),
        };
        // Every interface has its own cues, and with them the timeline grows.
        let interfaces = self.interfaces();
        let locked = self.session.show_mode();
        self.timeline.follow(status.position_s, locked);
        let dimmers = self.dimmers.open && song.tempo_map.is_some();
        let more = 32.0 * interfaces.len().saturating_sub(1).min(4) as f32
            + if dimmers { 44.0 } else { 0.0 } * interfaces.len().min(3) as f32;
        Panel::bottom((id, interfaces.len(), dimmers))
            .resizable(true)
            .default_size(height + more)
            .size_range(range)
            .show(ui, |ui| {
                ui.add_space(4.0);
                let map = song.tempo_map.clone();
                self.grid_row(ui, &song, map.as_ref(), status.position_s);
                if self.timeline.editing && !locked {
                    self.song_tools(ui, &song, map.as_ref(), status.position_s);
                }
                if map.is_some() && !locked {
                    self.cue_row(ui, &song);
                }
                let loudness = self.session.loudness(song.id).unwrap_or_default();
                let playing = status.state == DeckState::Playing;
                // The cues have their own place below the sound.
                let (whole, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                let lanes_of_cues = Lanes::new(&interfaces, &song, dimmers);
                let names = map.as_ref().map_or(0.0, |_| lanes_of_cues.names_width());
                let (names, all) = whole.split_left_right_at_x(whole.left() + names);
                let lane = map.as_ref().map_or(0.0, |_| lanes_of_cues.height());
                let (rect, lane) = all.split_top_bottom_at_y(
                    (all.bottom() - lane)
                        .max(all.top() + 50.0)
                        .min(all.bottom()),
                );
                // Without clicks nothing can be edited, nor can the song jump.
                let sense = if locked {
                    Sense::hover()
                } else {
                    Sense::click_and_drag()
                };
                let sound = ui.interact(rect, ui.scope_id().with("sound"), sense);
                let cues = ui.interact(lane, ui.scope_id().with("cues"), sense);
                let view = self.timeline.view(rect, status.position_s);
                let lanes = map
                    .as_ref()
                    .filter(|_| self.stem_lanes.open && loudness.has_stems());
                let taken =
                    lanes.is_some_and(|map| self.edit_curves(ui, &sound, &view, &song, map));
                if !taken {
                    self.point(ui, &sound, &view, &song);
                }
                let top = self.scroll_lanes(&cues, &lanes_of_cues);
                if let Some(map) = &map {
                    let place = (&lanes_of_cues, top);
                    if !self.edit_dimmers(ui, &cues, place, &view, &song, map) {
                        self.cue_lane(ui, &cues, place, &view, &song, map);
                    }
                    let area = sound.union(cues.clone());
                    let place = (&lanes_of_cues, lane, top);
                    self.drop_shape(ui, &area, place, &view, &song, map);
                }
                // Afterwards, because dragging moves the view only if nothing else
                // was taken hold of.
                let hidden = lanes_of_cues.height() > lane.height();
                for (response, zooms) in [(&sound, true), (&cues, !hidden)] {
                    let song = (song.duration_s, playing);
                    self.navigate(response, status.position_s, song, zooms);
                }
                let view = self.timeline.view(rect, status.position_s);
                let map = map.as_ref();
                let everything = ui.painter_at(whole);
                everything.rect_filled(whole, 0.0, Color32::BLACK);
                let painter = ui.painter_at(all);
                let mix = self.stem_edit(&song).mix;
                match lanes.is_some() {
                    true => {
                        let map = map.expect("lanes need a tempo map");
                        self.draw_stem_lanes(&painter, rect, &view, &song, map, &loudness);
                        draw_bars(&painter, &view, map, song.duration_s);
                    }
                    false => draw(&painter, &view, &loudness, &mix, map, song.duration_s),
                }
                if let Some(map) = map {
                    let across = whole.x_range();
                    everything.hline(across, lane.top(), Stroke::new(1.0, BEAT));
                    let place = (&lanes_of_cues, lane, top);
                    let names = Rect::from_x_y_ranges(names.x_range(), lane.y_range());
                    self.draw_cues(&everything, place, names, &view, &song, map);
                    let mouse = cues.hover_pos().filter(|_| !locked);
                    self.draw_dimmers(&painter, place, &view, &song, map, mouse);
                }
                let playhead = view.x(status.position_s);
                painter.vline(playhead, all.y_range(), Stroke::new(2.0, PLAYHEAD));
            });
    }

    fn cursor_choice(&mut self, ui: &mut Ui) {
        ui.label("Cursor:");
        for (cursor, name, hint) in [
            (
                Cursor::Middle,
                "In der Mitte",
                "Der Cursor steht in der Mitte, der Song läuft darunter durch",
            ),
            (
                Cursor::Pages,
                "Springt weiter",
                "Der Cursor läuft bis zum rechten Rand, dann geht es links weiter",
            ),
        ] {
            ui.selectable_value(&mut self.timeline.cursor, cursor, name)
                .on_hover_text(hint);
        }
        ui.separator();
    }

    fn grid_row(&mut self, ui: &mut Ui, song: &Song, map: Option<&TempoMap>, position_s: f64) {
        ui.horizontal(|ui| {
            if self.session.is_analyzing(song.id) {
                ui.spinner();
                ui.weak("Song wird analysiert");
            } else if let AnalysisState::Failed(reason) = &song.analysis
                && map.is_none()
            {
                ui.colored_label(ui.visuals().warn_fg_color, reason);
            }
            let locked = self.session.show_mode();
            if locked {
                self.cursor_choice(ui);
            }
            let Some(map) = map else {
                if locked {
                    return;
                }
                self.edit_toggle(ui);
                let hint = "Beginnt an der aktuellen Stelle, danach lässt es sich anpassen";
                if ui
                    .button("Raster von Hand anlegen")
                    .on_hover_text(hint)
                    .clicked()
                {
                    let map = TempoMap::constant(120.0, position_s);
                    self.set_grid(song.id, map);
                    self.timeline.editing = true;
                }
                return;
            };
            if !locked {
                self.edit_toggle(ui);
            }
            // A hair in front of a beat counts as the beat, also at the very beginning.
            let at = map.bar_at(map.beat_at(position_s) + 0.02);
            let at = at.map_or("Auftakt".to_owned(), |at| {
                format!("Takt {}.{}", at.bar + 1, at.beat_in_bar as u32 + 1)
            });
            ui.monospace(at);
            ui.label(format!("{:.2} bpm", map.bpm_at(position_s)));
            let sections = map.meters().len();
            if sections > 1 {
                let text = format!(
                    "Abschnitt {} von {sections}",
                    map.section_at(position_s) + 1
                );
                ui.colored_label(NEW_ONE, text).on_hover_text(
                    "Jede neue Eins beginnt einen Abschnitt. Tempo, Takt und Verschieben gelten \
                     nur für den Abschnitt an der Abspielposition.",
                );
            }
            if self.timeline.centre_s.is_some() && ui.button("Zur Wiedergabe").clicked() {
                self.timeline.centre_s = None;
            }
            let loudness = self.session.loudness(song.id);
            if !locked && loudness.is_some_and(|l| l.has_stems()) {
                ui.separator();
                stems::legend(ui);
                self.stem_lane_tools(ui);
            }
        });
    }

    fn edit_toggle(&mut self, ui: &mut Ui) {
        ui.toggle_value(&mut self.timeline.editing, "Song bearbeiten")
            .on_hover_text("Name, Tempo und Beatgrid. Schläge lassen sich dann auch ziehen.");
    }

    /// Opens or closes the tools for one song. It has to be loaded for that.
    pub(crate) fn edit_song(&mut self, id: SongId) {
        let loaded = self.player_status().song == Some(id);
        self.timeline.editing = !(loaded && self.timeline.editing);
        if !loaded {
            self.session.act(&ShowAction::Load { song: id });
        }
    }

    pub(crate) fn is_editing(&self, id: SongId) -> bool {
        self.timeline.editing && self.timeline.song == Some(id)
    }

    fn song_tools(&mut self, ui: &mut Ui, song: &Song, map: Option<&TempoMap>, position_s: f64) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Name");
            let mut title = self
                .timeline
                .title
                .take()
                .unwrap_or_else(|| song.title.clone());
            let field = ui.add(TextEdit::singleline(&mut title).desired_width(180.0));
            if field.has_focus() {
                self.timeline.title = Some(title);
            } else if field.lost_focus() && !title.trim().is_empty() && title != song.title {
                self.put_song(Song {
                    title: title.trim().to_owned(),
                    ..song.clone()
                });
            }
            if let Some(map) = map {
                self.grid_tools(ui, song, map, position_s);
            }
        });
    }

    /// Everything here applies to the section at the playhead.
    fn grid_tools(&mut self, ui: &mut Ui, song: &Song, map: &TempoMap, position_s: f64) {
        let id = song.id;
        let section = map.section_at(position_s);
        let sections = map.meters().len();
        let change = |change: &dyn Fn(&TempoMap) -> Result<TempoMap, ModelError>| {
            map.with_section(section, change)
        };
        ui.separator();
        let mut bpm = map.bpm_at(position_s);
        let field = DragValue::new(&mut bpm)
            .range(20.0..=400.0)
            .speed(0.02)
            .fixed_decimals(2)
            .suffix(" bpm");
        let hint = "Ziehen oder eintippen. Der erste Schlag bleibt, wo er ist.";
        if ui.add(field).on_hover_text(hint).changed() {
            self.edit_grid(change(&|s| s.steady(Some(bpm))));
        }
        let hint =
            "Ein einziges Tempo ohne Schwankungen, richtig für fast alle elektronische Musik";
        if ui.button("Festes Tempo").on_hover_text(hint).clicked() {
            self.set_grid(id, change(&|s| s.steady(None)));
        }
        for (text, factor) in [("Tempo ÷2", 0.5), ("Tempo ×2", 2.0)] {
            if ui.button(text).clicked() {
                self.set_grid(id, change(&|s| s.with_tempo_times(factor)));
            }
        }
        let mut beats = map.meters()[section].numerator;
        let before = beats;
        ComboBox::from_id_salt("meter")
            .width(50.0)
            .selected_text(format!("{beats}/{}", map.meters()[section].denominator))
            .show_ui(ui, |ui| {
                for n in 2..=7 {
                    ui.selectable_value(&mut beats, n, format!("{n}/4"));
                }
            });
        if beats != before {
            self.set_grid(id, change(&|s| s.with_bars_of(beats)));
        }
        ui.separator();
        for (text, seconds) in [("−5 ms", -NUDGE_S), ("+5 ms", NUDGE_S)] {
            let button = ui.button(text).on_hover_text("Raster verschieben");
            if button.clicked() {
                self.set_grid(id, change(&|s| s.moved(seconds)));
            }
        }
        let hint = "Schiebt das Raster, bis der nächste Schlag genau an der Abspielposition liegt";
        if ui.button("Raster hierher").on_hover_text(hint).clicked() {
            let seconds = position_s - map.time_at(map.beat_at(position_s).round());
            self.set_grid(id, change(&|s| s.moved(seconds)));
        }
        ui.separator();
        let hint = "Der Schlag an der Abspielposition wird die Eins im Takt, für den ganzen Song";
        let button = Button::new("Eins hier");
        let button = ui.add_enabled(section == 0, button).on_hover_text(hint);
        if button.clicked() {
            self.set_grid(id, change(&|s| s.with_one_at(position_s)));
        }
        let hint = "Ab dem Schlag an der Abspielposition beginnt ein neuer Takt. Davor bleibt \
                    alles gleich. Danach lassen sich Tempo und Raster eigens einstellen.";
        if ui.button("Neue Eins ab hier").on_hover_text(hint).clicked() {
            match map.with_new_one(position_s) {
                Ok(map) => self.set_grid(id, Ok(map)),
                Err(_) => {
                    let text = "Vor einer neuen Eins muss schon ein Takt begonnen haben. Für den \
                                Anfang des Songs gibt es „Eins hier“.";
                    self.session.error = Some(text.into());
                }
            }
        }
        let hint = "Zählt ab hier wieder wie im Abschnitt davor. Kein Schlag bewegt sich.";
        let button = Button::new("Neue Eins entfernen");
        let button = ui.add_enabled(section > 0, button).on_hover_text(hint);
        if button.clicked() {
            self.set_grid(id, map.without_section(section));
        }
        ui.separator();
        ui.checkbox(&mut self.timeline.hold, "Cues bleiben an der Musik")
            .on_hover_text(
                "Aus: Cues bleiben auf ihren Schlägen und wandern mit dem Raster mit, zum \
                 Beispiel wenn sie auf ein falsches Raster gesetzt wurden.",
            );
        let again = Button::new("Neu erkennen");
        let may = sections == 1 && !self.session.is_analyzing(id);
        if ui
            .add_enabled(may, again)
            .on_disabled_hover_text("Erst die neuen Einsen entfernen, sie gingen sonst verloren")
            .clicked()
        {
            self.session.find_tempo_again(id);
        }
    }

    fn set_grid(&mut self, song: SongId, map: Result<TempoMap, ModelError>) {
        match map {
            Ok(map) => {
                if let Some(song) = self.session.project().songs.get(&song) {
                    let song = song.with_grid(map, self.timeline.hold);
                    self.put_song(song);
                }
            }
            Err(error) => self.session.error = Some(error.to_string()),
        }
    }

    fn put_song(&mut self, song: Song) {
        self.session.execute(Command::PutSong(Box::new(song)));
    }

    /// Impossible positions, such as one beat dragged past the next, are ignored.
    fn edit_grid(&mut self, map: Result<TempoMap, ModelError>) {
        if let Ok(map) = map {
            self.timeline.draft = Some(map);
        }
    }

    pub(crate) fn commit_grid(&mut self) {
        if let Some(song) = self.timeline.song {
            self.commit_cue(song);
        }
        self.timeline.held = None;
        self.stem_lanes.let_go();
        self.commit_dimmer();
        if let Some(map) = self.timeline.draft.take()
            && let Some(song) = self.timeline.song
            && self.session.project().songs.contains_key(&song)
        {
            self.set_grid(song, Ok(map));
        }
    }

    /// Scrolling and zooming. The wheel only zooms if it has nothing else to do.
    fn navigate(
        &mut self,
        response: &Response,
        position_s: f64,
        (duration_s, playing): (f64, bool),
        wheel_zooms: bool,
    ) {
        let rect = response.rect;
        let holding = self.timeline.held.is_some()
            || self.cues.is_holding()
            || self.stem_lanes.is_holding()
            || self.dimmers.is_holding();
        // There a double click makes a point.
        let curves = self.stem_lanes.open || self.dimmers.open;
        let timeline = &mut self.timeline;
        let mut from_s = timeline.left_s(position_s);
        let mut moved = false;
        if let Some(pointer) = response.hover_pos() {
            let (scroll, zoom) = response
                .ctx
                .input(|i| (i.smooth_scroll_delta(), i.zoom_delta()));
            let wheel = if wheel_zooms { scroll.y } else { 0.0 };
            let zoom = f64::from(zoom) * f64::from(wheel / 200.0).exp();
            if zoom != 1.0 {
                // The playhead stays in place while following, otherwise whatever
                // is under the mouse.
                let part = f64::from((pointer.x - rect.left()) / rect.width());
                let under = from_s + part * timeline.span_s;
                let longest = (duration_s * 1.1).max(4.0);
                let before_s = timeline.span_s;
                timeline.span_s = (before_s / zoom).clamp(0.5, longest);
                let into_s = position_s - timeline.page_s;
                timeline.page_s = position_s - into_s * timeline.span_s / before_s;
                if timeline.centre_s.is_some() {
                    from_s = under - part * timeline.span_s;
                    moved = true;
                }
            }
            if scroll.x != 0.0 {
                from_s -= f64::from(scroll.x / rect.width()) * timeline.span_s;
                moved = true;
            }
        }
        if response.dragged() && !holding {
            let delta = f64::from(response.drag_delta().x / rect.width());
            from_s -= delta * timeline.span_s;
            moved |= delta != 0.0;
        }
        if timeline.locked {
            return;
        }
        if moved {
            let centre = from_s + timeline.span_s / 2.0;
            timeline.centre_s = Some(centre.clamp(0.0, duration_s));
        } else if playing && !curves && response.double_clicked() {
            timeline.centre_s = None;
        }
    }

    /// Jumping in the song, and moving beats while editing.
    fn point(&mut self, ui: &Ui, response: &Response, view: &View, song: &Song) {
        let map = song.tempo_map.as_ref();
        let beat_near = |x: f32| {
            let map = map.filter(|_| self.timeline.editing)?;
            let beat = map.beat_at(view.time(x)).round();
            let beside = x - view.x(map.time_at(beat));
            // With lines this close together nobody knows which one is meant.
            let gap = view.x(map.time_at(beat + 1.0)) - view.x(map.time_at(beat));
            (beside.abs() <= GRIP && gap > 4.0 * GRIP).then_some((beat, beside))
        };
        if let Some(pointer) = response.hover_pos()
            && (self.timeline.held.is_some() || beat_near(pointer.x).is_some())
        {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        if response.drag_started()
            && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        {
            self.timeline.held = beat_near(origin.x);
            if self.timeline.held.is_some() {
                // The lines must not run away from under the mouse.
                self.timeline.stand_still(view);
            }
        }
        if response.dragged()
            && let Some((beat, beside)) = self.timeline.held
            // Always from the grid as it was, where the beat still has its number.
            && let Some(before) = self.session.project().songs.get(&song.id)
            && let Some(map) = &before.tempo_map
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let time_s = view.time(pointer.x - beside);
            let section = map.section_of(beat);
            self.edit_grid(map.with_section(section, |s| s.with_beat_at(beat, time_s)));
        }
        if response.clicked()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let time_s = view.time(pointer.x);
            if let Some(player) = &mut self.session.control().rig.player {
                player.seek(time_s);
            }
        }
    }
}

/// The visible part of the song.
pub(crate) struct View {
    pub rect: Rect,
    pub from_s: f64,
    pub to_s: f64,
}

impl View {
    pub fn x(&self, time_s: f64) -> f32 {
        let part = (time_s - self.from_s) / (self.to_s - self.from_s);
        lerp(self.rect.x_range(), part as f32)
    }

    pub fn time(&self, x: f32) -> f64 {
        remap(
            f64::from(x),
            f64::from(self.rect.left())..=f64::from(self.rect.right()),
            self.from_s..=self.to_s,
        )
    }
}

fn draw(
    painter: &Painter,
    view: &View,
    loudness: &Loudness,
    mix: &StemMix,
    map: Option<&TempoMap>,
    duration_s: f64,
) {
    let rect = view.rect;
    let line = |x: f32, top: f32, stroke: Stroke| {
        painter.line_segment([pos2(x, top), pos2(x, rect.bottom())], stroke);
    };
    // Bar numbers have the uppermost part to themselves.
    let sound = Rect::from_min_max(rect.min + Vec2::new(0.0, 16.0), rect.max);
    let middle = sound.center().y;
    let (left, right) = (view.x(0.0), view.x(duration_s));
    let mut x = rect.left().max(left);
    while x < rect.right().min(right) {
        let moment = (view.time(x), view.time(x + 1.0));
        let place = (x, middle, sound.height() / 2.0);
        // Without stems there is nothing to mix.
        let gain = |stem| {
            if loudness.has_stems() {
                mix.gain(stem)
            } else {
                1.0
            }
        };
        stems::draw_moment(painter, place, loudness, moment, gain, SOUND);
        x += 1.0;
    }
    if let Some(map) = map {
        draw_beats(painter, view, map, duration_s, line);
    }
}

/// Only the numbers of the bars and thin lines, to lie over several tracks.
pub(crate) fn draw_bars(painter: &Painter, view: &View, map: &TempoMap, duration_s: f64) {
    let bottom = view.rect.bottom();
    draw_beats(painter, view, map, duration_s, |x, top, stroke| {
        let faint = stroke.color.gamma_multiply(0.25);
        painter.line_segment(
            [pos2(x, top), pos2(x, bottom)],
            Stroke::new(stroke.width, faint),
        );
    });
}

fn draw_beats(
    painter: &Painter,
    view: &View,
    map: &TempoMap,
    duration_s: f64,
    line: impl Fn(f32, f32, Stroke),
) {
    if view.rect.width() < 1.0 {
        return; // No distance between lines would ever be wide enough.
    }
    let from = map.beat_at(view.from_s.max(0.0)).ceil() as i64;
    let to = map.beat_at(view.to_s.min(duration_s)).floor() as i64;
    let per_beat = view.rect.width() / (to - from).max(1) as f32;
    let per_bar = per_beat * map.meters()[0].beats_per_bar() as f32;
    // Zoomed out only every 4th, 16th, ... bar keeps its line and its number.
    let every = |least: f32| {
        let mut bars = 1;
        while per_bar * (bars as f32) < least {
            bars *= 4;
        }
        bars
    };
    let (lines, numbers) = (every(6.0), every(45.0));
    for beat in from..=to {
        let beat = beat as f64;
        let x = view.x(map.time_at(beat));
        let at = map.bar_at(beat).filter(|at| at.beat_in_bar < 1e-6);
        let is_new_one = |m: &MeterChange| (m.beat - beat).abs() < 1e-6;
        match at {
            Some(at) if map.meters()[1..].iter().any(is_new_one) => {
                line(x, view.rect.top(), Stroke::new(2.0, NEW_ONE));
                painter.text(
                    pos2(x + 4.0, view.rect.top() + 1.0),
                    Align2::LEFT_TOP,
                    format!("{} · Neue Eins", at.bar + 1),
                    FontId::proportional(11.0),
                    NEW_ONE,
                );
            }
            Some(at) if at.bar % lines == 0 => {
                line(x, view.rect.top(), Stroke::new(1.0, BAR));
                if at.bar % numbers == 0 {
                    painter.text(
                        pos2(x + 3.0, view.rect.top() + 1.0),
                        Align2::LEFT_TOP,
                        at.bar + 1,
                        FontId::proportional(11.0),
                        BAR,
                    );
                }
            }
            None if per_beat >= 6.0 => line(x, view.rect.top() + 16.0, Stroke::new(1.0, BEAT)),
            _ => {}
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use audio_engine::AudioPlayer;
    use eframe::egui::Event;
    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::ui::tests::{click, harness};

    /// 20 s with a click at 0.25 s and then every half second.
    pub(crate) fn write_clicks(path: &Path) {
        const RATE: u32 = 22_050;
        let samples = (0..RATE * 20).flat_map(|i| {
            let into = (f64::from(i) / f64::from(RATE) - 0.25).rem_euclid(0.5);
            let wave = (into * 900.0 * std::f64::consts::TAU).sin() * (-into * 60.0).exp();
            ((wave * 20_000.0) as i16).to_le_bytes()
        });
        let samples: Vec<u8> = samples.collect();
        let size = samples.len() as u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 1, 0]);
        wav.extend(RATE.to_le_bytes());
        wav.extend((RATE * 2).to_le_bytes());
        wav.extend([2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        wav.extend(samples);
        std::fs::write(path, wav).unwrap();
    }

    pub(crate) fn wait(h: &mut Harness<'_, App>, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(h.state()) {
            assert!(start.elapsed() < Duration::from_secs(60), "nothing came");
            std::thread::sleep(Duration::from_millis(5));
            h.step();
        }
    }

    pub(crate) fn song(app: &App) -> &Song {
        app.session.project().songs.values().next().unwrap()
    }

    #[test]
    fn show_mode_keeps_the_playhead_visible() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(100.0, 10.0));
        let mut timeline = Timeline {
            span_s: 10.0,
            centre_s: Some(90.0),
            ..Timeline::default()
        };
        let x = |timeline: &mut Timeline, position_s| {
            timeline.follow(position_s, true);
            timeline.view(rect, position_s).x(position_s).round()
        };
        for position_s in [0.0, 33.0, 5.0] {
            assert_eq!(x(&mut timeline, position_s), 50.0);
        }
        timeline.cursor = Cursor::Pages;
        // To the right edge, on from the left, and back with a jump.
        let places = [
            (5.0, 52.0),
            (9.7, 99.0),
            (9.9, 2.0),
            (12.9, 32.0),
            (0.0, 2.0),
        ];
        timeline.page_s = f64::NEG_INFINITY;
        assert_eq!(x(&mut timeline, 0.0), 2.0);
        for (position_s, expected) in places {
            assert_eq!(x(&mut timeline, position_s), expected, "{position_s}");
        }
        timeline.follow(5.0, false);
        assert_eq!(timeline.left_s(5.0), 3.0);
    }

    fn map(h: &Harness<'_, App>) -> TempoMap {
        song(h.state()).tempo_map.clone().unwrap()
    }

    /// Imported, analysed and loaded.
    pub(crate) fn with_song() -> (Harness<'static, App>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Klicks.wav");
        write_clicks(&file);
        let mut h = harness();
        let (player, _output) = AudioPlayer::manual(48_000);
        h.state().session.control().rig.player = Some(player);
        h.state_mut().session.import(vec![file]);
        wait(&mut h, |app| !app.session.project().songs.is_empty());
        wait(&mut h, |app| app.session.analyses_left() == 0);
        let id = song(h.state()).id;
        h.state_mut().session.act(&ShowAction::Load { song: id });
        wait(&mut h, |app| app.player_status().state == DeckState::Paused);
        h.run_steps(3);
        (h, dir)
    }

    #[test]
    fn imported_song_gets_its_tempo_and_a_picture() {
        let (h, _dir) = with_song();
        assert_eq!(h.state().session.error, None);
        assert_eq!(song(h.state()).analysis, AnalysisState::Ready);
        let map = map(&h);
        assert!((map.bpm_at(10.0) - 120.0).abs() < 0.1);
        let beat = map.beat_at(5.25);
        assert!((beat - beat.round()).abs() < 0.02, "{beat}");
        let loudness = h.state().session.loudness(song(h.state()).id).unwrap();
        assert!(loudness.peak(5.25, 5.27) > 0.3);
        assert!(loudness.peak(5.6, 5.7) < 0.01);
    }

    #[test]
    fn grid_is_corrected_by_hand() {
        let (mut h, _dir) = with_song();
        let before = map(&h);
        click(&mut h, "Song bearbeiten");
        click(&mut h, "Tempo ×2");
        assert!((map(&h).bpm_at(1.0) - 240.0).abs() < 0.2);
        click(&mut h, "Tempo ÷2");
        click(&mut h, "+5 ms");
        assert!((map(&h).time_at(0.0) - before.time_at(0.0) - 0.005).abs() < 1e-9);
        for _ in 0..3 {
            click(&mut h, "Rückgängig");
        }
        assert_eq!(map(&h), before);
        click(&mut h, "Neu erkennen");
        wait(&mut h, |app| app.session.analyses_left() == 0);
        assert_eq!(map(&h), before);
        assert_eq!(h.state().session.error, None);
    }

    /// A cue at 5.25 s, which is a beat of the clicks.
    fn with_cue() -> (Harness<'static, App>, tempfile::TempDir) {
        let (mut h, dir) = with_song();
        let app = h.state_mut();
        let shape = *app.session.project().shapes.keys().next().unwrap();
        let (id, beat) = {
            let song = song(app);
            let map = song.tempo_map.as_ref().unwrap();
            (song.id, map.beat_at(5.25).round())
        };
        let cue = core_model::LaserCue::new(shape, beat, 4.0);
        app.session.execute(Command::PutCue { song: id, cue });
        (h, dir)
    }

    fn cue_s(h: &Harness<'_, App>) -> f64 {
        map(h).time_at(song(h.state()).cues[0].start_beat)
    }

    /// Pauses the song at a place, on a player of its own.
    fn pause_at(h: &mut Harness<'_, App>, time_s: f64) {
        let (player, mut output) = AudioPlayer::manual(48_000);
        h.state().session.control().rig.player = Some(player);
        let id = song(h.state()).id;
        h.state_mut().session.act(&ShowAction::Load { song: id });
        wait(h, |app| app.player_status().state == DeckState::Paused);
        let seek = |app: &App| {
            app.session
                .control()
                .rig
                .player
                .as_mut()
                .unwrap()
                .seek(time_s)
        };
        seek(h.state());
        let start = Instant::now();
        while (h.state().player_status().position_s - time_s).abs() > 0.01 {
            assert!(start.elapsed() < Duration::from_secs(20));
            output.render(480, 0.0);
            h.step();
        }
        h.run_steps(3);
    }

    #[test]
    fn cues_stay_in_the_music_unless_told_otherwise() {
        let (mut h, _dir) = with_cue();
        let before = cue_s(&h);
        click(&mut h, "Klicks bearbeiten");
        for button in ["+5 ms", "Tempo ×2", "Raster hierher"] {
            click(&mut h, button);
            assert!((cue_s(&h) - before).abs() < 1e-6, "{button}");
        }
        click(&mut h, "Cues bleiben an der Musik");
        click(&mut h, "+5 ms");
        assert!((cue_s(&h) - before - 0.005).abs() < 1e-6);
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn new_one_leaves_everything_before_it_alone() {
        let (mut h, _dir) = with_cue();
        click(&mut h, "Klicks bearbeiten");
        let (before, cue) = (map(&h), cue_s(&h));
        click(&mut h, "Neue Eins ab hier");
        assert!(h.state_mut().session.error.take().is_some(), "no bar yet");
        // The third beat of a bar.
        let one = before.meters()[0].beat + 10.0;
        pause_at(&mut h, before.time_at(one));
        click(&mut h, "Neue Eins ab hier");
        assert_eq!(map(&h).meters()[1].beat, one);
        assert!(h.query_by_label("Abschnitt 2 von 2").is_some());
        click(&mut h, "+5 ms");
        let now = map(&h);
        let same = |beat: f64| (now.time_at(beat) - before.time_at(beat)).abs() < 1e-9;
        assert!(same(0.0) && same(one - 1.0));
        assert!((now.time_at(one) - before.time_at(one) - 0.005).abs() < 1e-9);
        assert!((cue_s(&h) - cue).abs() < 1e-6);
        click(&mut h, "Neue Eins entfernen");
        assert_eq!(map(&h).meters().len(), 1);
        for _ in 0..3 {
            click(&mut h, "Rückgängig");
        }
        assert_eq!(map(&h), before);
    }

    #[test]
    fn song_gets_another_name() {
        let (mut h, _dir) = with_song();
        click(&mut h, "Song bearbeiten");
        let name = |h: &Harness<'_, App>| {
            let role = eframe::egui::accesskit::Role::TextInput;
            let mut fields = h.get_all_by_role(role);
            let field = fields.find(|f| f.value().is_some_and(|v| v.starts_with("Klicks")));
            field.expect("a field for the name").rect().center()
        };
        let at = name(&h);
        h.drag_at(at);
        h.drop_at(at);
        h.run_steps(3);
        h.key_press(eframe::egui::Key::End);
        h.event(Event::Text(" 2".into()));
        h.run_steps(3);
        h.key_press(eframe::egui::Key::Enter);
        h.run_steps(3);
        assert_eq!(song(h.state()).title, "Klicks 2");
        click(&mut h, "Rückgängig");
        assert_eq!(song(h.state()).title, "Klicks");
    }

    #[test]
    fn dragging_a_beat_is_one_undo_step() {
        let (mut h, _dir) = with_song();
        let before = map(&h);
        click(&mut h, "Song bearbeiten");
        // Position 0 is at a fifth of the picture, which spans 12 s.
        let below = h.get_by_label("Neu erkennen").rect().bottom() + 40.0;
        let beat = before.beat_at(2.3).round();
        let x = |time_s: f64| (16.0 + 1248.0 * (0.2 + time_s / 12.0)) as f32;
        let from = x(before.time_at(beat));
        h.drag_at(pos2(from, below));
        h.step();
        for i in 1..=10 {
            h.hover_at(pos2(from + i as f32, below));
            h.step();
        }
        assert_eq!(map(&h), before, "not before the mouse lets go");
        h.drop_at(pos2(from + 10.0, below));
        h.run_steps(3);
        let moved = map(&h).time_at(beat) - before.time_at(beat);
        assert!((moved - 10.0 / 1248.0 * 12.0).abs() < 0.002, "{moved}");
        click(&mut h, "Rückgängig");
        assert_eq!(map(&h), before);
    }
}
