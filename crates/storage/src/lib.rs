//! Keeps the project in a single SQLite file.
//!
//! Every object is stored as JSON next to its id and name. A save writes only
//! what changed, in one transaction: after a crash or power cut the file holds
//! either the old or the new state, never a mixture.

mod autosave;
mod package;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use core_model::{Command, History, ModelError, Project};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

pub use autosave::Autosave;
pub use package::{
    BACKUP_EXTENSION, PACKAGE_EXTENSION, PackageError, SongPackage, file_name, read_backup,
    write_backup,
};

/// Marks the file as ours ("OLSR").
const APPLICATION_ID: i32 = 0x4F4C_5352;

/// One entry per schema version; index 0 leads from an empty file to version 1.
/// Released entries are never changed, only new ones added.
const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE songs         (id TEXT PRIMARY KEY, name TEXT NOT NULL, data TEXT NOT NULL);
    CREATE TABLE shapes        (id TEXT PRIMARY KEY, name TEXT NOT NULL, data TEXT NOT NULL);
    CREATE TABLE interfaces    (id TEXT PRIMARY KEY, name TEXT NOT NULL, data TEXT NOT NULL);
    CREATE TABLE midi_bindings (id TEXT PRIMARY KEY, name TEXT NOT NULL, data TEXT NOT NULL);
",
    "
    CREATE TABLE settings      (id TEXT PRIMARY KEY, name TEXT NOT NULL, data TEXT NOT NULL);
",
    "
    CREATE TABLE lasers        (id TEXT PRIMARY KEY, name TEXT NOT NULL, data TEXT NOT NULL);
",
    // Mixes also keep the grid they were rendered with. Those without it can still be
    // read, but a program that does not know it would drop it when saving.
    "",
    // Not among the `TABLES`, because undo and backups must not touch the login.
    "
    CREATE TABLE login         (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
",
    // Songs of a mix have a speed. Without it the mix would be another one.
    "",
    // Mixes have layers, and parts of which only some stems are heard.
    "",
    // Songs have dimmer curves. Without them the lasers would be brighter.
    "",
    // A program that does not know these zones would send light into them.
    "
    CREATE TABLE room_zones    (id TEXT PRIMARY KEY, name TEXT NOT NULL, data TEXT NOT NULL);
",
];

const TABLES: [&str; 7] = [
    "songs",
    "shapes",
    "interfaces",
    "lasers",
    "room_zones",
    "midi_bindings",
    "settings",
];

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("Die Library ist schon in einem anderen Fenster geöffnet.")]
    InUse,
    #[error(
        "Die Library stammt von einer neueren Programmversion. Bitte das Programm aktualisieren."
    )]
    TooNew,
    #[error("Die Datei ist keine OpenLaser-Library.")]
    NotALibrary,
    #[error("Die Library ist beschädigt: {0}")]
    Damaged(String),
    #[error("Automatisches Speichern ist ausgefallen. Bitte das Programm neu starten.")]
    Stopped,
    #[error("Dateifehler: {0}")]
    Io(#[from] std::io::Error),
    #[error("Datenbankfehler: {0}")]
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseCorrupt, DatabaseLocked, NotADatabase};
        match error.sqlite_error_code() {
            Some(DatabaseBusy | DatabaseLocked) => Self::InUse,
            Some(NotADatabase) => Self::NotALibrary,
            Some(DatabaseCorrupt) => Self::Damaged(error.to_string()),
            _ => Self::Database(error),
        }
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(error: serde_json::Error) -> Self {
        Self::Damaged(error.to_string())
    }
}

impl From<ModelError> for StorageError {
    fn from(error: ModelError) -> Self {
        Self::Damaged(error.to_string())
    }
}

