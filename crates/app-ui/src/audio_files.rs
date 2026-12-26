//! Looks for songs on this computer, for an assistant. Slow disks and questions of
//! the system for permission take their time, so never on the thread of the window.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::file_dialog::Question;

/// More than anybody wants to read.
const MOST_FILES: usize = 200;
const MOST_FOLDERS_DEEP: usize = 12;
/// The assistant waits only a little longer.
const PATIENCE: Duration = Duration::from_secs(8);
/// Folders that look like one file to the user.
const BUNDLES: [&str; 6] = [
    "app",
    "musiclibrary",
    "photoslibrary",
    "tvlibrary",
    "logicx",
    "band",
];

/// Whether this is a file that can be imported, by its name.
pub fn is_song(path: &Path) -> bool {
    has_extension(path, Question::ImportSongs.extensions())
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    let extension = path.extension().unwrap_or_default();
    extensions.iter().any(|e| extension.eq_ignore_ascii_case(e))
}

/// macOS writes "ü" as "u" and dots, others as one letter. Windows takes both `/`
/// and `\` between folders.
pub fn same_letters(path: &Path) -> String {
    let path: PathBuf = path.components().collect();
    path.to_string_lossy().nfc().collect()
}

/// `~/Music` stands for a folder of the user.
pub fn absolute(path: &str) -> Result<PathBuf, String> {
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let dirs = directories::UserDirs::new().ok_or("this user has no home folder")?;
            dirs.home_dir().join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(path),
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("{} is not an absolute path", path.display()))
    }
}

/// Where songs usually are.
pub fn usual_folders() -> Vec<PathBuf> {
    let Some(dirs) = directories::UserDirs::new() else {
        return Vec::new();
    };
    let folders = [
        dirs.audio_dir(),
        dirs.download_dir(),
        dirs.desktop_dir(),
        dirs.document_dir(),
    ];
    folders.into_iter().flatten().map(Path::to_owned).collect()
}

/// All songs below the folders with every word of `query` in their path. `known`
/// are those in the library, as [`same_letters`] writes them. What OpenLaser itself
/// has written into `own` is left out.
pub fn find(folders: &[PathBuf], query: &str, known: &BTreeSet<String>, own: &[PathBuf]) -> Value {
    let start = Instant::now();
    let lower = |text: &str| text.nfc().collect::<String>().to_lowercase();
    let query = lower(query);
    let words: Vec<_> = query.split_whitespace().collect();
    let mut files = Vec::new();
    let mut unreadable = Vec::new();
    let mut complete = true;
    // Nearest first, in case it takes too long.
    let mut waiting: VecDeque<_> = folders.iter().map(|f| (f.clone(), f, 0)).collect();
    'search: while let Some((folder, root, depth)) = waiting.pop_front() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) => {
                unreadable.push(format!("{}: {error}", folder.display()));
                continue;
            }
        };
        for entry in entries.flatten() {
            if files.len() >= MOST_FILES || start.elapsed() > PATIENCE {
                complete = false;
                break 'search;
            }
            // Links are not followed, they could lead round in circles.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                if has_extension(&path, &BUNDLES) || own.contains(&path) {
                    continue;
                }
                if depth < MOST_FOLDERS_DEEP {
                    waiting.push_back((path, root, depth + 1));
                } else {
                    complete = false;
                }
            } else if kind.is_file() && is_song(&path) {
                let below = path.strip_prefix(root).unwrap_or(&path);
                let name = lower(&below.to_string_lossy());
                if !words.iter().all(|word| name.contains(word)) {
                    continue;
                }
                let size = entry.metadata().map_or(0, |data| data.len());
                files.push(json!({
                    "path": path.to_string_lossy(),
                    "size_mb": (size as f64 / 1e5).round() / 10.0,
                    "in_library": known.contains(&same_letters(&path)),
                }));
            }
        }
    }
    json!({"files": files, "complete": complete, "unreadable_folders": unreadable})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn songs_are_found_by_the_words_in_their_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        for file in [
            "Bu\u{308}hne/Fu\u{308}r Elise.MP3",
            "Bu\u{308}hne/text.txt",
            "Other/Elise.wav",
            ".hidden/Elise.wav",
            "Garage.app/Elise.wav",
            "Stems/Elise.wav",
        ] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "x").unwrap();
        }
        let other = root.join("Other/Elise.wav");
        let known = BTreeSet::from([same_letters(&other)]);
        let own = [root.join("Stems")];
        let folders = [root.clone(), root.join("missing")];
        let paths = |found: &Value| -> Vec<String> {
            let files = found["files"].as_array().unwrap().iter();
            files
                .map(|f| f["path"].as_str().unwrap().to_owned())
                .collect()
        };
        let all = find(&folders, "", &known, &own);
        assert_eq!(paths(&all).len(), 2, "{all}");
        assert_eq!(all["complete"], true);
        assert_eq!(all["unreadable_folders"].as_array().unwrap().len(), 1);
        let one = find(&folders, "elise B\u{fc}hne", &known, &own);
        assert_eq!(paths(&one).len(), 1, "{one}");
        assert_eq!(one["files"][0]["in_library"], false);
        let other = find(&folders, "other", &known, &own);
        assert_eq!(other["files"][0]["in_library"], true);
        assert!(paths(&find(&folders, "nothing", &known, &own)).is_empty());
    }

    #[test]
    fn paths_have_to_be_absolute() {
        assert!(absolute("Music/a.wav").is_err());
        assert!(absolute("~someone/a.wav").is_err());
        let home = directories::UserDirs::new().unwrap();
        assert_eq!(absolute("~").unwrap(), home.home_dir());
        assert_eq!(absolute("~/a.wav").unwrap(), home.home_dir().join("a.wav"));
        let here = std::env::current_dir().unwrap();
        assert_eq!(absolute(here.to_str().unwrap()).unwrap(), here);
    }
}
