use rtrb::{Consumer, Producer, RingBuffer};

use crate::frame::{LaserPoint, MAX_FRAME_POINTS};
use crate::safety::SafeFrame;

const BUFFERS: usize = 4;

/// Hands checked frames from an output thread to the user interface. A fixed set
/// of buffers circulates, so the output thread never allocates or waits; frames
/// are skipped when the interface does not keep up.
pub(crate) fn channel() -> (PreviewWriter, PreviewReader) {
    // One spare place, so returning a buffer always succeeds.
    let (filled, incoming) = RingBuffer::new(BUFFERS + 1);
    let (mut returned, empty) = RingBuffer::new(BUFFERS + 1);
    for _ in 0..BUFFERS {
        returned
            .push(Vec::with_capacity(MAX_FRAME_POINTS))
            .expect("ring holds all buffers");
    }
    (
        PreviewWriter { filled, empty },
        PreviewReader {
            incoming,
            returned,
            current: None,
        },
    )
}

pub(crate) struct PreviewWriter {
    filled: Producer<Vec<LaserPoint>>,
    empty: Consumer<Vec<LaserPoint>>,
}

impl PreviewWriter {
    pub fn publish(&mut self, frame: &SafeFrame<'_>) {
        if let Ok(mut buffer) = self.empty.pop() {
            buffer.clear();
            buffer.extend_from_slice(frame.points());
            let _ = self.filled.push(buffer);
        }
    }
}

pub(crate) struct PreviewReader {
    incoming: Consumer<Vec<LaserPoint>>,
    returned: Producer<Vec<LaserPoint>>,
    current: Option<Vec<LaserPoint>>,
}

impl PreviewReader {
    pub fn latest(&mut self) -> &[LaserPoint] {
        while let Ok(newer) = self.incoming.pop() {
            if let Some(old) = self.current.replace(newer) {
                let _ = self.returned.push(old);
            }
        }
        self.current.as_deref().unwrap_or_default()
    }
}
