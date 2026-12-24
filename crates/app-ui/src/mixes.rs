//! Window for playing several songs into each other.

use core_model::{Command, Mix, MixPart, ModelError, Song, SongId, TempoMap};
use eframe::egui::{self, Button, ComboBox, DragValue, Grid, ProgressBar, Ui};

use crate::player::clock;
use crate::ui::App;

const DEFAULT_OVERLAP: i64 = 8;

#[derive(Default)]
pub struct MixWindow {
    open: bool,
    title: String,
    rows: Vec<Row>,
    /// The mix being changed, otherwise a new one is made.
    edits: Option<SongId>,
}

/// Bars count from 1, and the last one belongs to it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Row {
    song: SongId,
    from_bar: i64,
    to_bar: i64,
    overlap_bars: i64,
}

fn bar(map: &TempoMap) -> f64 {
    map.meters()[0].beats_per_bar()
}

/// Number of whole bars in a song, after its pick-up.
fn bars(song: &Song, map: &TempoMap) -> i64 {
    let beats = map.beat_at(song.duration_s) - map.meters()[0].beat;
    ((beats / bar(map) + 0.05).floor() as i64).max(1)
}

impl Row {
    fn whole(song: &Song, map: &TempoMap) -> Self {
        Self {
            song: song.id,
            from_bar: 1,
            to_bar: bars(song, map),
            overlap_bars: DEFAULT_OVERLAP,
        }
    }

    fn from_part(part: &MixPart, map: &TempoMap) -> Self {
        let (origin, bar) = (map.meters()[0].beat, bar(map));
        let line = |beat: f64| ((beat - origin) / bar).round() as i64;
        Self {
            song: part.song,
            // The pick-up of the first song counts to its first bar.
            from_bar: line(part.from_beat).max(0) + 1,
            to_bar: line(part.from_beat + part.length_beats),
            overlap_bars: (part.overlap_beats / bar).round() as i64,
        }
    }

    fn part(&self, map: &TempoMap, is_first: bool) -> MixPart {
        let (origin, bar) = (map.meters()[0].beat, bar(map));
        let from_beat = if is_first && self.from_bar == 1 {
            map.beat_at(0.0).min(origin)
        } else {
            origin + (self.from_bar - 1) as f64 * bar
        };
        MixPart {
            song: self.song,
            from_beat,
            length_beats: origin + self.to_bar as f64 * bar - from_beat,
            overlap_beats: if is_first {
                0.0
            } else {
                self.overlap_bars as f64 * bar
            },
        }
    }
}

enum Edit {
    Up(usize),
    Remove(usize),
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

    pub(crate) fn edit_mix(&mut self, id: SongId) {
        let songs = &self.session.project().songs;
        let Some((song, mix)) = songs.get(&id).and_then(|s| Some((s, s.mix.as_ref()?))) else {
            return;
        };
        let row = |part: &MixPart| {
            let map = songs.get(&part.song)?.tempo_map.as_ref()?;
            Some(Row::from_part(part, map))
        };
        let rows: Vec<_> = mix.parts.iter().filter_map(row).collect();
        let missing = mix.parts.len() - rows.len();
        self.mixes = MixWindow {
            open: true,
            title: song.title.clone(),
            rows,
            edits: Some(id),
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
        });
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
        egui::Window::new("Mix")
            .open(&mut open)
            .default_width(560.0)
            .default_pos([240.0, top + 10.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| self.mix_form(ui));
        // Saving closes it as well.
        self.mixes.open &= open;
    }

