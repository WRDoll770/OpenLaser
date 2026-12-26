//! Player and lasers together, and the thread that keeps them going. The show
//! must not depend on the window being drawn: a minimised window draws nothing.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use audio_engine::{AudioPlayer, MixSound, PlayerEvent, Sound, StemPlay};
use core_model::{Effects, LaserCue, Project, Shape, ShowAction, Song, SongId, Targets, Transport};
use laser_engine::{EngineError, LIVE_SLOTS, LaserEngine, Show};
use midi_sync::{Event, InputInfo, Message, MidiInputs, MidiOutputs, Note};
use show_control::{Rig, ShowControl, ShowError, Trigger};

use crate::file_dialog::DialogEscape;
use crate::separation::StemFolder;
use crate::timecode::{TimecodeInput, follow_timecode};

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
    pub midi: MidiState,
    pub timecode: TimecodeInput,
    /// `None` without a library.
    pub stems: Option<StemFolder>,
    /// Shapes that go out by themselves, and when.
    timed: Vec<(Trigger, f64)>,
    timed_count: u32,
    /// `None` without MIDI.
    pub midi_out: Option<MidiOutputs>,
    transport: Transport,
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
            midi: MidiState::default(),
            timecode: TimecodeInput::default(),
            stems: None,
            timed: Vec::new(),
            timed_count: 0,
            midi_out: None,
            transport: Transport::default(),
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
                    self.transport = transport;
                    if let Some(out) = &self.midi_out {
                        out.set_transport(transport);
                    }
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

    /// Loads a mix that is not in the library. `project` contains it as a song.
    pub fn listen(&mut self, project: &Project, id: SongId, sound: Arc<MixSound>, position_s: f64) {
        let Some(player) = &mut self.player else {
            return;
        };
        player.load_at(id, Sound::Mix(sound), position_s);
        // Stops the lasers' transport before they get the new cues.
        self.poll();
        self.song = Some(id);
        self.show_cues(project, id);
    }

    pub fn song(&self) -> Option<SongId> {
        self.song
    }

    /// Starts sending. The latest state goes out at once.
    pub fn send_midi(&mut self, out: MidiOutputs, project: &Project) {
        out.set_transport(self.transport);
        self.midi_out = Some(out);
        self.project_changed(project);
    }

    fn show_cues(&mut self, project: &Project, song: SongId) {
        if let Some(out) = &self.midi_out
            && let Some(song) = project.songs.get(&song)
        {
            out.set_song(what_to_send(song));
        }
        let result = Show::for_song(project, song)
            .map_err(EngineError::from)
            .and_then(|show| self.engine.set_show(show));
        self.report(result);
    }
}

/// Shows a shape that goes out by itself.
pub fn show_for(control: &mut Control, action: &ShowAction, seconds: f64) -> Result<(), ShowError> {
    let stage = &mut control.rig;
    stage.timed_count = stage.timed_count.wrapping_add(1);
    let trigger = Trigger::Timed(stage.timed_count);
    let end_s = stage.engine.epoch().elapsed().as_secs_f64() + seconds;
    stage.timed.push((trigger, end_s));
    control.perform(trigger, action)
}

fn end_timed(control: &mut Control, now_s: f64) {
    let mut ended = Vec::new();
    control.rig.timed.retain(|(trigger, end_s)| {
        let goes_on = now_s < *end_s;
        if !goes_on {
            ended.push(*trigger);
        }
        goes_on
    });
    for trigger in ended {
        control.release(trigger);
    }
}

fn what_to_send(song: &Song) -> midi_sync::Song {
    let note = |cue: &LaserCue| {
        let map = song.tempo_map.as_ref()?;
        Some(Note {
            start_s: map.time_at(cue.start_beat),
            end_s: map.time_at(cue.start_beat + cue.length_beats),
            key: cue.note?,
        })
    };
    midi_sync::Song {
        start_s: song.timecode_start_s.unwrap_or_default(),
        notes: song.cues.iter().filter_map(note).collect(),
    }
}

fn sound(song: &Song, stems: Option<&StemFolder>) -> Sound {
    Sound::Song {
        file: song.audio_file.clone(),
        stems: stems.and_then(|folder| folder.files(song)),
    }
}

impl Rig for Stage {
    fn load(&mut self, project: &Project, song: &Song) {
        let Some(player) = &mut self.player else {
            return;
        };
        player.load(song.id, sound(song, self.stems.as_ref()));
        player.set_stems(song.id, &StemPlay::of(song));
        // Stops the lasers' transport before they get the new cues.
        self.poll();
        self.song = Some(song.id);
        self.show_cues(project, song.id);
    }

