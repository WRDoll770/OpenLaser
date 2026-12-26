//! The whole player with real files and a simulated sound card.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use audio_engine::{
    AudioError, AudioPlayer, DeckState, ManualOutput, PlayerEvent, PreloadState, Sound, StemFiles,
    StemPlay, StemWriter, probe, read_stereo,
};
use core_model::{SongId, StemMix, Transport};

/// Writes a 16 bit WAV file.
fn wav(path: &Path, rate: u32, channels: u16, frames: usize, sample: impl Fn(usize) -> f32) {
    let data = frames as u32 * u32::from(channels) * 2;
    let mut out = Vec::with_capacity(data as usize + 44);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(channels.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * u32::from(channels) * 2).to_le_bytes());
    out.extend((channels * 2).to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    for i in 0..frames {
        let value = (sample(i) * 32_768.0) as i16;
        for _ in 0..channels {
            out.extend(value.to_le_bytes());
        }
    }
    std::fs::write(path, out).unwrap();
}

struct Rig {
    dir: tempfile::TempDir,
    player: AudioPlayer,
    output: ManualOutput,
    rate: u32,
    /// Frames fetched so far.
    frame: u64,
    transport: Transport,
    events: Vec<PlayerEvent>,
}

impl Rig {
    fn new(rate: u32) -> Self {
        let (player, output) = AudioPlayer::manual(rate);
        Self {
            dir: tempfile::tempdir().unwrap(),
            player,
            output,
            rate,
            frame: 0,
            transport: Transport::default(),
            events: Vec::new(),
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A song of constant level, so that cuts and gaps are easy to see.
    fn level(&self, name: &str, seconds: f64, level: f32) -> PathBuf {
        let path = self.file(name);
        let frames = (seconds * f64::from(self.rate)) as usize;
        wav(&path, self.rate, 2, frames, |_| level);
        path
    }

    fn now_s(&self) -> f64 {
        self.frame as f64 / f64::from(self.rate)
    }

    fn poll(&mut self) {
        for event in self.player.poll() {
            if let PlayerEvent::Transport(t) = event {
                self.transport = t;
            } else {
                self.events.push(event);
            }
        }
    }

    fn render(&mut self, frames: usize) -> Vec<[f32; 2]> {
        let out = self.output.render(frames, self.now_s());
        self.frame += frames as u64;
        self.poll();
        out
    }

    fn wait_for(&mut self, wanted: impl Fn(&PlayerEvent) -> bool) -> PlayerEvent {
        let start = Instant::now();
        loop {
            self.poll();
            if let Some(i) = self.events.iter().position(&wanted) {
                return self.events.drain(..=i).next_back().unwrap();
            }
            assert!(start.elapsed() < Duration::from_secs(20), "nothing came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn load(&mut self, song: SongId, sound: impl Into<Sound>) {
        self.player.load(song, sound);
        self.wait_for(|e| *e == PlayerEvent::Loaded(song));
    }
}

#[test]
fn preloaded_song_starts_at_once() {
    let mut rig = Rig::new(8000);
    let (a, b) = (
        rig.level("a.wav", 20.0, 0.25),
        rig.level("b.wav", 20.0, 0.5),
    );
    let (song_a, song_b) = (SongId::new(), SongId::new());
    rig.load(song_a, &a);
    rig.player.play();
    assert_eq!(rig.render(100)[0], [0.25; 2]);

    rig.player.preload(song_b, &b);
    rig.wait_for(|e| *e == PlayerEvent::Preloaded(song_b));
    assert_eq!(rig.player.status().preload, PreloadState::Ready(song_b));
    assert_eq!(rig.render(100)[99], [0.25; 2], "the first song plays on");

    // The file is not even needed any more for the start.
    std::fs::remove_file(&b).unwrap();
    rig.player.load(song_b, &b);
    rig.poll();
    assert!(!rig.transport.playing, "no cue of b at a position of a");
    assert_eq!(rig.player.status().state, DeckState::Paused);
    rig.player.play();
    let out = rig.render(400);
    assert!(out[0][0] >= 0.5, "second song from the first sample");
    assert_eq!(out[399], [0.5; 2], "first song has faded out");
    assert_eq!(rig.transport.song_s, 0.0);
    assert_eq!(rig.player.status().song, Some(song_b));
}

#[test]
fn position_is_exact_over_ten_minutes_and_nothing_is_lost() {
    const RATE: u32 = 8000;
    let mut rig = Rig::new(RATE);
    let path = rig.file("long.wav");
    // Every second one single loud sample.
    let click = |i: usize| if i.is_multiple_of(8000) { 0.9 } else { 0.0 };
    wav(&path, RATE, 1, 605 * 8000, click);
    let song = SongId::new();
    rig.load(song, &path);
    rig.render(1234);
    rig.player.play();
    let mut clicks = 0;
    for _ in 0..(601 * 8000 / 256) {
        let start = rig.now_s();
        let out = rig.render(256);
        for (i, _) in out.iter().enumerate().filter(|(_, f)| f[0] > 0.5) {
            let heard_s = start + i as f64 / f64::from(RATE);
            let position = rig.transport.song_time(heard_s).unwrap();
            let error = position - f64::from(clicks);
            assert!(error.abs() < 0.001, "click {clicks}: off by {error} s");
            clicks += 1;
        }
    }
    assert_eq!(clicks, 601);
    assert_eq!(rig.player.status().underruns, 0);
}

#[test]
fn pause_resume_and_return_to_start() {
    let mut rig = Rig::new(8000);
    let path = rig.level("a.wav", 10.0, 0.5);
    let song = SongId::new();
    rig.load(song, &path);
    // Playing is remembered while loading; here it is just loaded and waits.
    assert_eq!(rig.render(100), vec![[0.0; 2]; 100]);
    rig.player.play();
    rig.render(8000);
    rig.player.pause();
    let out = rig.render(8000);
    let steps = out.windows(2).map(|w| (w[1][0] - w[0][0]).abs());
    assert!(steps.fold(0.0, f32::max) < 0.02, "no click");
    assert_eq!(out[7999], [0.0; 2]);
    assert!(!rig.transport.playing);
    rig.render(100);
    let position = rig.player.status().position_s;
    assert!((1.0..1.01).contains(&position), "{position}");

    rig.player.play();
    rig.render(8000);
    assert!(rig.transport.playing);
    rig.player.return_to_start();
    assert_eq!(rig.player.status().state, DeckState::Playing);
    let jumped_at = rig.now_s();
    rig.render(80);
    let position = rig.transport.song_time(jumped_at).unwrap();
    assert!(position.abs() < 1e-9, "{position}");

    rig.player.pause();
    rig.player.return_to_start();
    rig.render(800);
    assert_eq!(rig.player.status().position_s, 0.0);
    assert_eq!(rig.player.status().state, DeckState::Paused);
}

#[test]
fn play_during_loading_and_end_of_song() {
    let mut rig = Rig::new(8000);
    let path = rig.level("short.wav", 4.0, 0.5);
    let song = SongId::new();
    rig.player.load(song, &path);
    rig.player.play();
    rig.wait_for(|e| *e == PlayerEvent::Loaded(song));
    let out = rig.render(5 * 8000);
    assert_eq!(out.iter().filter(|f| f[0] == 0.5).count(), 4 * 8000);
    rig.render(10);
    rig.wait_for(|e| *e == PlayerEvent::Finished(song));
    assert_eq!(rig.player.status().state, DeckState::Finished);
    assert!(!rig.transport.playing);
    // Playing once more begins again.
    rig.player.play();
    assert_eq!(rig.render(10)[0], [0.5; 2]);
}

#[test]
fn seek_lands_on_the_sample() {
    // The same position with and without resampling.
    for file_rate in [8000u32, 11_025] {
        let mut rig = Rig::new(8000);
        let path = rig.file("ramp.wav");
        let end = 10 * file_rate as usize;
        wav(&path, file_rate, 1, end, |i| i as f32 / end as f32);
        let song = SongId::new();
        rig.load(song, &path);
        rig.player.play();
        rig.render(100);
        rig.player.seek(6.5);
        let start = Instant::now();
        while rig.player.status().position_s < 6.0 {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(1));
            rig.poll();
        }
        let from = rig.now_s();
        let out = rig.render(400);
        let expected = (6.5 + 399.0 / 8000.0) / 10.0;
        let value = f64::from(out[399][0]);
        assert!((value - expected).abs() < 1e-3, "{value} {expected}");
        assert!((rig.transport.song_time(from).unwrap() - 6.5).abs() < 1e-4);
    }
}

#[test]
fn resampling_keeps_length_and_timing() {
    let mut rig = Rig::new(48_000);
    let path = rig.file("cd.wav");
    // A single hump of sound in the middle of five seconds at 44.1 kHz.
    let hump = |i: usize| {
        let x = (i as f32 - 110_250.0) / 200.0;
        0.8 * (-x * x).exp()
    };
    wav(&path, 44_100, 2, 220_500, hump);
    assert_eq!(probe(&path).unwrap().duration_s, 5.0);
    let song = SongId::new();
    rig.load(song, &path);
    rig.player.play();
    let out = rig.render(240_000);
    let peak = (0..out.len()).max_by(|a, b| out[*a][0].total_cmp(&out[*b][0]));
    assert!(peak.unwrap().abs_diff(120_000) <= 2, "{peak:?}");
    assert!(!rig.events.contains(&PlayerEvent::Finished(song)));
    rig.render(10);
    rig.render(10);
    rig.wait_for(|e| *e == PlayerEvent::Finished(song));
}

#[test]
fn survives_losing_the_sound_card() {
    let mut rig = Rig::new(8000);
    let path = rig.level("a.wav", 20.0, 0.5);
    let song = SongId::new();
    rig.load(song, &path);
    rig.player.play();
    for _ in 0..40 {
        rig.render(800);
    }

    rig.output.unplug();
    rig.wait_for(|e| matches!(e, PlayerEvent::SoundCardLost(_)));
    assert!(!rig.transport.playing, "lasers stand still");
    let stands_at = rig.transport.song_s;
    assert!((3.8..4.1).contains(&stands_at), "{stands_at}");
    // Even wild clicking meanwhile leaves the right state behind.
    for _ in 0..100 {
        rig.player.toggle_play();
    }
    rig.output.plug_in(8000);
    rig.wait_for(|e| *e == PlayerEvent::SoundCardReady);
    let start = Instant::now();
    while !rig.transport.playing || rig.player.status().position_s < 3.9 {
        assert!(start.elapsed() < Duration::from_secs(20));
        rig.render(80);
    }
    let position = rig.player.status().position_s;
    assert!(position < 6.0, "{position}");

    // Another card with another sample rate.
    rig.output.unplug();
    rig.output.plug_in(11_025);
    rig.rate = 11_025;
    rig.frame = 0;
    rig.wait_for(|e| *e == PlayerEvent::Loaded(song));
    let start = Instant::now();
    while !rig.transport.playing {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(1));
        rig.render(80);
    }
    let resumed = rig.player.status().position_s;
    assert!((resumed - position).abs() < 0.5, "{position} {resumed}");
}

#[test]
fn bad_files_are_reported_and_disturb_nothing() {
    let mut rig = Rig::new(8000);
    let good = rig.level("good.wav", 10.0, 0.5);
    let bad = rig.file("bad.mp3");
    std::fs::write(&bad, vec![7u8; 5000]).unwrap();
    let (song, broken) = (SongId::new(), SongId::new());
    rig.load(song, &good);
    rig.player.play();
    rig.render(100);
    rig.player.preload(broken, &bad);
    let event = rig.wait_for(|e| matches!(e, PlayerEvent::LoadFailed(..)));
    assert!(matches!(event, PlayerEvent::LoadFailed(id, _) if id == broken));
    assert_eq!(rig.render(100)[99], [0.5; 2]);
    assert!(matches!(
        probe(&rig.file("missing.wav")),
        Err(AudioError::Open(_))
    ));
}

/// Compressed formats add silence at the start, which has to be cut off again.
/// Otherwise the lasers would be early or late depending on the file type.
#[test]
fn every_format_is_in_time_from_the_start_and_after_a_jump() {
    let files = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/files");
    // The MP4 reader does not know the encoder's lead-in and leaves it in the
    // song. That is harmless as long as it is the same everywhere, because cues
    // are placed on what this player plays.
    let lead_in_s = 1024.0 / 44_100.0;
    for (format, click_s) in [
        ("flac", 1.0),
        ("mp3", 1.0),
        ("ogg", 1.0),
        ("m4a", 1.0 + lead_in_s),
    ] {
        // One click exactly at 1 s in 2 s of silence.
        let path = files.join(format!("click.{format}"));
        let length = probe(&path).unwrap().duration_s;
        assert!((length - 2.0).abs() < 0.03, "{format}: {length} s");
        for start_s in [0.0, 0.02, 0.7] {
            let mut rig = Rig::new(48_000);
            let song = SongId::new();
            rig.load(song, &path);
            if start_s > 0.0 {
                rig.player.seek(start_s);
                while rig.player.status().position_s < start_s {
                    std::thread::sleep(Duration::from_millis(1));
                    rig.poll();
                }
            }
            rig.player.play();
            let from = rig.now_s();
            let out = rig.render(60_000);
            let loudest = (0..out.len()).max_by(|a, b| out[*a][0].total_cmp(&out[*b][0]));
            let heard_s = from + loudest.unwrap() as f64 / 48_000.0;
            let position = rig.transport.song_time(heard_s).unwrap();
            let error = position - click_s;
            assert!(error.abs() < 0.001, "{format} from {start_s}: {error} s");
        }
    }
}

/// Timecode from another device, whose clock runs a little differently.
#[test]
fn follows_an_external_clock() {
    const RATE: u32 = 8000;
    let mut rig = Rig::new(RATE);
    // The level tells the position in the song.
    let path = rig.file("ramp.wav");
    let seconds = 60.0;
    let frames = (seconds * f64::from(RATE)) as usize;
    wav(&path, RATE, 2, frames, |i| i as f32 / frames as f32);
    let heard_s = |out: &[[f32; 2]]| f64::from(out.last().unwrap()[0]) * seconds;
    rig.load(SongId::new(), &path);

    let speed = 1.0005;
    // Position that the clock asks for at time 0.
    let mut offset = -0.7;
    let mut silent = 0;
    for block in 0..2500 {
        if block == 1000 {
            offset += 20.0; // To where nothing is in memory.
        }
        if block == 2000 {
            offset -= 38.0; // Back, close to the start.
        }
        let clock = Transport {
            playing: true,
            engine_s: 0.0,
            song_s: offset,
            rate: speed,
        };
        let now = rig.now_s();
        rig.player.follow(&clock, now);
        // Loading a file takes real time.
        std::thread::sleep(Duration::from_millis(1));
        let out = rig.render(80);
        let wanted = clock.song_time(rig.now_s()).unwrap();
        let settled = !(1000..1300).contains(&block) && !(2000..2300).contains(&block);
        if block < 65 {
            assert_eq!(out[79], [0.0; 2], "not begun yet");
        } else if out[79] == [0.0; 2] {
            silent += 1;
        } else if settled && block > 100 {
            let error = heard_s(&out) - wanted;
            // 16 bits are 2 ms of this ramp.
            assert!(error.abs() < 0.006, "block {block}: {error}");
            let error = rig.transport.song_time(rig.now_s()).unwrap() - wanted;
            assert!(error.abs() < 0.003, "lasers, block {block}: {error}");
        }
    }
    assert!(silent < 150, "{silent}");
    rig.player.stop_following();
    rig.render(80);
    let before = rig.player.status().position_s;
    rig.render(7920);
    rig.render(80);
    let played = rig.player.status().position_s - before;
    assert!((played - 1.0).abs() < 1e-6, "back at the usual speed");
}

/// Whatever is taken away must be gone completely, so the stems have to run
/// exactly in step with the song, whatever its format and wherever it starts.
#[test]
fn stems_run_in_step_with_the_song() {
    for rate in [44_100, 48_000] {
        for ending in ["flac", "mp3", "m4a", "ogg", "wav"] {
            let mut rig = Rig::new(rate);
            let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/files/click");
            let mut file = file.with_extension(ending);
            if ending == "wav" {
                // The stems have another sample rate than this one.
                file = rig.file("a.wav");
                let turn = std::f32::consts::TAU * 10_000.0 / 48_000.0;
                let fade = |i: usize| (i.min(144_000 - i) as f32 / 1000.0).min(1.0);
                wav(&file, 48_000, 2, 144_000, |i| {
                    (i as f32 * turn).sin() * 0.6 * fade(i)
                });
            }
            let whole = read_stereo(&file, 44_100, |_| true).unwrap().unwrap();
            let silence = vec![[0.0; 2]; whole.len()];
            let stems = StemFiles::in_folder(rig.file("stems"));
            assert!(!stems.exist());
            let mut writer = StemWriter::create(&stems, 44_100).unwrap();
            writer.write([&whole, &silence, &silence]).unwrap();
            writer.finish().unwrap();
            assert!(stems.exist());

            let song = SongId::new();
            let stems = Some(stems);
            rig.load(song, Sound::Song { file, stems });
            assert!(rig.player.status().has_stems);
            rig.player.play();
            let loudest = |sound: Vec<[f32; 2]>| {
                let samples = sound.as_flattened().iter();
                samples.fold(0.0f32, |max, s| max.max(s.abs()))
            };
            let second = rate as usize;
            assert!(loudest(rig.render(second * 3 / 2)) > 0.5);
            let mut mix = StemMix::default();
            mix.drums.mute = true;
            rig.player.set_stems(song, &StemPlay::new(mix, &[], None));
            rig.render(second / 50);
            for start_s in [0.0, 0.9, 0.4321] {
                rig.player.seek(start_s);
                let ready = |rig: &Rig| rig.player.status().position_s;
                let start = Instant::now();
                while (ready(&rig) - start_s).abs() > 1e-3 {
                    assert!(start.elapsed() < Duration::from_secs(20));
                    rig.poll();
                    std::thread::sleep(Duration::from_millis(1));
                }
                let left = loudest(rig.render(second));
                println!("{ending} {rate} from {start_s}: {left}");
                assert!(left < 0.002, "{ending} {rate} from {start_s}: {left}");
            }
        }
    }
}

#[test]
fn song_plays_without_its_stems() {
    let mut rig = Rig::new(8000);
    let file = rig.level("a.wav", 2.0, 0.5);
    let stems = Some(StemFiles::in_folder(rig.file("weg")));
    let song = SongId::new();
    rig.load(song, Sound::Song { file, stems });
    assert!(!rig.player.status().has_stems);
    // Settings from before the files were lost.
    let mut mix = StemMix::default();
    mix.other.mute = true;
    rig.player.set_stems(song, &StemPlay::new(mix, &[], None));
    rig.player.play();
    rig.render(1000);
    rig.player.return_to_start();
    assert_eq!(rig.render(1000)[500], [0.5; 2]);
}
