//! Immutable Value Objects for NitisCut domain modeling.

use crate::error::DomainError;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Minimum allowed clip playback speed (`0.5x`, RF05).
pub const MIN_PLAYBACK_SPEED: f32 = 0.5;
/// Maximum allowed clip playback speed (`16.0x`, RF05).
pub const MAX_PLAYBACK_SPEED: f32 = 16.0;
/// Maximum supported capture width (4K UHD).
pub const MAX_CAPTURE_WIDTH: u32 = 3840;
/// Maximum supported capture height (4K UHD).
pub const MAX_CAPTURE_HEIGHT: u32 = 2160;
/// Maximum supported capture frame rate (60fps).
pub const MAX_CAPTURE_FPS: u32 = 60;

/// Non-negative timestamp or duration in milliseconds.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct TimecodeMs(pub u64);

impl TimecodeMs {
    /// Zero timecode (`00:00:00:00`).
    pub const ZERO: Self = Self(0);

    /// Creates a new `TimecodeMs`.
    #[must_use]
    pub const fn new(ms: u64) -> Self {
        Self(ms)
    }

    /// Returns the raw milliseconds value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Saturating addition of two timecodes.
    #[must_use]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Checked subtraction returning `None` if `rhs > self`.
    #[must_use]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(diff) => Some(Self(diff)),
            None => None,
        }
    }

    /// Formats the timecode as `HH:MM:SS:FF` for a given frame rate (e.g., 30 or 60fps).
    #[must_use]
    pub fn format_smpte(self, fps: u32) -> String {
        let safe_fps = fps.max(1) as u64;
        let total_secs = self.0 / 1000;
        let rem_ms = self.0 % 1000;
        let frames = (rem_ms * safe_fps) / 1000;
        let hours = total_secs / 3600;
        let minutes = (total_secs % 3600) / 60;
        let seconds = total_secs % 60;
        format!("{hours:02}:{minutes:02}:{seconds:02}:{frames:02}")
    }
}

impl fmt::Display for TimecodeMs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.format_smpte(30))
    }
}

/// Validated playback speed multiplier in the range `0.5x..=16.0x` (RF05).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSpeed(f32);

impl PlaybackSpeed {
    /// Normal `1.0x` playback speed.
    #[must_use]
    pub const fn normal() -> Self {
        Self(1.0)
    }

    /// Creates a validated playback speed.
    pub fn new(speed: f32) -> Result<Self, DomainError> {
        if !speed.is_finite() || !(MIN_PLAYBACK_SPEED..=MAX_PLAYBACK_SPEED).contains(&speed) {
            return Err(DomainError::InvalidSpeed(speed));
        }
        Ok(Self(speed))
    }

    /// Returns the underlying multiplier.
    #[must_use]
    pub const fn value(self) -> f32 {
        self.0
    }

    /// Returns `true` when speed is effectively `1.0x`.
    #[must_use]
    pub fn is_normal(self) -> bool {
        (self.0 - 1.0).abs() < f32::EPSILON
    }

    /// Computes effective timeline duration in milliseconds for a raw source duration.
    #[must_use]
    pub fn effective_duration_ms(self, raw_duration_ms: u64) -> u64 {
        let effective = (raw_duration_ms as f64 / f64::from(self.0)).round();
        (effective as u64).max(1)
    }
}

impl Default for PlaybackSpeed {
    fn default() -> Self {
        Self::normal()
    }
}

/// Validated audio volume multiplier (`0.0` = silence, `1.0` = unity, `2.0` = +6dB boost).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VolumeLevel(f32);

impl VolumeLevel {
    /// Unity gain (`1.0`).
    #[must_use]
    pub const fn normal() -> Self {
        Self(1.0)
    }

    /// Creates a validated volume level in `0.0..=2.0`.
    pub fn new(level: f32) -> Result<Self, DomainError> {
        if !level.is_finite() || !(0.0..=2.0).contains(&level) {
            return Err(DomainError::InvalidVolume(level));
        }
        Ok(Self(level))
    }

    /// Returns the underlying gain factor.
    #[must_use]
    pub const fn value(self) -> f32 {
        self.0
    }

