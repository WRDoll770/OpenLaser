//! Application state without any drawing: keeps the laser engine in step with
//! the project, whichever way the project was changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, MutexGuard};

use audio_engine::{
    AudioError, DeckState, MixInput, MixSound, PlayerStatus, StemFiles, StemPlay, probe, render_mix,
};
use core_model::{
    AnalysisState, BlockedArea, Color, Command, Effects, Geometry, History, InterfaceConfig,
    InterfaceId, LaserId, Lfo, Mix, ModelError, Param, PlacedLaser, Point, Project, RoomZone,
    RoomZoneId, Shape, ShapeId, ShowAction, Song, SongId, Strobe, Targets, TempoMap, VectorPath,
    Waveform,
};
use laser_engine::{DriverRegistry, EngineError};
use show_control::Trigger;
use storage::{
    Autosave, BACKUP_EXTENSION, PACKAGE_EXTENSION, PackageError, SongPackage, StorageError, Store,
    file_name, read_backup, write_backup,
};

use crate::analysis::{Analyzer, Done, Job, Loudness};
use crate::assistant::Assistant;
use crate::login::{Lock, Login};
use crate::mix_orders::MixOrder;
use crate::separation::{Separation, StemFolder};
use crate::stage::{Control, DRAWING_SLOT, SharedControl, ShowThread};

/// Quick effects for all live shapes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveLook {
    pub bpm: f64,
    pub rotate: bool,
    pub pulse: bool,
    pub strobe: bool,
}

impl LiveLook {
    pub fn effects(self) -> Effects {
        let mut effects = Effects::default();
        QuickEffects {
            rotate: self.rotate,
            pulse: self.pulse,
            strobe: self.strobe,
        }
        .apply(&mut effects);
        effects
    }
}

/// The effects that can be ticked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuickEffects {
    pub rotate: bool,
    pub pulse: bool,
    pub strobe: bool,
}

impl QuickEffects {
    pub fn of(effects: &Effects) -> Self {
        Self {
            rotate: effects.rotation.lfo.is_some(),
            pulse: effects.zoom.lfo.is_some(),
            strobe: effects.strobe.is_some(),
        }
    }

