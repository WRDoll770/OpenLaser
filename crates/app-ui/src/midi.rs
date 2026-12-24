//! Window for assigning MIDI notes.

use core_model::{Command, MidiBinding, Project, ShapeId, ShowAction, SongId, Targets};
use eframe::egui::{self, Button, ComboBox, Grid, Ui};

use crate::ui::App;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Kind {
    #[default]
    Load,
    Preload,
    Play,
    Pause,
    TogglePlay,
    ReturnToStart,
    Shape,
    Blackout,
}

impl Kind {
    const ALL: [Self; 8] = [
        Self::Load,
        Self::Preload,
        Self::Play,
        Self::Pause,
        Self::TogglePlay,
        Self::ReturnToStart,
        Self::Shape,
        Self::Blackout,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Load => "Song laden",
            Self::Preload => "Song vorladen",
            Self::Play => "Play",
            Self::Pause => "Pause",
            Self::TogglePlay => "Play / Pause im Wechsel",
            Self::ReturnToStart => "Zum Anfang",
            Self::Shape => "Form zeigen, solange die Note klingt",
            Self::Blackout => "Blackout",
        }
    }
}

#[derive(Default)]
pub struct MidiWindow {
    open: bool,
    kind: Kind,
    song: Option<SongId>,
    shape: Option<ShapeId>,
    /// Waiting for the note that is to do this.
    learning: Option<ShowAction>,
}

impl App {
    pub(crate) fn midi_button(&mut self, ui: &mut Ui) {
        if ui.selectable_label(self.midi.open, "MIDI-Noten").clicked() {
            self.midi.open = !self.midi.open;
        }
    }

    /// The window never covers the blackout button, which ends at `top`.
    pub(crate) fn midi_window(&mut self, ui: &Ui, top: f32) {
        self.finish_learning();
        let mut open = self.midi.open;
        let mut area = ui.ctx().content_rect();
        area.min.y = top;
        egui::Window::new("MIDI-Noten zuordnen")
            .open(&mut open)
            .default_width(460.0)
            .default_pos([240.0, top + 10.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| {
                self.midi_devices(ui);
                ui.separator();
                self.midi_bindings(ui);
                ui.separator();
                self.midi_form(ui);
            });
        self.midi.open = open;
        if !open {
            self.learn(None);
        }
    }

    pub(crate) fn learn(&mut self, action: Option<ShowAction>) {
        if action == self.midi.learning {
            return;
        }
        let mut control = self.session.control();
        control.rig.midi.learning = action.is_some();
        control.rig.midi.learned = None;
        drop(control);
        self.midi.learning = action;
    }

    fn finish_learning(&mut self) {
        let learned = self.session.control().rig.midi.learned.take();
        if let Some((channel, note)) = learned
            && let Some(action) = self.midi.learning.take()
        {
            self.session.execute(Command::PutMidiBinding(MidiBinding {
                channel,
                note,
                action,
            }));
        }
    }

    fn midi_devices(&self, ui: &mut Ui) {
        let midi = self.session.control().rig.midi.clone();
        if let Some(problem) = &midi.problem {
            ui.colored_label(ui.visuals().warn_fg_color, format!("Kein MIDI. {problem}"));
        } else if midi.inputs.is_empty() {
            ui.weak("Kein MIDI-Gerät gefunden. Neue Geräte werden von selbst erkannt.");
        }
        for input in &midi.inputs {
            match &input.problem {
                None => ui.label(format!("Verbunden: {}", input.name)),
                Some(problem) => ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("{}: {problem}", input.name),
                ),
            };
        }
        if let Some((channel, note)) = midi.last {
            ui.weak(format!("Zuletzt gespielt: {}", note_name(channel, note)));
        }
    }

