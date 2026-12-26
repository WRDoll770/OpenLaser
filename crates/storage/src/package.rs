//! Files for other computers and for safekeeping, all of them ZIPs with JSON and
//! the untouched audio: a song with everything it needs, or the whole library.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read};
use std::path::{Path, PathBuf};

use core_model::{
    Command, DimmerCurve, History, InterfaceId, Project, Shape, ShapeId, Song, SongId, Targets,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Extension of these files.
pub const PACKAGE_EXTENSION: &str = "olsong";
/// Extension of a whole library.
pub const BACKUP_EXTENSION: &str = "olbackup";
const VERSION: u32 = 1;
/// Of a library with zones in the room. Programs that do not know them must not
/// open it, because they would send light into them.
const WITH_ROOM_ZONES: u32 = 2;
const LIBRARY: &str = "library.json";
const CONTENT: &str = "song.json";
/// More than any song needs. Keeps a broken file from filling the memory.
const MAX_CONTENT: u64 = 256 << 20;

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("Die Audiodatei fehlt: {0}")]
    NoAudio(PathBuf),
    #[error("Das ist keine vollständige OpenLaser-Datei.")]
    Incomplete,
    #[error(
        "Die Datei stammt von einer neueren Programmversion. Bitte das Programm aktualisieren."
    )]
    TooNew,
    #[error("Dateifehler: {0}")]
    Io(#[from] io::Error),
}

impl From<ZipError> for PackageError {
    fn from(error: ZipError) -> Self {
        match error {
            ZipError::Io(error) => Self::Io(error),
            _ => Self::Incomplete,
        }
    }
}

impl From<serde_json::Error> for PackageError {
    fn from(error: serde_json::Error) -> Self {
        if error.is_io() {
            Self::Io(error.into())
        } else {
            Self::Incomplete
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SongPackage {
    version: u32,
    pub song: Song,
    shapes: Vec<Shape>,
    /// Names of the interfaces that cues are limited to and that are dimmed.
    interfaces: BTreeMap<InterfaceId, String>,
}

#[derive(Serialize, Deserialize)]
struct Library {
    version: u32,
    project: Project,
}

/// Writes the whole library into one file. Returns the titles of songs whose
/// audio is missing; everything else about them is saved nevertheless. Takes a
/// while, so not for the main thread.
pub fn write_backup(project: Project, path: &Path) -> Result<Vec<String>, PackageError> {
    let library = Library {
        version: match project.room_zones.is_empty() {
            true => VERSION,
            false => WITH_ROOM_ZONES,
        },
        project,
    };
    let mut missing = Vec::new();
    whole_file(path, |file| {
        let mut zip = ZipWriter::new(BufWriter::new(file));
        zip.start_file(LIBRARY, stored(0))?;
        serde_json::to_writer(&mut zip, &library)?;
        for song in library.project.songs.values() {
            let Ok(mut audio) = File::open(&song.audio_file) else {
                missing.push(song.title.clone());
                continue;
            };
            zip.start_file(backup_name(song), stored(audio.metadata()?.len()))?;
            io::copy(&mut audio, &mut zip)?;
        }
        let file = zip.finish()?.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        Ok(())
    })?;
    Ok(missing)
}

/// Reads a library back. Audio that is not where it used to be goes into
/// `audio_dir`. Takes a while, so not for the main thread.
pub fn read_backup(path: &Path, audio_dir: &Path) -> Result<Project, PackageError> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
    let library: Library = read_content(&mut zip, LIBRARY, WITH_ROOM_ZONES)?;
    // The same checks as for every edit.
    let mut history = History::default();
    history
        .execute(Command::Batch(library.project.into_commands()))
        .map_err(|_| PackageError::Incomplete)?;
    let mut project = history.project().clone();
    fs::create_dir_all(audio_dir)?;
    for song in project.songs.values_mut() {
        let mut audio = match zip.by_name(&backup_name(song)) {
            Ok(audio) => audio,
            // It was missing already when the backup was made.
            Err(ZipError::FileNotFound) => continue,
            Err(error) => return Err(error.into()),
        };
        let size = audio.size();
        let is_there = |file: &Path| fs::metadata(file).is_ok_and(|m| m.len() == size);
        if is_there(&song.audio_file) {
            continue;
        }
        let ending = audio_name(&song.audio_file);
        let ending = ending.trim_start_matches("audio");
        let name = |id: SongId| format!("{} {}{ending}", file_name(&song.title), id.0);
        let mut target = audio_dir.join(name(song.id));
        if target.exists() && !is_there(&target) {
            target = audio_dir.join(name(SongId::new()));
        }
        if !target.exists() {
            whole_file(&target, |mut file| {
                io::copy(&mut audio, &mut file)?;
                file.sync_all()?;
                Ok(())
            })?;
        }
        song.audio_file = target;
    }
    Ok(project)
}

fn backup_name(song: &Song) -> String {
    let name = audio_name(&song.audio_file);
    format!("audio/{}{}", song.id.0, name.trim_start_matches("audio"))
}

fn stored(size: u64) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .large_file(size > u64::from(u32::MAX / 2))
}

fn read_content<T: DeserializeOwned>(
    zip: &mut ZipArchive<BufReader<File>>,
    name: &str,
    newest: u32,
) -> Result<T, PackageError> {
    let mut content = Vec::new();
    zip.by_name(name)?
        .take(MAX_CONTENT)
        .read_to_end(&mut content)?;
    if serde_json::from_slice::<Version>(&content)?.version > newest {
        return Err(PackageError::TooNew);
    }
    Ok(serde_json::from_slice(&content)?)
}

/// Enough to tell a newer file from a broken one.
#[derive(Deserialize)]
struct Version {
    version: u32,
}

impl SongPackage {
    /// `None` if the song does not exist.
    pub fn new(project: &Project, song: SongId) -> Option<Self> {
        let song = project.songs.get(&song)?.clone();
        let used = |shape: &&Shape| song.cues.iter().any(|c| c.shape == shape.id);
        let shapes = project.shapes.values().filter(used).cloned().collect();
        let interfaces = project.interfaces.values();
        let interfaces = interfaces.map(|i| (i.id, i.name.clone())).collect();
        Some(Self {
            version: VERSION,
            song,
            shapes,
            interfaces,
        })
    }

