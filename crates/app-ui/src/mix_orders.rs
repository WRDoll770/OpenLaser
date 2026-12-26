//! Mixes that an assistant puts together. They wait until their songs have been
//! read and are then rendered like those of the window.

use core_model::{Mix, MixLayer, Song, SongId, StemSet, TempoMap};
use mcp_server::{Arrangement, LayerSong, MixSong};
use serde_json::{Value, json};

use crate::mix_lanes::Lane;
use crate::mixes::{DEFAULT_OVERLAP, Row, bar, half, join, song_end};
use crate::session::Session;

pub struct MixOrder(Arrangement);

impl Session {
    /// Takes an order for a mix. What is wrong with it is said at once if that can
    /// be known already.
    pub(crate) fn order_mix(&mut self, order: Arrangement) -> Result<Value, String> {
        self.no_mix_under_way()?;
        let answer = json!({"song_id": order.song, "state": "in the background, see get_progress"});
        self.go_on_with(order)?;
        Ok(answer)
    }

    pub(crate) fn no_mix_under_way(&self) -> Result<(), String> {
        if self.mix.is_some() || self.mix_order.is_some() {
            return Err("another mix is being rendered, see get_progress and try again".into());
        }
        Ok(())
    }

    pub(crate) fn poll_mix_order(&mut self) {
        // The user may have started one in the meantime.
        if self.mix.is_some() {
            return;
        }
        if let Some(MixOrder(order)) = self.mix_order.take() {
            let title = order.title.clone();
            if let Err(reason) = self.go_on_with(order) {
                self.failed(format!("{title}: {reason}"));
            }
        }
    }

    fn go_on_with(&mut self, order: Arrangement) -> Result<(), String> {
        let layers = |part: &MixSong| part.layers.iter().map(|l| l.song_id).collect::<Vec<_>>();
        let mut songs: Vec<_> = order.songs.iter().flat_map(layers).collect();
        songs.extend(order.songs.iter().map(|part| part.song_id));
        songs.iter().for_each(|song| self.want_loudness(*song));
        if songs.iter().any(|song| self.is_analyzing(*song)) {
            self.mix_order = Some(MixOrder(order));
            return Ok(());
        }
        if !order.is_new && !self.project().songs.contains_key(&order.song) {
            return Err("the mix has been removed".into());
        }
        let (mix, map) = self.arrange(&order)?;
        self.render_mix(order.title, mix, map, Some(order.song));
        Ok(())
    }

    /// Works out what was left open.
    fn arrange(&self, order: &Arrangement) -> Result<(Mix, TempoMap), String> {
        let parts = &order.songs;
        let lane = |part: &MixSong| {
            let song = self.project().songs.get(&part.song_id);
            let song = song.ok_or("a song of the mix has been removed")?;
            let map = song.tempo_map.as_ref();
            Ok(Lane {
                title: &song.title,
                map: map.ok_or_else(|| {
                    format!("{} has no tempo map, no tempo was found in it", song.title)
                })?,
                duration_s: song.duration_s,
                loudness: self.loudness(song.id).unwrap_or_default(),
            })
        };
        let lanes: Vec<_> = parts.iter().map(lane).collect::<Result<_, String>>()?;
        let songs = parts
            .iter()
            .filter_map(|p| self.project().songs.get(&p.song_id));
        let rows = songs.zip(parts).zip(&lanes);
        let mut rows: Vec<_> = rows
            .map(|((song, part), lane)| row(song, part, lane.map))
            .collect::<Result<_, _>>()?;

        for (row, part) in rows.iter_mut().zip(parts) {
            row.stems = self.stems_there(part.song_id, part.stems)?;
            for layer in &part.layers {
                row.layers.push(self.layer(layer)?);
            }
        }

        let length = |row: &Row| row.to - row.from;
        for i in 1..rows.len() {
            let most = half(length(&rows[i - 1]).min(length(&rows[i])));
            let usual = (DEFAULT_OVERLAP * bar(lanes[i].map)).min(most);
            rows[i].overlap = parts[i].overlap_beats.unwrap_or(usual);
        }
        // Cuts that were asked for stay.
        let is_open = |i: &usize| {
            let (before, part) = (&parts[i - 1], &parts[*i]);
            before.to_beat.is_none()
                && part.from_beat.is_none()
                && part.overlap_beats.is_none()
                && lanes[i - 1].loudness.is_known()
                && lanes[*i].loudness.is_known()
        };
        join(&mut rows, (1..parts.len()).filter(is_open), &lanes);
        for (row, part) in rows.iter_mut().zip(parts) {
            row.by_stems = part.by_stems.unwrap_or(row.by_stems);
        }

        let parts = rows.iter().zip(&lanes).enumerate();
        let mix = Mix {
            parts: parts
                .map(|(i, (row, lane))| row.part(lane.map, i == 0))
                .collect(),
            keep_key: order.keep_key,
        };
        mix.validate().map_err(|e| e.to_string())?;
        let maps: Vec<_> = lanes.iter().map(|lane| lane.map).collect();
        let map = mix.tempo_map(&maps).map_err(|e| e.to_string())?;
        Ok((mix, map))
    }

