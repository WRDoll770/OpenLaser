use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Time, TimeBase};

use crate::mixdown::{MixReader, MixSound};

/// Decoded before the goal of a jump. Compressed formats need some packets until
/// the sound is right again.
const PREROLL_S: f64 = 0.1;

/// One stereo sample.
pub(crate) type Frame = [f32; 2];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    #[error("Die Datei lässt sich nicht öffnen: {0}")]
    Open(String),
    #[error("Das Audioformat wird nicht unterstützt: {0}")]
    Unsupported(String),
    #[error("Die Datei enthält keinen Ton.")]
    NoAudio,
    #[error("Fehler beim Schreiben: {0}")]
    Write(String),
    #[error("Fehler beim Lesen: {0}")]
    Read(String),
}

/// Facts about an audio file, for importing it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioInfo {
    pub duration_s: f64,
    pub sample_rate: u32,
}

/// Reads the length of a file. Decodes all of it if the header does not say.
pub fn probe(path: &Path) -> Result<AudioInfo, AudioError> {
    let mut decoder = Decoder::open(path)?;
    // One packet proves that the content really can be decoded.
    let mut chunk = Vec::new();
    let mut more = decoder.read(&mut chunk)?;
    let frames = match decoder.frames {
        Some(frames) => frames,
        None => {
            let mut frames = chunk.len() as u64;
            while more {
                chunk.clear();
                more = decoder.read(&mut chunk)?;
                frames += chunk.len() as u64;
            }
            frames
        }
    };
    if frames == 0 {
        return Err(AudioError::NoAudio);
    }
    Ok(AudioInfo {
        duration_s: frames as f64 / f64::from(decoder.rate),
        sample_rate: decoder.rate,
    })
}

/// Decodes a file to stereo at its own sample rate.
struct Decoder {
    format: Box<dyn FormatReader>,
    codec: Box<dyn AudioDecoder>,
    track: u32,
    time_base: Option<TimeBase>,
    rate: u32,
    channels: usize,
    frames: Option<u64>,
    samples: Vec<f32>,
    /// Frames still to be dropped after a seek.
    skip: usize,
    /// Goal of a seek until the first sound from there has been decoded.
    seeking_s: Option<f64>,
}