    /// Writes the file. An older one of that name is only replaced at the very
    /// end. Takes a while, so not for the main thread.
    pub fn write(&self, path: &Path) -> Result<(), PackageError> {
        let audio_file = &self.song.audio_file;
        let mut audio =
            File::open(audio_file).map_err(|_| PackageError::NoAudio(audio_file.clone()))?;
        let options = stored(audio.metadata()?.len());
        whole_file(path, |file| {
            let mut zip = ZipWriter::new(BufWriter::new(file));
            zip.start_file(CONTENT, options)?;
            serde_json::to_writer(&mut zip, self)?;
            zip.start_file(audio_name(audio_file), options)?;
            io::copy(&mut audio, &mut zip)?;
            let file = zip.finish()?.into_inner().map_err(|e| e.into_error())?;
            file.sync_all()?;
            Ok(())
        })
    }

    /// Reads a file and puts its audio into `audio_dir`. Takes a while, so not
    /// for the main thread.
    pub fn read(path: &Path, audio_dir: &Path) -> Result<Self, PackageError> {
        let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
        let mut package: Self = read_content(&mut zip, CONTENT, VERSION)?;
        package
            .song
            .validate()
            .map_err(|_| PackageError::Incomplete)?;

        // The names inside the archive never become a path; only the extension
        // is used, and only if it is a plain one.
        let name = audio_name(&package.song.audio_file);
        let mut audio = zip.by_name(&name)?;
        fs::create_dir_all(audio_dir)?;
        // Always a song of its own, even if the library has the original.
        package.song.id = SongId::new();
        let (title, id) = (file_name(&package.song.title), package.song.id.0);
        let extension = name.trim_start_matches("audio");
        let target = audio_dir.join(format!("{title} {id}{extension}"));
        whole_file(&target, |mut file| {
            io::copy(&mut audio, &mut file)?;
            file.sync_all()?;
            Ok(())
        })?;
        package.song.audio_file = target;
        Ok(package)
    }

