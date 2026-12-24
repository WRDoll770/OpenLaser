//! Carries out what happens during a show, no matter whether a MIDI note, a
//! button or a script asks for it.
//!
//! Pure logic: everything with sound and light sits behind [`Rig`].

use std::sync::Arc;

use core_model::{Effects, Project, Shape, ShapeId, ShowAction, Song, Targets};

/// The player and the lasers. Nothing here may wait; whatever goes wrong is
/// reported by the implementation and must not stop the show.
pub trait Rig {
    /// Makes a song the current one, waiting at its start.
    fn load(&mut self, project: &Project, song: &Song);
    fn preload(&mut self, song: &Song);
    fn play(&mut self);
    fn pause(&mut self);
    fn toggle_play(&mut self);
    fn return_to_start(&mut self);
    fn light_on(&mut self, slot: usize, shape: &Shape, effects: &Effects, targets: &Targets);
    fn light_off(&mut self, slot: usize);
    fn blackout(&mut self);
    /// Cues, shapes or songs may have changed.
    fn project_changed(&mut self, project: &Project);
}

/// What started an action, and so what ends a held shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Channel `0..=15`.
    Note { channel: u8, note: u8 },
    /// Button of a shape in the app.
    Button(ShapeId),
    /// Shown for a limited time; the number tells several apart.
    Timed(u32),
    /// Anything else in the app.
    App,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ShowError {
    #[error("Der Song ist nicht mehr in der Library.")]
    UnknownSong,
    #[error("Die Form ist nicht mehr in der Library.")]
    UnknownShape,
    #[error("Mehr als {0} Formen gleichzeitig gehen nicht.")]
    TooManyShapes(usize),
}

pub struct ShowControl<R> {
    pub rig: R,
    project: Arc<Project>,
    /// Who holds which live slot.
    held: Vec<Option<Trigger>>,
}

impl<R: Rig> ShowControl<R> {
    /// `slots` live shapes of the rig, from 0, belong to this show control.
    pub fn new(rig: R, slots: usize) -> Self {
        Self {
            rig,
            project: Arc::default(),
            held: vec![None; slots],
        }
    }

    pub fn project(&self) -> &Arc<Project> {
        &self.project
    }

    pub fn set_project(&mut self, project: Arc<Project>) {
        self.project = project;
        self.release_where(
            |trigger, project| matches!(trigger, Trigger::Button(id) if !project.shapes.contains_key(id)),
        );
        self.rig.project_changed(&self.project);
    }

    pub fn perform(&mut self, trigger: Trigger, action: &ShowAction) -> Result<(), ShowError> {
        let song = |id| self.project.songs.get(id).ok_or(ShowError::UnknownSong);
        match action {
            ShowAction::Load { song: id } => self.rig.load(&self.project, song(id)?),
            ShowAction::Preload { song: id } => self.rig.preload(song(id)?),
            ShowAction::Play => self.rig.play(),
            ShowAction::Pause => self.rig.pause(),
            ShowAction::TogglePlay => self.rig.toggle_play(),
            ShowAction::ReturnToStart => self.rig.return_to_start(),
            ShowAction::Blackout => self.rig.blackout(),
            ShowAction::HoldShape {
                shape,
                effects,
                targets,
            } => {
                let shape = self.project.shapes.get(shape);
                let shape = shape.ok_or(ShowError::UnknownShape)?;
                // A repeated note starts its shape anew in the same place.
                let slot = self
                    .slot_of(trigger)
                    .or_else(|| self.held.iter().position(Option::is_none))
                    .ok_or(ShowError::TooManyShapes(self.held.len()))?;
                self.held[slot] = Some(trigger);
                self.rig.light_on(slot, shape, effects, targets);
            }
        }
        Ok(())
    }

    /// A MIDI note goes down. Notes without a binding do nothing.
    pub fn note_on(&mut self, channel: u8, note: u8) -> Result<(), ShowError> {
        let project = self.project.clone();
        let mut bindings = project.midi_bindings.iter();
        match bindings.find(|b| (b.channel, b.note) == (channel, note)) {
            Some(binding) => self.perform(Trigger::Note { channel, note }, &binding.action),
            None => Ok(()),
        }
    }

    /// Ends the shape that the trigger holds, whatever it is bound to by now.
    pub fn release(&mut self, trigger: Trigger) {
        self.release_where(|held, _| *held == trigger);
    }

    /// Ends all shapes held by notes, of one channel or of all of them. For
    /// "all notes off" and for an unplugged keyboard.
    pub fn release_notes(&mut self, only: Option<u8>) {
        self.release_where(|held, _| {
            matches!(held, Trigger::Note { channel, .. } if only.is_none_or(|c| c == *channel))
        });
    }

    pub fn is_held(&self, trigger: Trigger) -> bool {
        self.slot_of(trigger).is_some()
    }

    fn slot_of(&self, trigger: Trigger) -> Option<usize> {
        self.held.iter().position(|held| *held == Some(trigger))
    }

