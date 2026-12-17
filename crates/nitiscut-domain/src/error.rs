//! Domain error definitions for NitisCut.

use crate::timeline::{AudioClipId, ClipId, LayerId, OverlayId};

/// Typed errors representing violated domain invariants or port failures.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum DomainError {
    /// Playback speed fell outside the supported `0.5x`–`16.0x` range (RF05).
    #[error("invalid playback speed {0}x: expected range 0.5x..=16.0x")]
    InvalidSpeed(f32),

    /// Volume multiplier fell outside `0.0`–`2.0`.
    #[error("invalid volume level {0}: expected range 0.0..=2.0")]
    InvalidVolume(f32),

    /// Zoom scale fell outside `1.0`–`5.0` or pan fell outside `-1.0`..=`1.0`.
    #[error("invalid crop/zoom transform: {0}")]
    InvalidTransform(String),

    /// A clip's `out_ms` was less than or equal to `in_ms`.
    #[error("invalid clip range: in_ms={in_ms} must be strictly less than out_ms={out_ms}")]
    InvalidClipRange {
        /// Inclusive start trim point in milliseconds.
        in_ms: u64,
        /// Exclusive end trim point in milliseconds.
        out_ms: u64,
    },

    /// A duration was zero where a positive duration is required.
    #[error("invalid duration: must be greater than zero")]
    InvalidDuration,

    /// Capture resolution or frame rate is invalid or exceeds 4K/60fps bounds.
    #[error("invalid capture profile {width}x{height}@{fps}fps: {reason}")]
    InvalidCaptureProfile {
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
        /// Frame rate in frames per second.
        fps: u32,
        /// Human-readable reason for rejection.
        reason: &'static str,
    },

    /// Motion detection parameters are out of valid bounds.
    #[error("invalid motion config: {0}")]
    InvalidMotionConfig(&'static str),

    /// Requested split point lies outside the clip or at an exact boundary.
    #[error("split point {at_ms}ms is out of bounds for duration {duration_ms}ms")]
    SplitOutOfBounds {
        /// Requested split timestamp in milliseconds.
        at_ms: u64,
        /// Total valid duration in milliseconds.
        duration_ms: u64,
    },

    /// Referenced video clip does not exist in the magnetic track.
    #[error("video clip not found: {0:?}")]
    ClipNotFound(ClipId),

    /// Referenced overlay layer does not exist in the timeline.
    #[error("overlay layer not found: {0:?}")]
    LayerNotFound(LayerId),

    /// Referenced overlay item does not exist.
    #[error("overlay item not found: {0:?}")]
    OverlayNotFound(OverlayId),

    /// Referenced audio clip does not exist in the dedicated audio track.
    #[error("audio clip not found: {0:?}")]
    AudioClipNotFound(AudioClipId),

    /// Index for reordering clips or layers is out of bounds.
    #[error("index {index} out of bounds for length {len}")]
    IndexOutOfBounds {
        /// Requested index.
        index: usize,
        /// Current collection length.
        len: usize,
    },

    /// Export or operation attempted on an empty magnetic track.
    #[error("timeline has no video clips in the base magnetic track")]
    EmptyTimeline,

    /// Generic failure reported by an infrastructure adapter implementing a domain port.
    #[error("port operation failed: {0}")]
    PortFailure(String),
}
