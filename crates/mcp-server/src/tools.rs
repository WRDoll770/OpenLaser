//! The tools: what they are called, what they take and what they mean. Pure
//! functions of the project.

use core_model::{
    Command, CueId, CueNote, CurvePoint, Effects, InterfaceId, LaserCue, MeterChange, Mix,
    MixLayer, MixPart, ModelError, Project, Shape, ShapeId, Song, SongId, StemSet, Targets,
    TempoMap, VectorPath, WarpMarker,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::venue::{self, Picture};

/// Longest time for which a shape may be shown live. It goes out by itself, even
/// if the assistant is never heard of again.
pub const MAX_LIGHT_S: f64 = 30.0;

/// One song of a mix that is to be made. Beats are those of the song.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixSong {
    pub song_id: SongId,
    /// Without cuts the whole song.
    pub from_beat: Option<f64>,
    pub to_beat: Option<f64>,
    /// Beats together with the song before. `None`: the app looks for a good
    /// transition.
    pub overlap_beats: Option<f64>,
    /// `1.0` = as in the song.
    #[serde(default = "unchanged")]
    pub volume: f32,
    /// `1.0` = as fast as the song.
    #[serde(default = "own_speed")]
    pub speed: f64,
    /// `None`: if both songs have stems.
    pub by_stems: Option<bool>,
    #[serde(default)]
    pub stems: StemSet,
    /// Pieces of songs that lie over this one.
    #[serde(default)]
    pub layers: Vec<LayerSong>,
}

/// As [`MixLayer`], in the words of the other tools.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerSong {
    pub song_id: SongId,
    pub at_beat: f64,
    pub from_beat: f64,
    pub length_beats: f64,
    #[serde(default = "unchanged")]
    pub volume: f32,
    #[serde(default)]
    pub stems: StemSet,
    #[serde(default)]
    pub fade_beats: f64,
    #[serde(default = "own_speed")]
    pub pace: f64,
}

fn unchanged() -> f32 {
    1.0
}

fn own_speed() -> f64 {
    1.0
}

/// As in the window of the app.
const BPM: std::ops::RangeInclusive<f64> = 20.0..=400.0;
const BEATS_PER_BAR: std::ops::RangeInclusive<u8> = 2..=7;

/// A mix that is to be made or made anew.
#[derive(Debug, PartialEq)]
pub struct Arrangement {
    /// The mix itself.
    pub song: SongId,
    pub is_new: bool,
    pub title: String,
    pub songs: Vec<MixSong>,
    pub keep_key: bool,
}

/// What the app has to do for a call.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Nothing but answer.
    Answer(Value),
    /// Carry out the edit and then answer.
    Edit(Command, Value),
    /// Show a shape for some seconds. Stays dark unless the user has armed the
    /// lasers.
    Light {
        shape: ShapeId,
        effects: Effects,
        targets: Targets,
        seconds: f64,
    },
    Blackout,
    /// Draw the venue. Sends nothing to the lasers.
    Picture(Picture),
    /// Render a mix again.
    Render {
        song: SongId,
        mix: Mix,
        tempo_map: TempoMap,
    },
    /// Put songs together and render the mix.
    Arrange(Arrangement),
    /// Look for songs on this computer.
    FindFiles {
        query: String,
        /// `None`: where songs usually are.
        folder: Option<String>,
    },
    Import(Vec<String>),
    /// Tell what is still being done in the background.
    Progress,
}

pub(crate) struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
    pub read_only: bool,
}

const BEATS: &str = "Positions are beats (quarter notes) of the song, not seconds. \
    get_song_analysis tells where the bars are.";

