//! Show mode: only what a running show needs. Everything that is stored is locked,
//! so that nobody changes it by accident.

use audio_engine::DeckState;
use core_model::{Shelf, ShowAction, SongId};
use eframe::egui::{
    self, Align, Button, Color32, Layout, Panel, RichText, ScrollArea, Sense, Ui, Vec2, pos2,
};

use crate::player::shelf_name;
use crate::ui::App;

/// How long the button has to be held to unlock, so that a stray click does not.
const HOLD_S: f64 = 1.5;
const FRAME: Color32 = Color32::from_rgb(255, 200, 60);

#[derive(Default)]
pub struct ShowMode {
    /// When the button to leave was pressed, in the time of the window.
    pressed_s: Option<f64>,
}

impl App {
    pub(crate) fn show_mode_button(&mut self, ui: &mut Ui) {
        let hint = "Sperrt Cues, Raster, Timecode und alle Einstellungen. Laden, Play/Pause, \
                    Blackout, MIDI und Timecode gehen weiter.";
        if ui.button("Show-Modus").on_hover_text(hint).clicked() {
            self.finish_edits();
            self.learn(None);
            self.session.show_drawing(None);
            self.session.set_show_mode(true);
            self.show_mode = ShowMode::default();
        }
    }

    pub(crate) fn leave_button(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Show-Modus").size(18.0).strong().color(FRAME));
        // A press that lasts this long no longer counts as a click, only as a drag.
        let button = Button::new("Zum Beenden gedrückt halten")
            .min_size(Vec2::new(220.0, 28.0))
            .sense(Sense::click_and_drag());
        // Only the mouse counts: a key could hit the button by accident.
        let response = ui.add(button);
        let now = ui.input(|i| i.time);
        if !response.is_pointer_button_down_on() || !response.contains_pointer() {
            self.show_mode.pressed_s = None;
            return;
        }
        let since = now - *self.show_mode.pressed_s.get_or_insert(now);
        let bar = response.rect;
        let end = bar.left() + bar.width() * (since / HOLD_S).min(1.0) as f32;
        let line = [
            pos2(bar.left(), bar.bottom() - 1.5),
            pos2(end, bar.bottom() - 1.5),
        ];
        ui.painter()
            .line_segment(line, egui::Stroke::new(3.0, FRAME));
        if since >= HOLD_S {
            self.show_mode.pressed_s = None;
            self.session.set_show_mode(false);
            self.show_drawing_live();
        }
    }

    /// The window below the top bar.
    pub(crate) fn show_mode(&mut self, ui: &mut Ui) {
        Panel::bottom("player").show(ui, |ui| self.player_bar(ui));
        self.timeline(ui);
        Panel::left("show songs")
            .default_size(320.0)
            .show(ui, |ui| {
                ScrollArea::vertical().show(ui, |ui| self.show_songs(ui));
            });
        egui::CentralPanel::default().show(ui, |ui| self.stage_view(ui));
    }

    fn show_songs(&mut self, ui: &mut Ui) {
        for shelf in Shelf::ALL {
            let songs = self.titles(shelf);
            if songs.is_empty() {
                continue;
            }
            ui.heading(shelf_name(shelf));
            self.show_shelf(ui, songs);
            ui.add_space(12.0);
        }
    }