    fn preload(&mut self, song: &Song) {
        if let Some(player) = &mut self.player {
            player.preload(song.id, sound(song, self.stems.as_ref()));
            player.set_stems(song.id, &StemPlay::of(song));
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
        if let Some(out) = &mut self.midi_out {
            out.set_settings(&project.midi);
        }
        if let Some(player) = &mut self.player {
            for song in project.songs.values() {
                player.set_stems(song.id, &StemPlay::of(song));
            }
        }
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

/// What the window needs to know about MIDI.
#[derive(Debug, Clone, Default)]
pub struct MidiState {
    pub inputs: Vec<InputInfo>,
    /// Devices that can be sent to.
    pub outputs: Vec<InputInfo>,
    /// Why MIDI does not work at all.
    pub problem: Option<String>,
    /// Channel and number of the latest note.
    pub last: Option<(u8, u8)>,
    /// The next note is only written down in `learned` and does nothing.
    pub learning: bool,
    pub learned: Option<(u8, u8)>,
}

pub fn handle_midi(control: &mut Control, event: Event) {
    match event {
        Event::Message(Message::NoteOn { channel, note }) => {
            let midi = &mut control.rig.midi;
            midi.last = Some((channel, note));
            if std::mem::take(&mut midi.learning) {
                midi.learned = midi.last;
            } else if let Err(error) = control.note_on(channel, note) {
                control.rig.error = Some(error.to_string());
            }
        }
        Event::Message(Message::NoteOff { channel, note }) => {
            control.release(Trigger::Note { channel, note });
        }
        Event::Message(Message::AllNotesOff { channel }) => control.release_notes(Some(channel)),
        Event::Timecode { source, tick, at } => {
            let epoch = control.rig.engine.epoch();
            let now_s = at.saturating_duration_since(epoch).as_secs_f64();
            control.rig.timecode.receive(source, tick, now_s);
        }
        Event::Lost => control.release_notes(None),
        Event::Outputs(outputs) => control.rig.midi.outputs = outputs,
        Event::Inputs(inputs) => control.rig.midi.inputs = inputs,
    }
}

enum Input {
    Midi(Event),
    Quit,
}

/// Keeps the show going until dropped.
pub struct ShowThread {
    // Dropped first, so that nothing arrives any more.
    midi: Option<MidiInputs>,
    inputs: Sender<Input>,
    control: SharedControl,
    thread: Option<JoinHandle<()>>,
}

impl ShowThread {
    pub fn start(control: SharedControl) -> std::io::Result<Self> {
        let (inputs, incoming) = channel();
        let thread = std::thread::Builder::new().name("show".into()).spawn({
            let control = control.clone();
            move || run(&control, &incoming)
        })?;
        Ok(Self {
            midi: None,
            inputs,
            control,
            thread: Some(thread),
        })
    }

    /// Listens to all MIDI devices. Call it on the main thread.
    pub fn listen_to_midi(&mut self) -> Result<(), String> {
        let inputs = self.inputs.clone();
        let report = move |event| {
            // Fails only while the program is closing.
            let _ = inputs.send(Input::Midi(event));
        };
        let mut control = self.control.lock();
        let out = MidiOutputs::start(midi_sync::NAME, control.rig.engine.epoch(), report.clone())?;
        let thru = out.thru();
        let project = control.project().clone();
        control.rig.send_midi(out, &project);
        drop(control);
        self.midi = Some(MidiInputs::start(midi_sync::NAME, report, Some(thru))?);
        Ok(())
    }
}

impl Drop for ShowThread {
    fn drop(&mut self) {
        self.midi = None;
        // Ends all notes that are still sounding on other devices.
        let out = self.control.lock().rig.midi_out.take();
        drop(out);
        let _ = self.inputs.send(Input::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(control: &SharedControl, incoming: &Receiver<Input>) {
    let mut escape = DialogEscape::default();
    loop {
        match incoming.recv_timeout(TICK) {
            Ok(Input::Midi(event)) => handle_midi(&mut control.lock(), event),
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Input::Quit) | Err(RecvTimeoutError::Disconnected) => return,
        }
        let mut control = control.lock();
        control.rig.poll();
        let now_s = control.rig.engine.epoch().elapsed().as_secs_f64();
        if escape.is_down() {
            control.rig.engine.blackout();
        }
        end_timed(&mut control, now_s);
        follow_timecode(&mut control, now_s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_shape_goes_out_by_itself() {
        let shared = SharedControl::new();
        let mut control = shared.lock();
        let shape = Shape::new(
            "Kreis",
            vec![core_model::VectorPath {
                color: core_model::Color::WHITE,
                geometry: core_model::Geometry::Circle {
                    center: Default::default(),
                    radius: 0.5,
                },
            }],
        );
        let action = ShowAction::HoldShape {
            shape: shape.id,
            effects: Effects::default(),
            targets: Targets::All,
        };
        let mut project = Project::default();
        project.shapes.insert(shape.id, shape);
        control.set_project(Arc::new(project));
        let now_s = control.rig.engine.epoch().elapsed().as_secs_f64();
        show_for(&mut control, &action, 5.0).unwrap();
        show_for(&mut control, &action, 20.0).unwrap();
        let held = |control: &Control| [1, 2].map(|n| control.is_held(Trigger::Timed(n)));
        end_timed(&mut control, now_s + 4.0);
        assert_eq!(held(&control), [true, true]);
        end_timed(&mut control, now_s + 10.0);
        assert_eq!(held(&control), [false, true]);
        end_timed(&mut control, now_s + 30.0);
        assert_eq!(held(&control), [false, false]);
    }
}
