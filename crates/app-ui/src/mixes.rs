//! Window for playing several songs into each other.

use analysis_offline::Transition;
use audio_engine::{DeckState, PlayerStatus, StemPlay};
use core_model::{
    Command, Mix, MixLayer, MixPart, ModelError, Shelf, ShowAction, Song, SongId, Stem, StemSet,
    TempoMap,
};
use eframe::egui::{
    self, Button, ComboBox, DragValue, ProgressBar, Rect, RichText, ScrollArea, Sense, TextEdit,
    Ui, UiBuilder, Vec2,
};

use crate::mix_cuts::{Copied, Cut, Piece, Places, percent, remove, tracks};
use crate::mix_lanes::{LANE, Lane, Plan, RULER, Tracks, Window, fits, lane_rect};
use crate::player::{clock, shelf_name};
use crate::ui::App;

/// In bars.
pub(crate) const DEFAULT_OVERLAP: f64 = 8.0;
const AUTO_HINT: &str = "Sucht nach Aufbau und Tonart der Songs, wo der neue Song einsetzt und der \
                         alte aufhört. Danach lässt sich alles von Hand ändern.";
/// Width of the settings beside a track.
const HEAD: f32 = 304.0;

pub struct MixWindow {
    open: bool,
    title: String,
    pub(crate) rows: Vec<Row>,
    /// Earlier states, the latest one last.
    undo: Vec<Vec<Row>>,
    pub(crate) selected: Option<Piece>,
    pub(crate) copied: Option<Copied>,
    /// What a button or key asks for.
    pub(crate) wanted: Option<Cut>,
    pub(crate) held: Option<Held>,
    pub(crate) window: Window,
    pub(crate) snap: Snap,
    /// [`Mix::keep_key`]
    pub(crate) keep_key: bool,
    /// All transitions are to be chosen anew.
    join_all: bool,
    /// Where the playback is or will begin, in seconds.
    pub(crate) cursor_s: f64,
    /// The mouse has chosen another position.
    pub(crate) jump: Option<f64>,
    /// What the player calls this mix.
    preview: SongId,
    /// The state that the player has loaded.
    heard: Option<(Mix, Vec<StemPlay>)>,
    /// Where the tracks were drawn.
    pub(crate) area: Rect,
    /// The mix being changed, otherwise a new one is made.
    edits: Option<SongId>,
}

impl Default for MixWindow {
    fn default() -> Self {
        Self {
            open: false,
            title: String::new(),
            rows: Vec::new(),
            undo: Vec::new(),
            selected: None,
            copied: None,
            wanted: None,
            held: None,
            window: Window::default(),
            snap: Snap::default(),
            keep_key: true,
            join_all: false,
            cursor_s: 0.0,
            jump: None,
            preview: SongId::new(),
            heard: None,
            area: Rect::ZERO,
            edits: None,
        }
    }
}

/// What part of a song is played. Beats count from its first bar line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub song: SongId,
    pub from: f64,
    pub to: f64,
    /// Beats together with the song before.
    pub overlap: f64,
    /// In percent.
    pub volume: i64,
    /// `1.0` = as fast as the song.
    pub speed: f64,
    /// The stems change over one after the other.
    pub by_stems: bool,
    /// What is heard of the song.
    pub stems: StemSet,
    /// What lies over it, in beats of the songs.
    pub layers: Vec<MixLayer>,
}

/// Where songs can be placed and cut.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) enum Snap {
    Off,
    #[default]
    Beat,
    Bar,
}

impl Snap {
    /// The nearest place, where `bars` are the bar lines of the song or the mix.
    pub(crate) fn nearest(self, beat: f64, bars: Bars) -> f64 {
        match self {
            Self::Off => beat,
            Self::Beat => beat.round(),
            Self::Bar => {
                let (before, after) = (bars.last(beat), bars.next(beat));
                if beat - before < after - beat {
                    before
                } else {
                    after
                }
            }
        }
    }

    /// The nearest place between `least` and `most`, if there is one.
    pub(crate) fn within(self, beat: f64, bars: Bars, least: f64, most: f64) -> Option<f64> {
        const LITTLE: f64 = 1e-6;
        let (first, last) = match self {
            Self::Off => (least, most),
            Self::Beat => ((least - LITTLE).ceil(), (most + LITTLE).floor()),
            Self::Bar => (bars.next(least), bars.last(most)),
        };
        let place = self.nearest(beat, bars).min(last).max(first);
        (place >= least - LITTLE && place <= most + LITTLE).then_some(place)
    }
}

/// The bar lines of a grid, for places that count in beats from `zero`.
#[derive(Clone, Copy)]
pub(crate) struct Bars<'a> {
    map: &'a TempoMap,
    zero: f64,
}

impl<'a> Bars<'a> {
    /// For places that count from the first bar line of a song, as in [`Row`].
    fn of_song(map: &'a TempoMap) -> Self {
        let zero = map.meters()[0].beat;
        Self { map, zero }
    }

    pub(crate) fn of_mix(map: &'a TempoMap) -> Self {
        Self { map, zero: 0.0 }
    }

    fn next(self, place: f64) -> f64 {
        self.map.next_bar_line(place + self.zero) - self.zero
    }

    fn last(self, place: f64) -> f64 {
        self.map.last_bar_line(place + self.zero) - self.zero
    }

