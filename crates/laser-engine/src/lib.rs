//! Real-time laser output.
//!
//! One worker thread per interface turns the show into points:
//!
//! ```text
//! scene -> effects -> geometric correction -> PointOptimizer -> SafetyGuard -> LaserDevice
//! ```
//!
//! A [`LaserDevice`] only accepts a [`SafeFrame`], and only the safety guard can
//! create one. There is no way around the guard, whatever the source of a shape.
//!
//! The guard reduces risk but is software. It does not replace a hardware
//! interlock, an emergency stop and a scan-fail monitor in the projector.

mod device;
mod engine;
mod frame;
mod optimizer;
mod paths;
mod preview;
mod safety;
mod scene;
mod still;
mod worker;

pub use device::{DeviceError, DriverRegistry, LaserDevice, LaserDriver};
pub use device::{SimulatedDevice, SimulatedDriver, SimulatedFrame};
pub use engine::{EngineError, LaserEngine};
pub use frame::LaserPoint;
pub use safety::SafeFrame;
pub use scene::Show;
pub use still::still_frame;
pub use worker::{InterfaceStats, LIVE_SLOTS};
