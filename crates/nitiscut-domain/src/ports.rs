//! Hexagonal Architecture Ports (Traits) defining boundaries between the pure domain
//! and infrastructure adapters (`nitiscut-capture`, `nitiscut-motion`, `nitiscut-media-io`).
//!
//! Designed for future extensibility without changing the core domain:
//! - Screen Capture PiP (`VideoSource`)
//! - AI Highlight Extraction (`FrameAnalyzer`)
//! - Gesture Recognition via ONNX Runtime (`FrameAnalyzer`)

use crate::audio_url::{AudioUrlProgress, DownloadedAudio, ParsedAudioUrl};
use crate::auto_edit::MotionSample;
use crate::error::DomainError;
use crate::media::{AudioChunk, MotionState, VideoFrame};
use crate::timeline::Timeline;
use crate::value_objects::{CaptureProfile, ExportPreset};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Port for video input devices (cameras via `nokhwa`, future screen capture PiP).
pub trait VideoSource: Send {
    /// Lists capture profiles supported by the active device (up to 4K/60fps).
    fn list_profiles(&self) -> Result<Vec<CaptureProfile>, DomainError>;

    /// Starts streaming video frames using the requested profile.
    fn start(&mut self, profile: CaptureProfile) -> Result<(), DomainError>;

    /// Stops video streaming and releases hardware resources.
    fn stop(&mut self) -> Result<(), DomainError>;

    /// Returns `true` if the video source is currently streaming.
    fn is_running(&self) -> bool;
}

/// Port for microphone audio capture with live mute/enable toggle (RF09).
pub trait AudioSource: Send {
    /// Enables or disables microphone capture before or during recording (RF09).
    fn set_enabled(&mut self, enabled: bool) -> Result<(), DomainError>;

    /// Returns whether microphone capture is currently active.
    fn is_enabled(&self) -> bool;

    /// Starts the audio capture stream.
    fn start(&mut self) -> Result<(), DomainError>;

    /// Stops the audio capture stream.
    fn stop(&mut self) -> Result<(), DomainError>;
}

/// Output of a [`FrameAnalyzer`] pass on a single [`VideoFrame`].
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisOutcome {
    /// Current state of the motion/recording state machine.
    pub state: MotionState,
    /// Normalized activity/motion score in `0.0..=1.0`.
    pub motion_score: f32,
    /// Optional highlight score (`0.0..=1.0`) for future AI Highlight Extraction.
    pub highlight_score: Option<f32>,
    /// Whether this frame triggered a transition into active recording (flush pre-roll).
    pub should_flush_pre_roll: bool,
}

/// Port for frame analysis engines (`nitiscut-motion`, future AI highlights and ONNX gestures).
pub trait FrameAnalyzer: Send {
    /// Evaluates a single video frame and returns the resulting state and scores.
    fn analyze(&mut self, frame: &VideoFrame) -> Result<AnalysisOutcome, DomainError>;

    /// Resets internal analyzer state (e.g., previous frame buffer and timers).
    fn reset(&mut self);
}

/// Port for recording live video/audio streams directly to standard `.mp4` files.
pub trait MediaRecorder: Send {
    /// Starts a new recording session writing to `output_path`.
    fn start_recording(
        &mut self,
        output_path: &Path,
        profile: CaptureProfile,
        with_audio: bool,
    ) -> Result<(), DomainError>;

    /// Pushes a captured video frame to the encoder pipeline.
    fn push_video_frame(&mut self, frame: &VideoFrame) -> Result<(), DomainError>;

    /// Pushes a captured PCM audio chunk to the encoder pipeline.
    fn push_audio_chunk(&mut self, chunk: &AudioChunk) -> Result<(), DomainError>;

    /// Finalizes the `.mp4` container cleanly (valid `moov` atom) and returns the output path.
    fn finish(&mut self) -> Result<PathBuf, DomainError>;
}

/// Summary returned upon completing a timeline export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// Final `.mp4` file written to disk.
    pub output_path: PathBuf,
    /// Whether lossless `-c copy` was used instead of `filter_complex`.
    pub used_stream_copy: bool,
    /// Total exported duration in milliseconds.
    pub duration_ms: u64,
}

/// Port for exporting a [`Timeline`] to a platform-ready `.mp4` using an [`ExportPreset`].
pub trait MediaExporter: Send {
    /// Executes the export pipeline for `timeline` and writes the output to `output_path`.
    fn export(
        &self,
        timeline: &Timeline,
        preset: &ExportPreset,
        output_path: &Path,
    ) -> Result<ExportReport, DomainError>;
}

/// Metadata returned when a live voiceover session finishes (RF10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedVoiceover {
    /// Path to the recorded audio file.
    pub output_path: PathBuf,
    /// Recorded duration in milliseconds.
    pub duration_ms: u64,
}

/// Port for synchronized live narration recording in Edit mode (RF10).
pub trait VoiceoverRecorder: Send {
    /// Starts capturing microphone audio to `output_path`.
    fn start(&mut self, output_path: &Path) -> Result<(), DomainError>;

    /// Stops capturing and returns the finalized audio metadata.
    fn stop(&mut self) -> Result<RecordedVoiceover, DomainError>;

    /// Returns `true` if voiceover capture is currently active.
    fn is_recording(&self) -> bool;
}

/// Port for fast local offline scanning of video files into [`MotionSample`] series (TASK-22).
pub trait MediaMotionScanner: Send + Sync {
    /// Scans `[in_ms, out_ms)` of `source_path` at `sample_fps` and returns motion/change samples.
    ///
    /// Implementations must check `cancel` periodically and invoke `on_scanned_ms` with
    /// processed milliseconds within the clip window to drive live progress/ETA telemetry.
    fn scan_clip_motion(
        &self,
        source_path: &Path,
        in_ms: u64,
        out_ms: u64,
        sample_fps: u32,
        cancel: &AtomicBool,
        on_scanned_ms: &mut dyn FnMut(u64),
    ) -> Result<Vec<MotionSample>, DomainError>;
}

/// Port for downloading and converting external audio URLs locally into a project folder (TASK-23).
pub trait RemoteAudioDownloader: Send + Sync {
    /// Downloads audio referenced by `parsed` into `destination_dir`, reporting live progress
    /// and aborting promptly if `cancel` is set.
    fn download_audio(
        &self,
        parsed: &ParsedAudioUrl,
        destination_dir: &Path,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(AudioUrlProgress),
    ) -> Result<DownloadedAudio, DomainError>;
}
