use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    AnalysisState, BlockedArea, CueId, InterfaceConfig, InterfaceId, LaserCue, LaserId,
    MidiBinding, MidiSettings, ModelError, PlacedLaser, RoomZone, RoomZoneId, Shape, ShapeId, Song,
    SongId, TempoMap,
};

/// The complete editable state. Changed only through [`History::execute`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    pub shapes: BTreeMap<ShapeId, Shape>,
    pub songs: BTreeMap<SongId, Song>,
    pub interfaces: BTreeMap<InterfaceId, InterfaceConfig>,
    /// The lasers at the venue and what they hang on.
    pub lasers: BTreeMap<LaserId, PlacedLaser>,
    /// Where no beam may go, whichever interface it comes from.
    pub room_zones: BTreeMap<RoomZoneId, RoomZone>,
    pub midi_bindings: Vec<MidiBinding>,
    pub midi: MidiSettings,
    /// AI assistants on this computer may look at everything and edit it.
    pub assistant_access: bool,
}

/// The song that belongs to a timecode, and the one after it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AtTimecode<'a> {
    pub song: Option<&'a Song>,
    pub next: Option<&'a Song>,
}

/// Every edit, whether from the UI, MIDI learn or the MCP server.
/// `Put…` creates or replaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum Command {
    PutShape(Shape),
    RemoveShape(ShapeId),
    PutSong(Box<Song>),
    RemoveSong(SongId),
    SetTempoMap {
        song: SongId,
        tempo_map: Option<TempoMap>,
    },
    PutCue {
        song: SongId,
        cue: LaserCue,
    },
    RemoveCue {
        song: SongId,
        cue: CueId,
    },
    PutInterface(InterfaceConfig),
    RemoveInterface(InterfaceId),
    PutLaser(PlacedLaser),
    RemoveLaser(LaserId),
    PutRoomZone(RoomZone),
    RemoveRoomZone(RoomZoneId),
    PutMidiBinding(MidiBinding),
    RemoveMidiBinding {
        channel: u8,
        note: u8,
    },
    PutMidiSettings(MidiSettings),
    AllowAssistant(bool),
    /// All or nothing, and a single undo step.
    Batch(Vec<Command>),
}

