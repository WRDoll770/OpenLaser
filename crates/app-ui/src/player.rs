//! Song list and player bar.

use audio_engine::{DeckState, PlayerStatus, PreloadState};
use core_model::{Command, Shelf, ShowAction, Song, SongId};
use eframe::egui::{
    Align, Button, CollapsingHeader, Layout, Response, RichText, Role, Shape, Slider, Stroke, Ui,
    Vec2, WidgetInfo,
};

use storage::{PACKAGE_EXTENSION, file_name};

use crate::file_dialog::Question;
use crate::ui::App;

/// What was chosen for a song in the list.
enum Wish {
    Edit,
    Export,
    Tempo,
    EditMix,
    Move(Shelf),
    Separate,
    Remove,
}

pub(crate) fn shelf_name(shelf: Shelf) -> &'static str {
    match shelf {
        Shelf::Songs => "Songs",
        Shelf::Mixes => "Mixe",
    }
}

/// The fonts have no pencil, so it is drawn.
fn pencil(ui: &mut Ui, title: &str, selected: bool) -> Response {
    let button = Button::new("")
        .selected(selected)
        .min_size(Vec2::new(28.0, 28.0));
    let response = ui.add(button);
    let color = ui
        .style()
        .interact_selectable(&response, selected)
        .text_color();
    let at = |x: f32, y: f32| response.rect.center() + Vec2::new(x, y);
    let outline = [
        at(-6.0, 6.0),
        at(-5.0, 2.0),
        at(3.0, -6.0),
        at(6.0, -3.0),
        at(-2.0, 5.0),
    ];
    let painter = ui.painter();
    painter.add(Shape::closed_line(
        outline.to_vec(),
        Stroke::new(1.3, color),
    ));
    painter.line_segment([at(1.0, -4.0), at(4.0, -1.0)], Stroke::new(1.3, color));
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{title} bearbeiten")));
    response.on_hover_text("Song bearbeiten: Name, BPM, Beatgrid, Eins")
}

impl App {
    pub(crate) fn player_status(&self) -> PlayerStatus {
        let control = self.session.control();
        let player = control.rig.player.as_ref();
        player.map(|p| p.status()).unwrap_or_default()
    }

    /// Files from the dialog or dropped onto the window.
    pub(crate) fn take_files(&mut self, ui: &Ui) {
        let mut files = self.files.take();
        ui.ctx().input(|input| {
            let dropped = input.raw.dropped_files.iter();
            files.extend(dropped.map(|f| f.path().to_owned()));
        });
        self.session.import(files);
        if let (Some(file), Some(song)) = (self.export.0.take().pop(), self.export.1) {
            self.session.export(song, file);
        }
        if let Some(file) = self.backup.0.take().pop() {
            match self.backup.1 {
                Question::OpenBackup => self.session.restore_backup(file),
                _ => self.session.save_backup(file),
            }
        }
    }

    pub(crate) fn songs(&mut self, ui: &mut Ui) {
        self.shelf(ui, Shelf::Songs);
        match self.session.importing() {
            0 => {}
            1 => drop(ui.weak("1 Datei wird gelesen")),
            n => drop(ui.weak(format!("{n} Dateien werden gelesen"))),
        }
        match self.session.analyses_left() {
            0 => {}
            1 => drop(ui.weak("1 Song wird analysiert")),
            n => drop(ui.weak(format!("{n} Songs werden analysiert"))),
        }
        match self.session.separation.left() {
            0 => {}
            1 => drop(ui.weak("1 Song wird in Stems getrennt")),
            n => drop(ui.weak(format!("{n} Songs werden in Stems getrennt"))),
        }
        if self.session.exporting() > 0 {
            ui.weak("Song wird exportiert");
        }
        let import = Button::new("+ Songs importieren");
        if ui
            .add_enabled(!self.files.is_open(), import)
            .on_hover_text("Oder Dateien ins Fenster ziehen")
            .clicked()
        {
            self.files.open(Question::ImportSongs);
        }
        ui.add_space(12.0);
        self.shelf(ui, Shelf::Mixes);
        if self.session.mix_progress().is_some() {
            ui.weak("Mix wird gerechnet");
        }
        if !self.session.project().songs.is_empty() && ui.button("+ Mix erstellen").clicked() {
            self.new_mix();
        }
    }

