//! Contextual & Batch Editor Inspector ViewModel (TASK-11, RF03, RF04, RF05).

use nitiscut_domain::AspectRatio;
use nitiscut_editor::EditorSession;

/// Summary state of the active clip selection shown in the contextual inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipInspectorState {
    /// Number of currently selected clips (`0`, `1`, or `N` for batch mode).
    pub selected_count: i32,
    /// Formatted playback speed of the primary selected clip (e.g., `"1.0x"`).
    pub speed_label: String,
    /// Formatted zoom scale (e.g., `"1.00x"`).
    pub zoom_label: String,
    /// Current zoom float value for stepping.
    pub zoom_value: f32,
    /// Whether the framing aspect ratio is vertical 9:16.
    pub aspect_is_vertical: bool,
    /// Whether the primary selected clip is muted.
    pub clip_muted: bool,
    /// Current volume float value for stepping.
    pub volume_value: f32,
    /// Formatted volume percentage (e.g., `"100%"`).
    pub volume_label: String,
    /// Undo availability.
    pub can_undo: bool,
    /// Redo availability.
    pub can_redo: bool,
}

impl Default for ClipInspectorState {
    fn default() -> Self {
        Self {
            selected_count: 0,
            speed_label: "1.0x".to_owned(),
            zoom_label: "1.00x".to_owned(),
            zoom_value: 1.0,
            aspect_is_vertical: false,
            clip_muted: false,
            volume_value: 1.0,
            volume_label: "100%".to_owned(),
            can_undo: false,
            can_redo: false,
        }
    }
}

/// Projects the current [`EditorSession`] selection into [`ClipInspectorState`].
#[must_use]
pub fn build_inspector_state(session: &EditorSession) -> ClipInspectorState {
    let selected_count = session.selection().len() as i32;
    let first_selected = session
        .timeline()
        .base_track
        .clips()
        .iter()
        .find(|clip| session.selection().is_selected(clip.id));

    match first_selected {
        Some(clip) => {
            let zoom = clip.crop.zoom();
            let vol = clip.volume.value();
            ClipInspectorState {
                selected_count,
                speed_label: format!("{:.1}x", clip.speed.value()),
                zoom_label: format!("{zoom:.2}x"),
                zoom_value: zoom,
                aspect_is_vertical: clip.crop.aspect_ratio() == AspectRatio::Vertical9x16,
                clip_muted: clip.muted,
                volume_value: vol,
                volume_label: format!("{}%", (vol * 100.0).round() as u32),
                can_undo: session.can_undo(),
                can_redo: session.can_redo(),
            }
        }
        None => ClipInspectorState {
            can_undo: session.can_undo(),
            can_redo: session.can_redo(),
            ..ClipInspectorState::default()
        },
    }
}
