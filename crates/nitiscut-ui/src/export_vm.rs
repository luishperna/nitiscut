//! Export Modal & Voiceover UI ViewModel (TASK-12, RF10).

use nitiscut_domain::{
    AspectRatio, AutoEditConfig, ClipId, ExportPreset, ExportResolution, SourceClipWindow,
    Timeline, VideoClip, VideoCodec,
};
use std::path::{Path, PathBuf};

/// Supported media categories that can be dropped onto the Edit timeline from the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DroppedMediaKind {
    /// Video clip appended to the magnetic base track.
    Video,
    /// Image added as an overlay layer above the base track.
    Image,
    /// Audio clip attached to the dedicated bottom audio track.
    Audio,
}

/// Classifies an external file path by extension into a supported timeline media kind.
#[must_use]
pub fn classify_dropped_media_path(path: &Path) -> Option<DroppedMediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" => Some(DroppedMediaKind::Video),
        "png" | "jpg" | "jpeg" | "webp" | "bmp" => Some(DroppedMediaKind::Image),
        "mp3" | "wav" | "aac" | "m4a" | "mpeg" | "mpga" | "ogg" | "oga" | "opus" | "flac"
        | "wma" | "weba" | "amr" | "aiff" | "aif" => Some(DroppedMediaKind::Audio),
        _ => None,
    }
}

/// Commands emitted by the Export Modal and Voiceover controls toward the Composition Root.
#[derive(Debug, Clone, PartialEq)]
pub enum ExportCommand {
    /// Execute MP4 export for the selected preset, timeline snapshot, and output path.
    StartExport {
        /// Immutable snapshot of the timeline to render.
        timeline: Timeline,
        /// Selected platform preset.
        preset: ExportPreset,
        /// Target `.mp4` path.
        output_path: PathBuf,
    },
    /// Open native Save As file dialog to choose the target `.mp4` export path.
    PickExportPath {
        /// Currently selected output path to prefill the dialog.
        current_path: PathBuf,
    },
    /// Cancel an in-progress MP4 export cleanly.
    CancelExport,
    /// Run local automatic timelapse editing over the selected base-track clips (TASK-22).
    StartAutoEdit {
        /// Original clip IDs targeted by this auto-edit run (in timeline order).
        clip_ids: Vec<ClipId>,
        /// Read-only clip windows captured from the selected magnetic-track clips.
        windows: Vec<SourceClipWindow>,
        /// User-selected auto-edit configuration (speed, target duration, sensitivity, mute).
        config: AutoEditConfig,
        /// Combined original effective duration of the selected clips before auto-edit (ms).
        original_duration_ms: u64,
    },
    /// Cancel an in-progress local auto-edit scan cleanly (TASK-22).
    CancelAutoEdit,
    /// Open the parent folder of an exported `.mp4` file in the OS file manager.
    OpenExportFolder {
        /// Path of the exported file.
        output_path: PathBuf,
    },
    /// Start live synchronized voiceover recording after the `3..2..1` countdown (RF10).
    StartVoiceover {
        /// Immutable snapshot of the timeline to play in sync with narration.
        timeline: Timeline,
        /// Timeline playhead position (ms) where narration starts.
        start_ms: u64,
    },
    /// Stop active voiceover recording and attach resulting clip to `AudioTrack` (RF08, RF10).
    StopVoiceover,
    /// Stop any active Edit viewport playback idempotently.
    StopPlayback,
    /// Concatenate 2+ selected video clips into a single standard `.mp4` take via FFmpeg.
    MergeClips {
        /// Selected clips in timeline order.
        clips: Vec<VideoClip>,
        /// Original clip IDs to replace once merged.
        clip_ids: Vec<ClipId>,
    },
    /// Open native file dialog to import an existing `.mp4` video into the Edit timeline.
    ImportVideo,
    /// Open native file dialog to import external audio files into the dedicated audio track (RF08).
    ImportAudio,
    /// Download external audio from a URL (YouTube, SoundCloud, Spotify, direct audio) locally (TASK-23).
    ImportAudioFromUrl {
        /// Raw URL pasted by the user.
        url: String,
    },
    /// Cancel an in-progress remote audio URL download cleanly (TASK-23).
    CancelImportAudioFromUrl,
    /// Open native file dialog to pick an image (PNG/JPG/WebP) for an upper overlay layer (RF05, RF06).
    PickImageOverlay,
    /// Open native file dialog to pick a secondary video for a PiP overlay layer (RF05, RF06).
    PickPipOverlay,
    /// Import one or more media files (videos, images, or audio) dropped onto the Edit timeline.
    ImportDroppedFiles {
        /// File paths dropped by the user from the OS file manager.
        paths: Vec<PathBuf>,
    },
    /// Toggle real-time playback in the Edit viewport from the current playhead.
    TogglePlayback {
        /// Immutable snapshot of the timeline to play.
        timeline: Timeline,
        /// Starting playhead position in milliseconds.
        start_ms: u64,
    },
    /// Render a single preview frame in the Edit viewport for the given timeline position.
    SeekPreview {
        /// Immutable snapshot of the timeline.
        timeline: Timeline,
        /// Target playhead position in milliseconds.
        position_ms: u64,
    },
    /// Create a new folder-based project and open it in Record mode (TASK-16).
    CreateProject {
        /// User-entered project name.
        name: String,
    },
    /// Open an existing saved project by list index (opens in Edit if it has takes, else Record).
    OpenProject {
        /// Zero-based index in the scanned projects list.
        index: usize,
    },
    /// Open a specific saved project's folder in the OS file manager by list index.
    ShowProjectInFolder {
        /// Zero-based index in the scanned projects list.
        index: usize,
    },
    /// Rename a specific saved project folder on disk from the Projects Hub menu.
    RenameProjectByIndex {
        /// Zero-based index in the scanned projects list.
        index: usize,
        /// New display name entered by the user.
        new_name: String,
    },
    /// Permanently delete a saved project folder from disk after user confirmation.
    DeleteProject {
        /// Zero-based index in the scanned projects list.
        index: usize,
    },
    /// Open a native folder picker to load an existing project folder.
    OpenProjectFolder,
    /// Open the active project's folder in the OS file manager (Explorer / Finder / xdg-open).
    OpenActiveProjectInExplorer,
    /// Open the root projects directory (`projects_root`) in the OS file manager.
    OpenProjectsRootInExplorer,
    /// Open the diagnostic logs directory in the OS file manager.
    OpenLogsInExplorer,
    /// Open native folder picker to change the default root directory where projects are saved.
    ChangeProjectsRoot,
    /// Apply a newly chosen default projects root directory (internal follow-up from picker thread).
    SetProjectsRoot(PathBuf),
    /// Refresh the list of saved projects from disk.
    RefreshProjects,
    /// Filter cached projects in real time without re-scanning disk.
    FilterProjects {
        /// Case-insensitive substring query.
        query: String,
    },
    /// Change Projects Hub sort order (`0` = Most recent, `1` = Name A-Z).
    SetProjectSortMode {
        /// Sort mode index.
        sort_mode: i32,
    },
    /// Rename the currently open project folder on disk.
    RenameActiveProject {
        /// New display name entered inline in the TitleBar.
        new_name: String,
    },
    /// Open an external documentation or repository URL in the default browser.
    OpenUrl {
        /// HTTPS URL to open.
        url: String,
    },
}

