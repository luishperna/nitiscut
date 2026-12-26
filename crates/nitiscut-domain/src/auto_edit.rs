//! Pure domain models for local automatic editing (Auto-Timelapse, TASK-22).

use crate::error::DomainError;
use crate::value_objects::{CropFrame, PlaybackSpeed, VolumeLevel};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Minimum allowed fixed target duration in seconds for automatic editing.
pub const MIN_AUTO_EDIT_TARGET_SECS: u32 = 5;
/// Maximum allowed fixed target duration in seconds (1 hour).
pub const MAX_AUTO_EDIT_TARGET_SECS: u32 = 3600;

/// Supported automatic editing modes (extensible for future local strategies).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AutoEditMode {
    /// Removes idle/low-change sections and speeds up active painting moments into a timelapse.
    #[default]
    Timelapse,
    /// Smooth continuous speed-up (speed drawing / speed painting) with longer bridged segments,
    /// gentler transitions, and fluid playback speeds instead of stop-motion jump cuts.
    SpeedDrawing,
}

impl AutoEditMode {
    /// Converts a UI selector index (`0 = Timelapse`, `1 = SpeedDrawing`) into an editing mode.
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::SpeedDrawing,
            _ => Self::Timelapse,
        }
    }

    /// Returns the UI selector index for this editing mode.
    #[must_use]
    pub const fn as_index(self) -> i32 {
        match self {
            Self::Timelapse => 0,
            Self::SpeedDrawing => 1,
        }
    }
}

/// Cutting aggressiveness for removing idle or low-change painting sections.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AutoEditSensitivity {
    /// Conservative cutting: keeps subtle movements and longer transitions.
    Low,
    /// Balanced default tuned for desktop creative/painting recordings.
    #[default]
    Balanced,
    /// Aggressive cutting: keeps only strong movement and clear visual progress.
    Aggressive,
}

impl AutoEditSensitivity {
    /// Converts a UI selector index (`0 = Low`, `1 = Balanced`, `2 = Aggressive`) into a sensitivity.
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Low,
            2 => Self::Aggressive,
            _ => Self::Balanced,
        }
    }

    /// Returns the UI selector index for this sensitivity.
    #[must_use]
    pub const fn as_index(self) -> i32 {
        match self {
            Self::Low => 0,
            Self::Balanced => 1,
            Self::Aggressive => 2,
        }
    }
}

/// Target final duration strategy for automatic editing.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AutoEditTargetDuration {
    /// Keep all active segments at the chosen playback speed without enforcing a fixed length.
    #[default]
    Auto,
    /// Distribute active segments chronologically (`Start -> Middle -> End`) to fit `seconds`.
    FixedSeconds(u32),
}

impl AutoEditTargetDuration {
    /// Validates the target duration bounds.
    pub fn validate(self) -> Result<(), DomainError> {
        if let Self::FixedSeconds(secs) = self {
            if !(MIN_AUTO_EDIT_TARGET_SECS..=MAX_AUTO_EDIT_TARGET_SECS).contains(&secs) {
                return Err(DomainError::InvalidMotionConfig(
                    "auto-edit target duration must be between 5 and 3600 seconds",
                ));
            }
        }
        Ok(())
    }

    /// Returns the target duration in milliseconds when fixed, or `None` for automatic duration.
    #[must_use]
    pub const fn as_ms(self) -> Option<u64> {
        match self {
            Self::Auto => None,
            Self::FixedSeconds(secs) => Some(secs as u64 * 1000),
        }
    }
}

/// User-selected configuration for a local automatic edit run.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoEditConfig {
    /// Automatic editing mode (currently `Timelapse`).
    pub mode: AutoEditMode,
    /// Desired playback speed for the resulting timelapse clips (`0.5x..=16.0x`).
    pub speed: PlaybackSpeed,
    /// Optional fixed target duration (`Auto` or `FixedSeconds(n)`).
    pub target_duration: AutoEditTargetDuration,
    /// Activity cutoff sensitivity (`Low`, `Balanced`, `Aggressive`).
    pub sensitivity: AutoEditSensitivity,
    /// Whether to mute original clip audio in the generated timelapse (recommended at high speeds).
    pub mute_original_audio: bool,
}

impl Default for AutoEditConfig {
    fn default() -> Self {
        let speed = PlaybackSpeed::new(16.0).unwrap_or_else(|_| PlaybackSpeed::normal());
        Self {
            mode: AutoEditMode::Timelapse,
            speed,
            target_duration: AutoEditTargetDuration::Auto,
            sensitivity: AutoEditSensitivity::Balanced,
            mute_original_audio: true,
        }
    }
}

impl AutoEditConfig {
    /// Validates all parameters of the auto-edit configuration.
    pub fn validate(&self) -> Result<(), DomainError> {
        self.target_duration.validate()?;
        Ok(())
    }
}

/// A single low-resolution motion/change sample extracted at a source timestamp.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionSample {
    /// Timestamp within the source media in milliseconds.
    pub timestamp_ms: u64,
    /// Immediate normalized pixel change `[0.0..=1.0]` relative to the previous sample.
    pub motion_score: f32,
    /// Cumulative normalized pixel change `[0.0..=1.0]` relative to a recent anchor frame.
    pub anchor_delta: f32,
}

