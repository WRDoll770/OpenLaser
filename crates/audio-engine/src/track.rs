use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use core_model::StemMix;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::decode::AudioError;
use crate::stems::{LayerSource, Layers, Sound};

/// Kept in memory for an instant start.
const HEAD_S: f64 = 3.0;
/// Decoded ahead while playing; bridges slow disks.
const AHEAD_S: f64 = 5.0;

/// A song that is ready to play from `start_s`.
#[derive(Clone)]
pub(crate) struct Track {
    sound: Sound,
    pub rate: u32,
    pub start_s: f64,
    pub duration_s: Option<f64>,
    pub has_stems: bool,
    head: Arc<[Layers]>,
}

impl Track {
    /// Reads the beginning. Takes a moment, so not for the main thread.
    pub fn load(sound: &Sound, rate: u32, start_s: f64) -> Result<Self, AudioError> {
        let mut source = LayerSource::open(sound, rate, start_s)?;
        let wanted = (HEAD_S * f64::from(rate)) as usize;
        let mut head = Vec::new();
        while head.len() < wanted && source.read(&mut head)? {}
        Ok(Self {
            sound: sound.clone(),
            rate,
            start_s,
            duration_s: source.duration_s(),
            has_stems: source.has_stems(),
            head: head.into(),
        })
    }

    /// A fresh playback, `skip_s` after the beginning of the track but no further
    /// than what is in memory. Returns at once: while the head plays, a new thread
    /// catches up with the rest of the file.
    pub fn stream(
        &self,
        id: u32,
        skip_s: f64,
        mix: StemMix,
        errors: Sender<(u32, AudioError)>,
    ) -> Box<Stream> {
        let (tx, rx) = RingBuffer::new((AHEAD_S * f64::from(self.rate)) as usize);
        let ended = Arc::new(AtomicBool::new(false));
        let feeder = Feeder {
            track: self.clone(),
            tx,
            ended: ended.clone(),
        };
        let spawned = std::thread::Builder::new()
            .name("audio decoder".into())
            .spawn({
                let errors = errors.clone();
                move || {
                    if let Err(error) = feeder.run() {
                        // The player may be gone already.
                        let _ = errors.send((id, error));
                    }
                }
            });
        if let Err(error) = spawned {
            // The head still plays and then the song ends.
            ended.store(true, Ordering::Release);
            let _ = errors.send((id, AudioError::Read(error.to_string())));
        }
        Box::new(Stream {
            id,
            rate: self.rate,
            mix: self.has_stems.then_some(mix),
            first_frame: (self.start_s * f64::from(self.rate)).round() as u64,
            head: self.head.clone(),
            position: ((skip_s * f64::from(self.rate)).round() as usize).min(self.head.len()),
            rest: rx,
            ended,
        })
    }
}

struct Feeder {
    track: Track,
    tx: Producer<Layers>,
    ended: Arc<AtomicBool>,
}

impl Feeder {
    fn run(mut self) -> Result<(), AudioError> {
        let result = self.feed();
        // Set even after an error, so that the song ends instead of hanging.
        self.ended.store(true, Ordering::Release);
        result
    }

    fn feed(&mut self) -> Result<(), AudioError> {
        let track = &self.track;
        let mut source = LayerSource::open(&track.sound, track.rate, track.start_s)?;
        // Decoding the head again makes the seam behind it exact to the sample.
        let mut skip = track.head.len();
        let mut chunk = Vec::new();
        let mut more = true;
        while more {
            chunk.clear();
            more = source.read(&mut chunk)?;
            let skipped = skip.min(chunk.len());
            skip -= skipped;
            let mut rest = &chunk[skipped..];
            while !rest.is_empty() {
                if self.tx.is_abandoned() {
                    return Ok(());
                }
                let (_, unsent) = self.tx.push_partial_slice(rest);
                if unsent.len() == rest.len() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                rest = unsent;
            }
        }
        Ok(())
    }
}

pub(crate) enum Next {
    Frame(Layers),
    /// The decoder has fallen behind.
    NotReady,
    End,
}

/// One playback of a track. Used inside the sound card callback.
pub(crate) struct Stream {
    pub id: u32,
    pub rate: u32,
    /// At the beginning of the playback. `None` without stems.
    pub mix: Option<StemMix>,
    first_frame: u64,
    head: Arc<[Layers]>,
    position: usize,
    rest: Consumer<Layers>,
    ended: Arc<AtomicBool>,
}

impl Stream {
    /// Song position of the next frame.
    pub fn song_frame(&self) -> u64 {
        self.first_frame + self.position as u64
    }

    /// `frames` more frames are waiting, or all that are left.
    pub fn has(&self, frames: usize) -> bool {
        let ended = self.ended.load(Ordering::Acquire);
        let head = self.head.len().saturating_sub(self.position);
        ended || head + self.rest.slots() >= frames.min(self.rest.buffer().capacity())
    }

    pub fn next(&mut self) -> Next {
        let frame = match self.head.get(self.position) {
            Some(frame) => *frame,
            None => {
                // Asked before popping: everything was pushed before the flag.
                let ended = self.ended.load(Ordering::Acquire);
                match self.rest.pop() {
                    Ok(frame) => frame,
                    Err(_) if ended => return Next::End,
                    Err(_) => return Next::NotReady,
                }
            }
        };
        self.position += 1;
        Next::Frame(frame)
    }
}
