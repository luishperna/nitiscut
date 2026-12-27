//! Pure Domain-Driven Design (DDD) core for NitisCut.
//!
//! This crate has zero dependencies on UI frameworks (`slint`), capture hardware
//! (`nokhwa`, `cpal`), async runtimes (`tokio`), image processing (`image`), or FFmpeg.

pub mod audio_url;
pub mod auto_edit;
pub mod error;
pub mod events;
pub mod media;
pub mod ports;
pub mod project;
pub mod timeline;
pub mod updater;
pub mod value_objects;

pub use audio_url::{
    extract_direct_audio_extension, parse_audio_url, sanitize_audio_filename, AudioUrlProgress,
    AudioUrlSource, DownloadedAudio, ParsedAudioUrl,
};
pub use auto_edit::{
    AutoEditConfig, AutoEditMode, AutoEditPlan, AutoEditProgress, AutoEditSegment,
    AutoEditSensitivity, AutoEditSummary, AutoEditTargetDuration, MotionSample, SourceClipWindow,
    MAX_AUTO_EDIT_TARGET_SECS, MIN_AUTO_EDIT_TARGET_SECS,
};
pub use error::DomainError;
pub use events::DomainEvent;
pub use media::{AudioChunk, MotionState, PixelFormat, VideoFrame};
pub use ports::{
    AnalysisOutcome, AudioSource, ExportReport, FrameAnalyzer, MediaExporter, MediaMotionScanner,
    MediaRecorder, RecordedVoiceover, RemoteAudioDownloader, VideoSource, VoiceoverRecorder,
};
pub use project::{sanitize_folder_name, ProjectSummary, ProjectWorkspace};
pub use timeline::{
    snap_position_ms, snap_range_ms, AudioClip, AudioClipId, AudioTrack, ClipId, ClipPlacement,
    LayerId, MagneticTrack, OverlayContent, OverlayId, OverlayItem, OverlayLayer, OverlayPosition,
    Timeline, VideoClip,
};
pub use updater::{
    evaluate_manifest, is_newer_version, normalize_sha256_hex, parse_semver,
    validate_release_download_url, AppUpdater, DownloadProgress, ReleaseManifest,
    UpdateCheckResult, UpdateInfo, OFFICIAL_GITHUB_REPO,
};
pub use value_objects::{
    AspectRatio, CaptureProfile, CropFrame, ExportPreset, ExportResolution, MotionConfig,
    PlaybackSpeed, TimecodeMs, VideoCodec, VolumeLevel, MAX_CAPTURE_FPS, MAX_CAPTURE_HEIGHT,
    MAX_CAPTURE_WIDTH, MAX_PLAYBACK_SPEED, MIN_PLAYBACK_SPEED,
};
