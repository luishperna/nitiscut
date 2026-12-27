//! Folder-based project workspace model (zero proprietary formats).
//!
//! Each NitisCut project is a standard filesystem directory containing:
//! - `takes/take_001.mp4`, `take_002.mp4`, ... (motion-cut or manual recordings)
//! - `voiceovers/voiceover_001.wav`, ... (RF10 live narrations)
//! - `exports/<project>_export.mp4` (final rendered videos)

use crate::error::DomainError;
use std::path::{Path, PathBuf};

/// Pure domain representation of a folder-based NitisCut project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectWorkspace {
    /// Human-readable project name.
    pub name: String,
    /// Root folder path of this project on disk.
    pub root_dir: PathBuf,
}

/// Lightweight summary of a saved project folder for the Projects Hub UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSummary {
    /// Display name of the project.
    pub name: String,
    /// Root directory on disk.
    pub root_dir: PathBuf,
    /// Number of `.mp4` takes currently stored in `takes/`.
    pub take_count: usize,
}

impl ProjectWorkspace {
    /// Creates a new `ProjectWorkspace` inside `base_dir` using a sanitized folder name.
    pub fn from_name(base_dir: &Path, raw_name: &str) -> Result<Self, DomainError> {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::PortFailure(
                "project name cannot be empty".to_owned(),
            ));
        }
        let folder = sanitize_folder_name(trimmed);
        Ok(Self {
            name: trimmed.to_owned(),
            root_dir: base_dir.join(folder),
        })
    }

    /// Opens an existing folder as a `ProjectWorkspace`.
    #[must_use]
    pub fn from_existing_dir(root_dir: PathBuf) -> Self {
        let name = root_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Projeto".to_owned());
        Self { name, root_dir }
    }

    /// Subdirectory storing recorded `.mp4` takes.
    #[must_use]
    pub fn takes_dir(&self) -> PathBuf {
        self.root_dir.join("takes")
    }

    /// Subdirectory storing recorded `.wav` voiceovers (RF10).
    #[must_use]
    pub fn voiceovers_dir(&self) -> PathBuf {
        self.root_dir.join("voiceovers")
    }

    /// Subdirectory storing locally downloaded external audio/music files (TASK-23).
    #[must_use]
    pub fn audios_dir(&self) -> PathBuf {
        self.root_dir.join("audios")
    }

    /// Subdirectory storing exported `.mp4` videos.
    #[must_use]
    pub fn exports_dir(&self) -> PathBuf {
        self.root_dir.join("exports")
    }

    /// Returns the deterministic file path for take `index` (1-based: `take_001.mp4`, ...).
    #[must_use]
    pub fn take_path(&self, index: usize) -> PathBuf {
        self.takes_dir()
            .join(format!("take_{:03}.mp4", index.max(1)))
    }

    /// Returns the deterministic file path for voiceover `index` (1-based: `voiceover_001.wav`).
    #[must_use]
    pub fn voiceover_path(&self, index: usize) -> PathBuf {
        self.voiceovers_dir()
            .join(format!("voiceover_{:03}.wav", index.max(1)))
    }

    /// Default output `.mp4` path inside `exports/`.
    #[must_use]
    pub fn default_export_path(&self) -> PathBuf {
        let slug = sanitize_folder_name(&self.name);
        self.exports_dir().join(format!("{slug}_export.mp4"))
    }

    /// Standard JSON manifest storing non-destructive timeline edits (`project.json`).
    #[must_use]
    pub fn project_file_path(&self) -> PathBuf {
        self.root_dir.join("project.json")
    }
}

/// Converts an arbitrary project title into a cross-platform safe folder name,
/// preserving spaces between words while removing filesystem-unsafe characters.
#[must_use]
pub fn sanitize_folder_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                ' '
            }
        })
        .collect();

    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c| c == '.' || c == ' ');

    if trimmed.is_empty() {
        "projeto".to_owned()
    } else {
        trimmed.to_owned()
    }
}
