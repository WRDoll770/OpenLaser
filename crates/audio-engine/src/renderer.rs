use rtrb::{Consumer, Producer, RingBuffer};

use crate::decode::Frame;
use crate::sinc::Sinc;
use crate::stems::{Mixer, StemPlay};
use crate::track::{Next, Stream};

/// Short fade against clicks when the sound is interrupted.
const FADE_S: f32 = 0.005;

pub(crate) enum Command {
    /// Replaces the current song, `None` for silence.
    Switch(Option<Box<Stream>>),
    Playing(bool),
    /// Begins to play with the frame that is heard at this time.
    StartAt(f64),
    /// Speed, `1.0` = original. Changes the pitch as well.
    Speed(f64),
    Volume(f32),
    /// For the stems of the current song.
    Stems(Box<StemPlay>),
}

/// State at the first frame of one callback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Report {
    /// Changes whenever the sound card is opened anew.
    pub session: u32,
    /// Frames sent to the sound card in this session.
    pub device_frame: u64,
    /// When the first frame becomes audible, on the common clock.
    pub audible_s: f64,
    /// Id of the current stream.
    pub stream: Option<u32>,
    /// Between two frames while the speed is not the original one.
    pub song_frame: f64,
    pub speed: f64,
    /// The song really advances in this block.
    pub running: bool,
    /// The song has played to its end.
    pub ended: bool,
    pub underruns: u32,
}

pub(crate) struct RendererLink {
    pub commands: Producer<Command>,
    pub reports: Consumer<Report>,
    pub garbage: Consumer<Garbage>,
}

