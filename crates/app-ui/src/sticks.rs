//! Recovery sticks: ordinary USB sticks with one small file more. Everything else
//! on them stays as it is.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use crate::login::Key;

const PREFIX: &str = "OpenLaser-Wiederherstellung-";
const ENDING: &str = ".key";
const FIRST_LINE: &str = "OpenLaser Wiederherstellungsstick";
/// How often to look for sticks that have been plugged in.
const EVERY: Duration = Duration::from_secs(1);
/// Nobody needs more on one stick.
const MOST_KEYS: usize = 20;

/// A stick that is plugged in.
#[derive(Debug, Clone, PartialEq)]
pub struct Plugged {
    pub name: String,
    pub folder: PathBuf,
    pub keys: Vec<Key>,
}

/// Names and folders of the drives that can be taken out. `None` if the system
/// does not say, which is not the same as no drive.
type Drives = Arc<dyn Fn() -> Option<Vec<(String, PathBuf)>> + Send + Sync>;

/// Looks and writes in threads of its own: sticks are slow, and macOS may ask
/// the user for permission first.
pub struct Sticks {
    drives: Drives,
    search: Option<Receiver<Vec<Plugged>>>,
    searched: Option<Instant>,
    /// `None` until the first search is done.
    plugged: Option<Vec<Plugged>>,
    /// Found by the search before.
    earlier: Vec<Plugged>,
    /// The stick that is being set up.
    writing: Option<Writing>,
}

struct Writing {
    name: String,
    user: String,
    result: Receiver<Result<Key, String>>,
}

impl Default for Sticks {
    fn default() -> Self {
        Self::with(Arc::new(removable_drives))
    }
}

impl Sticks {
    pub fn with(drives: Drives) -> Self {
        Self {
            drives,
            search: None,
            searched: None,
            plugged: None,
            earlier: Vec::new(),
            writing: None,
        }
    }

    /// What was plugged in a moment ago. Only looks while somebody keeps asking.
    pub fn plugged(&mut self) -> &[Plugged] {
        match self.search.as_ref().map(Receiver::try_recv) {
            Some(Ok(plugged)) => {
                self.earlier = self.plugged.replace(plugged).unwrap_or_default();
                self.search = None;
            }
            Some(Err(TryRecvError::Empty)) => {}
            Some(Err(TryRecvError::Disconnected)) => self.search = None,
            None if self.searched.is_none_or(|at| at.elapsed() >= EVERY) => {
                self.searched = Some(Instant::now());
                let (sender, result) = channel();
                self.search = Some(result);
                let drives = self.drives.clone();
                std::thread::spawn(move || {
                    // Without an answer the last one stays.
                    let Some(drives) = drives() else { return };
                    let plugged = drives.into_iter().map(|(name, folder)| Plugged {
                        keys: read_keys(&folder),
                        name,
                        folder,
                    });
                    // The window may be closed already.
                    let _ = sender.send(plugged.collect());
                });
            }
            None => {}
        }
        self.plugged.as_deref().unwrap_or_default()
    }

    /// Whether there has been a search since the last [`Self::look_again`].
    pub fn has_looked(&self) -> bool {
        self.plugged.is_some()
    }

    /// Forgets what was found. The next search starts at once.
    pub fn look_again(&mut self) {
        self.search = None;
        self.searched = None;
        self.plugged = None;
        self.earlier.clear();
    }

    /// Whether the stick with this key is plugged in. A single search that misses
    /// it does not count, because sticks can be slow to answer.
    pub fn holds(&self, id: &str) -> bool {
        let both = self.plugged.iter().flatten().chain(&self.earlier);
        both.flat_map(|p| &p.keys).any(|key| key.id == id)
    }