pub(crate) fn tools() -> Vec<Tool> {
    let id = |what: &str| json!({"type": "string", "format": "uuid", "description": what});
    let object = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    };
    let cue = |mut more: Value| {
        let fields = json!({
            "start_beat": {"type": "number", "description": BEATS},
            "length_beats": {"type": "number", "exclusiveMinimum": 0},
            "effects": effects_schema(),
            "interface_ids": {
                "type": "array",
                "items": {"type": "string", "format": "uuid"},
                "description": "Lasers that show the cue. Without this: all of them.",
            },
            "midi_note": {
                "type": "object",
                "description": "MIDI note held for other devices while the cue lasts.",
                "properties": {
                    "channel": {"type": "integer", "minimum": 0, "maximum": 15},
                    "note": {"type": "integer", "minimum": 0, "maximum": 127},
                },
                "required": ["channel", "note"],
            },
        });
        if let (Some(more), Value::Object(fields)) = (more.as_object_mut(), fields) {
            more.extend(fields);
        }
        more
    };
    let stems = json!({
        "type": "array",
        "items": {"enum": ["drums", "bass", "vocals", "other"]},
        "description": "Only these are heard; other is the melody and everything else. The song has \
            to be separated into stems by the user. Without this all of it is heard.",
    });
    let layers = json!({
        "type": "array",
        "description": "Pieces of songs that are heard on top of this one, such as the melody or the \
            voice of the next song as a teaser. They follow the tempo of the mix, keep their key \
            and move along with this song.",
        "items": {
            "type": "object",
            "properties": {
                "song_id": id("From list_songs. It can be a mix as well."),
                "at_beat": {
                    "type": "number",
                    "description": "Where it begins, in beats of the song it lies over.",
                },
                "from_beat": {
                    "type": "number",
                    "description": "Which part is heard, in beats of its own song. Bar lines on bar lines sound best.",
                },
                "length_beats": {
                    "type": "number",
                    "exclusiveMinimum": 0,
                    "description": "In beats of the mix. It may last beyond the song below.",
                },
                "stems": stems,
                "volume": {"type": "number", "minimum": 0, "maximum": MixPart::MAX_VOLUME},
                "fade_beats": {
                    "type": "number",
                    "minimum": 0,
                    "description": "Fades in and out over so many beats. Without this it begins and ends at once.",
                },
                "pace": {
                    "type": "number",
                    "minimum": MixLayer::PACES.start(),
                    "maximum": MixLayer::PACES.end(),
                    "description": "Beats of its song per beat of the mix, usually 1. With 2 a song of 180 \
                        bpm goes along as if it had 90, with 0.5 one of 90 as if it had 180. The \
                        closer that is to the tempo of the mix, the less the song is stretched.",
                },
            },
            "required": ["song_id", "at_beat", "from_beat", "length_beats"],
            "additionalProperties": false,
        },
    });
    let mix_songs = json!({
        "type": "array",
        "minItems": 1,
        "description": "In the order in which they play. To cut a song, or to repeat a part of it, \
            list it several times with different cuts and overlap_beats 0.",
        "items": {
            "type": "object",
            "properties": {
                "song_id": id("From list_songs. It can be a mix as well, but not one that contains this mix."),
                "from_beat": {
                    "type": "number",
                    "description": "Where the song is cut at its beginning, in beats of the song. Without this: at its first bar.",
                },
                "to_beat": {
                    "type": "number",
                    "description": "Where it is cut at its end. Without this: after its last bar.",
                },
                "overlap_beats": {
                    "type": "number",
                    "minimum": 0,
                    "description": "How long it plays together with the song before; whole bars sound best. \
                        Usually leave this and the cuts around the transition out: the app then \
                        chooses all of them by structure and key of both songs. With a cut and \
                        without this it is 8 bars, or less for short songs.",
                },
                "volume": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": MixPart::MAX_VOLUME,
                    "description": "1 is as in the song.",
                },
                "speed": {
                    "type": "number",
                    "minimum": MixPart::SPEEDS.start(),
                    "maximum": MixPart::SPEEDS.end(),
                    "description": "Changes the tempo: the wanted bpm divided by the bpm of the song. 1 is its own.",
                },
                "by_stems": {
                    "type": "boolean",
                    "description": "Drums, bass and vocals change over one after the other, if both songs are separated.",
                },
                "stems": stems,
                "layers": layers,
            },
            "required": ["song_id"],
            "additionalProperties": false,
        },
    });
    let keep_key = json!({
        "type": "boolean",
        "description": "Usual: songs keep their key at another speed. False: they get higher or lower like a record. Only together with songs.",
    });
    let cues_stay = json!({
        "type": "boolean",
        "description": "Usual: cues stay at their place in the music. False: they stay on their beats and move with the grid.",
    });
    let tool = |name, description, schema, read_only| Tool {
        name,
        description,
        schema,
        read_only,
    };
    let mut all = vec![
        tool(
            "list_songs",
            "All songs and mixes of the library. listed_under tells where the user sees them. Only \
             those with is_mix can be given to edit_mix.",
            object(json!({}), &[]),
            true,
        ),
        tool(
            "get_song_analysis",
            "Tempo, bars, laser cues and dimmers of one song, and the parts if it is a mix.",
            object(json!({"song_id": id("From list_songs")}), &["song_id"]),
            true,
        ),
        tool(
            "list_shapes",
            "All laser shapes, optionally only those with a tag.",
            object(json!({"tag": {"type": "string"}}), &[]),
            true,
        ),
        tool(
            "get_shape",
            "One shape with its paths, in the form create_shape takes.",
            object(json!({"shape_id": id("From list_shapes")}), &["shape_id"]),
            true,
        ),
        tool(
            "create_shape",
            "Adds a shape to the library. Coordinates go from -1 to 1 with y up, colours from 0 \
             to 1 per channel. Lasers draw lines, so few and short paths look brightest.",
            object(
                json!({
                    "name": {"type": "string"},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "paths": {"type": "array", "minItems": 1, "items": path_schema()},
                }),
                &["name", "paths"],
            ),
            false,
        ),
        tool(
            "add_laser_cue",
            "Puts a shape on the timeline of a song. The song needs a tempo map.",
            object(
                cue(json!({"song_id": id("From list_songs"), "shape_id": id("From list_shapes")})),
                &["song_id", "shape_id", "start_beat", "length_beats"],
            ),
            false,
        ),
        tool(
            "update_laser_cue",
            "Changes a cue. Whatever is left out stays as it is.",
            object(
                cue(json!({
                    "song_id": id("From list_songs"),
                    "cue_id": id("From get_song_analysis"),
                    "shape_id": id("From list_shapes"),
                })),
                &["song_id", "cue_id"],
            ),
            false,
        ),
        tool(
            "remove_laser_cue",
            "Removes a cue from the timeline.",
            object(
                json!({
                    "song_id": id("From list_songs"),
                    "cue_id": id("From get_song_analysis"),
                }),
                &["song_id", "cue_id"],
            ),
            false,
        ),
        tool(
            "set_dimmer",
            "Sets how bright one interface is in the course of a song, or of a finished mix. It \
             applies to all that the interface shows, and holds while the song is paused. points is the whole \
             curve and replaces the old one, which get_song_analysis tells under dimmers.",
            object(
                json!({
                    "song_id": id("From list_songs"),
                    "interface_id": id("From list_interfaces"),
                    "points": {
                        "type": "array",
                        "description": "In rising order, with straight lines in between. In front \
                            of the first and behind the last it stays as it is there. Two points \
                            on the same beat make a jump. An empty list means full brightness.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "beat": {"type": "number", "description": BEATS},
                                "value": {
                                    "type": "number",
                                    "minimum": 0,
                                    "maximum": 1,
                                    "description": "0 is dark, 1 is full brightness.",
                                },
                            },
                            "required": ["beat", "value"],
                        },
                    },
                }),
                &["song_id", "interface_id", "points"],
            ),
            false,
        ),
        tool(
            "edit_beat_grid",
            "Corrects the beat grid of a song or a finished mix, as the user can do under \
             \"Song bearbeiten\". It applies to one section: every new \"one\" begins a section \
             that lasts until the next. Other sections keep their times. For a change of tempo in \
             the middle, use new_one with align and bpm in one call. For a tempo that rises or \
             falls bit by bit, use set_beat_grid. The user can undo it.",
            object(
                json!({
                    "song_id": id("From list_songs"),
                    "at_s": {
                        "type": "number",
                        "minimum": 0,
                        "description": "Place in the song in seconds. The section around it is changed.",
                    },
                    "new_one": {
                        "type": "boolean",
                        "description": "Begins a new section with bar 1, beat 1 at the beat next to at_s. Everything before it stays.",
                    },
                    "remove_one": {
                        "type": "boolean",
                        "description": "Takes the new one of this section away again. Not together with anything else.",
                    },
                    "one_here": {
                        "type": "boolean",
                        "description": "The beat next to at_s becomes beat 1 of the bars of the whole section.",
                    },
                    "align": {
                        "type": "boolean",
                        "description": "Moves the grid of the section so that a beat, or its new one, lies exactly at at_s.",
                    },
                    "bpm": {
                        "type": "number",
                        "minimum": BPM.start(),
                        "maximum": BPM.end(),
                        "description": "One steady tempo for the section. Its first beat stays where it is.",
                    },
                    "tempo_times": {
                        "enum": [0.5, 2],
                        "description": "Counts half as fast or twice as fast.",
                    },
                    "beats_per_bar": {"type": "integer", "minimum": 2, "maximum": 7},
                    "cues_stay": cues_stay,
                }),
                &["song_id", "at_s"],
            ),
            false,
        ),
        tool(
            "set_beat_grid",
            "Replaces the whole beat grid of a song or a finished mix. The form is the one of \
             get_song_analysis, so take its answer and change what is wrong. The user can undo it.",
            object(
                json!({
                    "song_id": id("From list_songs"),
                    "tempo": {
                        "type": "array",
                        "minItems": 1,
                        "description": "Which beat is heard when, in rising order. The tempo in between is steady, so a tempo that rises needs a line for every beat or every bar.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "beat": {"type": "number"},
                                "time_s": {"type": "number"},
                                "bpm_after": {
                                    "type": "number",
                                    "description": "Only counts in the last line, where it is needed.",
                                },
                            },
                            "required": ["beat", "time_s"],
                        },
                    },
                    "bars": {
                        "type": "array",
                        "minItems": 1,
                        "description": "Where bars are counted anew. Without this they stay on their beats.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "from_beat": {"type": "number"},
                                "beats_per_bar": {"type": "integer", "minimum": 2, "maximum": 7},
                            },
                            "required": ["from_beat", "beats_per_bar"],
                        },
                    },
                    "cues_stay": cues_stay,
                }),
                &["song_id", "tempo"],
            ),
            false,
        ),
        tool(
            "find_audio_files",
            "Looks for audio files on the user's computer, so that import_songs can add them to the \
             library. Without a folder it looks in Music, Downloads, Desktop and Documents. The \
             system may ask the user for permission; if there is no answer in time, ask them to \
             look at the app and try again. If the answer is not complete, use more words or a \
             smaller folder.",
            object(
                json!({
                    "query": {
                        "type": "string",
                        "description": "Words that all have to be in the name of the file or of its folders.",
                    },
                    "folder": {"type": "string", "description": "Absolute path, or one like ~/Music."},
                }),
                &[],
            ),
            true,
        ),
        tool(
            "import_songs",
            "Adds audio files on this computer to the library. The files stay where they are. This \
             goes on in the background, get_progress tells when it is finished. The songs are then \
             in list_songs with the name of the file as title, and their tempo is looked for.",
            object(
                json!({
                    "files": {
                        "type": "array",
                        "minItems": 1,
                        "items": {"type": "string"},
                        "description": "Absolute paths, as from find_audio_files.",
                    },
                }),
                &["files"],
            ),
            false,
        ),
        tool(
            "get_progress",
            "What goes on in the background: imports, analyses and the rendering of a mix, and what \
             has failed since the last call. Wait some seconds between two calls.",
            object(json!({}), &[]),
            true,
        ),
        tool(
            "create_mix",
            "Makes a mix out of songs with matched beats, as a new song of the library. Songs may \
             still be being analyzed. It is rendered in the background, one mix at a time; \
             get_progress tells how far it is. Songs keep their laser cues, and their tempo unless \
             speed says otherwise. One song alone at another speed is possible as well.",
            object(
                json!({"title": {"type": "string"}, "songs": mix_songs, "keep_key": keep_key}),
                &["title", "songs"],
            ),
            false,
        ),
        tool(
            "edit_mix",
            "Adds, removes, sorts or cuts the songs of a mix, or gives it another title. songs is \
             the whole new list and replaces the old one; take the present parts from \
             get_song_analysis to keep them as they are, and leave the transition out where songs \
             meet for the first time. The mix is rendered again in the background.",
            object(
                json!({
                    "song_id": id("The mix, from list_songs"),
                    "title": {"type": "string"},
                    "songs": mix_songs,
                    "keep_key": keep_key,
                }),
                &["song_id"],
            ),
            false,
        ),
        tool(
            "modify_transition",
            "Changes how long two songs of a mix play together, and renders the mix again in the \
             background. Whole bars sound best.",
            object(
                json!({
                    "song_id": id("The mix, from list_songs"),
                    "transition": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1 is the one between the first and the second song.",
                    },
                    "overlap_beats": {"type": "number", "minimum": 0},
                }),
                &["song_id", "transition", "overlap_beats"],
            ),
            false,
        ),
        tool(
            "trigger_live_shape",
            "Shows a shape at once, for a limited time. If the lasers are not armed, only the \
             preview in the app shows it. Only the user can arm them, by hand in the app.",
            object(
                json!({
                    "shape_id": id("From list_shapes"),
                    "seconds": {"type": "number", "exclusiveMinimum": 0, "maximum": MAX_LIGHT_S},
                    "effects": effects_schema(),
                    "interface_ids": {
                        "type": "array",
                        "items": {"type": "string", "format": "uuid"},
                    },
                }),
                &["shape_id", "seconds"],
            ),
            false,
        ),
        tool(
            "blackout",
            "Turns all lasers off at once. Only the user can turn them on again.",
            object(json!({}), &[]),
            false,
        ),
    ];
    all.extend(venue::tools());
    all
}