    fn midi_bindings(&mut self, ui: &mut Ui) {
        let mut bindings = self.session.project().midi_bindings.clone();
        if bindings.is_empty() {
            ui.weak("Noch keine Note zugeordnet.");
            return;
        }
        bindings.sort_by_key(|b| (b.channel, b.note));
        let mut remove = None;
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                Grid::new("bindings").striped(true).show(ui, |ui| {
                    for binding in &bindings {
                        let (channel, note) = (binding.channel, binding.note);
                        ui.label(note_name(channel, note));
                        ui.label(describe(self.session.project(), &binding.action));
                        if ui.button("Entfernen").clicked() {
                            remove = Some(Command::RemoveMidiBinding { channel, note });
                        }
                        ui.end_row();
                    }
                });
            });
        if let Some(command) = remove {
            self.session.execute(command);
        }
    }

    fn midi_form(&mut self, ui: &mut Ui) {
        if let Some(action) = &self.midi.learning {
            let action = describe(self.session.project(), action);
            ui.strong(format!("Jetzt die Note für „{action}“ spielen."));
            if ui.button("Abbrechen").clicked() {
                self.learn(None);
            }
            return;
        }
        ui.horizontal(|ui| {
            let label = ui.label("Neue Note für");
            ComboBox::from_id_salt("kind")
                .selected_text(self.midi.kind.name())
                .width(230.0)
                .show_ui(ui, |ui| {
                    for kind in Kind::ALL {
                        ui.selectable_value(&mut self.midi.kind, kind, kind.name());
                    }
                })
                .response
                .labelled_by(label.id);
        });
        let project = self.session.project();
        match self.midi.kind {
            Kind::Load | Kind::Preload => {
                let songs = project.songs.values().map(|s| (s.id, s.title.as_str()));
                choose(ui, "Song", &mut self.midi.song, songs.collect());
            }
            Kind::Shape => {
                let shapes = project.shapes.values().map(|s| (s.id, s.name.as_str()));
                choose(ui, "Form", &mut self.midi.shape, shapes.collect());
                ui.weak("Die Form bekommt die Effekte, die links gerade angehakt sind.");
            }
            _ => {}
        }
        let action = self.chosen_action();
        let learn = Button::new("Note anlernen");
        if ui.add_enabled(action.is_some(), learn).clicked() {
            self.learn(action);
        }
        ui.weak("Hat eine Note schon eine Aufgabe, wird diese ersetzt.");
    }

    fn chosen_action(&self) -> Option<ShowAction> {
        let project = self.session.project();
        let song = self.midi.song.filter(|id| project.songs.contains_key(id));
        let shape = self.midi.shape;
        let shape = shape.filter(|id| project.shapes.contains_key(id));
        Some(match self.midi.kind {
            Kind::Load => ShowAction::Load { song: song? },
            Kind::Preload => ShowAction::Preload { song: song? },
            Kind::Play => ShowAction::Play,
            Kind::Pause => ShowAction::Pause,
            Kind::TogglePlay => ShowAction::TogglePlay,
            Kind::ReturnToStart => ShowAction::ReturnToStart,
            Kind::Shape => ShowAction::HoldShape {
                shape: shape?,
                effects: self.session.look().effects(),
                targets: Targets::All,
            },
            Kind::Blackout => ShowAction::Blackout,
        })
    }
}

fn choose<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &str,
    chosen: &mut Option<T>,
    mut all: Vec<(T, &str)>,
) {
    all.sort_by_key(|(_, name)| name.to_lowercase());
    let name = all.iter().find(|(id, _)| Some(*id) == *chosen);
    let name = name.map_or("Bitte wählen", |(_, name)| name);
    ui.horizontal(|ui| {
        let label = ui.label(label);
        ComboBox::from_id_salt("target")
            .selected_text(name)
            .width(280.0)
            .show_ui(ui, |ui| {
                for (id, name) in all {
                    ui.selectable_value(chosen, Some(id), name);
                }
            })
            .response
            .labelled_by(label.id);
    });
}

