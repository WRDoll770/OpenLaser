//! Separates songs into stems in the background, one after the other.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use audio_engine::{StemFiles, StemWriter, read_stereo};
use core_model::{Song, SongId};
use stem_separation::{RATE, Separator, StemError, Weights};

/// Where the stems of all songs are.
#[derive(Debug, Clone)]
pub struct StemFolder(PathBuf);

impl StemFolder {
    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn beside(library: &Path) -> Option<Self> {
        library.parent().map(|dir| Self(dir.join("Stems")))
    }

    /// The name of the audio file is part of it, because a mix gets a new file
    /// when it is rendered again.
    fn of(&self, song: &Song) -> PathBuf {
        let audio = song.audio_file.file_name().unwrap_or_default();
        self.0
            .join(format!("{} {}", song.id.0, audio.to_string_lossy()))
    }

    /// Only if the song has been separated.
    pub fn files(&self, song: &Song) -> Option<StemFiles> {
        let files = StemFiles::in_folder(self.of(song));
        files.exist().then_some(files)
    }

    /// Removes the stems of songs that are gone. Only when the program starts,
    /// because until then an undo can bring them back.
    pub fn clean<'a>(&self, songs: impl Iterator<Item = &'a Song>) {
        let used: Vec<_> = songs.map(|song| self.of(song)).collect();
        let folders = std::fs::read_dir(&self.0).into_iter().flatten().flatten();
        for folder in folders.map(|entry| entry.path()) {
            if !used.contains(&folder) {
                // It is tried again next time.
                let _ = std::fs::remove_dir_all(folder);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Waiting,
    /// Share that is done, from 0 to 1.
    Download(f32),
    Separate(f32),
}

/// What a running job tells the window, and the other way round.
#[derive(Default)]
pub(crate) struct Progress {
    separating: AtomicBool,
    /// In thousandths.
    share: AtomicU32,
    cancel: AtomicBool,
}

impl Progress {
    fn set(&self, done: usize, all: usize) -> bool {
        let share = done as f64 / all.max(1) as f64;
        self.share.store((share * 1000.0) as u32, Relaxed);
        !self.cancel.load(Relaxed)
    }

    fn step(&self) -> Step {
        let share = self.share.load(Relaxed) as f32 / 1000.0;
        if self.separating.load(Relaxed) {
            Step::Separate(share)
        } else {
            Step::Download(share)
        }
    }
}

pub(crate) struct Order {
    song: Song,
    /// Where the stems go.
    pub target: PathBuf,
    models: PathBuf,
    threads: usize,
}

struct Job {
    song: SongId,
    title: String,
    progress: Arc<Progress>,
    result: Receiver<Result<(), StemError>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Relaxed);
    }
}

type Work = fn(&Order, &Progress) -> Result<(), StemError>;

pub struct Separation {
    waiting: VecDeque<Song>,
    job: Option<Job>,
    /// Otherwise only one, so that the computer stays free for other things.
    pub all_cores: bool,
    pub(crate) work: Work,
}

impl Default for Separation {
    fn default() -> Self {
        Self {
            waiting: VecDeque::new(),
            job: None,
            all_cores: true,
            work: separate,
        }
    }
}

impl Separation {
    pub fn add(&mut self, song: &Song) {
        if self.step(song.id).is_none() {
            self.waiting.push_back(song.clone());
        }
    }

    pub fn cancel(&mut self, song: SongId) {
        self.waiting.retain(|s| s.id != song);
        if self.job.as_ref().is_some_and(|job| job.song == song) {
            self.job = None;
        }
    }

    /// How far a song is, if it is to be separated.
    pub fn step(&self, song: SongId) -> Option<Step> {
        match &self.job {
            Some(job) if job.song == song => Some(job.progress.step()),
            _ => {
                let waits = self.waiting.iter().any(|s| s.id == song);
                waits.then_some(Step::Waiting)
            }
        }
    }

    /// Songs still to be done.
    pub fn left(&self) -> usize {
        self.waiting.len() + usize::from(self.job.is_some())
    }

