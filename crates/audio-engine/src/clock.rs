use core_model::Transport;

use crate::renderer::Report;

/// Typical scatter of the sound card's time stamps.
const JITTER_S: f64 = 0.001;
/// Sound card clocks are usually off by less than this.
const DRIFT: f64 = 3e-4;
/// How much the drift itself may change per square root of a second.
const DRIFT_CHANGE: f64 = 1e-7;
/// Time stamps further off than this mean a real interruption.
const JUMP_S: f64 = 0.03;
/// The lasers get a new anchor once the old one is off by this much.
const CORRECTION_S: f64 = 0.0003;

/// Relates the sound card's sample count to the common clock (Kalman filter for
/// offset and drift). Single time stamps are off by milliseconds, and the two
/// clocks slowly run apart; both would be visible against the music.
struct ClockFilter {
    frame: u64,
    time_s: f64,
    /// Common seconds per sound card second, minus one.
    drift: f64,
    p: [f64; 3],
}

impl ClockFilter {
    fn new(frame: u64, time_s: f64) -> Self {
        Self {
            frame,
            time_s,
            drift: 0.0,
            p: [JITTER_S * JITTER_S, 0.0, DRIFT * DRIFT],
        }
    }

    /// Takes in a time stamp and returns the smoothed time of the same frame.
    fn update(&mut self, frame: u64, measured_s: f64, rate: f64) -> f64 {
        let dt = frame.saturating_sub(self.frame) as f64 / rate;
        let predicted = self.time_s + dt * (1.0 + self.drift);
        let error = measured_s - predicted;
        if error.abs() > JUMP_S || frame < self.frame {
            *self = Self::new(frame, measured_s);
            return measured_s;
        }
        let [p00, p01, p11] = self.p;
        let p00 = p00 + 2.0 * dt * p01 + dt * dt * p11;
        let p01 = p01 + dt * p11;
        let p11 = p11 + DRIFT_CHANGE * DRIFT_CHANGE * dt;
        let s = p00 + JITTER_S * JITTER_S;
        let (k0, k1) = (p00 / s, p01 / s);
        self.frame = frame;
        self.time_s = predicted + k0 * error;
        self.drift += k1 * error;
        self.p = [(1.0 - k0) * p00, (1.0 - k0) * p01, p11 - k1 * p01];
        self.time_s
    }
}

/// Turns the reports of the callback into the transport for the lasers.
#[derive(Default)]
pub(crate) struct TransportTracker {
    clock: Option<(u32, ClockFilter)>,
    stream: Option<u32>,
    last: Transport,
}

impl TransportTracker {
    /// Returns a new anchor when the old one no longer fits.
    pub fn update(&mut self, report: &Report, rate: u32) -> Option<Transport> {
        let rate = f64::from(rate);
        let audible_s = match &mut self.clock {
            Some((session, clock)) if *session == report.session => {
                clock.update(report.device_frame, report.audible_s, rate)
            }
            _ => {
                let clock = ClockFilter::new(report.device_frame, report.audible_s);
                self.clock = Some((report.session, clock));
                report.audible_s
            }
        };
        let drift = self.clock.as_ref().map_or(0.0, |(_, c)| c.drift);
        let now = Transport {
            playing: report.running,
            engine_s: audible_s,
            song_s: report.song_frame / rate,
            rate: report.speed / (1.0 + drift),
        };
        let fits = self.stream == report.stream
            && self.last.playing == now.playing
            && match self.last.song_time(audible_s) {
                Some(expected) => (expected - now.song_s).abs() <= CORRECTION_S,
                None => self.last.song_s == now.song_s,
            };
        if fits {
            return None;
        }
        self.stream = report.stream;
        self.last = now;
        Some(now)
    }

    /// Where the music is.
    pub fn transport(&self) -> Transport {
        self.last
    }

    /// Without the sound card, or until another song is there, the music stands still
    /// at a place.
    pub fn stop(&mut self, song_s: f64) -> Option<Transport> {
        if !self.last.playing && self.last.song_s == song_s {
            return None;
        }
        self.last.playing = false;
        self.last.song_s = song_s;
        Some(self.last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_stays_exact_for_ten_minutes() {
        const RATE: f64 = 48_000.0;
        for drift in [-150e-6, 0.0, 150e-6] {
            let mut tracker = TransportTracker::default();
            let mut transport = Transport::default();
            let mut anchors = 0;
            let mut seed = 1u32;
            let mut worst: f64 = 0.0;
            for block in 0..56_250u64 {
                let frame = block * 512;
                let truth = 5.0 + frame as f64 / RATE * (1.0 + drift);
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (f64::from(seed >> 16) / 65_535.0 - 0.5) * 0.004;
                let report = Report {
                    session: 1,
                    device_frame: frame,
                    audible_s: truth + noise,
                    stream: Some(1),
                    song_frame: frame as f64,
                    speed: 1.0,
                    running: true,
                    ended: false,
                    underruns: 0,
                };
                if let Some(new) = tracker.update(&report, 48_000) {
                    transport = new;
                    anchors += 1;
                }
                if block > 200 {
                    let error = transport.song_time(truth).unwrap() - frame as f64 / RATE;
                    worst = worst.max(error.abs());
                }
            }
            assert!(worst < 0.001, "drift {drift}: off by {worst} s");
            assert!(anchors < 500, "{anchors} corrections");
        }
    }
}
