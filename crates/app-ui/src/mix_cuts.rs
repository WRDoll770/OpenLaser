//! Cutting, copying and laying pieces over each other in the mix window.

use core_model::{MixLayer, MixPart, StemSet, TempoMap};
use eframe::egui::{Button, Context, Event, Key, Modifiers, Ui};

use crate::mix_lanes::{Plan, fits};
use crate::mixes::{Bars, Held, Part, Row, Snap, song_end};
use crate::ui::App;

/// Beats closer than this are the same.
const LITTLE: f64 = 1e-6;
/// No piece is shorter, in beats.
const SHORTEST: f64 = 1.0;
const SHORTEST_LAYER: f64 = 0.25;

/// A piece in the window: a row, or one of the layers above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Piece {
    pub row: usize,
    pub layer: Option<usize>,
}

/// What has been copied.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Copied {
    Row(Row),
    Layer(MixLayer),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Cut {
    Split,
    TakeOut,
    Copy,
    Paste,
    LayOver,
    Duplicate,
    Remove,
}

/// Where the rows lie in the mix.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Places {
    starts: Vec<f64>,
    ends: Vec<f64>,
    /// From beats of the song to beats of the mix.
    shifts: Vec<f64>,
    /// First bar lines of the songs, from which rows count.
    origins: Vec<f64>,
}

type Result<T> = std::result::Result<T, &'static str>;

const IN_TRANSITION: &str = "Hier spielen zwei Songs zusammen. Schneiden und einfügen geht nur \
                             außerhalb eines Übergangs.";

impl Places {
    pub fn of<'a>(plan: &Plan, maps: impl Iterator<Item = &'a TempoMap>) -> Self {
        let parts = plan.mix.parts.iter().zip(&plan.starts);
        Self {
            starts: plan.starts.clone(),
            ends: parts.clone().map(|(p, s)| s + p.length_beats).collect(),
            shifts: parts.map(|(p, s)| s - p.from_beat).collect(),
            origins: maps.map(|map| map.meters()[0].beat).collect(),
        }
    }

    /// The song that began last at a beat of the mix.
    fn row_at(&self, beat: f64) -> usize {
        let begun = self.starts.partition_point(|s| *s <= beat + LITTLE);
        begun.saturating_sub(1)
    }

    fn layer(&self, row: usize, layer: &MixLayer) -> (f64, f64) {
        let start = layer.at_beat + self.shifts[row];
        (start, start + layer.length_beats)
    }

    fn end(&self) -> f64 {
        self.ends.iter().copied().fold(0.0, f64::max)
    }

    /// Lays a piece over the song that plays at a beat of the mix.
    fn lay(&self, rows: &mut [Row], mut layer: MixLayer, beat: f64) -> Piece {
        let row = self.row_at(beat);
        layer.at_beat = beat - self.shifts[row];
        rows[row].layers.push(layer);
        let layer = Some(rows[row].layers.len() - 1);
        Piece { row, layer }
    }
}

