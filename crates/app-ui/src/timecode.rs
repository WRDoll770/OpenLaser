//! Following the timecode of another device, and the window for it.

use audio_engine::DeckState;
use core_model::{
    Command, FrameRate, MidiSettings, SendTimecode, Song, SongId, Timecode, Transport,
};
use eframe::egui::{self, ComboBox, Grid, TextEdit, Ui};
use midi_sync::{Anchor, Follower, InputInfo, Tick};
use show_control::Rig;

use crate::stage::Control;
use crate::ui::App;

/// What arrives from other devices.
#[derive(Debug, Default)]
pub struct TimecodeInput {
    follower: Follower,
    /// Device that is followed, and when it was last heard. Another one has to
    /// wait until this one is silent.
    source: Option<(u32, f64)>,
    /// Latest position, for the display and for getting the song ready.
    pub position_s: Option<f64>,
    /// A jump that nobody has reacted to yet.
    located: bool,
    pub running: bool,
    /// The player obeys the timecode at the moment.
    in_charge: bool,
    /// Asked for once only, even if the file cannot be read.
    preloaded: Option<SongId>,
}

impl TimecodeInput {
    const SILENCE_S: f64 = 1.0;

    pub fn receive(&mut self, source: u32, tick: Tick, now_s: f64) {
        if let Some((followed, last_s)) = self.source
            && followed != source
            && now_s - last_s < Self::SILENCE_S
        {
            return;
        }
        self.source = Some((source, now_s));
        match tick {
            Tick::Running(position_s) => {
                self.follower.tick(now_s, position_s);
            }
            Tick::Located(position_s) => {
                self.follower.stop();
                self.position_s = Some(position_s);
                self.located = true;
            }
        }
    }

    pub fn in_charge(&self) -> bool {
        self.in_charge
    }

    fn update(&mut self, now_s: f64) -> Option<Anchor> {
        let anchor = self.follower.anchor(now_s);
        self.running = anchor.is_some();
        if let Some(anchor) = anchor {
            self.position_s = Some(anchor.position(now_s));
        }
        anchor
    }
}

/// Gets the song of the timecode ready this long before it begins.
const EARLY_S: f64 = 2.0;

/// Keeps the player with the timecode. Called regularly by the show thread.
pub fn follow_timecode(control: &mut Control, now_s: f64) {
    let project = control.project().clone();
    let stage = &mut control.rig;
    let anchor = stage.timecode.update(now_s);
    let located = std::mem::take(&mut stage.timecode.located);
    let was_in_charge = stage.timecode.in_charge;
    stage.timecode.in_charge = false;
    let position_s = stage.timecode.position_s;
    if !project.midi.follow {
        if was_in_charge && let Some(player) = &mut stage.player {
            player.stop_following();
        }
        return;
    }
    if let (Some(anchor), Some(position_s)) = (anchor, position_s) {
        stage.timecode.in_charge = true;
        let found = project.at_timecode(position_s);
        let soon = |song: &&Song| start_of(song) - position_s < EARLY_S;
        let song = found.song.or(found.next.filter(soon));
        if let Some(song) = song {
            if stage.song() != Some(song.id) {
                stage.load(&project, song);
            }
            if let Some(player) = &mut stage.player {
                let wanted = Transport {
                    playing: true,
                    engine_s: anchor.at_s,
                    song_s: anchor.position_s - start_of(song),
                    rate: anchor.rate,
                };
                player.follow(&wanted, now_s);
            }
        } else if let Some(player) = &mut stage.player
            && player.status().state == DeckState::Playing
        {
            player.pause();
        }
        if let Some(next) = found.next
            && stage.song() != Some(next.id)
            && stage.timecode.preloaded != Some(next.id)
        {
            stage.timecode.preloaded = Some(next.id);
            stage.preload(next);
        }
    } else if was_in_charge {
        // The other device has stopped.
        stage.timecode.preloaded = None;
        stage.pause();
        if let Some(player) = &mut stage.player {
            player.stop_following();
        }
    }
    if located
        && anchor.is_none()
        && let Some(position_s) = position_s
        && let Some(song) = project.at_timecode(position_s).song
    {
        stage.load(&project, song);
        if let Some(player) = &mut stage.player {
            player.seek(position_s - start_of(song));
        }
    }
}