impl Project {
    /// Applies `command` and returns the command that reverts it. On error the
    /// project is unchanged.
    fn apply(&mut self, command: Command) -> Result<Command, ModelError> {
        Ok(match command {
            Command::PutShape(shape) => {
                shape.validate()?;
                let id = shape.id;
                match self.shapes.insert(id, shape) {
                    Some(old) => Command::PutShape(old),
                    None => Command::RemoveShape(id),
                }
            }
            Command::RemoveShape(id) => {
                let in_cue = self
                    .songs
                    .values()
                    .any(|s| s.cues.iter().any(|c| c.shape == id));
                if in_cue {
                    return Err(in_use("shape", "a cue"));
                }
                if self.midi_bindings.iter().any(|b| b.uses_shape(id)) {
                    return Err(in_use("shape", "a MIDI note"));
                }
                Command::PutShape(self.shapes.remove(&id).ok_or(missing("shape"))?)
            }
            Command::PutSong(song) => {
                song.validate()?;
                for cue in &song.cues {
                    self.require_shape(cue.shape)?;
                }
                let id = song.id;
                crate::ensure(
                    !song.sources().any(|source| self.plays(source, id)),
                    "mix",
                    "it would contain itself",
                )?;
                match self.songs.insert(id, *song) {
                    Some(old) => Command::PutSong(Box::new(old)),
                    None => Command::RemoveSong(id),
                }
            }
            Command::RemoveSong(id) => {
                if self.midi_bindings.iter().any(|b| b.uses_song(id)) {
                    return Err(in_use("song", "a MIDI note"));
                }
                Command::PutSong(Box::new(self.songs.remove(&id).ok_or(missing("song"))?))
            }
            Command::SetTempoMap {
                song: id,
                tempo_map,
            } => {
                let song = self.songs.get_mut(&id).ok_or(missing("song"))?;
                if tempo_map.is_none() && !song.cues.is_empty() {
                    return Err(in_use("tempo map", "a cue"));
                }
                if tempo_map.is_none() && !song.dimmers.is_empty() {
                    return Err(in_use("tempo map", "a dimmer curve"));
                }
                Command::SetTempoMap {
                    song: id,
                    tempo_map: std::mem::replace(&mut song.tempo_map, tempo_map),
                }
            }
            Command::PutCue { song: id, cue } => {
                cue.validate()?;
                self.require_shape(cue.shape)?;
                let song = self.songs.get_mut(&id).ok_or(missing("song"))?;
                crate::ensure(song.tempo_map.is_some(), "cue", "song has no tempo map yet")?;
                match song.cues.iter_mut().find(|c| c.id == cue.id) {
                    Some(slot) => Command::PutCue {
                        song: id,
                        cue: std::mem::replace(slot, cue),
                    },
                    None => {
                        let cue_id = cue.id;
                        song.cues.push(cue);
                        Command::RemoveCue {
                            song: id,
                            cue: cue_id,
                        }
                    }
                }
            }
            Command::RemoveCue { song: id, cue } => {
                let song = self.songs.get_mut(&id).ok_or(missing("song"))?;
                let at = song
                    .cues
                    .iter()
                    .position(|c| c.id == cue)
                    .ok_or(missing("cue"))?;
                Command::PutCue {
                    song: id,
                    cue: song.cues.remove(at),
                }
            }
            Command::PutInterface(config) => {
                config.validate()?;
                let id = config.id;
                match self.interfaces.insert(id, config) {
                    Some(old) => Command::PutInterface(old),
                    None => Command::RemoveInterface(id),
                }
            }
            Command::RemoveInterface(id) => Command::PutInterface(
                self.interfaces
                    .remove(&id)
                    .ok_or(missing("laser interface"))?,
            ),
            Command::PutLaser(laser) => {
                laser.validate()?;
                let id = laser.id;
                match self.lasers.insert(id, laser) {
                    Some(old) => Command::PutLaser(old),
                    None => Command::RemoveLaser(id),
                }
            }
            Command::RemoveLaser(id) => {
                Command::PutLaser(self.lasers.remove(&id).ok_or(missing("laser"))?)
            }
            Command::PutRoomZone(zone) => {
                zone.validate()?;
                let id = zone.id;
                match self.room_zones.insert(id, zone) {
                    Some(old) => Command::PutRoomZone(old),
                    None => Command::RemoveRoomZone(id),
                }
            }
            Command::RemoveRoomZone(id) => {
                Command::PutRoomZone(self.room_zones.remove(&id).ok_or(missing("room zone"))?)
            }
            Command::PutMidiBinding(binding) => {
                binding.validate()?;
                match &binding.action {
                    crate::ShowAction::Load { song } | crate::ShowAction::Preload { song } => {
                        if !self.songs.contains_key(song) {
                            return Err(missing("song"));
                        }
                    }
                    crate::ShowAction::HoldShape { shape, .. } => self.require_shape(*shape)?,
                    _ => {}
                }
                let (channel, note) = (binding.channel, binding.note);
                match self
                    .midi_bindings
                    .iter_mut()
                    .find(|b| (b.channel, b.note) == (channel, note))
                {
                    Some(slot) => Command::PutMidiBinding(std::mem::replace(slot, binding)),
                    None => {
                        self.midi_bindings.push(binding);
                        Command::RemoveMidiBinding { channel, note }
                    }
                }
            }
            Command::RemoveMidiBinding { channel, note } => {
                let at = self
                    .midi_bindings
                    .iter()
                    .position(|b| (b.channel, b.note) == (channel, note))
                    .ok_or(missing("MIDI binding"))?;
                Command::PutMidiBinding(self.midi_bindings.remove(at))
            }
            Command::PutMidiSettings(settings) => {
                Command::PutMidiSettings(std::mem::replace(&mut self.midi, settings))
            }
            Command::AllowAssistant(on) => {
                Command::AllowAssistant(std::mem::replace(&mut self.assistant_access, on))
            }
            Command::Batch(commands) => {
                let mut undo = Vec::with_capacity(commands.len());
                for command in commands {
                    match self.apply(command) {
                        Ok(inverse) => undo.push(inverse),
                        Err(error) => {
                            for inverse in undo.into_iter().rev() {
                                self.apply(inverse)
                                    .expect("inverse of an applied command always applies");
                            }
                            return Err(error);
                        }
                    }
                }
                undo.reverse();
                Command::Batch(undo)
            }
        })
    }