    /// One part of the library. It can be folded up, as the other one may be long.
    fn shelf(&mut self, ui: &mut Ui, shelf: Shelf) {
        let songs = self.titles(shelf);
        let text = format!("{} ({})", shelf_name(shelf), songs.len());
        CollapsingHeader::new(RichText::new(text).heading())
            .id_salt(shelf)
            .default_open(true)
            .show_unindented(ui, |ui| {
                if songs.is_empty() && shelf == Shelf::Mixes {
                    ui.weak("Noch keine Mixe");
                }
                let status = self.player_status();
                for (id, title) in &songs {
                    if let Some(wish) = self.song_row(ui, shelf, (*id, title), &status) {
                        self.fulfil(wish, *id, title);
                    }
                }
            });
    }

    /// What is on a shelf, by title.
    pub(crate) fn titles(&self, shelf: Shelf) -> Vec<(SongId, String)> {
        let songs = self.session.project().on_shelf(shelf).into_iter();
        songs.map(|s| (s.id, s.title.clone())).collect()
    }

    fn fulfil(&mut self, wish: Wish, id: SongId, title: &str) {
        match wish {
            Wish::Edit => self.edit_song(id),
            Wish::Export => {
                let name = format!("{}.{}", file_name(title), PACKAGE_EXTENSION);
                self.export.1 = Some(id);
                self.export.0.save(Question::ExportSong, &name);
            }
            Wish::Tempo => self.change_tempo(id),
            Wish::EditMix => self.edit_mix(id),
            Wish::Move(shelf) => {
                if let Some(song) = self.session.project().songs.get(&id) {
                    let song = Song {
                        shelf: Some(shelf),
                        ..song.clone()
                    };
                    self.session.execute(Command::PutSong(Box::new(song)));
                }
            }
            Wish::Separate => self.separate(id),
            Wish::Remove => self.session.execute(Command::RemoveSong(id)),
        }
    }