/// Cuts the chosen piece at a beat of the mix, or the song below if it does not
/// lie there. The part behind the cut is chosen then.
fn split(rows: &mut Vec<Row>, places: &Places, piece: Option<Piece>, beat: f64) -> Result<Piece> {
    if let Some(Piece {
        row,
        layer: Some(index),
    }) = piece
    {
        let layer = &mut rows[row].layers[index];
        let (start, end) = places.layer(row, layer);
        if beat - start >= SHORTEST_LAYER - LITTLE && end - beat >= SHORTEST_LAYER - LITTLE {
            let mut rest = layer.clone();
            layer.length_beats = beat - start;
            rest.at_beat += beat - start;
            rest.from_beat += (beat - start) * layer.pace;
            rest.length_beats = end - beat;
            rows[row].layers.insert(index + 1, rest);
            let layer = Some(index + 1);
            return Ok(Piece { row, layer });
        }
    }
    let chosen = piece.map(|piece| piece.row);
    let inside = |row: &usize| beat > places.starts[*row] && beat < places.ends[*row];
    let row = chosen.filter(inside).unwrap_or_else(|| places.row_at(beat));
    let place = beat - places.shifts[row] - places.origins[row];
    let next = rows.get(row + 1).map_or(0.0, |next| next.overlap);
    let first = &mut rows[row];
    let before = if row > 0 { first.overlap } else { 0.0 };
    if place - first.from < SHORTEST - LITTLE || first.to - place < SHORTEST - LITTLE {
        return Err("Dort beginnt oder endet das Stück schon.");
    }
    if place < first.from + before - LITTLE || place > first.to - next + LITTLE {
        return Err(IN_TRANSITION);
    }
    let mut rest = Row {
        from: place,
        overlap: 0.0,
        by_stems: false,
        ..first.clone()
    };
    first.to = place;
    // Each layer stays with the music it begins on.
    let cut = place + places.origins[row];
    first.layers.retain(|layer| layer.at_beat < cut - LITTLE);
    rest.layers.retain(|layer| layer.at_beat >= cut - LITTLE);
    rows.insert(row + 1, rest);
    Ok(Piece {
        row: row + 1,
        layer: None,
    })
}

/// Puts a piece into the row of songs. Everything after it moves back.
fn insert(rows: &mut Vec<Row>, places: &Places, row: &Row, beat: f64) -> Result<Piece> {
    let row = Row {
        overlap: 0.0,
        by_stems: false,
        ..row.clone()
    };
    let near = |a: f64| (a - beat).abs() < SHORTEST / 2.0;
    let index = if near(places.end()) || beat > places.end() {
        rows.len()
    } else if let Some(index) = places.starts.iter().position(|s| near(*s)) {
        if index > 0 && rows[index].overlap > 0.0 {
            return Err(IN_TRANSITION);
        }
        index
    } else {
        let here = Piece {
            row: places.row_at(beat),
            layer: None,
        };
        split(rows, places, Some(here), beat)?.row
    };
    rows.insert(index, row);
    if let Some(next) = rows.get_mut(index + 1).filter(|_| index == 0) {
        // It was the first one, for which these mean nothing.
        (next.overlap, next.by_stems) = (0.0, false);
    }
    Ok(Piece {
        row: index,
        layer: None,
    })
}

fn duplicate(rows: &mut Vec<Row>, piece: Piece) -> Piece {
    let Piece { row, layer } = piece;
    if let Some(index) = layer {
        let mut copy = rows[row].layers[index].clone();
        copy.at_beat += copy.length_beats;
        rows[row].layers.insert(index + 1, copy);
        let layer = Some(index + 1);
        return Piece { row, layer };
    }
    let copy = Row {
        overlap: 0.0,
        by_stems: false,
        ..rows[row].clone()
    };
    rows.insert(row + 1, copy);
    Piece {
        row: row + 1,
        layer: None,
    }
}

pub(crate) fn remove(rows: &mut Vec<Row>, piece: Piece) {
    match piece.layer {
        Some(layer) => drop(rows[piece.row].layers.remove(layer)),
        None => {
            rows.remove(piece.row);
            if piece.row == 0
                && let Some(first) = rows.first_mut()
            {
                (first.overlap, first.by_stems) = (0.0, false);
            }
        }
    }
}

/// A piece of a song as one that lies over others.
fn as_layer(copied: &Copied, origin: f64) -> MixLayer {
    match copied {
        Copied::Layer(layer) => layer.clone(),
        Copied::Row(row) => MixLayer {
            song: row.song,
            at_beat: 0.0,
            from_beat: origin + row.from,
            length_beats: row.to - row.from,
            pace: 1.0,
            volume: row.volume as f32 / 100.0,
            stems: row.stems,
            fade_beats: 0.0,
        },
    }
}

