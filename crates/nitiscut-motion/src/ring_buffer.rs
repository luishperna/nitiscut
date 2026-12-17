//! Pre-roll circular buffer storing zero-copy [`VideoFrame`] handles (`Arc<[u8]>`).

use nitiscut_domain::VideoFrame;
use std::collections::VecDeque;

/// Maximum RAM budget for buffered pre-roll frames (~384 MB) so 4K60 never exhausts system memory.
pub const MAX_PREROLL_BYTES: usize = 384 * 1024 * 1024;

/// Bounded time-windowed ring buffer retaining recent frames prior to a motion trigger.
#[derive(Debug, Default)]
pub struct PreRollBuffer {
    max_window_ms: u64,
    total_bytes: usize,
    frames: VecDeque<VideoFrame>,
}

impl PreRollBuffer {
    /// Creates a new pre-roll ring buffer covering `max_window_ms`.
    #[must_use]
    pub const fn new(max_window_ms: u64) -> Self {
        Self {
            max_window_ms,
            total_bytes: 0,
            frames: VecDeque::new(),
        }
    }

    /// Pushes a frame (cheap `Arc` clone) and evicts frames older than `max_window_ms`
    /// or exceeding the [`MAX_PREROLL_BYTES`] RAM cap.
    pub fn push(&mut self, frame: VideoFrame) {
        if self.max_window_ms == 0 {
            return;
        }
        let newest_ms = frame.timestamp.as_u64();
        self.total_bytes = self.total_bytes.saturating_add(frame.data.len());
        self.frames.push_back(frame);
        while let Some(oldest) = self.frames.front() {
            let expired = newest_ms.saturating_sub(oldest.timestamp.as_u64()) > self.max_window_ms;
            let over_budget = self.frames.len() > 1 && self.total_bytes > MAX_PREROLL_BYTES;
            if expired || over_budget {
                if let Some(evicted) = self.frames.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.data.len());
                }
            } else {
                break;
            }
        }
    }

    /// Drains all buffered pre-roll frames in chronological order when recording triggers.
    pub fn drain(&mut self) -> Vec<VideoFrame> {
        self.total_bytes = 0;
        self.frames.drain(..).collect()
    }

    /// Clears all buffered frames.
    pub fn clear(&mut self) {
        self.total_bytes = 0;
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