    /// Returns `true` when volume is unity (`1.0`).
    #[must_use]
    pub fn is_normal(self) -> bool {
        (self.0 - 1.0).abs() < f32::EPSILON
    }
}

impl Default for VolumeLevel {
    fn default() -> Self {
        Self::normal()
    }
}

/// Target framing aspect ratio for editing and platform export (RF05).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AspectRatio {
    /// Widescreen 16:9 (YouTube 4K / 1080p).
    #[default]
    Landscape16x9,
    /// Vertical 9:16 (Instagram Reels, TikTok, Kwai).
    Vertical9x16,
}

/// Minimum allowed clip zoom scale (`0.05` = 5% of canvas).
pub const MIN_CLIP_ZOOM: f32 = 0.05;
/// Maximum allowed clip zoom scale (`5.0` = 500% of canvas).
pub const MAX_CLIP_ZOOM: f32 = 5.0;

/// Per-clip zoom, framing, and rotation parameters (RF03, RF04, RF05).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropFrame {
    /// Scale factor (`0.05` = 5% shrink, `1.0` = original framing, up to `5.0` = 500% zoom).
    zoom: f32,
    /// Horizontal pan offset normalized in `-1.0..=1.0` (`0.0` = centered).
    pan_x: f32,
    /// Vertical pan offset normalized in `-1.0..=1.0` (`0.0` = centered).
    pan_y: f32,
    /// Framing aspect ratio.
    aspect_ratio: AspectRatio,
    /// Clockwise rotation angle in degrees (`-180.0..=180.0`, `0.0` = upright).
    #[serde(default)]
    rotation_deg: f32,
}

impl CropFrame {
    /// Default uncropped 16:9 framing (`zoom = 1.0`, centered, `0°` rotation).
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            aspect_ratio: AspectRatio::Landscape16x9,
            rotation_deg: 0.0,
        }
    }

    /// Creates a validated `CropFrame` with `0°` rotation.
    pub fn new(
        zoom: f32,
        pan_x: f32,
        pan_y: f32,
        aspect_ratio: AspectRatio,
    ) -> Result<Self, DomainError> {
        if !zoom.is_finite() || !(MIN_CLIP_ZOOM..=MAX_CLIP_ZOOM).contains(&zoom) {
            return Err(DomainError::InvalidTransform(format!(
                "zoom {zoom} must be in {MIN_CLIP_ZOOM}..={MAX_CLIP_ZOOM}"
            )));
        }
        if !pan_x.is_finite() || !(-1.0..=1.0).contains(&pan_x) {
            return Err(DomainError::InvalidTransform(format!(
                "pan_x {pan_x} must be in -1.0..=1.0"
            )));
        }
        if !pan_y.is_finite() || !(-1.0..=1.0).contains(&pan_y) {
            return Err(DomainError::InvalidTransform(format!(
                "pan_y {pan_y} must be in -1.0..=1.0"
            )));
        }
        Ok(Self {
            zoom,
            pan_x,
            pan_y,
            aspect_ratio,
            rotation_deg: 0.0,
        })
    }

    /// Returns a copy of this `CropFrame` with a validated rotation angle in degrees (`-180.0..=180.0`).
    pub fn with_rotation(mut self, rotation_deg: f32) -> Result<Self, DomainError> {
        if !rotation_deg.is_finite() {
            return Err(DomainError::InvalidTransform(format!(
                "rotation_deg {rotation_deg} must be finite"
            )));
        }
        let mut normalized = ((rotation_deg + 180.0).rem_euclid(360.0)) - 180.0;
        if (normalized + 180.0).abs() < 0.0001 && rotation_deg > 0.0 {
            normalized = 180.0;
        }
        self.rotation_deg = normalized;
        Ok(self)
    }

    /// Returns the zoom scale factor.
    #[must_use]
    pub const fn zoom(self) -> f32 {
        self.zoom
    }

    /// Returns the normalized horizontal pan offset.
    #[must_use]
    pub const fn pan_x(self) -> f32 {
        self.pan_x
    }

    /// Returns the normalized vertical pan offset.
    #[must_use]
    pub const fn pan_y(self) -> f32 {
        self.pan_y
    }

    /// Returns the framing aspect ratio.
    #[must_use]
    pub const fn aspect_ratio(self) -> AspectRatio {
        self.aspect_ratio
    }

    /// Returns the clockwise rotation angle in degrees (`-180.0..=180.0`).
    #[must_use]
    pub const fn rotation_deg(self) -> f32 {
        self.rotation_deg
    }

    /// Returns `true` when framing has no zoom/pan/rotation transformations applied.
    #[must_use]
    pub fn is_identity_for(self, target_aspect: AspectRatio) -> bool {
        (self.zoom - 1.0).abs() < f32::EPSILON
            && self.pan_x.abs() < f32::EPSILON
            && self.pan_y.abs() < f32::EPSILON
            && self.rotation_deg.abs() < f32::EPSILON
            && self.aspect_ratio == target_aspect
    }
}