/// The rows after pulling at a layer by some beats, and which one it is then.
/// `song`: grid and length of its own song.
pub(crate) fn moved_layer(
    held: &Held,
    beats: f64,
    snap: Snap,
    (map, duration_s): (&TempoMap, f64),
) -> (Vec<Row>, Piece) {
    let mut rows = held.before.clone();
    let piece = held.piece;
    let (places, row) = (&held.places, piece.row);
    let Some(layer) = piece.layer.and_then(|i| rows[row].layers.get(i)) else {
        return (rows, piece);
    };
    let mut layer = layer.clone();
    let (start, end) = places.layer(row, &layer);
    let bars = Bars::of_mix(&held.map);
    let first = places.starts[0];
    let mut now = piece;
    match held.part {
        Part::Middle => {
            let most = places.end() - SHORTEST_LAYER;
            if let Some(new) = snap.within(start + beats, bars, first, most) {
                rows[row].layers.remove(piece.layer.unwrap_or_default());
                now = places.lay(&mut rows, layer, new);
            }
            return (rows, now);
        }
        Part::Start => {
            let origin = map.meters()[0].beat.min(map.beat_at(0.0));
            let least = start - (layer.from_beat - origin).max(0.0) / layer.pace;
            let most = end - SHORTEST_LAYER;
            if let Some(new) = snap.within(start + beats, bars, least.max(first), most) {
                layer.at_beat += new - start;
                layer.from_beat += (new - start) * layer.pace;
                layer.length_beats = end - new;
            }
        }
        Part::End => {
            let left = song_end(duration_s, map) + map.meters()[0].beat - layer.from_beat;
            let most = (start + left / layer.pace).max(end);
            let least = start + SHORTEST_LAYER;
            if let Some(new) = snap.within(end + beats, bars, least, most) {
                layer.length_beats = new - start;
            }
        }
    }
    if let Some(index) = piece.layer {
        rows[row].layers[index] = layer;
    }
    (rows, now)
}

/// Which pieces share a track. A song that was cut stays in one, and what lies over
/// it comes right below.
pub(crate) fn tracks(rows: &[Row]) -> Vec<Vec<Piece>> {
    let mut tracks: Vec<Vec<Piece>> = Vec::new();
    let mut row = 0;
    while row < rows.len() {
        let goes_on = |next: &&Row| next.song == rows[row].song && next.overlap == 0.0;
        let count = 1 + rows[row + 1..].iter().take_while(goes_on).count();
        let run = row..row + count;
        tracks.push(run.clone().map(|row| Piece { row, layer: None }).collect());
        let above = tracks.len();
        // Beats since the start of the run up to which each track is taken.
        let mut taken: Vec<f64> = Vec::new();
        let mut before = 0.0;
        for row in run {
            let mut layers: Vec<_> = rows[row].layers.iter().enumerate().collect();
            layers.sort_by(|a, b| a.1.at_beat.total_cmp(&b.1.at_beat));
            for (index, layer) in layers {
                let start = before + layer.at_beat - rows[row].from;
                let song = |track: &[Piece]| {
                    let Piece { row, layer } = track[0];
                    layer.map(|layer| rows[row].layers[layer].song)
                };
                let free = (0..taken.len()).find(|i| {
                    taken[*i] <= start + LITTLE && song(&tracks[above + i]) == Some(layer.song)
                });
                let track = free.unwrap_or_else(|| {
                    tracks.push(Vec::new());
                    taken.push(0.0);
                    taken.len() - 1
                });
                taken[track] = start + layer.length_beats;
                let layer = Some(index);
                tracks[above + track].push(Piece { row, layer });
            }
            before += rows[row].to - rows[row].from;
        }
        row += count;
    }
    tracks
}