/// Only there to be freed elsewhere.
pub(crate) enum Garbage {
    Stream(#[expect(dead_code)] Box<Stream>),
    Stems(#[expect(dead_code)] Box<StemPlay>),
}

/// Like [`Next`], but mixed.
enum Sound {
    Frame(Frame),
    NotReady,
    End,
}

struct Voice {
    stream: Box<Stream>,
    mixer: Mixer,
    gain: f32,
    /// Frames around the current one, which is number [`Voice::CENTRE`].
    line: [Frame; Sinc::TAPS],
    /// Frames to fetch before the next one can be played.
    missing: usize,
    /// Silent frames fetched after the end of the song.
    after_end: usize,
    /// Song position.
    frame: u64,
    phase: f64,
}

impl Voice {
    const CENTRE: usize = Sinc::TAPS / 2 - 1;
    const AHEAD: usize = Sinc::TAPS - Self::CENTRE;

    fn new(stream: Box<Stream>) -> Self {
        Self {
            gain: 0.0,
            line: [[0.0; 2]; Sinc::TAPS],
            missing: Self::AHEAD,
            after_end: 0,
            frame: stream.song_frame(),
            phase: 0.0,
            mixer: match &stream.stems {
                Some(stems) => Mixer::new(stems, stream.rate, stream.song_frame()),
                None => Mixer::new(&StemPlay::default(), stream.rate, 0),
            },
            stream,
        }
    }

    fn song_frame(&self) -> f64 {
        self.frame as f64 + self.phase
    }

    fn next(&mut self, sinc: &Sinc, speed: f64) -> Sound {
        while self.missing > 0 {
            let position = self.stream.song_frame();
            let frame = match self.stream.next() {
                Next::Frame(layers) => match &self.stream.stems {
                    Some(stems) => self.mixer.run(stems, position, layers),
                    None => layers[0],
                },
                Next::NotReady => return Sound::NotReady,
                Next::End => {
                    self.after_end += 1;
                    [0.0; 2]
                }
            };
            self.line.rotate_left(1);
            self.line[Sinc::TAPS - 1] = frame;
            self.missing -= 1;
        }
        if self.after_end >= Self::AHEAD {
            return Sound::End;
        }
        let frame = sinc.at(&self.line, Self::CENTRE as f64 + self.phase);
        self.phase += speed;
        self.missing = self.phase as usize;
        self.phase -= self.missing as f64;
        self.frame += self.missing as u64;
        Sound::Frame(frame)
    }
}

/// Mixes the output inside the sound card callback.
pub(crate) struct Renderer {
    commands: Consumer<Command>,
    reports: Producer<Report>,
    /// Whatever is no longer needed travels back, because freeing memory is not allowed here.
    garbage: Producer<Garbage>,
    current: Option<Voice>,
    /// Previous song while it fades out.
    leaving: Option<Voice>,
    playing: bool,
    start_at: Option<f64>,
    speed: f64,
    sinc: Sinc,
    ended: bool,
    volume: f32,
    volume_now: f32,
    session: u32,
    device_frame: u64,
    rate: f64,
    fade_step: f32,
    underruns: u32,
}

impl Renderer {
    pub fn new() -> (Self, RendererLink) {
        let (commands_tx, commands) = RingBuffer::new(64);
        let (reports, reports_rx) = RingBuffer::new(1024);
        let (garbage, garbage_rx) = RingBuffer::new(64);
        let renderer = Self {
            commands,
            reports,
            garbage,
            current: None,
            leaving: None,
            playing: false,
            start_at: None,
            speed: 1.0,
            sinc: Sinc::new(),
            ended: false,
            volume: 1.0,
            volume_now: 1.0,
            session: 0,
            device_frame: 0,
            rate: 1.0,
            fade_step: 1.0,
            underruns: 0,
        };
        let link = RendererLink {
            commands: commands_tx,
            reports: reports_rx,
            garbage: garbage_rx,
        };
        (renderer, link)
    }

    /// Called whenever a sound card has been opened.
    pub fn begin_session(&mut self, rate: u32) {
        self.session = self.session.wrapping_add(1);
        self.device_frame = 0;
        self.rate = f64::from(rate);
        self.fade_step = 1.0 / (FADE_S * rate as f32);
    }

    /// Fills one block, the first frame of which is heard at `audible_s`.
    pub fn render(&mut self, out: &mut [Frame], audible_s: f64) {
        self.apply_commands();
        let start = self.current.as_ref().map(Voice::song_frame);
        // Frame of this block with which the song begins.
        let mut first = 0;
        for (i, frame) in out.iter_mut().enumerate() {
            if let Some(at) = self.start_at
                && audible_s + i as f64 / self.rate >= at
            {
                self.start_at = None;
                self.playing = true;
                first = i;
            }
            *frame = self.next_frame();
        }
        let now = self.current.as_ref().map(Voice::song_frame);
        // A full queue only means that nobody looks at the moment.
        let _ = self.reports.push(Report {
            session: self.session,
            device_frame: self.device_frame + first as u64,
            audible_s: audible_s + first as f64 / self.rate,
            stream: self.current.as_ref().map(|v| v.stream.id),
            song_frame: start.unwrap_or(0.0),
            speed: self.speed,
            running: self.playing && now != start,
            ended: self.ended,
            underruns: self.underruns,
        });
        self.device_frame += out.len() as u64;
    }

    fn apply_commands(&mut self) {
        while let Ok(command) = self.commands.pop() {
            self.apply(command);
        }
    }

    /// The next `frames` frames can be played without a gap.
    pub fn is_ready(&mut self, frames: usize) -> bool {
        self.apply_commands();
        // A little more for a higher speed and for the frames looked ahead at.
        let frames = frames + frames / 16 + Sinc::TAPS;
        let voices = [&self.current, &self.leaving];
        voices
            .into_iter()
            .flatten()
            .all(|voice| voice.stream.has(frames))
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Switch(stream) => {
                let old = std::mem::replace(&mut self.current, stream.map(Voice::new));
                if let Some(old) = old {
                    let previous = self.leaving.replace(old);
                    self.discard(previous);
                }
                self.ended = false;
            }
            Command::Playing(playing) => {
                self.playing = playing;
                self.start_at = None;
            }
            Command::StartAt(at) => self.start_at = Some(at),
            Command::Speed(speed) => self.speed = speed,
            Command::Volume(volume) => self.volume = volume,
            Command::Stems(mut stems) => {
                if let Some(voice) = &mut self.current
                    && let Some(current) = &mut voice.stream.stems
                {
                    std::mem::swap(current, &mut *stems);
                    voice.mixer.changed(current);
                }
                self.throw_away(Garbage::Stems(stems));
            }
        }
    }

    fn next_frame(&mut self) -> Frame {
        let step = self.fade_step;
        let mut sum = [0.0; 2];

        if let Some(voice) = &mut self.current
            && !self.ended
            && (self.playing || voice.gain > 0.0)
        {
            voice.gain = if !self.playing {
                (voice.gain - step).max(0.0)
            } else if voice.frame == 0 {
                1.0 // The first beat keeps its full attack.
            } else {
                (voice.gain + step).min(1.0)
            };
            match voice.next(&self.sinc, self.speed) {
                Sound::Frame(frame) => add(&mut sum, frame, voice.gain),
                Sound::NotReady => {
                    self.underruns = self.underruns.saturating_add(1);
                    voice.gain = 0.0;
                }
                Sound::End => self.ended = true,
            }
        }

        if let Some(voice) = &mut self.leaving {
            voice.gain -= step;
            let frame = if voice.gain > 0.0 {
                voice.next(&self.sinc, self.speed)
            } else {
                Sound::End
            };
            if let Sound::Frame(frame) = frame {
                add(&mut sum, frame, voice.gain);
            } else {
                let done = self.leaving.take();
                self.discard(done);
            }
        }

        let change = (self.volume - self.volume_now).clamp(-step, step);
        self.volume_now += change;
        sum.map(|s| (s * self.volume_now).clamp(-1.0, 1.0))
    }

    fn discard(&mut self, voice: Option<Voice>) {
        if let Some(voice) = voice {
            self.throw_away(Garbage::Stream(voice.stream));
        }
    }

    fn throw_away(&mut self, garbage: Garbage) {
        if let Err(rtrb::PushError::Full(garbage)) = self.garbage.push(garbage) {
            // Only if the player has not looked for many changes. Leaking a little
            // is better than freeing memory during playback.
            std::mem::forget(garbage);
        }
    }
}

fn add(sum: &mut Frame, frame: Frame, gain: f32) {
    sum[0] += frame[0] * gain;
    sum[1] += frame[1] * gain;
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use core_model::{StemLevel, StemMix};

    use super::*;
    use crate::track::Track;

    #[test]
    fn callback_neither_allocates_nor_frees() {
        let click = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/click.flac");
        let track = Track::load(&Path::new(click).into(), 8000, 0.0).unwrap();
        let (errors, _keep) = channel();
        let (mut renderer, mut link) = Renderer::new();
        renderer.begin_session(8000);
        let filtered = StemLevel {
            filter: -0.5,
            ..StemLevel::default()
        };
        let mix = StemMix {
            bass: filtered,
            ..StemMix::default()
        };
        let play = StemPlay::new(mix, &[], None);
        for id in 0..100 {
            // More song changes than the way back can hold.
            let stream = track.stream(id, 0.0, StemPlay::default(), errors.clone());
            let commands = [
                Command::Switch(Some(stream)),
                Command::Playing(true),
                Command::Volume(0.5),
                Command::Speed(1.001),
                Command::Stems(Box::new(play.clone())),
            ];
            for command in commands {
                assert!(link.commands.push(command).is_ok());
            }
            let mut block = [[0.0; 2]; 512];
            let before = alloc_probe::count();
            renderer.render(&mut block, 0.0);
            assert_eq!(alloc_probe::count(), before);
        }
        // The end of the song as well.
        let mut block = [[0.0; 2]; 512];
        let start = Instant::now();
        while !renderer.ended {
            assert!(start.elapsed() < Duration::from_secs(20));
            let before = alloc_probe::count();
            renderer.render(&mut block, 0.0);
            assert_eq!(alloc_probe::count(), before);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Counts heap operations of the current thread.
    #[allow(unsafe_code)]
    mod alloc_probe {
        use std::alloc::{GlobalAlloc, Layout, System};
        use std::cell::Cell;

        thread_local!(static COUNT: Cell<usize> = const { Cell::new(0) });

        struct Probe;

        // SAFETY: forwards everything unchanged to the system allocator.
        unsafe impl GlobalAlloc for Probe {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
                unsafe { System.alloc(layout) }
            }
            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
                unsafe { System.dealloc(ptr, layout) }
            }
        }

        #[global_allocator]
        static PROBE: Probe = Probe;

        pub fn count() -> usize {
            COUNT.with(Cell::get)
        }
    }
}