/// ViewModel managing Export Modal selector state and strategy hint.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportViewModel {
    /// Active export orientation (`false` = 16:9 Horizontal, `true` = 9:16 Vertical).
    pub is_vertical: bool,
    /// Selected resolution index (`0` = 4K UHD, `1` = 2K QHD 1440p, `2` = 1080p, `3` = 720p).
    pub resolution_index: i32,
    /// Selected frame rate index (`0` = 60fps, `1` = 30fps, `2` = 24fps).
    pub fps_index: i32,
    /// Selected video codec index (`0` = H.264, `1` = H.265 / HEVC).
    pub codec_index: i32,
    /// Output `.mp4` path.
    pub output_path: PathBuf,
}

impl Default for ExportViewModel {
    fn default() -> Self {
        Self {
            is_vertical: false,
            resolution_index: 0,
            fps_index: 0,
            codec_index: 0,
            output_path: PathBuf::from("nitiscut_export.mp4"),
        }
    }
}

impl ExportViewModel {
    /// Maps a UI resolution selector index (`0..=3`) to [`ExportResolution`].
    #[must_use]
    pub const fn resolution_for_index(index: i32) -> ExportResolution {
        ExportResolution::from_index(index)
    }

    /// Maps a UI frame-rate selector index (`0` = 60fps, `1` = 30fps, `2` = 24fps) to FPS.
    #[must_use]
    pub const fn fps_for_index(index: i32) -> u32 {
        match index {
            1 => 30,
            2 => 24,
            _ => 60,
        }
    }

    /// Maps a UI codec selector index (`0` = H.264, `1` = H.265 / HEVC) to [`VideoCodec`].
    #[must_use]
    pub const fn codec_for_index(index: i32) -> VideoCodec {
        VideoCodec::from_index(index)
    }

    /// Builds an exact [`ExportPreset`] from explicit UI selector values.
    #[must_use]
    pub const fn build_preset(
        is_vertical: bool,
        resolution_index: i32,
        fps_index: i32,
        codec_index: i32,
    ) -> ExportPreset {
        let aspect = if is_vertical {
            AspectRatio::Vertical9x16
        } else {
            AspectRatio::Landscape16x9
        };
        ExportPreset::from_options(
            aspect,
            Self::resolution_for_index(resolution_index),
            Self::fps_for_index(fps_index),
            Self::codec_for_index(codec_index),
        )
    }

    /// Returns the currently selected [`ExportPreset`].
    #[must_use]
    pub const fn active_preset(&self) -> ExportPreset {
        Self::build_preset(
            self.is_vertical,
            self.resolution_index,
            self.fps_index,
            self.codec_index,
        )
    }

    /// Returns a human-readable hint indicating whether lossless stream-copy or full render will run.
    #[must_use]
    pub fn strategy_hint(&self, timeline: &Timeline) -> &'static str {
        let preset = self.active_preset();
        if timeline.can_export_with_stream_copy(&preset) {
            "Cópia direta sem perda (se compatível) ou renderização automática"
        } else {
            "Renderização completa em MP4 (com efeitos, cortes e camadas)"
        }
    }
}

/// Extracts the editable filename stem (without `.mp4`) from an export output path.
#[must_use]
pub fn extract_export_file_stem(path: &Path) -> String {
    let raw = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("nitiscut_export");
    raw.to_owned()
}

/// Builds a safe `.mp4` export output path by combining the parent directory of `current_path`
/// with a sanitized stem derived from `raw_file_name` (stripping any redundant `.mp4` suffix).
#[must_use]
pub fn build_export_output_path(current_path: &Path, raw_file_name: &str) -> PathBuf {
    let trimmed = raw_file_name.trim();
    let without_ext =
        if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".mp4") {
            &trimmed[..trimmed.len() - 4]
        } else {
            trimmed
        };

    let cleaned: String = without_ext
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let stem = collapsed.trim_matches(|c| c == '.' || c == ' ');
    let safe_stem = if stem.is_empty() || is_windows_reserved_stem(stem) {
        "nitiscut_export"
    } else {
        stem
    };
    let file_name = format!("{safe_stem}.mp4");

    match current_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}