    /// Adds the song to a project. Shapes that are there already are used again;
    /// if they were changed since, the song brings its own.
    pub fn into_command(mut self, project: &Project) -> Command {
        let mut commands = Vec::new();
        let mut renamed: BTreeMap<ShapeId, ShapeId> = BTreeMap::new();
        for mut shape in self.shapes {
            if project.shapes.get(&shape.id) == Some(&shape) {
                continue;
            }
            if project.shapes.contains_key(&shape.id) {
                let id = ShapeId::new();
                renamed.insert(shape.id, id);
                shape.id = id;
                shape.name = format!("{} ({})", shape.name, self.song.title);
            }
            commands.push(Command::PutShape(shape));
        }
        // On another computer the same lasers have other ids.
        let find = |id: &InterfaceId| {
            if project.interfaces.contains_key(id) {
                return Some(*id);
            }
            let name = self.interfaces.get(id)?;
            let mut all = project.interfaces.values();
            all.find(|i| i.name == *name).map(|i| i.id)
        };
        for cue in &mut self.song.cues {
            if let Some(id) = renamed.get(&cue.shape) {
                cue.shape = *id;
            }
            if let Targets::Only(ids) = &mut cue.targets {
                *ids = ids.iter().filter_map(find).collect();
            }
        }
        let mut dimmers: Vec<DimmerCurve> = Vec::new();
        for mut curve in self.song.dimmers {
            if let Some(id) = find(&curve.interface)
                && dimmers.iter().all(|c| c.interface != id)
            {
                curve.interface = id;
                dimmers.push(curve);
            }
        }
        self.song.dimmers = dimmers;
        commands.push(Command::PutSong(Box::new(self.song)));
        Command::Batch(commands)
    }
}

fn audio_name(file: &Path) -> String {
    let extension = file.extension().and_then(|e| e.to_str()).unwrap_or("");
    let plain = extension.len() <= 8 && extension.chars().all(|c| c.is_ascii_alphanumeric());
    if plain && !extension.is_empty() {
        format!("audio.{}", extension.to_ascii_lowercase())
    } else {
        "audio".into()
    }
}

/// The title without anything a file system might stumble over.
pub fn file_name(title: &str) -> String {
    let allowed = |c: char| c.is_alphanumeric() || " -_()&+,'".contains(c);
    let kept: String = title.chars().filter(|c| allowed(*c)).take(60).collect();
    match kept.trim() {
        "" => "Song".into(),
        name => name.into(),
    }
}

/// Writes next to the target and moves the result there once it is complete.
fn whole_file(
    path: &Path,
    write: impl FnOnce(File) -> Result<(), PackageError>,
) -> Result<(), PackageError> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let result = File::create(&part)
        .map_err(PackageError::from)
        .and_then(write)
        .and_then(|()| Ok(fs::rename(&part, path)?));
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

#[cfg(test)]
mod tests {
    use core_model::{
        CurvePoint, Geometry, InterfaceConfig, LaserCue, Point, TempoMap, VectorPath,
    };

    use super::*;

    fn circle(radius: f32) -> Shape {
        let geometry = Geometry::Circle {
            center: Point::default(),
            radius,
        };
        let color = core_model::Color::new(1.0, 0.0, 0.0);
        Shape::new("Kreis", vec![VectorPath { color, geometry }])
    }

    fn sample(dir: &Path) -> (Project, SongId) {
        let audio = dir.join("Original.MP3");
        fs::write(&audio, b"not really music").unwrap();
        let (shape, unused) = (circle(0.5), circle(0.1));
        let laser = InterfaceConfig::new("Links");
        let mut song = Song::new("AC/DC: \"Live\"?", audio, 60.0);
        song.tempo_map = Some(TempoMap::constant(123.456, 0.1).unwrap());
        let mut cue = LaserCue::new(shape.id, 4.0, 4.0);
        cue.targets = Targets::Only(vec![laser.id]);
        song.cues = vec![cue];
        let half = CurvePoint {
            beat: 2.0,
            value: 0.5,
        };
        let song = song.with_dimmer(laser.id, vec![half]);
        let id = song.id;
        let mut project = Project {
            shapes: [shape, unused].map(|s| (s.id, s)).into(),
            ..Project::default()
        };
        project.interfaces.insert(laser.id, laser);
        project.songs.insert(id, song);
        (project, id)
    }

    fn import(package: SongPackage, project: Project) -> Project {
        let mut history = History::new(project);
        let command = package.into_command(history.project());
        history.execute(command).unwrap();
        history.project().clone()
    }

    #[test]
    fn song_moves_to_another_computer() {
        let dir = tempfile::tempdir().unwrap();
        let (project, id) = sample(dir.path());
        let file = dir.path().join("Show.olsong");
        SongPackage::new(&project, id)
            .unwrap()
            .write(&file)
            .unwrap();

        // There the laser has the same name but another id.
        let laser = InterfaceConfig::new("Links");
        let mut other = Project::default();
        other.interfaces.insert(laser.id, laser.clone());
        let package = SongPackage::read(&file, &dir.path().join("Songs")).unwrap();
        let other = import(package, other);

        let (before, after) = (&project.songs[&id], other.songs.values().next().unwrap());
        assert_ne!(after.id, id);
        assert_eq!(after.title, before.title);
        assert_eq!(after.tempo_map, before.tempo_map);
        assert_eq!(after.cues[0].start_beat, 4.0);
        assert_eq!(after.cues[0].targets, Targets::Only(vec![laser.id]));
        let own = before.dimmers[0].interface;
        assert_eq!(after.dimmer_of(laser.id), before.dimmer_of(own));
        assert_eq!((after.dimmers.len(), before.dimmer_of(own).len()), (1, 1));
        assert_eq!(other.shapes.len(), 1, "only what the song uses");
        assert_eq!(fs::read(&after.audio_file).unwrap(), b"not really music");
        let name = after.audio_file.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("ACDC Live ") && name.ends_with(".mp3"),
            "{name}"
        );
    }

