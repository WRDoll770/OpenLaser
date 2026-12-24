use core_model::{Color, Point};

/// Hard upper limit of points per frame; all buffers are allocated once for it.
pub(crate) const MAX_FRAME_POINTS: usize = 8192;

/// One galvo position. `color` is shown while moving to `pos` and resting there.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LaserPoint {
    pub pos: Point,
    pub color: Color,
}