    fn mix_form(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let label = ui.label("Titel");
            ui.text_edit_singleline(&mut self.mixes.title)
                .labelled_by(label.id);
        });
        ui.add_space(6.0);
        self.mix_rows(ui);
        self.add_song(ui);
        ui.separator();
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
        if self.mixes.rows.is_empty() {
            ui.weak("Songs brauchen ein erkanntes Tempo, um hier zu erscheinen.");
            return;
        }
        let planned = self.planned_mix();
        match &planned {
            Ok((_, map, end)) => {
                let length = clock(map.time_at(*end));
                ui.label(format!("Länge {length}"));
            }
            Err(_) => {
                let text = "Ein Übergang ist länger als der Song daneben.";
                ui.colored_label(ui.visuals().warn_fg_color, text);
            }
        }
        ui.weak(
            "Jeder Song behält sein Tempo, im Übergang gleitet es zum nächsten. Laser-Cues werden \
             übernommen, eigene Cues im Mix bleiben.",
        );
        let text = if self.mixes.edits.is_some() {
            "Mix neu rechnen"
        } else {
            "Mix erstellen"
        };
        let ready = planned.is_ok() && !self.mixes.title.trim().is_empty();
        if ui.add_enabled(ready, Button::new(text)).clicked()
            && let Ok((mix, map, _)) = planned
        {
            let title = self.mixes.title.trim().to_owned();
            self.session.render_mix(title, mix, map, self.mixes.edits);
        }
    }

    /// The mix, its tempo and its last beat.
    fn planned_mix(&self) -> Result<(Mix, TempoMap, f64), ModelError> {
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
        };
        let tempo_map = mix.tempo_map(&maps)?;
        let last = mix.parts.last().map_or(0.0, |p| p.length_beats);
        let end = mix.starts(&maps).last().map_or(0.0, |start| start + last);
        Ok((mix, tempo_map, end))
    }

    fn mix_rows(&mut self, ui: &mut Ui) {
        let songs = &self.session.project().songs;
        // Without song or tempo there is nothing to play.
        self.mixes
            .rows
            .retain(|row| songs.get(&row.song).is_some_and(|s| s.tempo_map.is_some()));
        if self.mixes.rows.is_empty() {
            return;
        }
        let mut edit = None;
        Grid::new("mix").striped(true).show(ui, |ui| {
            for head in ["Song", "Tempo", "Von Takt", "Bis Takt", "Übergang", ""] {
                ui.strong(head);
            }
            ui.end_row();
            for (i, row) in self.mixes.rows.iter_mut().enumerate() {
                let song = &songs[&row.song];
                let Some(map) = &song.tempo_map else { continue };
                ui.label(&song.title);
                ui.label(format!("{:.1}", map.bpm_at(song.duration_s / 2.0)));
                let last = bars(song, map).max(row.to_bar);
                ui.add(DragValue::new(&mut row.from_bar).range(1..=row.to_bar));
                ui.add(DragValue::new(&mut row.to_bar).range(row.from_bar..=last));
                if i == 0 {
                    ui.label("");
                } else {
                    let field = DragValue::new(&mut row.overlap_bars)
                        .range(0..=128)
                        .suffix(" Takte");
                    ui.add(field)
                        .on_hover_text("So lange läuft er zusammen mit dem Song davor");
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(i > 0, Button::new("Nach oben")).clicked() {
                        edit = Some(Edit::Up(i));
                    }
                    if ui.button("Entfernen").clicked() {
                        edit = Some(Edit::Remove(i));
                    }
                });
                ui.end_row();
            }
        });
        match edit {
            Some(Edit::Up(i)) => self.mixes.rows.swap(i, i - 1),
            Some(Edit::Remove(i)) => drop(self.mixes.rows.remove(i)),
            None => {}
        }
    }

    fn add_song(&mut self, ui: &mut Ui) {
        let songs = self.session.project().songs.values();
        // A mix within a mix would follow no change of its songs.
        let mut songs: Vec<_> = songs
            .filter(|s| s.mix.is_none())
            .filter_map(|s| Some((s, s.tempo_map.as_ref()?)))
            .collect();
        songs.sort_by(|a, b| a.0.title.cmp(&b.0.title));
        ComboBox::from_id_salt("add to mix")
            .selected_text("+ Song hinzufügen")
            .width(200.0)
            .show_ui(ui, |ui| {
                for (song, map) in songs {
                    if ui.selectable_label(false, &song.title).clicked() {
                        let mut row = Row::whole(song, map);
                        // Short songs get by with a shorter transition.
                        let before = self
                            .mixes
                            .rows
                            .last()
                            .map_or(row.to_bar, |r| r.to_bar - r.from_bar + 1);
                        row.overlap_bars = DEFAULT_OVERLAP.min(before / 2).min(row.to_bar / 2);
                        self.mixes.rows.push(row);
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;

    use super::*;
    use crate::session::Session;
    use crate::timeline::tests::{wait, write_clicks};
    use crate::ui::tests::{click, harness};

    fn song<'a>(h: &'a Harness<'_, App>, title: &str) -> &'a Song {
        let mut songs = h.state().session.project().songs.values();
        songs.find(|s| s.title == title).unwrap()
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
                overlap_bars: 2,
                ..row
            });
            h.run_steps(2);
        }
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
        assert_eq!(h.state().mixes.rows[1].overlap_bars, 2);
        click(&mut h, "Mix neu rechnen");
        wait(&mut h, |app| app.session.mix_progress().is_none());
        let again = song(&h, "Mix 1");
        assert_eq!(again.id, mix.id);
        assert_eq!(again.duration_s, mix.duration_s);
        assert_eq!(again.cues.len(), 2);
        assert!(again.cues.contains(&own));
        assert_ne!(again.audio_file, mix.audio_file);

        // The old file goes with the next start, the new one stays.
        let (old, new) = (mix.audio_file, again.audio_file.clone());
        h.state_mut().session = Session::unsaved("Test.");
        assert!(old.exists());
        h.state_mut().session = Session::open(&dir.path().join("library.sqlite"));
        assert!(!old.exists() && new.exists());
    }
}
