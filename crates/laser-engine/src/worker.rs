use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use core_model::{BlockedArea, InterfaceConfig, Transport};
use rtrb::Consumer;

use crate::device::LaserDevice;
use crate::optimizer::PointOptimizer;
use crate::paths::PathBuffer;
use crate::preview::PreviewWriter;
use crate::safety::SafetyGuard;
use crate::scene::{LiveShape, Scene, Show};

/// Live shapes that can be on at the same time.
pub const LIVE_SLOTS: usize = 32;

/// How far ahead points are queued. Hides short scheduling hiccups; live input
/// is delayed by up to this much.
const BUFFER_S: f64 = 0.03;
const RECONNECT_S: f64 = 0.25;

#[derive(Clone)]
pub(crate) enum Message {
    Show(Arc<Show>),
    Transport(Transport),
    Config(Arc<InterfaceConfig>),
    Block(Arc<BlockedArea>),
    LiveBpm(f64),
    LiveOn(usize, LiveShape),
    LiveOff(usize, f64),
}

/// Shared by the engine and one worker without locks.
#[derive(Default)]
pub(crate) struct Counters {
    pub connected: AtomicBool,
    pub realtime_priority: AtomicBool,
    pub frames: AtomicU64,
    pub underruns: AtomicU64,
    pub safety_faults: AtomicU64,
    pub simplified_frames: AtomicU64,
    pub connection_errors: AtomicU64,
}

/// Health of one interface for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InterfaceStats {
    pub connected: bool,
    /// False if the operating system refused a higher thread priority.
    pub realtime_priority: bool,
    pub frames: u64,
    /// Times the output fell behind and had to restart its timing.
    pub underruns: u64,
    /// Frames the safety guard replaced by darkness.
    pub safety_faults: u64,
    /// Frames that were too complex and were cut off.
    pub simplified_frames: u64,
    pub connection_errors: u64,
}

impl Counters {
    pub fn snapshot(&self) -> InterfaceStats {
        InterfaceStats {
            connected: self.connected.load(Relaxed),
            realtime_priority: self.realtime_priority.load(Relaxed),
            frames: self.frames.load(Relaxed),
            underruns: self.underruns.load(Relaxed),
            safety_faults: self.safety_faults.load(Relaxed),
            simplified_frames: self.simplified_frames.load(Relaxed),
            connection_errors: self.connection_errors.load(Relaxed),
        }
    }
}

/// Produces the point stream of one interface. Contains no clock of its own:
/// [`Worker::step`] is given the time, which makes it fully testable.
pub(crate) struct Worker {
    config: Arc<InterfaceConfig>,
    device: Box<dyn LaserDevice>,
    messages: Consumer<Message>,
    armed: Arc<AtomicBool>,
    counters: Arc<Counters>,
    preview: PreviewWriter,
    scene: Scene,
    paths: PathBuffer,
    optimizer: PointOptimizer,
    guard: SafetyGuard,
    /// Works out what the preview shows during a blackout. Its frames never go
    /// to the device.
    rehearsal: SafetyGuard,
    /// Engine time at which the next frame starts; `None` before the first one.
    stream_s: Option<f64>,
    was_armed: bool,
    retry_at_s: f64,
}

impl Worker {
    pub fn new(
        config: Arc<InterfaceConfig>,
        blocked: Arc<BlockedArea>,
        device: Box<dyn LaserDevice>,
        messages: Consumer<Message>,
        armed: Arc<AtomicBool>,
        counters: Arc<Counters>,
        preview: PreviewWriter,
    ) -> Self {
        Self {
            config,
            device,
            messages,
            armed,
            counters,
            preview,
            scene: Scene::new(),
            paths: PathBuffer::new(),
            optimizer: PointOptimizer::new(),
            guard: SafetyGuard::new(blocked.clone()),
            rehearsal: SafetyGuard::new(blocked),
            stream_s: None,
            was_armed: false,
            retry_at_s: f64::NEG_INFINITY,
        }
    }

