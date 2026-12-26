//! The songs of a mix as tracks below each other, on a common time axis.

use core_model::{Mix, PlacedLayer, Stem, StemSet, TempoMap, curve_at};
use eframe::egui::{
    Color32, CornerRadius, CursorIcon, FontId, Painter, PointerButton, Rect, Response, Sense,
    Stroke, StrokeKind, Ui, Vec2, pos2,
};

use crate::analysis::Loudness;
use crate::mix_cuts::{Piece, Places, moved_layer};
use crate::mixes::{Held, MixWindow, Part, Row, moved};
use crate::stems::draw_moment;
use crate::timeline::{PLAYHEAD, View, draw_bars};

pub const LANE: f32 = 104.0;
pub const RULER: f32 = 18.0;
/// How far from its end a song can be taken to trim it.
const EDGE: f32 = 8.0;
const GAP: f32 = 3.0;
const COLOURS: [Color32; 4] = [
    Color32::from_rgb(80, 140, 200),
    Color32::from_rgb(200, 130, 70),
    Color32::from_rgb(110, 170, 90),
    Color32::from_rgb(170, 110, 190),
];

/// A song of the mix with everything that is needed to draw it.
pub struct Lane<'a> {
    pub title: &'a str,
    pub map: &'a TempoMap,
    pub duration_s: f64,
    pub loudness: std::sync::Arc<Loudness>,
}

/// What there is to draw.
pub struct Tracks<'a> {
    /// The song of every row, and of everything that lies over it.
    pub rows: Vec<Lane<'a>>,
    pub layers: Vec<Vec<Lane<'a>>>,
    /// Which of them are in which track.
    pub(crate) pieces: Vec<Vec<Piece>>,
}

impl<'a> Tracks<'a> {
    fn lane(&self, piece: Piece) -> &Lane<'a> {
        match piece.layer {
            Some(layer) => &self.layers[piece.row][layer],
            None => &self.rows[piece.row],
        }
    }
}

/// The mix as it is planned at the moment.
pub struct Plan {
    pub mix: Mix,
    pub map: TempoMap,
    /// First beat of every song in the mix.
    pub starts: Vec<f64>,
}

impl Plan {
    fn ends(&self, part: usize) -> f64 {
        self.starts[part] + self.mix.parts[part].length_beats
    }

    /// Where a layer is heard.
    fn layer(&self, row: usize, layer: usize) -> Option<PlacedLayer<'_>> {
        let before = self.mix.parts[..row].iter().map(|p| p.layers.len());
        let index = before.sum::<usize>() + layer;
        self.mix.placed_layers(&self.starts).into_iter().nth(index)
    }

    /// First and last beat in the mix.
    fn range(&self, piece: Piece) -> (f64, f64) {
        match piece.layer {
            Some(layer) => {
                let placed = self.layer(piece.row, layer);
                placed.map_or((0.0, 0.0), |p| (p.start, p.end))
            }
            None => (self.starts[piece.row], self.ends(piece.row)),
        }
    }

    pub fn duration_s(&self) -> f64 {
        let last = self.starts.len().saturating_sub(1);
        self.map.time_at(self.ends(last))
    }
}

/// What part of the mix is visible. Without a zoom it is all of it.
#[derive(Default)]
pub struct Window {
    zoom: Option<(f64, f64)>,
}

impl Window {
    /// First visible second, and how many there are.
    fn range(&self, duration_s: f64) -> (f64, f64) {
        // A little space at the end, to take hold of the last song there.
        self.zoom.unwrap_or((0.0, duration_s * 1.03))
    }

    pub fn show_all(&mut self) {
        self.zoom = None;
    }

    /// `part`: what stays in place, from 0 at the left to 1 at the right.
    pub fn zoom(&mut self, factor: f64, part: f64, duration_s: f64) {
        let (from, span) = self.range(duration_s);
        let new = (span / factor).clamp(2.0, duration_s * 1.03);
        self.set(from + part * (span - new), new, duration_s);
    }

    fn scroll(&mut self, seconds: f64, duration_s: f64) {
        let (from, span) = self.range(duration_s);
        self.set(from + seconds, span, duration_s);
    }

    fn set(&mut self, from: f64, span: f64, duration_s: f64) {
        let most = (duration_s * 1.03 - span).max(0.0);
        self.zoom = Some((from.clamp(0.0, most), span));
    }
}

