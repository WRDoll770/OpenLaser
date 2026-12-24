use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use core_model::DriverSettings;

use crate::frame::LaserPoint;
use crate::safety::SafeFrame;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceError {
    /// Wrong or missing driver options; retrying does not help.
    #[error("driver settings: {0}")]
    Settings(String),
    /// Connection problem; the worker reconnects by itself.
    #[error("connection: {0}")]
    Connection(String),
}

/// Connection to one laser interface. Lives on that interface's own thread, so a
/// slow or dead device never holds up another one.
///
/// Implementations must
/// - return from every call within about 100 ms, using timeouts on sockets,
/// - go dark when they run out of points instead of repeating the last frame,
/// - go dark when dropped.
pub trait LaserDevice: Send {
    /// Highest point rate the hardware accepts.
    fn max_points_per_second(&self) -> u32;

    /// Called before the first frame and again after a connection error.
    fn connect(&mut self) -> Result<(), DeviceError>;

    /// Queues a frame. Frames follow one another without gaps and arrive a few
    /// hundredths of a second before [`SafeFrame::start_s`].
    fn send(&mut self, frame: &SafeFrame<'_>) -> Result<(), DeviceError>;

    /// Goes dark immediately and discards everything still queued.
    fn stop(&mut self) -> Result<(), DeviceError>;
}

/// Creates devices of one kind. New hardware means one new implementation plus
/// one [`DriverRegistry::register`] call; nothing else in the app changes.
pub trait LaserDriver: Send + Sync {
    /// Stable id, stored in project files.
    fn id(&self) -> &'static str;

    /// Checks the options and prepares the device without connecting yet.
    fn open(&self, options: &BTreeMap<String, String>)
    -> Result<Box<dyn LaserDevice>, DeviceError>;
}

/// All drivers known to the app.
#[derive(Default)]
pub struct DriverRegistry {
    drivers: BTreeMap<&'static str, Box<dyn LaserDriver>>,
}

impl DriverRegistry {
    /// Contains the built-in drivers.
    pub fn with_builtin() -> Self {
        let mut registry = Self::default();
        registry.register(Box::new(SimulatedDriver));
        registry
    }

    /// Replaces an existing driver with the same id.
    pub fn register(&mut self, driver: Box<dyn LaserDriver>) {
        self.drivers.insert(driver.id(), driver);
    }

    pub fn ids(&self) -> impl Iterator<Item = &'static str> {
        self.drivers.keys().copied()
    }

    pub fn open(&self, settings: &DriverSettings) -> Result<Box<dyn LaserDevice>, DeviceError> {
        self.drivers
            .get(settings.id.as_str())
            .ok_or_else(|| DeviceError::Settings(format!("unknown driver \"{}\"", settings.id)))?
            .open(&settings.options)
    }
}

/// Driver without hardware, for development and for planning shows at home.
pub struct SimulatedDriver;

impl LaserDriver for SimulatedDriver {
    fn id(&self) -> &'static str {
        "simulated"
    }

    fn open(&self, _: &BTreeMap<String, String>) -> Result<Box<dyn LaserDevice>, DeviceError> {
        Ok(Box::new(SimulatedDevice::default()))
    }
}

/// What a simulated device was told to draw.
#[derive(Debug, Clone, Default)]
pub struct SimulatedFrame {
    pub start_s: f64,
    pub duration_s: f64,
    pub points: Vec<LaserPoint>,
}

#[derive(Default)]
struct SimulatedState {
    frames: Vec<SimulatedFrame>,
    stops: usize,
    offline: bool,
}

/// Records what it receives. Clones share the recording, so keep one to look at
/// the output. Only the last [`SimulatedDevice::KEEP`] frames are held.
#[derive(Clone, Default)]
pub struct SimulatedDevice(Arc<Mutex<SimulatedState>>);

impl SimulatedDevice {
    pub const KEEP: usize = 2000;

    pub fn frames(&self) -> Vec<SimulatedFrame> {
        self.with(|s| s.frames.clone())
    }

    pub fn stop_count(&self) -> usize {
        self.with(|s| s.stops)
    }

    /// Simulates a pulled network cable.
    pub fn set_offline(&self, offline: bool) {
        self.with(|s| s.offline = offline);
    }

    fn with<T>(&self, f: impl FnOnce(&mut SimulatedState) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn online(&self) -> Result<(), DeviceError> {
        if self.with(|s| s.offline) {
            Err(DeviceError::Connection("simulated outage".into()))
        } else {
            Ok(())
        }
    }
}

impl LaserDevice for SimulatedDevice {
    fn max_points_per_second(&self) -> u32 {
        100_000
    }

    fn connect(&mut self) -> Result<(), DeviceError> {
        self.online()
    }

    fn send(&mut self, frame: &SafeFrame<'_>) -> Result<(), DeviceError> {
        self.online()?;
        self.with(|s| {
            if s.frames.len() == Self::KEEP {
                s.frames.remove(0);
            }
            s.frames.push(SimulatedFrame {
                start_s: frame.start_s(),
                duration_s: frame.duration_s(),
                points: frame.points().to_vec(),
            });
        });
        Ok(())
    }

    fn stop(&mut self) -> Result<(), DeviceError> {
        self.with(|s| s.stops += 1);
        self.online()
    }
}
