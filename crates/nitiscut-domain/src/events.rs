//! Domain events emitted across bounded contexts.

use crate::media::MotionState;
use crate::timeline::{AudioClipId, ClipId, LayerId, OverlayId};
use crate::value_objects::TimecodeMs;
use std::path::PathBuf;

/// High-level events representing meaningful state transitions in NitisCut.
#[derive(Debug, Clone, PartialEq)]
pub enum DomainEvent {
    /// Motion intensity crossed above the configured threshold.
    MotionDetected {
        /// Timestamp of the triggering frame.
        at: TimecodeMs,
        /// Normalized motion score (`0.0..=1.0`).
        score: f32,
    },
    /// Motion fell below threshold and entered post-roll or standby.
    MotionStopped {
        /// Timestamp when motion ceased.
        at: TimecodeMs,
    },
    /// Motion state machine transitioned.
    MotionStateChanged {
        /// Previous state.
        from: MotionState,
        /// New state.
        to: MotionState,
    },
    /// Hardware-accelerated recording started writing to disk.
    RecordingStarted {
        /// Destination `.mp4` path.
        output_path: PathBuf,
        /// Whether microphone audio capture is enabled (RF09).
        audio_enabled: bool,
    },
    /// Recording paused (motion standby) or stopped.
    RecordingPaused {
        /// Elapsed recorded duration so far.
        recorded_duration: TimecodeMs,
    },
    /// A clip on the magnetic base track was split at the playhead (RF01, RF05).
    ClipSplit {
        /// Original clip replaced by the split.
        original_id: ClipId,
        /// New left clip ID.
        left_id: ClipId,
        /// New right clip ID.
        right_id: ClipId,
    },
    /// One or more clips were deleted and gaps closed magnetically (RF01, RF04).
    ClipsDeleted {
        /// IDs of deleted clips.
        deleted_ids: Vec<ClipId>,
    },
    /// An overlay was inserted above the base layer (RF06, RF07).
    OverlayAdded {
        /// Target overlay layer ID.
        layer_id: LayerId,
        /// Created overlay item ID.
        overlay_id: OverlayId,
    },
    /// A synchronized voiceover recording was attached to the audio track (RF08, RF10).
    VoiceoverAttached {
        /// Created audio clip ID.
        audio_clip_id: AudioClipId,
        /// Timeline start position where narration began.
        start_ms: u64,
        /// Recorded narration duration in ms.
        duration_ms: u64,
    },
    /// Export progress notification (`0.0..=1.0`).
    ExportProgress {
        /// Normalized completion fraction (`0.0..=1.0`).
        fraction: f32,
    },
    /// Export finished successfully (UI semantic token: `Theme.highlight`).
    ExportCompleted {
        /// Final exported `.mp4` path.
        output_path: PathBuf,
        /// Whether lossless `-c copy` fast path was used.
        used_stream_copy: bool,
    },
}
