//! Asks for files without ever holding up the window: blackout has to work while
//! the dialog is open.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use storage::{BACKUP_EXTENSION, PACKAGE_EXTENSION};

/// What the user is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question {
    ImportSongs,
    ExportSong,
    SaveBackup,
    OpenBackup,
}

impl Question {
    fn title(self) -> &'static str {
        match self {
            Self::ImportSongs => "Songs importieren",
            Self::ExportSong => "Song exportieren",
            Self::SaveBackup => "Backup der Library sichern",
            Self::OpenBackup => "Backup der Library einspielen",
        }
    }

    pub(crate) fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::ImportSongs => &[
                "wav",
                "flac",
                "mp3",
                "m4a",
                "mp4",
                "aac",
                "ogg",
                "aif",
                "aiff",
                PACKAGE_EXTENSION,
            ],
            Self::ExportSong => &[PACKAGE_EXTENSION],
            Self::SaveBackup | Self::OpenBackup => &[BACKUP_EXTENSION],
        }
    }
}

/// How many dialogs are on the screen.
static SHOWING: AtomicUsize = AtomicUsize::new(0);

/// Belongs to one dialog for as long as it is on the screen.
struct Showing;

impl Showing {
    fn new() -> Self {
        SHOWING.fetch_add(1, Relaxed);
        Self
    }
}

impl Drop for Showing {
    fn drop(&mut self) {
        SHOWING.fetch_sub(1, Relaxed);
    }
}

/// The dialog has the keyboard while it is open, so the window never hears of
/// the Escape key. This one asks the keyboard itself. The space bar is left
/// alone, because it belongs to file names there.
pub fn escape_in_dialog() -> bool {
    SHOWING.load(Relaxed) > 0 && escape_is_down()
}

/// Any thread may ask. Keys pressed in other programs do not count.
#[cfg(target_os = "macos")]
fn escape_is_down() -> bool {
    use objc2_app_kit::NSRunningApplication;
    use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};

    const ESCAPE: u16 = 53;
    CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, ESCAPE)
        && NSRunningApplication::currentApplication().isActive()
}

/// Asking is only possible on macOS without `unsafe`. Elsewhere the blackout
/// button has to do while a dialog is open.
#[cfg(not(target_os = "macos"))]
fn escape_is_down() -> bool {
    false
}

#[derive(Default)]
pub struct FileDialog {
    answer: Option<Receiver<Vec<PathBuf>>>,
}

impl FileDialog {
    pub fn is_open(&self) -> bool {
        self.answer.is_some()
    }

    /// Call it on the main thread, macOS insists on that.
    pub fn open(&mut self, question: Question) {
        let (tx, rx) = channel();
        self.answer = Some(rx);
        ask(question, tx);
    }

    /// Asks where to put a file. Also only on the main thread.
    pub fn save(&mut self, question: Question, name: &str) {
        let (tx, rx) = channel();
        self.answer = Some(rx);
        ask_where(question, name, tx);
    }

    /// The chosen files, once.
    pub fn take(&mut self) -> Vec<PathBuf> {
        let Some(answer) = &self.answer else {
            return Vec::new();
        };
        match answer.try_recv() {
            Err(TryRecvError::Empty) => Vec::new(),
            result => {
                self.answer = None;
                result.unwrap_or_default()
            }
        }
    }
}

/// Without a parent window the dialog blocks nothing here.
#[cfg(not(target_os = "macos"))]
fn ask(question: Question, answer: Sender<Vec<PathBuf>>) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(question.title())
        .add_filter("OpenLaser", question.extensions())
        .pick_files();
    let showing = Showing::new();
    std::thread::spawn(move || {
        let _showing = showing;
        let files = pollster::block_on(dialog).unwrap_or_default();
        // The window may be closed already.
        let _ = answer.send(files.iter().map(|f| f.path().to_owned()).collect());
    });
}

#[cfg(not(target_os = "macos"))]
fn ask_where(question: Question, name: &str, answer: Sender<Vec<PathBuf>>) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(question.title())
        .add_filter("OpenLaser", question.extensions())
        .set_file_name(name)
        .save_file();
    let showing = Showing::new();
    std::thread::spawn(move || {
        let _showing = showing;
        let file = pollster::block_on(dialog);
        let _ = answer.send(file.iter().map(|f| f.path().to_owned()).collect());
    });
}

#[cfg(target_os = "macos")]
fn message(question: Question) -> objc2::rc::Retained<objc2_foundation::NSString> {
    let text = format!("{}. Esc löst auch hier Blackout aus.", question.title());
    objc2_foundation::NSString::from_str(&text)
}

/// `rfd` would attach the dialog to the window here, which then takes no clicks.
/// This one is a window of its own.
#[cfg(target_os = "macos")]
fn ask(question: Question, answer: Sender<Vec<PathBuf>>) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};
    use objc2_uniform_type_identifiers::UTType;

    // Dropping `answer` counts as "nothing chosen".
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let panel = NSOpenPanel::openPanel(main);
    panel.setMessage(Some(&message(question)));
    panel.setAllowsMultipleSelection(question == Question::ImportSongs);
    let types = question.extensions().iter();
    let types = types.filter_map(|e| UTType::typeWithFilenameExtension(&NSString::from_str(e)));
    let types: Vec<_> = types.collect();
    panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    let chosen = panel.clone();
    // The block may live on after its call, so the dialog is counted out by hand.
    let showing = std::cell::Cell::new(Some(Showing::new()));
    let done = block2::RcBlock::new(move |response| {
        drop(showing.take());
        let mut files = Vec::new();
        if response == NSModalResponseOK {
            let paths = chosen.URLs().into_iter().filter_map(|url| url.path());
            files.extend(paths.map(|path| PathBuf::from(path.to_string())));
        }
        let _ = answer.send(files);
    });
    panel.beginWithCompletionHandler(&done);
}

#[cfg(target_os = "macos")]
fn ask_where(question: Question, name: &str, answer: Sender<Vec<PathBuf>>) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSSavePanel};
    use objc2_foundation::NSString;

    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let panel = NSSavePanel::savePanel(main);
    panel.setMessage(Some(&message(question)));
    panel.setNameFieldStringValue(&NSString::from_str(name));
    let chosen = panel.clone();
    // The block may live on after its call, so the dialog is counted out by hand.
    let showing = std::cell::Cell::new(Some(Showing::new()));
    let done = block2::RcBlock::new(move |response| {
        drop(showing.take());
        let file = chosen.URL().filter(|_| response == NSModalResponseOK);
        let path = file.and_then(|url| url.path());
        let _ = answer.send(path.iter().map(|p| PathBuf::from(p.to_string())).collect());
    });
    panel.beginWithCompletionHandler(&done);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On macOS this really asks the system, which must neither fail nor need a
    /// permission. Nobody presses keys during the test.
    #[test]
    fn keyboard_can_be_asked_from_any_thread() {
        let asked = std::thread::spawn(|| {
            let _showing = Showing::new();
            assert!(SHOWING.load(Relaxed) > 0);
            escape_in_dialog()
        });
        assert!(!asked.join().unwrap());
    }
}