impl MixWindow {
    /// Draws all tracks into the space beside their heads and lets the mouse move
    /// and trim them.
    pub fn lanes(&mut self, ui: &mut Ui, area: Rect, plan: &Plan, tracks: &Tracks) {
        self.area = area;
        let duration_s = plan.duration_s();
        let (from_s, span_s) = self.window.range(duration_s);
        let view = View {
            rect: area,
            from_s,
            to_s: from_s + span_s,
        };
        let response = ui.interact(
            area,
            ui.scope_id().with("mix lanes"),
            Sense::click_and_drag(),
        );
        self.drag(ui, &response, &view, plan, tracks);
        self.navigate(&response, span_s, duration_s);

        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0.0, Color32::BLACK);
        for (track, pieces) in tracks.pieces.iter().enumerate() {
            let row = lane_rect(area, track);
            painter.rect_filled(row, 0.0, Color32::from_gray(18));
            let colour = COLOURS[track % COLOURS.len()];
            for piece in pieces {
                let selected = self.selected == Some(*piece);
                let lane = tracks.lane(*piece);
                draw_song(&painter, &view, row, plan, *piece, lane, (colour, selected));
            }
        }
        draw_bars(&painter, &view, &plan.map, duration_s);
        let cursor = view.x(self.cursor_s);
        painter.vline(cursor, area.y_range(), Stroke::new(2.0, PLAYHEAD));
    }

    fn drag(&mut self, ui: &Ui, response: &Response, view: &View, plan: &Plan, tracks: &Tracks) {
        let lanes = &tracks.rows;
        let hit = |at: eframe::egui::Pos2| {
            let pieces = tracks.pieces.iter().enumerate();
            let pieces = pieces.flat_map(|(track, all)| all.iter().map(move |p| (track, *p)));
            let hit = |(track, piece)| {
                let rect = song_rect(view, lane_rect(view.rect, track), plan, piece);
                let near = rect.expand2(Vec2::new(EDGE / 2.0, 0.0));
                if !near.contains(at) {
                    return None;
                }
                // Short songs still have a middle.
                let edge = EDGE.min(rect.width() / 4.0);
                let kind = match at.x {
                    x if x < rect.left() + edge => Part::Start,
                    x if x > rect.right() - edge => Part::End,
                    _ => Part::Middle,
                };
                Some((piece, kind, rect.contains(at)))
            };
            let hits: Vec<_> = pieces.filter_map(hit).collect();
            // At a cut the edges of both pieces are near.
            let inside = hits.iter().find(|h| h.2).or(hits.first());
            inside.map(|(piece, kind, _)| (*piece, *kind))
        };
        let kind = match (&self.held, response.hover_pos()) {
            (Some(held), _) => Some(held.part),
            (None, Some(at)) => hit(at).map(|h| h.1),
            _ => None,
        };
        match kind {
            Some(Part::Start | Part::End) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
            Some(Part::Middle) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
            None => {}
        }
        if response.clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            self.selected = hit(at).map(|h| h.0);
            self.cursor_s = view.time(at.x).clamp(0.0, plan.duration_s());
            self.jump = Some(self.cursor_s);
        }
        if response.drag_started_by(PointerButton::Primary)
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
            && let Some((piece, part)) = hit(at)
        {
            let row = piece.row;
            self.selected = Some(piece);
            let earlier = Mix::new(plan.mix.parts[..row].to_vec());
            let maps: Vec<_> = lanes[..row].iter().map(|l| l.map).collect();
            // There is nothing before the first song, which does not move anyway.
            let map_before = earlier.tempo_map(&maps);
            let from_beat = plan.mix.parts[row].from_beat;
            self.held = Some(Held {
                piece,
                part,
                from_x: at.x,
                from_beat: plan.map.beat_at(view.time(at.x)),
                map: plan.map.clone(),
                map_before: map_before.unwrap_or_else(|_| plan.map.clone()),
                origin: plan.starts[row] + lanes[row].map.next_bar_line(from_beat) - from_beat,
                song: piece.layer.map(|_| {
                    let lane = tracks.lane(piece);
                    (lane.map.clone(), lane.duration_s)
                }),
                places: Places::of(plan, lanes.iter().map(|lane| lane.map)),
                before: self.rows.clone(),
            });
            // Otherwise everything would shrink and grow under the mouse.
            self.window.zoom = Some(self.window.range(plan.duration_s()));
        }
        if let Some(held) = &self.held {
            if let Some(at) = response.interact_pointer_pos() {
                // Measured with the tempo from before, which does not change while
                // the song moves.
                let beats = held.map.beat_at(view.time(at.x)) - held.from_beat;
                let maps: Vec<_> = lanes.iter().map(|l| (l.map, l.duration_s)).collect();
                let (rows, piece) = if (at.x - held.from_x).abs() < 3.0 {
                    (held.before.clone(), held.piece)
                } else if let Some((map, duration_s)) = &held.song {
                    moved_layer(held, beats, self.snap, (map, *duration_s))
                } else {
                    (moved(held, beats, self.snap, &maps), held.piece)
                };
                self.rows = rows;
                self.selected = Some(piece);
            }
            if !response.dragged()
                && let Some(held) = self.held.take()
            {
                self.remember(held.before);
            }
        }
    }

    fn navigate(&mut self, response: &Response, span_s: f64, duration_s: f64) {
        let width = f64::from(response.rect.width());
        if let Some(at) = response.hover_pos() {
            let input = response
                .ctx
                .input(|i| (i.smooth_scroll_delta(), i.zoom_delta()));
            let (scroll, zoom) = (input.0, f64::from(input.1));
            if zoom != 1.0 {
                let part = f64::from(at.x - response.rect.left()) / width;
                self.window.zoom(zoom, part, duration_s);
            }
            if scroll.x != 0.0 {
                let seconds = -f64::from(scroll.x) / width * span_s;
                self.window.scroll(seconds, duration_s);
            }
        }
        if response.dragged() && self.held.is_none() {
            let seconds = -f64::from(response.drag_delta().x) / width * span_s;
            if seconds != 0.0 {
                self.window.scroll(seconds, duration_s);
            }
        }
    }
}