/// Table, then id, then name and JSON.
type Rows = BTreeMap<(&'static str, String), (String, String)>;

/// An open library file. Holds an exclusive lock, so that a second window
/// cannot overwrite changes.
pub struct Store {
    connection: Connection,
    saved: Rows,
}

impl Store {
    /// Opens or creates a library. The project is `None` for a new file. If this
    /// fails, an existing file is left as it was.
    pub fn open(path: &Path) -> Result<(Self, Option<Project>), StorageError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_millis(500))?;
        connection.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        connection.pragma_update(None, "synchronous", "FULL")?;

        // In exclusive mode the lock taken here is kept until the file is closed.
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Exclusive)?;
        let is_new = prepare(&tx)?;
        let saved = read_rows(&tx)?;
        let project = if is_new { None } else { Some(parse(&saved)?) };
        tx.commit()?;
        Ok((Self { connection, saved }, project))
    }

    /// What [`Self::save_login`] stored last.
    pub fn login(&self) -> Result<Option<String>, StorageError> {
        let row = self
            .connection
            .query_row("SELECT data FROM login", [], |row| row.get(0));
        Ok(row.optional()?)
    }

    /// Keeps the login that protects the program, or removes it.
    pub fn save_login(&mut self, login: Option<&str>) -> Result<(), StorageError> {
        match login {
            Some(data) => self.connection.execute(
                "INSERT INTO login (id, data) VALUES (1, ?1)
                 ON CONFLICT (id) DO UPDATE SET data = ?1",
                [data],
            )?,
            None => self.connection.execute("DELETE FROM login", [])?,
        };
        Ok(())
    }

    /// Writes the differences to the last save. On error the file still holds
    /// the previous state and the next call tries everything again.
    pub fn save(&mut self, project: &Project) -> Result<(), StorageError> {
        let rows = rows(project)?;
        let tx = self.connection.transaction()?;
        for (key @ (table, id), (name, data)) in &rows {
            if self.saved.get(key).is_none_or(|old| old.1 != *data) {
                tx.prepare_cached(&format!(
                    "INSERT INTO {table} (id, name, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT (id) DO UPDATE SET name = ?2, data = ?3"
                ))?
                .execute(params![id, name, data])?;
            }
        }
        for key @ (table, id) in self.saved.keys() {
            if !rows.contains_key(key) {
                tx.prepare_cached(&format!("DELETE FROM {table} WHERE id = ?1"))?
                    .execute([id])?;
            }
        }
        tx.commit()?;
        self.saved = rows;
        Ok(())
    }
}

/// Checks the file and brings its schema up to date. True for an empty file.
fn prepare(tx: &Transaction<'_>) -> Result<bool, StorageError> {
    let number = |name| tx.pragma_query_value(None, name, |row| row.get::<_, i32>(0));
    let (application, version) = (number("application_id")?, number("user_version")?);
    let has_tables = tx
        .query_row("SELECT 1 FROM sqlite_schema LIMIT 1", [], |_| Ok(()))
        .optional()?
        .is_some();
    let is_new = !has_tables && application == 0 && version == 0;
    if !is_new && application != APPLICATION_ID {
        return Err(StorageError::NotALibrary);
    }
    let version = usize::try_from(version).map_err(|_| StorageError::NotALibrary)?;
    let pending = MIGRATIONS.get(version..).ok_or(StorageError::TooNew)?;
    for migration in pending {
        tx.execute_batch(migration)?;
    }
    if !pending.is_empty() {
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    }
    Ok(is_new)
}

fn read_rows(tx: &Transaction<'_>) -> Result<Rows, StorageError> {
    let mut rows = Rows::new();
    for table in TABLES {
        let mut statement = tx.prepare(&format!("SELECT id, name, data FROM {table}"))?;
        let mut found = statement.query([])?;
        while let Some(row) = found.next()? {
            rows.insert((table, row.get(0)?), (row.get(1)?, row.get(2)?));
        }
    }
    Ok(rows)
}

