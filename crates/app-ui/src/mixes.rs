//! Window for playing several songs into each other.

use audio_engine::{DeckState, PlayerStatus};
use core_model::{Command, Mix, MixPart, ModelError, ShowAction, Song, SongId, TempoMap};
use eframe::egui::{
    self, Button, ComboBox, DragValue, ProgressBar, Rect, ScrollArea, Sense, TextEdit, Ui,
    UiBuilder, Vec2,
};

use crate::mix_lanes::{LANE, Lane, Plan, RULER, Window, fits, lane_rect};
use crate::player::clock;
use crate::ui::App;

const DEFAULT_OVERLAP: i64 = 8;
/// Width of the settings beside a track.
const HEAD: f32 = 226.0;

pub struct MixWindow {
    open: bool,
    title: String,
    pub(crate) rows: Vec<Row>,
    /// Earlier states, the latest one last.
    undo: Vec<Vec<Row>>,
    pub(crate) selected: Option<usize>,
    pub(crate) held: Option<Held>,
    pub(crate) window: Window,
    /// Where the playback is or will begin, in seconds.
    pub(crate) cursor_s: f64,
    /// The mouse has chosen another position.
    pub(crate) jump: Option<f64>,
    /// What the player calls this mix.
    preview: SongId,
    /// The state that the player has loaded.
    heard: Option<Mix>,
    /// Where the tracks were drawn.
    pub(crate) area: Rect,
    /// The mix being changed, otherwise a new one is made.
    edits: Option<SongId>,
}

impl Default for MixWindow {
    fn default() -> Self {
        Self {
            open: false,
            title: String::new(),
            rows: Vec::new(),
            undo: Vec::new(),
            selected: None,
            held: None,
            window: Window::default(),
            cursor_s: 0.0,
            jump: None,
            preview: SongId::new(),
            heard: None,
            area: Rect::ZERO,
            edits: None,
        }
    }
}

/// Bars count from 1, and the last one belongs to it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Row {
    song: SongId,
    from_bar: i64,
    to_bar: i64,
    overlap_bars: i64,
    /// In percent.
    volume: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Part {
    Start,
    Middle,
    End,
}

/// A track that the mouse has taken hold of.
pub(crate) struct Held {
    pub row: usize,
    pub part: Part,
    pub from_x: f32,
    /// Beat of the mix under the mouse at the beginning.
    pub from_beat: f64,
    pub map: TempoMap,
    pub before: Vec<Row>,
}

/// The rows after pulling at one of them by some bars. What does not fit is
/// pulled only as far as possible. All later songs move along.
pub(crate) fn moved(
    before: &[Row],
    row: usize,
    part: Part,
    bars: i64,
    maps: &[(&TempoMap, f64)],
) -> Vec<Row> {
    let mut bars = bars;
    while bars != 0 {
        let mut rows = before.to_vec();
        let last = song_bars(maps[row].1, maps[row].0);
        let changed = &mut rows[row];
        match part {
            Part::Start => {
                changed.from_bar += bars;
                changed.overlap_bars -= if row > 0 { bars } else { 0 };
            }
            Part::Middle => changed.overlap_bars -= if row > 0 { bars } else { 0 },
            Part::End => changed.to_bar += bars,
        }
        let possible = changed.from_bar >= 1
            && changed.to_bar <= last.max(before[row].to_bar)
            && changed.from_bar <= changed.to_bar
            && changed.overlap_bars >= 0;
        if possible && fits(&rows, maps) {
            return rows;
        }
        bars -= bars.signum();
    }
    before.to_vec()
}

fn bar(map: &TempoMap) -> f64 {
    map.meters()[0].beats_per_bar()
}

/// Number of whole bars in a song, after its pick-up.
fn bars(song: &Song, map: &TempoMap) -> i64 {
    song_bars(song.duration_s, map)
}

fn song_bars(duration_s: f64, map: &TempoMap) -> i64 {
    let beats = map.beat_at(duration_s) - map.meters()[0].beat;
    ((beats / bar(map) + 0.05).floor() as i64).max(1)
}

impl Row {
    fn whole(song: &Song, map: &TempoMap) -> Self {
        Self {
            song: song.id,
            from_bar: 1,
            to_bar: bars(song, map),
            overlap_bars: DEFAULT_OVERLAP,
            volume: 100,
        }
    }