    #[test]
    fn changed_shapes_are_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (mut project, id) = sample(dir.path());
        let package = SongPackage::new(&project, id).unwrap();
        let same = import(package.clone(), project.clone());
        assert_eq!(same.shapes, project.shapes);

        let used = project.songs[&id].cues[0].shape;
        project.shapes.get_mut(&used).unwrap().paths = circle(0.9).paths;
        let mut package = package;
        package.song.id = SongId::new();
        let new = package.song.id;
        let both = import(package, project.clone());
        assert_eq!(both.shapes[&used], project.shapes[&used]);
        let own = both.songs[&new].cues[0].shape;
        assert_eq!(both.shapes[&own].paths, circle(0.5).paths);
    }

    #[test]
    fn broken_files_leave_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let (project, id) = sample(dir.path());
        let songs = dir.path().join("Songs");
        let good = dir.path().join("gut.olsong");
        SongPackage::new(&project, id)
            .unwrap()
            .write(&good)
            .unwrap();
        let bytes = fs::read(&good).unwrap();
        let bad = dir.path().join("kaputt.olsong");
        for broken in [&bytes[..bytes.len() / 2], b"", b"PK\x03\x04"] {
            fs::write(&bad, broken).unwrap();
            assert!(SongPackage::read(&bad, &songs).is_err());
        }
        // Flipped audio is noticed by the checksum.
        let at = bytes.windows(6).position(|w| w == b"really").unwrap();
        let mut flipped = bytes.clone();
        flipped[at] ^= 1;
        fs::write(&bad, flipped).unwrap();
        assert!(SongPackage::read(&bad, &songs).is_err());
        assert_eq!(fs::read_dir(&songs).unwrap().count(), 0);

        let mut newer = SongPackage::new(&project, id).unwrap();
        newer.version = 2;
        newer.write(&bad).unwrap();
        let result = SongPackage::read(&bad, &songs);
        assert!(matches!(result, Err(PackageError::TooNew)));

        fs::remove_file(&project.songs[&id].audio_file).unwrap();
        let result = SongPackage::new(&project, id).unwrap().write(&good);
        assert!(matches!(result, Err(PackageError::NoAudio(_))));
        assert_eq!(fs::read(&good).unwrap(), bytes, "the old file survives");
    }

    #[test]
    fn library_survives_a_new_computer() {
        let dir = tempfile::tempdir().unwrap();
        let (mut project, id) = sample(dir.path());
        let lost = Song::new("Weg", dir.path().join("weg.wav"), 9.0);
        project.songs.insert(lost.id, lost.clone());
        let file = dir.path().join("alles.olbackup");
        let missing = write_backup(project.clone(), &file).unwrap();
        assert_eq!(missing, ["Weg"]);

        // On the same computer nothing is copied.
        let songs = dir.path().join("Songs");
        assert_eq!(read_backup(&file, &songs).unwrap(), project);
        assert_eq!(fs::read_dir(&songs).unwrap().count(), 0);

        fs::remove_file(&project.songs[&id].audio_file).unwrap();
        let mut restored = read_backup(&file, &songs).unwrap();
        let audio = &mut restored.songs.get_mut(&id).unwrap().audio_file;
        assert_eq!(fs::read(&*audio).unwrap(), b"not really music");
        // Twice does not make two copies.
        read_backup(&file, &songs).unwrap();
        assert_eq!(fs::read_dir(&songs).unwrap().count(), 1);
        audio.clone_from(&project.songs[&id].audio_file);
        assert_eq!(restored, project);

        // A song is no backup.
        let song = dir.path().join("Lied.olsong");
        fs::write(&project.songs[&id].audio_file, b"x").unwrap();
        SongPackage::new(&project, id)
            .unwrap()
            .write(&song)
            .unwrap();
        assert!(read_backup(&song, &songs).is_err());
    }

    #[test]
    fn older_programs_refuse_a_backup_with_zones_they_do_not_know() {
        let dir = tempfile::tempdir().unwrap();
        let (mut project, _) = sample(dir.path());
        let file = dir.path().join("alles.olbackup");
        let version = |project: &Project| {
            write_backup(project.clone(), &file).unwrap();
            assert_eq!(&read_backup(&file, dir.path()).unwrap(), project);
            let mut zip = ZipArchive::new(BufReader::new(File::open(&file).unwrap())).unwrap();
            let old = read_content::<Version>(&mut zip, LIBRARY, 1);
            old.map(|v| v.version)
        };
        assert_eq!(version(&project).unwrap(), 1, "still open to them");
        let zone = core_model::RoomZone::new("Publikum");
        project.room_zones.insert(zone.id, zone);
        assert!(matches!(version(&project), Err(PackageError::TooNew)));
    }
}