fn describe(project: &Project, action: &ShowAction) -> String {
    let song = |id| project.songs.get(id).map_or("?", |s| &s.title);
    match action {
        ShowAction::Load { song: id } => format!("Laden: {}", song(id)),
        ShowAction::Preload { song: id } => format!("Vorladen: {}", song(id)),
        ShowAction::Play => Kind::Play.name().into(),
        ShowAction::Pause => Kind::Pause.name().into(),
        ShowAction::TogglePlay => Kind::TogglePlay.name().into(),
        ShowAction::ReturnToStart => Kind::ReturnToStart.name().into(),
        ShowAction::HoldShape { shape, .. } => {
            let name = project.shapes.get(shape).map_or("?", |s| &s.name);
            format!("Form: {name}")
        }
        ShowAction::Blackout => Kind::Blackout.name().into(),
    }
}

/// Programs disagree on octave numbers, so the plain number is shown as well.
pub(crate) fn note_name(channel: u8, note: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let name = NAMES[usize::from(note % 12)];
    let octave = i32::from(note / 12) - 2;
    format!("{name}{octave} ({note}), Kanal {}", channel + 1)
}

#[cfg(test)]
mod tests {
    use egui_kittest::{Harness, kittest::Queryable};
    use midi_sync::{Event, Message};

    use super::*;
    use crate::stage::handle_midi;
    use crate::ui::tests::{click, harness, lit};

    fn play(h: &mut Harness<'_, App>, bytes: [u8; 3]) {
        let message = Message::parse(&bytes).unwrap();
        handle_midi(&mut h.state().session.control(), Event::Message(message));
        h.run_steps(3);
    }

    #[test]
    fn learned_note_shows_a_shape_while_held() {
        let mut h = harness();
        click(&mut h, "Scharf schalten");
        click(&mut h, "MIDI-Noten");
        play(&mut h, [0x90, 60, 100]);
        assert_eq!(lit(&mut h), [false], "not assigned yet");
        let shapes = &h.state().session.project().shapes;
        let tunnel = shapes.values().find(|s| s.name == "Tunnel").unwrap().id;
        h.state_mut().midi.kind = Kind::Shape;
        h.state_mut().midi.shape = Some(tunnel);
        h.run_steps(2);
        click(&mut h, "Note anlernen");
        play(&mut h, [0x90, 60, 100]);
        assert_eq!(lit(&mut h), [false], "learning does not trigger it");
        assert!(h.query_by_label("Form: Tunnel").is_some());

        play(&mut h, [0x90, 60, 100]);
        assert_eq!(lit(&mut h), [true]);
        play(&mut h, [0x90, 60, 0]);
        assert_eq!(lit(&mut h), [false]);
        play(&mut h, [0x90, 60, 100]);
        handle_midi(&mut h.state().session.control(), Event::Lost);
        assert_eq!(lit(&mut h), [false], "unplugged while held");
        click(&mut h, "Entfernen");
        play(&mut h, [0x90, 60, 100]);
        assert_eq!(lit(&mut h), [false]);
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn closing_the_window_ends_learning() {
        let mut h = harness();
        click(&mut h, "MIDI-Noten");
        h.state_mut().midi.kind = Kind::Blackout;
        h.run_steps(2);
        click(&mut h, "Note anlernen");
        assert!(h.state().session.control().rig.midi.learning);
        click(&mut h, "MIDI-Noten");
        assert!(!h.state().session.control().rig.midi.learning);
        play(&mut h, [0x90, 1, 1]);
        assert!(h.state().session.project().midi_bindings.is_empty());
    }

    #[test]
    fn window_leaves_the_blackout_button_free() {
        let mut h = harness();
        click(&mut h, "MIDI-Noten");
        let title = h.get_by_label("MIDI-Noten zuordnen").rect();
        h.drag_at(title.center());
        h.drop_at(h.get_by_label("Scharf schalten").rect().center());
        h.run_steps(3);
        let title = h.get_by_label("MIDI-Noten zuordnen").rect();
        assert!(title.top() >= h.get_by_label("Scharf schalten").rect().bottom());
    }

    #[test]
    fn names_of_notes() {
        assert_eq!(note_name(0, 60), "C3 (60), Kanal 1");
        assert_eq!(note_name(15, 1), "C#-2 (1), Kanal 16");
    }
}