/// Goes through the same checks as every other edit, so damaged data or dangling
/// references never get into the running program.
fn parse(rows: &Rows) -> Result<Project, StorageError> {
    let mut commands = Vec::with_capacity(rows.len());
    // Shapes first, because songs refer to them; MIDI notes last.
    for wanted in [
        "shapes",
        "songs",
        "interfaces",
        "lasers",
        "room_zones",
        "midi_bindings",
        "settings",
    ] {
        for ((table, id), (_, data)) in rows {
            if *table == wanted {
                commands.push(match wanted {
                    "shapes" => Command::PutShape(serde_json::from_str(data)?),
                    "songs" => Command::PutSong(serde_json::from_str(data)?),
                    "interfaces" => Command::PutInterface(serde_json::from_str(data)?),
                    "lasers" => Command::PutLaser(serde_json::from_str(data)?),
                    "room_zones" => Command::PutRoomZone(serde_json::from_str(data)?),
                    "settings" if id == "midi" => {
                        Command::PutMidiSettings(serde_json::from_str(data)?)
                    }
                    "settings" => Command::AllowAssistant(serde_json::from_str(data)?),
                    _ => Command::PutMidiBinding(serde_json::from_str(data)?),
                });
            }
        }
    }
    let mut history = History::default();
    history.execute(Command::Batch(commands))?;
    Ok(history.project().clone())
}

