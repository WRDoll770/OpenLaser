//! Plays a four-second demo on two simulated interfaces and draws what each of
//! them projects as SVG:
//!
//! ```text
//! cargo run -p laser-engine --example simulate -- out/simulation.svg
//! ```

use std::error::Error;
use std::fmt::Write as _;
use std::thread::sleep;
use std::time::Duration;

use core_model::{
    BlockedArea, Color, Command, Effects, Geometry, History, InterfaceConfig, LaserCue, Lfo, Param,
    Point, SafetyZone, Shape, Song, TempoMap, Transport, VectorPath, Waveform,
};
use laser_engine::{DriverRegistry, LaserEngine, Show, SimulatedDevice, SimulatedFrame};

const SIZE: f32 = 220.0;
const MOMENTS_S: [f64; 5] = [0.4, 0.9, 1.05, 1.6, 2.6];

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "out/simulation.svg".into());

    let shape =
        |name: &str, color, geometry| Shape::new(name, vec![VectorPath { color, geometry }]);
    let square = shape(
        "Quadrat",
        Color::new(1.0, 0.1, 0.1),
        Geometry::Polygon {
            points: vec![
                Point::new(-0.6, -0.6),
                Point::new(0.6, -0.6),
                Point::new(0.6, 0.6),
                Point::new(-0.6, 0.6),
            ],
        },
    );
    let tunnel = shape(
        "Tunnel",
        Color::new(0.1, 0.5, 1.0),
        Geometry::Circle {
            center: Point::default(),
            radius: 0.7,
        },
    );
    let fan = shape(
        "Fächer",
        Color::new(0.1, 1.0, 0.2),
        Geometry::BeamFan {
            from: Point::new(-0.9, 0.1),
            to: Point::new(0.9, 0.1),
            count: 9,
        },
    );
    let lfo = |wave, period_beats, amount| Lfo {
        wave,
        period_beats,
        amount,
        phase: 0.0,
    };

    // 120 bpm: two beats per second.
    let mut song = Song::new("Demo", "demo.wav", 4.0);
    song.tempo_map = Some(TempoMap::constant(120.0, 0.0)?);
    let mut spin = LaserCue::new(square.id, 0.0, 2.0);
    spin.effects.rotation = Param::modulated(0.0, lfo(Waveform::Saw, 4.0, 1.0));
    let mut pulse = LaserCue::new(tunnel.id, 2.0, 2.0);
    pulse.effects.zoom = Param::modulated(0.9, lfo(Waveform::Sine, 2.0, 0.3));
    let mut wave = LaserCue::new(fan.id, 4.0, 4.0);
    wave.effects = Effects {
        offset_y: Param::modulated(0.0, lfo(Waveform::Sine, 4.0, 0.6)),
        ..Effects::default()
    };
    let song_id = song.id;
    song.cues = vec![spin, pulse, wave];

    let mut left = InterfaceConfig::new("Links, Offset 0 ms");
    left.safety.zones.push(SafetyZone {
        name: "Publikum".into(),
        outline: vec![
            Point::new(-1.0, -1.0),
            Point::new(1.0, -1.0),
            Point::new(1.0, -0.4),
            Point::new(-1.0, -0.4),
        ],
        max_intensity: 0.0,
        margin: 0.02,
    });
    let mut right = InterfaceConfig::new("Rechts, Offset +120 ms");
    right.sync_offset_ms = 120.0;

    let mut history = History::default();
    history.execute(Command::Batch(vec![
        Command::PutShape(square),
        Command::PutShape(tunnel),
        Command::PutShape(fan),
        Command::PutSong(Box::new(song)),
        Command::PutInterface(left.clone()),
        Command::PutInterface(right.clone()),
    ]))?;

    let mut engine = LaserEngine::new();
    // Real interfaces come from the registry; here we keep a handle to look inside.
    println!(
        "Treiber: {:?}",
        DriverRegistry::with_builtin().ids().collect::<Vec<_>>()
    );
    let rows = [left, right].map(|config| (config, SimulatedDevice::default()));
    for (config, device) in &rows {
        engine.add_interface(
            config.clone(),
            BlockedArea::default(),
            Box::new(device.clone()),
        )?;
    }
    engine.set_show(Show::for_song(history.project(), song_id)?)?;
    engine.arm();
    let start_s = engine.now_s() + 0.1;
    engine.set_transport(Transport {
        playing: true,
        engine_s: start_s,
        ..Transport::default()
    })?;
    sleep(Duration::from_secs_f64(4.2));
    engine.blackout();

    let (width, height) = (SIZE * MOMENTS_S.len() as f32, (SIZE + 30.0) * 2.0);
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" \
         font-family=\"sans-serif\" font-size=\"13\"><rect width=\"100%\" height=\"100%\" fill=\"#111\"/>"
    );
    for (row, (config, device)) in rows.iter().enumerate() {
        println!("{}: {:?}", config.name, engine.stats(config.id));
        let top = row as f32 * (SIZE + 30.0);
        let frames = device.frames();
        for (col, moment_s) in MOMENTS_S.iter().enumerate() {
            let left_px = col as f32 * SIZE;
            let at = start_s + moment_s;
            write!(
                svg,
                "<text x=\"{}\" y=\"{}\" fill=\"#ccc\">{} · {moment_s} s</text>",
                left_px + 6.0,
                top + 19.0,
                config.name
            )?;
            write!(
                svg,
                "<g transform=\"translate({left_px} {})\"><rect x=\"2\" y=\"2\" width=\"{w}\" \
                 height=\"{w}\" fill=\"#000\" stroke=\"#444\"/>",
                top + 28.0,
                w = SIZE - 4.0
            )?;
            for zone in &config.safety.zones {
                let outline: Vec<_> = zone.outline.iter().map(|p| px(*p)).collect();
                write!(
                    svg,
                    "<polygon points=\"{}\" fill=\"#3a1212\"/>",
                    outline.join(" ")
                )?;
            }
            if let Some(frame) = frames
                .iter()
                .find(|f| f.start_s <= at && at < f.start_s + f.duration_s)
            {
                draw(&mut svg, frame)?;
            }
            svg.push_str("</g>");
        }
    }
    svg.push_str("</svg>");
    if let Some(dir) = std::path::Path::new(&path).parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, svg)?;
    println!("geschrieben: {path}");
    Ok(())
}

fn px(p: Point) -> String {
    let scale = |v: f32| 2.0 + (v + 1.0) * 0.5 * (SIZE - 4.0);
    format!("{:.1},{:.1}", scale(p.x), scale(-p.y))
}

fn draw(svg: &mut String, frame: &SimulatedFrame) -> std::fmt::Result {
    for pair in frame.points.windows(2) {
        let c = pair[1].color;
        if c.is_lit() {
            let byte = |v: f32| (v * 255.0) as u8;
            write!(
                svg,
                "<path d=\"M{} L{}\" stroke=\"rgb({},{},{})\" stroke-width=\"{}\" \
                 stroke-linecap=\"round\"/>",
                px(pair[0].pos),
                px(pair[1].pos),
                byte(c.r),
                byte(c.g),
                byte(c.b),
                if pair[0].pos == pair[1].pos { 5 } else { 2 }
            )?;
        }
    }
    Ok(())
}
