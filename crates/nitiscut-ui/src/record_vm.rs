//! Decoupled ViewModel for Record mode (TASK-09, RF09).
//!
//! Translates UI intents into typed commands without coupling `nitiscut-ui` to
//! `nokhwa`, `cpal`, or FFmpeg.

use nitiscut_domain::{CaptureProfile, MotionConfig, MotionState, ProjectWorkspace};

/// Commands emitted by the Record mode UI toward the backend orchestrator.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordCommand {
    /// Activate or deactivate camera & microphone hardware strictly on demand (TASK-17).
    SetCameraActive(bool),
    /// Set the active folder-based project workspace where takes are stored.
    SetActiveProject(ProjectWorkspace),
    /// Start or stop recording session.
    ToggleRecording,
    /// Enable or mute microphone capture before or during recording (RF09).
    SetMicEnabled(bool),
    /// Toggle automatic motion-triggered cut mode.
    SetMotionAutoCut(bool),
    /// Change active capture profile (up to 4K/60fps).
    SelectProfile(CaptureProfile),
    /// Select a profile by index from the camera's discovered hardware profiles list.
    SelectProfileIndex(usize),
    /// Switch active camera hardware device by discovered index.
    SelectCameraDevice(usize),
    /// Switch active microphone input device by discovered index.
    SelectMicDevice(usize),
    /// Update motion detector configuration.
    UpdateMotionConfig(MotionConfig),
}

/// UI-facing presentation state for Record mode.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordViewModel {
    /// Currently selected capture profile index (`0..=3`).
    pub profile_index: i32,
    /// Active motion configuration.
    pub motion_config: MotionConfig,
    /// Microphone capture toggle state (RF09).
    pub mic_enabled: bool,
    /// Whether motion-triggered auto-cut is active.
    pub motion_auto_cut: bool,
    /// Whether recording is currently running.
    pub is_recording: bool,
    /// Current operational motion state.
    pub motion_state: MotionState,
}

impl Default for RecordViewModel {
    fn default() -> Self {
        Self {
            profile_index: 0,
            motion_config: MotionConfig::default(),
            mic_enabled: true,
            motion_auto_cut: true,
            is_recording: false,
            motion_state: MotionState::Standby,
        }
    }
}

impl RecordViewModel {
    /// Returns the [`CaptureProfile`] for a UI selector index (`0..=3`).
    #[must_use]
    pub const fn profile_for_index(index: i32) -> CaptureProfile {
        match index {
            0 => CaptureProfile::uhd_4k_60(),
            1 => CaptureProfile::uhd_4k_30(),
            2 => CaptureProfile::fhd_1080p_60(),
            _ => CaptureProfile::fhd_1080p_30(),
        }
    }

    /// Formats a human-readable `(short_label, resolution_detail)` pair for any camera profile.
    #[must_use]
    pub fn format_profile_item(profile: CaptureProfile) -> (String, String) {
        let tier = match profile.height() {
            2160.. => "4K".to_owned(),
            1440..=2159 => "2K".to_owned(),
            h => format!("{h}p"),
        };
        (
            format!("{tier} · {}fps", profile.fps()),
            format!("{}×{}", profile.width(), profile.height()),
        )
    }

    /// Formats a viewport badge string for the active capture profile.
    #[must_use]
    pub fn profile_badge(&self) -> String {
        let p = Self::profile_for_index(self.profile_index);
        let res = if p.width() >= 3840 { "4K" } else { "1080p" };
        format!("{res} · {}fps · 16:9", p.fps())
    }

    /// Maps operational [`MotionState`] to Slint semantic status `(status_kind, status_label)`.
    #[must_use]
    pub const fn status_badge(&self) -> (i32, &'static str) {
        if !self.is_recording {
            return (0, "STANDBY");
        }
        match self.motion_state {
            MotionState::Standby => (0, "STANDBY"),
            MotionState::Recording => (1, "REC"),
            MotionState::PostRoll => (1, "POST-ROLL"),
        }
    }

    /// Adjusts motion sensitivity in `1%` increments clamped to `1%..=50%`.
    pub fn step_sensitivity(&mut self, delta: i32) {
        let next = (self.motion_config.sensitivity + (delta as f32) * 0.01).clamp(0.01, 0.50);
        self.motion_config.sensitivity = (next * 100.0).round() / 100.0;
    }

    /// Adjusts pre-roll duration in `500ms` increments clamped to `0s..=5s`.
    pub fn step_pre_roll(&mut self, delta: i32) {
        let next = (self.motion_config.pre_roll_ms as i64 + i64::from(delta) * 500).clamp(0, 5_000);
        self.motion_config.pre_roll_ms = next as u64;
    }

    /// Adjusts post-roll duration in `500ms` increments clamped to `0s..=10s`.
    pub fn step_post_roll(&mut self, delta: i32) {
        let next =
            (self.motion_config.post_roll_ms as i64 + i64::from(delta) * 500).clamp(0, 10_000);
        self.motion_config.post_roll_ms = next as u64;
    }

    /// Formatted sensitivity string (e.g., `"8%"`).
    #[must_use]
    pub fn sensitivity_label(&self) -> String {
        format!(
            "{}%",
            (self.motion_config.sensitivity * 100.0).round() as u32
        )
    }

    /// Formatted pre-roll label (e.g., `"2.0s"`).
    #[must_use]
    pub fn pre_roll_label(&self) -> String {
        format!("{:.1}s", self.motion_config.pre_roll_ms as f64 / 1000.0)
    }

    /// Formatted post-roll label (e.g., `"3.5s"`).
    #[must_use]
    pub fn post_roll_label(&self) -> String {
        format!("{:.1}s", self.motion_config.post_roll_ms as f64 / 1000.0)
    }
}
