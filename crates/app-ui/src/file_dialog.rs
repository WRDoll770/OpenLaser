//! Asks for files without ever holding up the window: blackout has to work while
//! the dialog is open.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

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

/// How long Escape still counts after the dialog lost the keyboard.
const LINGER: Duration = Duration::from_millis(100);

/// The dialog has the keyboard while it is open, so the window never hears of
/// the Escape key. This one asks the keyboard itself. The space bar is left
/// alone, because it belongs to file names there.
#[derive(Default)]
pub struct DialogEscape {
    /// When a dialog last had the keyboard.
    in_dialog: Option<Instant>,
}

impl DialogEscape {
    /// To be asked all the time, by any thread. Keys pressed in other programs do
    /// not count.
    pub fn is_down(&mut self) -> bool {
        let in_dialog = SHOWING.load(Relaxed) > 0 && is_in_front();
        self.check(in_dialog, Instant::now(), escape_is_down)
    }

    /// Escape also closes the dialog, which may be gone before anybody has asked
    /// for the key.
    fn check(&mut self, in_dialog: bool, now: Instant, is_down: impl FnOnce() -> bool) -> bool {
        if in_dialog {
            self.in_dialog = Some(now);
        }
        self.in_dialog
            .is_some_and(|last| now.duration_since(last) < LINGER)
            && is_down()
    }
}

#[cfg(target_os = "macos")]
fn escape_is_down() -> bool {
    use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};

    const ESCAPE: u16 = 53;
    CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, ESCAPE)
}

/// Whether OpenLaser is the program with the keyboard.
#[cfg(target_os = "macos")]
fn is_in_front() -> bool {
    objc2_app_kit::NSRunningApplication::currentApplication().isActive()
}

#[cfg(windows)]
fn escape_is_down() -> bool {
    winsafe::GetAsyncKeyState(winsafe::co::VK::ESCAPE)
}

/// Whether the window with the keyboard is one of ours. Dialogs are.
#[cfg(windows)]
fn is_in_front() -> bool {
    winsafe::HWND::GetForegroundWindow()
        .is_some_and(|window| window.GetWindowThreadProcessId().1 == std::process::id())
}

/// Wayland tells nobody about keys that go to other windows. The blackout
/// button has to do while a dialog is open.
#[cfg(not(any(target_os = "macos", windows)))]
fn escape_is_down() -> bool {
    false
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_in_front() -> bool {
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

    /// On macOS and Windows this really asks the system, which must neither fail
    /// nor need a permission. Nobody presses keys during the test.
    #[test]
    fn keyboard_can_be_asked_from_any_thread() {
        let asked = std::thread::spawn(|| {
            let _showing = Showing::new();
            assert!(SHOWING.load(Relaxed) > 0);
            // Also if no window of the test is in front.
            DialogEscape::default().is_down() || escape_is_down()
        });
        assert!(!asked.join().unwrap());
    }

    #[test]
    fn escape_counts_although_it_has_closed_the_dialog() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut escape = DialogEscape::default();
        // Pressed in another program, without a dialog.
        assert!(!escape.check(false, at(0), || true));

        assert!(!escape.check(true, at(5), || false));
        assert!(escape.check(false, at(20), || true));

        // Later it belongs to somebody else again.
        assert!(!escape.check(false, at(500), || true));
    }

    #[cfg(windows)]
    mod windows {
        use std::process::Command;
        use std::thread::sleep;

        use winsafe::{HwKbMouse, KEYBDINPUT, SendInput, co};

        use super::super::*;

        fn until(what: &str, mut done: impl FnMut() -> bool) {
            let start = Instant::now();
            while !done() {
                assert!(start.elapsed() < Duration::from_secs(20), "{what}");
                sleep(Duration::from_millis(20));
            }
        }

        fn key(flags: co::KEYEVENTF) {
            let input = KEYBDINPUT {
                wVk: co::VK::ESCAPE,
                dwFlags: flags,
                ..Default::default()
            };
            SendInput(&[HwKbMouse::Kb(input)]).unwrap();
        }

        /// A short tap on Escape. Whether somebody who asks as often as the show
        /// thread gets to know.
        fn tap() -> bool {
            let watch = std::thread::spawn(|| {
                let start = Instant::now();
                let mut escape = DialogEscape::default();
                let (mut seen, mut old, mut trace) = (false, false, Vec::new());
                while start.elapsed() < Duration::from_millis(500) {
                    let (key, showing) = (escape_is_down(), SHOWING.load(Relaxed));
                    let front = is_in_front();
                    old |= key && showing > 0 && front;
                    if key {
                        trace.push((start.elapsed().as_millis(), showing, front));
                    }
                    seen |= escape.is_down();
                    sleep(Duration::from_millis(5));
                }
                println!("TAP old={old} new={seen} {trace:?}");
                seen
            });
            sleep(Duration::from_millis(100));
            key(co::KEYEVENTF::default());
            sleep(Duration::from_millis(50));
            key(co::KEYEVENTF::KEYUP);
            watch.join().unwrap()
        }

        fn open() -> FileDialog {
            let mut dialog = FileDialog::default();
            dialog.open(Question::ImportSongs);
            until("the dialog does not come to the front", is_in_front);
            // Until it listens to keys.
            sleep(Duration::from_millis(500));
            assert!(!DialogEscape::default().is_down());
            dialog
        }

        fn wait_for_end(mut dialog: FileDialog) {
            until("the dialog stays open", || {
                assert!(dialog.take().is_empty());
                !dialog.is_open()
            });
        }

        #[test]
        #[ignore = "opens windows and presses keys"]
        fn escape_counts_in_our_dialog_only() {
            // The key also closes the dialog, which must not be quicker.
            for _ in 0..5 {
                let dialog = open();
                assert!(tap());
                wait_for_end(dialog);
            }

            let dialog = open();
            let mut other = Command::new("notepad.exe").spawn().unwrap();
            until("the other program stays behind", || !is_in_front());
            sleep(Duration::from_millis(500));
            let seen = tap();
            other.kill().unwrap();
            other.wait().unwrap();
            assert!(!seen);
            until("the dialog does not come back", is_in_front);
            assert!(tap());
            wait_for_end(dialog);
        }
    }
}