pub fn lane_rect(area: Rect, part: usize) -> Rect {
    let top = area.top() + RULER + part as f32 * LANE;
    Rect::from_min_max(pos2(area.left(), top), pos2(area.right(), top + LANE - GAP))
}

fn song_rect(view: &View, lane: Rect, plan: &Plan, piece: Piece) -> Rect {
    let x = |beat: f64| view.x(plan.map.time_at(beat));
    let (start, end) = plan.range(piece);
    let (left, right) = (x(start), x(end));
    Rect::from_min_max(pos2(left, lane.top()), pos2(right, lane.bottom()))
}

fn draw_song(
    painter: &Painter,
    view: &View,
    row: Rect,
    plan: &Plan,
    piece: Piece,
    lane: &Lane,
    (colour, selected): (Color32, bool),
) {
    let rect = song_rect(view, row, plan, piece);
    let visible = rect.intersect(view.rect);
    if !visible.is_positive() {
        return;
    }
    painter.rect_filled(rect, CornerRadius::same(4), colour.gamma_multiply(0.22));

    // The sound as it is heard in the mix, and above it how loud it is turned.
    let sound = row
        .shrink2(Vec2::new(0.0, 4.0))
        .with_min_y(row.top() + 20.0);
    let part = piece.row;
    let layer = piece.layer.and_then(|layer| plan.layer(part, layer));
    let (start, from_beat, pace, heard) = match &layer {
        Some(placed) => {
            let layer = placed.layer;
            (placed.start, placed.from_beat, layer.pace, layer.stems)
        }
        None => {
            let song = &plan.mix.parts[part];
            (plan.starts[part], song.from_beat, 1.0, song.stems)
        }
    };
    let song_s = |x: f32| {
        let beat = plan.map.beat_at(view.time(x)) - start;
        lane.map.time_at(from_beat + beat * pace)
    };
    let has_stems = lane.loudness.has_stems();
    let heard = if has_stems { heard } else { StemSet::ALL };
    let audible = Stem::ALL.map(|stem| f32::from(u8::from(heard.has(stem))));
    let fades = plan.mix.stem_fades(part);
    // Of the whole song, and of every stem on top of it.
    let gains = |x: f32| {
        let beat = plan.map.beat_at(view.time(x));
        if let Some(layer) = &layer {
            return (layer.gain(beat), audible);
        }
        let beat = beat - start;
        let stems = std::array::from_fn(|i| {
            let fade = curve_at(&fades[i], beat).filter(|_| has_stems);
            fade.unwrap_or(1.0) * audible[i]
        });
        (plan.mix.gain(part, beat, has_stems).rest, stems)
    };
    let half = sound.height() / 2.0;
    let mut line = Vec::new();
    let mut x = visible.left();
    let mut from_s = song_s(x);
    while x < visible.right() {
        let to_s = song_s(x + 1.0);
        let (gain, stems) = gains(x);
        let place = (x, sound.center().y, half);
        let moment = (from_s, to_s);
        draw_moment(
            painter,
            place,
            &lane.loudness,
            moment,
            |stem| gain * stems[stem as usize],
            colour,
        );
        line.push(pos2(x, sound.bottom() - gain.min(1.0) * sound.height()));
        from_s = to_s;
        x += 1.0;
    }
    painter.line(line, Stroke::new(1.5, Color32::from_white_alpha(150)));

    let title = painter.with_clip_rect(visible.intersect(painter.clip_rect()));
    title.text(
        pos2(visible.left() + 6.0, row.top() + 3.0),
        eframe::egui::Align2::LEFT_TOP,
        lane.title,
        FontId::proportional(12.0),
        Color32::WHITE,
    );
    let frame = if selected {
        Stroke::new(2.0, Color32::WHITE)
    } else {
        Stroke::new(1.0, colour)
    };
    painter.rect_stroke(rect, CornerRadius::same(4), frame, StrokeKind::Inside);
}

/// Whether the songs fit together: transitions no longer than the songs.
pub fn fits(rows: &[Row], maps: &[(&TempoMap, f64)]) -> bool {
    let parts = rows.iter().zip(maps).enumerate();
    let parts = parts.map(|(i, (row, (map, _)))| row.part(map, i == 0));
    Mix::new(parts.collect()).validate().is_ok()
}
