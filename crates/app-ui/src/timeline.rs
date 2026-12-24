//! Sound of the loaded song with its beats, and the corrections to them.

use audio_engine::DeckState;
use core_model::{AnalysisState, Command, ModelError, Song, SongId, StemMix, TempoMap};
use eframe::egui::{
    Align2, Button, Color32, ComboBox, CursorIcon, DragValue, FontId, Painter, Panel, Rect,
    Response, Sense, Stroke, Ui, Vec2, lerp, pos2, remap,
};

use crate::analysis::Loudness;
use crate::cues::Lanes;
use crate::stems;
use crate::ui::App;

const SOUND: Color32 = Color32::from_rgb(70, 110, 150);
const BAR: Color32 = Color32::from_rgb(200, 200, 200);
const BEAT: Color32 = Color32::from_rgb(95, 95, 95);
pub(crate) const PLAYHEAD: Color32 = Color32::from_rgb(255, 90, 60);
/// How close to a beat line the mouse has to be to take hold of it.
const GRIP: f32 = 6.0;
const NUDGE_S: f64 = 0.005;

pub struct Timeline {
    /// Seconds across the whole width.
    span_s: f64,
    /// Time in the middle; `None` follows the playback.
    centre_s: Option<f64>,
    editing: bool,
    song: Option<SongId>,
    /// Beat held with the mouse, and how far beside its line it was taken.
    held: Option<(f64, f32)>,
    /// Edit in progress. Becomes one undo step when mouse and keyboard let go.
    draft: Option<TempoMap>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            span_s: 12.0,
            centre_s: None,
            editing: false,
            song: None,
            held: None,
            draft: None,
        }
    }
}

