//! Shared data model of the laser show application.
//!
//! This crate is pure data and logic: no threads, no I/O, no platform code.
//! Everything that changes a project goes through [`Command`] so that undo/redo
//! covers the UI, MIDI and the MCP server alike.

mod blocked;
mod control;
mod cue;
mod dimmer;
mod effects;
mod geometry;
mod ids;
mod interface;
mod mix;
mod mix_edits;
mod placed;
mod project;
mod room_zone;
mod sections;
mod song;
mod stems;
mod stroke;
mod tempo;
mod timecode;
mod transport;

pub use blocked::BlockedArea;
pub use control::{MidiBinding, MidiSettings, SendTimecode, ShowAction};
pub use cue::{CueNote, CueOrigin, LaserCue, RemovedCue, Targets};
pub use dimmer::DimmerCurve;
pub use effects::{Effects, Lfo, Param, ResolvedEffects, Strobe, Waveform};
pub use geometry::{Color, Geometry, Point, Shape, VectorPath};
pub use ids::{CueId, InterfaceId, LaserId, RoomZoneId, ShapeId, SongId};
pub use interface::{
    DriverSettings, GeometricCorrection, InterfaceConfig, MAX_SYNC_OFFSET_MS, SafetyConfig,
    SafetyZone, ScannerProfile,
};
pub use mix::{Mix, MixLayer, MixPart, PartGain, PlacedLayer};
pub use placed::{PlacedLaser, Position};
pub use project::{AtTimecode, Command, History, Project};
pub use room_zone::RoomZone;
pub use song::{AnalysisState, Shelf, Song};
pub use stems::{CurvePoint, Stem, StemCurve, StemLevel, StemMix, StemParam, StemSet, curve_at};
pub use stroke::StrokeSmoothing;
pub use tempo::{BarPosition, MeterChange, TempoMap, WarpMarker};
pub use timecode::{FrameRate, Timecode};
pub use transport::Transport;

/// Why a value was rejected by the model.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ModelError {
    #[error("invalid {what}: {why}")]
    Invalid {
        what: &'static str,
        why: &'static str,
    },
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{what} is still used by {by}")]
    InUse {
        what: &'static str,
        by: &'static str,
    },
}

pub(crate) fn ensure(ok: bool, what: &'static str, why: &'static str) -> Result<(), ModelError> {
    if ok {
        Ok(())
    } else {
        Err(ModelError::Invalid { what, why })
    }
}