    /// What an interface must keep dark because of the zones in the room. Several
    /// lasers on it get the same picture, so what one of them must not show is dark
    /// for all. Without a laser in the room nothing is known, and nothing blocked.
    pub fn blocked_area(&self, interface: InterfaceId) -> BlockedArea {
        let mut area = BlockedArea::default();
        let lasers = self.lasers.values();
        for laser in lasers.filter(|l| l.interface == Some(interface)) {
            for zone in self.room_zones.values() {
                zone.block_for(laser, &mut area);
            }
        }
        area
    }

    /// For a new interface.
    pub fn free_interface_name(&self) -> String {
        let taken = |name: &str| self.interfaces.values().any(|i| i.name == name);
        let mut names = (1..).map(|n| format!("Laser {n}"));
        let free = names.find(|name| !taken(name));
        free.expect("an unused number always exists")
    }

    /// Everything in it, in an order in which it can be added. Without the access
    /// for assistants: a backup from elsewhere must not switch that on.
    pub fn into_commands(self) -> Vec<Command> {
        let shapes = self.shapes.into_values().map(Command::PutShape);
        let songs = self.songs.into_values();
        let songs = songs.map(|s| Command::PutSong(Box::new(s)));
        let interfaces = self.interfaces.into_values().map(Command::PutInterface);
        let lasers = self.lasers.into_values().map(Command::PutLaser);
        let zones = self.room_zones.into_values().map(Command::PutRoomZone);
        let bindings = self.midi_bindings.into_iter().map(Command::PutMidiBinding);
        shapes
            .chain(songs)
            .chain(interfaces)
            .chain(lasers)
            .chain(zones)
            .chain(bindings)
            .chain([Command::PutMidiSettings(self.midi)])
            .collect()
    }

    /// Exchanges the whole content, as a single undo step.
    pub fn replaced_by(&self, new: Project) -> Command {
        let bindings = self.midi_bindings.iter();
        let mut commands: Vec<_> = bindings
            .map(|b| Command::RemoveMidiBinding {
                channel: b.channel,
                note: b.note,
            })
            .collect();
        commands.extend(self.songs.keys().map(|id| Command::RemoveSong(*id)));
        commands.extend(self.shapes.keys().map(|id| Command::RemoveShape(*id)));
        let interfaces = self.interfaces.keys();
        commands.extend(interfaces.map(|id| Command::RemoveInterface(*id)));
        commands.extend(self.lasers.keys().map(|id| Command::RemoveLaser(*id)));
        let zones = self.room_zones.keys();
        commands.extend(zones.map(|id| Command::RemoveRoomZone(*id)));
        commands.extend(new.into_commands());
        Command::Batch(commands)
    }

