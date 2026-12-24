//! Window for the parts of the loaded song: separating them, and mixing them
//! while it plays.

use audio_engine::StemPlay;
use core_model::{Command, Song, SongId, Stem, StemCurve, StemMix};
use eframe::egui::{self, Button, Color32, Grid, Painter, ProgressBar, Slider, Stroke, Ui};

use crate::analysis::Loudness;
use crate::separation::Step;
use crate::ui::App;

#[derive(Default)]
pub struct StemWindow {
    open: bool,
    /// Already heard, but not yet an undo step.
    draft: Option<(SongId, StemEdit)>,
}

/// What can be changed about the stems of a song.
#[derive(Debug, Clone, PartialEq)]
pub struct StemEdit {
    pub mix: StemMix,
    pub curves: Vec<StemCurve>,
}

impl StemEdit {
    fn of(song: &Song) -> Self {
        Self {
            mix: song.stem_mix,
            curves: song.stem_curves.clone(),
        }
    }
}

/// Drums, vocals and instruments as on the players that show rekordbox stems; the
/// bass has none there.
pub fn colour(stem: Stem) -> Color32 {
    match stem {
        Stem::Drums => Color32::from_rgb(70, 140, 255),
        Stem::Bass => Color32::from_rgb(255, 180, 40),
        Stem::Vocals => Color32::from_rgb(70, 210, 100),
        Stem::Other => Color32::from_rgb(235, 80, 80),
    }
}

/// Draws one moment of the sound around `middle`, with the stems over each other
/// in their colours. The quieter ones are in front, so that all can be seen.
pub fn draw_moment(
    painter: &Painter,
    (x, middle, half): (f32, f32, f32),
    loudness: &Loudness,
    (from_s, to_s): (f64, f64),
    gain: impl Fn(Stem) -> f32,
    plain: Color32,
) {
    let line = |peak: f32, colour| {
        let height = (peak * half).clamp(0.5, half);
        let stroke = Stroke::new(1.0, colour);
        painter.vline(x, middle - height..=middle + height, stroke);
    };
    let Some(peaks) = loudness.stems(from_s, to_s) else {
        line(loudness.peak(from_s, to_s) * gain(Stem::Other), plain);
        return;
    };
    let mut stems = Stem::ALL.map(|stem| (stem, 0.0));
    for ((stem, peak), loud) in stems.iter_mut().zip(peaks) {
        *peak = loud * gain(*stem);
    }
    stems.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (stem, peak) in stems {
        if peak > 0.004 {
            line(peak, colour(stem));
        }
    }
}

/// Which colour is which.
pub fn legend(ui: &mut Ui) {
    for stem in Stem::ALL {
        ui.colored_label(colour(stem), name(stem));
    }
}

pub fn name(stem: Stem) -> &'static str {
    match stem {
        Stem::Drums => "Drums",
        Stem::Bass => "Bass",
        Stem::Vocals => "Gesang",
        Stem::Other => "Rest",
    }
}

fn filter_name(value: f64) -> String {
    let percent = (value.abs() * 100.0).round();
    match value {
        v if v < 0.0 => format!("Tiefen {percent} %"),
        v if v > 0.0 => format!("Höhen {percent} %"),
        _ => "aus".into(),
    }
}

impl App {
    pub(crate) fn stem_button(&mut self, ui: &mut Ui) {
        if ui.selectable_label(self.stems.open, "Stems").clicked() {
            self.stems.open = !self.stems.open;
        }
    }

    pub(crate) fn separate(&mut self, song: SongId) {
        self.stems.open = true;
        self.session.separate(song);
    }