    fn from_part(part: &MixPart, map: &TempoMap) -> Self {
        let (origin, bar) = (map.meters()[0].beat, bar(map));
        let line = |beat: f64| ((beat - origin) / bar).round() as i64;
        Self {
            song: part.song,
            // The pick-up of the first song counts to its first bar.
            from_bar: line(part.from_beat).max(0) + 1,
            to_bar: line(part.from_beat + part.length_beats),
            overlap_bars: (part.overlap_beats / bar).round() as i64,
            volume: (part.volume * 100.0).round() as i64,
        }
    }

    pub(crate) fn part(&self, map: &TempoMap, is_first: bool) -> MixPart {
        let (origin, bar) = (map.meters()[0].beat, bar(map));
        let from_beat = if is_first && self.from_bar == 1 {
            map.beat_at(0.0).min(origin)
        } else {
            origin + (self.from_bar - 1) as f64 * bar
        };
        MixPart {
            song: self.song,
            from_beat,
            length_beats: origin + self.to_bar as f64 * bar - from_beat,
            overlap_beats: if is_first {
                0.0
            } else {
                self.overlap_bars as f64 * bar
            },
            volume: self.volume as f32 / 100.0,
        }
    }
}

enum Edit {
    Up(usize),
    Remove(usize),
}

impl MixWindow {
    /// Keeps a state for undoing.
    pub(crate) fn remember(&mut self, before: Vec<Row>) {
        if before != self.rows {
            self.undo.push(before);
        }
    }

    /// `false` if there is nothing to undo here.
    pub(crate) fn undo(&mut self) -> bool {
        let before = if self.open { self.undo.pop() } else { None };
        let Some(rows) = before else { return false };
        self.held = None;
        self.rows = rows;
        true
    }

    /// After a change of order a transition may be longer than its songs.
    fn shorten_transitions(&mut self) {
        let length = |row: &Row| row.to_bar - row.from_bar + 1;
        for i in 1..self.rows.len() {
            let most = length(&self.rows[i - 1]).min(length(&self.rows[i])) / 2;
            self.rows[i].overlap_bars = self.rows[i].overlap_bars.min(most);
        }
    }
}

/// Name, stretch and transition of a song.
fn track_head(ui: &mut Ui, i: usize, row: &mut Row, lane: &Lane) -> Option<Edit> {
    let mut edit = None;
    ui.spacing_mut().item_spacing.y = 3.0;
    ui.horizontal(|ui| {
        let bpm = lane.map.bpm_at(lane.duration_s / 2.0);
        ui.weak(format!("{bpm:.0} bpm"));
        if ui
            .add_enabled(i > 0, Button::new("Nach oben").small())
            .clicked()
        {
            edit = Some(Edit::Up(i));
        }
        if ui.small_button("Entfernen").clicked() {
            edit = Some(Edit::Remove(i));
        }
    });
    ui.horizontal(|ui| {
        let label = ui.label("Takt");
        let last = song_bars(lane.duration_s, lane.map).max(row.to_bar);
        let from = DragValue::new(&mut row.from_bar).range(1..=row.to_bar);
        ui.add(from).labelled_by(label.id);
        ui.label("bis");
        ui.add(DragValue::new(&mut row.to_bar).range(row.from_bar..=last));
    });
    if i > 0 {
        ui.horizontal(|ui| {
            let label = ui.label("Übergang");
            let field = DragValue::new(&mut row.overlap_bars)
                .range(0..=128)
                .suffix(" Takte");
            ui.add(field)
                .labelled_by(label.id)
                .on_hover_text("So lange läuft er zusammen mit dem Song davor");
        });
    }
    ui.horizontal(|ui| {
        let label = ui.label("Lautstärke");
        let most = (MixPart::MAX_VOLUME * 100.0) as i64;
        let field = DragValue::new(&mut row.volume).range(0..=most).suffix(" %");
        ui.add(field).labelled_by(label.id);
    });
    edit
}

impl App {
    pub(crate) fn new_mix(&mut self) {
        let songs = self.session.project().songs.values();
        let count = songs.filter(|s| s.mix.is_some()).count();
        self.mixes = MixWindow {
            open: true,
            title: format!("Mix {}", count + 1),
            ..MixWindow::default()
        };
    }

