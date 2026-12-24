//! Reads whole songs in the background, one at a time: for the picture of the
//! sound and to find the tempo.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

use analysis_offline::{AnalysisError, Profile, RATE, tempo_map};
use audio_engine::{AudioError, StemFiles, read_mono};
use core_model::{SongId, TempoMap};

/// Samples per peak.
const PEAK: usize = 147;

/// Loudness over time, for drawing, and what transitions go by.
#[derive(Debug, Default)]
pub struct Loudness {
    pub profile: Profile,
    peaks: Vec<u8>,
    /// The same for every stem, in the order of [`core_model::Stem::ALL`].
    stems: Option<[Vec<u8>; 4]>,
}

fn peaks(samples: impl Iterator<Item = f32>) -> Vec<u8> {
    let mut peaks = Vec::new();
    for (i, sample) in samples.enumerate() {
        if i % PEAK == 0 {
            peaks.push(0);
        }
        if let Some(last) = peaks.last_mut() {
            *last = (*last).max((sample.abs() * 255.0) as u8);
        }
    }
    peaks
}

impl Loudness {
    pub(crate) fn new(samples: &[f32], stems: Option<[Vec<f32>; 3]>) -> Self {
        let each = |stems: [Vec<f32>; 3]| {
            let [drums, bass, vocals] = &stems;
            let at = |stem: &[f32], i| stem.get(i).copied().unwrap_or(0.0);
            let other = samples.iter().enumerate();
            let other = other.map(|(i, song)| song - at(drums, i) - at(bass, i) - at(vocals, i));
            let [d, b, v] = stems.each_ref().map(|s| peaks(s.iter().copied()));
            [d, b, v, peaks(other)]
        };
        Self {
            profile: Profile::new(samples),
            peaks: peaks(samples.iter().copied()),
            stems: stems.map(each),
        }
    }

    /// Whether the song could be read.
    pub fn is_known(&self) -> bool {
        !self.peaks.is_empty()
    }

    /// Loudest moment of a stretch, from 0 to 1.
    pub fn peak(&self, from_s: f64, to_s: f64) -> f32 {
        loudest(&self.peaks, from_s, to_s)
    }

    pub fn has_stems(&self) -> bool {
        self.stems.is_some()
    }

    /// The same for every stem, if the song has been separated.
    pub fn stems(&self, from_s: f64, to_s: f64) -> Option<[f32; 4]> {
        let stems = self.stems.as_ref()?;
        Some(stems.each_ref().map(|peaks| loudest(peaks, from_s, to_s)))
    }
}

fn loudest(peaks: &[u8], from_s: f64, to_s: f64) -> f32 {
    let index = |s: f64| (s.max(0.0) * f64::from(RATE) / PEAK as f64) as usize;
    let from = index(from_s).min(peaks.len());
    let to = (index(to_s) + 1).clamp(from, peaks.len());
    let max = peaks[from..to].iter().max();
    f32::from(max.copied().unwrap_or(0)) / 255.0
}

pub struct Job {
    pub song: SongId,
    pub file: PathBuf,
    pub stems: Option<StemFiles>,
    /// Otherwise only the loudness.
    pub find_tempo: bool,
    /// The user wants the present tempo map replaced.
    pub replace: bool,
}

pub struct Done {
    pub song: SongId,
    /// Empty if the file cannot be read.
    pub loudness: Arc<Loudness>,
    pub tempo: Option<Result<TempoMap, String>>,
    pub replace: bool,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    changed: Condvar,
    quit: AtomicBool,
}

pub struct Analyzer {
    queue: Arc<Queue>,
    results: (Sender<Done>, Receiver<Done>),
    /// Started with the first job.
    thread: Option<JoinHandle<()>>,
}

impl Analyzer {
    pub fn new() -> Self {
        Self {
            queue: Arc::default(),
            results: channel(),
            thread: None,
        }
    }

    /// `urgent` jobs come before all others.
    pub fn add(&mut self, job: Job, urgent: bool) -> std::io::Result<()> {
        if self.thread.is_none() {
            let (queue, results) = (self.queue.clone(), self.results.0.clone());
            let thread = std::thread::Builder::new().name("analysis".into());
            self.thread = Some(thread.spawn(move || run(&queue, &results))?);
        }
        let mut jobs = self
            .queue
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if urgent {
            jobs.push_front(job);
        } else {
            jobs.push_back(job);
        }
        self.queue.changed.notify_one();
        Ok(())
    }

    /// Lets a waiting song go first.
    pub fn hurry(&self, song: SongId) {
        let mut jobs = self
            .queue
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(job) = jobs
            .iter()
            .position(|j| j.song == song)
            .and_then(|at| jobs.remove(at))
        {
            jobs.push_front(job);
        }
    }

    pub fn poll(&self) -> Option<Done> {
        self.results.1.try_recv().ok()
    }
}

impl Drop for Analyzer {
    fn drop(&mut self) {
        {
            // Under the lock, so that the thread cannot just miss it.
            let _jobs = self.queue.jobs.lock();
            self.queue.quit.store(true, Relaxed);
            self.queue.changed.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(queue: &Queue, results: &Sender<Done>) {
    loop {
        let mut jobs = queue.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let job = loop {
            if queue.quit.load(Relaxed) {
                return;
            }
            if let Some(job) = jobs.pop_front() {
                break job;
            }
            jobs = queue
                .changed
                .wait(jobs)
                .unwrap_or_else(PoisonError::into_inner);
        };
        drop(jobs);
        if let Some((loudness, tempo)) = work(&job, &queue.quit) {
            let done = Done {
                song: job.song,
                loudness: Arc::new(loudness),
                tempo,
                replace: job.replace,
            };
            if results.send(done).is_err() {
                return;
            }
        }
    }
}

type Tempo = Option<Result<TempoMap, String>>;

/// `None` if the program is closing.
fn work(job: &Job, quit: &AtomicBool) -> Option<(Loudness, Tempo)> {
    let find_tempo = job.find_tempo;
    let read = |file: &Path| read_mono(file, RATE, |_| !quit.load(Relaxed));
    let samples = match read(&job.file) {
        Ok(samples) => samples?,
        Err(error) => {
            let tempo = find_tempo.then(|| Err(error.to_string()));
            return Some((Loudness::default(), tempo));
        }
    };
    let tempo = match find_tempo.then(|| tempo_map(&samples, quit)) {
        Some(Err(AnalysisError::Cancelled)) => return None,
        tempo => tempo.map(|t| t.map_err(|e| e.to_string())),
    };
    let stems = job.stems.as_ref().and_then(|files| {
        let [drums, bass, vocals] = files.paths();
        let read = |file: &Path| -> Result<_, AudioError> { Ok(read(file)?.unwrap_or_default()) };
        // Without them there still is the picture of the whole song.
        Some([read(&drums).ok()?, read(&bass).ok()?, read(&vocals).ok()?])
    });
    if quit.load(Relaxed) {
        return None;
    }
    Some((Loudness::new(&samples, stems), tempo))
}
