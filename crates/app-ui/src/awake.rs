//! Keeps the computer from slowing the show down when nobody is touching it.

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

/// Other systems do not slow down programs that play sound.
#[cfg(not(target_os = "macos"))]
pub struct Awake;

#[cfg(not(target_os = "macos"))]
impl Awake {
    pub fn new() -> Self {
        Self
    }
}