    /// Sends at most one frame. Returns how long to wait before the next call.
    pub fn step(&mut self, now_s: f64) -> f64 {
        self.receive();

        if !self.counters.connected.load(Relaxed) {
            if now_s < self.retry_at_s {
                return self.retry_at_s - now_s;
            }
            if self.device.connect().is_err() {
                return self.connection_lost(now_s);
            }
            self.counters.connected.store(true, Relaxed);
            self.stream_s = None;
        }

        let armed = self.armed.load(Relaxed);
        if self.was_armed && !armed {
            // Blackout: drop what is already queued instead of playing it out.
            if self.device.stop().is_err() {
                return self.connection_lost(now_s);
            }
            self.stream_s = None;
        }
        self.was_armed = armed;

        let start_s = match self.stream_s {
            Some(s) if s < now_s => {
                self.counters.underruns.fetch_add(1, Relaxed);
                now_s
            }
            Some(s) => s,
            None => now_s,
        };
        if start_s - now_s >= BUFFER_S {
            return start_s - now_s - BUFFER_S;
        }

        // A positive offset shows an earlier moment of the show, i.e. fires later.
        let show_s = start_s - f64::from(self.config.sync_offset_ms) / 1000.0;
        self.scene
            .collect(show_s, self.config.id, &self.config, &mut self.paths);
        let from = self.guard.last_position();
        let (raw, cut) = self
            .optimizer
            .render(&self.paths, &self.config.scanner, from);
        if cut || self.paths.overflowed() {
            self.counters.simplified_frames.fetch_add(1, Relaxed);
        }
        self.rehearsal.follow(&self.guard);
        let dimmer = self.scene.dimmer(show_s, self.config.id);
        for guard in [&mut self.guard, &mut self.rehearsal] {
            guard.set_dimmer(dimmer);
        }
        let (frame, fault) = self.guard.check(raw, &self.config, !armed, start_s);
        if fault {
            self.counters.safety_faults.fetch_add(1, Relaxed);
        }
        let end_s = start_s + frame.duration_s();
        if self.device.send(&frame).is_err() {
            return self.connection_lost(now_s);
        }
        // The device has its frame, a dark one unless armed. From here on it is
        // only about the picture on the screen.
        let color_delay = self.config.scanner.color_delay_points();
        if armed {
            self.preview.publish(&frame, color_delay);
        } else {
            let (frame, _) = self.rehearsal.check(raw, &self.config, false, start_s);
            self.preview.publish(&frame, color_delay);
        }
        self.counters.frames.fetch_add(1, Relaxed);
        self.stream_s = Some(end_s);
        (end_s - now_s - BUFFER_S).max(0.0)
    }

    fn connection_lost(&mut self, now_s: f64) -> f64 {
        self.counters.connected.store(false, Relaxed);
        self.counters.connection_errors.fetch_add(1, Relaxed);
        self.retry_at_s = now_s + RECONNECT_S;
        RECONNECT_S
    }

