//! Compares the separation with the Python original, see `docs/stem-model.md`:
//! `separate <folder for the model> <song.f32> <stems.f32>`. The files hold plain
//! stereo samples at 44.1 kHz; drums, bass and vocals come out one after the other.

use std::error::Error;
use std::path::Path;
use std::time::Instant;

use stem_separation::{Frame, Separator, Stems, Weights};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, folder, song, stems] = &args[..] else {
        return Err("Ordner, Eingabe und Ausgabe angeben".into());
    };
    let weights = Weights::in_folder(Path::new(folder));
    if !weights.is_present() {
        let start = Instant::now();
        weights.download(|_| true)?;
        println!("download: {:?}", start.elapsed());
    }
    let samples: Vec<f32> = std::fs::read(song)?
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let song: Vec<Frame> = samples.chunks_exact(2).map(|f| [f[0], f[1]]).collect();

    let start = Instant::now();
    let threads = std::thread::available_parallelism()?.get();
    let separator = Separator::new(&weights, threads)?;
    println!("load: {:?}", start.elapsed());
    let start = Instant::now();
    let mut all = Stems::default();
    separator.run(&song, |mut stretch| {
        all.drums.append(&mut stretch.drums);
        all.bass.append(&mut stretch.bass);
        all.vocals.append(&mut stretch.vocals);
        Ok(())
    })?;
    println!("run: {:?}", start.elapsed());
    let frames = [all.drums, all.bass, all.vocals].concat();
    let bytes: Vec<u8> = frames
        .as_flattened()
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    std::fs::write(stems, bytes)?;
    Ok(())
}
