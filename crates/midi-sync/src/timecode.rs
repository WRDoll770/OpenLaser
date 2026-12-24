//! MIDI timecode: reading, writing, and following it.

use std::collections::VecDeque;

/// Frames per second of the timecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameRate {
    Fps24,
    #[default]
    Fps25,
    /// 29.97 per second. Some frame numbers are left out, so that the timecode
    /// stays with the real time.
    Fps30Drop,
    Fps30,
}

impl FrameRate {
    /// In the order of their numbers in MIDI.
    pub const ALL: [Self; 4] = [Self::Fps24, Self::Fps25, Self::Fps30Drop, Self::Fps30];

    pub fn frames_per_second(self) -> f64 {
        match self {
            Self::Fps24 => 24.0,
            Self::Fps25 => 25.0,
            Self::Fps30Drop => 30_000.0 / 1001.0,
            Self::Fps30 => 30.0,
        }
    }

    /// Frame numbers per second.
    fn count(self) -> u32 {
        match self {
            Self::Fps24 => 24,
            Self::Fps25 => 25,
            Self::Fps30Drop | Self::Fps30 => 30,
        }
    }

    fn number(self) -> u8 {
        self as u8
    }

    fn from_number(number: u8) -> Self {
        Self::ALL[usize::from(number & 3)]
    }
}

const DAY_H: u32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timecode {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
    pub rate: FrameRate,
}

impl Timecode {
    /// Number of the frame since midnight.
    pub fn frame(self) -> u32 {
        let minutes = u32::from(self.hours) * 60 + u32::from(self.minutes);
        let seconds = minutes * 60 + u32::from(self.seconds);
        let frame = seconds * self.rate.count() + u32::from(self.frames);
        match self.rate {
            // Two numbers are left out every minute, except every tenth.
            FrameRate::Fps30Drop => frame - 2 * (minutes - minutes / 10),
            _ => frame,
        }
    }

    pub fn from_frame(frame: u32, rate: FrameRate) -> Self {
        let mut number = frame;
        if rate == FrameRate::Fps30Drop {
            const TEN_MINUTES: u32 = 17_982;
            const MINUTE: u32 = 1_798;
            let (tens, rest) = (frame / TEN_MINUTES, frame % TEN_MINUTES);
            number += 18 * tens + 2 * (rest.saturating_sub(2) / MINUTE);
        }
        let count = rate.count();
        let seconds = number / count;
        Self {
            hours: (seconds / 3600 % DAY_H) as u8,
            minutes: (seconds / 60 % 60) as u8,
            seconds: (seconds % 60) as u8,
            frames: (number % count) as u8,
            rate,
        }
    }

    pub fn seconds(self) -> f64 {
        f64::from(self.frame()) / self.rate.frames_per_second()
    }

    fn is_valid(self) -> bool {
        let skipped = self.rate == FrameRate::Fps30Drop
            && self.frames < 2
            && self.seconds == 0
            && !self.minutes.is_multiple_of(10);
        self.hours < 24
            && self.minutes < 60
            && self.seconds < 60
            && u32::from(self.frames) < self.rate.count()
            && !skipped
    }

    /// One of the eight messages that spread a timecode over two frames.
    pub fn quarter_frame(self, piece: u8) -> [u8; 2] {
        let value = match piece & 7 {
            0 => self.frames & 0x0f,
            1 => self.frames >> 4,
            2 => self.seconds & 0x0f,
            3 => self.seconds >> 4,
            4 => self.minutes & 0x0f,
            5 => self.minutes >> 4,
            6 => self.hours & 0x0f,
            _ => self.hours >> 4 | self.rate.number() << 1,
        };
        [0xf1, (piece & 7) << 4 | value]
    }

