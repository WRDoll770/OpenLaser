use core_model::{Color, Point};

/// Hard upper limit of points per frame; all buffers are allocated once for it.
pub(crate) const MAX_FRAME_POINTS: usize = 8192;

/// One galvo position. `color` is shown while moving to `pos` and resting there.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LaserPoint {
    pub pos: Point,
    pub color: Color,
}

/// Enough for the longest colour delay at the highest point rate.
const DELAY_LEN: usize = 64;

/// Holds values back by a number of points, across frame boundaries.
pub(crate) struct DelayLine<T> {
    recent: [T; DELAY_LEN],
    next: usize,
}

impl<T: Copy> DelayLine<T> {
    pub fn new(value: T) -> Self {
        Self {
            recent: [value; DELAY_LEN],
            next: 0,
        }
    }

    /// Takes in the newest value and returns the one from `delay` points ago.
    pub fn push(&mut self, value: T, delay: usize) -> T {
        self.recent[self.next] = value;
        let delayed = (self.next + DELAY_LEN - delay.min(DELAY_LEN - 1)) % DELAY_LEN;
        self.next = (self.next + 1) % DELAY_LEN;
        self.recent[delayed]
    }
}