    /// Changes only what differs, so that finer settings survive.
    pub fn apply(self, effects: &mut Effects) {
        let before = Self::of(effects);
        let default = Effects::default();
        if self.rotate != before.rotate {
            effects.rotation = if self.rotate {
                Param::modulated(0.0, lfo(Waveform::Saw, 8.0))
            } else {
                default.rotation
            };
        }
        if self.pulse != before.pulse {
            effects.zoom = if self.pulse {
                let pulse = Lfo {
                    amount: 0.2,
                    ..lfo(Waveform::Sine, 2.0)
                };
                Param::modulated(0.8, pulse)
            } else {
                default.zoom
            };
        }
        if self.strobe != before.strobe {
            effects.strobe = self.strobe.then_some(Strobe {
                period_beats: 0.5,
                duty: 0.5,
            });
        }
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
    // Dropped before the control that it works on.
    show_thread: Option<ShowThread>,
    pub assistant: Assistant,
    control: SharedControl,
    pub drivers: DriverRegistry,
    /// Settings each running interface was last given.
    running: BTreeMap<InterfaceId, InterfaceConfig>,
    /// The zones in the room and the lasers they were worked out for.
    room: (
        BTreeMap<LaserId, PlacedLaser>,
        BTreeMap<RoomZoneId, RoomZone>,
    ),
    /// What each interface has to keep dark because of them.
    wanted_dark: BTreeMap<InterfaceId, BlockedArea>,
    /// What each running interface was last told of it.
    blocked: BTreeMap<InterfaceId, BlockedArea>,
    /// Interface being edited. Already active on the laser, but not yet an undo step.
    draft: Option<InterfaceConfig>,
    /// Unfinished drawing that is already shown on the lasers.
    drawing: Option<Shape>,
    look: LiveLook,
    imports: (Sender<Imported>, Receiver<Imported>),
    /// Files that are still being read.
    importing: Vec<PathBuf>,
    /// Where the audio of imported song packages goes; none without a library.
    audio_dir: Option<PathBuf>,
    /// Finished exports: title and result.
    exports: (Sender<Exported>, Receiver<Exported>),
    exporting: usize,
    pub(crate) mix: Option<MixJob>,
    /// A mix for an assistant that is rendered as soon as its songs are known.
    pub(crate) mix_order: Option<MixOrder>,
    /// What went wrong in the background, until an assistant asks for it.
    pub(crate) failures: Vec<String>,
    /// The mix that is played without being rendered, and its title.
    listening: Option<(SongId, String)>,
    backup: Option<Receiver<Result<Backup, PackageError>>>,
    pub separation: Separation,
    analyzer: Analyzer,
    analyzing: BTreeSet<SongId>,
    /// Songs read since the program was started.
    loudness: BTreeMap<SongId, Arc<Loudness>>,
    /// Last problem, for display.
    pub error: Option<String>,
    /// `None` if the library could not be opened; the file is then not touched.
    autosave: Option<Autosave>,
    save_failed: Option<String>,
    /// Nothing that is stored can be changed.
    show_mode: bool,
    /// Tempo found again during a show, applied after it.
    postponed: Vec<Done>,
    /// Keeps strangers out. Not part of the project, so that neither undo nor a
    /// backup can change it.
    lock: Lock,
}

/// How the files of rendered mixes end.
const MIX_ENDING: &str = ".mix.wav";

type Imported = (PathBuf, Result<Found, String>);
type Exported = (String, Result<(), PackageError>);

/// A mix that is being rendered.
pub(crate) struct MixJob {
    /// The finished song, except for its length and what was done in the old mix by
    /// hand.
    pub song: Song,
    /// It takes the place of an existing one.
    replaces: bool,
    /// In thousandths.
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<Option<f64>, AudioError>>,
}

impl Drop for MixJob {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

enum Backup {
    /// With the titles of the songs whose audio is missing.
    Saved(Vec<String>),
    Read(Box<Project>),
}

enum Found {
    Audio(Song),
    Package(SongPackage),
}

fn read(file: &Path, audio_dir: Option<&Path>) -> Result<Found, String> {
    let extension = file.extension().unwrap_or_default();
    if extension.eq_ignore_ascii_case(PACKAGE_EXTENSION) {
        let dir = audio_dir.ok_or("Ohne Library lassen sich keine OpenLaser-Songs importieren.")?;
        let package = SongPackage::read(file, dir);
        return package.map(Found::Package).map_err(|e| e.to_string());
    }
    let info = probe(file).map_err(|e| e.to_string())?;
    let title = file.file_stem().unwrap_or_default().to_string_lossy();
    Ok(Found::Audio(Song::new(title, file, info.duration_s)))
}

impl Session {
    /// Opens the library and saves every change to it from then on. If that is
    /// not possible the program still works, only without saving.
    pub fn open(library: &Path) -> Self {
        match open_library(library) {
            Ok((autosave, project, login)) => {
                let is_new = project.is_none();
                let mut session = Self::with_project(project.unwrap_or_else(starter_project));
                session.autosave = Some(autosave);
                session.lock = Lock::new(login);
                session.assistant = Assistant::new(library);
                session.audio_dir = library.parent().map(|dir| dir.join("Songs"));
                if is_new {
                    session.save();
                }
                session.keep_stems_beside(library);
                if let Some(folder) = session.stem_folder() {
                    folder.clean(session.project().songs.values());
                }
                session.remove_old_mixes();
                // Whatever was not finished last time.
                session.find_missing_tempos();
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
            show_thread: None,
            assistant: Assistant::default(),
            control: SharedControl::new(),
            drivers: DriverRegistry::with_builtin(),
            running: BTreeMap::new(),
            room: Default::default(),
            wanted_dark: BTreeMap::new(),
            blocked: BTreeMap::new(),
            draft: None,
            drawing: None,
            look: LiveLook {
                bpm: 120.0,
                rotate: false,
                pulse: false,
                strobe: false,
            },
            imports: channel(),
            importing: Vec::new(),
            audio_dir: None,
            exports: channel(),
            exporting: 0,
            mix: None,
            mix_order: None,
            failures: Vec::new(),
            listening: None,
            backup: None,
            separation: Separation::default(),
            analyzer: Analyzer::new(),
            analyzing: BTreeSet::new(),
            loudness: BTreeMap::new(),
            error: None,
            autosave: None,
            save_failed: None,
            show_mode: false,
            postponed: Vec::new(),
            lock: Lock::default(),
        };
        session.project_changed();
        session
    }

    /// Opens sound card, MIDI and show thread. Tests leave them out and drive the
    /// show through [`Self::poll`].
    pub fn go_live(&mut self) {
        self.control().rig.start_audio();
        match ShowThread::start(self.control.clone()) {
            Ok(mut thread) => {
                let result = thread.listen_to_midi();
                self.control().rig.midi.problem = result.err();
                self.show_thread = Some(thread);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    /// Player, lasers and what is happening on them. Held only for a moment: a
    /// second call while the first result is still alive would wait forever.
    pub fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock()
    }

    #[cfg(test)]
    pub fn shared_control(&self) -> SharedControl {
        self.control.clone()
    }

    /// Does something in the show, like the MIDI notes do.
    pub fn act(&mut self, action: &ShowAction) {
        self.perform(Trigger::App, action);
    }

    fn perform(&mut self, trigger: Trigger, action: &ShowAction) {
        let result = self.control().perform(trigger, action);
        if let Err(error) = result {
            self.error = Some(error.to_string());
        }
    }

    /// Adds audio files to the library, in the background.
    pub fn import(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        self.importing.extend(files.iter().cloned());
        let results = self.imports.0.clone();
        let audio_dir = self.audio_dir.clone();
        std::thread::spawn(move || {
            for file in files {
                let found = read(&file, audio_dir.as_deref());
                if results.send((file, found)).is_err() {
                    return; // The program is closing.
                }
            }
        });
    }

    /// Writes a song with its audio and cues into one file, in the background.
    pub fn export(&mut self, song: SongId, mut file: PathBuf) {
        if !self.complete_name(&mut file, PACKAGE_EXTENSION) {
            return;
        }
        let Some(package) = SongPackage::new(self.project(), song) else {
            return;
        };
        self.exporting += 1;
        let results = self.exports.0.clone();
        std::thread::spawn(move || {
            let result = package.write(&file);
            // The program may be closed already.
            let _ = results.send((package.song.title, result));
        });
    }

    /// Without its extension nobody could open the file again. `false` if the
    /// complete name is taken, about which the dialog did not ask.
    fn complete_name(&mut self, file: &mut PathBuf, wanted: &str) -> bool {
        let extension = file.extension().unwrap_or_default();
        if extension.eq_ignore_ascii_case(wanted) {
            return true;
        }
        file.as_mut_os_string().push(format!(".{wanted}"));
        if file.exists() {
            self.error = Some(format!("{} gibt es schon.", file.display()));
            return false;
        }
        true
    }

    /// Writes the whole library into one file, in the background.
    pub fn save_backup(&mut self, mut file: PathBuf) {
        if !self.complete_name(&mut file, BACKUP_EXTENSION) {
            return;
        }
        let (sender, result) = channel();
        self.backup = Some(result);
        let project = self.project().clone();
        std::thread::spawn(move || {
            let result = write_backup(project, &file);
            // The program may be closed already.
            let _ = sender.send(result.map(Backup::Saved));
        });
    }

    /// Replaces everything by a backup, once it has been read completely.
    pub fn restore_backup(&mut self, file: PathBuf) {
        let Some(dir) = self.audio_dir.clone() else {
            self.error = Some("Ohne Library lässt sich kein Backup einspielen.".into());
            return;
        };
        let (sender, result) = channel();
        self.backup = Some(result);
        std::thread::spawn(move || {
            let result = read_backup(&file, &dir).map(|p| Backup::Read(Box::new(p)));
            let _ = sender.send(result);
        });
    }

    pub fn is_saving_backup(&self) -> bool {
        self.backup.is_some()
    }

    fn poll_backup(&mut self) {
        let Some(result) = self.backup.as_ref().and_then(|b| b.try_recv().ok()) else {
            return;
        };
        self.backup = None;
        match result {
            Ok(Backup::Saved(missing)) if missing.is_empty() => {}
            Ok(Backup::Saved(missing)) => {
                let titles = missing.join(", ");
                let text =
                    format!("Backup gesichert, aber ohne die fehlenden Audiodateien: {titles}");
                self.error = Some(text);
            }
            Ok(Backup::Read(project)) => {
                // Nobody has seen yet what the backup would show.
                self.control().rig.engine.blackout();
                self.execute(self.project().replaced_by(*project));
            }
            Err(error) => self.error = Some(format!("Backup: {error}")),
        }
    }

    pub(crate) fn keep_stems_beside(&mut self, library: &Path) {
        self.control().rig.stems = StemFolder::beside(library);
    }

    fn stem_folder(&self) -> Option<StemFolder> {
        self.control().rig.stems.clone()
    }

    /// Where the program keeps its mixes and stems.
    pub(crate) fn own_folders(&self) -> Vec<PathBuf> {
        let stems = self.stem_folder().map(|folder| folder.path().to_owned());
        self.audio_dir.iter().cloned().chain(stems).collect()
    }

    /// Only if the song has been separated.
    pub fn stems_of(&self, song: &Song) -> Option<StemFiles> {
        self.stem_folder()?.files(song)
    }

    /// Splits a song into its stems, in the background.
    pub fn separate(&mut self, id: SongId) {
        if self.stem_folder().is_none() {
            self.error = Some("Ohne Library lassen sich keine Stems speichern.".into());
        } else if let Some(song) = self.project().songs.get(&id).cloned()
            && self.stems_of(&song).is_none()
        {
            self.separation.add(&song);
        }
    }

    fn poll_separation(&mut self) {
        let folder = self.stem_folder();
        let Some((id, error)) = self.separation.poll(folder.as_ref()) else {
            return;
        };
        if error.is_some() {
            self.error = error;
            return;
        }
        // The picture of the sound now has colours.
        self.loudness.remove(&id);
        // Music that is playing goes on, the window then says what to do.
        let status = self.control().rig.player.as_ref().map(|p| p.status());
        let waits = |s: &PlayerStatus| s.song == Some(id) && s.state != DeckState::Playing;
        if status.as_ref().is_some_and(waits) {
            self.act(&ShowAction::Load { song: id });
        }
    }

    /// Number of songs still being exported.
    pub fn exporting(&self) -> usize {
        self.exporting
    }

    /// Renders a mix in the background and then adds it to the library, or puts it
    /// in the place of `edits`, if there is such a song. `map` is the tempo map of the mix.
    pub fn render_mix(&mut self, title: String, mix: Mix, map: TempoMap, edits: Option<SongId>) {
        let Some(dir) = self.audio_dir.clone() else {
            self.error = Some("Ohne Library lässt sich kein Mix speichern.".into());
            return;
        };
        let Some((song, sound)) = self.planned_song(title, mix, map, edits) else {
            return; // The window only offers songs that exist.
        };
        let name = format!("{} {}{MIX_ENDING}", file_name(&song.title), SongId::new().0);
        let file = dir.join(name);
        let replaces = self.project().songs.contains_key(&song.id);
        let song = Song {
            audio_file: file.clone(),
            ..song
        };
        let (sender, result) = channel();
        let (progress, cancel) = (
            Arc::new(AtomicU32::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        self.mix = Some(MixJob {
            song,
            replaces,
            progress: progress.clone(),
            cancel: cancel.clone(),
            result,
        });
        std::thread::spawn(move || {
            let report = |share: f64| {
                progress.store((share * 1000.0) as u32, Relaxed);
                !cancel.load(Relaxed)
            };
            let result = std::fs::create_dir_all(&dir)
                .map_err(|e| AudioError::Write(e.to_string()))
                .and_then(|()| render_mix(&sound, &file, report));
            // The program may be closed already.
            let _ = sender.send(result);
        });
    }

    /// What was made in the mix itself stays. The sound follows the songs alone.
    fn with_edits(&self, song: Song, edits: Option<SongId>) -> Song {
        match edits.and_then(|id| self.project().songs.get(&id)) {
            Some(old) => song.with_edits_of(old, self.computed_grid(old)),
            None => song,
        }
    }

    /// The mix as a song, except for its file, its length and what was done in the
    /// old mix by hand, and its sound.
    fn planned_song(
        &self,
        title: String,
        mix: Mix,
        map: TempoMap,
        edits: Option<SongId>,
    ) -> Option<(Song, Arc<MixSound>)> {
        let songs = &self.project().songs;
        let parts = mix.parts.iter().map(|part| songs.get(&part.song));
        let parts = parts.collect::<Option<Vec<_>>>()?;
        let by_stems = |i: usize| mix.parts.get(i).is_some_and(|p| p.by_stems);
        let input = |song: &Song, play: StemPlay, always: bool| {
            Some(MixInput {
                file: song.audio_file.clone(),
                tempo_map: song.tempo_map.clone()?,
                stems: Some(play)
                    .filter(|play| !play.is_neutral() || always)
                    .and_then(|play| Some((self.stems_of(song)?, play))),
            })
        };
        let below = parts.iter().zip(&mix.parts).enumerate();
        let below = below.map(|(i, (song, part))| {
            let play = StemPlay::of(song).only(part.stems);
            input(song, play, by_stems(i) || by_stems(i + 1))
        });
        // What is set in the stem window of the song is meant for the whole song.
        let above = mix.layers().map(|layer| {
            let play = StemPlay::default().only(layer.stems);
            input(songs.get(&layer.song)?, play, false)
        });
        let inputs = below.chain(above).collect::<Option<_>>()?;
        let song = Song {
            id: edits.unwrap_or_else(SongId::new),
            analysis: AnalysisState::Ready,
            cues: mix.cues(&parts),
            dimmers: mix.dimmers(&parts),
            tempo_map: Some(map.clone()),
            mix: Some(mix.clone()),
            mix_grid: Some(map.clone()),
            ..Song::new(title, "", 1.0)
        };
        let sound = MixSound {
            mix,
            inputs,
            tempo_map: map,
        };
        Some((song, Arc::new(sound)))
    }

    /// What the recipe of a mix gives with its songs as they are now.
    fn computed_grid(&self, song: &Song) -> Option<TempoMap> {
        let mix = song.mix.as_ref()?;
        let songs = mix.parts.iter().map(|p| self.project().songs.get(&p.song));
        let maps = songs.map(|song| song?.tempo_map.as_ref());
        mix.tempo_map(&maps.collect::<Option<Vec<_>>>()?).ok()
    }

    /// Loads a mix that has not been rendered yet, with its cues for the lasers.
    /// `id` is what the player calls it.
    pub fn listen_to_mix(
        &mut self,
        id: SongId,
        (title, mix, map): (String, Mix, TempoMap),
        edits: Option<SongId>,
        position_s: f64,
    ) {
        let Some((song, sound)) = self.planned_song(title, mix, map, edits) else {
            return;
        };
        let song = self.with_edits(song, edits);
        self.listening = Some((id, format!("{} (Vorhören)", song.title)));
        let mut project = self.project().clone();
        project.songs.insert(id, Song { id, ..song });
        self.control().rig.listen(&project, id, sound, position_s);
    }

    /// From 0 to 1 while a mix is being rendered.
    pub fn mix_progress(&self) -> Option<f32> {
        let job = self.mix.as_ref()?;
        Some(job.progress.load(Relaxed) as f32 / 1000.0)
    }

    pub fn cancel_mix(&mut self) {
        self.mix = None;
    }

    fn poll_mix(&mut self) {
        let Some(result) = self.mix.as_ref().and_then(|m| m.result.try_recv().ok()) else {
            return;
        };
        let Some(job) = self.mix.take() else { return };
        match result {
            Ok(Some(duration_s)) => {
                let song = Song {
                    duration_s,
                    ..job.song.clone()
                };
                // Only now, because the old mix may have been changed meanwhile.
                let mut song = self.with_edits(song, Some(job.song.id));
                let shapes = &self.project().shapes;
                song.cues.retain(|cue| shapes.contains_key(&cue.shape));
                // What was entered for the mix is not part of its recipe.
                if let Some(old) = self.project().songs.get(&song.id) {
                    song.artist.clone_from(&old.artist);
                    song.shelf = old.shelf;
                    song.timecode_start_s = old.timecode_start_s;
                }
                // Reads the new sound for the timeline.
                self.loudness.remove(&song.id);
                // Removed in the meantime, so nobody wants it any more.
                if !job.replaces || self.project().songs.contains_key(&song.id) {
                    let id = song.id;
                    self.execute_in_background(Command::PutSong(Box::new(song)));
                    self.reload(id);
                }
            }
            Ok(None) => {}
            Err(error) => self.failed(format!("{}: {error}", job.song.title)),
        }
    }

    /// Tells the user and, once it asks, the assistant.
    pub(crate) fn failed(&mut self, reason: String) {
        const KEEP: usize = 20;
        self.failures.push(reason.clone());
        let old = self.failures.len().saturating_sub(KEEP);
        self.failures.drain(..old);
        // Of several broken files each one is named.
        self.error = Some(match self.error.take() {
            Some(shown) if shown.lines().count() < 5 && !shown.contains(&reason) => {
                format!("{shown}\n{reason}")
            }
            _ => reason,
        });
    }

    /// Lets the player use the new sound of a song. Music that is playing goes on.
    fn reload(&mut self, id: SongId) {
        let status = self.control().rig.player.as_ref().map(|p| p.status());
        match status {
            Some(status) if status.song == Some(id) => {
                if status.state == DeckState::Playing {
                    let text =
                        "Der Mix ist neu gerechnet, es läuft noch der alte Stand. Bitte neu laden.";
                    self.error = Some(text.into());
                } else {
                    self.act(&ShowAction::Load { song: id });
                }
            }
            _ => {}
        }
    }

    /// Number of files still being imported.
    pub fn importing(&self) -> usize {
        self.importing.len()
    }

    pub(crate) fn is_importing(&self, file: &Path) -> bool {
        self.importing.iter().any(|f| f == file)
    }

    pub fn lock(&self) -> &Lock {
        &self.lock
    }

    /// Whatever changes the login goes through here, so that it is saved. While the
    /// program is locked, the window and the assistant accept nothing but blackout.
    /// Music, MIDI, timecode and work in the background go on.
    pub fn with_lock<T>(&mut self, change: impl FnOnce(&mut Lock) -> T) -> T {
        let before = self.lock.login().cloned();
        let result = change(&mut self.lock);
        if self.lock.login() != before.as_ref()
            && let Some(autosave) = &self.autosave
        {
            let login = self.lock.login().map(serde_json::to_string).transpose();
            let saved = login
                .map_err(StorageError::from)
                .and_then(|login| autosave.save_login(login));
            if let Err(error) = saved {
                self.save_failed = Some(error.to_string());
            }
        }
        result
    }

    /// Without a library the login would be gone after a restart.
    pub fn can_keep_login(&self) -> bool {
        self.autosave.is_some()
    }

    pub fn show_mode(&self) -> bool {
        self.show_mode
    }

    /// Locks or unlocks everything that is stored. Shapes switched on by hand go
    /// out, because their buttons are gone. MIDI and timecode go on.
    pub fn set_show_mode(&mut self, on: bool) {
        self.commit_draft();
        self.show_mode = on;
        if on {
            let shapes: Vec<_> = self.project().shapes.keys().copied().collect();
            for shape in shapes {
                self.control().release(Trigger::Button(shape));
            }
        }
    }

    /// Takes in whatever happened in the background. Call it in every frame.
    pub fn poll(&mut self) {
        // What becomes ready during a show waits, because it changes the library.
        if !self.show_mode {
            self.poll_results();
        }
        self.poll_analysis();
        self.poll_assistant();
        self.block_zones();
        let mut control = self.control.lock();
        control.rig.poll();
        if let Some(error) = control.rig.error.take() {
            self.error = Some(error);
        }
    }

    fn poll_results(&mut self) {
        while let Ok((file, result)) = self.imports.1.try_recv() {
            if let Some(at) = self.importing.iter().position(|f| *f == file) {
                self.importing.swap_remove(at);
            }
            match result {
                Ok(found) => {
                    let (id, command) = match found {
                        Found::Audio(song) => (song.id, Command::PutSong(Box::new(song))),
                        Found::Package(p) => (p.song.id, p.into_command(self.project())),
                    };
                    self.execute_in_background(command);
                    self.analyze(id, false);
                }
                Err(error) => {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    self.failed(format!("{name}: {error}"));
                }
            }
        }
        while let Ok((title, result)) = self.exports.1.try_recv() {
            self.exporting -= 1;
            if let Err(error) = result {
                self.error = Some(format!("{title}: {error}"));
            }
        }
        self.poll_mix();
        self.poll_mix_order();
        self.poll_backup();
        self.poll_separation();
    }

    fn poll_analysis(&mut self) {
        let postponed = match self.show_mode {
            true => Vec::new(),
            false => std::mem::take(&mut self.postponed),
        };
        let ready = std::iter::from_fn(|| self.analyzer.poll()).collect::<Vec<_>>();
        for done in postponed.into_iter().chain(ready) {
            if self.show_mode && done.replace {
                self.analyzing.remove(&done.song);
                self.postponed.push(done);
                continue;
            }
            let id = done.song;
            self.analyzing.remove(&id);
            let Some(song) = self.project().songs.get(&id).cloned() else {
                continue; // Removed in the meantime.
            };
            self.loudness.insert(id, done.loudness);
            match done.tempo {
                None => {}
                Some(Ok(map)) if done.replace => {
                    let song = Song {
                        analysis: AnalysisState::Ready,
                        ..song.with_grid(map, true)
                    };
                    self.execute_in_background(Command::PutSong(Box::new(song)));
                }
                // The present map is better than none.
                Some(Err(reason)) if done.replace && song.tempo_map.is_some() => {
                    self.error = Some(format!("{}: {reason}", song.title));
                }
                Some(result) => {
                    self.history.set_analysis(id, result);
                    self.save();
                    self.project_changed();
                }
            }
        }
        let player = |c: MutexGuard<'_, Control>| c.rig.player.as_ref()?.status().song;
        if let Some(id) = player(self.control())
            && !self.loudness.contains_key(&id)
        {
            if self.analyzing.contains(&id) {
                self.analyzer.hurry(id);
            } else {
                self.analyze(id, true);
            }
        }
    }

    /// Every rendering has a file of its own, so that undo can go back to it. At
    /// the next start nothing can be undone and the unused ones may go.
    fn remove_old_mixes(&self) {
        let files = self
            .audio_dir
            .as_ref()
            .and_then(|d| std::fs::read_dir(d).ok());
        for file in files.into_iter().flatten().flatten() {
            let (path, name) = (file.path(), file.file_name());
            let is_mix = name.to_string_lossy().ends_with(MIX_ENDING);
            // The name alone, because the whole folder may have been moved.
            let used = |song: &Song| song.audio_file.file_name() == Some(&name);
            if is_mix && !self.project().songs.values().any(used) {
                // It is tried again next time.
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn wants_tempo(&self, id: SongId) -> bool {
        let song = self.project().songs.get(&id);
        song.is_some_and(|s| s.tempo_map.is_none() && s.analysis == AnalysisState::NotAnalyzed)
    }

    fn analyze(&mut self, id: SongId, urgent: bool) {
        self.start_analysis(id, self.wants_tempo(id), false, urgent);
    }

    /// Looks for the tempo once more, because the user asks for it.
    pub fn find_tempo_again(&mut self, id: SongId) {
        self.start_analysis(id, true, true, true);
    }

    fn start_analysis(&mut self, id: SongId, find_tempo: bool, replace: bool, urgent: bool) {
        let Some(song) = self.project().songs.get(&id) else {
            return;
        };
        let job = Job {
            song: id,
            file: song.audio_file.clone(),
            stems: self.stems_of(song),
            find_tempo,
            replace,
        };
        match self.analyzer.add(job, urgent) {
            Ok(()) => drop(self.analyzing.insert(id)),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub fn is_analyzing(&self, id: SongId) -> bool {
        self.analyzing.contains(&id)
    }

    /// Number of songs still to be read.
    pub fn analyses_left(&self) -> usize {
        self.analyzing.len()
    }

    /// Reads the sound of a song for drawing, unless that has been done already.
    pub fn want_loudness(&mut self, id: SongId) {
        if !self.loudness.contains_key(&id) && !self.analyzing.contains(&id) {
            self.analyze(id, true);
        }
    }

    pub fn loudness(&self, id: SongId) -> Option<Arc<Loudness>> {
        self.loudness.get(&id).cloned()
    }

    pub fn song_title(&self, id: SongId) -> &str {
        if let Some((_, title)) = self.listening.as_ref().filter(|l| l.0 == id) {
            return title;
        }
        let song = self.project().songs.get(&id);
        song.map_or("Gelöschter Song", |s| &s.title)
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

    /// For what gets finished while the user does something else. An error that is
    /// shown stays, nobody may have read it yet.
    fn execute_in_background(&mut self, command: Command) {
        let shown = self.error.take();
        self.execute(command);
        self.error = self.error.take().or(shown);
    }

    fn run(&mut self, command: Command) {
        // Beforehand, because the lasers may turn down what the project allows.
        self.error = None;
        if self.show_mode {
            self.error = Some("Im Show-Modus ist alles gesperrt, was gespeichert wird.".into());
            return;
        }
        if let Err(e) = self.try_run(command) {
            self.error = Some(e.to_string());
        }
    }

    /// Leaves it to the caller to tell somebody about the error.
    pub fn try_run(&mut self, command: Command) -> Result<(), ModelError> {
        if self.show_mode {
            return Err(ModelError::Invalid {
                what: "edit",
                why: "locked in show mode",
            });
        }
        let result = self.history.execute(command);
        if result.is_ok() {
            self.save();
        }
        self.project_changed();
        result
    }

    pub fn undo(&mut self) {
        self.commit_draft();
        if !self.show_mode && self.history.undo() {
            self.save();
        }
        self.project_changed();
        self.find_missing_tempos();
    }

    /// Going back to before a song was analyzed also takes its tempo away.
    fn find_missing_tempos(&mut self) {
        let songs: Vec<_> = self.project().songs.keys().copied().collect();
        for id in songs {
            if self.wants_tempo(id) && !self.is_analyzing(id) {
                self.analyze(id, false);
            }
        }
    }

    pub fn redo(&mut self) {
        self.commit_draft();
        if !self.show_mode && self.history.redo() {
            self.save();
        }
        self.project_changed();
        self.find_missing_tempos();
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
        if self.show_mode {
            return;
        }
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
        let name = self.project().free_interface_name();
        let config = InterfaceConfig::new(name);
        let id = config.id;
        self.execute(Command::PutInterface(config));
        id
    }

    pub fn is_live(&self, shape: ShapeId) -> bool {
        self.control().is_held(Trigger::Button(shape))
    }

    pub fn toggle_live(&mut self, shape: ShapeId) {
        if self.is_live(shape) {
            self.control().release(Trigger::Button(shape));
        } else {
            self.show_live(shape);
        }
    }

    fn show_live(&mut self, shape: ShapeId) {
        let hold = ShowAction::HoldShape {
            shape,
            effects: self.look.effects(),
            targets: Targets::All,
        };
        self.perform(Trigger::Button(shape), &hold);
    }

    pub fn look(&self) -> LiveLook {
        self.look
    }

    pub fn set_look(&mut self, look: LiveLook) {
        if look.bpm != self.look.bpm {
            let result = self.control().rig.engine.set_live_bpm(look.bpm);
            self.report(result);
        }
        let effects_changed = LiveLook {
            bpm: look.bpm,
            ..self.look
        } != look;
        self.look = look;
        if effects_changed {
            let shapes: Vec<_> = self.project().shapes.keys().copied().collect();
            for shape in shapes {
                if self.is_live(shape) {
                    self.show_live(shape);
                }
            }
            if let Some(shape) = self.drawing.take() {
                self.show_drawing(Some(shape));
            }
        }
    }

    /// Shows an unfinished drawing on the lasers, or takes it off again.
    pub fn show_drawing(&mut self, shape: Option<Shape>) {
        let result = match &shape {
            Some(shape) => self.control().rig.engine.live_on(
                DRAWING_SLOT,
                shape.clone(),
                self.look.effects(),
                &Targets::All,
            ),
            None if self.drawing.is_some() => self.control().rig.engine.live_off(DRAWING_SLOT),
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

    fn project_changed(&mut self) {
        let project = Arc::new(self.project().clone());
        self.control().set_project(project);
        self.sync();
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
            self.blocked.remove(&id);
            let result = self.control().rig.engine.remove_interface(id);
            self.report(result);
        }
        self.find_dark(wanted.keys());
        // Before anything else is told to them.
        self.block_zones();
        for (id, config) in wanted {
            let dark = self.wanted_dark[&id].clone();
            let result = match self.running.get(&id) {
                Some(now) if *now == config => continue,
                Some(_) => self.control().rig.engine.update_interface(config.clone()),
                None => self
                    .drivers
                    .open(&config.driver)
                    .map_err(EngineError::from)
                    .and_then(|device| {
                        self.control().rig.engine.add_interface(
                            config.clone(),
                            dark.clone(),
                            device,
                        )
                    }),
            };
            if result.is_ok() {
                self.running.insert(id, config);
                self.blocked.entry(id).or_insert(dark);
            }
            self.report(result);
        }
    }

    /// Works out anew what is to stay dark, if lasers or zones have changed.
    fn find_dark<'a>(&mut self, interfaces: impl Iterator<Item = &'a InterfaceId>) {
        let project = self.history.project();
        if self.room.0 != project.lasers || self.room.1 != project.room_zones {
            self.room = (project.lasers.clone(), project.room_zones.clone());
            self.wanted_dark.clear();
        }
        for id in interfaces {
            let dark = self.wanted_dark.entry(*id);
            dark.or_insert_with(|| project.blocked_area(*id));
        }
    }

    /// As long as an interface cannot be told what to keep dark, all lasers are.
    fn block_zones(&mut self) {
        let mut control = self.control.lock();
        let engine = &mut control.rig.engine;
        for (id, now) in &mut self.blocked {
            let Some(wanted) = self.wanted_dark.get(id).filter(|wanted| *wanted != now) else {
                continue;
            };
            match engine.block(*id, wanted.clone()) {
                Ok(()) => now.clone_from(wanted),
                Err(error) => {
                    engine.blackout();
                    self.error = Some(format!("Sperrzonen: {error}"));
                }
            }
        }
    }

    /// What an interface keeps dark because of the zones in the room.
    pub fn blocked(&self, id: InterfaceId) -> Option<&BlockedArea> {
        self.wanted_dark.get(&id)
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

fn open_library(path: &Path) -> Result<(Autosave, Option<Project>, Option<Login>), StorageError> {
    let (store, project) = Store::open(path)?;
    // Unreadable, it must not simply count as "no login".
    let login = store.login()?.map(|data| serde_json::from_str(&data));
    let login = login.transpose()?;
    Ok((Autosave::start(store)?, project, login))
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
        assert!(s.control().rig.engine.stats(id).is_some());
        s.execute(Command::RemoveInterface(id));
        assert!(s.control().rig.engine.stats(id).is_none());
        s.undo();
        assert!(s.control().rig.engine.stats(id).is_some());
        assert!(!s.control().rig.engine.is_armed(), "nothing arms by itself");
    }

    #[test]
    fn unknown_driver_is_reported_and_the_rest_keeps_running() {
        let mut s = Session::unsaved("test");
        let mut broken = InterfaceConfig::new("Neu");
        broken.driver.id = "gibt-es-nicht".into();
        let id = broken.id;
        s.execute(Command::PutInterface(broken));
        assert!(s.error.is_some());
        assert!(s.control().rig.engine.stats(id).is_none());
        assert!(s.control().rig.engine.stats(only_running(&s)).is_some());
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
        assert!(
            s.control().rig.engine.stats(second).is_some(),
            "interfaces start again"
        );
        assert!(!s.control().rig.engine.is_armed(), "but dark");
        s.undo(); // Nothing to undo after a restart.
        s.execute(Command::RemoveInterface(second));
        drop(s);
        assert_eq!(Session::open(&library).project().interfaces.len(), 1);
    }

    #[test]
    fn broken_files_are_named_even_if_others_can_be_imported() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        crate::timeline::tests::write_clicks(&file("gut.wav"));
        let mut s = Session::open(&file("library.sqlite"));
        s.import(["weg.wav", "fort.wav", "gut.wav"].map(file).to_vec());
        while s.importing() > 0 {
            s.poll();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(s.project().songs.len(), 1);
        let error = s.error.clone().unwrap();
        assert!(error.contains("weg.wav") && error.contains("fort.wav"));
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

    #[test]
    fn zones_in_the_room_reach_the_lasers() {
        let mut s = Session::unsaved("test");
        let id = only_interface(&s).id;
        let lit = |s: &Session| {
            // The preview keeps a few frames, so older ones have to go first.
            for _ in 0..30 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                s.control().rig.engine.preview(id);
            }
            let mut control = s.control();
            let frame = control.rig.engine.preview(id);
            frame.iter().any(|p| p.color.is_lit())
        };
        let shapes = &s.project().shapes;
        let shape = shapes.values().find(|s| s.name == "Tunnel").unwrap().id;
        s.toggle_live(shape);
        assert!(lit(&s));
        let laser = PlacedLaser::new("A", Some(id));
        // Around the laser, so everything has to be dark.
        let mut zone = RoomZone::new("Bühne");
        zone.position.z = 0.0;
        s.execute(Command::PutRoomZone(zone));
        assert!(lit(&s), "no laser known");
        s.execute(Command::PutLaser(laser.clone()));
        assert_eq!(s.blocked(id).unwrap().share(), 1.0);
        assert!(!lit(&s));
        // It also counts for an interface that is started later.
        s.execute(Command::RemoveInterface(id));
        s.undo();
        assert!(!lit(&s));
        // Away from the zone, looking up.
        s.execute(Command::PutLaser(PlacedLaser {
            position: core_model::Position {
                x: 100.0,
                ..laser.position
            },
            tilt: 90.0,
            ..laser
        }));
        assert!(lit(&s));
        assert_eq!(s.error, None);
    }

    fn only_running(s: &Session) -> InterfaceId {
        *s.running.keys().next().unwrap()
    }
}