    /// Puts a new key on a stick.
    pub fn set_up(&mut self, name: String, user: String, folder: PathBuf) {
        let (sender, result) = channel();
        self.writing = Some(Writing { name, user, result });
        std::thread::spawn(move || {
            let key = Key::new().and_then(|key| {
                let written = write_key(&folder, &key);
                written.map_err(|e| format!("Der Stick lässt sich nicht beschreiben: {e}"))?;
                Ok(key)
            });
            let _ = sender.send(key);
        });
    }

    pub fn is_writing(&self) -> bool {
        self.writing.is_some()
    }

    /// Name, user and key of a stick that has just been set up, once.
    pub fn written(&mut self) -> Option<Result<(String, String, Key), String>> {
        let result = match self.writing.as_ref()?.result.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("Das Einrichten ist abgebrochen.".into()),
            Ok(result) => result,
        };
        let Writing { name, user, .. } = self.writing.take()?;
        self.searched = None;
        Some(result.map(|key| (name, user, key)))
    }
}

fn removable_drives() -> Option<Vec<(String, PathBuf)>> {
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    let removable = disks.iter().filter(|disk| {
        // The system itself may run from a stick.
        disk.is_removable() && disk.mount_point() != Path::new("/")
    });
    let mut drives: Vec<_> = removable
        .map(|disk| {
            let folder = disk.mount_point().to_owned();
            // On Windows the folder is only a drive letter.
            let name = match folder.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => format!("{} {}", disk.name().to_string_lossy(), folder.display()),
            };
            (name.trim().to_owned(), folder)
        })
        .collect();
    drives.sort();
    drives.dedup();
    Some(drives)
}

pub(crate) fn write_key(folder: &Path, key: &Key) -> std::io::Result<()> {
    let path = folder.join(format!("{PREFIX}{}{ENDING}", key.id));
    // Never in the place of an existing file.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let text = format!(
        "{FIRST_LINE}\n{}\n{}\nDiese Datei setzt das Passwort von OpenLaser zurück. Nicht löschen und nicht weitergeben.\n",
        key.id, key.secret
    );
    let result = file
        .write_all(text.as_bytes())
        // The stick may be pulled out right afterwards.
        .and_then(|()| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(&path);
    }
    result
}

fn read_keys(folder: &Path) -> Vec<Key> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let named = files.filter(|file| {
        let name = file.file_name();
        let name = name.to_string_lossy();
        name.starts_with(PREFIX) && name.ends_with(ENDING)
    });
    named
        .filter_map(|file| read_key(&file.path()))
        .take(MOST_KEYS)
        .collect()
}

fn read_key(path: &Path) -> Option<Key> {
    // A pipe or the like would never end.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(1000).read_to_string(&mut text).ok()?;
    let mut lines = text.lines();
    if lines.next()? != FIRST_LINE {
        return None;
    }
    Some(Key {
        id: lines.next()?.to_owned(),
        secret: lines.next()?.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_joins_the_other_files_on_the_stick() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        std::fs::write(folder.join("Urlaub.jpg"), "picture").unwrap();
        std::fs::write(folder.join(format!("{PREFIX}x{ENDING}")), "something else").unwrap();
        let keys = [Key::new().unwrap(), Key::new().unwrap()];
        for key in &keys {
            write_key(folder, key).unwrap();
        }
        assert!(write_key(folder, &keys[0]).is_err(), "never overwritten");
        let found = read_keys(folder);
        assert_eq!(found.len(), 2);
        assert!(keys.iter().all(|key| found.contains(key)));
        let picture = std::fs::read_to_string(folder.join("Urlaub.jpg"));
        assert_eq!(picture.unwrap(), "picture");
        assert!(read_keys(&folder.join("missing")).is_empty());
        assert!(write_key(&folder.join("missing"), &keys[0]).is_err());
    }

    /// Asks the real system, which must neither fail nor list its own disk.
    #[test]
    fn system_disk_is_no_stick() {
        let drives = removable_drives().unwrap();
        assert!(drives.iter().all(|(_, folder)| folder != Path::new("/")));
    }
}