    pub(crate) fn edit_mix(&mut self, id: SongId) {
        let songs = &self.session.project().songs;
        let Some((song, mix)) = songs.get(&id).and_then(|s| Some((s, s.mix.as_ref()?))) else {
            return;
        };
        let row = |part: &MixPart| {
            let map = songs.get(&part.song)?.tempo_map.as_ref()?;
            Some(Row::from_part(part, map))
        };
        let rows: Vec<_> = mix.parts.iter().filter_map(row).collect();
        let missing = mix.parts.len() - rows.len();
        self.mixes = MixWindow {
            open: true,
            title: song.title.clone(),
            rows,
            edits: Some(id),
            ..MixWindow::default()
        };
        if missing > 0 {
            let text = "Songs dieses Mixes fehlen in der Library. Neu gerechnet wäre er ohne sie.";
            self.session.error = Some(text.into());
        }
    }

    /// Offers to pass on the cues of a song to the mixes that contain it.
    pub(crate) fn pass_on_cues(&mut self, ui: &mut Ui, song: SongId) {
        let project = self.session.project();
        let mut mixes: Vec<_> = project
            .mixes_with(song)
            .map(|mix| (mix.title.clone(), mix.id))
            .collect();
        if mixes.is_empty() {
            return;
        }
        mixes.sort();
        let mut chosen = Vec::new();
        ui.menu_button("Cues in Mixe übernehmen", |ui| {
            if mixes.len() > 1 && ui.button("Alle").clicked() {
                chosen = mixes.iter().map(|(_, id)| *id).collect();
            }
            for (title, id) in &mixes {
                if ui.button(format!("In „{title}“")).clicked() {
                    chosen = vec![*id];
                }
            }
        });
        if chosen.is_empty() {
            return;
        }
        let changed = chosen
            .iter()
            .map(|mix| project.mix_with_cues_of(*mix, song));
        match changed.collect::<Result<Vec<_>, _>>() {
            Ok(songs) => {
                let songs = songs.into_iter().map(|s| Command::PutSong(Box::new(s)));
                self.session.execute(Command::Batch(songs.collect()));
            }
            Err(_) => {
                let text = "Der erste Song des Mixes fehlt oder hat kein Tempo.";
                self.session.error = Some(text.into());
            }
        }
    }