impl MotionSample {
    /// Combined activity score blending immediate motion and visual progress against the anchor.
    #[must_use]
    pub fn combined_score(self) -> f32 {
        (self.motion_score * 0.65 + self.anchor_delta * 0.35).clamp(0.0, 1.0)
    }
}

/// Snapshot of an existing timeline clip passed into the offline auto-edit analyzer.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceClipWindow {
    /// Path to the `.mp4` source file.
    pub source_path: PathBuf,
    /// Inclusive trim start in the source media (ms).
    pub in_ms: u64,
    /// Exclusive trim end in the source media (ms).
    pub out_ms: u64,
    /// Total duration of the underlying source media (ms).
    pub source_duration_ms: u64,
    /// Original framing/crop preserved on all generated child segments.
    pub crop: CropFrame,
    /// Original clip volume preserved on all generated child segments.
    pub volume: VolumeLevel,
    /// Original clip mute flag.
    pub muted: bool,
}

impl SourceClipWindow {
    /// Raw duration of this window in milliseconds.
    #[must_use]
    pub const fn raw_duration_ms(&self) -> u64 {
        self.out_ms.saturating_sub(self.in_ms)
    }
}

/// A single active video segment selected by the automatic editor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoEditSegment {
    /// Index into the original [`SourceClipWindow`] list.
    pub source_clip_index: usize,
    /// Inclusive start timestamp in the source file (ms).
    pub in_ms: u64,
    /// Exclusive end timestamp in the source file (ms).
    pub out_ms: u64,
    /// Mean activity score of this segment (`0.0..=1.0`).
    pub activity_score: f32,
}

impl AutoEditSegment {
    /// Raw untimed duration of this segment in milliseconds.
    #[must_use]
    pub const fn raw_duration_ms(self) -> u64 {
        self.out_ms.saturating_sub(self.in_ms)
    }
}

/// Complete non-destructive edit plan ready to be applied atomically to a [`crate::Timeline`].
#[derive(Debug, Clone, PartialEq)]
pub struct AutoEditPlan {
    /// Automatic editing mode used to build this plan (`Timelapse` or `SpeedDrawing`).
    pub mode: AutoEditMode,
    /// Chronologically ordered active segments to place in the magnetic track.
    pub segments: Vec<AutoEditSegment>,
    /// Final speed applied to every generated segment (may adapt if active video < target duration).
    pub applied_speed: PlaybackSpeed,
    /// Whether generated segments should have their original audio muted.
    pub mute_audio: bool,
    /// Original effective timeline duration before auto-edit (ms).
    pub original_duration_ms: u64,
    /// Effective timeline duration after applying this plan (ms).
    pub resulting_duration_ms: u64,
}

/// Live progress telemetry emitted while the local auto-edit scanner runs.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoEditProgress {
    /// Normalized progress in `0.0..=1.0`.
    pub progress: f32,
    /// 1-based index of the clip currently being analyzed.
    pub current_clip: usize,
    /// Total number of clips being analyzed.
    pub total_clips: usize,
    /// Running count of active segments detected so far.
    pub active_segments_found: usize,
    /// Estimated remaining seconds (`None` while warming up).
    pub eta_seconds: Option<u64>,
    /// Human-readable status line for the loading card.
    pub stage_label: String,
}

/// Concise summary displayed once auto-editing succeeds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoEditSummary {
    /// Original timeline duration before auto-edit (ms).
    pub original_duration_ms: u64,
    /// New timeline duration after auto-edit (ms).
    pub resulting_duration_ms: u64,
    /// Number of active clips generated on the magnetic track.
    pub segment_count: usize,
    /// Final playback speed multiplier applied to the generated clips.
    pub applied_speed: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_auto_edit_config_is_timelapse_16x_muted() {
        let cfg = AutoEditConfig::default();
        assert_eq!(cfg.mode, AutoEditMode::Timelapse);
        assert!((cfg.speed.value() - 16.0).abs() < f32::EPSILON);
        assert_eq!(cfg.target_duration, AutoEditTargetDuration::Auto);
        assert_eq!(cfg.sensitivity, AutoEditSensitivity::Balanced);
        assert!(cfg.mute_original_audio);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn mode_index_roundtrips_for_timelapse_and_speed_drawing() {
        assert_eq!(AutoEditMode::from_index(0), AutoEditMode::Timelapse);
        assert_eq!(AutoEditMode::from_index(1), AutoEditMode::SpeedDrawing);
        assert_eq!(AutoEditMode::from_index(99), AutoEditMode::Timelapse);
        assert_eq!(AutoEditMode::Timelapse.as_index(), 0);
        assert_eq!(AutoEditMode::SpeedDrawing.as_index(), 1);
    }

    #[test]
    fn target_duration_rejects_out_of_bounds_values() {
        assert!(AutoEditTargetDuration::FixedSeconds(0).validate().is_err());
        assert!(AutoEditTargetDuration::FixedSeconds(4).validate().is_err());
        assert!(AutoEditTargetDuration::FixedSeconds(5).validate().is_ok());
        assert!(AutoEditTargetDuration::FixedSeconds(30).validate().is_ok());
        assert!(AutoEditTargetDuration::FixedSeconds(3601)
            .validate()
            .is_err());
    }
}