fn start_of(song: &Song) -> f64 {
    song.timecode_start_s.unwrap_or_default()
}

#[derive(Default)]
pub struct TimecodeWindow {
    open: bool,
    /// Start time that is being typed.
    editing: Option<(SongId, String)>,
}

fn rate_name(rate: FrameRate) -> &'static str {
    match rate {
        FrameRate::Fps24 => "24 Bilder pro Sekunde",
        FrameRate::Fps25 => "25 Bilder pro Sekunde",
        FrameRate::Fps30Drop => "29,97 (Drop Frame)",
        FrameRate::Fps30 => "30 Bilder pro Sekunde",
    }
}

fn send_name(send: SendTimecode) -> &'static str {
    match send {
        SendTimecode::Off => "Aus",
        SendTimecode::Own => "Stelle im laufenden Song",
        SendTimecode::Thru => "Eingehenden weitergeben",
    }
}

impl App {
    pub(crate) fn timecode_button(&mut self, ui: &mut Ui) {
        if ui
            .selectable_label(self.timecode.open, "Timecode")
            .clicked()
        {
            self.timecode.open = !self.timecode.open;
        }
    }

    /// The window never covers the blackout button, which ends at `top`.
    pub(crate) fn timecode_window(&mut self, ui: &Ui, top: f32) {
        let mut open = self.timecode.open;
        let mut area = ui.ctx().content_rect();
        area.min.y = top;
        egui::Window::new("MIDI-Timecode")
            .open(&mut open)
            .default_width(460.0)
            .default_pos([260.0, top + 20.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| self.timecode_settings(ui));
        self.timecode.open = open;
    }

    fn timecode_settings(&mut self, ui: &mut Ui) {
        let old = self.session.project().midi.clone();
        let mut new = old.clone();
        ui.checkbox(&mut new.follow, "Eingehendem Timecode folgen")
            .on_hover_text(
                "Das andere Gerät bestimmt dann, welcher Song läuft und an welcher Stelle",
            );
        ui.horizontal(|ui| {
            let label = ui.label("Zeiten anzeigen mit");
            ComboBox::from_id_salt("frame rate")
                .selected_text(rate_name(new.frame_rate))
                .width(200.0)
                .show_ui(ui, |ui| {
                    for rate in FrameRate::ALL {
                        ui.selectable_value(&mut new.frame_rate, rate, rate_name(rate));
                    }
                })
                .response
                .labelled_by(label.id);
        });
        if new != old {
            self.session.execute(Command::PutMidiSettings(new));
        }
        let (running, position_s) = {
            let input = &self.session.control().rig.timecode;
            (input.running, input.position_s)
        };
        match position_s {
            None => ui.weak("Noch kein Timecode angekommen."),
            Some(position_s) => {
                let state = if running { "läuft" } else { "steht" };
                let now = Timecode::at(position_s, old.frame_rate);
                ui.monospace(format!("{now} {state}"))
            }
        };
        ui.separator();
        self.sending(ui);
        ui.separator();
        self.timecode_starts(ui, &old, position_s);
    }

    fn sending(&mut self, ui: &mut Ui) {
        let old = &self.session.project().midi;
        let mut new = old.clone();
        ui.horizontal(|ui| {
            let label = ui.label("Timecode senden");
            ComboBox::from_id_salt("send")
                .selected_text(send_name(new.send_timecode))
                .width(230.0)
                .show_ui(ui, |ui| {
                    for send in [SendTimecode::Off, SendTimecode::Own, SendTimecode::Thru] {
                        ui.selectable_value(&mut new.send_timecode, send, send_name(send));
                    }
                })
                .response
                .labelled_by(label.id);
        });
        ui.label("Diese Geräte bekommen Timecode und die Noten der Cues:");
        let mut devices = self.session.control().rig.midi.outputs.clone();
        for name in &new.outputs {
            if !devices.iter().any(|d| d.name == *name) {
                devices.push(InputInfo {
                    name: name.clone(),
                    problem: Some("nicht angeschlossen".into()),
                });
            }
        }
        if cfg!(unix) {
            ui.weak("Programme auf diesem Computer finden den Eingang „OpenLaser“.");
        } else if devices.is_empty() {
            ui.weak("Kein MIDI-Gerät gefunden.");
        }
        for device in devices {
            let mut on = new.outputs.contains(&device.name);
            let text = match &device.problem {
                Some(problem) if on => format!("{} ({problem})", device.name),
                _ => device.name.clone(),
            };
            if ui.checkbox(&mut on, text).changed() {
                new.outputs.retain(|name| *name != device.name);
                if on {
                    new.outputs.push(device.name);
                }
            }
        }
        if new != *old {
            self.session.execute(Command::PutMidiSettings(new));
        }
    }

    fn timecode_starts(&mut self, ui: &mut Ui, settings: &MidiSettings, now_s: Option<f64>) {
        ui.strong("Wann beginnt welcher Song?");
        ui.weak("Stunden:Minuten:Sekunden:Bilder. Ein leeres Feld nimmt den Song heraus.");
        let songs = self.session.project().songs.values();
        let mut songs: Vec<_> = songs
            .map(|s| (s.id, s.title.clone(), s.timecode_start_s))
            .collect();
        songs.sort_by(|a, b| {
            let start = |s: Option<f64>| s.unwrap_or(f64::INFINITY);
            start(a.2).total_cmp(&start(b.2)).then(a.1.cmp(&b.1))
        });
        if songs.is_empty() {
            ui.weak("Noch keine Songs in der Library.");
        }
        let show = |start: Option<f64>| {
            let start = start.map(|s| Timecode::at(s, settings.frame_rate).to_string());
            start.unwrap_or_default()
        };
        let mut change = None;
        egui::ScrollArea::vertical()
            .max_height(300.0)
            .show(ui, |ui| {
                Grid::new("starts").striped(true).show(ui, |ui| {
                    for (id, title, start) in songs {
                        let editing = self.timecode.editing.take();
                        let mine = editing.as_ref().is_some_and(|e| e.0 == id);
                        let (mut text, other) = match editing {
                            Some((_, text)) if mine => (text, None),
                            other => (show(start), other),
                        };
                        let label = ui.label(&title);
                        let field = TextEdit::singleline(&mut text)
                            .id_salt(("start", id))
                            .hint_text("--:--:--:--");
                        let field = ui.add_sized([110.0, 20.0], field).labelled_by(label.id);
                        self.timecode.editing = other;
                        if field.has_focus() {
                            self.timecode.editing = Some((id, text));
                        } else if field.lost_focus() {
                            change = read_start(&text, settings.frame_rate).map(|new| (id, new));
                        }
                        let now = egui::Button::new("Jetzt");
                        let now = ui
                            .add_enabled(now_s.is_some(), now)
                            .on_hover_text("Den Timecode übernehmen, der gerade ankommt");
                        if now.clicked() {
                            change = Some((id, now_s));
                        }
                        ui.end_row();
                    }
                });
            });
        if let Some((id, start)) = change
            && let Some(song) = self.session.project().songs.get(&id)
            // Showing a time with whole frames does not change it.
            && show(song.timecode_start_s) != show(start)
        {
            let mut song = song.clone();
            song.timecode_start_s = start;
            self.session.execute(Command::PutSong(Box::new(song)));
        }
    }
}

/// `None` if it cannot be understood.
#[allow(clippy::option_option)]
fn read_start(text: &str, rate: FrameRate) -> Option<Option<f64>> {
    if text.trim().is_empty() {
        return Some(None);
    }
    Timecode::parse(text, rate).map(|t| Some(t.seconds()))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use audio_engine::PreloadState;
    use egui_kittest::kittest::Queryable;
    use midi_sync::{TimecodeReader, TimecodeWriter};

    use super::*;
    use crate::player::tests::with_song;
    use crate::ui::tests::click;

    fn is_loading(control: &Control) -> bool {
        let status = control.rig.player.as_ref().map(|p| p.status());
        status.is_some_and(|s| {
            s.state == DeckState::Loading || matches!(s.preload, PreloadState::Loading(_))
        })
    }

    #[test]
    fn songs_run_with_incoming_timecode() {
        let (mut h, mut output, song) = with_song();
        let edit = |h: &mut egui_kittest::Harness<'_, App>, command| {
            h.state_mut().session.execute(command);
        };
        let mut first = h.state().session.project().songs[&song].clone();
        let mut second = first.clone();
        second.id = SongId::new();
        // Each has a click after 1 s. The second one follows without a gap.
        first.timecode_start_s = Some(3600.5);
        second.timecode_start_s = Some(3600.5 + first.duration_s);
        let clicks = [3601.5, 3601.5 + first.duration_s];
        edit(&mut h, Command::PutSong(Box::new(first)));
        edit(&mut h, Command::PutSong(Box::new(second)));

        let control = h.state().session.shared_control();
        let mut writer = TimecodeWriter::new(FrameRate::Fps25);
        let mut reader = TimecodeReader::default();
        let mut run = |follow: bool, output: &mut audio_engine::ManualOutput, from: f64| {
            let mut control = control.lock();
            let mut heard = Vec::new();
            for step in 0..1000 {
                let now = from + f64::from(step) * 0.005;
                let position = 3600.0 + now - from;
                writer.run(position, |bytes| {
                    if let Some(tick) = reader.read(bytes) {
                        control.rig.timecode.receive(1, tick, now);
                    }
                });
                control.rig.poll();
                follow_timecode(&mut control, now);
                assert!(follow || !control.rig.timecode.in_charge());
                std::thread::sleep(Duration::from_millis(1));
                // The time here is made up. It stands still while a busy computer
                // reads the songs.
                let start = Instant::now();
                while is_loading(&control) {
                    assert!(start.elapsed() < Duration::from_secs(60), "nothing came");
                    std::thread::sleep(Duration::from_millis(1));
                    control.rig.poll();
                }
                let sound = output.render(240, now);
                let loud = sound.iter().position(|f| f[0] > 0.5);
                heard.extend(loud.map(|i| position + i as f64 / 48_000.0));
            }
            // Silence: the other device has stopped.
            follow_timecode(&mut control, from + 5.2);
            assert!(!control.rig.timecode.in_charge());
            let player = control.rig.player.as_ref().unwrap();
            assert_ne!(player.status().state, DeckState::Playing);
            heard
        };
        assert!(run(false, &mut output, 0.0).is_empty(), "not switched on");
        edit(
            &mut h,
            Command::PutMidiSettings(MidiSettings {
                follow: true,
                ..Default::default()
            }),
        );
        for from in [10.0, 20.0] {
            let heard = run(true, &mut output, from);
            assert!(heard.len() >= 2, "{heard:?}");
            for time in &heard {
                let near = |click: &f64| (time - click).abs() < 0.006;
                assert!(clicks.iter().any(near), "{heard:?}");
            }
        }
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn start_times_are_typed_in() {
        let (mut h, _output, song) = with_song();
        click(&mut h, "Timecode");
        let start = |app: &App| app.session.project().songs[&song].timecode_start_s;
        let mut enter = |text: &str| {
            let fields = h.get_all_by_role(egui::accesskit::Role::TextInput);
            let field = fields.last().unwrap();
            field.focus();
            h.run_steps(2);
            h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
            h.run_steps(1);
            let field = h.get_all_by_role(egui::accesskit::Role::TextInput).last();
            field.unwrap().type_text(text);
            h.run_steps(2);
            h.key_press(egui::Key::Enter);
            h.run_steps(3);
            start(h.state())
        };
        assert_eq!(enter("1:00:00:05"), Some(3600.2));
        assert_eq!(enter("unsinn"), Some(3600.2));
        assert_eq!(enter("2:30"), Some(150.0));
    }

    #[test]
    fn devices_to_send_to_are_chosen_by_name() {
        let (mut h, _output, _song) = with_song();
        let device = |name: &str| InputInfo {
            name: name.into(),
            problem: None,
        };
        h.state().session.control().rig.midi.outputs = vec![device("Pult"), device("Synth")];
        click(&mut h, "Timecode");
        click(&mut h, "Pult");
        let chosen = |app: &App| app.session.project().midi.outputs.clone();
        assert_eq!(chosen(h.state()), ["Pult"]);
        // Unplugged devices stay chosen and can be taken out.
        h.state().session.control().rig.midi.outputs.clear();
        h.run_steps(2);
        assert!(h.query_by_label("Synth").is_none());
        click(&mut h, "Pult (nicht angeschlossen)");
        assert!(chosen(h.state()).is_empty());
    }
}