    pub(crate) fn mix_window(&mut self, ui: &Ui, top: f32) {
        let mut open = self.mixes.open;
        let mut area = ui.ctx().content_rect();
        // Never over the blackout button.
        area.min.y = top;
        egui::Window::new("Mix")
            .open(&mut open)
            .default_size([(area.width() - 60.0).min(1300.0), 520.0])
            .default_pos([30.0, top + 10.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| self.mix_form(ui));
        // Saving closes it as well.
        self.mixes.open &= open;
    }

    fn mix_form(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let label = ui.label("Titel");
            let title = TextEdit::singleline(&mut self.mixes.title).desired_width(220.0);
            ui.add(title).labelled_by(label.id);
            self.add_song(ui);
            if self.mixes.rows.is_empty() {
                return;
            }
            ui.separator();
            let undo = Button::new("Schritt zurück");
            if ui.add_enabled(!self.mixes.undo.is_empty(), undo).clicked() {
                self.mixes.undo();
            }
            ui.separator();
            let plan = self.planned_mix().ok();
            let duration_s = plan.as_ref().map_or(0.0, Plan::duration_s);
            let playing = self.preview_status().map(|s| s.state) == Some(DeckState::Playing);
            let listen = Button::new(if playing { "Anhalten" } else { "Anhören" });
            let hint = "Spielt den Mix ab der roten Linie, ohne ihn vorher zu rechnen. Klick in \
                        die Spuren setzt die Linie.";
            if let Some(plan) = &plan
                && ui.add(listen).on_hover_text(hint).clicked()
            {
                self.listen(plan);
            }
            ui.separator();
            if ui.button("Größer").clicked() {
                self.mixes.window.zoom(1.5, 0.5, duration_s);
            }
            if ui.button("Kleiner").clicked() {
                self.mixes.window.zoom(1.0 / 1.5, 0.5, duration_s);
            }
            if ui.button("Alles zeigen").clicked() {
                self.mixes.window.show_all();
            }
        });
        ui.add_space(6.0);
        // Without song or tempo there is nothing to play.
        let songs = &self.session.project().songs;
        self.mixes
            .rows
            .retain(|row| songs.get(&row.song).is_some_and(|s| s.tempo_map.is_some()));
        if self.mixes.rows.is_empty() {
            ui.weak("Songs brauchen ein erkanntes Tempo, um hier zu erscheinen.");
            return;
        }
        let Ok(plan) = self.planned_mix() else {
            // For example after the grid of a song was changed.
            let text = "Ein Übergang ist länger als der Song daneben.";
            ui.colored_label(ui.visuals().warn_fg_color, text);
            if ui.button("Übergänge entfernen").clicked() {
                let before = self.mixes.rows.clone();
                self.mixes.rows.iter_mut().for_each(|r| r.overlap_bars = 0);
                self.mixes.remember(before);
            }
            return;
        };
        self.tracks(ui, &plan);
        self.follow_edits(ui, &plan);
        ui.weak(
            "Song ziehen: Übergang länger oder kürzer. Am Rand ziehen: Anfang oder Ende \
             zuschneiden. Strg oder Cmd mit Mausrad: zoomen.",
        );
        ui.separator();
        self.render_row(ui, &plan);
    }

    /// If the player has this mix loaded.
    fn preview_status(&self) -> Option<PlayerStatus> {
        let status = self.player_status();
        (status.song == Some(self.mixes.preview)).then_some(status)
    }

    fn listen(&mut self, plan: &Plan) {
        if self.preview_status().is_some() && self.mixes.heard.as_ref() == Some(&plan.mix) {
            self.session.act(&ShowAction::TogglePlay);
        } else {
            self.load_preview(plan, self.mixes.cursor_s);
            self.session.act(&ShowAction::Play);
        }
    }

    fn load_preview(&mut self, plan: &Plan, position_s: f64) {
        let title = self.mixes.title.trim().to_owned();
        let what = (title, plan.mix.clone(), plan.map.clone());
        let (id, edits) = (self.mixes.preview, self.mixes.edits);
        let position_s = position_s.min(plan.duration_s());
        self.session.listen_to_mix(id, what, edits, position_s);
        self.mixes.heard = Some(plan.mix.clone());
    }

    /// Whatever is changed can be heard as soon as the mouse lets go.
    fn follow_edits(&mut self, ui: &Ui, plan: &Plan) {
        let status = self.preview_status();
        if let Some(position_s) = self.mixes.jump.take()
            && status.is_some()
            && let Some(player) = &mut self.session.control().rig.player
        {
            player.seek(position_s);
        }
        // Once it is there, further changes follow.
        let Some(status) = status.filter(|s| s.state != DeckState::Loading) else {
            return;
        };
        self.mixes.cursor_s = status.position_s;
        let changing = ui.input(|i| i.pointer.any_down()) || ui.ctx().text_edit_focused();
        if !changing && self.mixes.heard.as_ref() != Some(&plan.mix) {
            self.load_preview(plan, status.position_s);
            if status.state == DeckState::Playing {
                self.session.act(&ShowAction::Play);
            }
        }
    }

    fn render_row(&mut self, ui: &mut Ui, plan: &Plan) {
        if let Some(progress) = self.session.mix_progress() {
            ui.horizontal(|ui| {
                ui.add(
                    ProgressBar::new(progress)
                        .desired_width(300.0)
                        .show_percentage(),
                );
                if ui.button("Abbrechen").clicked() {
                    self.session.cancel_mix();
                }
            });
            return;
        }
        let text = if self.mixes.edits.is_some() {
            "Mix neu rechnen"
        } else {
            "Mix erstellen"
        };
        ui.horizontal(|ui| {
            let ready = !self.mixes.title.trim().is_empty();
            if ui.add_enabled(ready, Button::new(text)).clicked() {
                let title = self.mixes.title.trim().to_owned();
                let (mix, map) = (plan.mix.clone(), plan.map.clone());
                self.session.render_mix(title, mix, map, self.mixes.edits);
            }
            ui.label(format!("Länge {}", clock(plan.duration_s())));
        });
        ui.weak(
            "Jeder Song behält sein Tempo, im Übergang gleitet es zum nächsten. Laser-Cues werden \
             übernommen, eigene Cues im Mix bleiben.",
        );
    }

    /// One track per song: its settings at the left, its sound at the right.
    fn tracks(&mut self, ui: &mut Ui, plan: &Plan) {
        for row in &self.mixes.rows {
            self.session.want_loudness(row.song);
        }
        let songs = &self.session.project().songs;
        let lanes: Vec<_> = self
            .mixes
            .rows
            .iter()
            .filter_map(|row| {
                let song = songs.get(&row.song)?;
                Some(Lane {
                    title: &song.title,
                    map: song.tempo_map.as_ref()?,
                    duration_s: song.duration_s,
                    loudness: self.session.loudness(row.song).unwrap_or_default(),
                })
            })
            .collect();
        let height = RULER + LANE * lanes.len() as f32;
        // The rest of the window needs some space as well.
        let most = (ui.available_height() - 90.0).max(RULER + LANE);
        let before = self.mixes.rows.clone();
        let mut edit = None;
        ScrollArea::vertical().max_height(most).show(ui, |ui| {
            let size = Vec2::new(ui.available_width(), height);
            let (all, _) = ui.allocate_exact_size(size, Sense::hover());
            let (heads, area) = all.split_left_right_at_x(all.left() + HEAD);
            for (i, lane) in lanes.iter().enumerate() {
                let head = lane_rect(heads, i).shrink2(Vec2::new(4.0, 2.0));
                let builder = UiBuilder::new().id_salt(i).max_rect(head);
                ui.scope_builder(builder, |ui| {
                    let row = &mut self.mixes.rows[i];
                    edit = edit.take().or(track_head(ui, i, row, lane));
                });
            }
            self.mixes.lanes(ui, area, plan, &lanes);
        });
        let maps: Vec<_> = lanes.iter().map(|l| (l.map, l.duration_s)).collect();
        if self.mixes.held.is_none() && !fits(&self.mixes.rows, &maps) {
            self.mixes.rows.clone_from(&before);
        }
        match edit {
            Some(Edit::Up(i)) => self.mixes.rows.swap(i, i - 1),
            Some(Edit::Remove(i)) => drop(self.mixes.rows.remove(i)),
            None => {}
        }
        if edit.is_some() {
            self.mixes.shorten_transitions();
        }
        if self.mixes.held.is_none() && self.mixes.rows != before {
            self.mixes.remember(before);
        }
    }

    fn planned_mix(&self) -> Result<Plan, ModelError> {
        let songs = &self.session.project().songs;
        let map = |row: &Row| {
            let map = songs.get(&row.song).and_then(|s| s.tempo_map.as_ref());
            map.ok_or(ModelError::NotFound("song"))
        };
        let rows = &self.mixes.rows;
        let maps: Vec<_> = rows.iter().map(map).collect::<Result<_, _>>()?;
        let parts = rows.iter().zip(&maps).enumerate();
        let mix = Mix {
            parts: parts.map(|(i, (row, map))| row.part(map, i == 0)).collect(),
        };
        Ok(Plan {
            map: mix.tempo_map(&maps)?,
            starts: mix.starts(&maps),
            mix,
        })
    }

    fn add_song(&mut self, ui: &mut Ui) {
        let songs = self.session.project().songs.values();
        // A mix within a mix would follow no change of its songs.
        let mut songs: Vec<_> = songs
            .filter(|s| s.mix.is_none())
            .filter_map(|s| Some((s, s.tempo_map.as_ref()?)))
            .collect();
        songs.sort_by(|a, b| a.0.title.cmp(&b.0.title));
        ComboBox::from_id_salt("add to mix")
            .selected_text("+ Song hinzufügen")
            .width(200.0)
            .show_ui(ui, |ui| {
                for (song, map) in songs {
                    if ui.selectable_label(false, &song.title).clicked() {
                        let mut row = Row::whole(song, map);
                        // Short songs get by with a shorter transition.
                        let before = self
                            .mixes
                            .rows
                            .last()
                            .map_or(row.to_bar, |r| r.to_bar - r.from_bar + 1);
                        row.overlap_bars = DEFAULT_OVERLAP.min(before / 2).min(row.to_bar / 2);
                        let before = self.mixes.rows.clone();
                        self.mixes.rows.push(row);
                        self.mixes.remember(before);
                        self.mixes.window.show_all();
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;

    use super::*;
    use crate::session::Session;
    use crate::timeline::tests::{wait, write_clicks};
    use crate::ui::tests::{click, harness};

    fn song<'a>(h: &'a Harness<'_, App>, title: &str) -> &'a Song {
        let mut songs = h.state().session.project().songs.values();
        songs.find(|s| s.title == title).unwrap()
    }

    #[test]
    fn songs_are_moved_and_trimmed_as_far_as_they_fit() {
        // 100 s at 120 bpm are 50 bars.
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let maps = [(&map, 100.0); 3];
        let row = Row {
            song: SongId::new(),
            from_bar: 1,
            to_bar: 50,
            overlap_bars: 8,
            volume: 100,
        };
        let rows = [row; 3];
        let pull = |part, bars| moved(&rows, 1, part, bars, &maps)[1];
        let expect = |from_bar, to_bar, overlap_bars| Row {
            from_bar,
            to_bar,
            overlap_bars,
            ..row
        };
        assert_eq!(pull(Part::Middle, 3), expect(1, 50, 5));
        assert_eq!(pull(Part::Middle, -3), expect(1, 50, 11));
        assert_eq!(pull(Part::Middle, 30), expect(1, 50, 0), "no gap");
        assert_eq!(
            pull(Part::Middle, -99),
            expect(1, 50, 42),
            "8 bars are taken"
        );
        assert_eq!(pull(Part::Start, 5), expect(6, 50, 3), "its end stays");
        assert_eq!(pull(Part::Start, -5), row);
        assert_eq!(pull(Part::End, -10), expect(1, 40, 8));
        assert_eq!(pull(Part::End, -99), expect(1, 16, 8));
        assert_eq!(pull(Part::End, 10), row);
        assert_eq!(moved(&rows, 0, Part::Middle, 5, &maps), rows);
        assert_eq!(moved(&rows, 0, Part::Start, 5, &maps)[0].overlap_bars, 8);
    }

    #[test]
    fn mix_becomes_a_song_and_can_be_changed() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness();
        h.state_mut().session = Session::open(&dir.path().join("library.sqlite"));
        let files: Vec<_> = ["A.wav", "B.wav"].map(|n| dir.path().join(n)).into();
        files.iter().for_each(|f| write_clicks(f));
        h.state_mut().session.import(files);
        wait(&mut h, |app| {
            let songs = &app.session.project().songs;
            songs.len() == 2 && app.session.analyses_left() == 0
        });
        // A cue in the second song.
        let shape = *h.state().session.project().shapes.keys().next().unwrap();
        let b = song(&h, "B").id;
        let cue = core_model::LaserCue::new(shape, 8.0, 4.0);
        let session = &mut h.state_mut().session;
        session.execute(Command::PutCue { song: b, cue });

        click(&mut h, "+ Mix erstellen");
        for title in ["A", "B"] {
            let row = {
                let song = song(&h, title);
                Row::whole(song, song.tempo_map.as_ref().unwrap())
            };
            h.state_mut().mixes.rows.push(Row {
                overlap_bars: 2,
                ..row
            });
            h.run_steps(2);
        }
        // The second song is pulled one bar to the right and back again.
        let plan = h.state().planned_mix().unwrap();
        let area = h.state().mixes.area;
        let at = |beat: f64| {
            let part = plan.map.time_at(beat) / (plan.duration_s() * 1.03);
            let x = area.left() + area.width() * part as f32;
            egui::pos2(x, lane_rect(area, 1).center().y)
        };
        let middle = plan.starts[1] + 16.0;
        h.drag_at(at(middle));
        h.run_steps(2);
        h.hover_at(at(middle + 2.0));
        h.run_steps(2);
        h.drop_at(at(middle + 4.0));
        h.run_steps(3);
        assert_eq!(h.state().mixes.rows[1].overlap_bars, 1);
        assert!(h.state().mixes.held.is_none());
        click(&mut h, "Schritt zurück");
        assert_eq!(h.state().mixes.rows[1].overlap_bars, 2);
        // It can be heard at once, from where the line is.
        let (player, mut output) = audio_engine::AudioPlayer::manual(48_000);
        h.state().session.control().rig.player = Some(player);
        h.state_mut().mixes.cursor_s = 10.0;
        click(&mut h, "Anhören");
        let state = |app: &App| app.preview_status().map(|s| s.state);
        wait(&mut h, |app| state(app) == Some(DeckState::Playing));
        let mut loudest = |h: &mut Harness<'_, App>| {
            let before = h.state().player_status().position_s;
            let start = std::time::Instant::now();
            loop {
                let sound = output.render(4800, 0.0);
                h.run_steps(2);
                if h.state().player_status().position_s > before + 0.5 {
                    let samples = sound.as_flattened().iter();
                    return samples.fold(0.0f32, |max, s| max.max(s.abs()));
                }
                assert!(start.elapsed().as_secs() < 20, "it does not play");
            }
        };
        let mut most = 0.0f32;
        for _ in 0..3 {
            most = most.max(loudest(&mut h));
        }
        assert!(most > 0.2, "{most}");
        let before_s = h.state().player_status().position_s;
        assert!((11.0..14.0).contains(&before_s), "{before_s}");
        // A change is heard at the same place.
        h.state_mut().mixes.rows[0].volume = 0;
        h.run_steps(2);
        wait(&mut h, |app| state(app) == Some(DeckState::Playing));
        loudest(&mut h);
        assert_eq!(loudest(&mut h), 0.0);
        let after_s = h.state().player_status().position_s;
        assert!((before_s..before_s + 3.0).contains(&after_s), "{after_s}");
        h.state_mut().mixes.rows[0].volume = 100;
        click(&mut h, "Anhalten");
        assert_eq!(h.state().session.project().songs.len(), 2);

        click(&mut h, "Mix erstellen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        assert_eq!(h.state().session.error, None);
        let mix = song(&h, "Mix 1").clone();
        // Twice 20 s with two bars of 2 s together, less incomplete bars.
        assert!((32.0..37.0).contains(&mix.duration_s), "{}", mix.duration_s);
        let start = mix.duration_s - 20.0;
        let map = mix.tempo_map.as_ref().unwrap();
        let cue_s = map.time_at(mix.cues[0].start_beat);
        assert!(cue_s > start && cue_s < start + 8.0, "{cue_s}");

        // The cue gets longer in the song and then in the mix.
        let mut cue = song(&h, "B").cues[0].clone();
        cue.length_beats = 6.0;
        h.state_mut()
            .session
            .execute(Command::PutCue { song: b, cue });
        let load = core_model::ShowAction::Load { song: b };
        h.state_mut().mixes.open = false;
        let (player, _output) = audio_engine::AudioPlayer::manual(48_000);
        h.state().session.control().rig.player = Some(player);
        h.state_mut().session.act(&load);
        h.run_steps(3);
        click(&mut h, "Cues in Mixe übernehmen");
        click(&mut h, "In „Mix 1“");
        assert_eq!(song(&h, "Mix 1").cues[0].length_beats, 6.0);

        // Changed, with a cue of its own that has to stay.
        let own = core_model::LaserCue::new(shape, 1.0, 1.0);
        let put = Command::PutCue {
            song: mix.id,
            cue: own.clone(),
        };
        h.state_mut().session.execute(put);
        h.state_mut().edit_mix(mix.id);
        h.run_steps(2);
        assert_eq!(h.state().mixes.rows.len(), 2);
        assert_eq!(h.state().mixes.rows[1].overlap_bars, 2);
        click(&mut h, "Mix neu rechnen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        let again = song(&h, "Mix 1");
        assert_eq!(again.id, mix.id);
        assert_eq!(again.duration_s, mix.duration_s);
        assert_eq!(again.cues.len(), 2);
        assert!(again.cues.contains(&own));
        assert_ne!(again.audio_file, mix.audio_file);

        // The old file goes with the next start, the new one stays.
        let (old, new) = (mix.audio_file, again.audio_file.clone());
        h.state_mut().session = Session::unsaved("Test.");
        assert!(old.exists());
        h.state_mut().session = Session::open(&dir.path().join("library.sqlite"));
        assert!(!old.exists() && new.exists());
    }
}
