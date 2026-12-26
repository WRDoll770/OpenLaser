//! Runs the engine with real threads and several interfaces.

use std::thread::sleep;
use std::time::{Duration, Instant};

use core_model::{
    BlockedArea, Color, DriverSettings, Effects, Geometry, InterfaceConfig, Point, Shape, Targets,
    VectorPath,
};
use laser_engine::{DriverRegistry, EngineError, LaserEngine, SimulatedDevice};

fn beam_fan() -> Shape {
    Shape::new(
        "fan",
        vec![VectorPath {
            color: Color::new(0.0, 1.0, 0.0),
            geometry: Geometry::BeamFan {
                from: Point::new(-0.8, 0.2),
                to: Point::new(0.8, 0.2),
                count: 8,
            },
        }],
    )
}

fn lit_frames(device: &SimulatedDevice) -> usize {
    let lit = |f: &laser_engine::SimulatedFrame| f.points.iter().any(|p| p.color.is_lit());
    device.frames().iter().filter(|f| lit(f)).count()
}

/// Waits for the threads of the engine, which may take long on a busy computer.
fn wait_until(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "nothing came");
        sleep(Duration::from_millis(1));
    }
}

/// Waits until a device has been sent some more frames.
fn wait_for_frames(device: &SimulatedDevice) {
    let before = device.frames().len();
    wait_until(|| device.frames().len() > before + 5);
}

#[test]
fn several_interfaces_run_independently_and_need_arming() {
    let mut engine = LaserEngine::new();
    let devices = [(); 3].map(|()| SimulatedDevice::default());
    let configs = ["left", "middle", "right"].map(InterfaceConfig::new);
    for (config, device) in configs.iter().zip(&devices) {
        engine
            .add_interface(
                config.clone(),
                BlockedArea::default(),
                Box::new(device.clone()),
            )
            .unwrap();
    }
    assert_eq!(
        engine.add_interface(
            configs[0].clone(),
            BlockedArea::default(),
            Box::new(SimulatedDevice::default())
        ),
        Err(EngineError::AlreadyRunning)
    );

    let only_outer = Targets::Only(vec![configs[0].id, configs[2].id]);
    engine
        .live_on(0, beam_fan(), Effects::default(), &only_outer)
        .unwrap();
    devices.iter().for_each(wait_for_frames);
    assert!(
        devices.iter().all(|d| lit_frames(d) == 0),
        "dark until armed"
    );

    // The outage of one interface must not affect the others.
    devices[2].set_offline(true);
    engine.arm();
    wait_until(|| lit_frames(&devices[0]) > 5);
    wait_for_frames(&devices[1]);
    wait_until(|| !engine.stats(configs[2].id).unwrap().connected);
    assert_eq!(lit_frames(&devices[1]), 0);
    assert_eq!(lit_frames(&devices[2]), 0);
    assert!(engine.stats(configs[0].id).unwrap().connected);
    assert!(!engine.stats(configs[2].id).unwrap().connected);

    // Added later, still gets what is already on.
    let late = InterfaceConfig::new("late");
    let device = SimulatedDevice::default();
    engine
        .live_on(1, beam_fan(), Effects::default(), &Targets::All)
        .unwrap();
    engine
        .add_interface(
            late.clone(),
            BlockedArea::default(),
            Box::new(device.clone()),
        )
        .unwrap();
    wait_until(|| engine.preview(late.id).iter().any(|p| p.color.is_lit()));
    assert!(lit_frames(&device) > 0);
    engine.blackout();
    let (lit, all) = (lit_frames(&device), device.frames().len());
    wait_for_frames(&device);
    // Only the frame that was being made at that moment may still have light.
    let after = &device.frames()[all..];
    let is_lit = |p: &laser_engine::LaserPoint| p.color.is_lit();
    let dark = after.iter().skip(1).all(|f| !f.points.iter().any(is_lit));
    assert!(dark && lit_frames(&device) <= lit + 1, "blackout is dark");
    assert!(device.stop_count() >= 1, "what was queued is discarded");
    let mut shown = engine.preview(late.id).iter();
    assert!(shown.any(|p| p.color.is_lit()), "but can be seen here");

    // What is blocked while it runs goes dark, on this interface only.
    engine.arm();
    engine.block(late.id, BlockedArea::everything()).unwrap();
    wait_until(|| engine.preview(late.id).iter().all(|p| !p.color.is_lit()));
    let lit = lit_frames(&device);
    wait_for_frames(&device);
    assert_eq!(lit_frames(&device), lit);
    let others = lit_frames(&devices[0]);
    wait_until(|| lit_frames(&devices[0]) > others + 5);
    assert_eq!(
        engine.block(InterfaceConfig::new("x").id, BlockedArea::default()),
        Err(EngineError::NotRunning)
    );

    engine.remove_interface(configs[0].id).unwrap();
    assert!(devices[0].stop_count() >= 1, "removed interface goes dark");
    assert!(engine.stats(configs[0].id).is_none());
    assert!(engine.stats(configs[1].id).is_some());
}

#[test]
fn drivers_are_chosen_per_interface() {
    let registry = DriverRegistry::with_builtin();
    assert_eq!(registry.ids().collect::<Vec<_>>(), ["simulated"]);
    assert!(registry.open(&DriverSettings::default()).is_ok());
    let unknown = DriverSettings {
        id: "does-not-exist".into(),
        ..DriverSettings::default()
    };
    assert!(registry.open(&unknown).is_err());
}