    /// The message for a jump, or for the position while standing still.
    pub fn full_frame(self) -> [u8; 10] {
        let hours = self.rate.number() << 5 | self.hours;
        let (minutes, seconds, frames) = (self.minutes, self.seconds, self.frames);
        [
            0xf0, 0x7f, 0x7f, 0x01, 0x01, hours, minutes, seconds, frames, 0xf7,
        ]
    }
}

/// What an incoming message says about the time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tick {
    /// The timecode runs forwards and shows this position right now.
    Running(f64),
    /// It has jumped here and does not run (yet).
    Located(f64),
}

/// Puts the pieces of the timecode together again.
#[derive(Debug, Default)]
pub struct TimecodeReader {
    pieces: [u8; 8],
    /// Pieces received in the right order without a gap, up to 8.
    in_order: usize,
    next: u8,
    /// Frame number (in quarters) of the latest piece, once it is known.
    quarter: Option<(u32, FrameRate)>,
}

impl TimecodeReader {
    /// Reads one complete message. `None` for everything that is no timecode, and
    /// until the first eight pieces are there.
    pub fn read(&mut self, bytes: &[u8]) -> Option<Tick> {
        match *bytes {
            [0xf1, data] if data < 0x80 => self.quarter_frame(data).map(Tick::Running),
            [0xf0, 0x7f, _, 0x01, 0x01, h, minutes, seconds, frames, 0xf7] => {
                *self = Self::default();
                let timecode = Timecode {
                    hours: h & 0x1f,
                    minutes,
                    seconds,
                    frames,
                    rate: FrameRate::from_number(h >> 5),
                };
                timecode
                    .is_valid()
                    .then(|| Tick::Located(timecode.seconds()))
            }
            _ => None,
        }
    }

    fn quarter_frame(&mut self, data: u8) -> Option<f64> {
        let piece = data >> 4;
        if piece != self.next {
            // Something is missing, or it runs backwards. Starts over.
            self.in_order = 0;
            self.quarter = None;
        }
        self.next = (piece + 1) % 8;
        self.pieces[usize::from(piece)] = data & 0x0f;
        self.in_order = (self.in_order + 1).min(8);
        if let Some((quarter, _)) = &mut self.quarter {
            *quarter += 1;
        }
        if piece == 7 && self.in_order == 8 {
            let p = &self.pieces;
            let timecode = Timecode {
                hours: p[6] | (p[7] & 1) << 4,
                minutes: p[4] | p[5] << 4,
                seconds: p[2] | p[3] << 4,
                frames: p[0] | p[1] << 4,
                rate: FrameRate::from_number(p[7] >> 1),
            };
            // The number belongs to the moment of the first piece.
            self.quarter = timecode
                .is_valid()
                .then(|| (timecode.frame() * 4 + 7, timecode.rate));
        }
        let (quarter, rate) = self.quarter?;
        Some(f64::from(quarter) / 4.0 / rate.frames_per_second())
    }
}

/// Position and speed of an external clock, calmed down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// At this moment of our own clock ...
    pub at_s: f64,
    /// ... the timecode showed this position.
    pub position_s: f64,
    /// Speed compared to our own clock, close to 1.
    pub rate: f64,
}

impl Anchor {
    pub fn position(&self, now_s: f64) -> f64 {
        self.position_s + (now_s - self.at_s) * self.rate
    }
}

/// Follows a running timecode. Single messages arrive some milliseconds late or
/// early, so a line is drawn through many of them.
#[derive(Debug, Default)]
pub struct Follower {
    ticks: VecDeque<(f64, f64)>,
    anchor: Option<Anchor>,
}

impl Follower {
    /// Looks back this far.
    const WINDOW_S: f64 = 4.0;
    /// Further off than any delay on the way: the timecode has jumped.
    const JUMP_S: f64 = 0.08;
    /// Without messages for this long it has stopped.
    const SILENCE_S: f64 = 0.15;
    /// Tape machines and other sources outside of this are not followed.
    const MAX_DEVIATION: f64 = 0.02;

