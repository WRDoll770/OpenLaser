//! Prints the tempo map, the key and the structure of audio files:
//! `cargo run --release -p analysis-offline --example analyze -- song.mp3`

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use analysis_offline::{Key, Profile};

fn main() {
    for file in std::env::args().skip(1) {
        println!("{file}");
        let samples =
            match audio_engine::read_mono(Path::new(&file), analysis_offline::RATE, |_| true) {
                Ok(samples) => samples.unwrap_or_default(),
                Err(error) => {
                    println!("  {error}");
                    continue;
                }
            };
        let start = Instant::now();
        match analysis_offline::tempo_map(&samples, &AtomicBool::new(false)) {
            Ok(map) => {
                println!("  {}/4, {:.1?}", map.meters()[0].numerator, start.elapsed());
                for marker in map.markers() {
                    let bpm = map.bpm_at(marker.time_s + 1e-6);
                    let (time_s, beat) = (marker.time_s, marker.beat);
                    println!("  {time_s:8.3} s  beat {beat:5}  {bpm:7.2} bpm");
                }
                print_structure(&samples, &map);
            }
            Err(error) => println!("  {error}"),
        }
    }
}

fn print_structure(samples: &[f32], map: &core_model::TempoMap) {
    let profile = Profile::new(samples);
    let end = map.beat_at(samples.len() as f64 / f64::from(analysis_offline::RATE));
    let first = map.meters()[0];
    let bars = ((end - first.beat) / f64::from(first.numerator)).floor() as u32;
    let structure = profile.structure(map, bars);
    match profile.key {
        Some(key) => println!("  {}", name(key)),
        None => println!("  no key"),
    }
    let (intro, outro) = (structure.intro, structure.outro);
    println!("  {bars} bars, intro {intro}, outro {outro}");
}

fn name(key: Key) -> String {
    const NAMES: [&str; 12] = [
        "C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B",
    ];
    let (number, letter) = key.camelot();
    let mode = if key.minor { "minor" } else { "major" };
    format!(
        "{} {mode} ({number}{letter})",
        NAMES[usize::from(key.tonic)]
    )
}