    /// If songs overlap, the one that began last counts.
    pub fn at_timecode(&self, position_s: f64) -> AtTimecode<'_> {
        let songs = self.songs.values();
        let songs = songs.filter_map(|s| Some((s.timecode_start_s?, s)));
        let (begun, later): (Vec<_>, Vec<_>) = songs.partition(|(start, _)| *start <= position_s);
        let latest = begun.into_iter().max_by(|a, b| a.0.total_cmp(&b.0));
        let next = later.into_iter().min_by(|a, b| a.0.total_cmp(&b.0));
        AtTimecode {
            song: latest
                .filter(|(start, song)| position_s < start + song.duration_s)
                .map(|(_, song)| song),
            next: next.map(|(_, song)| song),
        }
    }

    fn require_shape(&self, id: ShapeId) -> Result<(), ModelError> {
        if self.shapes.contains_key(&id) {
            Ok(())
        } else {
            Err(missing("shape"))
        }
    }
}

fn missing(what: &'static str) -> ModelError {
    ModelError::NotFound(what)
}

fn in_use(what: &'static str, by: &'static str) -> ModelError {
    ModelError::InUse { what, by }
}

/// Owns the project together with its undo and redo stacks.
#[derive(Debug, Default)]
pub struct History {
    project: Project,
    undo: Vec<Command>,
    redo: Vec<Command>,
}

impl History {
    pub fn new(project: Project) -> Self {
        Self {
            project,
            ..Self::default()
        }
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn execute(&mut self, command: Command) -> Result<(), ModelError> {
        let inverse = self.project.apply(command)?;
        self.undo.push(inverse);
        self.redo.clear();
        Ok(())
    }

    /// Notes down what the background analysis found out. This is no edit by the
    /// user, so it is no undo step and leaves an existing tempo map alone.
    pub fn set_analysis(&mut self, id: SongId, result: Result<TempoMap, String>) {
        let Some(song) = self.project.songs.get_mut(&id) else {
            return; // Removed in the meantime.
        };
        match result {
            Ok(map) => {
                song.analysis = AnalysisState::Ready;
                song.tempo_map.get_or_insert(map);
            }
            Err(reason) => song.analysis = AnalysisState::Failed(reason),
        }
    }

    /// Returns `false` when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        Self::shift(&mut self.project, &mut self.undo, &mut self.redo)
    }