impl App {
    /// The keys for these, while no text is being typed.
    pub(crate) fn mix_keys(&mut self, ctx: &Context) {
        if !self.mixes.is_open() {
            return;
        }
        let chosen = self.mixes.selected.is_some();
        let wanted = ctx.input_mut(|input| {
            let mut wanted = None;
            input.events.retain(|event| {
                let cut = match event {
                    Event::Copy if chosen => Cut::Copy,
                    Event::Cut if chosen => Cut::TakeOut,
                    Event::Paste(_) => Cut::Paste,
                    _ => return true,
                };
                wanted = Some(cut);
                false
            });
            // With Shift first, because the plain shortcut would match as well.
            let command = Modifiers::COMMAND;
            for (modifiers, key, cut) in [
                (command | Modifiers::SHIFT, Key::V, Cut::LayOver),
                (command, Key::D, Cut::Duplicate),
                (command, Key::E, Cut::Split),
                (Modifiers::NONE, Key::Delete, Cut::Remove),
                (Modifiers::NONE, Key::Backspace, Cut::Remove),
            ] {
                let possible = chosen || matches!(cut, Cut::LayOver | Cut::Split);
                if possible && input.consume_key(modifiers, key) {
                    wanted = Some(cut);
                }
            }
            wanted
        });
        self.mixes.wanted = self.mixes.wanted.or(wanted);
    }