fn path_schema() -> Value {
    let point = json!({
        "type": "object",
        "properties": {
            "x": {"type": "number", "minimum": -1, "maximum": 1},
            "y": {"type": "number", "minimum": -1, "maximum": 1},
        },
        "required": ["x", "y"],
    });
    let channel = json!({"type": "number", "minimum": 0, "maximum": 1});
    let kind = |name: &str, mut properties: Value, required: &[&str]| {
        properties["type"] = json!({"const": name});
        let required: Vec<_> = ["type"].iter().chain(required).collect();
        json!({"type": "object", "properties": properties, "required": required})
    };
    json!({
        "type": "object",
        "properties": {
            "color": {
                "type": "object",
                "properties": {"r": channel, "g": channel, "b": channel},
                "required": ["r", "g", "b"],
            },
            "geometry": {"oneOf": [
                kind("polyline", json!({"points": {"type": "array", "items": point, "minItems": 2}}), &["points"]),
                kind("polygon", json!({"points": {"type": "array", "items": point, "minItems": 3}}), &["points"]),
                kind("circle", json!({
                    "center": point,
                    "radius": {"type": "number", "exclusiveMinimum": 0, "maximum": 1},
                }), &["center", "radius"]),
                kind("beam_fan", json!({
                    "from": point,
                    "to": point,
                    "count": {"type": "integer", "minimum": 1, "maximum": Shape::MAX_BEAMS},
                }), &["from", "to", "count"]),
            ]},
        },
        "required": ["color", "geometry"],
    })
}

