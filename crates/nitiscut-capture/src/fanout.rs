//! Zero-copy bounded fan-out (`Arc<[u8]>`) distributing up to 4K/60fps frames
//! across Preview, Motion Analysis, and Hardware Recording consumers.

use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use nitiscut_domain::VideoFrame;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Default bounded capacity for UI preview (drop-oldest policy; never blocks capture).
pub const DEFAULT_PREVIEW_CAPACITY: usize = 2;
/// Default bounded capacity for motion analysis consumer.
pub const DEFAULT_MOTION_CAPACITY: usize = 4;
/// Default bounded capacity for recorder consumer (kept modest so 4K RGB24 frames stay under ~400 MB).
pub const DEFAULT_RECORDER_CAPACITY: usize = 16;

/// Atomic counters tracking fan-out throughput and backpressure drops.
#[derive(Debug, Default)]
pub struct FanOutMetrics {
    /// Total frames published into the fan-out.
    pub frames_published: AtomicU64,
    /// Frames dropped from the preview channel due to slow UI rendering.
    pub preview_dropped: AtomicU64,
    /// Frames dropped from the motion channel due to temporary CPU saturation.
    pub motion_dropped: AtomicU64,
    /// Frames dropped from the recorder channel (indicates disk/encoder pressure).
    pub recorder_dropped: AtomicU64,
}

/// Snapshot of fan-out metrics for telemetry and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanOutSnapshot {
    /// Total published frames.
    pub frames_published: u64,
    /// Preview drops.
    pub preview_dropped: u64,
    /// Motion drops.
    pub motion_dropped: u64,
    /// Recorder drops.
    pub recorder_dropped: u64,
}

impl FanOutMetrics {
    /// Captures a consistent snapshot of all counters.
    #[must_use]
    pub fn snapshot(&self) -> FanOutSnapshot {
        FanOutSnapshot {
            frames_published: self.frames_published.load(Ordering::Relaxed),
            preview_dropped: self.preview_dropped.load(Ordering::Relaxed),
            motion_dropped: self.motion_dropped.load(Ordering::Relaxed),
            recorder_dropped: self.recorder_dropped.load(Ordering::Relaxed),
        }
    }
}

/// Consumer receivers created alongside a [`FrameFanOut`] publisher.
#[derive(Debug)]
pub struct FanOutReceivers {
    /// Receiver for live GPU preview (`nitiscut-ui`).
    pub preview: Receiver<VideoFrame>,
    /// Receiver for parallel motion analysis (`nitiscut-motion`).
    pub motion: Receiver<VideoFrame>,
    /// Receiver for disk recording (`nitiscut-media-io`).
    pub recorder: Receiver<VideoFrame>,
}

/// Non-blocking multi-consumer video frame fan-out with explicit backpressure policies.
#[derive(Debug, Clone)]
pub struct FrameFanOut {
    preview_tx: Sender<VideoFrame>,
    preview_rx_dropper: Receiver<VideoFrame>,
    motion_tx: Sender<VideoFrame>,
    recorder_tx: Sender<VideoFrame>,
    metrics: Arc<FanOutMetrics>,
}

impl FrameFanOut {
    /// Creates a new fan-out with default 4K/60fps-calibrated channel capacities.
    #[must_use]
    pub fn with_default_capacities() -> (Self, FanOutReceivers) {
        Self::new(
            DEFAULT_PREVIEW_CAPACITY,
            DEFAULT_MOTION_CAPACITY,
            DEFAULT_RECORDER_CAPACITY,
        )
    }

    /// Creates a new fan-out with custom channel capacities.
    #[must_use]
    pub fn new(
        preview_cap: usize,
        motion_cap: usize,
        recorder_cap: usize,
    ) -> (Self, FanOutReceivers) {
        let (preview_tx, preview_rx) = bounded(preview_cap.max(1));
        let (motion_tx, motion_rx) = bounded(motion_cap.max(1));
        let (recorder_tx, recorder_rx) = bounded(recorder_cap.max(1));

        let publisher = Self {
            preview_tx,
            preview_rx_dropper: preview_rx.clone(),
            motion_tx,
            recorder_tx,
            metrics: Arc::new(FanOutMetrics::default()),
        };

        let receivers = FanOutReceivers {
            preview: preview_rx,
            motion: motion_rx,
            recorder: recorder_rx,
        };

        (publisher, receivers)
    }

    /// Publishes a frame to all 3 consumers without ever blocking the capture thread.
    ///
    /// - **Preview:** drops the oldest unread frame so the UI always displays the latest image.
    /// - **Motion:** drops the new frame if saturated.
    /// - **Recorder:** records backpressure warning if the 2s buffer overflows.
    pub fn publish(&self, frame: VideoFrame) {
        self.metrics
            .frames_published
            .fetch_add(1, Ordering::Relaxed);

        // 1. Preview (drop-oldest policy)
        if let Err(TrySendError::Full(latest)) = self.preview_tx.try_send(frame.clone()) {
            let _ = self.preview_rx_dropper.try_recv();
            self.metrics.preview_dropped.fetch_add(1, Ordering::Relaxed);
            let _ = self.preview_tx.try_send(latest);
        }

        // 2. Motion analysis (non-blocking drop-on-full)
        if let Err(TrySendError::Full(_)) = self.motion_tx.try_send(frame.clone()) {
            self.metrics.motion_dropped.fetch_add(1, Ordering::Relaxed);
        }

        // 3. Hardware recorder (high-capacity buffer; log periodically if encoder/disk cannot keep up)
        if let Err(TrySendError::Full(_)) = self.recorder_tx.try_send(frame) {
            let drops = self
                .metrics
                .recorder_dropped
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            if drops == 1 || drops.is_multiple_of(60) {
                tracing::warn!(drops, "recorder channel full; dropping video frame");
            }
        }
    }

    /// Returns shared metrics handle for monitoring backpressure.
    #[must_use]
    pub fn metrics(&self) -> Arc<FanOutMetrics> {
        Arc::clone(&self.metrics)
    }
}
