use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, OutputCallbackInfo, SampleFormat, SizedSample, StreamConfig};

use crate::decode::Frame;
use crate::renderer::Renderer;

const RETRY: Duration = Duration::from_secs(1);
const BLOCK: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutputEvent {
    Opened { rate: u32 },
    Lost { reason: String },
}

enum Signal {
    Quit,
    Broken(String),
}

/// Keeps the default sound card open on a thread of its own and opens it again
/// if it was unplugged.
pub(crate) struct SoundCard {
    signals: Sender<Signal>,
    thread: Option<JoinHandle<()>>,
}

impl SoundCard {
    pub fn start(
        renderer: Renderer,
        epoch: Instant,
        events: Sender<OutputEvent>,
    ) -> std::io::Result<Self> {
        let (signals, incoming) = channel();
        let thread = std::thread::Builder::new()
            .name("sound card".into())
            .spawn({
                let signals = signals.clone();
                move || run(renderer, epoch, &events, &signals, &incoming)
            })?;
        Ok(Self {
            signals,
            thread: Some(thread),
        })
    }
}

impl Drop for SoundCard {
    fn drop(&mut self) {
        let _ = self.signals.send(Signal::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    renderer: Renderer,
    epoch: Instant,
    events: &Sender<OutputEvent>,
    signals: &Sender<Signal>,
    incoming: &Receiver<Signal>,
) {
    let (back, returned) = channel();
    let mut renderer = Some(renderer);
    let mut reported = None;
    loop {
        // The callback owns the renderer while a stream exists and hands it back
        // when the stream is gone, however that happens.
        let Some(current) = renderer.take().or_else(|| returned.recv().ok()) else {
            return;
        };
        let lease = Lease {
            renderer: Some(current),
            back: back.clone(),
        };
        let reason = match open(lease, epoch, signals) {
            Ok((stream, rate)) => {
                reported = None;
                let _ = events.send(OutputEvent::Opened { rate });
                let signal = incoming.recv();
                drop(stream);
                match signal {
                    Ok(Signal::Broken(reason)) => reason,
                    Ok(Signal::Quit) | Err(_) => return,
                }
            }
            Err(reason) => reason,
        };
        if reported.as_ref() != Some(&reason) {
            let _ = events.send(OutputEvent::Lost {
                reason: reason.clone(),
            });
            reported = Some(reason);
        }
        // Messages of the old stream that arrive while waiting do not matter.
        let until = Instant::now() + RETRY;
        loop {
            match incoming.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Signal::Broken(_)) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Ok(Signal::Quit) | Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

struct Lease {
    renderer: Option<Renderer>,
    back: Sender<Renderer>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(renderer) = self.renderer.take() {
            let _ = self.back.send(renderer);
        }
    }
}

fn open(
    lease: Lease,
    epoch: Instant,
    signals: &Sender<Signal>,
) -> Result<(cpal::Stream, u32), String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("Keine Soundkarte gefunden.")?;
    let supported = device.default_output_config().map_err(|e| describe(&e))?;
    let config = supported.config();
    let rate = config.sample_rate;
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, config, lease, epoch, signals),
        SampleFormat::F64 => build::<f64>(&device, config, lease, epoch, signals),
        SampleFormat::I16 => build::<i16>(&device, config, lease, epoch, signals),
        SampleFormat::I32 => build::<i32>(&device, config, lease, epoch, signals),
        SampleFormat::U16 => build::<u16>(&device, config, lease, epoch, signals),
        SampleFormat::U8 => build::<u8>(&device, config, lease, epoch, signals),
        other => return Err(format!("Die Soundkarte verlangt das Format {other}.")),
    }?;
    stream.play().map_err(|e| describe(&e))?;
    Ok((stream, rate))
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    mut lease: Lease,
    epoch: Instant,
    signals: &Sender<Signal>,
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    if let Some(renderer) = &mut lease.renderer {
        renderer.begin_session(rate);
    }
    let mut block = [[0.0; 2]; BLOCK];
    let callback = move |data: &mut [T], info: &OutputCallbackInfo| {
        let stamp = info.timestamp();
        let latency = stamp.playback.saturating_duration_since(stamp.callback);
        let audible_s = (epoch.elapsed() + latency).as_secs_f64();
        let Some(renderer) = &mut lease.renderer else {
            return;
        };
        let mut done = 0;
        for piece in data.chunks_mut(BLOCK * channels) {
            let block = &mut block[..piece.len() / channels];
            let offset_s = f64::from(done as u32) / f64::from(rate);
            renderer.render(block, audible_s + offset_s);
            write(piece, channels, block);
            done += block.len();
        }
    };
    let signals = signals.clone();
    let on_error = move |error: cpal::Error| match error.kind() {
        // The stream carries on by itself after these.
        ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied => {}
        _ => {
            let _ = signals.send(Signal::Broken(describe(&error)));
        }
    };
    device
        .build_output_stream(config, callback, on_error, None)
        .map_err(|e| describe(&e))
}

/// For the user, who sees it after "Kein Ton.". The sound card is tried again
/// every second in any case.
fn describe(error: &cpal::Error) -> String {
    let text = match error.kind() {
        ErrorKind::StreamInvalidated => {
            "Das Audiogerät hat gewechselt, der Ton wird neu verbunden."
        }
        ErrorKind::DeviceNotAvailable => {
            "Das Audiogerät ist nicht verfügbar. Vielleicht wurde es abgezogen."
        }
        ErrorKind::DeviceBusy => "Ein anderes Programm benutzt das Audiogerät gerade.",
        ErrorKind::HostUnavailable => "Der Audiodienst des Computers läuft nicht.",
        ErrorKind::PermissionDenied => "OpenLaser darf das Audiogerät nicht benutzen.",
        ErrorKind::UnsupportedConfig => "Das Audiogerät unterstützt das Tonformat nicht.",
        // Rare, and only the original says what it is about.
        _ => return format!("Fehler am Audiogerät: {error}"),
    };
    text.to_owned()
}

/// Stereo goes to the first two outputs; a single output gets the mix of both.
fn write<T: SizedSample + FromSample<f32>>(out: &mut [T], channels: usize, block: &[Frame]) {
    for (frame, [left, right]) in out.chunks_mut(channels).zip(block) {
        if let [only] = frame {
            *only = T::from_sample((left + right) / 2.0);
            continue;
        }
        for (i, sample) in frame.iter_mut().enumerate() {
            *sample = T::from_sample(match i {
                0 => *left,
                1 => *right,
                _ => 0.0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usual_problems_are_told_in_german() {
        for kind in [
            ErrorKind::StreamInvalidated,
            ErrorKind::DeviceNotAvailable,
            ErrorKind::DeviceBusy,
            ErrorKind::HostUnavailable,
            ErrorKind::PermissionDenied,
            ErrorKind::UnsupportedConfig,
        ] {
            let text = describe(&cpal::Error::new(kind));
            assert!(!text.contains(&kind.to_string()), "{text}");
        }
        let other = describe(&cpal::Error::with_message(ErrorKind::BackendError, "x17"));
        assert!(other.contains("x17"), "{other}");
    }
}