    /// Without its stems the whole song would be heard, which nobody wants then.
    fn stems_there(&self, song: SongId, stems: StemSet) -> Result<StemSet, String> {
        let song = self.project().songs.get(&song);
        let song = song.ok_or("a song of the mix has been removed")?;
        if stems.is_all() || self.stems_of(song).is_some() {
            return Ok(stems);
        }
        Err(format!(
            "{} is not separated into stems, ask the user to do that in the app: right click on \
             the song",
            song.title
        ))
    }

    fn layer(&self, layer: &LayerSong) -> Result<MixLayer, String> {
        let stems = self.stems_there(layer.song_id, layer.stems)?;
        let song = &self.project().songs[&layer.song_id];
        let map = song.tempo_map.as_ref();
        let map = map
            .ok_or_else(|| format!("{} has no tempo map, no tempo was found in it", song.title))?;
        let (first, last) = (map.beat_at(0.0), map.beat_at(song.duration_s));
        let end = layer.from_beat + layer.length_beats * layer.pace;
        if !(layer.from_beat >= first - 0.01 && end <= last + 0.01) {
            return Err(format!(
                "a layer of {} would play its beats {:.2} to {end:.2}, but it has only {first:.2} \
                 to {last:.2}",
                song.title, layer.from_beat
            ));
        }
        Ok(MixLayer {
            song: layer.song_id,
            at_beat: layer.at_beat,
            from_beat: layer.from_beat,
            length_beats: layer.length_beats,
            pace: layer.pace,
            volume: layer.volume,
            stems,
            fade_beats: layer.fade_beats,
        })
    }

    /// What is still being done, and what has failed since the last time.
    pub(crate) fn progress(&mut self) -> Value {
        let titles = |ids: Vec<SongId>| -> Vec<Value> {
            let line = |id: &SongId| json!({"song_id": id, "title": self.song_title(*id)});
            ids.iter().map(line).collect()
        };
        let songs = self.project().songs.keys().copied();
        let analyzing = titles(songs.filter(|id| self.is_analyzing(*id)).collect());
        let mix = match (&self.mix, &self.mix_order) {
            (Some(job), _) => json!({
                "song_id": job.song.id,
                "title": job.song.title,
                "state": "rendering",
                "progress": self.mix_progress(),
            }),
            (None, Some(MixOrder(order))) => json!({
                "song_id": order.song,
                "title": order.title,
                "state": "waiting until its songs are analyzed",
            }),
            (None, None) => Value::Null,
        };
        json!({
            "files_being_imported": self.importing(),
            "songs_being_analyzed": analyzing,
            "mix": mix,
            "failed": std::mem::take(&mut self.failures),
        })
    }
}

fn row(song: &Song, part: &MixSong, map: &TempoMap) -> Result<Row, String> {
    // A hair for numbers that were rounded on their way.
    const LITTLE: f64 = 0.01;
    let first = map.meters()[0].beat;
    let whole = Row::whole(song, map);
    let end = song_end(song.duration_s, map);
    let from = part.from_beat.map_or(whole.from, |beat| beat - first);
    let to = part.to_beat.map_or(whole.to, |beat| beat - first);
    if to > end + LITTLE {
        let last = end + first;
        return Err(format!("{} ends at beat {last:.2}", song.title));
    }
    // The first song brings its pick-up along.
    let from = from.max(0.0);
    if from >= to {
        let title = &song.title;
        return Err(format!("{title}: from_beat has to be before to_beat"));
    }
    Ok(Row {
        from,
        to: to.min(end),
        volume: (part.volume * 100.0).round() as i64,
        speed: part.speed,
        ..whole
    })
}