    fn release_where(&mut self, matches: impl Fn(&Trigger, &Project) -> bool) {
        for (slot, held) in self.held.iter_mut().enumerate() {
            if held.as_ref().is_some_and(|t| matches(t, &self.project)) {
                *held = None;
                self.rig.light_off(slot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core_model::{Command, Geometry, History, MidiBinding, Point, SongId, VectorPath};

    use super::*;

    /// Writes down what it is told.
    #[derive(Default)]
    struct Log(Vec<String>);

    impl Rig for Log {
        fn load(&mut self, _: &Project, song: &Song) {
            self.0.push(format!("load {}", song.title));
        }
        fn preload(&mut self, song: &Song) {
            self.0.push(format!("preload {}", song.title));
        }
        fn play(&mut self) {
            self.0.push("play".into());
        }
        fn pause(&mut self) {
            self.0.push("pause".into());
        }
        fn toggle_play(&mut self) {
            self.0.push("toggle".into());
        }
        fn return_to_start(&mut self) {
            self.0.push("start".into());
        }
        fn light_on(&mut self, slot: usize, shape: &Shape, _: &Effects, _: &Targets) {
            self.0.push(format!("on {slot} {}", shape.name));
        }
        fn light_off(&mut self, slot: usize) {
            self.0.push(format!("off {slot}"));
        }
        fn blackout(&mut self) {
            self.0.push("blackout".into());
        }
        fn project_changed(&mut self, _: &Project) {}
    }

    struct Setup {
        history: History,
        control: ShowControl<Log>,
        song: SongId,
        shape: ShapeId,
    }

    impl Setup {
        fn new() -> Self {
            let song = Song::new("A", "a.wav", 10.0);
            let shape = Shape::new(
                "Kreis",
                vec![VectorPath {
                    color: core_model::Color::new(1.0, 1.0, 1.0),
                    geometry: Geometry::Circle {
                        center: Point::default(),
                        radius: 0.5,
                    },
                }],
            );
            let mut setup = Self {
                history: History::default(),
                control: ShowControl::new(Log::default(), 2),
                song: song.id,
                shape: shape.id,
            };
            setup.edit(Command::PutSong(Box::new(song)));
            setup.edit(Command::PutShape(shape));
            setup
        }

        fn edit(&mut self, command: Command) {
            self.history.execute(command).unwrap();
            let project = Arc::new(self.history.project().clone());
            self.control.set_project(project);
        }

        fn bind(&mut self, note: u8, action: ShowAction) {
            self.edit(Command::PutMidiBinding(MidiBinding {
                channel: 0,
                note,
                action,
            }));
        }

        fn hold(&self) -> ShowAction {
            ShowAction::HoldShape {
                shape: self.shape,
                effects: Effects::default(),
                targets: Targets::All,
            }
        }

        fn log(&mut self) -> Vec<String> {
            std::mem::take(&mut self.control.rig.0)
        }
    }

    #[test]
    fn notes_reach_every_transport_action() {
        let mut s = Setup::new();
        let song = s.song;
        let actions = [
            ShowAction::Preload { song },
            ShowAction::Load { song },
            ShowAction::Play,
            ShowAction::Pause,
            ShowAction::TogglePlay,
            ShowAction::ReturnToStart,
            ShowAction::Blackout,
        ];
        for (note, action) in (60..).zip(actions) {
            s.bind(note, action);
        }
        for note in 60..70 {
            assert_eq!(s.control.note_on(0, note), Ok(()));
        }
        s.control.note_on(1, 60).unwrap(); // Another channel.
        let expected = [
            "preload A",
            "load A",
            "play",
            "pause",
            "toggle",
            "start",
            "blackout",
        ];
        assert_eq!(s.log(), expected);
    }

    #[test]
    fn shape_ends_with_its_note_even_if_rebound_meanwhile() {
        let mut s = Setup::new();
        s.bind(60, s.hold());
        s.control.note_on(0, 60).unwrap();
        s.control.note_on(0, 60).unwrap(); // Repeated without release.
        s.bind(60, ShowAction::Play);
        let trigger = Trigger::Note {
            channel: 0,
            note: 60,
        };
        s.control.release(trigger);
        s.control.release(trigger);
        assert_eq!(s.log(), ["on 0 Kreis", "on 0 Kreis", "off 0"]);
    }

    #[test]
    fn slots_are_shared_and_run_out_with_a_message() {
        let mut s = Setup::new();
        let hold = s.hold();
        let note = |note| Trigger::Note { channel: 3, note };
        s.control.perform(Trigger::Button(s.shape), &hold).unwrap();
        s.control.perform(note(1), &hold).unwrap();
        let full = s.control.perform(note(2), &hold);
        assert_eq!(full, Err(ShowError::TooManyShapes(2)));
        s.control.release_notes(Some(4));
        s.control.release_notes(Some(3));
        assert!(s.control.is_held(Trigger::Button(s.shape)));
        s.control.perform(note(2), &hold).unwrap();
        s.edit(Command::RemoveShape(s.shape));
        s.control.release_notes(None);
        assert_eq!(
            s.log(),
            [
                "on 0 Kreis",
                "on 1 Kreis",
                "off 1",
                "on 1 Kreis",
                "off 0",
                "off 1"
            ]
        );
    }

    #[test]
    fn missing_song_is_an_error_and_nothing_else_happens() {
        let mut s = Setup::new();
        let load = ShowAction::Load {
            song: SongId::new(),
        };
        let trigger = Trigger::Note {
            channel: 0,
            note: 0,
        };
        assert_eq!(
            s.control.perform(trigger, &load),
            Err(ShowError::UnknownSong)
        );
        assert!(s.log().is_empty());
    }
}