    /// Replaced values are never freed here because the engine keeps a reference
    /// to everything it has sent until the worker has let go of it.
    fn receive(&mut self) {
        while let Ok(message) = self.messages.pop() {
            match message {
                Message::Show(show) => self.scene.show = show,
                Message::Transport(transport) => self.scene.transport = transport,
                Message::Config(config) => self.config = config,
                Message::Block(area) => {
                    self.guard.block(area.clone());
                    self.rehearsal.block(area);
                }
                Message::LiveBpm(bpm) => self.scene.live_bpm = bpm,
                Message::LiveOn(slot, live) => self.scene.live[slot] = Some(live),
                Message::LiveOff(slot, at_s) => {
                    if let Some(live) = &mut self.scene.live[slot] {
                        live.off_s = Some(at_s);
                    }
                }
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Nothing left to do if this fails; the device goes dark on its own when
        // points stop arriving.
        let _ = self.device.stop();
    }
}

#[cfg(test)]
mod tests {
    use core_model::{
        Color, Command, CurvePoint, Geometry, History, InterfaceId, LaserCue, Point, Shape, Song,
        Targets, TempoMap, VectorPath,
    };
    use rtrb::{Producer, RingBuffer};

    use super::*;
    use crate::device::{DeviceError, SimulatedDevice};
    use crate::safety::SafeFrame;

    struct Rig {
        worker: Worker,
        tx: Producer<Message>,
        armed: Arc<AtomicBool>,
        counters: Arc<Counters>,
        device: SimulatedDevice,
        now_s: f64,
    }

    impl Rig {
        fn new(config: InterfaceConfig) -> Self {
            let device = SimulatedDevice::default();
            let (worker, tx, armed, counters) = worker(config, Box::new(device.clone()));
            Self {
                worker,
                tx,
                armed,
                counters,
                device,
                now_s: 0.0,
            }
        }

        fn run_until(&mut self, end_s: f64) {
            while self.now_s < end_s {
                self.now_s += self.worker.step(self.now_s).clamp(0.0005, 0.004);
            }
        }

        /// Time of the first and last lit point.
        fn lit_span(&self) -> Option<(f64, f64)> {
            let mut span = None;
            for frame in self.device.frames() {
                let step = frame.duration_s / frame.points.len() as f64;
                for (i, p) in frame.points.iter().enumerate() {
                    if p.color.is_lit() {
                        let t = frame.start_s + i as f64 * step;
                        span = Some((span.map_or(t, |(first, _)| first), t));
                    }
                }
            }
            span
        }
    }

    fn worker(
        config: InterfaceConfig,
        device: Box<dyn LaserDevice>,
    ) -> (Worker, Producer<Message>, Arc<AtomicBool>, Arc<Counters>) {
        let (tx, rx) = RingBuffer::new(64);
        let armed = Arc::new(AtomicBool::new(true));
        let counters = Arc::<Counters>::default();
        let worker = Worker::new(
            Arc::new(config),
            Arc::default(),
            device,
            rx,
            armed.clone(),
            counters.clone(),
            crate::preview::channel().0,
        );
        (worker, tx, armed, counters)
    }

    fn circle() -> Shape {
        Shape::new(
            "circle",
            vec![VectorPath {
                color: Color::WHITE,
                geometry: Geometry::Circle {
                    center: Point::default(),
                    radius: 0.5,
                },
            }],
        )
    }

    /// 120 bpm, one cue from beat 2 to 4, i.e. from 1.0 s to 2.0 s.
    fn show(targets: Targets) -> Arc<Show> {
        show_with(targets, |song| song)
    }

    fn show_with(targets: Targets, change: impl FnOnce(Song) -> Song) -> Arc<Show> {
        let shape = circle();
        let mut song = Song::new("song", "song.wav", 10.0);
        song.tempo_map = Some(TempoMap::constant(120.0, 0.0).unwrap());
        let mut cue = LaserCue::new(shape.id, 2.0, 2.0);
        cue.targets = targets;
        song.cues.push(cue);
        let id = song.id;
        let mut history = History::default();
        history.execute(Command::PutShape(shape)).unwrap();
        history
            .execute(Command::PutSong(Box::new(change(song))))
            .unwrap();
        Arc::new(Show::for_song(history.project(), id).unwrap())
    }

    fn playing() -> Message {
        Message::Transport(Transport {
            playing: true,
            ..Transport::default()
        })
    }

    fn start(rig: &mut Rig, show: &Arc<Show>) {
        rig.tx.push(Message::Show(show.clone())).unwrap();
        rig.tx.push(playing()).unwrap();
    }

    #[test]
    fn sync_offset_shifts_each_interface_on_its_own() {
        let show = show(Targets::All);
        for offset_ms in [0.0, 200.0, -200.0, 500.0, -500.0] {
            let mut config = InterfaceConfig::new("i");
            config.sync_offset_ms = offset_ms;
            let mut rig = Rig::new(config);
            start(&mut rig, &show);
            rig.run_until(3.0);
            let (on, off) = rig.lit_span().unwrap();
            let shift = f64::from(offset_ms) / 1000.0;
            // A frame is the smallest unit of change.
            assert!(
                (0.0..0.02).contains(&(on - 1.0 - shift)),
                "{offset_ms}: {on}"
            );
            assert!((off - 2.0 - shift).abs() < 0.02, "{offset_ms}: {off}");
            assert_eq!(rig.counters.snapshot().safety_faults, 0);
            assert_eq!(rig.counters.snapshot().underruns, 0);
        }
    }

    #[test]
    fn cue_only_plays_on_its_targets() {
        let config = InterfaceConfig::new("i");
        for (targets, expected) in [
            (Targets::Only(vec![config.id]), true),
            (Targets::Only(vec![InterfaceId::new()]), false),
        ] {
            let mut rig = Rig::new(config.clone());
            start(&mut rig, &show(targets));
            rig.run_until(2.0);
            assert_eq!(rig.lit_span().is_some(), expected);
        }
    }

    #[test]
    fn song_dims_each_interface_on_its_own() {
        // From dark to full between 1 s and 2 s, the time of the cue.
        let point = |beat, value| CurvePoint { beat, value };
        let config = InterfaceConfig::new("i");
        let brightest = |dimmed: InterfaceId, offset_ms: f32| {
            let points = vec![point(2.0, 0.0), point(4.0, 1.0)];
            let show = show_with(Targets::All, |song| song.with_dimmer(dimmed, points));
            let mut config = config.clone();
            config.sync_offset_ms = offset_ms;
            let mut rig = Rig::new(config);
            start(&mut rig, &show);
            rig.run_until(3.0);
            assert_eq!(rig.counters.snapshot().safety_faults, 0);
            let frames = rig.device.frames();
            move |at_s: f64| {
                let at_s = at_s + f64::from(offset_ms) / 1000.0;
                let frame = frames.iter().rfind(|f| f.start_s <= at_s).unwrap();
                let levels = frame.points.iter().map(|p| p.color.level());
                levels.fold(0.0, f32::max)
            }
        };
        let full = brightest(InterfaceId::new(), 0.0)(1.5);
        assert!(full > 0.0);
        for offset_ms in [0.0, 300.0] {
            let level = brightest(config.id, offset_ms);
            for share in [0.1, 0.5, 0.9] {
                let part = f64::from(level(1.0 + share) / full);
                assert!((part - share).abs() < 0.04, "{offset_ms} {share}: {part}");
            }
        }
    }

    #[test]
    fn dimmer_holds_while_the_song_is_paused() {
        let config = InterfaceConfig::new("i");
        // From dark to full between 1 s and 2 s.
        let points = [(2.0, 0.0), (4.0, 1.0)].map(|(beat, value)| CurvePoint { beat, value });
        let dimmed = |song: Song| song.with_dimmer(config.id, points.into());
        let level = |show: Arc<Show>, song_s: f64| {
            let mut rig = Rig::new(config.clone());
            rig.tx.push(Message::Show(show)).unwrap();
            let paused = Transport {
                song_s,
                ..Transport::default()
            };
            rig.tx.push(Message::Transport(paused)).unwrap();
            let live = LiveShape {
                shape: Arc::new(circle()),
                effects: core_model::Effects::default(),
                on_s: 0.0,
                off_s: None,
            };
            rig.tx.push(Message::LiveOn(0, live)).unwrap();
            rig.run_until(0.3);
            let frames = rig.device.frames();
            let levels = frames.last().unwrap().points.iter();
            levels.map(|p| p.color.level()).fold(0.0, f32::max)
        };
        let full = level(show(Targets::All), 1.25);
        assert!(full > 0.0);
        for (song_s, share) in [(0.0, 0.0), (1.25, 0.25), (3.0, 1.0)] {
            let part = level(show_with(Targets::All, dimmed), song_s) / full;
            assert!((part - share).abs() < 0.01, "{song_s}: {part}");
        }
    }

    #[test]
    fn pause_and_blackout_go_dark() {
        let show = show(Targets::All);
        let mut rig = Rig::new(InterfaceConfig::new("i"));
        start(&mut rig, &show);
        rig.run_until(1.3);
        rig.tx
            .push(Message::Transport(Transport::default()))
            .unwrap();
        rig.run_until(1.8);
        let (_, off) = rig.lit_span().unwrap();
        assert!(off < 1.3 + BUFFER_S + 0.02, "{off}");

        let mut rig = Rig::new(InterfaceConfig::new("i"));
        start(&mut rig, &show);
        rig.run_until(1.3);
        rig.armed.store(false, Relaxed);
        rig.run_until(1.8);
        assert_eq!(rig.device.stop_count(), 1);
        let lit_after = rig
            .device
            .frames()
            .iter()
            .filter(|f| f.start_s > 1.3 + BUFFER_S + 0.02)
            .any(|f| f.points.iter().any(|p| p.color.is_lit()));
        assert!(!lit_after);
    }

    #[test]
    fn preview_shows_what_a_blackout_hides() {
        let device = SimulatedDevice::default();
        let (_tx, rx) = RingBuffer::new(1);
        let (writer, mut reader) = crate::preview::channel();
        let mut config = InterfaceConfig::new("i");
        config.safety.max_intensity = 0.5;
        let armed = Arc::<AtomicBool>::default();
        let mut worker = Worker::new(
            Arc::new(config),
            Arc::default(),
            Box::new(device.clone()),
            rx,
            armed.clone(),
            Arc::default(),
            writer,
        );
        worker.scene.live[0] = Some(LiveShape {
            shape: Arc::new(circle()),
            effects: core_model::Effects::default(),
            on_s: 0.0,
            off_s: None,
        });
        let mut now_s = 0.0;
        // Dark, armed and dark again, without a break in between.
        for arm in [false, true, false] {
            armed.store(arm, Relaxed);
            let sent = device.frames().len();
            for _ in 0..20 {
                now_s += worker.step(now_s).max(0.0005);
                let shown = reader.latest();
                let levels = shown.iter().map(|p| p.color.level());
                let brightest = levels.fold(0.0, f32::max);
                assert!((0.1..=0.5).contains(&brightest), "{arm} {brightest}");
            }
            let frames = device.frames();
            assert!(frames.len() > sent);
            let mut points = frames[sent..].iter().flat_map(|f| &f.points);
            assert_eq!(points.any(|p| p.color.is_lit()), arm);
        }
    }

    #[test]
    fn reconnects_and_is_back_in_sync_after_an_outage() {
        let mut rig = Rig::new(InterfaceConfig::new("i"));
        start(&mut rig, &show(Targets::All));
        rig.run_until(0.5);
        rig.device.set_offline(true);
        rig.run_until(1.5);
        assert!(!rig.counters.snapshot().connected);
        rig.device.set_offline(false);
        rig.run_until(3.0);
        assert!(rig.counters.snapshot().connected);
        let (on, off) = rig.lit_span().unwrap();
        assert!((1.5..1.8).contains(&on), "{on}");
        assert!((off - 2.0).abs() < 0.02, "{off}");
    }

    #[test]
    fn live_shape_follows_its_note() {
        let mut rig = Rig::new(InterfaceConfig::new("i"));
        let live = LiveShape {
            shape: Arc::new(circle()),
            effects: core_model::Effects::default(),
            on_s: 0.5,
            off_s: None,
        };
        rig.run_until(0.5);
        rig.tx.push(Message::LiveOn(3, live)).unwrap();
        rig.run_until(1.0);
        rig.tx.push(Message::LiveOff(3, 1.0)).unwrap();
        rig.run_until(1.5);
        let (on, off) = rig.lit_span().unwrap();
        assert!((0.5..0.56).contains(&on), "{on}");
        assert!((1.0..1.06).contains(&off), "{off}");
    }

    struct NullDevice;

    impl LaserDevice for NullDevice {
        fn max_points_per_second(&self) -> u32 {
            100_000
        }
        fn connect(&mut self) -> Result<(), DeviceError> {
            Ok(())
        }
        fn send(&mut self, _: &SafeFrame<'_>) -> Result<(), DeviceError> {
            Ok(())
        }
        fn stop(&mut self) -> Result<(), DeviceError> {
            Ok(())
        }
    }

    #[test]
    fn output_path_neither_allocates_nor_frees() {
        let mut config = InterfaceConfig::new("i");
        config.safety.zones.push(core_model::SafetyZone {
            name: "zone".into(),
            outline: vec![
                Point::new(-1.0, -1.0),
                Point::new(1.0, -1.0),
                Point::new(0.0, -0.2),
            ],
            max_intensity: 0.0,
            margin: 0.05,
        });
        let (mut worker, mut tx, _armed, counters) = worker(config, Box::new(NullDevice));
        // Kept here like the engine does.
        let (first, second) = (show(Targets::All), show(Targets::All));
        let shape = Arc::new(circle());
        let live = LiveShape {
            shape: shape.clone(),
            effects: core_model::Effects::default(),
            on_s: 0.0,
            off_s: None,
        };
        // The first show replaces the worker's empty placeholder, which is freed
        // before any output starts. The engine sends it on creation.
        tx.push(Message::Show(first.clone())).unwrap();
        // Not empty, so that every point is looked up.
        let mut area = BlockedArea::default();
        area.block(200, (10, 240));
        let areas = [(); 2].map(|()| Arc::new(area.clone()));
        tx.push(Message::Block(areas[0].clone())).unwrap();
        worker.receive();
        let before = alloc_probe::count();
        tx.push(playing()).unwrap();
        tx.push(Message::LiveOn(0, live)).unwrap();
        let mut now = 0.0;
        for i in 0..2000 {
            if i == 500 {
                tx.push(Message::Show(second.clone())).unwrap();
                tx.push(Message::LiveOff(0, now)).unwrap();
                tx.push(Message::Block(areas[1].clone())).unwrap();
            }
            now += worker.step(now).clamp(0.0005, 0.004);
        }
        assert_eq!(alloc_probe::count(), before);
        assert!(counters.snapshot().frames > 100);
    }

    /// Counts heap operations of the current thread.
    #[allow(unsafe_code)]
    mod alloc_probe {
        use std::alloc::{GlobalAlloc, Layout, System};
        use std::cell::Cell;

        thread_local!(static COUNT: Cell<usize> = const { Cell::new(0) });

        struct Probe;

        // SAFETY: forwards everything unchanged to the system allocator.
        unsafe impl GlobalAlloc for Probe {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
                unsafe { System.alloc(layout) }
            }
            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
                unsafe { System.dealloc(ptr, layout) }
            }
        }

        #[global_allocator]
        static PROBE: Probe = Probe;

        pub fn count() -> usize {
            COUNT.with(Cell::get)
        }
    }
}