    /// Beats in the bar around a place, unless a new "one" cuts it short.
    fn length_at(self, place: f64) -> f64 {
        self.map.meter_at(place + self.zero).beats_per_bar()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Part {
    Start,
    Middle,
    End,
}

/// A track that the mouse has taken hold of.
pub(crate) struct Held {
    pub piece: Piece,
    pub part: Part,
    pub from_x: f32,
    /// Beat of the mix under the mouse at the beginning.
    pub from_beat: f64,
    pub map: TempoMap,
    /// The mix as it would be without this song and those after it. Its bar lines
    /// stay where they are while the song moves.
    pub map_before: TempoMap,
    /// Beat of the mix on which the first bar line lies that is played of the song.
    pub origin: f64,
    /// Grid and length of the song, only of a layer.
    pub song: Option<(TempoMap, f64)>,
    pub places: Places,
    pub before: Vec<Row>,
}

/// The rows after pulling at one of them by some beats. What does not fit is
/// pulled only as far as possible. All later songs move along.
pub(crate) fn moved(held: &Held, beats: f64, snap: Snap, maps: &[(&TempoMap, f64)]) -> Vec<Row> {
    let mut rows = held.before.clone();
    let i = held.piece.row;
    let Row {
        from, to, overlap, ..
    } = rows[i];
    let (map, duration_s) = maps[i];
    let before = i.checked_sub(1).map(|i| &rows[i]);
    // What is left of the neighbours and of the song itself for this transition.
    let free = before.map_or(0.0, |r| r.to - r.from - r.overlap);
    let before = before.is_some();
    let next = rows.get(i + 1).map_or(0.0, |r| r.overlap);
    let row = &mut rows[i];
    match held.part {
        Part::Start => {
            // The rest of the song stays where it is.
            let (least, most) = match before {
                true => ((from + overlap - free).max(0.0), from + overlap),
                false => (0.0, to - next),
            };
            let most = most.min(to - 1.0);
            if let Some(new) = snap.within(from + beats, Bars::of_song(map), least, most) {
                row.from = new;
                if before {
                    row.overlap = (overlap - (new - from)).max(0.0);
                }
            }
        }
        Part::Middle if before => {
            // On the lines of the mix, so that the beats of both songs meet.
            let at = held.origin;
            let least = at + overlap - free.min(to - from - next);
            let bars = Bars::of_mix(&held.map_before);
            if let Some(new) = snap.within(at + beats, bars, least, at + overlap) {
                row.overlap = (overlap - (new - at)).max(0.0);
            }
        }
        Part::Middle => {}
        Part::End => {
            let least = from + (overlap + next).max(1.0);
            let most = song_end(duration_s, map).max(to);
            if let Some(new) = snap.within(to + beats, Bars::of_song(map), least, most) {
                row.to = new;
            }
        }
    }
    rows
}

pub(crate) fn bar(map: &TempoMap) -> f64 {
    map.meters()[0].beats_per_bar()
}

/// Beats in the whole bars of a song, after its pick-up.
fn whole_bars(duration_s: f64, map: &TempoMap) -> f64 {
    let bars = Bars::of_song(map);
    let beats = map.beat_at(duration_s) - bars.zero;
    // The last bar may lack a little.
    let end = bars.last(beats + 0.05 * bars.length_at(beats));
    end.max(bar(map))
}

/// Last beat at which a song can be cut.
pub(crate) fn song_end(duration_s: f64, map: &TempoMap) -> f64 {
    let beats = map.beat_at(duration_s) - map.meters()[0].beat;
    beats.max(whole_bars(duration_s, map))
}

/// Bar and beat, both counted from 1: "3" is where bar 3 begins, "3.2" its second
/// beat and "3.2.50" half a beat later.
fn place_text(place: f64, bars: Bars) -> String {
    let hundredths = (place * 100.0).round();
    let (whole, rest) = ((hundredths / 100.0).floor(), hundredths % 100.0);
    let at = bars.map.bar_at(bars.zero + whole + 1e-6);
    let (number, beat) = at.map_or((1, 1.0), |at| (at.bar + 1, at.beat_in_bar.floor() + 1.0));
    match (beat, rest) {
        (_, 1.0..) => format!("{number}.{beat}.{rest:02}"),
        (1.0, _) => format!("{number}"),
        _ => format!("{number}.{beat}"),
    }
}

fn place_from(text: &str, bars: Bars) -> Option<f64> {
    let mut parts = text.trim().split('.').map(|p| p.trim().parse::<u32>().ok());
    let number = parts.next()??.checked_sub(1)?;
    let beat = match parts.next() {
        Some(beat) => f64::from(beat?.checked_sub(1)?),
        None => 0.0,
    };
    let rest = match parts.next() {
        Some(rest) => f64::from(rest?) / 100.0,
        None => 0.0,
    };
    let line = |bar| bars.map.bar_line(bar) - bars.zero;
    let place = line(number) + beat;
    (place < line(number.checked_add(1)?) && rest < 1.0).then_some(place + rest)
}

/// A field for a place in a song.
fn place_field<'a>(value: &'a mut f64, bars: Bars<'a>) -> DragValue<'a> {
    DragValue::new(value)
        .speed(0.1)
        .custom_formatter(move |beat, _| place_text(beat, bars))
        .custom_parser(move |text| place_from(text, bars))
}

impl Row {
    pub(crate) fn whole(song: &Song, map: &TempoMap) -> Self {
        Self {
            song: song.id,
            from: 0.0,
            to: whole_bars(song.duration_s, map),
            overlap: DEFAULT_OVERLAP * bar(map),
            volume: 100,
            speed: 1.0,
            by_stems: false,
            stems: StemSet::ALL,
            layers: Vec::new(),
        }
    }

    fn from_part(part: &MixPart, map: &TempoMap) -> Self {
        let origin = map.meters()[0].beat;
        // The grid of the song may have been moved a little since then.
        let place = |beat: f64| {
            let near = beat.round();
            if (beat - near).abs() < 0.01 {
                near
            } else {
                beat
            }
        };
        Self {
            song: part.song,
            // The pick-up of the first song belongs to its first bar.
            from: place(part.from_beat - origin).max(0.0),
            to: place(part.from_beat + part.length_beats - origin),
            overlap: place(part.overlap_beats),
            volume: (part.volume * 100.0).round() as i64,
            speed: part.speed,
            by_stems: part.by_stems,
            stems: part.stems,
            layers: part.layers.clone(),
        }
    }

    pub(crate) fn part(&self, map: &TempoMap, is_first: bool) -> MixPart {
        let origin = map.meters()[0].beat;
        let from_beat = if is_first && self.from == 0.0 {
            map.beat_at(0.0).min(origin)
        } else {
            origin + self.from
        };
        MixPart {
            song: self.song,
            from_beat,
            length_beats: origin + self.to - from_beat,
            overlap_beats: if is_first { 0.0 } else { self.overlap },
            volume: self.volume as f32 / 100.0,
            speed: self.speed,
            by_stems: self.by_stems && !is_first,
            stems: self.stems,
            layers: self.layers.clone(),
        }
    }
}

enum Edit {
    /// Finds a good transition from the song before.
    Join(usize),
    Up(usize),
    /// All songs get this tempo.
    SameTempo(f64),
    Remove(Piece),
    /// The stems of a song are missing.
    Separate(SongId),
}

impl MixWindow {
    /// Keeps a state for undoing.
    pub(crate) fn remember(&mut self, before: Vec<Row>) {
        if before != self.rows {
            self.undo.push(before);
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// `false` if there is nothing to undo here.
    pub(crate) fn undo(&mut self) -> bool {
        let before = if self.open { self.undo.pop() } else { None };
        let Some(rows) = before else { return false };
        self.held = None;
        self.selected = None;
        self.rows = rows;
        true
    }
}

/// After a change of order a transition may be longer than its songs.
pub(crate) fn shorten_transitions(rows: &mut [Row]) {
    let length = |row: &Row| row.to - row.from;
    for i in 1..rows.len() {
        let most = half(length(&rows[i - 1]).min(length(&rows[i])));
        rows[i].overlap = rows[i].overlap.min(most);
    }
}

/// Chooses the transitions into some of the songs by how the songs are built. What
/// does not fit to the cuts made by hand stays as it is.
pub(crate) fn join(rows: &mut Vec<Row>, songs: impl Iterator<Item = usize>, lanes: &[Lane]) {
    let maps: Vec<_> = lanes.iter().map(|l| (l.map, l.duration_s)).collect();
    for i in songs {
        let structure = |lane: &Lane| {
            let end = lane.map.meters()[0].beat + whole_bars(lane.duration_s, lane.map);
            let bars = lane.map.bar_at(end + 1e-6).map_or(0, |at| at.bar);
            lane.loudness.profile.structure(lane.map, bars)
        };
        let (first, second) = (&lanes[i - 1], &lanes[i]);
        let in_key = in_key(first, second).unwrap_or(true);
        let (before, after) = (structure(first), structure(second));
        let found = Transition::between((&before, first.map), (&after, second.map), in_key);
        let mut changed = rows.clone();
        changed[i - 1].to = found.to;
        changed[i].from = found.from;
        changed[i].overlap = found.overlap;
        changed[i].by_stems = first.loudness.has_stems() && second.loudness.has_stems();
        if fits(&changed, &maps) {
            *rows = changed;
        }
    }
}

/// How much faster a song of `bpm` has to be played.
fn speed_for(wanted: f64, bpm: f64) -> f64 {
    let speed = wanted / bpm;
    // Its own tempo typed in again is no change.
    if (wanted - bpm).abs() < 0.005 {
        1.0
    } else {
        speed.clamp(*MixPart::SPEEDS.start(), *MixPart::SPEEDS.end())
    }
}

/// `None` if one of them has no key.
fn in_key(first: &Lane, second: &Lane) -> Option<bool> {
    let (first, second) = (first.loudness.profile.key?, second.loudness.profile.key?);
    Some(first.fits(second))
}

/// At most half of a length, in groups of four beats if there are enough.
pub(crate) fn half(beats: f64) -> f64 {
    let half = (beats / 2.0).floor();
    if half < 4.0 { half } else { half - half % 4.0 }
}

/// Name, stretch and transition of a song.
fn track_head(ui: &mut Ui, i: usize, row: &mut Row, lanes: &[Lane], snap: Snap) -> Option<Edit> {
    let mut edit = None;
    let lane = &lanes[i];
    let before = i.checked_sub(1).map(|i| &lanes[i]);
    let bars = Bars::of_song(lane.map);
    ui.spacing_mut().item_spacing.y = 3.0;
    ui.horizontal(|ui| {
        let bpm = lane.map.bpm_at(lane.duration_s / 2.0);
        let mut wanted = bpm * row.speed;
        let (least, most) = (MixPart::SPEEDS.start() * bpm, MixPart::SPEEDS.end() * bpm);
        let field = DragValue::new(&mut wanted)
            .range(least..=most)
            .speed(0.1)
            .max_decimals(2)
            .suffix(" BPM");
        let hint = format!(
            "Tempo in diesem Mix. Der Song selbst hat {bpm:.2} BPM. Doppelklick zum Eintippen."
        );
        if ui.add(field).on_hover_text(hint).changed() {
            row.speed = speed_for(wanted, bpm);
        }
        if lanes.len() > 1
            && ui
                .small_button("Alle")
                .on_hover_text("Alle Songs auf dieses Tempo bringen")
                .clicked()
        {
            edit = Some(Edit::SameTempo(wanted));
        }
        if let Some(key) = lane.loudness.profile.key {
            let (number, mode) = key.camelot();
            let text = format!("{number}{mode}");
            match before.and_then(|before| in_key(before, lane)) {
                Some(false) => ui
                    .colored_label(ui.visuals().warn_fg_color, text)
                    .on_hover_text("Tonart, passt nicht gut zum Song davor"),
                Some(true) => ui.weak(text).on_hover_text("Tonart, passt zum Song davor"),
                None => ui.weak(text).on_hover_text("Tonart"),
            };
        }
        if ui
            .add_enabled(i > 0, Button::new("Hoch").small())
            .on_hover_text("Mit dem Song davor tauschen")
            .clicked()
        {
            edit = Some(Edit::Up(i));
        }
        if ui.small_button("Entfernen").clicked() {
            edit = Some(Edit::Remove(Piece {
                row: i,
                layer: None,
            }));
        }
    });
    ui.horizontal(|ui| {
        let label = ui.label("Takt");
        let last = song_end(lane.duration_s, lane.map).max(row.to);
        let hint = "Takt und Beat: 3.2 ist der zweite Beat in Takt 3";
        let from = place_field(&mut row.from, bars).range(0.0..=row.to - 1.0);
        let from = ui.add(from).labelled_by(label.id).on_hover_text(hint);
        if from.changed() {
            row.from = snap.nearest(row.from, bars);
        }
        ui.label("bis vor");
        let to = place_field(&mut row.to, bars).range(row.from + 1.0..=last);
        if ui.add(to).on_hover_text(hint).changed() {
            row.to = snap.nearest(row.to, bars).min(last);
        }
    });
    if i > 0 {
        ui.horizontal(|ui| {
            let label = ui.label("Übergang");
            let bar = bars.length_at(row.from);
            let mut count = row.overlap / bar;
            let field = DragValue::new(&mut count)
                .range(0.0..=128.0)
                .speed(0.05)
                .max_decimals(2)
                .suffix(" Takte");
            let field = ui.add(field).labelled_by(label.id);
            if field.changed() {
                row.overlap = match snap {
                    Snap::Off => count * bar,
                    Snap::Beat => (count * bar).round(),
                    Snap::Bar => count.round() * bar,
                };
            }
            field.on_hover_text("So lange läuft er zusammen mit dem Song davor");
            let known = before.is_some_and(|b| b.loudness.is_known()) && lane.loudness.is_known();
            let auto = ui.add_enabled(known, Button::new("Auto").small());
            if auto.on_hover_text(AUTO_HINT).clicked() {
                edit = Some(Edit::Join(i));
            }
            let has_stems = |lane: &Lane| lane.loudness.has_stems();
            let possible = row.by_stems || has_stems(lane) || before.is_some_and(has_stems);
            ui.add_enabled_ui(possible, |ui| {
                ui.toggle_value(&mut row.by_stems, "Stems").on_hover_text(
                    "Erst wechseln die Drums, dann Melodie und Bass, zuletzt der Gesang",
                )
            });
        });
    }
    ui.horizontal(|ui| {
        let label = ui.label("Lautstärke");
        let most = (MixPart::MAX_VOLUME * 100.0) as i64;
        let field = DragValue::new(&mut row.volume).range(0..=most).suffix(" %");
        ui.add(field).labelled_by(label.id);
        stem_choice(ui, &mut row.stems, lane.loudness.has_stems());
    });
    edit
}

/// Which stems are heard of a piece.
fn stem_choice(ui: &mut Ui, stems: &mut StemSet, has_stems: bool) {
    if !has_stems && stems.is_all() {
        return;
    }
    ui.spacing_mut().item_spacing.x = 3.0;
    for stem in Stem::ALL {
        let name = crate::stems::name(stem);
        let short = name.get(..1).unwrap_or(name);
        let on = stems.has(stem);
        let text = RichText::new(short).color(if on {
            crate::stems::colour(stem)
        } else {
            ui.visuals().weak_text_color()
        });
        let hint = match on {
            true => format!("{name} stumm schalten"),
            false => format!("{name} mitspielen"),
        };
        if ui.selectable_label(on, text).on_hover_text(hint).clicked() {
            stems.toggle(stem);
        }
    }
    if !has_stems {
        ui.colored_label(ui.visuals().warn_fg_color, "!")
            .on_hover_text("Der Song hat keine Stems mehr, deshalb ist er ganz zu hören.");
    }
}

/// Settings of a piece that lies over the songs.
fn layer_head(ui: &mut Ui, piece: Piece, layer: &mut MixLayer, lane: &Lane) -> Option<Edit> {
    let mut edit = None;
    let bars = Bars::of_song(lane.map);
    let end = bars.zero + song_end(lane.duration_s, lane.map);
    ui.spacing_mut().item_spacing.y = 3.0;
    ui.horizontal(|ui| {
        ui.weak("Darüber");
        let bpm = lane.map.bpm_at(lane.duration_s / 2.0);
        for (text, pace) in [("½", 0.5), ("1", 1.0), ("2", 2.0)] {
            let hint = format!(
                "Der Song hat {bpm:.0} BPM und zählt hiermit wie einer mit {:.0} BPM. Je näher \
                 das am Tempo des Mixes liegt, desto weniger wird er gedehnt.",
                bpm / pace
            );
            ui.selectable_value(&mut layer.pace, pace, text)
                .on_hover_text(hint);
        }
        if ui.small_button("Entfernen").clicked() {
            edit = Some(Edit::Remove(piece));
        }
    });
    ui.horizontal(|ui| {
        let label = ui.label("Ab Takt");
        let mut from = layer.from_beat - bars.zero;
        let most = end - bars.zero - layer.length_beats * layer.pace;
        let field = place_field(&mut from, bars).range(0.0..=most.max(0.0));
        let hint = "Welche Stelle des Songs zu hören ist. 3.2 ist der zweite Beat in Takt 3.";
        let field = ui.add(field).labelled_by(label.id).on_hover_text(hint);
        if field.changed() {
            layer.from_beat = from + bars.zero;
        }
        let label = ui.label("Länge");
        let most = ((end - layer.from_beat) / layer.pace).max(layer.length_beats);
        let field = DragValue::new(&mut layer.length_beats)
            .range(0.25..=most)
            .speed(0.1)
            .max_decimals(2)
            .suffix(" Beats");
        ui.add(field).labelled_by(label.id);
    });
    ui.horizontal(|ui| {
        let label = ui.label("Blende");
        let field = DragValue::new(&mut layer.fade_beats)
            .range(0.0..=64.0)
            .speed(0.05)
            .max_decimals(2)
            .suffix(" Beats");
        ui.add(field)
            .labelled_by(label.id)
            .on_hover_text("So lange wird es ein- und ausgeblendet");
        if lane.loudness.is_known() && !lane.loudness.has_stems() {
            let hint = "Danach lässt sich zum Beispiel nur die Melodie darüberlegen";
            let button = ui.small_button("In Stems trennen").on_hover_text(hint);
            if button.clicked() {
                edit = Some(Edit::Separate(layer.song));
            }
        }
    });
    ui.horizontal(|ui| {
        let label = ui.label("Lautstärke");
        ui.add(percent(&mut layer.volume)).labelled_by(label.id);
        stem_choice(ui, &mut layer.stems, lane.loudness.has_stems());
    });
    edit
}

impl App {
    pub(crate) fn new_mix(&mut self) {
        let songs = self.session.project().songs.values();
        let count = songs.filter(|s| s.mix.is_some()).count();
        self.mixes = MixWindow {
            open: true,
            title: format!("Mix {}", count + 1),
            ..MixWindow::default()
        };
    }

    /// A song at another tempo is a mix of this song alone.
    pub(crate) fn change_tempo(&mut self, id: SongId) {
        let song = self.session.project().songs.get(&id);
        let Some((song, map)) = song.and_then(|s| Some((s, s.tempo_map.as_ref()?))) else {
            let text = "Der Song braucht zuerst ein erkanntes Tempo.";
            self.session.error = Some(text.into());
            return;
        };
        self.mixes = MixWindow {
            open: true,
            title: format!("{} (anderes Tempo)", song.title),
            rows: vec![Row::whole(song, map)],
            ..MixWindow::default()
        };
    }

    pub(crate) fn edit_mix(&mut self, id: SongId) {
        let songs = &self.session.project().songs;
        let Some((song, mix)) = songs.get(&id).and_then(|s| Some((s, s.mix.as_ref()?))) else {
            return;
        };
        let row = |part: &MixPart| {
            let source = songs.get(&part.song)?;
            let map = source.tempo_map.as_ref()?;
            let mut row = Row::from_part(part, map);
            // A mix in it may have become shorter.
            let end = song_end(source.duration_s, map);
            if source.mix.is_some() && row.from + 1.0 <= end {
                row.to = row.to.min(end);
            }
            Some(row)
        };
        let mut rows: Vec<_> = mix.parts.iter().filter_map(row).collect();
        for row in &mut rows {
            let known = |id| songs.get(&id).is_some_and(|s| s.tempo_map.is_some());
            row.layers.retain(|layer| known(layer.song));
        }
        let layers: usize = rows.iter().map(|row| row.layers.len()).sum();
        let missing = mix.parts.len() - rows.len() + mix.layers().count() - layers;
        self.mixes = MixWindow {
            open: true,
            title: song.title.clone(),
            keep_key: mix.keep_key,
            rows,
            edits: Some(id),
            ..MixWindow::default()
        };
        if missing > 0 {
            let text = "Songs dieses Mixes fehlen in der Library. Neu gerechnet wäre er ohne sie.";
            self.session.error = Some(text.into());
        }
    }

    /// Offers to pass on the cues of a song to the mixes that contain it.
    pub(crate) fn pass_on_cues(&mut self, ui: &mut Ui, song: SongId) {
        let project = self.session.project();
        let mut mixes: Vec<_> = project
            .mixes_with(song)
            .map(|mix| (mix.title.clone(), mix.id))
            .collect();
        if mixes.is_empty() {
            return;
        }
        mixes.sort();
        let mut chosen = Vec::new();
        ui.menu_button("Cues in Mixe übernehmen", |ui| {
            if mixes.len() > 1 && ui.button("Alle").clicked() {
                chosen = mixes.iter().map(|(_, id)| *id).collect();
            }
            for (title, id) in &mixes {
                if ui.button(format!("In „{title}“")).clicked() {
                    chosen = vec![*id];
                }
            }
        })
        .response
        .on_hover_text(
            "Auch die Dimmer-Kurven der Songs. Was im Mix selbst am Dimmer geändert wurde, bleibt.",
        );
        if chosen.is_empty() {
            return;
        }
        let changed = chosen
            .iter()
            .map(|mix| project.mix_with_cues_of(*mix, song));
        match changed.collect::<Result<Vec<_>, _>>() {
            Ok(songs) => {
                let songs = songs.into_iter().map(|s| Command::PutSong(Box::new(s)));
                self.session.execute(Command::Batch(songs.collect()));
            }
            Err(_) => {
                let text = "Der erste Song des Mixes fehlt oder hat kein Tempo.";
                self.session.error = Some(text.into());
            }
        }
    }

    pub(crate) fn mix_window(&mut self, ui: &Ui, top: f32) {
        let mut open = self.mixes.open;
        let mut area = ui.ctx().content_rect();
        // Never over the blackout button.
        area.min.y = top;
        let shown = egui::Window::new("Mix")
            .open(&mut open)
            .default_size([(area.width() - 60.0).min(1300.0), 520.0])
            .default_pos([30.0, top + 10.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| self.mix_form(ui));
        // The keys belong to whatever was clicked last.
        let outside = shown.is_some_and(|shown| {
            let pressed = ui.input(|i| i.pointer.any_pressed().then(|| i.pointer.interact_pos()));
            pressed
                .flatten()
                .is_some_and(|at| !shown.response.rect.contains(at))
        });
        if outside && !ui.ctx().any_popup_open() {
            self.mixes.selected = None;
        }
        // Saving closes it as well.
        self.mixes.open &= open;
    }

    fn mix_form(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Titel");
            let title = TextEdit::singleline(&mut self.mixes.title).desired_width(220.0);
            ui.add(title).labelled_by(label.id);
            self.add_song(ui);
            if self.mixes.rows.is_empty() {
                return;
            }
            ui.separator();
            let undo = Button::new("Schritt zurück");
            if ui.add_enabled(!self.mixes.undo.is_empty(), undo).clicked() {
                self.mixes.undo();
            }
            ui.separator();
            let plan = self.planned_mix().ok();
            let duration_s = plan.as_ref().map_or(0.0, Plan::duration_s);
            let playing = self.preview_status().map(|s| s.state) == Some(DeckState::Playing);
            let listen = Button::new(if playing { "Anhalten" } else { "Anhören" });
            let hint = "Spielt den Mix ab der roten Linie, ohne ihn vorher zu rechnen. Klick in \
                        die Spuren setzt die Linie.";
            if let Some(plan) = &plan
                && ui.add(listen).on_hover_text(hint).clicked()
            {
                self.listen(plan);
            }
            ui.separator();
            if ui.button("Größer").clicked() {
                self.mixes.window.zoom(1.5, 0.5, duration_s);
            }
            if ui.button("Kleiner").clicked() {
                self.mixes.window.zoom(1.0 / 1.5, 0.5, duration_s);
            }
            if ui.button("Alles zeigen").clicked() {
                self.mixes.window.show_all();
            }
            ui.separator();
            ui.label("Einrasten");
            let snap = &mut self.mixes.snap;
            ui.selectable_value(snap, Snap::Off, "Aus");
            ui.selectable_value(snap, Snap::Beat, "Beats");
            ui.selectable_value(snap, Snap::Bar, "Takte");
            ui.separator();
            ui.checkbox(&mut self.mixes.keep_key, "Tonart halten")
                .on_hover_text(
                    "Songs behalten ihre Tonart, wenn sie schneller oder langsamer laufen. Ohne \
                     das klingen sie höher oder tiefer, wie eine Schallplatte.",
                );
        });
        ui.add_space(6.0);
        // Without song or tempo there is nothing to play.
        let songs = &self.session.project().songs;
        let known = |id: SongId| songs.get(&id).is_some_and(|s| s.tempo_map.is_some());
        self.mixes.rows.retain(|row| known(row.song));
        for row in &mut self.mixes.rows {
            row.layers.retain(|layer| known(layer.song));
        }
        if self.mixes.rows.is_empty() {
            ui.weak("Songs brauchen ein erkanntes Tempo, um hier zu erscheinen.");
            return;
        }
        let Ok(plan) = self.planned_mix() else {
            // For example after the grid of a song was changed.
            let text = "Ein Übergang ist länger als der Song daneben.";
            ui.colored_label(ui.visuals().warn_fg_color, text);
            if ui.button("Übergänge entfernen").clicked() {
                let before = self.mixes.rows.clone();
                self.mixes.rows.iter_mut().for_each(|r| r.overlap = 0.0);
                self.mixes.remember(before);
            }
            return;
        };
        ui.horizontal_wrapped(|ui| {
            self.cut_tools(ui);
            ui.separator();
            self.lay_song(ui, &plan);
        });
        // The buttons may have changed it already.
        let Ok(plan) = self.planned_mix() else { return };
        self.cut(ui.ctx(), &plan);
        let Ok(plan) = self.planned_mix() else { return };
        if self.mixes.rows.is_empty() {
            return;
        }
        self.tracks(ui, &plan);
        self.follow_edits(ui, &plan);
        let rows = &self.mixes.rows;
        let known = |row: &Row| {
            let loudness = self.session.loudness(row.song);
            loudness.is_some_and(|l| l.is_known())
        };
        let ready = rows.len() > 1 && rows.iter().all(known);
        let auto = Button::new("Alle Übergänge automatisch");
        let auto = ui.add_enabled(ready, auto).on_hover_text(AUTO_HINT);
        self.mixes.join_all = auto.clicked();
        ui.weak(
            "Song ziehen: Übergang länger oder kürzer. Am Rand ziehen: Anfang oder Ende \
             zuschneiden. Klick: Stück wählen und rote Linie setzen. Strg oder Cmd mit Mausrad: \
             zoomen.",
        );
        ui.separator();
        self.render_row(ui, &plan);
    }

    /// If the player has this mix loaded.
    fn preview_status(&self) -> Option<PlayerStatus> {
        let status = self.player_status();
        (status.song == Some(self.mixes.preview)).then_some(status)
    }

    /// All that decides how the mix sounds.
    fn audible(&self, plan: &Plan) -> (Mix, Vec<StemPlay>) {
        let songs = &self.session.project().songs;
        let songs = plan.mix.parts.iter().filter_map(|p| songs.get(&p.song));
        (plan.mix.clone(), songs.map(StemPlay::of).collect())
    }

    fn listen(&mut self, plan: &Plan) {
        if self.preview_status().is_some() && self.mixes.heard == Some(self.audible(plan)) {
            self.session.act(&ShowAction::TogglePlay);
        } else {
            self.load_preview(plan, self.mixes.cursor_s);
            self.session.act(&ShowAction::Play);
        }
    }

    fn load_preview(&mut self, plan: &Plan, position_s: f64) {
        let title = self.mixes.title.trim().to_owned();
        let what = (title, plan.mix.clone(), plan.map.clone());
        let (id, edits) = (self.mixes.preview, self.mixes.edits);
        let position_s = position_s.min(plan.duration_s());
        self.session.listen_to_mix(id, what, edits, position_s);
        self.mixes.heard = Some(self.audible(plan));
    }

    /// Whatever is changed can be heard as soon as the mouse lets go.
    fn follow_edits(&mut self, ui: &Ui, plan: &Plan) {
        let status = self.preview_status();
        if let Some(position_s) = self.mixes.jump.take()
            && status.is_some()
            && let Some(player) = &mut self.session.control().rig.player
        {
            player.seek(position_s);
        }
        // Once it is there, further changes follow.
        let Some(status) = status.filter(|s| s.state != DeckState::Loading) else {
            return;
        };
        self.mixes.cursor_s = status.position_s;
        let changing = ui.input(|i| i.pointer.any_down()) || ui.ctx().text_edit_focused();
        if !changing && self.mixes.heard != Some(self.audible(plan)) {
            self.load_preview(plan, status.position_s);
            if status.state == DeckState::Playing {
                self.session.act(&ShowAction::Play);
            }
        }
    }

    fn render_row(&mut self, ui: &mut Ui, plan: &Plan) {
        if let Some(progress) = self.session.mix_progress() {
            ui.horizontal(|ui| {
                ui.add(
                    ProgressBar::new(progress)
                        .desired_width(300.0)
                        .show_percentage(),
                );
                if ui.button("Abbrechen").clicked() {
                    self.session.cancel_mix();
                }
            });
            return;
        }
        let text = if self.mixes.edits.is_some() {
            "Mix neu rechnen"
        } else {
            "Mix erstellen"
        };
        ui.horizontal(|ui| {
            let ready = !self.mixes.title.trim().is_empty();
            if ui.add_enabled(ready, Button::new(text)).clicked() {
                let title = self.mixes.title.trim().to_owned();
                let (mix, map) = (plan.mix.clone(), plan.map.clone());
                self.session.render_mix(title, mix, map, self.mixes.edits);
            }
            ui.label(format!("Länge {}", clock(plan.duration_s())));
        });
        ui.weak(
            "Jeder Song läuft mit den BPM, die neben ihm stehen, im Übergang gleitet das Tempo zum \
             nächsten. Laser-Cues werden übernommen, eigene Cues und neue Einsen im Mix bleiben.",
        );
    }

    /// One track per song: its settings at the left, its sound at the right.
    fn tracks(&mut self, ui: &mut Ui, plan: &Plan) {
        for row in &self.mixes.rows {
            self.session.want_loudness(row.song);
            for layer in &row.layers {
                self.session.want_loudness(layer.song);
            }
        }
        let songs = &self.session.project().songs;
        let lane = |id: SongId| {
            let song = songs.get(&id)?;
            Some(Lane {
                title: &song.title,
                map: song.tempo_map.as_ref()?,
                duration_s: song.duration_s,
                loudness: self.session.loudness(id).unwrap_or_default(),
            })
        };
        let rows = &self.mixes.rows;
        let lanes: Vec<_> = rows.iter().filter_map(|row| lane(row.song)).collect();
        let above = |row: &Row| row.layers.iter().filter_map(|l| lane(l.song)).collect();
        let tracks = Tracks {
            pieces: tracks(rows),
            layers: rows.iter().map(above).collect(),
            rows: lanes,
        };
        let lanes = &tracks.rows;
        let height = RULER + LANE * tracks.pieces.len() as f32;
        // The rest of the window needs some space as well.
        let most = (ui.available_height() - 90.0).max(RULER + LANE);
        let before = self.mixes.rows.clone();
        let was_held = self.mixes.held.is_some();
        let snap = self.mixes.snap;
        let mut edit = None;
        ScrollArea::vertical().max_height(most).show(ui, |ui| {
            let size = Vec2::new(ui.available_width(), height);
            let (all, _) = ui.allocate_exact_size(size, Sense::hover());
            let (heads, area) = all.split_left_right_at_x(all.left() + HEAD);
            for (i, pieces) in tracks.pieces.iter().enumerate() {
                let head = lane_rect(heads, i).shrink2(Vec2::new(4.0, 2.0));
                // Of several pieces the chosen one can be changed.
                let chosen = pieces.iter().find(|p| self.mixes.selected == Some(**p));
                let piece = *chosen.unwrap_or(&pieces[0]);
                let builder = UiBuilder::new().id_salt(i).max_rect(head);
                let row = &mut self.mixes.rows[piece.row];
                ui.scope_builder(builder, |ui| {
                    let new = match piece.layer {
                        Some(layer) => {
                            let lane = &tracks.layers[piece.row][layer];
                            layer_head(ui, piece, &mut row.layers[layer], lane)
                        }
                        None => track_head(ui, piece.row, row, lanes, snap),
                    };
                    edit = edit.take().or(new);
                });
            }
            self.mixes.lanes(ui, area, plan, &tracks);
        });
        let maps: Vec<_> = lanes.iter().map(|l| (l.map, l.duration_s)).collect();
        if self.mixes.held.is_none() && !fits(&self.mixes.rows, &maps) {
            self.mixes.rows.clone_from(&before);
        }
        let mut separate = None;
        match edit {
            Some(Edit::Join(i)) => join(&mut self.mixes.rows, std::iter::once(i), lanes),
            Some(Edit::Up(i)) => self.mixes.rows.swap(i, i - 1),
            Some(Edit::SameTempo(wanted)) => {
                for (row, lane) in self.mixes.rows.iter_mut().zip(lanes) {
                    row.speed = speed_for(wanted, lane.map.bpm_at(lane.duration_s / 2.0));
                }
            }
            Some(Edit::Remove(piece)) => {
                remove(&mut self.mixes.rows, piece);
                self.mixes.selected = None;
            }
            Some(Edit::Separate(song)) => separate = Some(song),
            None => {}
        }
        if std::mem::take(&mut self.mixes.join_all) {
            join(&mut self.mixes.rows, 1..lanes.len(), lanes);
        }
        if matches!(edit, Some(Edit::Up(_) | Edit::Remove(_))) {
            shorten_transitions(&mut self.mixes.rows);
        }
        // What the mouse does is remembered as one step when it lets go.
        if !was_held && self.mixes.held.is_none() {
            self.mixes.remember(before);
        }
        if let Some(song) = separate {
            self.session.separate(song);
        }
    }

    fn planned_mix(&self) -> Result<Plan, ModelError> {
        let songs = &self.session.project().songs;
        let map = |row: &Row| {
            let map = songs.get(&row.song).and_then(|s| s.tempo_map.as_ref());
            map.ok_or(ModelError::NotFound("song"))
        };
        let rows = &self.mixes.rows;
        let maps: Vec<_> = rows.iter().map(map).collect::<Result<_, _>>()?;
        let parts = rows.iter().zip(&maps).enumerate();
        let mix = Mix {
            parts: parts.map(|(i, (row, map))| row.part(map, i == 0)).collect(),
            keep_key: self.mixes.keep_key,
        };
        Ok(Plan {
            map: mix.tempo_map(&maps)?,
            starts: mix.starts(&maps),
            mix,
        })
    }

    /// What the mix in the window can be made of, with its tempo: everything but itself
    /// and the mixes that contain it.
    pub(crate) fn mixable(&self) -> impl Iterator<Item = (Shelf, Vec<(&Song, &TempoMap)>)> {
        let project = self.session.project();
        let fits = |song: &Song| {
            self.mixes
                .edits
                .is_none_or(|mix| !project.plays(song.id, mix))
        };
        let shelves = Shelf::ALL.map(|shelf| {
            let songs = project.on_shelf(shelf).into_iter().filter(|s| fits(s));
            let songs = songs.filter_map(|s| Some((s, s.tempo_map.as_ref()?)));
            (shelf, songs.collect::<Vec<_>>())
        });
        shelves.into_iter().filter(|(_, songs)| !songs.is_empty())
    }

    fn add_song(&mut self, ui: &mut Ui) {
        let mut chosen = None;
        ComboBox::from_id_salt("add to mix")
            .selected_text("+ Song oder Mix hinzufügen")
            .width(200.0)
            .show_ui(ui, |ui| {
                for (shelf, songs) in self.mixable() {
                    ui.weak(shelf_name(shelf));
                    for (song, map) in songs {
                        if ui.selectable_label(false, &song.title).clicked() {
                            chosen = Some(Row::whole(song, map));
                        }
                    }
                }
            });
        if let Some(mut row) = chosen {
            // Short songs get by with a shorter transition.
            let before = self.mixes.rows.last().map_or(row.to, |r| r.to - r.from);
            row.overlap = row.overlap.min(half(before.min(row.to)));
            let before = self.mixes.rows.clone();
            self.mixes.rows.push(row);
            self.mixes.remember(before);
            self.mixes.window.show_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::session::Session;
    use crate::timeline::tests::{wait, write_clicks};
    use crate::ui::tests::{click, harness};

    fn song<'a>(h: &'a Harness<'_, App>, title: &str) -> &'a Song {
        let mut songs = h.state().session.project().songs.values();
        songs.find(|s| s.title == title).unwrap()
    }

    #[test]
    fn songs_are_moved_and_trimmed_as_far_as_they_fit() {
        // 100 s at 120 bpm are 50 bars.
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let maps = [(&map, 100.0); 3];
        let row = Row {
            song: SongId::new(),
            from: 0.0,
            to: 200.0,
            overlap: 32.0,
            volume: 100,
            speed: 1.0,
            by_stems: false,
            stems: StemSet::ALL,
            layers: Vec::new(),
        };
        let rows = [(); 3].map(|()| row.clone());
        let held = |row, part| Held {
            piece: Piece { row, layer: None },
            part,
            from_x: 0.0,
            from_beat: 0.0,
            map: map.clone(),
            map_before: map.clone(),
            origin: 168.0,
            song: None,
            places: Places::default(),
            before: rows.to_vec(),
        };
        let pull_by = |snap, part, beats| moved(&held(1, part), beats, snap, &maps)[1].clone();
        let pull = |part, bars: i32| pull_by(Snap::Bar, part, f64::from(bars) * 4.0 + 0.9);
        let expect = |from: i32, to: i32, overlap: i32| Row {
            from: f64::from(from),
            to: f64::from(to),
            overlap: f64::from(overlap),
            ..row.clone()
        };
        assert_eq!(pull(Part::Middle, 3), expect(0, 200, 20));
        assert_eq!(pull(Part::Middle, -3), expect(0, 200, 44));
        assert_eq!(pull(Part::Middle, 30), expect(0, 200, 0), "no gap");
        let taken = "the next transition keeps its beats";
        assert_eq!(pull(Part::Middle, -99), expect(0, 200, 168), "{taken}");
        assert_eq!(pull(Part::Start, 5), expect(20, 200, 12), "its end stays");
        assert_eq!(pull(Part::Start, -5), row);
        assert_eq!(pull(Part::End, -10), expect(0, 160, 32));
        assert_eq!(pull(Part::End, -99), expect(0, 64, 32));
        assert_eq!(pull(Part::End, 10), row);
        let first = |part| moved(&held(0, part), 20.0, Snap::Bar, &maps);
        assert_eq!(first(Part::Middle), rows);
        assert_eq!(first(Part::Start)[0], expect(20, 200, 32));

        // On single beats, or anywhere.
        let beat = |part, beats| pull_by(Snap::Beat, part, beats);
        assert_eq!(beat(Part::Middle, 1.3), expect(0, 200, 31));
        assert_eq!(beat(Part::Start, 2.6), expect(3, 200, 29));
        assert_eq!(beat(Part::End, -2.6), expect(0, 197, 32));
        let free = |part, beats| pull_by(Snap::Off, part, beats);
        assert_eq!(free(Part::Middle, 1.25).overlap, 30.75);
        assert_eq!(free(Part::End, -0.5).to, 199.5);
        assert_eq!(free(Part::End, 9.0), row);

        // A song beside the beat gets back onto it.
        let mut beside = held(1, Part::Middle);
        (beside.origin, beside.before[1].overlap) = (168.25, 31.75);
        assert_eq!(moved(&beside, 0.1, Snap::Beat, &maps)[1].overlap, 32.0);
    }

    #[test]
    fn transitions_follow_the_structure_of_the_songs() {
        use analysis_offline::RATE;

        use crate::analysis::Loudness;

        // 48 bars of 1 s, everything plays from bar 16 to 40.
        let map = TempoMap::constant(240.0, 0.0).unwrap();
        let samples = (0..RATE * 48).map(|i| {
            let time_s = i as f32 / RATE as f32;
            let wave = |hz: f32| (std::f32::consts::TAU * hz * time_s).sin();
            let full = (16.0..40.0).contains(&time_s);
            0.4 * wave(50.0) + if full { 0.4 } else { 0.02 } * wave(440.0)
        });
        let loudness = std::sync::Arc::new(Loudness::new(&samples.collect::<Vec<_>>(), None));
        let lanes = [0, 1, 2].map(|_| Lane {
            title: "",
            map: &map,
            duration_s: 48.0,
            loudness: loudness.clone(),
        });
        let row = Row {
            song: SongId::new(),
            from: 0.0,
            to: 192.0,
            overlap: 0.0,
            volume: 100,
            speed: 1.0,
            by_stems: false,
            stems: StemSet::ALL,
            layers: Vec::new(),
        };
        let mut rows = vec![row.clone(); 3];
        join(&mut rows, 1..3, &lanes);
        // The end of each song lies under the second half of the next intro.
        assert_eq!((rows[0].from, rows[0].to), (0.0, 192.0));
        for row in &rows[1..] {
            assert_eq!((row.from, row.to, row.overlap), (32.0, 192.0, 32.0));
        }

        // The same music, but its bars begin two beats later from 5 s on.
        let map = map.with_new_one(5.5).unwrap();
        let lanes = lanes.map(|lane| Lane { map: &map, ..lane });
        let to = whole_bars(48.0, &map);
        let mut rows = vec![Row { to, ..row.clone() }; 3];
        join(&mut rows, 1..3, &lanes);
        assert!(rows[1].overlap >= 16.0);
        let bars = Bars::of_song(&map);
        let is_line = |place: f64| (bars.next(place) - place).abs() < 1e-6;
        for (i, row) in rows.iter().enumerate() {
            assert!(is_line(row.from) && is_line(row.to), "{row:?}");
            assert!(is_line(row.from + row.overlap), "{row:?}");
            let next = rows.get(i + 1).map_or(0.0, |next| next.overlap);
            assert!(is_line(row.to - next), "{row:?}");
        }
    }

    #[test]
    fn places_are_written_as_bar_and_beat() {
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let bars = Bars::of_song(&map);
        for (beat, text) in [(0.0, "1"), (8.0, "3"), (9.0, "3.2"), (9.5, "3.2.50")] {
            assert_eq!(place_text(beat, bars), text);
            assert_eq!(place_from(text, bars), Some(beat));
        }
        for wrong in ["", "0", "2.5", "2.0", "x"] {
            assert_eq!(place_from(wrong, bars), None, "{wrong}");
        }
        // Bar 2 has only two beats because of a new one.
        let map = map.with_new_one(3.0).unwrap();
        let bars = Bars::of_song(&map);
        for (beat, text) in [(5.0, "2.2"), (6.0, "3"), (10.5, "4.1.50"), (15.0, "5.2")] {
            assert_eq!(place_text(beat, bars), text);
            assert_eq!(place_from(text, bars), Some(beat));
        }
        assert_eq!(place_from("2.3", bars), None);
    }

    #[test]
    fn songs_snap_to_the_bars_of_each_section() {
        // Bar lines at 0, 4, then at 6, 10, ... 198.
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let map = map.with_new_one(3.0).unwrap();
        let maps = [(&map, 100.0); 2];
        assert_eq!(whole_bars(100.0, &map), 198.0);
        let row = Row {
            song: SongId::new(),
            from: 0.0,
            to: 198.0,
            overlap: 16.0,
            volume: 100,
            speed: 1.0,
            by_stems: false,
            stems: StemSet::ALL,
            layers: Vec::new(),
        };
        let held = |row_index, part, from: f64| {
            let mut before = vec![row.clone(); 2];
            before[1].from = from;
            Held {
                piece: Piece {
                    row: row_index,
                    layer: None,
                },
                part,
                from_x: 0.0,
                from_beat: 0.0,
                map: map.clone(),
                map_before: map.clone(),
                origin: 182.0 + Bars::of_song(&map).next(from) - from,
                song: None,
                places: Places::default(),
                before,
            }
        };
        let pull =
            |held: Held, beats| moved(&held, beats, Snap::Bar, &maps)[held.piece.row].clone();
        // Cut on the lines of its own section.
        assert_eq!(pull(held(0, Part::Start, 0.0), 4.8).from, 4.0);
        assert_eq!(pull(held(0, Part::Start, 0.0), 5.2).from, 6.0);
        assert_eq!(pull(held(0, Part::Start, 0.0), 8.8).from, 10.0);
        assert_eq!(pull(held(0, Part::End, 0.0), -9.0).to, 190.0);
        // Moved on those of the song before.
        assert_eq!(pull(held(1, Part::Middle, 0.0), 4.9).overlap, 12.0);
        // It begins one beat before a bar line, which is what has to fit.
        assert_eq!(pull(held(1, Part::Middle, 5.0), 3.2).overlap, 13.0);
        assert_eq!(pull(held(1, Part::Middle, 5.0), 0.1).overlap, 17.0);
    }

    #[test]
    fn pieces_are_cut_and_laid_over_with_buttons_and_keys() {
        use egui::{Event, Key, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let mut h = harness();
        h.state_mut().session = Session::open(&dir.path().join("library.sqlite"));
        let files: Vec<_> = ["A.wav", "B.wav"].map(|n| dir.path().join(n)).into();
        files.iter().for_each(|f| write_clicks(f));
        h.state_mut().session.import(files);
        wait(&mut h, |app| {
            let songs = &app.session.project().songs;
            songs.len() == 2 && app.session.analyses_left() == 0
        });
        let (a, b) = (song(&h, "A").id, song(&h, "B").id);
        h.state_mut().change_tempo(a);
        h.run_steps(3);
        let rows = |h: &Harness<'_, App>| h.state().mixes.rows.clone();
        let layers = |h: &Harness<'_, App>| h.state().mixes.rows[0].layers.clone();
        assert_eq!(rows(&h).len(), 1);
        let whole = rows(&h)[0].to;

        h.state_mut().mixes.cursor_s = 4.1;
        click(&mut h, "Teilen");
        h.run_steps(2);
        assert_eq!(rows(&h).len(), 2);
        assert_eq!(rows(&h)[0].to, rows(&h)[1].from);
        assert_eq!(rows(&h)[1].to, whole);
        click(&mut h, "Duplizieren");
        assert_eq!(rows(&h).len(), 3);
        h.key_press_modifiers(Modifiers::NONE, Key::Delete);
        h.run_steps(3);
        assert_eq!(rows(&h).len(), 2);
        // The first piece is chosen with the mouse, copied and put in at the end.
        let point = |h: &Harness<'_, App>, track: usize, beat: f64| {
            let plan = h.state().planned_mix().unwrap();
            let area = h.state().mixes.area;
            let part = plan.map.time_at(beat) / (plan.duration_s() * 1.03);
            let x = area.left() + area.width() * part as f32;
            egui::pos2(x, lane_rect(area, track).center().y)
        };
        let press = |h: &mut Harness<'_, App>, at: egui::Pos2| {
            h.drag_at(at);
            h.run_steps(2);
            h.drop_at(at);
            h.run_steps(2);
        };
        let at = point(&h, 0, 3.0);
        press(&mut h, at);
        let first = Piece {
            row: 0,
            layer: None,
        };
        assert_eq!(h.state().mixes.selected, Some(first));
        h.event(Event::Copy);
        h.run_steps(2);
        h.state_mut().mixes.cursor_s = 1000.0;
        h.event(Event::Paste("OpenLaser".into()));
        h.run_steps(2);
        assert_eq!(rows(&h).len(), 3);
        assert_eq!((rows(&h)[2].from, rows(&h)[2].to), (0.0, rows(&h)[0].to));

        // Another song is laid over it and pulled two beats to the right.
        h.state_mut().mixes.cursor_s = 0.0;
        click(&mut h, "+ Song darüberlegen");
        h.get_all_by_label("B").last().unwrap().click();
        h.run_steps(3);
        assert_eq!(layers(&h).len(), 1);
        assert_eq!((layers(&h)[0].song, layers(&h)[0].stems), (b, StemSet::ALL));
        let start = h.state().planned_mix().unwrap().starts[0];
        let (from, to) = (point(&h, 1, start + 4.0), point(&h, 1, start + 6.0));
        let before = layers(&h)[0].at_beat;
        h.drag_at(from);
        h.run_steps(2);
        h.hover_at(to);
        h.run_steps(2);
        h.drop_at(to);
        h.run_steps(3);
        assert!((layers(&h)[0].at_beat - before - 2.0).abs() < 0.5);
        click(&mut h, "Schritt zurück");
        assert_eq!(layers(&h)[0].at_beat, before);

        // All of it survives being saved.
        let title = "A (anderes Tempo)";
        click(&mut h, "Mix erstellen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        assert_eq!(h.state().session.error, None);
        let (id, mut known) = (song(&h, title).id, rows(&h));
        // Without meaning for the first one.
        known[0].overlap = 0.0;
        h.state_mut().edit_mix(id);
        assert_eq!(rows(&h), known);
        // Without the window the keys belong to the rest again.
        h.state_mut().mixes.open = false;
        h.key_press_modifiers(Modifiers::NONE, Key::Delete);
        h.run_steps(2);
        assert_eq!(rows(&h), known);
    }

    #[test]
    fn mix_becomes_a_song_and_can_be_changed() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness();
        h.state_mut().session = Session::open(&dir.path().join("library.sqlite"));
        let files: Vec<_> = ["A.wav", "B.wav"].map(|n| dir.path().join(n)).into();
        files.iter().for_each(|f| write_clicks(f));
        h.state_mut().session.import(files);
        wait(&mut h, |app| {
            let songs = &app.session.project().songs;
            songs.len() == 2 && app.session.analyses_left() == 0
        });
        // A cue in the second song.
        let shape = *h.state().session.project().shapes.keys().next().unwrap();
        let b = song(&h, "B").id;
        let cue = core_model::LaserCue::new(shape, 8.0, 4.0);
        let session = &mut h.state_mut().session;
        session.execute(Command::PutCue { song: b, cue });

        click(&mut h, "+ Mix erstellen");
        for title in ["A", "B"] {
            let row = {
                let song = song(&h, title);
                Row::whole(song, song.tempo_map.as_ref().unwrap())
            };
            h.state_mut().mixes.rows.push(Row {
                overlap: 8.0,
                ..row
            });
            h.run_steps(2);
        }
        // Both songs get the tempo of the first one, and back.
        let own = h.state().planned_mix().unwrap().duration_s();
        h.state_mut().mixes.rows[0].speed = 1.25;
        h.run_steps(2);
        assert!(h.state().planned_mix().unwrap().duration_s() < own - 3.0);
        h.get_all_by_label("Alle").next().unwrap().click();
        h.run_steps(3);
        let speeds: Vec<_> = h.state().mixes.rows.iter().map(|r| r.speed).collect();
        assert!(speeds.iter().all(|s| (s - 1.25).abs() < 0.02), "{speeds:?}");
        click(&mut h, "Schritt zurück");
        h.state_mut().mixes.rows[0].speed = 1.0;
        h.run_steps(2);
        // The second song is pulled one bar to the right and back again.
        let plan = h.state().planned_mix().unwrap();
        let area = h.state().mixes.area;
        let at = |beat: f64| {
            let part = plan.map.time_at(beat) / (plan.duration_s() * 1.03);
            let x = area.left() + area.width() * part as f32;
            egui::pos2(x, lane_rect(area, 1).center().y)
        };
        let middle = plan.starts[1] + 16.0;
        h.drag_at(at(middle));
        h.run_steps(2);
        h.hover_at(at(middle + 2.0));
        h.run_steps(2);
        h.drop_at(at(middle + 4.0));
        h.run_steps(3);
        assert_eq!(h.state().mixes.rows[1].overlap, 4.0);
        assert!(h.state().mixes.held.is_none());
        click(&mut h, "Schritt zurück");
        assert_eq!(h.state().mixes.rows[1].overlap, 8.0);
        // It can be heard at once, from where the line is.
        let (player, mut output) = audio_engine::AudioPlayer::manual(48_000);
        h.state().session.control().rig.player = Some(player);
        h.state_mut().mixes.cursor_s = 10.0;
        click(&mut h, "Anhören");
        let state = |app: &App| app.preview_status().map(|s| s.state);
        wait(&mut h, |app| state(app) == Some(DeckState::Playing));
        let mut loudest = |h: &mut Harness<'_, App>| {
            let before = h.state().player_status().position_s;
            let start = std::time::Instant::now();
            loop {
                let sound = output.render(4800, 0.0);
                h.run_steps(2);
                if h.state().player_status().position_s > before + 0.5 {
                    let samples = sound.as_flattened().iter();
                    return samples.fold(0.0f32, |max, s| max.max(s.abs()));
                }
                assert!(start.elapsed().as_secs() < 20, "it does not play");
            }
        };
        let mut most = 0.0f32;
        for _ in 0..3 {
            most = most.max(loudest(&mut h));
        }
        assert!(most > 0.2, "{most}");
        let before_s = h.state().player_status().position_s;
        assert!((11.0..14.0).contains(&before_s), "{before_s}");
        // A change is heard at the same place.
        h.state_mut().mixes.rows[0].volume = 0;
        h.run_steps(2);
        wait(&mut h, |app| state(app) == Some(DeckState::Playing));
        loudest(&mut h);
        assert_eq!(loudest(&mut h), 0.0);
        let after_s = h.state().player_status().position_s;
        assert!((before_s..before_s + 3.0).contains(&after_s), "{after_s}");
        h.state_mut().mixes.rows[0].volume = 100;
        click(&mut h, "Anhalten");
        assert_eq!(h.state().session.project().songs.len(), 2);

        click(&mut h, "Mix erstellen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        assert_eq!(h.state().session.error, None);
        let mix = song(&h, "Mix 1").clone();
        // Twice 20 s with two bars of 2 s together, less incomplete bars.
        assert!((32.0..37.0).contains(&mix.duration_s), "{}", mix.duration_s);
        let start = mix.duration_s - 20.0;
        let map = mix.tempo_map.as_ref().unwrap();
        let cue_s = map.time_at(mix.cues[0].start_beat);
        assert!(cue_s > start && cue_s < start + 8.0, "{cue_s}");

        // The cue gets longer in the song and then in the mix.
        let mut cue = song(&h, "B").cues[0].clone();
        cue.length_beats = 6.0;
        h.state_mut()
            .session
            .execute(Command::PutCue { song: b, cue });
        let load = core_model::ShowAction::Load { song: b };
        h.state_mut().mixes.open = false;
        let (player, _output) = audio_engine::AudioPlayer::manual(48_000);
        h.state().session.control().rig.player = Some(player);
        h.state_mut().session.act(&load);
        h.run_steps(3);
        click(&mut h, "Cues in Mixe übernehmen");
        click(&mut h, "In „Mix 1“");
        assert_eq!(song(&h, "Mix 1").cues[0].length_beats, 6.0);

        // Changed, with a cue of its own that has to stay.
        let own = core_model::LaserCue::new(shape, 1.0, 1.0);
        let put = Command::PutCue {
            song: mix.id,
            cue: own.clone(),
        };
        h.state_mut().session.execute(put);
        h.state_mut().edit_mix(mix.id);
        h.run_steps(2);
        assert_eq!(h.state().mixes.rows.len(), 2);
        assert_eq!(h.state().mixes.rows[1].overlap, 8.0);
        click(&mut h, "Mix neu rechnen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        let again = song(&h, "Mix 1");
        assert_eq!(again.id, mix.id);
        assert_eq!(again.duration_s, mix.duration_s);
        assert_eq!(again.cues.len(), 2);
        assert!(again.cues.contains(&own));
        assert_ne!(again.audio_file, mix.audio_file);

        // A new one in the finished mix stays, first with the same recipe and then
        // with a longer transition.
        let map = again.tempo_map.clone().unwrap();
        let one = 40.0;
        let mut edited = again.with_grid(map.with_new_one(map.time_at(one)).unwrap(), true);
        edited.artist = "DJ Test".into();
        let put = Command::PutSong(Box::new(edited.clone()));
        h.state_mut().session.execute(put);
        click(&mut h, "Mix neu rechnen");
        // Entered while it is being computed, which is not too late either.
        edited.timecode_start_s = Some(3600.0);
        let put = Command::PutSong(Box::new(edited.clone()));
        h.state_mut().session.execute(put);
        wait(&mut h, |app| app.session.mix_progress().is_none());
        let same = song(&h, "Mix 1");
        assert_ne!(same.audio_file, edited.audio_file);
        assert_eq!(same.tempo_map, edited.tempo_map);
        assert_eq!(same.artist, "DJ Test");
        assert_eq!(same.timecode_start_s, Some(3600.0));
        let own_cue = |mix: &Song| mix.cues.iter().find(|c| c.id == own.id).cloned();
        assert_eq!(own_cue(same), Some(own.clone()));
        let before = same.clone();
        h.state_mut().mixes.rows[1].overlap = 12.0;
        h.run_steps(2);
        click(&mut h, "Mix neu rechnen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        let longer = song(&h, "Mix 1");
        let meters = longer.tempo_map.as_ref().unwrap().meters();
        assert_eq!(meters[1].beat, one - 4.0);
        h.state_mut().session.undo();
        assert_eq!(*song(&h, "Mix 1"), before);
        let again = song(&h, "Mix 1");

        // The old file goes with the next start, the new one stays.
        let (old, new) = (mix.audio_file, again.audio_file.clone());
        h.state_mut().session = Session::unsaved("Test.");
        assert!(old.exists());
        h.state_mut().session = Session::open(&dir.path().join("library.sqlite"));
        assert!(!old.exists() && new.exists());
    }

    #[test]
    fn mixes_have_their_own_place_and_can_be_mixed() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness();
        h.state_mut().session = Session::open(&dir.path().join("library.sqlite"));
        let files: Vec<_> = ["A.wav", "B.wav", "Fertig.wav"]
            .map(|n| dir.path().join(n))
            .into();
        files.iter().for_each(|f| write_clicks(f));
        h.state_mut().session.import(files);
        wait(&mut h, |app| {
            let songs = &app.session.project().songs;
            songs.len() == 3 && app.session.analyses_left() == 0
        });
        h.run_steps(2);
        assert!(h.query_by_label("Songs (3)").is_some());
        assert!(h.query_by_label("Noch keine Mixe").is_some());
        // A finished mix that was imported as a file.
        let role = egui::accesskit::Role::Button;
        h.get_by_role_and_label(role, "Fertig").click_secondary();
        h.run_steps(3);
        click(&mut h, "Zu den Mixen verschieben");
        assert!(h.query_by_label("Songs (2)").is_some());
        assert!(h.query_by_label("Mixe (1)").is_some());

        let make = |h: &mut Harness<'_, App>, titles: [&str; 2], button| {
            for title in titles {
                h.get_by_value("+ Song oder Mix hinzufügen").click();
                h.run_steps(3);
                // The list lies over the window and comes last.
                let entries = h.get_all_by_role_and_label(role, title);
                entries.last().unwrap().click();
                h.run_steps(3);
            }
            click(h, button);
            wait(h, |app| app.session.mix_progress().is_none());
            assert_eq!(h.state().session.error, None);
        };
        click(&mut h, "+ Mix erstellen");
        make(&mut h, ["A", "B"], "Mix erstellen");
        h.state_mut().mixes.title = "Großer Mix".into();
        h.state_mut().mixes.edits = None;
        h.state_mut().mixes.rows.clear();
        h.run_steps(2);
        make(&mut h, ["Mix 1", "A"], "Mix erstellen");
        h.run_steps(2);
        assert!(h.query_by_label("Mixe (3)").is_some());
        let (inner, outer) = (song(&h, "Mix 1").clone(), song(&h, "Großer Mix").clone());
        assert!(outer.duration_s > inner.duration_s + 5.0);
        assert!(h.state().session.project().plays(outer.id, inner.id));

        // The inner mix is not offered what contains it.
        h.state_mut().edit_mix(inner.id);
        let offered = |h: &Harness<'_, App>| -> Vec<String> {
            let songs = h.state().mixable().flat_map(|(_, songs)| songs);
            songs.map(|(song, _)| song.title.clone()).collect()
        };
        assert_eq!(offered(&h), ["A", "B", "Fertig"]);
        // It gets shorter. The one around it follows as soon as it is changed.
        h.state_mut().mixes.rows[1].to = 16.0;
        h.run_steps(2);
        click(&mut h, "Mix neu rechnen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        assert_eq!(h.state().session.error, None);
        h.state_mut().edit_mix(outer.id);
        h.run_steps(2);
        click(&mut h, "Mix neu rechnen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        assert_eq!(h.state().session.error, None);
        let lost = inner.duration_s - song(&h, "Mix 1").duration_s;
        let less = outer.duration_s - song(&h, "Großer Mix").duration_s;
        assert!(lost > 5.0 && (lost - less).abs() < 2.1, "{lost} {less}");

        // Moved by hand, it stays there when it is computed again.
        let mut moved = song(&h, "Mix 1").clone();
        moved.shelf = Some(Shelf::Songs);
        let put = Command::PutSong(Box::new(moved));
        h.state_mut().session.execute(put);
        h.state_mut().edit_mix(inner.id);
        h.run_steps(2);
        click(&mut h, "Mix neu rechnen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        assert_eq!(song(&h, "Mix 1").shelf, Some(Shelf::Songs));
    }
}
