//! Keeps the computer from slowing the show down when nobody is touching it.

#[cfg(target_os = "linux")]
use std::time::Duration;

/// While this exists, macOS neither slows the app down because its window is
/// hidden ("App Nap") nor goes to sleep because nobody uses the computer. A show
/// that is run by MIDI notes or timecode looks just like that. The screen may
/// still turn off and lock, and closing the lid still means sleep.
#[cfg(target_os = "macos")]
pub struct Awake {
    /// Ends when released.
    _activity:
        objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
}

#[cfg(target_os = "macos")]
impl Awake {
    pub fn new() -> Self {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

        let options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
        let reason = NSString::from_str("A laser show may run at any time");
        Self {
            _activity: NSProcessInfo::processInfo()
                .beginActivityWithOptions_reason(options, &reason),
        }
    }
}

/// While this exists, systemd-logind refuses to suspend or hibernate the
/// computer. The desktops ask logind too when nobody uses the computer, so this
/// also stops them. The screen may still turn off and lock, and closing the lid
/// still means sleep. Without logind the show runs just the same.
#[cfg(target_os = "linux")]
pub struct Awake {
    /// Ends when closed.
    _lock: Option<zbus::zvariant::OwnedFd>,
}

#[cfg(target_os = "linux")]
impl Awake {
    pub fn new() -> Self {
        Self::ask(zbus::blocking::connection::Builder::system())
    }

    fn ask(bus: zbus::Result<zbus::blocking::connection::Builder>) -> Self {
        // The window opens only after the answer, so do not wait long for it.
        let lock = bus
            .and_then(|bus| bus.method_timeout(Duration::from_secs(2)).build())
            .and_then(|connection| sleep_lock(&connection));
        if let Err(error) = &lock {
            eprintln!("Der Ruhezustand lässt sich nicht verhindern: {error}");
        }
        Self { _lock: lock.ok() }
    }
}

/// Asks for a lock on "sleep", not on "idle": GNOME ignores the latter, and KDE
/// keeps the screen on for it.
#[cfg(target_os = "linux")]
fn sleep_lock(connection: &zbus::blocking::Connection) -> zbus::Result<zbus::zvariant::OwnedFd> {
    let answer = connection.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Inhibit",
        &(
            "sleep",
            "OpenLaser",
            "Eine Lasershow kann jederzeit laufen",
            "block",
        ),
    )?;
    answer.body().deserialize()
}

/// While this exists, Windows does not go to sleep because nobody uses the
/// computer. It does not slow down programs that play sound anyway. The screen
/// may still turn off and lock, and closing the lid still means sleep. Belongs
/// to the thread that made it and ends with that thread.
#[cfg(windows)]
pub struct Awake {
    /// Ends when dropped.
    _request: Option<keepawake::KeepAwake>,
}

#[cfg(windows)]
impl Awake {
    pub fn new() -> Self {
        let request = keepawake::Builder::default().idle(true).create();
        if let Err(error) = &request {
            eprintln!("Der Ruhezustand lässt sich nicht verhindern: {error}");
        }
        Self {
            _request: request.ok(),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::{ErrorKind, Read};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;

    use zbus::blocking::connection::Builder;

    use super::*;

    type Request = [String; 4];

    /// Stands in for logind: hands out locks and passes on what was asked for,
    /// with the end of the lock that notices when it is released.
    struct Logind(mpsc::Sender<(Request, UnixStream)>);

    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl Logind {
        fn inhibit(
            &self,
            what: String,
            who: String,
            why: String,
            mode: String,
        ) -> zbus::zvariant::OwnedFd {
            let (lock, watch) = UnixStream::pair().unwrap();
            self.0.send(([what, who, why, mode], watch)).unwrap();
            std::os::fd::OwnedFd::from(lock).into()
        }
    }

    /// Asks a logind made by `serve`, without a bus in between.
    fn ask(
        serve: impl FnOnce(Builder<'static>) -> Builder<'static> + Send + 'static,
    ) -> (Awake, zbus::blocking::Connection) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let logind = std::thread::spawn(move || {
            let builder = Builder::async_io_unix_stream(theirs)
                .server(zbus::Guid::generate())
                .unwrap()
                .p2p();
            serve(builder).build().unwrap()
        });
        let awake = Awake::ask(Ok(Builder::async_io_unix_stream(ours).p2p()));
        (awake, logind.join().unwrap())
    }

    #[test]
    fn the_computer_may_not_sleep_until_released() {
        let (sender, requests) = mpsc::channel();
        let (awake, _logind) = ask(move |builder| {
            builder
                .serve_at("/org/freedesktop/login1", Logind(sender))
                .unwrap()
        });

        let ([what, who, _, mode], mut watch) = requests.try_recv().unwrap();
        assert_eq!([&*what, &*who, &*mode], ["sleep", "OpenLaser", "block"]);
        watch.set_nonblocking(true).unwrap();
        let held = watch.read(&mut [0]).unwrap_err();
        assert_eq!(held.kind(), ErrorKind::WouldBlock);

        drop(awake);
        watch.set_nonblocking(false).unwrap();
        assert_eq!(watch.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn starts_without_an_answer() {
        let (awake, _silent) = ask(|builder| builder);
        assert!(awake._lock.is_none());
        assert!(Awake::ask(Err(zbus::Error::Unsupported))._lock.is_none());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// That Windows lists the request is checked by `windows-app.yml`, because
    /// only administrators may see the list.
    #[test]
    fn windows_accepts_the_request() {
        assert!(Awake::new()._request.is_some());
    }
}
