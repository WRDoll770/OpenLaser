use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use core_model::{
    BlockedArea, Effects, InterfaceConfig, InterfaceId, ModelError, Shape, Targets, Transport,
};
use rtrb::{Producer, RingBuffer};
use thread_priority::{ThreadPriority, set_current_thread_priority};

use crate::device::{DeviceError, LaserDevice};
use crate::frame::LaserPoint;
use crate::preview::{self, PreviewReader};
use crate::scene::{LiveShape, Show};
use crate::worker::{Counters, InterfaceStats, LIVE_SLOTS, Message, Worker};

const QUEUE_LEN: usize = 256;
/// Upper bound on sleeping, so that a blackout takes effect quickly.
const MAX_SLEEP_S: f64 = 0.004;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error(transparent)]
    Device(#[from] DeviceError),
    #[error("laser interface is already running")]
    AlreadyRunning,
    #[error("laser interface is not running")]
    NotRunning,
    #[error("device accepts at most {max} points per second")]
    PointRate { max: u32 },
    #[error("live slot out of range")]
    Slot,
    #[error("output thread does not respond")]
    Stalled,
    #[error("could not start output thread: {0}")]
    Thread(String),
}

struct Output {
    tx: Producer<Message>,
    counters: Arc<Counters>,
    preview: PreviewReader,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    max_points_per_second: u32,
}

impl Output {
    fn send(&mut self, message: Message) -> Result<(), EngineError> {
        self.tx.push(message).map_err(|_| EngineError::Stalled)
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.quit.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            // An error means the thread panicked; its device was stopped then.
            let _ = thread.join();
        }
    }
}

/// Values handed to workers. Kept until no worker uses them any more, so that
/// memory is always freed on this side.
enum Shared {
    Show(Arc<Show>),
    Shape(Arc<Shape>),
    Config(Arc<InterfaceConfig>),
    Area(Arc<BlockedArea>),
}

impl Shared {
    fn in_use(&self) -> bool {
        match self {
            Self::Show(a) => Arc::strong_count(a) > 1,
            Self::Shape(a) => Arc::strong_count(a) > 1,
            Self::Config(a) => Arc::strong_count(a) > 1,
            Self::Area(a) => Arc::strong_count(a) > 1,
        }
    }
}

/// Control side of the laser output. Belongs on a normal thread.
///
/// Starts disarmed: nothing is lit until [`LaserEngine::arm`] is called.
pub struct LaserEngine {
    // Dropped first, which joins all threads before `shared` is freed.
    outputs: BTreeMap<InterfaceId, Output>,
    shared: Vec<Shared>,
    armed: Arc<AtomicBool>,
    epoch: Instant,
    // What a newly added interface has to be told.
    show: Arc<Show>,
    transport: Transport,
    live_bpm: f64,
    live: [Option<(LiveShape, Targets)>; LIVE_SLOTS],
}

impl Default for LaserEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LaserEngine {
    pub fn new() -> Self {
        Self {
            outputs: BTreeMap::new(),
            shared: Vec::new(),
            armed: Arc::default(),
            epoch: Instant::now(),
            show: Arc::default(),
            transport: Transport::default(),
            live_bpm: 120.0,
            live: std::array::from_fn(|_| None),
        }
    }

