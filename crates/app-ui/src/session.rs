//! Application state without any drawing: keeps the laser engine in step with
//! the project, whichever way the project was changed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use audio_engine::{AudioError, AudioPlayer, PlayerEvent, probe};
use core_model::{
    Color, Command, Effects, Geometry, History, InterfaceConfig, InterfaceId, Lfo, Param, Point,
    Project, Shape, ShapeId, Song, SongId, Strobe, Targets, Transport, VectorPath, Waveform,
};
use laser_engine::{DriverRegistry, EngineError, LIVE_SLOTS, LaserEngine, Show};
use storage::{Autosave, StorageError, Store};

/// Slot of the shape that is being drawn; the others are for the library.
const DRAWING_SLOT: usize = LIVE_SLOTS - 1;

/// Quick effects for all live shapes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveLook {
    pub bpm: f64,
    pub rotate: bool,
    pub pulse: bool,
    pub strobe: bool,
}

impl LiveLook {
    fn effects(self) -> Effects {
        let mut effects = Effects::default();
        if self.rotate {
            effects.rotation = Param::modulated(0.0, lfo(Waveform::Saw, 8.0));
        }
        if self.pulse {
            effects.zoom = Param::modulated(
                0.8,
                Lfo {
                    amount: 0.2,
                    ..lfo(Waveform::Sine, 2.0)
                },
            );
        }
        if self.strobe {
            effects.strobe = Some(Strobe {
                period_beats: 0.5,
                duty: 0.5,
            });
        }
        effects
    }
}

fn lfo(wave: Waveform, period_beats: f32) -> Lfo {
    Lfo {
        wave,
        period_beats,
        amount: 1.0,
        phase: 0.0,
    }
}

pub struct Session {
    history: History,
    pub engine: LaserEngine,
    pub drivers: DriverRegistry,
    /// Settings each running interface was last given.
    running: BTreeMap<InterfaceId, InterfaceConfig>,
    /// Interface being edited. Already active on the laser, but not yet an undo step.
    draft: Option<InterfaceConfig>,
    live: [Option<ShapeId>; DRAWING_SLOT],
    /// Unfinished drawing that is already shown on the lasers.
    drawing: Option<Shape>,
    look: LiveLook,
    /// `None` until [`Self::start_audio`].
    pub player: Option<AudioPlayer>,
    /// Why there is no sound at the moment.
    pub sound_problem: Option<String>,
    /// Song whose cues the lasers follow.
    show: Option<SongId>,
    imports: (Sender<Imported>, Receiver<Imported>),
    importing: usize,
    /// Last problem, for display.
    pub error: Option<String>,
    /// `None` if the library could not be opened; the file is then not touched.
    autosave: Option<Autosave>,
    save_failed: Option<String>,
}

type Imported = (PathBuf, Result<Song, AudioError>);

impl Session {
    /// Opens the library and saves every change to it from then on. If that is
    /// not possible the program still works, only without saving.
    pub fn open(library: &Path) -> Self {
        match open_library(library) {
            Ok((autosave, project)) => {
                let is_new = project.is_none();
                let mut session = Self::with_project(project.unwrap_or_else(starter_project));
                session.autosave = Some(autosave);
                if is_new {
                    session.save();
                }
                session
            }
            Err(error) => Self::unsaved(&error.to_string()),
        }
    }

    /// Starts with the default project and does not save anything.
    pub fn unsaved(reason: &str) -> Self {
        let mut session = Self::with_project(starter_project());
        session.save_failed = Some(reason.to_owned());
        session
    }

    fn with_project(project: Project) -> Self {
        let mut session = Self {
            history: History::new(project),
            engine: LaserEngine::new(),
            drivers: DriverRegistry::with_builtin(),
            running: BTreeMap::new(),
            draft: None,
            live: [None; DRAWING_SLOT],
            drawing: None,
            look: LiveLook {
                bpm: 120.0,
                rotate: false,
                pulse: false,
                strobe: false,
            },
            player: None,
            sound_problem: None,
            show: None,
            imports: channel(),
            importing: 0,
            error: None,
            autosave: None,
            save_failed: None,
        };
        session.sync();
        session
    }

    /// Opens the sound card. Without one everything else still works.
    pub fn start_audio(&mut self) {
        match AudioPlayer::new(self.engine.epoch()) {
            Ok(player) => self.player = Some(player),
            Err(error) => self.sound_problem = Some(error.to_string()),
        }
    }

    /// Adds audio files to the library, in the background.
    pub fn import(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        self.importing += files.len();
        let results = self.imports.0.clone();
        std::thread::spawn(move || {
            for file in files {
                let song = probe(&file).map(|info| {
                    let title = file.file_stem().unwrap_or_default().to_string_lossy();
                    Song::new(title, &file, info.duration_s)
                });
                if results.send((file, song)).is_err() {
                    return; // The program is closing.
                }
            }
        });
    }