    fn song_row(
        &mut self,
        ui: &mut Ui,
        shelf: Shelf,
        (id, title): (SongId, &str),
        status: &PlayerStatus,
    ) -> Option<Wish> {
        let song = self.session.project().songs.get(&id);
        let is_mix = song.is_some_and(|s| s.mix.is_some());
        let mut wish = None;
        // From the right, so that the title gets exactly what is left.
        let row = Vec2::new(ui.available_width(), 28.0);
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            self.preload_button(ui, id, status, 28.0);
            if pencil(ui, title, self.is_editing(id)).clicked() {
                wish = Some(Wish::Edit);
            }
            let song = Button::new(title)
                .selected(status.song == Some(id))
                .truncate();
            let response = ui
                .add_sized(ui.available_size(), song)
                .on_hover_text(format!(
                    "{title}\nKlick: laden. Rechtsklick: Bearbeiten, Verschieben, Stems, \
                     Export, Entfernen."
                ));
            if response.clicked() {
                self.session.act(&ShowAction::Load { song: id });
            }
            response.context_menu(|ui| {
                if ui.button("Song bearbeiten").clicked() {
                    wish = Some(Wish::Edit);
                }
                let button = Button::new("Exportieren mit Audio und Cues");
                if ui.add_enabled(!self.export.0.is_open(), button).clicked() {
                    wish = Some(Wish::Export);
                }
                if !is_mix && ui.button("Mit anderem Tempo ausgeben").clicked() {
                    wish = Some(Wish::Tempo);
                }
                if is_mix && ui.button("Mix bearbeiten").clicked() {
                    wish = Some(Wish::EditMix);
                }
                let (text, other) = match shelf {
                    Shelf::Songs => ("Zu den Mixen verschieben", Shelf::Mixes),
                    Shelf::Mixes => ("Zu den Songs verschieben", Shelf::Songs),
                };
                if ui.button(text).clicked() {
                    wish = Some(Wish::Move(other));
                }
                if ui.button("In Stems trennen").clicked() {
                    wish = Some(Wish::Separate);
                }
                if ui.button("Aus der Library entfernen").clicked() {
                    wish = Some(Wish::Remove);
                }
            });
        });
        wish
    }

    pub(crate) fn preload_button(
        &mut self,
        ui: &mut Ui,
        id: SongId,
        status: &PlayerStatus,
        height: f32,
    ) {
        let preload = match status.preload {
            PreloadState::Loading(song) if song == id => "Lädt",
            PreloadState::Ready(song) if song == id => "Bereit",
            _ => "Vorladen",
        };
        let button = Button::new(preload)
            .selected(preload != "Vorladen")
            .min_size(Vec2::new(76.0, height));
        if ui
            .add(button)
            .on_hover_text("Im Hintergrund laden, damit der Song sofort starten kann")
            .clicked()
        {
            self.session.act(&ShowAction::Preload { song: id });
        }
    }

    pub(crate) fn player_bar(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        let problem = self.session.control().rig.sound_problem.clone();
        if let Some(problem) = problem {
            let text = format!("Kein Ton. {problem}");
            ui.colored_label(ui.visuals().warn_fg_color, text);
        }
        let status = self.player_status();
        let title = match status.song {
            Some(id) => self.session.song_title(id).to_owned(),
            None => "Kein Song geladen".to_owned(),
        };
        let duration_s = status.duration_s.or_else(|| {
            let song = self.session.project().songs.get(&status.song?)?;
            Some(song.duration_s)
        });
        ui.horizontal(|ui| {
            let size = Vec2::new(90.0, 32.0);
            let loaded = status.state != DeckState::Empty;
            let start = Button::new("Zum Anfang").min_size(size);
            if ui.add_enabled(loaded, start).clicked() {
                self.session.act(&ShowAction::ReturnToStart);
            }
            let playing = status.state == DeckState::Playing;
            let play = Button::new(if playing { "Pause" } else { "Play" }).min_size(size);
            if ui.add_enabled(loaded, play).clicked() {
                self.session.act(&ShowAction::TogglePlay);
            }
            ui.label(RichText::new(title).strong());
            if self.session.control().rig.timecode.in_charge() {
                ui.colored_label(ui.visuals().warn_fg_color, "Timecode führt")
                    .on_hover_text("Ein anderes Gerät bestimmt die Stelle im Song");
            }
            if status.state == DeckState::Loading {
                ui.weak("lädt");
            }

            let end = duration_s.unwrap_or(0.0);
            let mut position = self.seeking.unwrap_or(status.position_s).min(end);
            let time = ui.label(format!("{} / {}", clock(position), clock(end)));
            ui.spacing_mut().slider_width = (ui.available_width() - 190.0).max(60.0);
            let slider = Slider::new(&mut position, 0.0..=end.max(0.001)).show_value(false);
            // A stray click must not make the song jump during a show.
            let may_jump = loaded && !self.session.show_mode();
            let response = ui.add_enabled(may_jump, slider).labelled_by(time.id);
            // The jump happens when the slider is let go, not on the way there.
            if response.dragged() || response.changed() {
                self.seeking = Some(position);
            }
            if !response.dragged()
                && let Some(position) = self.seeking.take()
                && let Some(player) = &mut self.session.control().rig.player
            {
                player.seek(position);
            }

            let label = ui.label("Lautstärke");
            ui.spacing_mut().slider_width = 100.0;
            let volume = Slider::new(&mut self.volume, 0.0..=1.0).show_value(false);
            if ui.add(volume).labelled_by(label.id).changed() {
                // Loudness is perceived roughly as the square of the level.
                if let Some(player) = &mut self.session.control().rig.player {
                    player.set_volume(self.volume * self.volume);
                }
            }
        });
        ui.add_space(4.0);
    }
}