    fn show_shelf(&mut self, ui: &mut Ui, songs: Vec<(SongId, String)>) {
        let status = self.player_status();
        let playing = status.state == DeckState::Playing;
        for (id, title) in songs {
            let row = Vec2::new(ui.available_width(), 44.0);
            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                self.preload_button(ui, id, &status, 44.0);
                let button = Button::new(RichText::new(&title).size(16.0))
                    .selected(status.song == Some(id))
                    .truncate();
                let hint = if playing {
                    "Doppelklick: laden. Der laufende Song hört dann auf."
                } else {
                    "Klick: laden"
                };
                let response = ui
                    .add_sized(ui.available_size(), button)
                    .on_hover_text(format!("{title}\n{hint}"));
                // One stray click must not stop the music.
                let load = if playing {
                    response.double_clicked()
                } else {
                    response.clicked()
                };
                if load {
                    self.session.act(&ShowAction::Load { song: id });
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use core_model::Command;
    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::timeline::tests::{wait, with_song};
    use crate::ui::tests::click;

    fn hold(h: &mut Harness<'_, App>, steps: usize) {
        let button = h.get_by_label("Zum Beenden gedrückt halten").rect();
        h.drag_at(button.center());
        h.run_steps(steps);
        h.drop_at(button.center());
        h.run_steps(3);
    }

    #[test]
    fn only_playing_is_possible_until_the_button_is_held() {
        let (mut h, _dir) = with_song();
        let before = h.state().session.project().clone();
        click(&mut h, "Show-Modus");
        for gone in [
            "Song bearbeiten",
            "Klicks bearbeiten",
            "Rückgängig",
            "Timecode",
            "MIDI-Noten",
            "+ Songs importieren",
            "+ Neues Interface",
        ] {
            assert!(h.query_by_label(gone).is_none(), "{gone}");
        }
        // Nothing gets past the lock, wherever it comes from.
        let session = &mut h.state_mut().session;
        let song = before.songs.values().next().unwrap().id;
        session.execute(Command::RemoveSong(song));
        assert!(session.error.take().unwrap().contains("Show-Modus"));
        assert!(session.try_run(Command::RemoveSong(song)).is_err());
        session.undo();
        session.redo();
        assert_eq!(session.error.take(), None);
        let interface = before.interfaces.values().next().unwrap();
        session.edit_interface(core_model::InterfaceConfig {
            name: "Anders".into(),
            ..interface.clone()
        });
        session.commit_draft();
        assert_eq!(session.project(), &before);
        session.error = None;

        for cursor in ["Springt weiter", "In der Mitte"] {
            click(&mut h, cursor);
        }

        click(&mut h, "Scharf schalten");
        assert!(h.state().session.control().rig.engine.is_armed());
        click(&mut h, "Play");
        assert_eq!(h.state().player_status().state, DeckState::Playing);
        click(&mut h, "Blackout");
        assert!(!h.state().session.control().rig.engine.is_armed());
        click(&mut h, "Pause");
        let role = egui::accesskit::Role::Button;
        h.get_by_role_and_label(role, "Klicks").click();
        h.run_steps(3);
        wait(&mut h, |app| app.player_status().state == DeckState::Paused);
        assert_eq!(h.state().session.error, None);

        // A click is not enough. Each step takes a quarter of a second.
        hold(&mut h, 1);
        assert!(h.query_by_label("Rückgängig").is_none());
        hold(&mut h, 8);
        click(&mut h, "Song bearbeiten");
        assert_eq!(h.state().session.project(), &before);
    }

    #[test]
    fn results_wait_until_the_show_is_over() {
        let (mut h, _dir) = with_song();
        let map = |h: &Harness<'_, App>| {
            let song = h.state().session.project().songs.values().next().unwrap();
            song.tempo_map.clone().unwrap()
        };
        let found = map(&h);
        let session = &mut h.state_mut().session;
        let mut song = session.project().songs.values().next().unwrap().clone();
        let id = song.id;
        song.tempo_map = Some(found.moved(0.1).unwrap());
        session.execute(Command::PutSong(Box::new(song)));
        let edited = map(&h);
        let session = &mut h.state_mut().session;
        session.find_tempo_again(id);
        session.set_show_mode(true);
        wait(&mut h, |app| app.session.analyses_left() == 0);
        assert_eq!(map(&h), edited);
        h.state_mut().session.set_show_mode(false);
        h.run_steps(2);
        assert_eq!(map(&h), found);
        assert_eq!(h.state().session.error, None);
    }
}