impl Default for CropFrame {
    fn default() -> Self {
        Self::identity()
    }
}

/// Camera capture resolution and frame rate profile (supports up to 4K/60fps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureProfile {
    width: u32,
    height: u32,
    fps: u32,
}

impl CaptureProfile {
    /// Creates a validated capture profile up to 4K UHD (3840x2160) at 60fps.
    pub fn new(width: u32, height: u32, fps: u32) -> Result<Self, DomainError> {
        if width == 0 || height == 0 {
            return Err(DomainError::InvalidCaptureProfile {
                width,
                height,
                fps,
                reason: "dimensions must be positive",
            });
        }
        if width > MAX_CAPTURE_WIDTH || height > MAX_CAPTURE_HEIGHT {
            return Err(DomainError::InvalidCaptureProfile {
                width,
                height,
                fps,
                reason: "resolution exceeds 4K UHD (3840x2160)",
            });
        }
        if fps == 0 || fps > MAX_CAPTURE_FPS {
            return Err(DomainError::InvalidCaptureProfile {
                width,
                height,
                fps,
                reason: "fps must be in 1..=60",
            });
        }
        Ok(Self { width, height, fps })
    }

    /// 4K UHD at 60fps (`3840x2160@60`).
    #[must_use]
    pub const fn uhd_4k_60() -> Self {
        Self {
            width: 3840,
            height: 2160,
            fps: 60,
        }
    }

    /// 4K UHD at 30fps (`3840x2160@30`).
    #[must_use]
    pub const fn uhd_4k_30() -> Self {
        Self {
            width: 3840,
            height: 2160,
            fps: 30,
        }
    }

    /// Full HD 1080p at 60fps (`1920x1080@60`).
    #[must_use]
    pub const fn fhd_1080p_60() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
        }
    }

    /// Full HD 1080p at 30fps (`1920x1080@30`).
    #[must_use]
    pub const fn fhd_1080p_30() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 30,
        }
    }

    /// Frame width in pixels.
    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    /// Frame rate in frames per second.
    #[must_use]
    pub const fn fps(self) -> u32 {
        self.fps
    }
}

/// Configuration for the parallel motion detection engine (`nitiscut-motion`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionConfig {
    /// Pixel difference sensitivity threshold in `0.01..=1.0` (lower = more sensitive).
    pub sensitivity: f32,
    /// Downscaled width for fast grayscale pixel diffing (e.g., `320`).
    pub analysis_width: u32,
    /// Downscaled height for fast grayscale pixel diffing (e.g., `180`).
    pub analysis_height: u32,
    /// Maximum analysis rate in Hz (allows subsampling 15–30Hz when recording at 60fps).
    pub analysis_max_fps: u32,
    /// Duration of frames kept in ring buffer before motion trigger.
    pub pre_roll_ms: u64,
    /// Grace period after motion stops before pausing recording.
    pub post_roll_ms: u64,
}