impl Timeline {
    /// Time at the left edge. While following, most of what is visible is still
    /// to come.
    fn left_s(&self, position_s: f64) -> f64 {
        match self.centre_s {
            Some(centre_s) => centre_s - self.span_s / 2.0,
            None => position_s - self.span_s / 5.0,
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
                editing: self.timeline.editing,
                song: status.song,
                ..Timeline::default()
            };
        }
        let song = status.song.and_then(|id| {
            let song = self.session.project().songs.get(&id)?;
            Some(song.clone())
        });
        let Some(song) = song else { return };
        // The stems below each other need more height, which is remembered apart.
        let has_stems = |song| self.session.loudness(song).is_some_and(|l| l.has_stems());
        let (id, height, range) = match self.stem_lanes.open && has_stems(song.id) {
            true => ("stem timeline", 360.0, 260.0..=600.0),
            false => ("timeline", 190.0, 130.0..=500.0),
        };
        // Every interface has its own cues, and with them the timeline grows.
        let interfaces = self.interfaces();
        let more = 32.0 * interfaces.len().saturating_sub(1).min(4) as f32;
        Panel::bottom((id, interfaces.len()))
            .resizable(true)
            .default_size(height + more)
            .size_range(range)
            .show(ui, |ui| {
                ui.add_space(4.0);
                let map = self.timeline.draft.clone().or(song.tempo_map.clone());
                self.grid_row(ui, &song, map.as_ref(), status.position_s);
                if map.is_some() {
                    self.cue_row(ui, &song);
                }
                let loudness = self.session.loudness(song.id).unwrap_or_default();
                let playing = status.state == DeckState::Playing;
                // The cues have their own place below the sound.
                let (whole, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                let lanes_of_cues = Lanes::new(&interfaces, &song);
                let names = map.as_ref().map_or(0.0, |_| lanes_of_cues.names_width());
                let (names, all) = whole.split_left_right_at_x(whole.left() + names);
                let lane = map.as_ref().map_or(0.0, |_| lanes_of_cues.height());
                let (rect, lane) = all.split_top_bottom_at_y(
                    (all.bottom() - lane)
                        .max(all.top() + 50.0)
                        .min(all.bottom()),
                );
                let sense = Sense::click_and_drag();
                let sound = ui.interact(rect, ui.scope_id().with("sound"), sense);
                let cues = ui.interact(lane, ui.scope_id().with("cues"), sense);
                let view = self.timeline.view(rect, status.position_s);
                let lanes = map
                    .as_ref()
                    .filter(|_| self.stem_lanes.open && loudness.has_stems());
                let taken =
                    lanes.is_some_and(|map| self.edit_curves(ui, &sound, &view, &song, map));
                if !taken {
                    self.point(ui, &sound, &view, map.as_ref());
                }
                let top = self.scroll_lanes(&cues, &lanes_of_cues);
                if let Some(map) = &map {
                    self.cue_lane(ui, &cues, (&lanes_of_cues, top), &view, &song, map);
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
                let map = self.timeline.draft.as_ref().or(map.as_ref());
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
                }
                let playhead = view.x(status.position_s);
                painter.vline(playhead, all.y_range(), Stroke::new(2.0, PLAYHEAD));
            });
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
            let Some(map) = map else {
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
            ui.toggle_value(&mut self.timeline.editing, "Raster bearbeiten");
            // A hair in front of a beat counts as the beat, also at the very beginning.
            let at = map.bar_at(map.beat_at(position_s) + 0.02);
            let at = at.map_or("Auftakt".to_owned(), |at| {
                format!("Takt {}.{}", at.bar + 1, at.beat_in_bar as u32 + 1)
            });
            ui.monospace(at);
            if self.timeline.editing {
                self.grid_tools(ui, song, map, position_s);
            } else {
                ui.label(format!("{:.2} bpm", map.bpm_at(position_s)));
            }
            if self.timeline.centre_s.is_some() && ui.button("Zur Wiedergabe").clicked() {
                self.timeline.centre_s = None;
            }
            let loudness = self.session.loudness(song.id);
            if loudness.is_some_and(|l| l.has_stems()) {
                ui.separator();
                stems::legend(ui);
                self.stem_lane_tools(ui);
            }
        });
    }

    fn grid_tools(&mut self, ui: &mut Ui, song: &Song, map: &TempoMap, position_s: f64) {
        let id = song.id;
        let mut bpm = map.bpm_at(position_s);
        if map.markers().len() == 1 {
            let field = DragValue::new(&mut bpm)
                .range(20.0..=400.0)
                .speed(0.02)
                .fixed_decimals(2)
                .suffix(" bpm");
            if ui.add(field).changed() {
                self.edit_grid(map.steady(Some(bpm)));
            }
        } else {
            ui.label(format!("{bpm:.2} bpm"));
            let hint =
                "Ein einziges Tempo für den ganzen Song, richtig für fast alle elektronische Musik";
            if ui.button("Festes Tempo").on_hover_text(hint).clicked() {
                self.set_grid(id, map.steady(None));
            }
        }
        for (text, factor) in [("Tempo ÷2", 0.5), ("Tempo ×2", 2.0)] {
            if ui.button(text).clicked() {
                self.put_song(song.with_tempo_times(factor));
            }
        }
        let hint = "Der Schlag an der aktuellen Stelle wird die Eins im Takt";
        if ui.button("Eins hier").on_hover_text(hint).clicked() {
            self.put_song(song.with_one_at(position_s));
        }
        for (text, seconds) in [("−5 ms", -NUDGE_S), ("+5 ms", NUDGE_S)] {
            let button = ui.button(text).on_hover_text("Ganzes Raster verschieben");
            if button.clicked() {
                self.set_grid(id, map.moved(seconds));
            }
        }
        let mut beats = map.meters()[0].numerator;
        let before = beats;
        ComboBox::from_id_salt("meter")
            .width(50.0)
            .selected_text(format!("{beats}/{}", map.meters()[0].denominator))
            .show_ui(ui, |ui| {
                for n in 2..=7 {
                    ui.selectable_value(&mut beats, n, format!("{n}/4"));
                }
            });
        if beats != before {
            self.set_grid(id, map.with_bars_of(beats));
        }
        let again = Button::new("Neu erkennen");
        if ui
            .add_enabled(!self.session.is_analyzing(id), again)
            .clicked()
        {
            self.session.find_tempo_again(id);
        }
    }

    fn set_grid(&mut self, song: SongId, map: Result<TempoMap, ModelError>) {
        match map {
            Ok(map) => self.session.execute(Command::SetTempoMap {
                song,
                tempo_map: Some(map),
            }),
            Err(error) => self.session.error = Some(error.to_string()),
        }
    }

    fn put_song(&mut self, song: Result<Song, ModelError>) {
        match song {
            Ok(song) => self.session.execute(Command::PutSong(Box::new(song))),
            Err(error) => self.session.error = Some(error.to_string()),
        }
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
        let holding =
            self.timeline.held.is_some() || self.cues.is_holding() || self.stem_lanes.is_holding();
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
                timeline.span_s = (timeline.span_s / zoom).clamp(0.5, longest);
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
        if moved {
            let centre = from_s + timeline.span_s / 2.0;
            timeline.centre_s = Some(centre.clamp(0.0, duration_s));
        } else if playing && !self.stem_lanes.open && response.double_clicked() {
            timeline.centre_s = None;
        }
    }

    /// Jumping in the song, and moving beats while editing.
    fn point(&mut self, ui: &Ui, response: &Response, view: &View, map: Option<&TempoMap>) {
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
            && let (Some((beat, beside)), Some(map)) = (self.timeline.held, map)
            && let Some(pointer) = response.interact_pointer_pos()
        {
            self.edit_grid(map.with_beat_at(beat, view.time(pointer.x - beside)));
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
        match at {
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
    use core_model::ShowAction;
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
        click(&mut h, "Raster bearbeiten");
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

    #[test]
    fn dragging_a_beat_is_one_undo_step() {
        let (mut h, _dir) = with_song();
        let before = map(&h);
        click(&mut h, "Raster bearbeiten");
        // Position 0 is at a fifth of the picture, which spans 12 s.
        let below = h.get_by_label("Raster bearbeiten").rect().bottom() + 40.0;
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
