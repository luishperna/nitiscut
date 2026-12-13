//! Pre-roll circular buffer storing zero-copy [`VideoFrame`] handles (`Arc<[u8]>`).

use nitiscut_domain::VideoFrame;
use std::collections::VecDeque;

/// Bounded time-windowed ring buffer retaining recent frames prior to a motion trigger.
#[derive(Debug, Default)]
pub struct PreRollBuffer {
    max_window_ms: u64,
    frames: VecDeque<VideoFrame>,
}

impl PreRollBuffer {
    /// Creates a new pre-roll ring buffer covering `max_window_ms`.
    #[must_use]
    pub const fn new(max_window_ms: u64) -> Self {
        Self {
            max_window_ms,
            frames: VecDeque::new(),
        }
    }

    /// Pushes a frame (cheap `Arc` clone) and evicts frames older than `max_window_ms`.
    pub fn push(&mut self, frame: VideoFrame) {
        if self.max_window_ms == 0 {
            return;
        }
        let newest_ms = frame.timestamp.as_u64();
        self.frames.push_back(frame);
        while let Some(oldest) = self.frames.front() {
            if newest_ms.saturating_sub(oldest.timestamp.as_u64()) > self.max_window_ms {
                self.frames.pop_front();
            } else {
                break;
            }
        }
    }

    /// Drains all buffered pre-roll frames in chronological order when recording triggers.
    pub fn drain(&mut self) -> Vec<VideoFrame> {
        self.frames.drain(..).collect()
    }

    /// Clears all buffered frames.
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// Number of frames currently buffered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` when no frames are buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}