    /// Number of files still being imported.
    pub fn importing(&self) -> usize {
        self.importing
    }

    /// Makes a song the current one, waiting at its start.
    pub fn load_song(&mut self, id: SongId) {
        let Some(song) = self.history.project().songs.get(&id) else {
            return;
        };
        let Some(player) = &mut self.player else {
            return;
        };
        player.load(id, &song.audio_file);
        // Stops the lasers' transport before they get the new cues.
        self.poll_player();
        self.show = Some(id);
        self.update_show();
    }

    pub fn preload_song(&mut self, id: SongId) {
        if let Some(song) = self.history.project().songs.get(&id)
            && let Some(player) = &mut self.player
        {
            player.preload(id, &song.audio_file);
        }
    }

    /// Takes in whatever happened in the background. Call it in every frame.
    pub fn poll(&mut self) {
        while let Ok((file, result)) = self.imports.1.try_recv() {
            self.importing -= 1;
            match result {
                Ok(song) => self.execute(Command::PutSong(Box::new(song))),
                Err(error) => {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    self.error = Some(format!("{name}: {error}"));
                }
            }
        }
        self.poll_player();
    }

    fn poll_player(&mut self) {
        let events = self.player.as_mut().map(AudioPlayer::poll);
        for event in events.unwrap_or_default() {
            match event {
                PlayerEvent::Transport(transport) => self.follow(transport),
                PlayerEvent::LoadFailed(id, error) | PlayerEvent::ReadFailed(id, error) => {
                    self.error = Some(format!("{}: {error}", self.song_title(id)));
                }
                PlayerEvent::SoundCardLost(reason) => self.sound_problem = Some(reason),
                PlayerEvent::SoundCardReady => self.sound_problem = None,
                PlayerEvent::Loaded(_) | PlayerEvent::Preloaded(_) | PlayerEvent::Finished(_) => {}
            }
        }
    }

    fn follow(&mut self, transport: Transport) {
        let result = self.engine.set_transport(transport);
        self.report(result);
    }

    pub fn song_title(&self, id: SongId) -> &str {
        let song = self.project().songs.get(&id);
        song.map_or("Gelöschter Song", |s| &s.title)
    }

    /// Hands the cues of the current song to the lasers. A song that was deleted
    /// meanwhile keeps playing with the cues it had.
    fn update_show(&mut self) {
        if let Some(id) = self.show
            && self.project().songs.contains_key(&id)
        {
            let result = Show::for_song(self.project(), id)
                .map_err(EngineError::from)
                .and_then(|show| self.engine.set_show(show));
            self.report(result);
        }
    }

    /// Why changes are currently not being saved.
    pub fn save_problem(&mut self) -> Option<&str> {
        if let Some(result) = self.autosave.as_ref().and_then(Autosave::poll) {
            self.save_failed = result.err().map(|e| e.to_string());
        }
        self.save_failed.as_deref()
    }

    fn save(&mut self) {
        if let Some(autosave) = &self.autosave
            && let Err(error) = autosave.save(self.project().clone())
        {
            self.save_failed = Some(error.to_string());
        }
    }

    pub fn project(&self) -> &Project {
        self.history.project()
    }

    pub fn execute(&mut self, command: Command) {
        self.commit_draft();
        self.run(command);
    }