    /// The window never covers the blackout button, which ends at `top`.
    pub(crate) fn stem_window(&mut self, ui: &Ui, top: f32) {
        let mut open = self.stems.open;
        let mut area = ui.ctx().content_rect();
        area.min.y = top;
        egui::Window::new("Stems")
            .open(&mut open)
            .default_width(520.0)
            .default_pos([260.0, top + 20.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| self.stem_form(ui));
        self.stems.open = open;
    }

    fn stem_form(&mut self, ui: &mut Ui) {
        let status = self.player_status();
        let songs = &self.session.project().songs;
        if let Some(song) = status.song.and_then(|id| songs.get(&id)).cloned() {
            ui.strong(&song.title);
            if status.has_stems {
                self.strips(ui, &song);
            } else if self.session.stems_of(&song).is_some() {
                ui.label("Die Stems sind fertig. Zum Mischen den Song neu laden.");
            } else if self.session.separation.step(song.id).is_none() {
                ui.label("Trennt den Song in Drums, Bass, Gesang und den Rest.");
                ui.weak(
                    "Beim ersten Mal wird dafür einmalig ein Modell von Meta geladen (84 MB). \
                     Die Songs bleiben auf diesem Computer.",
                );
                if ui.button("Song in Stems trennen").clicked() {
                    self.session.separate(song.id);
                }
            }
        } else {
            ui.label("Zum Mischen einen Song laden.");
        }
        self.separations(ui);
    }

    fn separations(&mut self, ui: &mut Ui) {
        if self.session.separation.left() == 0 {
            return;
        }
        ui.separator();
        let songs = self.session.project().songs.values();
        let mut steps: Vec<_> = songs
            .filter_map(|s| Some((s.id, s.title.clone(), self.session.separation.step(s.id)?)))
            .collect();
        steps.sort_by(|a, b| {
            let waits = |step| step == Step::Waiting;
            (waits(a.2), &a.1).cmp(&(waits(b.2), &b.1))
        });
        for (id, title, step) in steps {
            ui.horizontal(|ui| {
                let (share, text) = match step {
                    Step::Waiting => (0.0, "wartet".to_owned()),
                    Step::Download(share) => (
                        share,
                        format!("Modell wird geladen, {:.0} %", share * 100.0),
                    ),
                    Step::Separate(share) => {
                        (share, format!("wird getrennt, {:.0} %", share * 100.0))
                    }
                };
                ui.add(ProgressBar::new(share).desired_width(230.0).text(text));
                if ui.button("Abbrechen").clicked() {
                    self.session.separation.cancel(id);
                }
                ui.label(title);
            });
        }
        ui.checkbox(
            &mut self.session.separation.all_cores,
            "Alle Prozessorkerne nutzen",
        )
        .on_hover_text(
            "Aus: dauert länger, lässt den Computer aber frei. Gilt ab dem nächsten Song.",
        );
    }

    /// As it is heard at the moment.
    pub(crate) fn stem_edit(&self, song: &Song) -> StemEdit {
        match &self.stems.draft {
            Some((id, edit)) if *id == song.id => edit.clone(),
            _ => StemEdit::of(song),
        }
    }

    /// Heard at once. An undo step follows when mouse and keyboard let go.
    pub(crate) fn set_stem_edit(&mut self, song: &Song, edit: StemEdit) {
        let play = StemPlay::new(edit.mix, &edit.curves, song.tempo_map.as_ref());
        if let Some(player) = &mut self.session.control().rig.player {
            player.set_stems(song.id, &play);
        }
        self.stems.draft = Some((song.id, edit));
    }

    fn strips(&mut self, ui: &mut Ui, song: &Song) {
        let before = self.stem_edit(song);
        let mut edit = before.clone();
        let mix = &mut edit.mix;
        Grid::new("stems").striped(true).show(ui, |ui| {
            for head in ["", "", "", "Lautstärke", "Filter"] {
                ui.strong(head);
            }
            ui.end_row();
            for stem in Stem::ALL {
                let level = mix.get_mut(stem);
                let label = ui.colored_label(colour(stem), name(stem));
                ui.toggle_value(&mut level.mute, "Mute");
                ui.toggle_value(&mut level.solo, "Solo");
                let volume = Slider::new(&mut level.volume, 0.0..=1.0)
                    .custom_formatter(|v, _| format!("{:.0} %", v * 100.0))
                    .custom_parser(|text| {
                        let number = text.trim_end_matches('%').trim();
                        number.parse::<f64>().ok().map(|v| v / 100.0)
                    });
                ui.add(volume).labelled_by(label.id);
                let filter = Slider::new(&mut level.filter, -1.0..=1.0)
                    .custom_formatter(|v, _| filter_name(v));
                let hint = "Links bleiben nur die Tiefen, rechts nur die Höhen. Doppelklick: aus.";
                let filter = ui.add(filter).labelled_by(label.id).on_hover_text(hint);
                // The middle has to be easy to hit.
                if filter.double_clicked() || level.filter.abs() < 0.04 {
                    level.filter = 0.0;
                }
                ui.end_row();
            }
        });
        let original = StemEdit {
            mix: StemMix::default(),
            curves: Vec::new(),
        };
        if !edit.curves.is_empty() {
            ui.weak("Dazu kommen die Kurven aus der Timeline.");
        }
        let reset = Button::new("Alles wie im Original");
        if ui.add_enabled(edit != original, reset).clicked() {
            edit = original;
        }
        if edit != before {
            self.set_stem_edit(song, edit);
        }
    }

    /// Makes an undo step of what was changed.
    pub(crate) fn commit_stems(&mut self) {
        let Some((id, edit)) = self.stems.draft.take() else {
            return;
        };
        let song = self.session.project().songs.get(&id);
        if let Some(song) = song.filter(|s| StemEdit::of(s) != edit) {
            let song = Song {
                stem_mix: edit.mix,
                stem_curves: edit.curves,
                ..song.clone()
            };
            self.session.execute(Command::PutSong(Box::new(song)));
        }
    }
}

#[cfg(test)]
mod tests {
    use audio_engine::DeckState;
    use core_model::{ShowAction, TempoMap};
    use eframe::egui::Vec2;
    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::player::tests::{wait, with_song};
    use crate::separation::tests::pretend;
    use crate::ui::tests::click;