    /// A message has arrived.
    pub fn tick(&mut self, now_s: f64, position_s: f64) -> Anchor {
        if let Some(anchor) = self.anchor
            && (anchor.position(now_s) - position_s).abs() > Self::JUMP_S
        {
            self.stop();
        }
        self.ticks.push_back((now_s, position_s));
        while self
            .ticks
            .front()
            .is_some_and(|t| t.0 < now_s - Self::WINDOW_S)
        {
            self.ticks.pop_front();
        }
        let anchor = self.line(now_s);
        self.anchor = Some(anchor);
        anchor
    }

    /// Position and speed, `None` once the timecode has stopped.
    pub fn anchor(&mut self, now_s: f64) -> Option<Anchor> {
        let last = self.ticks.back()?.0;
        if now_s - last > Self::SILENCE_S {
            self.stop();
        }
        self.anchor
    }

    pub fn stop(&mut self) {
        self.ticks.clear();
        self.anchor = None;
    }

    fn line(&self, now_s: f64) -> Anchor {
        let count = self.ticks.len() as f64;
        // Relative to now, because large numbers cost precision.
        let sum = |f: &dyn Fn(f64, f64) -> f64| -> f64 {
            self.ticks.iter().map(|(t, p)| f(t - now_s, p - t)).sum()
        };
        // `lead`: how far the timecode is ahead of our own clock.
        let (time, lead) = (sum(&|t, _| t) / count, sum(&|_, l| l) / count);
        let spread = sum(&|t, _| (t - time).powi(2));
        let slope = sum(&|t, l| (t - time) * (l - lead)) / spread.max(1e-9);
        // The speed only shows after a while.
        let known = self.ticks.front().is_some_and(|t| now_s - t.0 > 1.0);
        let slope = if known {
            slope.clamp(-Self::MAX_DEVIATION, Self::MAX_DEVIATION)
        } else {
            0.0
        };
        Anchor {
            at_s: now_s,
            position_s: now_s + lead - time * slope,
            rate: 1.0 + slope,
        }
    }
}

/// Produces timecode for other devices.
#[derive(Debug, Default)]
pub struct TimecodeWriter {
    rate: FrameRate,
    /// Quarter frame that comes next while running.
    next: Option<u32>,
}

impl TimecodeWriter {
    pub fn new(rate: FrameRate) -> Self {
        Self { rate, next: None }
    }

    /// Position (in seconds) at which the next message is due.
    pub fn due_s(&self) -> Option<f64> {
        let quarters_per_second = self.rate.frames_per_second() * 4.0;
        self.next.map(|q| f64::from(q) / quarters_per_second)
    }

    /// Everything that is due up to this position. Call it often while running.
    pub fn run(&mut self, position_s: f64, mut send: impl FnMut(&[u8])) {
        let quarters = (position_s.max(0.0) * self.rate.frames_per_second() * 4.0 + 1e-6) as u32;
        let next = match self.next {
            // Later than a frame or back in time: that was a jump.
            Some(next) if next <= quarters + 1 && quarters < next + 4 => next,
            _ => {
                let at = Timecode::from_frame(quarters / 4, self.rate);
                send(&at.full_frame());
                // Every timecode starts on an even frame.
                quarters.div_ceil(8) * 8
            }
        };
        for quarter in next..=quarters {
            // All eight pieces tell the time of the first one.
            let timecode = Timecode::from_frame(quarter / 8 * 2, self.rate);
            send(&timecode.quarter_frame((quarter % 8) as u8));
        }
        self.next = Some(next.max(quarters + 1));
    }

