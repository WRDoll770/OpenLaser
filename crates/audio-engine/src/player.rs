use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use core_model::{SongId, Transport};

use crate::clock::TransportTracker;
use crate::decode::AudioError;
use crate::output::{OutputEvent, SoundCard};
use crate::renderer::{Command, Renderer, RendererLink, Report};
use crate::stems::{Sound, StemPlay};
use crate::track::Track;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeckState {
    #[default]
    Empty,
    Loading,
    Paused,
    Playing,
    /// Played to the end; the next `play` starts from the beginning.
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreloadState {
    #[default]
    None,
    Loading(SongId),
    Ready(SongId),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    /// New position for the lasers.
    Transport(Transport),
    Loaded(SongId),
    Preloaded(SongId),
    /// Loading or preloading did not work. Whatever plays keeps playing.
    LoadFailed(SongId, AudioError),
    /// The file broke off while playing.
    ReadFailed(SongId, AudioError),
    Finished(SongId),
    /// Playback waits until a sound card is back and then carries on by itself.
    SoundCardLost(String),
    SoundCardReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlayerStatus {
    pub song: Option<SongId>,
    pub state: DeckState,
    pub position_s: f64,
    pub duration_s: Option<f64>,
    /// The stems of the song can be mixed.
    pub has_stems: bool,
    pub preload: PreloadState,
    pub has_sound_card: bool,
    /// Samples missing because the disk was too slow.
    pub underruns: u32,
}

/// A start at a certain moment, to join an external clock.
#[derive(Debug, Clone, Copy)]
struct Start {
    engine_s: f64,
    song_s: f64,
    /// The renderer knows about it.
    sent: bool,
}

#[derive(Default)]
struct Chase {
    start: Option<Start>,
    /// How often in a row the file was not ready in time.
    late: u32,
}

type Channel<T> = (Sender<T>, Receiver<T>);

struct Deck {
    song: SongId,
    sound: Sound,
    stems: StemPlay,
    /// Ready to play from the very start.
    from_start: Option<Track>,
    /// Running load for this deck; results of older ones are ignored.
    job: Option<u32>,
}

struct LoadResult {
    job: u32,
    result: Result<Track, AudioError>,
}

/// Control side of the player. Every call returns at once; [`Self::poll`] has to
/// be called regularly, about every 10 ms, and says what has happened.
pub struct AudioPlayer {
    link: RendererLink,
    output_events: Receiver<OutputEvent>,
    loads: Channel<LoadResult>,
    read_errors: Channel<(u32, AudioError)>,
    /// `None` until a sound card has been opened.
    rate: Option<u32>,
    has_sound_card: bool,
    current: Option<Deck>,
    next: Option<Deck>,
    /// Stream that belongs to the current deck.
    stream: Option<u32>,
    wants_play: bool,
    finished: bool,
    position_s: f64,
    underruns: u32,
    volume: f32,
    /// Where to go on after the songs were prepared for another sound card.
    resume_at: Option<f64>,
    /// The command queue was full, so the renderer needs the whole state again.
    out_of_sync: bool,
    speed: f64,
    chase: Chase,
    counter: u32,
    tracker: TransportTracker,
    events: Vec<PlayerEvent>,
    // Last, so that everything above is still there while the thread ends.
    _sound_card: Option<SoundCard>,
}

impl AudioPlayer {
    /// Plays through the default sound card. `epoch` is the zero of the common
    /// clock, i.e. `LaserEngine::epoch`.
    pub fn new(epoch: Instant) -> std::io::Result<Self> {
        let (renderer, link) = Renderer::new();
        let (events, output_events) = channel();
        let sound_card = SoundCard::start(renderer, epoch, events)?;
        Ok(Self::with(link, output_events, Some(sound_card)))
    }

    /// Without a sound card: the caller fetches the sound. For tests and for
    /// rendering to files.
    pub fn manual(rate: u32) -> (Self, ManualOutput) {
        let (mut renderer, link) = Renderer::new();
        renderer.begin_session(rate);
        let (events, output_events) = channel();
        let _ = events.send(OutputEvent::Opened { rate });
        let output = ManualOutput { renderer, events };
        (Self::with(link, output_events, None), output)
    }

    fn with(
        link: RendererLink,
        output_events: Receiver<OutputEvent>,
        sound_card: Option<SoundCard>,
    ) -> Self {
        Self {
            link,
            output_events,
            loads: channel(),
            read_errors: channel(),
            rate: None,
            has_sound_card: false,
            current: None,
            next: None,
            stream: None,
            wants_play: false,
            finished: false,
            position_s: 0.0,
            underruns: 0,
            volume: 1.0,
            resume_at: None,
            out_of_sync: false,
            speed: 1.0,
            chase: Chase::default(),
            counter: 0,
            tracker: TransportTracker::default(),
            events: Vec::new(),
            _sound_card: sound_card,
        }
    }

    /// Makes a song the current one, waiting at its start. Immediate if it was
    /// preloaded. Whatever was playing stops.
    pub fn load(&mut self, song: SongId, sound: impl Into<Sound>) {
        let sound = sound.into();
        self.wants_play = false;
        self.send(Command::Playing(false));
        // At once, so that the new song's cues never run at the old position.
        self.events
            .extend(self.tracker.stop(0.0).map(PlayerEvent::Transport));
        let same = |deck: &Deck| deck.song == song && deck.sound == sound;
        if self.next.as_ref().is_some_and(same) {
            self.current = self.next.take();
        } else if !self.current.as_ref().is_some_and(same) {
            let mut deck = Deck::new(song, sound);
            self.start_loading(&mut deck, 0.0);
            self.current = Some(deck);
        }
        self.cue_start();
        if self
            .current
            .as_ref()
            .is_some_and(|d| d.from_start.is_some())
        {
            self.events.push(PlayerEvent::Loaded(song));
        }
    }

    /// The same, but waiting at another position.
    pub fn load_at(&mut self, song: SongId, sound: impl Into<Sound>, position_s: f64) {
        self.load(song, sound);
        if self
            .current
            .as_ref()
            .is_some_and(|d| d.from_start.is_none())
        {
            self.resume_at = Some(position_s);
            self.position_s = position_s;
        } else {
            self.seek(position_s);
        }
    }

    /// Gets a song ready in the background. Only the latest one is kept.
    pub fn preload(&mut self, song: SongId, sound: impl Into<Sound>) {
        let sound = sound.into();
        if self
            .next
            .as_ref()
            .is_some_and(|d| d.song == song && d.sound == sound)
        {
            return;
        }
        let mut deck = Deck::new(song, sound);
        self.start_loading(&mut deck, 0.0);
        self.next = Some(deck);
    }

    /// Starts or resumes. While a song is still loading, it starts right after.
    pub fn play(&mut self) {
        if self.current.is_none() {
            return;
        }
        if self.finished {
            self.cue_start();
        }
        self.wants_play = true;
        self.send(Command::Playing(true));
    }

    pub fn pause(&mut self) {
        self.wants_play = false;
        self.send(Command::Playing(false));
    }

    pub fn toggle_play(&mut self) {
        if self.wants_play && !self.finished {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Back to the start of the current song; keeps playing if it was playing.
    pub fn return_to_start(&mut self) {
        if self.finished {
            self.wants_play = false;
            self.send(Command::Playing(false));
        }
        self.cue_start();
    }

    /// Continues at another position. Takes a moment to read the file there.
    pub fn seek(&mut self, position_s: f64) {
        let end = self.status().duration_s.unwrap_or(f64::INFINITY);
        let position_s = position_s.clamp(0.0, end);
        if let Some(mut deck) = self.current.take() {
            let ready = deck.from_start.is_some();
            if ready && position_s > 0.0 {
                self.start_loading(&mut deck, position_s);
            }
            self.current = Some(deck);
            if ready && position_s == 0.0 {
                self.cue_start();
            }
        }
    }

    /// `1.0` = unchanged, `0.0` = silent.
    pub fn set_volume(&mut self, volume: f32) {
        if volume.is_finite() {
            self.volume = volume.clamp(0.0, 1.0);
            self.send(Command::Volume(self.volume));
        }
    }

    /// How the stems of a loaded or preloaded song are played.
    pub fn set_stems(&mut self, song: SongId, stems: &StemPlay) {
        if let Some(deck) = self.next.as_mut().filter(|d| d.song == song) {
            deck.stems.clone_from(stems);
        }
        if let Some(deck) = self.current.as_mut().filter(|d| d.song == song)
            && deck.stems != *stems
        {
            deck.stems.clone_from(stems);
            self.send(Command::Stems(Box::new(stems.clone())));
        }
    }

    /// Stays with an external clock, given as the song position it asks for. Call
    /// it regularly. Small differences are made up by playing slightly faster or
    /// slower, large ones by a jump. `now_s` is the common clock.
    pub fn follow(&mut self, clock: &Transport, now_s: f64) {
        /// Further off than this is made up by a jump.
        const JUMP_S: f64 = 0.1;
        /// Share of the difference made up per second.
        const PULL: f64 = 0.4;
        /// Hardly audible as a change of pitch.
        const MAX_PULL: f64 = 0.005;
        let Some(wanted_s) = clock.song_time(now_s) else {
            return;
        };
        let status = self.status();
        if !self.has_sound_card || matches!(status.state, DeckState::Empty | DeckState::Loading) {
            return;
        }
        if status.duration_s.is_some_and(|end| wanted_s > end - 0.05) {
            return; // It ends by itself.
        }
        if let Some(actual_s) = self.tracker.transport().song_time(now_s) {
            let error = wanted_s - actual_s;
            if self.wants_play && error.abs() < JUMP_S {
                self.chase = Chase::default();
                let pull = (error * PULL).clamp(-MAX_PULL, MAX_PULL);
                self.set_speed(clock.rate + pull);
                return;
            }
        }
        if let Some(start) = &mut self.chase.start {
            let planned = clock.song_time(start.engine_s);
            let fits = planned.is_some_and(|s| (s - start.song_s).abs() < JUMP_S / 2.0);
            let ready = self.current.as_ref().is_some_and(|deck| deck.job.is_none());
            if fits && !start.sent && ready && now_s < start.engine_s - 0.03 {
                start.sent = true;
                let at = start.engine_s;
                self.wants_play = true;
                self.send(Command::StartAt(at));
                return;
            }
            // Until the start has been reported back.
            if fits && now_s < start.engine_s + if start.sent { 0.3 } else { -0.03 } {
                return;
            }
            self.chase.late += u32::from(fits);
        }
        self.join(clock, wanted_s, now_s);
    }

    /// Prepares a start in a moment, at the position the clock has by then.
    fn join(&mut self, clock: &Transport, wanted_s: f64, now_s: f64) {
        /// The beginning of a song is in memory for longer than this.
        const IN_MEMORY_S: f64 = 2.0;
        self.wants_play = false;
        self.send(Command::Playing(false));
        self.set_speed(clock.rate);
        let slower = f64::from(1 << self.chase.late.min(3));
        let lead_s = if wanted_s < IN_MEMORY_S / 2.0 {
            0.1
        } else {
            0.25
        } * slower;
        // A song that has not begun yet starts exactly with its first sample.
        let engine_s = (now_s + lead_s).max(now_s - wanted_s / clock.rate);
        let song_s = clock.song_time(engine_s).unwrap_or_default().max(0.0);
        self.chase.start = Some(Start {
            engine_s,
            song_s,
            sent: false,
        });
        if song_s < IN_MEMORY_S {
            self.cue(song_s);
        } else {
            self.seek(song_s);
        }
    }

    /// The external clock has gone; everything goes on at the usual speed.
    pub fn stop_following(&mut self) {
        self.chase = Chase::default();
        self.set_speed(1.0);
    }

    fn set_speed(&mut self, speed: f64) {
        // Finer steps than this cannot be heard, let alone measured.
        if (speed - self.speed).abs() > 1e-6 && speed.is_finite() {
            self.speed = speed.clamp(0.9, 1.1);
            self.send(Command::Speed(self.speed));
        }
    }

    pub fn status(&self) -> PlayerStatus {
        let current = self.current.as_ref();
        PlayerStatus {
            song: current.map(|d| d.song),
            state: match current {
                None => DeckState::Empty,
                Some(d) if d.from_start.is_none() => DeckState::Loading,
                Some(_) if self.finished => DeckState::Finished,
                Some(_) if self.wants_play => DeckState::Playing,
                Some(_) => DeckState::Paused,
            },
            position_s: self.position_s,
            duration_s: current
                .and_then(|d| d.from_start.as_ref())
                .and_then(|t| t.duration_s),
            has_stems: current
                .and_then(|d| d.from_start.as_ref())
                .is_some_and(|t| t.has_stems),
            preload: match &self.next {
                None => PreloadState::None,
                Some(d) if d.from_start.is_some() => PreloadState::Ready(d.song),
                Some(d) => PreloadState::Loading(d.song),
            },
            has_sound_card: self.has_sound_card,
            underruns: self.underruns,
        }
    }

    /// Handles everything that happened since the last call.
    pub fn poll(&mut self) -> Vec<PlayerEvent> {
        while self.link.garbage.pop().is_ok() {}
        self.catch_up();
        while let Ok(event) = self.output_events.try_recv() {
            self.output_changed(event);
        }
        while let Ok(done) = self.loads.1.try_recv() {
            self.loaded(done);
        }
        while let Ok(report) = self.link.reports.pop() {
            self.reported(&report);
        }
        while let Ok((stream, error)) = self.read_errors.1.try_recv() {
            if self.stream == Some(stream)
                && let Some(deck) = &self.current
            {
                self.events.push(PlayerEvent::ReadFailed(deck.song, error));
            }
        }
        std::mem::take(&mut self.events)
    }

    fn output_changed(&mut self, event: OutputEvent) {
        match event {
            OutputEvent::Opened { rate } => {
                self.has_sound_card = true;
                self.events.push(PlayerEvent::SoundCardReady);
                if self.rate.replace(rate) == Some(rate) {
                    return;
                }
                // Songs are prepared for one sample rate. Everything asked for
                // before, or prepared for another card, is (re)loaded now.
                let position_s = self.position_s;
                if let Some(mut deck) = self.current.take() {
                    let resume = deck.from_start.is_some() && !self.finished;
                    self.start_loading(&mut deck, 0.0);
                    deck.from_start = None;
                    self.current = Some(deck);
                    self.switch(None);
                    // A jump that was still loading starts over from here, too.
                    self.resume_at = self
                        .resume_at
                        .or((resume && position_s > 0.0).then_some(position_s));
                }
                if let Some(mut deck) = self.next.take() {
                    deck.from_start = None;
                    self.start_loading(&mut deck, 0.0);
                    self.next = Some(deck);
                }
            }
            OutputEvent::Lost { reason } => {
                self.has_sound_card = false;
                let stopped = self.tracker.stop(self.position_s);
                self.events.extend(stopped.map(PlayerEvent::Transport));
                self.events.push(PlayerEvent::SoundCardLost(reason));
            }
        }
    }

    fn start_loading(&mut self, deck: &mut Deck, start_s: f64) {
        self.counter = self.counter.wrapping_add(1);
        let job = self.counter;
        deck.job = Some(job);
        let Some(rate) = self.rate else {
            return; // Follows as soon as the sound card is known.
        };
        let sound = deck.sound.clone();
        let results = self.loads.0.clone();
        let spawned = std::thread::Builder::new()
            .name("audio loader".into())
            .spawn(move || {
                let result = Track::load(&sound, rate, start_s);
                // The player may be gone already.
                let _ = results.send(LoadResult { job, result });
            });
        if let Err(error) = spawned {
            let result = Err(AudioError::Read(error.to_string()));
            let _ = self.loads.0.send(LoadResult { job, result });
        }
    }

    fn loaded(&mut self, done: LoadResult) {
        let is_it = |deck: &Option<Deck>| deck.as_ref().is_some_and(|d| d.job == Some(done.job));
        if is_it(&self.next) {
            let Some(deck) = &mut self.next else { return };
            deck.job = None;
            match done.result {
                Ok(track) => {
                    deck.from_start = Some(track);
                    self.events.push(PlayerEvent::Preloaded(deck.song));
                }
                Err(error) => {
                    self.events.push(PlayerEvent::LoadFailed(deck.song, error));
                    self.next = None;
                }
            }
        } else if is_it(&self.current) {
            let Some(deck) = &mut self.current else {
                return;
            };
            deck.job = None;
            let song = deck.song;
            match done.result {
                Ok(track) if track.start_s > 0.0 => {
                    self.position_s = track.start_s;
                    self.switch(Some(&track));
                }
                Ok(track) => {
                    deck.from_start = Some(track);
                    self.events.push(PlayerEvent::Loaded(song));
                    match self.resume_at.take() {
                        Some(position_s) => self.seek(position_s),
                        None => self.cue_start(),
                    }
                }
                Err(error) => {
                    if deck.from_start.is_none() {
                        self.current = None;
                        self.wants_play = false;
                        self.send(Command::Playing(false));
                    }
                    self.events.push(PlayerEvent::LoadFailed(song, error));
                }
            }
        }
    }

    /// Puts the current song at its start, or silence while it is still loading.
    fn cue_start(&mut self) {
        self.cue(0.0);
    }

    /// The same shortly after the start, inside of what is in memory.
    fn cue(&mut self, position_s: f64) {
        self.resume_at = None;
        self.position_s = position_s;
        let track = self.current.as_mut().and_then(|deck| {
            if deck.from_start.is_some() {
                deck.job = None; // A jump that is still loading is out of date.
            }
            deck.from_start.clone()
        });
        self.switch_from(track.as_ref(), position_s);
    }

    fn switch(&mut self, track: Option<&Track>) {
        self.switch_from(track, 0.0);
    }

    fn switch_from(&mut self, track: Option<&Track>, skip_s: f64) {
        self.finished = false;
        self.counter = self.counter.wrapping_add(1);
        let id = self.counter;
        self.stream = track.map(|_| id);
        let stems = self.current.as_ref().map(|d| d.stems.clone());
        let stems = stems.unwrap_or_default();
        let stream = track.map(|t| t.stream(id, skip_s, stems, self.read_errors.0.clone()));
        self.send(Command::Switch(stream));
    }

    fn reported(&mut self, report: &Report) {
        let Some(rate) = self.rate else { return };
        self.underruns = report.underruns;
        // Reports from before the last switch say nothing about this song.
        if report.stream != self.stream {
            return;
        }
        if let Some(transport) = self.tracker.update(report, rate) {
            self.events.push(PlayerEvent::Transport(transport));
        }
        if report.stream.is_none() {
            return;
        }
        self.position_s = report.song_frame / f64::from(rate);
        if report.ended && !self.finished {
            self.finished = true;
            self.wants_play = false;
            if let Some(deck) = &self.current {
                self.events.push(PlayerEvent::Finished(deck.song));
            }
        }
    }

    fn send(&mut self, command: Command) {
        // Without a sound card nobody empties the queue.
        if self.link.commands.push(command).is_err() {
            self.out_of_sync = true;
        }
    }

    /// Repeats the state after commands were lost.
    fn catch_up(&mut self) {
        if !self.out_of_sync || self.link.commands.slots() < 8 {
            return;
        }
        self.out_of_sync = false;
        self.send(Command::Volume(self.volume));
        self.send(Command::Speed(self.speed));
        let position_s = self.position_s;
        self.cue_start();
        if position_s > 0.0 {
            self.seek(position_s);
        }
        self.send(Command::Playing(self.wants_play));
    }
}

impl Deck {
    fn new(song: SongId, sound: Sound) -> Self {
        Self {
            song,
            sound,
            stems: StemPlay::default(),
            from_start: None,
            job: None,
        }
    }
}

/// Stands in for the sound card.
pub struct ManualOutput {
    renderer: Renderer,
    events: Sender<OutputEvent>,
}

impl ManualOutput {
    /// Fetches the next frames, the first of which counts as heard at `audible_s`.
    /// Unlike a sound card this waits for the decoder, so nothing goes missing.
    pub fn render(&mut self, frames: usize, audible_s: f64) -> Vec<[f32; 2]> {
        while !self.renderer.is_ready(frames) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut out = vec![[0.0; 2]; frames];
        self.renderer.render(&mut out, audible_s);
        out
    }

    /// Simulates unplugging the sound card.
    pub fn unplug(&mut self) {
        let _ = self.events.send(OutputEvent::Lost {
            reason: "simuliert".into(),
        });
    }

    /// Simulates plugging in a sound card.
    pub fn plug_in(&mut self, rate: u32) {
        self.renderer.begin_session(rate);
        let _ = self.events.send(OutputEvent::Opened { rate });
    }
}