impl Decoder {
    fn open(path: &Path) -> Result<Self, AudioError> {
        let unsupported = |e: SymphoniaError| AudioError::Unsupported(e.to_string());
        let file = File::open(path).map_err(|e| AudioError::Open(e.to_string()))?;
        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(extension);
        }
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                MediaSourceStream::new(Box::new(file), Default::default()),
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(unsupported)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or(AudioError::NoAudio)?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or(AudioError::NoAudio)?;
        let codec = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(unsupported)?;
        let mut decoder = Self {
            track: track.id,
            time_base: track.time_base,
            rate: params.sample_rate.unwrap_or(0),
            channels: 0,
            frames: track.num_frames,
            format,
            codec,
            samples: Vec::new(),
            skip: 0,
            seeking_s: None,
        };
        // Some formats only reveal rate and channels in the audio data itself.
        if !decoder.next_buffer()? {
            return Err(AudioError::NoAudio);
        }
        Ok(decoder)
    }

    /// Moves to `time_s`, measured from the start of the song.
    fn seek(&mut self, path: &Path, time_s: f64) -> Result<(), AudioError> {
        if self.try_seek(time_s).is_none() {
            // Slow but exact: read from the start and drop everything before.
            *self = Self::open(path)?;
            self.skip = (time_s * f64::from(self.rate)).round() as usize;
        }
        Ok(())
    }

    fn try_seek(&mut self, time_s: f64) -> Option<()> {
        self.time_base?;
        let to = SeekTo::Time {
            time: Time::try_from_secs_f64((time_s - PREROLL_S).max(0.0))?,
            track_id: Some(self.track),
        };
        self.format.seek(SeekMode::Accurate, to).ok()?;
        self.codec.reset();
        self.samples.clear();
        self.skip = 0;
        self.seeking_s = Some(time_s);
        Some(())
    }

    /// Fills `samples` with the next decoded packet. `false` at the end.
    fn next_buffer(&mut self) -> Result<bool, AudioError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(false),
                // Files that were cut off play as far as they go.
                Err(SymphoniaError::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(AudioError::Read(e.to_string())),
            };
            if packet.track_id != self.track {
                continue;
            }
            match self.codec.decode(&packet) {
                Ok(audio) => {
                    let spec = audio.spec();
                    let (rate, channels) = (spec.rate(), spec.channels().count());
                    if self.channels == 0 {
                        (self.rate, self.channels) = (rate, channels);
                    } else if (self.rate, self.channels) != (rate, channels) {
                        return Err(AudioError::Unsupported(
                            "Format wechselt mitten in der Datei".into(),
                        ));
                    }
                    if audio.frames() == 0 || channels == 0 {
                        continue;
                    }
                    self.samples.resize(audio.samples_interleaved(), 0.0);
                    audio.copy_to_slice_interleaved(&mut self.samples);
                    self.finish_seek(&packet);
                    return Ok(true);
                }
                // A damaged spot becomes silence of the same length, so that
                // everything after it stays in time with the cues.
                Err(SymphoniaError::DecodeError(_)) if self.channels > 0 => {
                    let seconds = self
                        .time_base
                        .and_then(|base| base.calc_duration(packet.dur))
                        .map_or(0.0, |d| d.as_secs_f64());
                    let frames = (seconds * f64::from(self.rate)).round() as usize;
                    self.samples.clear();
                    self.samples.resize(frames * self.channels, 0.0);
                    return Ok(true);
                }
                Err(SymphoniaError::DecodeError(_)) => {}
                Err(e) => return Err(AudioError::Read(e.to_string())),
            }
        }
    }

    /// Lines up the first sound after a seek. Where the format says it went is
    /// not enough, because some codecs stay silent for the first packet.
    fn finish_seek(&mut self, packet: &Packet) {
        let Some(goal_s) = self.seeking_s.take() else {
            return;
        };
        let start = self.time_base.and_then(|base| {
            let trimmed = base.calc_duration(packet.trim_start)?.as_secs_f64();
            Some(base.calc_time(packet.pts)?.as_secs_f64() + trimmed)
        });
        let missing_s = goal_s - start.unwrap_or(goal_s);
        let frames = (missing_s.abs() * f64::from(self.rate)).round() as usize;
        if missing_s >= 0.0 {
            self.skip = frames;
        } else {
            let gap = std::iter::repeat_n(0.0, frames * self.channels);
            self.samples.splice(..0, gap);
        }
    }

    /// Appends the next piece. `false` once there is nothing more to come.
    fn read(&mut self, out: &mut Vec<Frame>) -> Result<bool, AudioError> {
        if self.samples.is_empty() && !self.next_buffer()? {
            return Ok(false);
        }
        let frames = self.samples.chunks_exact(self.channels);
        let skipped = self.skip.min(frames.len());
        self.skip -= skipped;
        // Mono goes to both sides; of surround sound the front pair is used.
        out.extend(
            frames
                .skip(skipped)
                .map(|f| [f[0], if f.len() > 1 { f[1] } else { f[0] }]),
        );
        self.samples.clear();
        Ok(true)
    }
}

enum Input {
    File(Box<Decoder>),
    Mix(Box<MixReader>),
}

/// Delivers a file or a mix at the sample rate of the sound card.
pub(crate) struct Source {
    input: Input,
    resampler: Option<Resampling>,
    pub duration_s: Option<f64>,
}

struct Resampling {
    fft: Fft<f32>,
    input: Vec<Frame>,
    output: Vec<f32>,
    /// Output still to be dropped, as the filter needs a moment to start.
    delay: usize,
    frames_in: u64,
    frames_out: u64,
    ratio: f64,
}

impl Source {
    pub fn open(path: &Path, rate: u32, start_s: f64) -> Result<Self, AudioError> {
        let mut decoder = Decoder::open(path)?;
        let duration_s = decoder.frames.map(|f| f as f64 / f64::from(decoder.rate));
        if start_s > 0.0 {
            decoder.seek(path, start_s)?;
        }
        let from = decoder.rate;
        Self::with(Input::File(Box::new(decoder)), duration_s, from, rate)
    }

    /// Mixes the songs while they play.
    pub fn mix(sound: &Arc<MixSound>, rate: u32, start_s: f64) -> Result<Self, AudioError> {
        let mix = MixReader::open(sound.clone(), start_s);
        let duration_s = Some(mix.duration_s());
        Self::with(Input::Mix(Box::new(mix)), duration_s, MixReader::RATE, rate)
    }