    /// Goes on with the next song. Returns the one that has just ended, with a
    /// message if something went wrong.
    pub fn poll(&mut self, folder: Option<&StemFolder>) -> Option<(SongId, Option<String>)> {
        if let Some(job) = &self.job {
            let result = match job.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    Err(StemError::Model("unerwartet abgebrochen".into()))
                }
            };
            let error = result.err().map(|e| format!("{}: {e}", job.title));
            let song = job.song;
            if error.is_some() {
                // Without internet the others would fail as well.
                self.waiting.clear();
            }
            self.job = None;
            return Some((song, error));
        }
        let (song, folder) = (self.waiting.pop_front()?, folder?);
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let order = Order {
            target: folder.of(&song),
            models: folder.0.with_file_name("Modelle"),
            threads: if self.all_cores { cores } else { 1 },
            song,
        };
        let (sender, result) = channel();
        let progress = Arc::new(Progress::default());
        self.job = Some(Job {
            song: order.song.id,
            title: order.song.title.clone(),
            progress: progress.clone(),
            result,
        });
        let work = self.work;
        std::thread::spawn(move || {
            // The program may be closed already.
            let _ = sender.send(work(&order, &progress));
        });
        None
    }
}

fn separate(order: &Order, progress: &Progress) -> Result<(), StemError> {
    let weights = Weights::in_folder(&order.models);
    if !weights.is_present() {
        weights.download(|bytes| progress.set(bytes, Weights::LENGTH))?;
    }
    progress.set(0, 1);
    progress.separating.store(true, Relaxed);
    let audio = |e: audio_engine::AudioError| StemError::File(e.to_string());
    let go_on = |_| !progress.cancel.load(Relaxed);
    let song = read_stereo(&order.song.audio_file, RATE, go_on)
        .map_err(audio)?
        .ok_or(StemError::Cancelled)?;
    let separator = Separator::new(&weights, order.threads)?;

    // It only gets its name once everything is there. A cancelled job for the same
    // song may still be cleaning up its own.
    let part = order
        .target
        .with_file_name(format!("{}.part", SongId::new().0));
    let write = || {
        let mut writer = StemWriter::create(&StemFiles::in_folder(&part), RATE).map_err(audio)?;
        let mut done = 0;
        separator.run(&song, |stems| {
            done += stems.drums.len();
            writer
                .write([&stems.drums, &stems.bass, &stems.vocals])
                .map_err(audio)?;
            if progress.set(done, song.len()) {
                Ok(())
            } else {
                Err(StemError::Cancelled)
            }
        })?;
        writer.finish().map_err(audio)?;
        std::fs::rename(&part, &order.target).map_err(|e| StemError::File(e.to_string()))
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&part);
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Everything counts as drums.
    pub(crate) fn pretend(order: &Order, _: &Progress) -> Result<(), StemError> {
        let song = read_stereo(&order.song.audio_file, RATE, |_| true);
        let song = song.unwrap().unwrap();
        let files = StemFiles::in_folder(&order.target);
        let mut writer = StemWriter::create(&files, RATE).unwrap();
        let silence = vec![[0.0; 2]; song.len()];
        writer.write([&song, &silence, &silence]).unwrap();
        writer.finish().unwrap();
        Ok(())
    }

    #[test]
    fn only_stems_of_known_songs_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let folder = StemFolder::beside(&dir.path().join("library.sqlite")).unwrap();
        let songs = ["a.wav", "b.wav"].map(|file| Song::new("Song", file, 1.0));
        for song in &songs {
            assert!(folder.files(song).is_none());
            StemWriter::create(&StemFiles::in_folder(folder.of(song)), RATE)
                .and_then(StemWriter::finish)
                .unwrap();
            assert!(folder.files(song).is_some());
        }
        // Rendered again, so the stems no longer fit.
        let again = Song {
            audio_file: "c.wav".into(),
            ..songs[0].clone()
        };
        assert!(folder.files(&again).is_none());
        folder.clean([&again, &songs[1]].into_iter());
        assert!(folder.files(&songs[0]).is_none());
        assert!(folder.files(&songs[1]).is_some());
    }

    #[test]
    fn songs_wait_for_each_other_and_can_be_cancelled() {
        let folder = StemFolder("weg/Stems".into());
        let mut separation = Separation {
            work: |_, progress| {
                while !progress.cancel.load(Relaxed) {
                    std::thread::yield_now();
                }
                Err(StemError::Cancelled)
            },
            ..Separation::default()
        };
        let [a, b] = ["a", "b"].map(|title| Song::new(title, "x.wav", 1.0));
        separation.add(&a);
        separation.add(&b);
        separation.add(&a);
        assert_eq!(separation.left(), 2);
        assert_eq!(separation.poll(Some(&folder)), None);
        assert_eq!(separation.step(a.id), Some(Step::Download(0.0)));
        assert_eq!(separation.step(b.id), Some(Step::Waiting));
        separation.cancel(a.id);
        assert_eq!(separation.poll(Some(&folder)), None);
        assert_eq!(separation.step(a.id), None);
        assert_eq!(separation.step(b.id), Some(Step::Download(0.0)));
    }
}
