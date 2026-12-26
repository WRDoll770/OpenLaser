use std::sync::Arc;

use core_model::{
    Effects, InterfaceConfig, InterfaceId, LaserCue, ModelError, Project, Shape, SongId, TempoMap,
    Transport, curve_at,
};

use crate::paths::PathBuffer;
use crate::worker::LIVE_SLOTS;

/// Read-only snapshot of a song's laser cues for the output threads.
#[derive(Debug, Default)]
pub struct Show {
    tempo_map: Option<TempoMap>,
    /// Shape references are resolved up front, sorted by start.
    cues: Vec<(LaserCue, Arc<Shape>)>,
    /// Pairs of time and brightness.
    dimmers: Vec<(InterfaceId, Vec<(f64, f32)>)>,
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
        let map = song.tempo_map.as_ref();
        let dimmers = song.dimmers.iter();
        let dimmers = dimmers.filter_map(|d| Some((d.interface, d.in_seconds(map?))));
        Ok(Self {
            tempo_map: song.tempo_map.clone(),
            cues,
            dimmers: dimmers.collect(),
        })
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

    /// How bright the interface is at `now_s` according to the song, from 0 to 1.
    /// While the song is paused, the value where it stands holds, so that live shapes
    /// do not suddenly get bright. Without a song nothing is dimmed. Allocation-free.
    pub fn dimmer(&self, now_s: f64, id: InterfaceId) -> f32 {
        let transport = &self.transport;
        let time_s = transport.song_time(now_s).unwrap_or(transport.song_s);
        let mut dimmers = self.show.dimmers.iter();
        let curve = dimmers.find(|(interface, _)| *interface == id);
        let value = curve.and_then(|(_, c)| curve_at(c, time_s));
        value.unwrap_or(1.0)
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