    pub(crate) fn cut_tools(&mut self, ui: &mut Ui) {
        let command = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Strg"
        };
        let chosen = self.mixes.selected.is_some();
        let copied = self.mixes.copied.is_some();
        for (text, cut, possible, key, hint) in [
            (
                "Teilen",
                Cut::Split,
                true,
                "E",
                "Schneidet das Stück an der roten Linie in zwei",
            ),
            (
                "Ausschneiden",
                Cut::TakeOut,
                chosen,
                "X",
                "Nimmt das gewählte Stück heraus und merkt es sich",
            ),
            (
                "Kopieren",
                Cut::Copy,
                chosen,
                "C",
                "Merkt sich das gewählte Stück",
            ),
            (
                "Einfügen",
                Cut::Paste,
                copied,
                "V",
                "Setzt es an der roten Linie ein. Alles danach rückt nach hinten",
            ),
            (
                "Darüberlegen",
                Cut::LayOver,
                copied,
                "Umschalt+V",
                "Legt es ab der roten Linie über den laufenden Song, etwa nur die Melodie als Teaser",
            ),
            (
                "Duplizieren",
                Cut::Duplicate,
                chosen,
                "D",
                "Setzt eine Kopie direkt dahinter",
            ),
        ] {
            let button = ui.add_enabled(possible, Button::new(text));
            let button = button
                .on_hover_text(format!("{hint}. {command}+{key}"))
                .on_disabled_hover_text(if copied || cut != Cut::Paste && cut != Cut::LayOver {
                    "Zuerst ein Stück anklicken"
                } else {
                    "Zuerst ein Stück kopieren"
                });
            if button.clicked() {
                self.mixes.wanted = Some(cut);
            }
        }
        let remove = ui.add_enabled(chosen, Button::new("Löschen"));
        if remove.on_hover_text("Entf").clicked() {
            self.mixes.wanted = Some(Cut::Remove);
        }
    }

    /// Carries out what a button or a key asked for.
    pub(crate) fn cut(&mut self, ctx: &Context, plan: &Plan) {
        let Some(cut) = self.mixes.wanted.take() else {
            return;
        };
        let songs = &self.session.project().songs;
        let map = |row: &Row| songs.get(&row.song).and_then(|s| s.tempo_map.as_ref());
        let rows = &self.mixes.rows;
        let Some(maps) = rows.iter().map(map).collect::<Option<Vec<_>>>() else {
            return;
        };
        let places = Places::of(plan, maps.iter().copied());
        if places.starts.len() != rows.len() || self.mixes.held.is_some() {
            return; // Changed in this very moment.
        }
        let piece = self.mixes.selected.filter(|piece| piece.is_in(rows));
        let bars = Bars::of_mix(&plan.map);
        let line = plan.map.beat_at(self.mixes.cursor_s);
        let beat = self.mixes.snap.nearest(line, bars);
        let beat = beat.clamp(places.starts[0], places.end());
        let before = rows.clone();
        let mut rows = before.clone();
        let copy = |piece: Piece| match piece.layer {
            Some(layer) => Copied::Layer(before[piece.row].layers[layer].clone()),
            None => Copied::Row(Row {
                // They would come along with every copy.
                layers: Vec::new(),
                ..before[piece.row].clone()
            }),
        };
        let mut copied = None;
        let result = match (cut, piece, &self.mixes.copied) {
            (Cut::Split, _, _) => split(&mut rows, &places, piece, beat).map(Some),
            (Cut::Copy, Some(piece), _) => {
                copied = Some(copy(piece));
                Ok(Some(piece))
            }
            (Cut::TakeOut | Cut::Remove, Some(piece), _) => {
                if cut == Cut::TakeOut {
                    copied = Some(copy(piece));
                }
                remove(&mut rows, piece);
                Ok(None)
            }
            (Cut::Duplicate, Some(piece), _) => Ok(Some(duplicate(&mut rows, piece))),
            (Cut::Paste, _, Some(Copied::Row(row))) => {
                insert(&mut rows, &places, row, beat).map(Some)
            }
            (Cut::Paste | Cut::LayOver, _, Some(copied)) => {
                let song = match copied {
                    Copied::Row(row) => row.song,
                    Copied::Layer(layer) => layer.song,
                };
                let map = songs.get(&song).and_then(|s| s.tempo_map.as_ref());
                let layer = as_layer(copied, map.map_or(0.0, |map| map.meters()[0].beat));
                Ok(Some(places.lay(
                    &mut rows,
                    layer,
                    beat.min(places.end() - 1.0),
                )))
            }
            _ => Ok(piece),
        };
        let selected = match result {
            Ok(selected) => selected,
            Err(why) => {
                self.session.error = Some(why.into());
                return;
            }
        };
        let grids: Vec<_> = rows.iter().filter_map(|r| Some((map(r)?, 0.0))).collect();
        if !rows.is_empty() && !fits(&rows, &grids) {
            // Two transitions may be too long for what is left between them.
            crate::mixes::shorten_transitions(&mut rows);
        }
        self.mixes.rows = rows;
        self.mixes.selected = selected;
        if let Some(copied) = copied {
            self.mixes.copied = Some(copied);
            // Without anything in the clipboard no key for inserting arrives.
            ctx.copy_text("OpenLaser".into());
        }
        self.mixes.remember(before);
    }

    /// Offers a song to be laid over the mix from the red line on.
    pub(crate) fn lay_song(&mut self, ui: &mut Ui, plan: &Plan) {
        const BARS: f64 = 8.0;
        let songs = self.session.project().songs.values();
        let songs = songs.filter(|s| s.mix.is_none());
        let mut songs: Vec<_> = songs
            .filter_map(|s| Some((s, s.tempo_map.as_ref()?)))
            .collect();
        songs.sort_by(|a, b| a.0.title.cmp(&b.0.title));
        let mut chosen = None;
        let hint = "Legt 8 Takte eines Songs ab der roten Linie über den Mix. Ist er in Stems \
                    getrennt, zuerst nur die Melodie.";
        ui.menu_button("+ Song darüberlegen", |ui| {
            for (song, map) in songs {
                if ui.button(&song.title).clicked() {
                    let bar = map.meters()[0].beats_per_bar();
                    let has_stems = self.session.stems_of(song).is_some();
                    chosen = Some(MixLayer {
                        song: song.id,
                        at_beat: 0.0,
                        from_beat: map.meters()[0].beat,
                        length_beats: (BARS * bar).min(song_end(song.duration_s, map)),
                        pace: 1.0,
                        volume: 1.0,
                        stems: if has_stems {
                            vec![core_model::Stem::Other].into()
                        } else {
                            StemSet::ALL
                        },
                        fade_beats: 0.0,
                    });
                }
            }
        })
        .response
        .on_hover_text(hint);
        if let Some(layer) = chosen {
            let old = self.mixes.copied.replace(Copied::Layer(layer));
            self.mixes.wanted = Some(Cut::LayOver);
            self.cut(ui.ctx(), plan);
            self.mixes.copied = old;
        }
    }
}

impl Piece {
    pub(crate) fn is_in(self, rows: &[Row]) -> bool {
        let row = rows.get(self.row);
        row.is_some_and(|row| self.layer.is_none_or(|layer| layer < row.layers.len()))
    }
}