fn rows(project: &Project) -> Result<Rows, StorageError> {
    let mut rows = Rows::new();
    for song in project.songs.values() {
        let data = serde_json::to_string(song)?;
        rows.insert(("songs", song.id.0.to_string()), (song.title.clone(), data));
    }
    for shape in project.shapes.values() {
        let data = serde_json::to_string(shape)?;
        rows.insert(
            ("shapes", shape.id.0.to_string()),
            (shape.name.clone(), data),
        );
    }
    for interface in project.interfaces.values() {
        let data = serde_json::to_string(interface)?;
        rows.insert(
            ("interfaces", interface.id.0.to_string()),
            (interface.name.clone(), data),
        );
    }
    for laser in project.lasers.values() {
        let data = serde_json::to_string(laser)?;
        rows.insert(
            ("lasers", laser.id.0.to_string()),
            (laser.name.clone(), data),
        );
    }
    for zone in project.room_zones.values() {
        let data = serde_json::to_string(zone)?;
        rows.insert(
            ("room_zones", zone.id.0.to_string()),
            (zone.name.clone(), data),
        );
    }
    for binding in &project.midi_bindings {
        // Zero-padded, so that they load in the order of channel and note.
        let id = format!("{:02}-{:03}", binding.channel, binding.note);
        let data = serde_json::to_string(binding)?;
        rows.insert(("midi_bindings", id.clone()), (id, data));
    }
    let data = serde_json::to_string(&project.midi)?;
    let id = "midi".to_string();
    rows.insert(("settings", id.clone()), (id, data));
    let id = "assistant".to_string();
    let data = serde_json::to_string(&project.assistant_access)?;
    rows.insert(("settings", id.clone()), (id, data));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use core_model::{
        Color, CurvePoint, Geometry, InterfaceConfig, LaserCue, MidiBinding, MidiSettings,
        PlacedLaser, Point, RoomZone, SafetyZone, Shape, ShowAction, Song, TempoMap, VectorPath,
    };
    use tempfile::TempDir;

    use super::*;

    fn sample() -> Project {
        let shape = Shape::new(
            "Kreis",
            vec![VectorPath {
                color: Color::new(0.1, 0.2, 0.3),
                geometry: Geometry::Circle {
                    center: Point::new(0.1, -0.7),
                    radius: 1.0 / 3.0,
                },
            }],
        );
        let mut song = Song::new("Größe \"1\"", "Musik/größe.wav", 180.123_456_789_012_3);
        song.tempo_map = Some(TempoMap::constant(127.999_999_999_9, 0.1 + 0.2).unwrap());
        song.cues = vec![LaserCue::new(shape.id, 1.0 / 3.0, 2.0 / 7.0)];
        let mut interface = InterfaceConfig::new("Links");
        let (beat, value) = (0.1 + 0.2, 1.0 / 3.0);
        let song = song.with_dimmer(interface.id, vec![CurvePoint { beat, value }]);
        interface.sync_offset_ms = -123.4;
        interface
            .driver
            .options
            .insert("address".into(), "10.0.0.5".into());
        interface.safety.zones.push(SafetyZone {
            name: "Publikum".into(),
            outline: vec![
                Point::new(0.0, 0.0),
                Point::new(1.0, 0.0),
                Point::new(1.0, 1.0),
            ],
            max_intensity: 0.0,
            margin: 0.02,
        });
        let song_id = song.id;
        let mut history = History::default();
        history
            .execute(Command::Batch(vec![
                Command::PutShape(shape),
                Command::PutSong(Box::new(song)),
                Command::PutLaser(PlacedLaser::new("Turm links", Some(interface.id))),
                Command::PutInterface(interface),
                Command::PutRoomZone(RoomZone::new("Publikum")),
                Command::PutMidiBinding(MidiBinding {
                    channel: 0,
                    note: 9,
                    action: ShowAction::Load { song: song_id },
                }),
                Command::PutMidiBinding(MidiBinding {
                    channel: 0,
                    note: 60,
                    action: ShowAction::Play,
                }),
                Command::PutMidiSettings(MidiSettings {
                    follow: true,
                    ..Default::default()
                }),
                Command::AllowAssistant(true),
            ]))
            .unwrap();
        history.project().clone()
    }

    fn saved_library() -> (TempDir, std::path::PathBuf, Project) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("library.sqlite");
        let project = sample();
        let (mut store, loaded) = Store::open(&path).unwrap();
        assert!(loaded.is_none(), "new file");
        store.save(&project).unwrap();
        (dir, path, project)
    }

    fn load(path: &Path) -> Project {
        Store::open(path).unwrap().1.unwrap()
    }

    #[test]
    fn everything_comes_back_identical() {
        let (_dir, path, project) = saved_library();
        assert_eq!(load(&path), project);
    }

    #[test]
    fn library_from_before_the_placed_lasers_still_opens() {
        let (_dir, path, mut project) = saved_library();
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "DROP TABLE lasers; DROP TABLE login; DROP TABLE room_zones;
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        project.lasers.clear();
        project.room_zones.clear();
        assert_eq!(load(&path), project);
        // And from then on it can hold them.
        project = sample();
        Store::open(&path).unwrap().0.save(&project).unwrap();
        assert_eq!(load(&path), project);
    }

    #[test]
    fn library_from_before_the_grids_of_mixes_still_opens() {
        let (_dir, path, mut project) = saved_library();
        let map = TempoMap::constant(120.0, 0.0).unwrap();
        project.songs.values_mut().next().unwrap().mix_grid = Some(map);
        Store::open(&path).unwrap().0.save(&project).unwrap();
        assert_eq!(load(&path), project);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "UPDATE songs SET data = json_remove(data, '$.mix_grid');
                 DROP TABLE login;
                 DROP TABLE room_zones;
                 PRAGMA user_version = 3;",
            )
            .unwrap();
        project.songs.values_mut().next().unwrap().mix_grid = None;
        project.room_zones.clear();
        assert_eq!(load(&path), project);
        // Now older versions of the program refuse it.
        let version =
            Connection::open(&path)
                .unwrap()
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0));
        assert_eq!(version.unwrap(), MIGRATIONS.len() as i64);
    }

    #[test]
    fn login_stays_until_it_is_removed() {
        let (_dir, path, mut project) = saved_library();
        project.room_zones.clear();
        // From before there was a login.
        Connection::open(&path)
            .unwrap()
            .execute_batch("DROP TABLE login; DROP TABLE room_zones; PRAGMA user_version = 4;")
            .unwrap();
        let mut store = Store::open(&path).unwrap().0;
        assert_eq!(store.login().unwrap(), None);
        for data in ["first", "second"] {
            store.save_login(Some(data)).unwrap();
            store.save(&Project::default()).unwrap();
            store.save(&project).unwrap();
        }
        drop(store);
        let (mut store, loaded) = Store::open(&path).unwrap();
        assert_eq!(store.login().unwrap().as_deref(), Some("second"));
        assert_eq!(loaded, Some(project));
        store.save_login(None).unwrap();
        assert_eq!(store.login().unwrap(), None);
    }

    #[test]
    fn changes_and_removals_are_saved() {
        let (_dir, path, mut project) = saved_library();
        {
            let (mut store, _) = Store::open(&path).unwrap();
            project.midi_bindings.remove(0);
            project.songs.clear();
            project.interfaces.values_mut().next().unwrap().name = "Rechts".into();
            store.save(&project).unwrap();
        }
        assert_eq!(load(&path), project);
        // An empty library is still an existing one.
        Store::open(&path)
            .unwrap()
            .0
            .save(&Project::default())
            .unwrap();
        assert_eq!(load(&path), Project::default());
    }

    #[test]
    fn save_that_breaks_off_keeps_the_old_state() {
        let (_dir, path, project) = saved_library();
        {
            let (mut store, _) = Store::open(&path).unwrap();
            store
                .connection
                .execute_batch(
                    "CREATE TEMP TRIGGER fail BEFORE DELETE ON songs
                     BEGIN SELECT RAISE(ABORT, 'simulated'); END;",
                )
                .unwrap();
            // New shape is written first, then removing the song fails.
            let mut changed = project.clone();
            let shape = Shape::new("Neu", changed.shapes.values().next().unwrap().paths.clone());
            changed.shapes.insert(shape.id, shape);
            changed.midi_bindings.clear();
            changed.songs.clear();
            assert!(store.save(&changed).is_err());
            store
                .connection
                .execute_batch("DROP TRIGGER fail;")
                .unwrap();
            drop(store);
            assert_eq!(load(&path), project);
            let (mut store, _) = Store::open(&path).unwrap();
            store.save(&changed).unwrap();
            drop(store);
            assert_eq!(load(&path), changed);
        }
    }

    #[test]
    fn unusable_files_are_refused_and_left_alone() {
        let edit = |sql: &str| {
            let (dir, path, _) = saved_library();
            Connection::open(&path).unwrap().execute_batch(sql).unwrap();
            (dir, path)
        };
        let text = tempfile::tempdir().unwrap();
        let text_path = text.path().join("notes.txt");
        std::fs::write(&text_path, "Einkaufsliste, aber ziemlich lang ".repeat(50)).unwrap();
        let foreign = tempfile::tempdir().unwrap();
        let foreign_path = foreign.path().join("other.sqlite");
        Connection::open(&foreign_path)
            .unwrap()
            .execute_batch("CREATE TABLE t (x);")
            .unwrap();

        let (_a, too_new) = edit("PRAGMA user_version = 99;");
        let (_b, bad_json) = edit("UPDATE songs SET data = '{';");
        let (_c, dangling) = edit("DELETE FROM shapes;");
        type Check = fn(&StorageError) -> bool;
        let cases: [(&Path, Check); 5] = [
            (&text_path, |e| matches!(e, StorageError::NotALibrary)),
            (&foreign_path, |e| matches!(e, StorageError::NotALibrary)),
            (&too_new, |e| matches!(e, StorageError::TooNew)),
            (&bad_json, |e| matches!(e, StorageError::Damaged(_))),
            (&dangling, |e| matches!(e, StorageError::Damaged(_))),
        ];
        for (path, expected) in cases {
            let before = std::fs::read(path).unwrap();
            let error = Store::open(path).err().expect("must be refused");
            assert!(expected(&error), "{path:?}: {error:?}");
            assert_eq!(std::fs::read(path).unwrap(), before, "{path:?}");
        }
    }

    #[test]
    fn second_window_is_refused() {
        let (_dir, path, project) = saved_library();
        let first = Store::open(&path).unwrap();
        assert!(matches!(Store::open(&path), Err(StorageError::InUse)));
        drop(first);
        assert_eq!(load(&path), project);
    }
}