    /// Stands still at this position.
    pub fn locate(&mut self, position_s: f64, mut send: impl FnMut(&[u8])) {
        self.next = None;
        let frame = (position_s.max(0.0) * self.rate.frames_per_second() + 1e-6) as u32;
        send(&Timecode::from_frame(frame, self.rate).full_frame());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_frames_match_for_a_whole_day() {
        for rate in FrameRate::ALL {
            let day = (86_400.0 * rate.frames_per_second()) as u32 - 100;
            let mut before = None;
            for frame in (0..day).step_by(7) {
                let timecode = Timecode::from_frame(frame, rate);
                assert!(timecode.is_valid(), "{timecode:?}");
                assert_eq!(timecode.frame(), frame, "{timecode:?}");
                assert_ne!(before.replace(timecode), Some(timecode));
            }
        }
        // Drop frame stays with the clock on the wall.
        let hour = Timecode {
            hours: 1,
            minutes: 0,
            seconds: 0,
            frames: 0,
            rate: FrameRate::Fps30Drop,
        };
        assert!((hour.seconds() - 3600.0).abs() < 0.01);
    }

    #[test]
    fn what_is_written_can_be_read() {
        for rate in FrameRate::ALL {
            let mut writer = TimecodeWriter::new(rate);
            let mut reader = TimecodeReader::default();
            let mut running = 0;
            for i in 0..3000 {
                // Starts in the middle and jumps once.
                let position = f64::from(i) * 0.002 + if i < 1500 { 3599.0 } else { 60.0 };
                writer.run(position, |bytes| match reader.read(bytes) {
                    Some(Tick::Running(read)) => {
                        assert!((read - position).abs() < 0.0021, "{read} {position}");
                        running += 1;
                    }
                    Some(Tick::Located(read)) => {
                        assert!((position - read).abs() < 0.045, "{read} {position}");
                    }
                    None => {}
                });
            }
            assert!(running > 500, "{running}");
        }
    }

    #[test]
    fn lost_and_broken_messages_do_no_harm() {
        let mut reader = TimecodeReader::default();
        let timecode = Timecode::from_frame(2500, FrameRate::Fps25);
        let mut read = |piece: u8| reader.read(&timecode.quarter_frame(piece));
        for piece in [0, 1, 2, 4, 5, 6, 7] {
            assert_eq!(read(piece), None);
        }
        for piece in 0..7 {
            assert_eq!(read(piece), None);
        }
        assert_eq!(read(7), Some(Tick::Running(100.07)));
        // Backwards is not followed.
        assert_eq!(read(6), None);
        for bytes in [
            &[0xf1][..],
            &[0xf1, 0x80],
            &[],
            &[0xf0, 0x7f, 0x7f, 1, 1, 0x3f, 99, 0, 0, 0xf7],
            &[0xf0, 0x7f, 0x7f, 1, 1, 0xf7],
        ] {
            assert_eq!(reader.read(bytes), None);
        }
    }

    /// Repeatable noise from -1 to 1.
    fn noise(i: u32) -> f64 {
        let x = f64::from(i.wrapping_mul(2_654_435_761) >> 8);
        x / f64::from(1 << 23) - 1.0
    }

    #[test]
    fn follower_calms_jitter_and_finds_the_speed() {
        let mut follower = Follower::default();
        let mut worst: f64 = 0.0;
        for i in 0..3000 {
            // 100 messages per second, 3 ms of jitter, 0.1 % too fast.
            let now = f64::from(i) * 0.01;
            let real = 50.0 + now * 1.001;
            let anchor = follower.tick(now + 0.003 * noise(i), real);
            if i > 500 {
                worst = worst.max((anchor.position(now) - real).abs());
                assert!((anchor.rate - 1.001).abs() < 5e-4, "{}", anchor.rate);
            }
        }
        assert!(worst < 0.001, "{worst}");
    }

    #[test]
    fn follower_notices_jump_and_stop() {
        let mut follower = Follower::default();
        for i in 0..100 {
            let now = f64::from(i) * 0.01;
            follower.tick(now, 10.0 + now);
        }
        let anchor = follower.tick(1.0, 90.0);
        assert_eq!(anchor.position(1.0), 90.0);
        assert!(follower.anchor(1.1).is_some());
        assert_eq!(follower.anchor(1.2), None);
    }
}