    fn with(
        input: Input,
        duration_s: Option<f64>,
        from: u32,
        rate: u32,
    ) -> Result<Self, AudioError> {
        let resampler = if from == rate {
            None
        } else {
            let (from, to) = (from as usize, rate as usize);
            let fft = Fft::new(from, to, 1024, 2, FixedSync::Input)
                .map_err(|e| AudioError::Unsupported(e.to_string()))?;
            Some(Resampling {
                input: Vec::new(),
                output: vec![0.0; fft.output_frames_max() * 2],
                delay: fft.output_delay(),
                frames_in: 0,
                frames_out: 0,
                ratio: fft.resample_ratio(),
                fft,
            })
        };
        Ok(Self {
            input,
            resampler,
            duration_s,
        })
    }

    /// Appends the next piece. `false` once there is nothing more to come.
    pub fn read(&mut self, out: &mut Vec<Frame>) -> Result<bool, AudioError> {
        let Some(resampling) = &mut self.resampler else {
            return self.input.read(out);
        };
        let before = resampling.input.len();
        let more = self.input.read(&mut resampling.input)?;
        resampling.frames_in += (resampling.input.len() - before) as u64;
        resampling.run(out, !more)?;
        Ok(more)
    }
}

impl Input {
    fn read(&mut self, out: &mut Vec<Frame>) -> Result<bool, AudioError> {
        match self {
            Self::File(decoder) => decoder.read(out),
            Self::Mix(mix) => mix.read(out),
        }
    }
}

impl Resampling {
    fn run(&mut self, out: &mut Vec<Frame>, finish: bool) -> Result<(), AudioError> {
        let expected = (self.frames_in as f64 * self.ratio).round() as u64;
        let mut used = 0;
        loop {
            let needed = self.fft.input_frames_next();
            let available = self.input.len() - used;
            if available < needed && !(finish && self.frames_out < expected) {
                break;
            }
            let partial = available.min(needed);
            self.input
                .resize(self.input.len().max(used + needed), [0.0; 2]);
            let failed = |e: String| AudioError::Read(e);
            let input = self.input[used..used + needed].as_flattened();
            let input =
                InterleavedSlice::new(input, 2, needed).map_err(|e| failed(e.to_string()))?;
            let capacity = self.output.len() / 2;
            let mut output = InterleavedSlice::new_mut(&mut self.output, 2, capacity)
                .map_err(|e| failed(e.to_string()))?;
            let mut indexing = Indexing::new();
            indexing.partial_len = Some(partial);
            let (_, written) = self
                .fft
                .process_into_buffer(&input, &mut output, Some(&indexing))
                .map_err(|e| failed(e.to_string()))?;
            used += needed;

            let skipped = self.delay.min(written);
            self.delay -= skipped;
            let mut frames = written - skipped;
            if finish {
                frames = frames.min((expected - self.frames_out) as usize);
            }
            let (pairs, _) = self.output[skipped * 2..].as_chunks::<2>();
            out.extend_from_slice(&pairs[..frames]);
            self.frames_out += frames as u64;
        }
        self.input.drain(..used.min(self.input.len()));
        Ok(())
    }
}

/// Decodes a whole file to mono, for analysis. `progress` gets the seconds read
/// so far and ends the reading with `false`; then the result is `None`.
pub fn read_mono(
    path: &Path,
    rate: u32,
    progress: impl FnMut(f64) -> bool,
) -> Result<Option<Vec<f32>>, AudioError> {
    read(path, rate, |[left, right]| (left + right) / 2.0, progress)
}

/// The same in stereo.
pub fn read_stereo(
    path: &Path,
    rate: u32,
    progress: impl FnMut(f64) -> bool,
) -> Result<Option<Vec<Frame>>, AudioError> {
    read(path, rate, |frame| frame, progress)
}

fn read<T>(
    path: &Path,
    rate: u32,
    convert: impl Fn(Frame) -> T,
    mut progress: impl FnMut(f64) -> bool,
) -> Result<Option<Vec<T>>, AudioError> {
    let mut source = Source::open(path, rate, 0.0)?;
    let mut samples = Vec::new();
    let mut chunk = Vec::new();
    let mut more = true;
    while more {
        chunk.clear();
        more = source.read(&mut chunk)?;
        samples.extend(chunk.iter().map(|frame| convert(*frame)));
        if !progress(samples.len() as f64 / f64::from(rate)) {
            return Ok(None);
        }
    }
    Ok(Some(samples))
}
