//! Prints the tempo map of audio files:
//! `cargo run --release -p analysis-offline --example analyze -- song.mp3`

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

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
            }
            Err(error) => println!("  {error}"),
        }
    }
}