    fn run(&mut self, command: Command) {
        match self.history.execute(command) {
            Ok(()) => {
                self.error = None;
                self.save();
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        self.update_show();
        self.sync();
    }

    pub fn undo(&mut self) {
        self.commit_draft();
        if self.history.undo() {
            self.save();
        }
        self.update_show();
        self.sync();
    }

    pub fn redo(&mut self) {
        self.commit_draft();
        if self.history.redo() {
            self.save();
        }
        self.update_show();
        self.sync();
    }

    /// Current settings including an edit in progress.
    pub fn interface(&self, id: InterfaceId) -> Option<&InterfaceConfig> {
        self.draft
            .as_ref()
            .filter(|d| d.id == id)
            .or_else(|| self.project().interfaces.get(&id))
    }

    /// Applies an edit to the laser at once. A whole slider movement becomes one
    /// undo step through [`Self::commit_draft`].
    pub fn edit_interface(&mut self, config: InterfaceConfig) {
        if self.draft.as_ref().is_some_and(|d| d.id != config.id) {
            self.commit_draft();
        }
        if let Err(e) = config.validate() {
            self.error = Some(e.to_string());
            return;
        }
        self.draft = Some(config);
        self.sync();
    }

    pub fn commit_draft(&mut self) {
        if let Some(draft) = self.draft.take()
            && self.project().interfaces.get(&draft.id) != Some(&draft)
        {
            self.run(Command::PutInterface(draft));
        }
    }

    pub fn add_interface(&mut self) -> InterfaceId {
        let taken = |name: &str| self.project().interfaces.values().any(|i| i.name == name);
        let name = (1..)
            .map(|n| format!("Laser {n}"))
            .find(|name| !taken(name))
            .expect("an unused number always exists");
        let config = InterfaceConfig::new(name);
        let id = config.id;
        self.execute(Command::PutInterface(config));
        id
    }

    pub fn is_live(&self, shape: ShapeId) -> bool {
        self.live.contains(&Some(shape))
    }

    pub fn toggle_live(&mut self, shape: ShapeId) {
        if let Some(slot) = self.live.iter().position(|s| *s == Some(shape)) {
            self.live[slot] = None;
            let result = self.engine.live_off(slot);
            self.report(result);
        } else if let Some(slot) = self.live.iter().position(Option::is_none) {
            self.live[slot] = Some(shape);
            self.show_live(slot);
        } else {
            self.error = Some(format!(
                "Mehr als {DRAWING_SLOT} Formen gleichzeitig gehen nicht."
            ));
        }
    }

    pub fn look(&self) -> LiveLook {
        self.look
    }

    pub fn set_look(&mut self, look: LiveLook) {
        if look.bpm != self.look.bpm {
            let result = self.engine.set_live_bpm(look.bpm);
            self.report(result);
        }
        let effects_changed = LiveLook {
            bpm: look.bpm,
            ..self.look
        } != look;
        self.look = look;
        if effects_changed {
            for slot in 0..DRAWING_SLOT {
                self.show_live(slot);
            }
            if let Some(shape) = self.drawing.take() {
                self.show_drawing(Some(shape));
            }
        }
    }

    /// Shows an unfinished drawing on the lasers, or takes it off again.
    pub fn show_drawing(&mut self, shape: Option<Shape>) {
        let result = match &shape {
            Some(shape) => self.engine.live_on(
                DRAWING_SLOT,
                shape.clone(),
                self.look.effects(),
                &Targets::All,
            ),
            None if self.drawing.is_some() => self.engine.live_off(DRAWING_SLOT),
            None => Ok(()),
        };
        self.drawing = shape;
        self.report(result);
    }

    /// A name that no shape has yet.
    pub fn free_shape_name(&self) -> String {
        let taken = |name: &str| self.project().shapes.values().any(|s| s.name == name);
        (1..)
            .map(|n| format!("Zeichnung {n}"))
            .find(|name| !taken(name))
            .expect("an unused number always exists")
    }

    fn show_live(&mut self, slot: usize) {
        let Some(shape) = self.live[slot].and_then(|id| self.project().shapes.get(&id)) else {
            return;
        };
        let shape = shape.clone();
        let result = self
            .engine
            .live_on(slot, shape, self.look.effects(), &Targets::All);
        self.report(result);
    }

    /// Brings the engine in line with the project.
    fn sync(&mut self) {
        let mut wanted = self.project().interfaces.clone();
        if let Some(draft) = &self.draft {
            wanted.insert(draft.id, draft.clone());
        }
        let outdated: Vec<_> = self
            .running
            .iter()
            .filter(|(id, now)| wanted.get(id).is_none_or(|w| w.driver != now.driver))
            .map(|(id, _)| *id)
            .collect();
        for id in outdated {
            self.running.remove(&id);
            let result = self.engine.remove_interface(id);
            self.report(result);
        }
        for (id, config) in wanted {
            let result = match self.running.get(&id) {
                Some(now) if *now == config => continue,
                Some(_) => self.engine.update_interface(config.clone()),
                None => self
                    .drivers
                    .open(&config.driver)
                    .map_err(EngineError::from)
                    .and_then(|device| self.engine.add_interface(config.clone(), device)),
            };
            if result.is_ok() {
                self.running.insert(id, config);
            }
            self.report(result);
        }
        for slot in 0..DRAWING_SLOT {
            if self.live[slot].is_some_and(|id| !self.project().shapes.contains_key(&id)) {
                self.live[slot] = None;
                let result = self.engine.live_off(slot);
                self.report(result);
            }
        }
    }

    fn report(&mut self, result: Result<(), EngineError>) {
        if let Err(e) = result {
            self.error = Some(e.to_string());
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A control may still be held while the window closes.
        self.commit_draft();
    }
}

fn open_library(path: &Path) -> Result<(Autosave, Option<Project>), StorageError> {
    let (store, project) = Store::open(path)?;
    Ok((Autosave::start(store)?, project))
}

fn starter_project() -> Project {
    let mut project = Project::default();
    for shape in starter_shapes() {
        project.shapes.insert(shape.id, shape);
    }
    let laser = InterfaceConfig::new("Laser 1");
    project.interfaces.insert(laser.id, laser);
    project
}

fn starter_shapes() -> Vec<Shape> {
    let shape = |name: &str, (r, g, b), geometry| {
        let color = Color::new(r, g, b);
        Shape::new(name, vec![VectorPath { color, geometry }])
    };
    let points = |list: &[(f32, f32)]| list.iter().map(|(x, y)| Point::new(*x, *y)).collect();
    vec![
        shape(
            "Tunnel",
            (0.1, 0.5, 1.0),
            Geometry::Circle {
                center: Point::default(),
                radius: 0.7,
            },
        ),
        shape(
            "Fächer",
            (0.1, 1.0, 0.2),
            Geometry::BeamFan {
                from: Point::new(-0.8, 0.0),
                to: Point::new(0.8, 0.0),
                count: 9,
            },
        ),
        shape(
            "Quadrat",
            (1.0, 0.1, 0.1),
            Geometry::Polygon {
                points: points(&[(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)]),
            },
        ),
        shape(
            "Dreieck",
            (1.0, 0.8, 0.0),
            Geometry::Polygon {
                points: points(&[(-0.52, -0.3), (0.52, -0.3), (0.0, 0.6)]),
            },
        ),
        shape(
            "Welle",
            (0.9, 0.1, 1.0),
            Geometry::Polyline {
                points: (0..=60)
                    .map(|i| {
                        let x = i as f32 / 30.0 - 1.0;
                        Point::new(x * 0.8, 0.3 * (x * std::f32::consts::TAU).sin())
                    })
                    .collect(),
            },
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only_interface(s: &Session) -> InterfaceConfig {
        s.project().interfaces.values().next().unwrap().clone()
    }

    #[test]
    fn slider_movement_is_one_undo_step() {
        let mut s = Session::unsaved("test");
        let mut config = only_interface(&s);
        let id = config.id;
        for ms in 1..=50 {
            config.sync_offset_ms = ms as f32;
            s.edit_interface(config.clone());
            assert_eq!(s.running[&id].sync_offset_ms, ms as f32, "active at once");
        }
        s.commit_draft();
        assert_eq!(only_interface(&s).sync_offset_ms, 50.0);
        s.undo();
        assert_eq!(only_interface(&s).sync_offset_ms, 0.0);
        assert_eq!(s.running[&id].sync_offset_ms, 0.0);
        assert_eq!(s.error, None);
    }

    #[test]
    fn engine_follows_adding_removing_and_undo() {
        let mut s = Session::unsaved("test");
        let id = s.add_interface();
        assert_eq!(s.project().interfaces[&id].name, "Laser 2");
        assert!(s.engine.stats(id).is_some());
        s.execute(Command::RemoveInterface(id));
        assert!(s.engine.stats(id).is_none());
        s.undo();
        assert!(s.engine.stats(id).is_some());
        assert!(!s.engine.is_armed(), "nothing arms by itself");
    }

    #[test]
    fn unknown_driver_is_reported_and_the_rest_keeps_running() {
        let mut s = Session::unsaved("test");
        let mut broken = InterfaceConfig::new("Neu");
        broken.driver.id = "gibt-es-nicht".into();
        let id = broken.id;
        s.execute(Command::PutInterface(broken));
        assert!(s.error.is_some());
        assert!(s.engine.stats(id).is_none());
        assert!(s.engine.stats(only_running(&s)).is_some());
    }

    #[test]
    fn everything_is_back_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let mut s = Session::open(&library);
        assert_eq!(s.save_problem(), None);
        let second = s.add_interface();
        let mut config = s.interface(second).unwrap().clone();
        config.sync_offset_ms = -80.0;
        s.edit_interface(config); // Still being dragged when the window closes.
        let mut expected = s.project().clone();
        expected.interfaces.get_mut(&second).unwrap().sync_offset_ms = -80.0;
        drop(s);

        let mut s = Session::open(&library);
        assert_eq!(s.project(), &expected);
        assert!(s.engine.stats(second).is_some(), "interfaces start again");
        assert!(!s.engine.is_armed(), "but dark");
        s.undo(); // Nothing to undo after a restart.
        s.execute(Command::RemoveInterface(second));
        drop(s);
        assert_eq!(Session::open(&library).project().interfaces.len(), 1);
    }

    #[test]
    fn unreadable_library_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let content = "kein SQLite ".repeat(100);
        std::fs::write(&library, &content).unwrap();
        let mut s = Session::open(&library);
        assert!(s.save_problem().is_some());
        s.add_interface();
        drop(s);
        assert_eq!(std::fs::read_to_string(&library).unwrap(), content);
    }

    fn only_running(s: &Session) -> InterfaceId {
        *s.running.keys().next().unwrap()
    }
}