/// How a piece is heard in percent, for the fields of the window.
pub(crate) fn percent(volume: &mut f32) -> eframe::egui::DragValue<'_> {
    let most = f64::from(MixPart::MAX_VOLUME * 100.0);
    eframe::egui::DragValue::from_get_set(move |new| {
        if let Some(new) = new {
            *volume = (new.round() / 100.0) as f32;
        }
        f64::from(*volume * 100.0).round()
    })
    .range(0.0..=most)
    .suffix(" %")
}

#[cfg(test)]
mod tests {
    use core_model::{Mix, SongId, Stem};

    use super::*;

    fn row(song: SongId, from: f64, to: f64, overlap: f64) -> Row {
        Row {
            song,
            from,
            to,
            overlap,
            volume: 100,
            speed: 1.0,
            by_stems: false,
            stems: StemSet::ALL,
            layers: Vec::new(),
        }
    }

    fn layer(song: SongId, at_beat: f64, from_beat: f64, length_beats: f64) -> MixLayer {
        MixLayer {
            song,
            at_beat,
            from_beat,
            length_beats,
            pace: 1.0,
            volume: 1.0,
            stems: vec![Stem::Vocals].into(),
            fade_beats: 0.0,
        }
    }

    /// Two songs of 100 s that begin on their first beat, the second at beat 168.
    fn mix() -> (Vec<Row>, TempoMap) {
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        let rows = vec![
            row(SongId::new(), 0.0, 200.0, 0.0),
            row(SongId::new(), 0.0, 200.0, 32.0),
        ];
        (rows, map)
    }

    fn places(rows: &[Row], map: &TempoMap) -> Places {
        let parts = rows.iter().enumerate();
        let mix = Mix::new(parts.map(|(i, r)| r.part(map, i == 0)).collect());
        let maps = vec![map; rows.len()];
        let plan = Plan {
            map: mix.tempo_map(&maps).unwrap(),
            starts: mix.starts(&maps),
            mix,
        };
        Places::of(&plan, maps.into_iter())
    }

    const fn at(row: usize) -> Piece {
        Piece { row, layer: None }
    }

    #[test]
    fn songs_are_cut_doubled_and_taken_out() {
        let (mut rows, map) = mix();
        let (a, b) = (rows[0].song, rows[1].song);
        let over = layer(b, 100.0, 40.0, 8.0);
        rows[0].layers = vec![layer(b, 10.0, 0.0, 8.0), over.clone()];
        let whole = places(&rows, &map).end();

        let here = places(&rows, &map);
        let new = split(&mut rows, &here, None, 64.0).unwrap();
        assert_eq!(new, at(1));
        assert_eq!((rows[0].from, rows[0].to), (0.0, 64.0));
        assert_eq!(
            (rows[1].from, rows[1].to, rows[1].overlap),
            (64.0, 200.0, 0.0)
        );
        // The transition and the layers stay where they were.
        assert_eq!((rows[2].song, rows[2].overlap), (b, 32.0));
        assert_eq!((rows[0].layers.len(), &rows[1].layers), (1, &vec![over]));
        assert_eq!(places(&rows, &map).end(), whole);

        // Not into the transition, nor where there is a cut already.
        for beat in [64.0, 64.5, 170.0, 199.0] {
            let mut same = rows.clone();
            let here = places(&rows, &map);
            assert!(split(&mut same, &here, None, beat).is_err(), "{beat}");
            assert_eq!(same, rows);
        }

        let copy = duplicate(&mut rows, at(0));
        assert_eq!((copy, rows[1].from, rows[1].to), (at(1), 0.0, 64.0));
        assert_eq!(places(&rows, &map).end(), whole + 64.0);
        remove(&mut rows, at(0));
        assert_eq!(places(&rows, &map).end(), whole);

        // Inserted in the middle, at the start and at the end.
        let piece = row(b, 20.0, 36.0, 8.0);
        for (beat, index) in [(32.0, 1), (0.0, 0), (whole, 3)] {
            let mut rows = rows.clone();
            let here = places(&rows, &map);
            let new = insert(&mut rows, &here, &piece, beat).unwrap();
            assert_eq!(new, at(index), "{beat}");
            assert_eq!((rows[index].song, rows[index].overlap), (b, 0.0));
            assert_eq!(places(&rows, &map).end(), whole + 16.0, "{beat}");
        }
        let here = places(&rows, &map);
        assert!(insert(&mut rows, &here, &piece, 180.0).is_err());
        assert_eq!(rows[0].song, a);
    }