    #[test]
    fn song_is_separated_and_mixed() {
        let (mut h, mut output, id) = with_song();
        let dir = tempfile::tempdir().unwrap();
        let session = &mut h.state_mut().session;
        session.keep_stems_beside(&dir.path().join("library.sqlite"));
        session.separation.work = pretend;
        session.act(&ShowAction::Load { song: id });
        wait(&mut h, |app| app.player_status().state == DeckState::Paused);
        click(&mut h, "Stems");
        click(&mut h, "Song in Stems trennen");
        // The song is loaded again by itself.
        wait(&mut h, |app| app.player_status().has_stems);
        assert_eq!(h.state().session.error, None);

        let mix = |app: &App| app.session.project().songs[&id].stem_mix;
        let mut loudest = |app: &mut App| {
            // What was heard before fades out first.
            app.session.act(&ShowAction::Pause);
            output.render(4800, 0.0);
            app.session.act(&ShowAction::ReturnToStart);
            app.session.act(&ShowAction::Play);
            let sound = output.render(48_000, 0.0);
            let samples = sound.as_flattened().iter();
            samples.fold(0.0f32, |max, s| max.max(s.abs()))
        };
        assert!(loudest(h.state_mut()) > 0.5);
        wait(&mut h, |app| app.session.loudness(id).is_some());
        let stems = h.state().session.loudness(id).unwrap().stems(0.0, 9.0);
        let [drums, bass, vocals, other] = stems.unwrap();
        assert!(drums > 0.5 && bass + vocals + other < 0.01);
        h.get_all_by_label("Mute").next().unwrap().click();
        h.run_steps(3);
        assert!(mix(h.state()).drums.mute);
        assert!(loudest(h.state_mut()) < 0.001);
        h.state_mut().session.undo();
        assert_eq!(mix(h.state()), StemMix::default());
        assert!(loudest(h.state_mut()) > 0.5);
        h.state_mut().session.redo();
        assert!(loudest(h.state_mut()) < 0.001);
        click(&mut h, "Alles wie im Original");
        assert_eq!(mix(h.state()), StemMix::default());
    }

