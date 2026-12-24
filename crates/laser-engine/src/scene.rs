use std::sync::Arc;

use core_model::{
    Effects, InterfaceConfig, InterfaceId, LaserCue, ModelError, Project, Shape, SongId, TempoMap,
};

use crate::paths::PathBuffer;
use crate::worker::LIVE_SLOTS;

/// Read-only snapshot of a song's laser cues for the output threads.
#[derive(Debug, Default)]
pub struct Show {
    tempo_map: Option<TempoMap>,
    /// Shape references are resolved up front, sorted by start.
    cues: Vec<(LaserCue, Arc<Shape>)>,
}

impl Show {
    /// A song without tempo map or cues gives an empty show, which is fine.
    pub fn for_song(project: &Project, song: SongId) -> Result<Self, ModelError> {
        let song = project
            .songs
            .get(&song)
            .ok_or(ModelError::NotFound("song"))?;
        let mut cues = song
            .cues
            .iter()
            .map(|cue| {
                let shape = project
                    .shapes
                    .get(&cue.shape)
                    .ok_or(ModelError::NotFound("shape"))?;
                Ok((cue.clone(), Arc::new(shape.clone())))
            })
            .collect::<Result<Vec<_>, ModelError>>()?;
        cues.sort_by(|a, b| a.0.start_beat.total_cmp(&b.0.start_beat));
        Ok(Self {
            tempo_map: song.tempo_map.clone(),
            cues,
        })
    }
}

/// Song position as a function of engine time. Sent whenever playback starts,
/// stops, jumps or is corrected against the audio clock or MIDI timecode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transport {
    pub playing: bool,
    /// `song_s` is the audible position at engine time `engine_s`.
    pub engine_s: f64,
    pub song_s: f64,
    /// Playback speed, 1.0 = original.
    pub rate: f64,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            playing: false,
            engine_s: 0.0,
            song_s: 0.0,
            rate: 1.0,
        }
    }
}

impl Transport {
    pub fn is_valid(&self) -> bool {
        self.engine_s.is_finite()
            && self.song_s.is_finite()
            && self.rate.is_finite()
            && self.rate > 0.0
    }

    /// `None` while stopped, so that a paused song never leaves a beam standing.
    fn song_time(&self, engine_s: f64) -> Option<f64> {
        self.playing
            .then_some(self.song_s + (engine_s - self.engine_s) * self.rate)
    }
}

/// A shape switched on by hand or by a MIDI note.
#[derive(Debug, Clone)]
pub(crate) struct LiveShape {
    pub shape: Arc<Shape>,
    pub effects: Effects,
    pub on_s: f64,
    pub off_s: Option<f64>,
}

/// Everything one interface needs to know to draw a moment.
pub(crate) struct Scene {
    pub show: Arc<Show>,
    pub transport: Transport,
    pub live: [Option<LiveShape>; LIVE_SLOTS],
    /// Beat clock for live shapes while no song with a tempo map is running.
    pub live_bpm: f64,
}

impl Scene {
    pub fn new() -> Self {
        Self {
            show: Arc::default(),
            transport: Transport::default(),
            live: std::array::from_fn(|_| None),
            live_bpm: 120.0,
        }
    }

    /// Collects all paths visible at `now_s`, which already includes the sync
    /// offset of the interface. Allocation-free.
    pub fn collect(
        &mut self,
        now_s: f64,
        id: InterfaceId,
        config: &InterfaceConfig,
        out: &mut PathBuffer,
    ) {
        out.clear();
        let song_beat = self
            .transport
            .song_time(now_s)
            .zip(self.show.tempo_map.as_ref())
            .map(|(time, map)| map.beat_at(time));

        if let Some(beat) = song_beat {
            for (cue, shape) in &self.show.cues {
                if cue.start_beat > beat {
                    break;
                }
                if cue.is_active_at(beat) && cue.targets.includes(id) {
                    let effects = cue.effects.resolve(beat - cue.start_beat);
                    out.add_shape(shape, &effects, &config.correction);
                }
            }
        }

        let beat = song_beat.unwrap_or(now_s * self.live_bpm / 60.0);
        for slot in &mut self.live {
            let Some(live) = slot else { continue };
            if live.off_s.is_some_and(|off| now_s >= off) {
                *slot = None; // The engine still holds the shape, nothing is freed here.
            } else if now_s >= live.on_s {
                out.add_shape(&live.shape, &live.effects.resolve(beat), &config.correction);
            }
        }
    }
}