    #[test]
    fn layers_are_laid_cut_and_moved() {
        let (mut rows, map) = mix();
        let (a, b) = (rows[0].song, rows[1].song);
        let copied = Copied::Row(row(b, 8.0, 24.0, 0.0));
        let here = places(&rows, &map);
        let piece = here.lay(&mut rows, as_layer(&copied, 0.0), 40.0);
        assert_eq!(
            piece,
            Piece {
                row: 0,
                layer: Some(0)
            }
        );
        let of = |rows: &[Row], piece: Piece| {
            let layer = &rows[piece.row].layers[piece.layer.unwrap()];
            (layer.at_beat, layer.from_beat, layer.length_beats)
        };
        assert_eq!(of(&rows, piece), (40.0, 8.0, 16.0));

        let held = |rows: &[Row], piece, part| Held {
            piece,
            part,
            from_x: 0.0,
            from_beat: 0.0,
            map: map.clone(),
            map_before: map.clone(),
            origin: 0.0,
            song: Some((map.clone(), 100.0)),
            places: places(rows, &map),
            before: rows.to_vec(),
        };
        let pull = |part, beats| {
            let held = held(&rows, piece, part);
            let (rows, piece) = moved_layer(&held, beats, Snap::Beat, (&map, 100.0));
            (piece.row, of(&rows, piece))
        };
        assert_eq!(pull(Part::Middle, 3.2), (0, (43.0, 8.0, 16.0)));
        // Over to the second song, which begins at 168.
        assert_eq!(pull(Part::Middle, 140.0), (1, (12.0, 8.0, 16.0)));
        assert_eq!(pull(Part::Middle, -99.0), (0, (0.0, 8.0, 16.0)));
        assert_eq!(pull(Part::Start, 4.0), (0, (44.0, 12.0, 12.0)));
        assert_eq!(pull(Part::Start, -20.0), (0, (32.0, 0.0, 24.0)));
        assert_eq!(pull(Part::End, 6.0), (0, (40.0, 8.0, 22.0)));
        assert_eq!(pull(Part::End, 999.0), (0, (40.0, 8.0, 192.0)));

        rows[0].layers[0].pace = 0.5;
        let here = places(&rows, &map);
        let rest = split(&mut rows, &here, Some(piece), 44.0).unwrap();
        assert_eq!(of(&rows, piece), (40.0, 8.0, 4.0));
        assert_eq!(of(&rows, rest), (44.0, 10.0, 12.0));
        let copy = duplicate(&mut rows, rest);
        assert_eq!(of(&rows, copy), (56.0, 10.0, 12.0));
        remove(&mut rows, rest);
        assert_eq!((rows[0].layers.len(), rows[0].song), (2, a));
    }

    #[test]
    fn a_cut_song_stays_in_one_track() {
        let (mut rows, map) = mix();
        let b = rows[1].song;
        let here = places(&rows, &map);
        split(&mut rows, &here, None, 64.0).unwrap();
        rows[0].layers = vec![layer(b, 0.0, 0.0, 8.0), layer(b, 60.0, 0.0, 8.0)];
        // The first one is free of the layer before, the second one is not.
        rows[1].layers = vec![layer(b, 80.0, 0.0, 8.0), layer(b, 66.0, 0.0, 8.0)];
        let over = |row, layer| Piece {
            row,
            layer: Some(layer),
        };
        let expected = [
            vec![at(0), at(1)],
            vec![over(0, 0), over(0, 1), over(1, 0)],
            vec![over(1, 1)],
            vec![at(2)],
        ];
        assert_eq!(tracks(&rows), expected);
    }
}