    #[test]
    fn curve_is_drawn_into_the_timeline() {
        let (mut h, mut output, id) = with_song();
        let dir = tempfile::tempdir().unwrap();
        let session = &mut h.state_mut().session;
        session.keep_stems_beside(&dir.path().join("library.sqlite"));
        session.separation.work = pretend;
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        session.execute(Command::SetTempoMap {
            song: id,
            tempo_map: Some(map),
        });
        session.act(&ShowAction::Load { song: id });
        wait(&mut h, |app| app.player_status().state == DeckState::Paused);
        click(&mut h, "Stems");
        click(&mut h, "Song in Stems trennen");
        wait(&mut h, |app| app.player_status().has_stems);
        wait(&mut h, |app| {
            app.session.loudness(id).is_some_and(|l| l.has_stems())
        });
        // The window has the same name as the button that closes it.
        h.get_all_by_label("Stems").next().unwrap().click();
        h.run_steps(3);
        click(&mut h, "Stems einzeln");

        // The picture spans 12 s with position 0 at a fifth, a beat lasts 0.5 s.
        let area = h.state().stem_lanes.area;
        let place = |beat: f32, value: f32| {
            let drums = crate::stem_lanes::lane(area, 0).shrink2(Vec2::new(0.0, 5.0));
            let x = drums.left() + drums.width() * (0.2 + beat * 0.5 / 12.0);
            egui::pos2(x, drums.bottom() - drums.height() * value)
        };
        let curve = |app: &App| {
            let curves = &app.session.project().songs[&id].stem_curves;
            let points = curves.first().map(|c| c.points.clone());
            let points = points.unwrap_or_default().into_iter();
            points.map(|p| (p.beat, p.value)).collect::<Vec<_>>()
        };
        // Every step of the test takes a quarter of a second.
        h.ctx
            .options_mut(|o| o.input_options.max_double_click_delay = 1.0);
        for at in [place(0.0, 1.0), place(1.1, 0.0)] {
            for _ in 0..2 {
                h.drag_at(at);
                h.drop_at(at);
            }
            h.run_steps(10);
        }
        assert_eq!(curve(h.state()), [(0.0, 1.0), (1.0, 0.0)]);
        assert_eq!(h.state().player_status().position_s, 0.0);

        // The click of the song comes at beat 2, where nothing is left now.
        let mut loudest = |app: &mut App| {
            app.session.act(&ShowAction::Pause);
            output.render(4800, 0.0);
            app.session.act(&ShowAction::ReturnToStart);
            app.session.act(&ShowAction::Play);
            let sound = output.render(60_000, 0.0);
            app.session.act(&ShowAction::Pause);
            output.render(4800, 0.0);
            app.session.act(&ShowAction::ReturnToStart);
            output.render(10, 0.0);
            let samples = sound.as_flattened().iter();
            samples.fold(0.0f32, |max, s| max.max(s.abs()))
        };
        assert!(loudest(h.state_mut()) < 0.001);
        h.run_steps(3);

        let (from, to) = (place(1.0, 0.0), place(4.0, 0.0));
        h.drag_at(from);
        h.step();
        for i in 1..=4 {
            h.hover_at(from + (to - from) * (i as f32 / 4.0));
            h.step();
        }
        h.drop_at(to);
        h.run_steps(3);
        assert_eq!(curve(h.state()), [(0.0, 1.0), (4.0, 0.0)]);
        let half = loudest(h.state_mut());
        assert!((0.2..0.6).contains(&half), "{half}");
        click(&mut h, "Rückgängig");
        assert_eq!(curve(h.state()), [(0.0, 1.0), (1.0, 0.0)]);
    }

    #[test]
    fn filter_says_what_it_leaves() {
        assert_eq!(filter_name(-0.5), "Tiefen 50 %");
        assert_eq!(filter_name(0.25), "Höhen 25 %");
        assert_eq!(filter_name(0.0), "aus");
    }
}
