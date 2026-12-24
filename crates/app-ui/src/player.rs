//! Song list and player bar.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use audio_engine::{DeckState, PreloadState};
use core_model::Command;
use eframe::egui::{Align, Button, Layout, RichText, Slider, Ui, Vec2};

use crate::ui::App;

const EXTENSIONS: [&str; 9] = [
    "wav", "flac", "mp3", "m4a", "mp4", "aac", "ogg", "aif", "aiff",
];

/// File dialog that does not hold up the window. Blackout has to work while it
/// is open.
#[derive(Default)]
pub struct FileDialog {
    answer: Option<Receiver<Vec<PathBuf>>>,
}

impl FileDialog {
    fn is_open(&self) -> bool {
        self.answer.is_some()
    }

    fn open(&mut self) {
        // macOS insists on creating the dialog on the main thread.
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Songs importieren")
            .add_filter("Audio", &EXTENSIONS)
            .pick_files();
        let (tx, rx) = channel();
        self.answer = Some(rx);
        std::thread::spawn(move || {
            let files = pollster::block_on(dialog).unwrap_or_default();
            // The window may be closed already.
            let _ = tx.send(files.iter().map(|f| f.path().to_owned()).collect());
        });
    }

    fn take(&mut self) -> Vec<PathBuf> {
        use std::sync::mpsc::TryRecvError;
        let Some(answer) = &self.answer else {
            return Vec::new();
        };
        match answer.try_recv() {
            Err(TryRecvError::Empty) => Vec::new(),
            result => {
                self.answer = None;
                result.unwrap_or_default()
            }
        }
    }
}

impl App {
    /// Files from the dialog or dropped onto the window.
    pub(crate) fn take_files(&mut self, ui: &Ui) {
        let mut files = self.files.take();
        ui.ctx().input(|input| {
            let dropped = input.raw.dropped_files.iter();
            files.extend(dropped.map(|f| f.path().to_owned()));
        });
        self.session.import(files);
    }

    pub(crate) fn songs(&mut self, ui: &mut Ui) {
        ui.heading("Songs");
        let mut songs: Vec<_> = self
            .session
            .project()
            .songs
            .values()
            .map(|s| (s.title.clone(), s.id))
            .collect();
        songs.sort();
        let status = self.session.player.as_ref().map(|p| p.status());
        let status = status.unwrap_or_default();
        let mut remove = None;
        for (title, id) in songs {
            let preload = match status.preload {
                PreloadState::Loading(song) if song == id => "Lädt",
                PreloadState::Ready(song) if song == id => "Bereit",
                _ => "Vorladen",
            };
            // From the right, so that the title gets exactly what is left.
            let row = Vec2::new(ui.available_width(), 28.0);
            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                let button = Button::new(preload)
                    .selected(preload != "Vorladen")
                    .min_size(Vec2::new(76.0, 28.0));
                if ui
                    .add(button)
                    .on_hover_text("Im Hintergrund laden, damit der Song sofort starten kann")
                    .clicked()
                {
                    self.session.preload_song(id);
                }
                let song = Button::new(&title)
                    .selected(status.song == Some(id))
                    .truncate();
                let response = ui
                    .add_sized(ui.available_size(), song)
                    .on_hover_text(format!("{title}\nKlick: laden. Rechtsklick: entfernen."));
                if response.clicked() {
                    self.session.load_song(id);
                }
                response.context_menu(|ui| {
                    if ui.button("Aus der Library entfernen").clicked() {
                        remove = Some(id);
                    }
                });
            });
        }
        if let Some(id) = remove {
            self.session.execute(Command::RemoveSong(id));
        }
        match self.session.importing() {
            0 => {}
            1 => drop(ui.weak("1 Datei wird gelesen")),
            n => drop(ui.weak(format!("{n} Dateien werden gelesen"))),
        }
        let import = Button::new("+ Songs importieren");
        if ui
            .add_enabled(!self.files.is_open(), import)
            .on_hover_text("Oder Dateien ins Fenster ziehen")
            .clicked()
        {
            self.files.open();
        }
    }

    pub(crate) fn player_bar(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        if let Some(problem) = &self.session.sound_problem {
            let text = format!("Kein Ton. {problem}");
            ui.colored_label(ui.visuals().warn_fg_color, text);
        }
        let status = self.session.player.as_ref().map(|p| p.status());
        let status = status.unwrap_or_default();
        let title = match status.song {
            Some(id) => self.session.song_title(id).to_owned(),
            None => "Kein Song geladen".to_owned(),
        };
        let duration_s = status.duration_s.or_else(|| {
            let song = self.session.project().songs.get(&status.song?)?;
            Some(song.duration_s)
        });
        let Some(player) = &mut self.session.player else {
            ui.weak(title);
            ui.add_space(4.0);
            return;
        };
        ui.horizontal(|ui| {
            let size = Vec2::new(90.0, 32.0);
            let loaded = status.state != DeckState::Empty;
            let start = Button::new("Zum Anfang").min_size(size);
            if ui.add_enabled(loaded, start).clicked() {
                player.return_to_start();
            }
            let playing = status.state == DeckState::Playing;
            let play = Button::new(if playing { "Pause" } else { "Play" }).min_size(size);
            if ui.add_enabled(loaded, play).clicked() {
                player.toggle_play();
            }
            ui.label(RichText::new(title).strong());
            if status.state == DeckState::Loading {
                ui.weak("lädt");
            }

            let end = duration_s.unwrap_or(0.0);
            let mut position = self.seeking.unwrap_or(status.position_s).min(end);
            ui.label(format!("{} / {}", clock(position), clock(end)));
            ui.spacing_mut().slider_width = (ui.available_width() - 190.0).max(60.0);
            let slider = Slider::new(&mut position, 0.0..=end.max(0.001)).show_value(false);
            let response = ui.add_enabled(loaded, slider);
            // The jump happens when the slider is let go, not on the way there.
            if response.dragged() || response.changed() {
                self.seeking = Some(position);
            }
            if !response.dragged()
                && let Some(position) = self.seeking.take()
            {
                player.seek(position);
            }

            let label = ui.label("Lautstärke");
            ui.spacing_mut().slider_width = 100.0;
            let volume = Slider::new(&mut self.volume, 0.0..=1.0).show_value(false);
            if ui.add(volume).labelled_by(label.id).changed() {
                // Loudness is perceived roughly as the square of the level.
                player.set_volume(self.volume * self.volume);
            }
        });
        ui.add_space(4.0);
    }
}

fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use audio_engine::{AudioPlayer, ManualOutput};
    use core_model::{CueId, LaserCue, SongId, Targets, TempoMap};
    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::ui::tests::{click, harness, lit};

    /// Steps the window until something has happened in the background.
    fn wait(h: &mut Harness<'_, App>, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(h.state()) {
            assert!(start.elapsed() < Duration::from_secs(20), "nothing came");
            std::thread::sleep(Duration::from_millis(2));
            h.step();
        }
    }

    fn with_song() -> (Harness<'static, App>, ManualOutput, SongId) {
        let mut h = harness();
        let (player, output) = AudioPlayer::manual(48_000);
        h.state_mut().session.player = Some(player);
        let file = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = file.join("../audio-engine/tests/files/click.flac");
        h.state_mut().session.import(vec![file]);
        wait(&mut h, |app| !app.session.project().songs.is_empty());
        let song = *h.state().session.project().songs.keys().next().unwrap();
        (h, output, song)
    }

    fn state(app: &App) -> DeckState {
        app.session.player.as_ref().unwrap().status().state
    }

    #[test]
    fn imported_song_plays_without_analysis() {
        let (mut h, mut output, song) = with_song();
        click(&mut h, "Vorladen");
        wait(&mut h, |app| {
            let status = app.session.player.as_ref().unwrap().status();
            status.preload == PreloadState::Ready(song)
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
        let status = h.state().session.player.as_ref().unwrap().status();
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
        }];
        session.load_song(id);
        session.execute(Command::PutSong(Box::new(song)));
        wait(&mut h, |app| state(app) == DeckState::Paused);
        click(&mut h, "Scharf schalten");
        h.state_mut().session.player.as_mut().unwrap().play();

        // Sound that is heard now: first before, then within the cue.
        let now = h.state().session.engine.now_s();
        output.render(4800, now);
        h.step();
        assert_eq!(lit(&mut h), [false]);
        output.render(48_000, now - 1.0);
        let now = h.state().session.engine.now_s();
        output.render(4800, now);
        h.step();
        assert_eq!(lit(&mut h), [true]);
        click(&mut h, "Pause");
        let now = h.state().session.engine.now_s();
        output.render(4800, now);
        output.render(4800, now + 0.1);
        h.step();
        assert_eq!(lit(&mut h), [false], "a pause leaves no beam standing");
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
