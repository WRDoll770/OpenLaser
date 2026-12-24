//! Player and lasers together, and the thread that keeps them going. The show
//! must not depend on the window being drawn: a minimised window draws nothing.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use audio_engine::{AudioPlayer, PlayerEvent};
use core_model::{Effects, Project, Shape, Song, SongId, Targets};
use laser_engine::{EngineError, LIVE_SLOTS, LaserEngine, Show};
use show_control::{Rig, ShowControl};

/// Slot of the shape that is being drawn; the others belong to the show control.
pub const DRAWING_SLOT: usize = LIVE_SLOTS - 1;
/// How often the lasers hear from the player.
const TICK: Duration = Duration::from_millis(5);

pub type Control = ShowControl<Stage>;

pub struct Stage {
    pub engine: LaserEngine,
    /// `None` until [`Self::start_audio`].
    pub player: Option<AudioPlayer>,
    /// Why there is no sound at the moment.
    pub sound_problem: Option<String>,
    /// Last problem that has not been shown yet.
    pub error: Option<String>,
    /// Song whose cues the lasers follow.
    song: Option<SongId>,
    /// Titles for messages.
    titles: std::collections::BTreeMap<SongId, String>,
}

impl Stage {
    pub fn new() -> Self {
        Self {
            engine: LaserEngine::new(),
            player: None,
            sound_problem: None,
            error: None,
            song: None,
            titles: Default::default(),
        }
    }

    /// Opens the sound card. Without one everything else still works.
    pub fn start_audio(&mut self) {
        match AudioPlayer::new(self.engine.epoch()) {
            Ok(player) => self.player = Some(player),
            Err(error) => self.sound_problem = Some(error.to_string()),
        }
    }

    pub fn report(&mut self, result: Result<(), EngineError>) {
        if let Err(error) = result {
            self.error = Some(error.to_string());
        }
    }

    /// Passes on whatever the player has to say.
    pub fn poll(&mut self) {
        let events = self.player.as_mut().map(AudioPlayer::poll);
        for event in events.unwrap_or_default() {
            match event {
                PlayerEvent::Transport(transport) => {
                    let result = self.engine.set_transport(transport);
                    self.report(result);
                }
                PlayerEvent::LoadFailed(id, error) | PlayerEvent::ReadFailed(id, error) => {
                    let title = self.titles.get(&id).map_or("Gelöschter Song", |t| t);
                    self.error = Some(format!("{title}: {error}"));
                }
                PlayerEvent::SoundCardLost(reason) => self.sound_problem = Some(reason),
                PlayerEvent::SoundCardReady => self.sound_problem = None,
                PlayerEvent::Loaded(_) | PlayerEvent::Preloaded(_) | PlayerEvent::Finished(_) => {}
            }
        }
    }

    fn show_cues(&mut self, project: &Project, song: SongId) {
        let result = Show::for_song(project, song)
            .map_err(EngineError::from)
            .and_then(|show| self.engine.set_show(show));
        self.report(result);
    }
}

impl Rig for Stage {
    fn load(&mut self, project: &Project, song: &Song) {
        let Some(player) = &mut self.player else {
            return;
        };
        player.load(song.id, &song.audio_file);
        // Stops the lasers' transport before they get the new cues.
        self.poll();
        self.song = Some(song.id);
        self.show_cues(project, song.id);
    }

    fn preload(&mut self, song: &Song) {
        if let Some(player) = &mut self.player {
            player.preload(song.id, &song.audio_file);
        }
    }

    fn play(&mut self) {
        if let Some(player) = &mut self.player {
            player.play();
        }
    }

    fn pause(&mut self) {
        if let Some(player) = &mut self.player {
            player.pause();
        }
    }

    fn toggle_play(&mut self) {
        if let Some(player) = &mut self.player {
            player.toggle_play();
        }
    }

    fn return_to_start(&mut self) {
        if let Some(player) = &mut self.player {
            player.return_to_start();
        }
    }

    fn light_on(&mut self, slot: usize, shape: &Shape, effects: &Effects, targets: &Targets) {
        let result = self.engine.live_on(slot, shape.clone(), *effects, targets);
        self.report(result);
    }

    fn light_off(&mut self, slot: usize) {
        let result = self.engine.live_off(slot);
        self.report(result);
    }

    fn blackout(&mut self) {
        self.engine.blackout();
    }

    /// A song that was deleted meanwhile keeps playing with the cues it had.
    fn project_changed(&mut self, project: &Project) {
        let songs = project.songs.values();
        self.titles = songs.map(|s| (s.id, s.title.clone())).collect();
        if let Some(id) = self.song
            && project.songs.contains_key(&id)
        {
            self.show_cues(project, id);
        }
    }
}

/// The show control, shared between window and show thread. Both only hold it
/// for moments; the threads of sound card and lasers never touch it.
#[derive(Clone)]
pub struct SharedControl(Arc<Mutex<Control>>);

impl SharedControl {
    pub fn new() -> Self {
        let control = ShowControl::new(Stage::new(), DRAWING_SLOT);
        Self(Arc::new(Mutex::new(control)))
    }

    pub fn lock(&self) -> MutexGuard<'_, Control> {
        // Carrying on is better than a show that stops for good.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Keeps the show going until dropped.
pub struct ShowThread {
    quit: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ShowThread {
    pub fn start(control: SharedControl) -> std::io::Result<Self> {
        let (quit, end) = channel();
        let thread = std::thread::Builder::new()
            .name("show".into())
            .spawn(move || run(&control, &end))?;
        Ok(Self {
            quit: Some(quit),
            thread: Some(thread),
        })
    }
}

impl Drop for ShowThread {
    fn drop(&mut self) {
        self.quit = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(control: &SharedControl, end: &Receiver<()>) {
    while end.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
        control.lock().rig.poll();
    }
}
