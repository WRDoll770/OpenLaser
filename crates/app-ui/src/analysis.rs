//! Reads whole songs in the background, one at a time: for the picture of the
//! sound and to find the tempo.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

use analysis_offline::{AnalysisError, RATE, tempo_map};
use core_model::{SongId, TempoMap};

/// Samples per peak.
const PEAK: usize = 147;

/// Loudness over time, for drawing.
#[derive(Debug, Default)]
pub struct Loudness {
    peaks: Vec<u8>,
}

impl Loudness {
    fn new(samples: &[f32]) -> Self {
        let peak = |part: &[f32]| part.iter().fold(0.0f32, |max, s| max.max(s.abs()));
        let peaks = samples.chunks(PEAK).map(|c| (peak(c) * 255.0) as u8);
        Self {
            peaks: peaks.collect(),
        }
    }

    /// Loudest moment of a stretch, from 0 to 1.
    pub fn peak(&self, from_s: f64, to_s: f64) -> f32 {
        let index = |s: f64| (s.max(0.0) * f64::from(RATE) / PEAK as f64) as usize;
        let from = index(from_s).min(self.peaks.len());
        let to = (index(to_s) + 1).clamp(from, self.peaks.len());
        let max = self.peaks[from..to].iter().max();
        f32::from(max.copied().unwrap_or(0)) / 255.0
    }
}

pub struct Job {
    pub song: SongId,
    pub file: PathBuf,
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
        if let Some((loudness, tempo)) = work(&job.file, job.find_tempo, &queue.quit) {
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
fn work(file: &Path, find_tempo: bool, quit: &AtomicBool) -> Option<(Loudness, Tempo)> {
    let samples = match audio_engine::read_mono(file, RATE, |_| !quit.load(Relaxed)) {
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
    Some((Loudness::new(&samples), tempo))
}