    /// Returns `false` when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        Self::shift(&mut self.project, &mut self.redo, &mut self.undo)
    }

    fn shift(project: &mut Project, from: &mut Vec<Command>, to: &mut Vec<Command>) -> bool {
        let Some(command) = from.pop() else {
            return false;
        };
        to.push(
            project
                .apply(command)
                .expect("inverse of an applied command always applies"),
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, Geometry, Point, ShowAction, VectorPath};

    fn circle() -> Shape {
        Shape::new(
            "Kreis",
            vec![VectorPath {
                color: Color::WHITE,
                geometry: Geometry::Circle {
                    center: Point::default(),
                    radius: 0.5,
                },
            }],
        )
    }

    fn sample() -> (History, SongId, ShapeId, CueId) {
        let mut h = History::default();
        let shape = circle();
        let mut song = Song::new("Test", "test.wav", 180.0);
        song.tempo_map = Some(TempoMap::constant(120.0, 0.0).unwrap());
        let cue = LaserCue::new(shape.id, 16.0, 4.0);
        let ids = (song.id, shape.id, cue.id);
        h.execute(Command::PutShape(shape)).unwrap();
        h.execute(Command::PutSong(Box::new(song))).unwrap();
        h.execute(Command::PutCue { song: ids.0, cue }).unwrap();
        (h, ids.0, ids.1, ids.2)
    }

    #[test]
    fn undo_and_redo_restore_every_step() {
        let (mut h, song, shape, cue) = sample();
        h.execute(Command::PutInterface(InterfaceConfig::new("Links")))
            .unwrap();
        h.execute(Command::PutMidiBinding(MidiBinding {
            channel: 0,
            note: 60,
            action: ShowAction::Load { song },
        }))
        .unwrap();
        let laser = PlacedLaser::new("Links oben", None);
        let laser_id = laser.id;
        h.execute(Command::PutLaser(laser)).unwrap();
        h.execute(Command::RemoveLaser(laser_id)).unwrap();
        let zone = RoomZone::new("Publikum");
        let zone_id = zone.id;
        h.execute(Command::PutRoomZone(zone)).unwrap();
        h.execute(Command::RemoveRoomZone(zone_id)).unwrap();
        h.execute(Command::Batch(vec![
            Command::RemoveCue { song, cue },
            Command::RemoveShape(shape),
        ]))
        .unwrap();
        let end = h.project().clone();
        let mut steps = 0;
        while h.undo() {
            steps += 1;
        }
        assert_eq!(steps, 10);
        assert_eq!(h.project(), &Project::default());
        while h.redo() {}
        assert_eq!(h.project(), &end);
    }

    #[test]
    fn failed_batch_changes_nothing() {
        let (mut h, song, shape, cue) = sample();
        let before = h.project().clone();
        let result = h.execute(Command::Batch(vec![
            Command::RemoveCue { song, cue },
            Command::RemoveShape(shape),
            Command::RemoveShape(shape),
        ]));
        assert_eq!(result, Err(ModelError::NotFound("shape")));
        assert_eq!(h.project(), &before);
    }

    #[test]
    fn references_cannot_be_broken() {
        let (mut h, song, shape, _) = sample();
        assert!(matches!(
            h.execute(Command::RemoveShape(shape)),
            Err(ModelError::InUse { .. })
        ));
        assert!(
            h.execute(Command::PutCue {
                song,
                cue: LaserCue::new(ShapeId::new(), 0.0, 1.0)
            })
            .is_err()
        );
        h.execute(Command::PutMidiBinding(MidiBinding {
            channel: 0,
            note: 1,
            action: ShowAction::Preload { song },
        }))
        .unwrap();
        assert!(matches!(
            h.execute(Command::RemoveSong(song)),
            Err(ModelError::InUse { .. })
        ));
    }

    #[test]
    fn unanalysed_song_is_accepted_but_takes_no_cues() {
        let (mut h, _, shape, _) = sample();
        let song = Song::new("Roh", "roh.mp3", 60.0);
        let id = song.id;
        h.execute(Command::PutSong(Box::new(song))).unwrap();
        h.execute(Command::PutMidiBinding(MidiBinding {
            channel: 0,
            note: 2,
            action: ShowAction::Load { song: id },
        }))
        .unwrap();
        assert!(
            h.execute(Command::PutCue {
                song: id,
                cue: LaserCue::new(shape, 0.0, 1.0)
            })
            .is_err()
        );
    }

    #[test]
    fn sync_offset_is_limited_to_half_a_second() {
        let mut config = InterfaceConfig::new("Rechts");
        for (ms, ok) in [
            (500.0, true),
            (-500.0, true),
            (501.0, false),
            (f32::NAN, false),
        ] {
            config.sync_offset_ms = ms;
            assert_eq!(config.validate().is_ok(), ok, "{ms}");
        }
    }

    #[test]
    fn impossible_lasers_are_turned_down() {
        let good = PlacedLaser::new("Mitte", None);
        assert_eq!(good.validate(), Ok(()));
        type Edit = fn(&mut PlacedLaser);
        let edits: [Edit; 6] = [
            |l| l.power_w = 0.0,
            |l| l.power_w = f32::NAN,
            |l| l.position.z = f32::INFINITY,
            |l| l.tilt = 91.0,
            |l| l.spread = 180.0,
            |l| l.pan = f32::NAN,
        ];
        for edit in edits {
            let mut laser = good.clone();
            edit(&mut laser);
            assert!(laser.validate().is_err(), "{laser:?}");
        }
    }

    #[test]
    fn project_survives_json() {
        let (h, ..) = sample();
        let json = serde_json::to_string(h.project()).unwrap();
        assert_eq!(
            &serde_json::from_str::<Project>(&json).unwrap(),
            h.project()
        );
    }

    #[test]
    fn analysis_is_no_undo_step_and_respects_what_the_user_did() {
        let (mut h, id, _, cue) = sample();
        h.execute(Command::RemoveCue { song: id, cue }).unwrap();
        h.execute(Command::SetTempoMap {
            song: id,
            tempo_map: None,
        })
        .unwrap();
        let found = TempoMap::constant(99.0, 0.0).unwrap();
        h.set_analysis(id, Ok(found.clone()));
        assert_eq!(h.project().songs[&id].tempo_map, Some(found.clone()));
        let own = Some(TempoMap::constant(100.0, 0.0).unwrap());
        h.execute(Command::SetTempoMap {
            song: id,
            tempo_map: own.clone(),
        })
        .unwrap();
        h.set_analysis(id, Ok(found.clone()));
        assert_eq!(h.project().songs[&id].tempo_map, own);
        assert!(h.undo());
        assert_eq!(h.project().songs[&id].tempo_map, Some(found));
    }

    #[test]
    fn whole_project_is_replaced_in_one_undo_step() {
        let (mut h, ..) = sample();
        let (other, ..) = sample();
        h.execute(Command::PutLaser(PlacedLaser::new("Alt", None)))
            .unwrap();
        h.execute(Command::PutRoomZone(RoomZone::new("Alt")))
            .unwrap();
        let before = h.project().clone();
        let mut new = other.project().clone();
        let zone = RoomZone::new("Neu");
        new.room_zones.insert(zone.id, zone);
        h.execute(before.replaced_by(new.clone())).unwrap();
        assert_eq!(h.project(), &new);
        assert!(h.undo());
        assert_eq!(h.project(), &before);
    }

    #[test]
    fn all_lasers_of_an_interface_share_what_is_blocked() {
        let ids = [InterfaceId::new(), InterfaceId::new(), InterfaceId::new()];
        let mut project = Project::default();
        let mut zone = RoomZone::new("Publikum");
        (zone.position.z, zone.width, zone.depth) = (10.0, 2.0, 2.0);
        // From these two places it is on different sides of the picture.
        let mut add = |x: f32, interface| {
            let mut laser = PlacedLaser::new("x", Some(interface));
            (laser.position.x, laser.tilt) = (x, 0.0);
            project.lasers.insert(laser.id, laser);
        };
        add(-4.0, ids[0]);
        add(4.0, ids[1]);
        let share = |project: &Project, i: usize| project.blocked_area(ids[i]).share();
        assert_eq!(share(&project, 0), 0.0);
        project.room_zones.insert(zone.id, zone);
        let alone = [share(&project, 0), share(&project, 1)];
        assert!(alone[0] > 0.01 && (alone[0] - alone[1]).abs() < 0.002);
        for laser in project.lasers.values_mut() {
            laser.interface = Some(ids[0]);
        }
        let both = share(&project, 0);
        assert!((both - alone[0] - alone[1]).abs() < 0.002, "{both}");
        assert_eq!(share(&project, 1), 0.0, "no laser there any more");
        assert_eq!(share(&project, 2), 0.0);
    }

    #[test]
    fn timecode_finds_its_song() {
        let mut project = Project::default();
        for (title, start) in [("A", 10.0), ("B", 15.0), ("C", 100.0)] {
            let mut song = Song::new(title, "x.wav", 20.0);
            song.timecode_start_s = Some(start);
            project.songs.insert(song.id, song);
        }
        let unused = Song::new("D", "x.wav", 1000.0);
        project.songs.insert(unused.id, unused);
        for (position_s, song, next) in [
            (0.0, None, Some("A")),
            (10.0, Some("A"), Some("B")),
            (15.0, Some("B"), Some("C")),
            (35.0, None, Some("C")),
            (100.0, Some("C"), None),
            (500.0, None, None),
        ] {
            let found = project.at_timecode(position_s);
            let title = |song: Option<&Song>| song.map(|s| s.title.clone());
            let expected = (song.map(String::from), next.map(String::from));
            assert_eq!(
                (title(found.song), title(found.next)),
                expected,
                "{position_s}"
            );
        }
    }
}