impl MotionConfig {
    /// Validates the motion configuration invariants.
    pub fn validate(&self) -> Result<(), DomainError> {
        if !self.sensitivity.is_finite() || !(0.01..=1.0).contains(&self.sensitivity) {
            return Err(DomainError::InvalidMotionConfig(
                "sensitivity must be in 0.01..=1.0",
            ));
        }
        if self.analysis_width < 32 || self.analysis_height < 32 {
            return Err(DomainError::InvalidMotionConfig(
                "analysis resolution must be at least 32x32",
            ));
        }
        if self.analysis_max_fps == 0 || self.analysis_max_fps > MAX_CAPTURE_FPS {
            return Err(DomainError::InvalidMotionConfig(
                "analysis_max_fps must be in 1..=60",
            ));
        }
        Ok(())
    }
}

impl Default for MotionConfig {
    fn default() -> Self {
        Self {
            sensitivity: 0.02,
            analysis_width: 320,
            analysis_height: 180,
            analysis_max_fps: 10,
            pre_roll_ms: 500,
            post_roll_ms: 1_500,
        }
    }
}

/// Standard MP4 video codec options (zero proprietary formats).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    /// H.264 / AVC (universal compatibility across YouTube, Reels, TikTok, Kwai).
    H264,
    /// H.265 / HEVC (higher efficiency for 4K archives and YouTube).
    Hevc,
}

impl VideoCodec {
    /// Maps a UI selector index (`0` = H.264, `1` = H.265 / HEVC) to [`VideoCodec`].
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Hevc,
            _ => Self::H264,
        }
    }
}

/// Standard video export resolutions supported in both 16:9 horizontal and 9:16 vertical modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportResolution {
    /// 4K UHD (`3840x2160` horizontal / `2160x3840` vertical).
    Uhd4k,
    /// 2K QHD 1440p (`2560x1440` horizontal / `1440x2560` vertical).
    Qhd2k,
    /// Full HD 1080p (`1920x1080` horizontal / `1080x1920` vertical).
    Fhd1080p,
    /// HD 720p (`1280x720` horizontal / `720x1280` vertical).
    Hd720p,
}

impl ExportResolution {
    /// Maps a UI selector index (`0` = 4K, `1` = 2K, `2` = 1080p, `3` = 720p) to [`ExportResolution`].
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Uhd4k,
            1 => Self::Qhd2k,
            3 => Self::Hd720p,
            _ => Self::Fhd1080p,
        }
    }

    /// Returns `(width, height)` in pixels for the given orientation.
    #[must_use]
    pub const fn dimensions(self, aspect_ratio: AspectRatio) -> (u32, u32) {
        let (long_edge, short_edge) = match self {
            Self::Uhd4k => (3840, 2160),
            Self::Qhd2k => (2560, 1440),
            Self::Fhd1080p => (1920, 1080),
            Self::Hd720p => (1280, 720),
        };
        match aspect_ratio {
            AspectRatio::Landscape16x9 => (long_edge, short_edge),
            AspectRatio::Vertical9x16 => (short_edge, long_edge),
        }
    }
}

/// Platform-ready MP4 export preset (H.264/HEVC + AAC).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPreset {
    /// Display name for UI selection.
    pub name: &'static str,
    /// Output aspect ratio.
    pub aspect_ratio: AspectRatio,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Target frame rate (`24`, `30`, or `60`).
    pub fps: u32,
    /// Target video codec.
    pub video_codec: VideoCodec,
    /// Target AAC audio bitrate in kbps.
    pub audio_bitrate_kbps: u32,
}

impl ExportPreset {
    /// Builds a validated MP4 export preset from explicit orientation, resolution, FPS, and codec.
    #[must_use]
    pub const fn from_options(
        aspect_ratio: AspectRatio,
        resolution: ExportResolution,
        fps: u32,
        video_codec: VideoCodec,
    ) -> Self {
        let (width, height) = resolution.dimensions(aspect_ratio);
        let safe_fps = match fps {
            24 => 24,
            30 => 30,
            _ => 60,
        };
        let name = match (aspect_ratio, resolution) {
            (AspectRatio::Landscape16x9, ExportResolution::Uhd4k) => "4K UHD (16:9)",
            (AspectRatio::Landscape16x9, ExportResolution::Qhd2k) => "2K QHD 1440p (16:9)",
            (AspectRatio::Landscape16x9, ExportResolution::Fhd1080p) => "Full HD 1080p (16:9)",
            (AspectRatio::Landscape16x9, ExportResolution::Hd720p) => "HD 720p (16:9)",
            (AspectRatio::Vertical9x16, ExportResolution::Uhd4k) => "4K UHD Vertical (9:16)",
            (AspectRatio::Vertical9x16, ExportResolution::Qhd2k) => "2K QHD Vertical (9:16)",
            (AspectRatio::Vertical9x16, ExportResolution::Fhd1080p) => "Full HD Vertical (9:16)",
            (AspectRatio::Vertical9x16, ExportResolution::Hd720p) => "HD 720p Vertical (9:16)",
        };
        Self {
            name,
            aspect_ratio,
            width,
            height,
            fps: safe_fps,
            video_codec,
            audio_bitrate_kbps: 192,
        }
    }