pub(crate) fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use audio_engine::{AudioPlayer, ManualOutput};
    use core_model::{CueId, LaserCue, MidiBinding, Song, Targets, TempoMap};
    use egui_kittest::{Harness, kittest::Queryable};

    use midi_sync::{Event, Message};
    use show_control::Trigger;

    use super::*;
    use crate::stage::{SharedControl, ShowThread, handle_midi};
    use crate::ui::tests::{click, harness, lit};

    /// Steps the window until something has happened in the background.
    pub(crate) fn wait(h: &mut Harness<'_, App>, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(h.state()) {
            assert!(start.elapsed() < Duration::from_secs(20), "nothing came");
            std::thread::sleep(Duration::from_millis(2));
            h.step();
        }
    }

    pub(crate) fn with_song() -> (Harness<'static, App>, ManualOutput, SongId) {
        let mut h = harness();
        let (player, output) = AudioPlayer::manual(48_000);
        h.state().session.control().rig.player = Some(player);
        let file = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = file.join("../audio-engine/tests/files/click.flac");
        h.state_mut().session.import(vec![file]);
        wait(&mut h, |app| !app.session.project().songs.is_empty());
        let song = *h.state().session.project().songs.keys().next().unwrap();
        (h, output, song)
    }

    fn state(app: &App) -> DeckState {
        app.player_status().state
    }

    #[test]
    fn imported_song_plays_without_analysis() {
        let (mut h, mut output, song) = with_song();
        click(&mut h, "Vorladen");
        wait(&mut h, |app| {
            app.player_status().preload == PreloadState::Ready(song)
        });
        click(&mut h, "click");
        assert_eq!(state(h.state()), DeckState::Paused);
        click(&mut h, "Play");
        let sound = output.render(48_100, 0.0);
        assert!(sound.iter().any(|f| f[0] > 0.5));
        click(&mut h, "Pause");
        assert_eq!(state(h.state()), DeckState::Paused);
        click(&mut h, "Zum Anfang");
        output.render(10, 2.0);
        h.run_steps(2);
        let status = h.state().player_status();
        assert_eq!(status.position_s, 0.0);
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn cues_follow_the_audible_position() {
        let (mut h, mut output, id) = with_song();
        let session = &mut h.state_mut().session;
        let mut song = session.project().songs[&id].clone();
        let shapes = &session.project().shapes;
        let tunnel = shapes.values().find(|s| s.name == "Tunnel").unwrap().id;
        song.tempo_map = Some(TempoMap::constant(60.0, 0.0).unwrap());
        song.cues = vec![LaserCue {
            id: CueId::new(),
            start_beat: 1.0,
            length_beats: 1.0,
            shape: tunnel,
            effects: Default::default(),
            targets: Targets::All,
            origin: None,
            note: None,
        }];
        session.act(&ShowAction::Load { song: id });
        session.execute(Command::PutSong(Box::new(song)));
        wait(&mut h, |app| state(app) == DeckState::Paused);
        click(&mut h, "Scharf schalten");
        h.state_mut().session.act(&ShowAction::Play);

        // Sound that is heard now: first before, then within the cue.
        let now = h.state().session.control().rig.engine.now_s();
        output.render(4800, now);
        h.step();
        assert_eq!(lit(&mut h), [false]);
        output.render(48_000, now - 1.0);
        let now = h.state().session.control().rig.engine.now_s();
        output.render(4800, now);
        h.step();
        assert_eq!(lit(&mut h), [true]);
        click(&mut h, "Pause");
        let now = h.state().session.control().rig.engine.now_s();
        output.render(4800, now);
        output.render(4800, now + 0.1);
        h.step();
        assert_eq!(lit(&mut h), [false], "a pause leaves no beam standing");
    }

    #[test]
    fn show_runs_through_with_a_broken_song_in_the_middle() {
        let (mut h, mut output, good) = with_song();
        let broken = Song::new("Kaputt", "gibt/es/nicht.wav", 3.0);
        let broken_id = broken.id;
        let session = &mut h.state_mut().session;
        session.execute(Command::PutSong(Box::new(broken)));
        // Exactly what the notes of a show would send, without any waiting.
        for (song, preload) in [(good, true), (broken_id, true), (good, false)] {
            let session = &mut h.state_mut().session;
            if preload {
                session.act(&ShowAction::Preload { song });
            }
            session.act(&ShowAction::Load { song });
            session.act(&ShowAction::Play);
            session.act(&ShowAction::Play);
            if song == broken_id {
                wait(&mut h, |app| app.session.error.is_some());
                let error = h.state_mut().session.error.take().unwrap();
                assert!(error.starts_with("Kaputt: "), "{error}");
                assert_eq!(state(h.state()), DeckState::Empty);
                continue;
            }
            wait(&mut h, |app| state(app) == DeckState::Playing);
            let sound = output.render(48_000 * 3, 0.0);
            assert!(sound.iter().any(|f| f[0] > 0.5));
            wait(&mut h, |app| state(app) == DeckState::Finished);
        }
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn midi_notes_alone_run_the_show() {
        let (mut h, mut output, song) = with_song();
        let actions = [
            ShowAction::Load { song },
            ShowAction::Preload { song },
            ShowAction::Play,
        ];
        for (note, action) in (1..).zip(actions) {
            let binding = MidiBinding {
                channel: 0,
                note,
                action,
            };
            let session = &mut h.state_mut().session;
            session.execute(Command::PutMidiBinding(binding));
        }
        let mut control = h.state().session.shared_control();
        let play = |control: &mut SharedControl, note| {
            for bytes in [[0x90, note, 100], [0x80, note, 0]] {
                let message = Message::parse(&bytes).unwrap();
                handle_midi(&mut control.lock(), Event::Message(message));
            }
        };
        let (load, preload, start) = (1, 2, 3);
        for _ in 0..3 {
            play(&mut control, load);
            play(&mut control, start);
            wait(&mut h, |app| state(app) == DeckState::Playing);
            output.render(48_000, 0.0);
            play(&mut control, preload);
            output.render(48_000 * 2, 1.0);
            wait(&mut h, |app| {
                let status = app.player_status();
                let ready = status.preload == PreloadState::Ready(song);
                ready && status.state == DeckState::Finished
            });
        }
        assert_eq!(h.state().session.error, None);
    }

    /// A minimised window draws nothing, but the show has to go on.
    #[test]
    fn show_goes_on_without_the_window() {
        let (h, mut output, song) = with_song();
        let control = h.state().session.shared_control();
        let _thread = ShowThread::start(control.clone()).unwrap();
        let act = |action| control.lock().perform(Trigger::App, &action).unwrap();
        act(ShowAction::Load { song });
        act(ShowAction::Play);
        let start = Instant::now();
        let status = || h.state().player_status();
        while status().state != DeckState::Finished {
            assert!(start.elapsed() < Duration::from_secs(20));
            output.render(4800, 0.0);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn song_list_keeps_its_width() {
        let (mut h, _output, _) = with_song();
        let right = |h: &Harness<'_, App>| h.get_by_label("Vorladen").rect().right();
        let before = right(&h);
        h.run_steps(50);
        assert_eq!(right(&h), before);
    }

    #[test]
    fn missing_file_is_reported_by_name() {
        let mut h = harness();
        h.state_mut().session.import(vec!["weg/Lied.mp3".into()]);
        wait(&mut h, |app| app.session.error.is_some());
        let error = h.state().session.error.clone().unwrap();
        assert!(error.starts_with("Lied.mp3: "), "{error}");
        assert_eq!(h.state().session.importing(), 0);
        assert!(h.query_by_label("Verstanden").is_some());
    }
}