pub(crate) fn effects_schema() -> Value {
    let param = |description: &str| {
        json!({
            "type": "object",
            "description": description,
            "properties": {
                "base": {"type": "number"},
                "lfo": {
                    "type": "object",
                    "description": "Moves the value with the beat. Use saw for steady rotation.",
                    "properties": {
                        "wave": {"enum": ["sine", "triangle", "saw", "square"]},
                        "period_beats": {"type": "number", "exclusiveMinimum": 0},
                        "amount": {"type": "number"},
                        "phase": {"type": "number", "minimum": 0, "maximum": 1},
                    },
                    "required": ["wave", "period_beats", "amount"],
                },
            },
            "required": ["base"],
        })
    };
    json!({
        "type": "object",
        "description": "Whatever is left out has no effect.",
        "properties": {
            "rotation": param("In turns, counter-clockwise. Normally 0."),
            "zoom": param("Normally 1."),
            "offset_x": param("Normally 0."),
            "offset_y": param("Normally 0."),
            "hue_shift": param("In turns around the colour wheel. Normally 0."),
            "intensity": param("Normally 1."),
            "strobe": {
                "type": "object",
                "properties": {
                    "period_beats": {"type": "number", "exclusiveMinimum": 0},
                    "duty": {"type": "number", "minimum": 0, "maximum": 1},
                },
                "required": ["period_beats", "duty"],
            },
        },
        "additionalProperties": false,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Nothing {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfSong {
    song_id: SongId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfShape {
    shape_id: ShapeId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tag {
    tag: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewShape {
    name: String,
    #[serde(default)]
    tags: Vec<String>,
    paths: Vec<VectorPath>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCue {
    song_id: SongId,
    shape_id: ShapeId,
    start_beat: f64,
    length_beats: f64,
    #[serde(default)]
    effects: Effects,
    interface_ids: Option<Vec<InterfaceId>>,
    midi_note: Option<CueNote>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedCue {
    song_id: SongId,
    cue_id: CueId,
    shape_id: Option<ShapeId>,
    start_beat: Option<f64>,
    length_beats: Option<f64>,
    effects: Option<Effects>,
    interface_ids: Option<Vec<InterfaceId>>,
    midi_note: Option<CueNote>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewDimmer {
    song_id: SongId,
    interface_id: InterfaceId,
    points: Vec<CurvePoint>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfCue {
    song_id: SongId,
    cue_id: CueId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transition {
    song_id: SongId,
    transition: usize,
    overlap_beats: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Light {
    shape_id: ShapeId,
    seconds: f64,
    #[serde(default)]
    effects: Effects,
    interface_ids: Option<Vec<InterfaceId>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GridEdit {
    song_id: SongId,
    at_s: f64,
    #[serde(default)]
    new_one: bool,
    #[serde(default)]
    remove_one: bool,
    #[serde(default)]
    one_here: bool,
    #[serde(default)]
    align: bool,
    bpm: Option<f64>,
    tempo_times: Option<f64>,
    beats_per_bar: Option<u8>,
    #[serde(default = "yes")]
    cues_stay: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewGrid {
    song_id: SongId,
    tempo: Vec<TempoLine>,
    bars: Option<Vec<BarLine>>,
    #[serde(default = "yes")]
    cues_stay: bool,
}

/// Lines from [`song_details`] can be given back as they are.
#[derive(Deserialize)]
struct TempoLine {
    beat: f64,
    time_s: f64,
    bpm_after: Option<f64>,
}

#[derive(Deserialize)]
struct BarLine {
    from_beat: f64,
    beats_per_bar: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: Option<String>,
    folder: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMix {
    title: String,
    songs: Vec<MixSong>,
    #[serde(default = "yes")]
    keep_key: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedMix {
    song_id: SongId,
    title: Option<String>,
    songs: Option<Vec<MixSong>>,
    keep_key: Option<bool>,
}

/// Works out what a call means. The error text is for the assistant.
pub fn plan(project: &Project, tool: &str, arguments: Value) -> Result<Step, String> {
    if let Some(step) = venue::plan(project, tool, arguments.clone()) {
        return step;
    }
    Ok(match tool {
        "list_songs" => {
            let Nothing {} = read(arguments)?;
            let songs = project.songs.values().map(|s| song_line(project, s));
            Step::Answer(json!({"songs": songs.collect::<Vec<_>>()}))
        }
        "get_song_analysis" => {
            let OfSong { song_id } = read(arguments)?;
            Step::Answer(song_details(project, song(project, song_id)?))
        }
        "list_shapes" => {
            let Tag { tag } = read(arguments)?;
            let shapes = project.shapes.values();
            let shapes = shapes.filter(|s| tag.as_ref().is_none_or(|t| s.tags.contains(t)));
            let line = |s: &Shape| json!({"id": s.id, "name": s.name, "tags": s.tags});
            Step::Answer(json!({"shapes": shapes.map(line).collect::<Vec<_>>()}))
        }
        "get_shape" => {
            let OfShape { shape_id } = read(arguments)?;
            Step::Answer(json!(shape(project, shape_id)?))
        }
        "create_shape" => {
            let NewShape { name, tags, paths } = read(arguments)?;
            let shape = Shape {
                tags,
                ..Shape::new(name, paths)
            };
            let answer = json!({"shape_id": shape.id});
            Step::Edit(Command::PutShape(shape), answer)
        }
        "add_laser_cue" => {
            let new: NewCue = read(arguments)?;
            let song = song(project, new.song_id)?;
            shape(project, new.shape_id)?;
            let cue = LaserCue {
                effects: new.effects,
                targets: targets(project, new.interface_ids)?.unwrap_or_default(),
                note: new.midi_note,
                ..LaserCue::new(new.shape_id, new.start_beat, new.length_beats)
            };
            put_cue(song, cue)?
        }
        "update_laser_cue" => {
            let change: ChangedCue = read(arguments)?;
            let mut cue = cue(project, change.song_id, change.cue_id)?.clone();
            if let Some(id) = change.shape_id {
                cue.shape = shape(project, id)?.id;
            }
            cue.start_beat = change.start_beat.unwrap_or(cue.start_beat);
            cue.length_beats = change.length_beats.unwrap_or(cue.length_beats);
            cue.effects = change.effects.unwrap_or(cue.effects);
            cue.note = change.midi_note.or(cue.note);
            if let Some(targets) = targets(project, change.interface_ids)? {
                cue.targets = targets;
            }
            put_cue(song(project, change.song_id)?, cue.edited())?
        }
        "remove_laser_cue" => {
            let OfCue { song_id, cue_id } = read(arguments)?;
            let cue = cue(project, song_id, cue_id)?.id;
            let command = song(project, song_id)?.command_without_cue(cue);
            Step::Edit(command, json!({"removed": cue_id}))
        }
        "set_dimmer" => {
            let new: NewDimmer = read(arguments)?;
            let song = song(project, new.song_id)?;
            targets(project, Some(vec![new.interface_id]))?;
            if song.tempo_map.is_none() {
                return Err(NO_GRID.into());
            }
            let answer = json!({"interface_id": new.interface_id, "points": new.points});
            let song = song.with_dimmer(new.interface_id, new.points);
            Step::Edit(Command::PutSong(Box::new(song)), answer)
        }
        "edit_beat_grid" => edit_grid(project, &read(arguments)?)?,
        "set_beat_grid" => set_grid(project, read(arguments)?)?,
        "find_audio_files" => {
            let Search { query, folder } = read(arguments)?;
            let query = query.unwrap_or_default();
            Step::FindFiles { query, folder }
        }
        "import_songs" => {
            let Files { files } = read(arguments)?;
            if files.is_empty() {
                return Err("files is empty".into());
            }
            Step::Import(files)
        }
        "get_progress" => {
            let Nothing {} = read(arguments)?;
            Step::Progress
        }
        "create_mix" => {
            let NewMix {
                title,
                songs,
                keep_key,
            } = read(arguments)?;
            arrange(project, None, &title, songs, keep_key)?
        }
        "edit_mix" => {
            let ChangedMix {
                song_id,
                title,
                songs,
                keep_key,
            } = read(arguments)?;
            let old = song(project, song_id)?;
            let recipe = old.mix.as_ref().ok_or("this song is not a mix")?;
            match (title, songs) {
                (title, Some(songs)) => {
                    let title = title.unwrap_or_else(|| old.title.clone());
                    let keep_key = keep_key.unwrap_or(recipe.keep_key);
                    arrange(project, Some(song_id), &title, songs, keep_key)?
                }
                (_, None) if keep_key.is_some() => {
                    return Err("keep_key is only possible together with songs".into());
                }
                (Some(new), None) => {
                    let title = clean_title(&new)?;
                    let renamed = Song {
                        title,
                        ..old.clone()
                    };
                    let answer = json!({"song_id": song_id, "title": renamed.title});
                    Step::Edit(Command::PutSong(Box::new(renamed)), answer)
                }
                (None, None) => return Err("neither title nor songs given".into()),
            }
        }
        "modify_transition" => modify_transition(project, &read(arguments)?)?,
        "trigger_live_shape" => {
            let light: Light = read(arguments)?;
            if !(light.seconds > 0.0 && light.seconds <= MAX_LIGHT_S) {
                return Err(format!("seconds must be above 0 and at most {MAX_LIGHT_S}"));
            }
            light.effects.validate().map_err(|e| e.to_string())?;
            Step::Light {
                shape: shape(project, light.shape_id)?.id,
                effects: light.effects,
                targets: targets(project, light.interface_ids)?.unwrap_or_default(),
                seconds: light.seconds,
            }
        }
        "blackout" => {
            let Nothing {} = read(arguments)?;
            Step::Blackout
        }
        _ => return Err(format!("unknown tool {tool}")),
    })
}

pub(crate) fn read<T: DeserializeOwned>(arguments: Value) -> Result<T, String> {
    let arguments = match arguments {
        Value::Null => json!({}),
        given => given,
    };
    serde_json::from_value(arguments).map_err(|e| e.to_string())
}

fn song(project: &Project, id: SongId) -> Result<&Song, String> {
    let song = project.songs.get(&id);
    song.ok_or_else(|| "no song with this id, see list_songs".into())
}

pub(crate) fn shape(project: &Project, id: ShapeId) -> Result<&Shape, String> {
    let shape = project.shapes.get(&id);
    shape.ok_or_else(|| "no shape with this id, see list_shapes".into())
}

fn cue(project: &Project, song_id: SongId, id: CueId) -> Result<&LaserCue, String> {
    let mut cues = song(project, song_id)?.cues.iter();
    let cue = cues.find(|c| c.id == id);
    cue.ok_or_else(|| "this song has no cue with this id, see get_song_analysis".into())
}

pub(crate) fn targets(
    project: &Project,
    ids: Option<Vec<InterfaceId>>,
) -> Result<Option<Targets>, String> {
    if let Some(ids) = &ids
        && !ids.iter().all(|id| project.interfaces.contains_key(id))
    {
        return Err("no interface with this id, see list_interfaces".into());
    }
    Ok(ids.map(Targets::Only))
}

fn put_cue(song: &Song, cue: LaserCue) -> Result<Step, String> {
    if let Some(map) = &song.tempo_map {
        // The user would never see it, and could not remove it either.
        let (first, last) = (map.beat_at(0.0), map.beat_at(song.duration_s));
        let end = cue.start_beat + cue.length_beats;
        if cue.length_beats > 0.0 && (cue.start_beat >= last || end <= first) {
            return Err(format!(
                "the cue lies outside of the song, which goes from beat {first:.2} to {last:.2}"
            ));
        }
    }
    let answer = json!({"cue": cue_line(&cue)});
    let song = song.id;
    Ok(Step::Edit(Command::PutCue { song, cue }, answer))
}

fn clean_title(given: &str) -> Result<String, String> {
    match given.trim() {
        "" => Err("title is empty".into()),
        title => Ok(title.into()),
    }
}

fn contains_itself(song: &Song) -> String {
    format!("{} is this mix or contains it", song.title)
}

fn arrange(
    project: &Project,
    edits: Option<SongId>,
    given: &str,
    songs: Vec<MixSong>,
    keep_key: bool,
) -> Result<Step, String> {
    if songs.is_empty() {
        return Err("a mix needs at least one song".into());
    }
    for part in &songs {
        let song = song(project, part.song_id)?;
        if edits.is_some_and(|mix| project.plays(song.id, mix)) {
            return Err(contains_itself(song));
        }
        if !(0.0..=MixPart::MAX_VOLUME).contains(&part.volume) {
            return Err(format!(
                "volume goes from 0 to {}, 1 is as in the song",
                MixPart::MAX_VOLUME
            ));
        }
        if !MixPart::SPEEDS.contains(&part.speed) {
            let (least, most) = (MixPart::SPEEDS.start(), MixPart::SPEEDS.end());
            return Err(format!(
                "speed goes from {least} to {most}, 1 is as the song"
            ));
        }
        for layer in &part.layers {
            let above = self::song(project, layer.song_id)?;
            if edits.is_some_and(|mix| project.plays(above.id, mix)) {
                return Err(contains_itself(above));
            }
        }
    }
    Ok(Step::Arrange(Arrangement {
        song: edits.unwrap_or_else(SongId::new),
        is_new: edits.is_none(),
        title: clean_title(given)?,
        songs,
        keep_key,
    }))
}

fn modify_transition(project: &Project, change: &Transition) -> Result<Step, String> {
    let old = song(project, change.song_id)?;
    let mut mix = old.mix.clone().ok_or("this song is not a mix")?;
    let last = mix.parts.len().saturating_sub(1);
    if !(1..=last).contains(&change.transition) {
        return Err(format!("this mix has {last} transitions, counted from 1"));
    }
    mix.parts[change.transition].overlap_beats = change.overlap_beats;
    mix.validate().map_err(|e| e.to_string())?;
    let parts = mix.parts.iter().map(|p| project.songs.get(&p.song));
    let maps = parts.map(|s| s?.tempo_map.as_ref());
    let maps: Option<Vec<_>> = maps.collect();
    let maps = maps.ok_or("a song of this mix is missing or has no tempo map any more")?;
    let tempo_map = mix.tempo_map(&maps).map_err(|e| e.to_string())?;
    Ok(Step::Render {
        song: old.id,
        mix,
        tempo_map,
    })
}

fn edit_grid(project: &Project, edit: &GridEdit) -> Result<Step, String> {
    let song = song(project, edit.song_id)?;
    let map = song.tempo_map.as_ref().ok_or(NO_GRID)?;
    if !(0.0..=song.duration_s).contains(&edit.at_s) {
        return Err(format!("the song ends after {} s", song.duration_s));
    }
    let changes = edit.new_one
        || edit.one_here
        || edit.align
        || edit.bpm.is_some()
        || edit.tempo_times.is_some()
        || edit.beats_per_bar.is_some();
    let new = if edit.remove_one {
        if changes {
            return Err("remove_one goes without other changes".into());
        }
        match map.section_at(edit.at_s) {
            0 => return Err("there is no new one before this place".into()),
            section => map.without_section(section),
        }
    } else if changes {
        grid_with(map, edit)?
    } else {
        return Err("nothing to change was given".into());
    };
    let new = new.map_err(|e| e.to_string())?;
    Ok(put_grid(song, new, edit.cues_stay))
}

/// `Err` outside if the wish itself makes no sense.
fn grid_with(map: &TempoMap, edit: &GridEdit) -> Result<Result<TempoMap, ModelError>, String> {
    if edit.bpm.is_some_and(|bpm| !BPM.contains(&bpm)) {
        return Err(format!("bpm goes from {} to {}", BPM.start(), BPM.end()));
    }
    if edit.tempo_times.is_some_and(|t| t != 0.5 && t != 2.0) {
        return Err("tempo_times is 0.5 or 2".into());
    }
    check_bars(edit.beats_per_bar)?;
    let (map, section) = if edit.new_one {
        let map = map.with_new_one(edit.at_s);
        let map = map.map_err(|e| format!("{e}; for the first bars there is one_here"))?;
        let beat = map.time_at(map.beat_at(edit.at_s).round());
        let section = map.section_at(beat);
        (map, section)
    } else {
        (map.clone(), map.section_at(edit.at_s))
    };
    Ok(map.with_section(section, |old| {
        let mut new = old.clone();
        if let Some(beats) = edit.beats_per_bar {
            new = new.with_bars_of(beats)?;
        }
        if let Some(factor) = edit.tempo_times {
            new = new.with_tempo_times(factor)?;
        }
        if edit.bpm.is_some() {
            new = new.steady(edit.bpm)?;
        }
        if edit.align {
            let beat = if edit.new_one {
                new.meters()[0].beat
            } else {
                new.beat_at(edit.at_s).round()
            };
            new = new.moved(edit.at_s - new.time_at(beat))?;
        }
        if edit.one_here && !edit.new_one {
            new = new.with_one_at(edit.at_s)?;
        }
        Ok(new)
    }))
}

fn check_bars(beats: Option<u8>) -> Result<(), String> {
    if beats.is_some_and(|beats| !BEATS_PER_BAR.contains(&beats)) {
        return Err("beats_per_bar goes from 2 to 7".into());
    }
    Ok(())
}

fn set_grid(project: &Project, grid: NewGrid) -> Result<Step, String> {
    let song = song(project, grid.song_id)?;
    let last = grid.tempo.last().ok_or("tempo is empty")?;
    let bpm = last.bpm_after.ok_or("the last line needs bpm_after")?;
    let markers = grid.tempo.iter().map(|line| WarpMarker {
        beat: line.beat,
        time_s: line.time_s,
    });
    let meters = match (&grid.bars, &song.tempo_map) {
        (Some(bars), _) => {
            let meter = |line: &BarLine| {
                let beats = line.beats_per_bar as u8;
                if f64::from(beats) != line.beats_per_bar {
                    return Err("beats_per_bar has to be a whole number".into());
                }
                check_bars(Some(beats))?;
                Ok(MeterChange {
                    beat: line.from_beat,
                    numerator: beats,
                    denominator: 4,
                })
            };
            bars.iter().map(meter).collect::<Result<_, String>>()?
        }
        (None, Some(map)) => map.meters().to_vec(),
        (None, None) => return Err("this song has no bars yet, bars is needed".into()),
    };
    let map = TempoMap::new(markers.collect(), bpm, meters).map_err(|e| e.to_string())?;
    let bpms = map.markers().iter().map(|m| map.bpm_at(m.time_s));
    if let Some(wrong) = bpms.into_iter().find(|bpm| !BPM.contains(bpm)) {
        let (least, most) = (BPM.start(), BPM.end());
        return Err(format!(
            "between two lines the tempo is {wrong:.1} bpm, possible are {least} to {most}"
        ));
    }
    Ok(put_grid(song, map, grid.cues_stay))
}

fn put_grid(song: &Song, map: TempoMap, cues_stay: bool) -> Step {
    let answer = json!({"song_id": song.id, "bars": bar_lines(&map)});
    let song = song.with_grid(map, cues_stay);
    Step::Edit(Command::PutSong(Box::new(song)), answer)
}

const NO_GRID: &str = "this song has no tempo map yet";

/// Where bars are counted anew, and the tempo there.
fn bar_lines(map: &TempoMap) -> Value {
    let line = |m: &MeterChange| {
        let time_s = map.time_at(m.beat);
        json!({
            "from_beat": m.beat,
            "time_s": time_s,
            "bpm": map.bpm_at(time_s + 1e-6),
            "beats_per_bar": m.beats_per_bar(),
            "signature": format!("{}/{}", m.numerator, m.denominator),
        })
    };
    map.meters().iter().map(line).collect()
}

fn song_line(project: &Project, song: &Song) -> Value {
    json!({
        "id": song.id,
        "title": song.title,
        "artist": song.artist,
        "duration_s": song.duration_s,
        "bpm_at_start": song.tempo_map.as_ref().map(|m| m.bpm_at(0.0)),
        "cues": song.cues.len(),
        "is_mix": song.mix.is_some(),
        "listed_under": project.shelf_of(song),
        "analysis": song.analysis,
    })
}

fn cue_line(cue: &LaserCue) -> Value {
    json!({
        "id": cue.id,
        "shape_id": cue.shape,
        "start_beat": cue.start_beat,
        "length_beats": cue.length_beats,
        "effects": cue.effects,
        "interface_ids": match &cue.targets {
            Targets::All => json!("all"),
            Targets::Only(ids) => json!(ids),
        },
        "midi_note": cue.note,
        "taken_from_song": cue.origin.map(|o| o.song),
    })
}

fn song_details(project: &Project, song: &Song) -> Value {
    let mut answer = song_line(project, song);
    if let Some(map) = &song.tempo_map {
        // The tempo between two markers is constant.
        let markers = map.markers().iter();
        let tempo = markers.map(
            |m| json!({"beat": m.beat, "time_s": m.time_s, "bpm_after": map.bpm_at(m.time_s)}),
        );
        answer["bars"] = bar_lines(map);
        answer["tempo"] = tempo.collect();
        answer["last_beat"] = json!(map.beat_at(song.duration_s));
    }
    answer["cues"] = song.cues.iter().map(cue_line).collect();
    let dimmers = song.dimmers.iter().filter(|c| !c.points.is_empty());
    let dimmer = dimmers.map(|c| json!({"interface_id": c.interface, "points": c.points}));
    answer["dimmers"] = dimmer.collect();
    if let Some(mix) = &song.mix {
        // In the form that edit_mix takes, apart from the title.
        let layer = |l: &MixLayer| {
            json!({
                "song_id": l.song,
                "at_beat": l.at_beat,
                "from_beat": l.from_beat,
                "length_beats": l.length_beats,
                "volume": l.volume,
                "stems": l.stems,
                "fade_beats": l.fade_beats,
                "pace": l.pace,
            })
        };
        let part = |p: &MixPart| {
            json!({
                "song_id": p.song,
                "title": project.songs.get(&p.song).map(|s| &s.title),
                "from_beat": p.from_beat,
                "to_beat": p.from_beat + p.length_beats,
                "overlap_beats": p.overlap_beats,
                "volume": p.volume,
                "speed": p.speed,
                "by_stems": p.by_stems,
                "stems": p.stems,
                "layers": p.layers.iter().map(layer).collect::<Vec<_>>(),
            })
        };
        answer["keep_key"] = json!(mix.keep_key);
        answer["parts"] = mix.parts.iter().map(part).collect();
    }
    answer
}

#[cfg(test)]
pub(crate) mod tests {
    use core_model::{Geometry, History, InterfaceConfig, Point};

    use super::*;

    pub(crate) fn project() -> History {
        let mut history = History::default();
        let shape = Shape::new(
            "Kreis",
            vec![VectorPath {
                color: core_model::Color::WHITE,
                geometry: Geometry::Circle {
                    center: Point::default(),
                    radius: 0.5,
                },
            }],
        );
        let mut songs = [Song::new("A", "a.wav", 60.0), Song::new("B", "b.wav", 60.0)];
        for song in &mut songs {
            song.tempo_map = Some(TempoMap::constant(120.0, 0.0).unwrap());
        }
        let mut mixed = Song::new("M", "m.wav", 100.0);
        mixed.mix = Some(Mix::of_whole_songs(&[&songs[0], &songs[1]], 4).unwrap());
        let mut commands = vec![
            Command::PutShape(shape),
            Command::PutInterface(InterfaceConfig::new("Links")),
            Command::PutSong(Box::new(mixed)),
        ];
        commands.extend(songs.map(|s| Command::PutSong(Box::new(s))));
        history.execute(Command::Batch(commands)).unwrap();
        history
    }

    fn song_id(history: &History, title: &str) -> SongId {
        let mut songs = history.project().songs.values();
        songs.find(|s| s.title == title).unwrap().id
    }

    pub(crate) fn call(
        history: &mut History,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        match plan(history.project(), tool, arguments)? {
            Step::Answer(answer) => Ok(answer),
            Step::Edit(command, answer) => {
                history.execute(command).map_err(|e| e.to_string())?;
                Ok(answer)
            }
            step => Err(format!("{step:?}")),
        }
    }

    #[test]
    fn a_show_can_be_built_and_changed() {
        let mut h = project();
        let song = song_id(&h, "A");
        let path =
            |geometry: Value| json!({"color": {"r": 1, "g": 0, "b": 0}, "geometry": geometry});
        let star = call(
            &mut h,
            "create_shape",
            json!({"name": "Strich", "tags": ["neu"], "paths": [path(
                json!({"type": "polyline", "points": [{"x": -1, "y": 0}, {"x": 1, "y": 0}]})
            )]}),
        );
        let shape = star.unwrap()["shape_id"].clone();
        let found = call(&mut h, "list_shapes", json!({"tag": "neu"})).unwrap();
        assert_eq!(found["shapes"].as_array().unwrap().len(), 1);
        assert_eq!(found["shapes"][0]["id"], shape);

        let added = call(
            &mut h,
            "add_laser_cue",
            json!({"song_id": song, "shape_id": shape, "start_beat": 8, "length_beats": 4,
                   "effects": {"rotation": {"base": 0, "lfo":
                       {"wave": "saw", "period_beats": 4, "amount": 1}}}}),
        );
        let cue = added.unwrap()["cue"]["id"].clone();
        let changed = json!({"song_id": song, "cue_id": cue, "start_beat": 16});
        call(&mut h, "update_laser_cue", changed).unwrap();
        let details = call(&mut h, "get_song_analysis", json!({"song_id": song})).unwrap();
        assert_eq!(details["cues"][0]["start_beat"], 16.0);
        assert_eq!(details["cues"][0]["length_beats"], 4.0);
        assert_eq!(
            details["cues"][0]["effects"]["rotation"]["lfo"]["wave"],
            "saw"
        );
        assert_eq!(details["bars"][0]["beats_per_bar"], 4.0);
        assert_eq!(details["tempo"][0]["bpm_after"], 120.0);

        let removed = json!({"song_id": song, "cue_id": cue});
        call(&mut h, "remove_laser_cue", removed.clone()).unwrap();
        assert!(call(&mut h, "remove_laser_cue", removed).is_err());
        assert!(h.undo(), "undo works for the assistant's edits, too");
        assert_eq!(h.project().songs[&song].cues.len(), 1);
    }

    #[test]
    fn dimmer_is_set_and_read() {
        let mut h = project();
        let song = song_id(&h, "A");
        let laser = *h.project().interfaces.keys().next().unwrap();
        let mut set = |points: Value| {
            let new = json!({"song_id": song, "interface_id": laser, "points": points});
            call(&mut h, "set_dimmer", new)?;
            call(&mut h, "get_song_analysis", json!({"song_id": song}))
        };
        let points = json!([{"beat": 8.0, "value": 1.0}, {"beat": 16.0, "value": 0.25}]);
        let details = set(points.clone()).unwrap();
        assert_eq!(details["dimmers"][0]["interface_id"], json!(laser));
        assert_eq!(details["dimmers"][0]["points"], points);
        assert!(set(json!([{"beat": 8, "value": 40}])).is_err());
        assert_eq!(set(json!([])).unwrap()["dimmers"], json!([]));
        let unknown = json!({"song_id": song, "interface_id": InterfaceId::new(), "points": []});
        assert!(
            call(&mut h, "set_dimmer", unknown)
                .unwrap_err()
                .contains("no interface")
        );
    }

    #[test]
    fn nonsense_is_turned_down_with_a_reason() {
        let mut h = project();
        let (song, mix) = (song_id(&h, "A"), song_id(&h, "M"));
        let shape = *h.project().shapes.keys().next().unwrap();
        let unknown = SongId::new();
        for (tool, arguments, reason) in [
            ("arm", json!({}), "unknown tool"),
            ("get_song_analysis", json!({"song_id": unknown}), "no song"),
            ("get_song_analysis", json!({"song_id": "x"}), "UUID"),
            ("get_song_analysis", json!({}), "song_id"),
            ("list_songs", json!({"tag": 1}), "unknown field"),
            (
                "create_shape",
                json!({"name": "x", "paths": []}),
                "no paths",
            ),
            (
                "create_shape",
                json!({"name": "x", "paths": [{"color": {"r": 1, "g": 1, "b": 1}, "geometry":
                    {"type": "circle", "center": {"x": 0, "y": 0}, "radius": 5}}]}),
                "radius",
            ),
            (
                "add_laser_cue",
                json!({"song_id": song, "shape_id": shape, "start_beat": 0, "length_beats": -1}),
                "length",
            ),
            (
                "add_laser_cue",
                json!({"song_id": song, "shape_id": shape, "start_beat": 0, "length_beats": 1,
                       "interface_ids": [unknown]}),
                "no interface",
            ),
            (
                "trigger_live_shape",
                json!({"shape_id": shape, "seconds": 1000}),
                "seconds",
            ),
            (
                "modify_transition",
                json!({"song_id": song, "transition": 1, "overlap_beats": 4}),
                "not a mix",
            ),
            (
                "edit_mix",
                json!({"song_id": song, "title": "x"}),
                "not a mix",
            ),
            ("edit_mix", json!({"song_id": mix}), "neither"),
            (
                "create_mix",
                json!({"title": "x", "songs": []}),
                "at least one",
            ),
            (
                "create_mix",
                json!({"title": " ", "songs": [{"song_id": song}]}),
                "title",
            ),
            (
                "edit_mix",
                json!({"song_id": mix, "songs": [{"song_id": song}, {"song_id": mix}]}),
                "contains it",
            ),
            (
                "edit_mix",
                json!({"song_id": mix, "songs": [{"song_id": song, "layers": [
                    {"song_id": mix, "at_beat": 0, "from_beat": 0, "length_beats": 4}]}]}),
                "contains it",
            ),
            (
                "create_mix",
                json!({"title": "x", "songs": [{"song_id": unknown}]}),
                "no song",
            ),
            (
                "create_mix",
                json!({"title": "x", "songs": [{"song_id": song, "volume": 3}]}),
                "volume",
            ),
            ("import_songs", json!({"files": []}), "empty"),
        ] {
            let error = call(&mut h, tool, arguments.clone()).unwrap_err();
            assert!(error.contains(reason), "{tool} {arguments}: {error}");
        }
    }

    #[test]
    fn transition_of_a_mix_is_changed() {
        let h = project();
        let song = song_id(&h, "M");
        let step = |transition, beats| {
            let arguments =
                json!({"song_id": song, "transition": transition, "overlap_beats": beats});
            plan(h.project(), "modify_transition", arguments)
        };
        let Ok(Step::Render { mix, .. }) = step(1, 8.0) else {
            panic!("no mix");
        };
        assert_eq!(mix.parts[1].overlap_beats, 8.0);
        assert!(step(0, 8.0).is_err());
        assert!(step(2, 8.0).is_err());
        assert!(step(1, 1e6).is_err(), "longer than the songs");
    }

    #[test]
    fn beat_grid_is_corrected_in_sections() {
        let mut h = project();
        let song = song_id(&h, "A");
        let shape = h.project().shapes.keys().next().copied().unwrap();
        let cue = json!({"song_id": song, "shape_id": shape, "start_beat": 100, "length_beats": 4});
        call(&mut h, "add_laser_cue", cue).unwrap();
        let grid = |h: &History| h.project().songs[&song].tempo_map.clone().unwrap();
        let edit = |h: &mut History, arguments: Value| {
            let mut arguments = arguments;
            arguments["song_id"] = json!(song);
            call(h, "edit_beat_grid", arguments)
        };
        // The one of the song, and another tempo from its first beat on.
        let one = json!({"at_s": 1.223, "one_here": true, "align": true});
        edit(&mut h, one).unwrap();
        let bar = grid(&h).bar_at(grid(&h).beat_at(1.223) + 1e-6).unwrap();
        assert!(bar.beat_in_bar < 1e-3);
        assert!((grid(&h).bpm_at(2.0) - 120.0).abs() < 1e-6);
        let before = grid(&h);

        // From 30.1 s on everything is new, before that nothing is.
        let new = json!({"at_s": 30.1, "new_one": true, "align": true, "bpm": 180});
        let answer = edit(&mut h, new).unwrap();
        assert!((answer["bars"][1]["time_s"].as_f64().unwrap() - 30.1).abs() < 1e-6);
        let map = grid(&h);
        assert!((map.bpm_at(31.0) - 180.0).abs() < 1e-6);
        assert!((map.time_at(map.meters()[1].beat) - 30.1).abs() < 1e-6);
        for time_s in [1.3, 10.0, 28.0] {
            assert!((map.beat_at(time_s) - before.beat_at(time_s)).abs() < 1e-6);
        }
        // The cue is still heard at the same time.
        let cue = &h.project().songs[&song].cues[0];
        assert!((map.time_at(cue.start_beat) - 50.0).abs() < 1e-6);
        edit(
            &mut h,
            json!({"at_s": 40, "tempo_times": 0.5, "beats_per_bar": 3}),
        )
        .unwrap();
        assert!((grid(&h).bpm_at(40.0) - 90.0).abs() < 1e-6);
        assert_eq!(grid(&h).meters()[1].numerator, 3);
        edit(&mut h, json!({"at_s": 40, "remove_one": true})).unwrap();
        assert_eq!(grid(&h).meters().len(), 1);

        for wrong in [
            json!({"at_s": 10}),
            json!({"at_s": 10, "remove_one": true}),
            json!({"at_s": 10, "remove_one": true, "bpm": 100}),
            json!({"at_s": 0.1, "new_one": true}),
            json!({"at_s": 100, "bpm": 100}),
            json!({"at_s": 10, "bpm": 1000}),
            json!({"at_s": 10, "tempo_times": 3}),
            json!({"at_s": 10, "beats_per_bar": 9}),
        ] {
            assert!(edit(&mut h, wrong.clone()).is_err(), "{wrong}");
        }
    }

    #[test]
    fn whole_beat_grid_is_given_back_changed() {
        let mut h = project();
        let song = song_id(&h, "A");
        let own = call(&mut h, "get_song_analysis", json!({"song_id": song})).unwrap();
        let before = h.project().songs[&song].tempo_map.clone();
        let same = json!({"song_id": song, "tempo": own["tempo"], "bars": own["bars"]});
        call(&mut h, "set_beat_grid", same).unwrap();
        assert_eq!(h.project().songs[&song].tempo_map, before);

        // The tempo rises from 123 to 180 over 32 beats.
        let mut time_s = 20.0;
        let mut tempo = vec![json!({"beat": 0, "time_s": time_s - 41.0 * 60.0 / 123.0})];
        for beat in 0..=32 {
            let bpm = 123.0 + 57.0 * f64::from(beat) / 32.0;
            tempo.push(json!({"beat": 41 + beat, "time_s": time_s, "bpm_after": bpm}));
            time_s += 60.0 / bpm;
        }
        let bars =
            json!([{"from_beat": 0, "beats_per_bar": 4}, {"from_beat": 41, "beats_per_bar": 4}]);
        let new = json!({"song_id": song, "tempo": tempo, "bars": bars});
        call(&mut h, "set_beat_grid", new).unwrap();
        let map = h.project().songs[&song].tempo_map.clone().unwrap();
        assert!((map.bpm_at(10.0) - 123.0).abs() < 1e-6);
        assert!((map.bpm_at(50.0) - 180.0).abs() < 1e-6);
        assert!((map.beat_at(20.0) - 41.0).abs() < 1e-6);
        assert_eq!(map.meters()[1].beat, 41.0);

        let wrong = [
            json!([]),
            json!([{"beat": 0, "time_s": 0}]),
            json!([{"beat": 0, "time_s": 0}, {"beat": 1, "time_s": 0, "bpm_after": 120}]),
            json!([{"beat": 0, "time_s": 0}, {"beat": 1, "time_s": 60, "bpm_after": 120}]),
        ];
        for tempo in wrong {
            let new = json!({"song_id": song, "tempo": tempo});
            assert!(call(&mut h, "set_beat_grid", new).is_err());
        }
        let bars = json!([{"from_beat": 0, "beats_per_bar": 300}]);
        let new = json!({"song_id": song, "tempo": own["tempo"], "bars": bars});
        assert!(call(&mut h, "set_beat_grid", new).is_err());
    }

    #[test]
    fn mixes_are_arranged_and_renamed() {
        let mut h = project();
        let (a, b, m) = (song_id(&h, "A"), song_id(&h, "B"), song_id(&h, "M"));
        let new = json!({"title": " Neu ", "songs": [{"song_id": b}, {"song_id": a}]});
        let Ok(Step::Arrange(new)) = plan(h.project(), "create_mix", new) else {
            panic!("no mix");
        };
        assert!(new.is_new && !h.project().songs.contains_key(&new.song));
        assert_eq!(new.title, "Neu");
        assert_eq!((new.songs[0].song_id, new.songs[1].song_id), (b, a));
        assert_eq!(new.songs[1].overlap_beats, None);
        assert!(new.keep_key && new.songs[1].speed == 1.0);

        // The parts can be given back as they were read, with what lies over them.
        let mut mix = h.project().songs[&m].clone();
        let recipe = mix.mix.as_mut().unwrap();
        recipe.parts[0].stems = vec![core_model::Stem::Drums].into();
        recipe.parts[0].layers = vec![MixLayer {
            song: b,
            at_beat: 8.0,
            from_beat: 16.0,
            length_beats: 4.0,
            pace: 0.5,
            volume: 0.7,
            stems: vec![core_model::Stem::Other].into(),
            fade_beats: 1.0,
        }];
        h.execute(Command::PutSong(Box::new(mix))).unwrap();
        let details = call(&mut h, "get_song_analysis", json!({"song_id": m})).unwrap();
        let mut parts = details["parts"].clone();
        for part in parts.as_array_mut().unwrap() {
            assert!(part.as_object_mut().unwrap().remove("title").is_some());
        }
        let edit = json!({"song_id": m, "songs": parts});
        let Ok(Step::Arrange(edit)) = plan(h.project(), "edit_mix", edit) else {
            panic!("no mix");
        };
        assert!(!edit.is_new && edit.song == m && edit.title == "M");
        assert_eq!(edit.songs[1].overlap_beats, Some(16.0));
        assert!(edit.songs[0].stems.iter().eq([core_model::Stem::Drums]));
        let layer = &edit.songs[0].layers[0];
        assert_eq!((layer.song_id, layer.at_beat, layer.pace), (b, 8.0, 0.5));
        assert!(layer.stems.iter().eq([core_model::Stem::Other]));
        let within = json!([{"song_id": m, "at_beat": 0, "from_beat": 0, "length_beats": 4}]);
        // Another mix may play this one, also over a song.
        let new =
            json!({"title": "X", "songs": [{"song_id": m}, {"song_id": a, "layers": within}]});
        assert!(plan(h.project(), "create_mix", new).is_ok());

        // Another tempo, once with the key and once like a record.
        let slower = json!([{"song_id": a, "speed": 0.8}]);
        let edit = json!({"song_id": m, "songs": slower, "keep_key": false});
        let Ok(Step::Arrange(edit)) = plan(h.project(), "edit_mix", edit) else {
            panic!("no mix");
        };
        assert!(!edit.keep_key && edit.songs[0].speed == 0.8);
        let wrong = json!({"title": "X", "songs": [{"song_id": a, "speed": 5}]});
        assert!(plan(h.project(), "create_mix", wrong).is_err());
        let wrong = json!({"song_id": m, "keep_key": false});
        assert!(plan(h.project(), "edit_mix", wrong).is_err());

        let renamed = json!({"song_id": m, "title": "Abend"});
        call(&mut h, "edit_mix", renamed).unwrap();
        assert!(h.project().songs[&m].mix.is_some());
        assert_eq!(h.project().songs[&m].title, "Abend");
    }

    #[test]
    fn schemas_name_every_argument() {
        for tool in tools() {
            assert_eq!(tool.schema["type"], "object", "{}", tool.name);
            for name in tool.schema["required"].as_array().unwrap() {
                let known = tool.schema["properties"].get(name.as_str().unwrap());
                assert!(known.is_some(), "{} {name}", tool.name);
            }
        }
    }
}