    /// 4K UHD Vertical 9:16 (`2160x3840`) at 60fps.
    #[must_use]
    pub const fn vertical_4k_60() -> Self {
        Self::from_options(
            AspectRatio::Vertical9x16,
            ExportResolution::Uhd4k,
            60,
            VideoCodec::H264,
        )
    }

    /// YouTube 4K UHD 16:9 at 60fps.
    #[must_use]
    pub const fn youtube_4k_60() -> Self {
        Self {
            name: "YouTube 4K 60fps (16:9)",
            aspect_ratio: AspectRatio::Landscape16x9,
            width: 3840,
            height: 2160,
            fps: 60,
            video_codec: VideoCodec::H264,
            audio_bitrate_kbps: 192,
        }
    }

    /// YouTube 4K UHD 16:9 at 30fps.
    #[must_use]
    pub const fn youtube_4k_30() -> Self {
        Self {
            name: "YouTube 4K 30fps (16:9)",
            aspect_ratio: AspectRatio::Landscape16x9,
            width: 3840,
            height: 2160,
            fps: 30,
            video_codec: VideoCodec::H264,
            audio_bitrate_kbps: 192,
        }
    }

    /// YouTube 1080p Full HD 16:9 at 60fps.
    #[must_use]
    pub const fn youtube_1080p_60() -> Self {
        Self {
            name: "YouTube 1080p 60fps (16:9)",
            aspect_ratio: AspectRatio::Landscape16x9,
            width: 1920,
            height: 1080,
            fps: 60,
            video_codec: VideoCodec::H264,
            audio_bitrate_kbps: 192,
        }
    }

    /// YouTube 1080p Full HD 16:9 at 30fps.
    #[must_use]
    pub const fn youtube_1080p_30() -> Self {
        Self {
            name: "YouTube 1080p 30fps (16:9)",
            aspect_ratio: AspectRatio::Landscape16x9,
            width: 1920,
            height: 1080,
            fps: 30,
            video_codec: VideoCodec::H264,
            audio_bitrate_kbps: 192,
        }
    }

    /// Instagram Reels / TikTok / Kwai Vertical 9:16 (1080x1920) at 60fps.
    #[must_use]
    pub const fn reels_vertical_60() -> Self {
        Self {
            name: "Reels / TikTok / Kwai 60fps (9:16)",
            aspect_ratio: AspectRatio::Vertical9x16,
            width: 1080,
            height: 1920,
            fps: 60,
            video_codec: VideoCodec::H264,
            audio_bitrate_kbps: 192,
        }
    }

    /// Instagram Reels / TikTok / Kwai Vertical 9:16 (1080x1920) at 30fps.
    #[must_use]
    pub const fn reels_vertical_30() -> Self {
        Self {
            name: "Reels / TikTok / Kwai 30fps (9:16)",
            aspect_ratio: AspectRatio::Vertical9x16,
            width: 1080,
            height: 1920,
            fps: 30,
            video_codec: VideoCodec::H264,
            audio_bitrate_kbps: 192,
        }
    }

    /// Returns all built-in platform export presets.
    #[must_use]
    pub fn all_presets() -> Vec<Self> {
        vec![
            Self::youtube_4k_60(),
            Self::youtube_4k_30(),
            Self::youtube_1080p_60(),
            Self::youtube_1080p_30(),
            Self::reels_vertical_60(),
            Self::reels_vertical_30(),
        ]
    }
}