    /// Common time base in seconds. Audio and MIDI convert to it via [`Self::epoch`].
    pub fn now_s(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    pub fn epoch(&self) -> Instant {
        self.epoch
    }

    /// Starts an output thread for one interface. Any number may run at once.
    /// `blocked` stays dark from the first frame on, see [`Self::block`].
    pub fn add_interface(
        &mut self,
        config: InterfaceConfig,
        blocked: BlockedArea,
        device: Box<dyn LaserDevice>,
    ) -> Result<(), EngineError> {
        let id = config.id;
        if self.outputs.contains_key(&id) {
            return Err(EngineError::AlreadyRunning);
        }
        let max_points_per_second = device.max_points_per_second();
        check_config(&config, max_points_per_second)?;

        let (mut tx, rx) = RingBuffer::new(QUEUE_LEN);
        for message in [
            Message::Show(self.show.clone()),
            Message::Transport(self.transport),
            Message::LiveBpm(self.live_bpm),
        ] {
            tx.push(message).map_err(|_| EngineError::Stalled)?;
        }
        for (slot, live) in self.live.iter().enumerate() {
            if let Some((live, targets)) = live
                && targets.includes(id)
            {
                tx.push(Message::LiveOn(slot, live.clone()))
                    .map_err(|_| EngineError::Stalled)?;
            }
        }
        let config = Arc::new(config);
        let blocked = Arc::new(blocked);
        let counters = Arc::<Counters>::default();
        let quit = Arc::<AtomicBool>::default();
        let (writer, reader) = preview::channel();
        let mut worker = Worker::new(
            config.clone(),
            blocked.clone(),
            device,
            rx,
            self.armed.clone(),
            counters.clone(),
            writer,
        );
        let thread = std::thread::Builder::new()
            .name(format!("laser {}", config.name))
            .spawn({
                let (epoch, quit, counters) = (self.epoch, quit.clone(), counters.clone());
                move || {
                    let raised = set_current_thread_priority(ThreadPriority::Max).is_ok();
                    counters.realtime_priority.store(raised, Relaxed);
                    while !quit.load(Relaxed) {
                        let wait_s = worker.step(epoch.elapsed().as_secs_f64());
                        if wait_s > 0.0 {
                            std::thread::sleep(Duration::from_secs_f64(wait_s.min(MAX_SLEEP_S)));
                        }
                    }
                }
            })
            .map_err(|e| EngineError::Thread(e.to_string()))?;
        self.shared.push(Shared::Config(config));
        self.shared.push(Shared::Area(blocked));
        self.outputs.insert(
            id,
            Output {
                tx,
                counters,
                preview: reader,
                quit,
                thread: Some(thread),
                max_points_per_second,
            },
        );
        Ok(())
    }

    /// Turns the interface dark and ends its thread.
    pub fn remove_interface(&mut self, id: InterfaceId) -> Result<(), EngineError> {
        self.outputs.remove(&id).ok_or(EngineError::NotRunning)?;
        self.collect_garbage();
        Ok(())
    }

    /// Changes settings such as sync offset or safety zones while running.
    /// A different driver needs the interface to be removed and added again.
    pub fn update_interface(&mut self, config: InterfaceConfig) -> Result<(), EngineError> {
        self.collect_garbage();
        let output = self
            .outputs
            .get_mut(&config.id)
            .ok_or(EngineError::NotRunning)?;
        check_config(&config, output.max_points_per_second)?;
        let config = Arc::new(config);
        self.shared.push(Shared::Config(config.clone()));
        output.send(Message::Config(config))
    }

    /// Keeps a part of the field dark, in addition to the zones in the settings,
    /// and in place of what was blocked before. If this fails the old area still
    /// counts, so the caller should not let any light out.
    pub fn block(&mut self, id: InterfaceId, area: BlockedArea) -> Result<(), EngineError> {
        self.collect_garbage();
        let output = self.outputs.get_mut(&id).ok_or(EngineError::NotRunning)?;
        let area = Arc::new(area);
        self.shared.push(Shared::Area(area.clone()));
        output.send(Message::Block(area))
    }

    pub fn set_show(&mut self, show: Show) -> Result<(), EngineError> {
        self.collect_garbage();
        self.show = Arc::new(show);
        self.shared.push(Shared::Show(self.show.clone()));
        self.broadcast(&Message::Show(self.show.clone()))
    }

    pub fn set_transport(&mut self, transport: Transport) -> Result<(), EngineError> {
        if !transport.is_valid() {
            return Err(ModelError::Invalid {
                what: "transport",
                why: "value is not finite or rate is not positive",
            }
            .into());
        }
        self.transport = transport;
        self.broadcast(&Message::Transport(transport))
    }

    /// Beat clock of live shapes while no song is running.
    pub fn set_live_bpm(&mut self, bpm: f64) -> Result<(), EngineError> {
        if !(20.0..=400.0).contains(&bpm) {
            return Err(ModelError::Invalid {
                what: "live tempo",
                why: "outside 20..400 bpm",
            }
            .into());
        }
        self.live_bpm = bpm;
        self.broadcast(&Message::LiveBpm(bpm))
    }

    /// Shows a shape until [`Self::live_off`] with the same slot.
    pub fn live_on(
        &mut self,
        slot: usize,
        shape: Shape,
        effects: Effects,
        targets: &Targets,
    ) -> Result<(), EngineError> {
        if slot >= LIVE_SLOTS {
            return Err(EngineError::Slot);
        }
        shape.validate()?;
        effects.validate()?;
        self.collect_garbage();
        let shape = Arc::new(shape);
        self.shared.push(Shared::Shape(shape.clone()));
        let live = LiveShape {
            shape,
            effects,
            on_s: self.now_s(),
            off_s: None,
        };
        self.live[slot] = Some((live.clone(), targets.clone()));
        let mut result = Ok(());
        for (id, output) in &mut self.outputs {
            if targets.includes(*id) {
                result = output.send(Message::LiveOn(slot, live.clone())).and(result);
            }
        }
        result
    }

    pub fn live_off(&mut self, slot: usize) -> Result<(), EngineError> {
        if slot >= LIVE_SLOTS {
            return Err(EngineError::Slot);
        }
        let now = self.now_s();
        self.live[slot] = None;
        self.broadcast(&Message::LiveOff(slot, now))
    }

    /// Allows light. Only ever call this on an explicit user action.
    pub fn arm(&self) {
        self.armed.store(true, Relaxed);
    }

    /// Everything dark, at once, until armed again. Bypasses the message queues.
    pub fn blackout(&self) {
        self.armed.store(false, Relaxed);
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Relaxed)
    }

    pub fn stats(&self, id: InterfaceId) -> Option<InterfaceStats> {
        self.outputs.get(&id).map(|o| o.counters.snapshot())
    }

    /// Newest frame of an interface, as it left the safety guard. During a
    /// blackout this is what would come out if armed, while the laser itself gets
    /// darkness. Empty if nothing has been sent yet.
    pub fn preview(&mut self, id: InterfaceId) -> &[LaserPoint] {
        self.outputs
            .get_mut(&id)
            .map_or(&[], |o| o.preview.latest())
    }

    /// One stalled interface must not keep the message from the others.
    fn broadcast(&mut self, message: &Message) -> Result<(), EngineError> {
        let mut result = Ok(());
        for output in self.outputs.values_mut() {
            result = output.send(message.clone()).and(result);
        }
        result
    }

    fn collect_garbage(&mut self) {
        self.shared.retain(Shared::in_use);
    }
}

fn check_config(config: &InterfaceConfig, max: u32) -> Result<(), EngineError> {
    config.validate()?;
    if config.scanner.points_per_second > max {
        return Err(EngineError::PointRate { max });
    }
    Ok(())
}
