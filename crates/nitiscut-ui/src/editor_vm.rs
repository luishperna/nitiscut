//! Contextual & Batch Editor Inspector ViewModel (TASK-11, RF03, RF04, RF05).

use nitiscut_domain::{AspectRatio, OverlayContent};
use nitiscut_editor::EditorSession;

/// Summary state of the active clip or overlay selection shown in the contextual inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipInspectorState {
    /// Number of currently selected clips (`0`, `1`, or `N` for batch mode).
    pub selected_count: i32,
    /// Formatted playback speed of the primary selected clip (e.g., `"1.0x"`).
    pub speed_label: String,
    /// Current playback speed multiplier (`0.5..=16.0`).
    pub speed_value: f32,
    /// Formatted zoom scale (e.g., `"1.00x"`).
    pub zoom_label: String,
    /// Current zoom float value for stepping.
    pub zoom_value: f32,
    /// Horizontal framing pan in `-1.0..=1.0`.
    pub pan_x: f32,
    /// Vertical framing pan in `-1.0..=1.0`.
    pub pan_y: f32,
    /// Clockwise clip rotation in degrees (`-180.0..=180.0`).
    pub rotation_deg: f32,
    /// Whether the framing aspect ratio is vertical 9:16.
    pub aspect_is_vertical: bool,
    /// Whether the primary selected clip is muted.
    pub clip_muted: bool,
    /// Current volume float value for stepping.
    pub volume_value: f32,
    /// Formatted volume percentage (e.g., `"100%"`).
    pub volume_label: String,
    /// Whether an overlay layer item is currently selected.
    pub has_selected_overlay: bool,
    /// Kind of selected overlay (`0` = Text, `1` = Image, `2` = PiP).
    pub selected_overlay_kind: i32,
    /// Layer name of the selected overlay (e.g., `"Texto 1"`).
    pub selected_overlay_layer_name: String,
    /// Text content (for Text) or filename (for Image/PiP) of the selected overlay.
    pub selected_overlay_text: String,
    /// Formatted font size label (e.g., `"48px"`).
    pub selected_overlay_font_size_label: String,
    /// Formatted duration label (e.g., `"3.0s"`).
    pub selected_overlay_duration_label: String,
    /// Formatted scale percentage (e.g., `"100%"`).
    pub selected_overlay_scale_label: String,
    /// Numeric scale factor (`0.05..=5.0`).
    pub selected_overlay_scale_value: f32,
    /// Normalized X position (`0.0..=1.0`).
    pub selected_overlay_x_norm: f32,
    /// Normalized Y position (`0.0..=1.0`).
    pub selected_overlay_y_norm: f32,
    /// Clockwise rotation in degrees (`-180.0..=180.0`).
    pub selected_overlay_rotation_deg: f32,
    /// Formatted X/Y position (e.g., `"50% · 50%"`).
    pub selected_overlay_pos_label: String,
    /// Whether an audio/voiceover clip on the bottom track is currently selected.
    pub has_selected_audio: bool,
    /// Filename/label of the selected audio clip.
    pub selected_audio_label: String,
    /// Formatted duration label of the selected audio clip (e.g., `"8.0s"`).
    pub selected_audio_duration_label: String,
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
            speed_value: 1.0,
            zoom_label: "1.00x".to_owned(),
            zoom_value: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            rotation_deg: 0.0,
            aspect_is_vertical: false,
            clip_muted: false,
            volume_value: 1.0,
            volume_label: "100%".to_owned(),
            has_selected_overlay: false,
            selected_overlay_kind: 0,
            selected_overlay_layer_name: String::new(),
            selected_overlay_text: String::new(),
            selected_overlay_font_size_label: "48px".to_owned(),
            selected_overlay_duration_label: "3.0s".to_owned(),
            selected_overlay_scale_label: "100%".to_owned(),
            selected_overlay_scale_value: 1.0,
            selected_overlay_x_norm: 0.5,
            selected_overlay_y_norm: 0.5,
            selected_overlay_rotation_deg: 0.0,
            selected_overlay_pos_label: "50% · 50%".to_owned(),
            has_selected_audio: false,
            selected_audio_label: String::new(),
            selected_audio_duration_label: "0.0s".to_owned(),
            can_undo: false,
            can_redo: false,
        }
    }
}

/// Projects the current [`EditorSession`] selection into [`ClipInspectorState`].
#[must_use]
pub fn build_inspector_state(session: &EditorSession) -> ClipInspectorState {
    let mut state = ClipInspectorState {
        can_undo: session.can_undo(),
        can_redo: session.can_redo(),
        ..ClipInspectorState::default()
    };

    if let Some((layer_name, item)) = session.selected_overlay() {
        state.has_selected_overlay = true;
        state.selected_overlay_layer_name = layer_name.to_owned();
        state.selected_overlay_duration_label =
            format!("{:.1}s", item.duration_ms() as f64 / 1000.0);
        state.selected_overlay_scale_label =
            format!("{}%", (item.position.scale() * 100.0).round() as u32);
        state.selected_overlay_scale_value = item.position.scale();
        state.selected_overlay_x_norm = item.position.x_norm();
        state.selected_overlay_y_norm = item.position.y_norm();
        state.selected_overlay_rotation_deg = item.position.rotation_deg();
        state.selected_overlay_pos_label = format!(
            "{}% · {}%",
            (item.position.x_norm() * 100.0).round() as u32,
            (item.position.y_norm() * 100.0).round() as u32,
        );
        match &item.content {
            OverlayContent::Text { text, font_size_px } => {
                state.selected_overlay_kind = 0;
                state.selected_overlay_text = text.clone();
                state.selected_overlay_font_size_label = format!("{font_size_px}px");
            }
            OverlayContent::Image { source_path } => {
                state.selected_overlay_kind = 1;
                state.selected_overlay_text = source_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Imagem".to_owned());
            }
            OverlayContent::PipVideo { source_path, .. } => {
                state.selected_overlay_kind = 2;
                state.selected_overlay_text = source_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "PiP".to_owned());
            }
        }
        return state;
    }

    if let Some(audio) = session.selected_audio_clip() {
        let vol = audio.volume.value();
        state.has_selected_audio = true;
        state.selected_audio_label = audio
            .source_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Áudio".to_owned());
        state.selected_audio_duration_label =
            format!("{:.1}s", audio.duration_ms() as f64 / 1000.0);
        state.clip_muted = audio.muted;
        state.volume_value = vol;
        state.volume_label = format!("{}%", (vol * 100.0).round() as u32);
        return state;
    }

    let selected_clips: Vec<_> = session
        .timeline()
        .base_track
        .clips()
        .iter()
        .filter(|clip| session.selection().is_selected(clip.id))
        .collect();
    let selected_count = selected_clips.len() as i32;

    if let Some(clip) = selected_clips.first() {
        let zoom = clip.crop.zoom();
        let vol = clip.volume.value();
        let mixed_speed = selected_clips
            .iter()
            .skip(1)
            .any(|c| (c.speed.value() - clip.speed.value()).abs() > 0.01);
        let mixed_zoom = selected_clips
            .iter()
            .skip(1)
            .any(|c| (c.crop.zoom() - zoom).abs() > 0.01);
        let mixed_volume = selected_clips
            .iter()
            .skip(1)
            .any(|c| (c.volume.value() - vol).abs() > 0.01);

        state.selected_count = selected_count;
        state.speed_label = if mixed_speed {
            "Misto".to_owned()
        } else {
            format!("{:.1}x", clip.speed.value())
        };
        state.speed_value = clip.speed.value();
        state.zoom_label = if mixed_zoom {
            "Misto".to_owned()
        } else {
            format!("{zoom:.2}x")
        };
        state.zoom_value = zoom;
        state.pan_x = clip.crop.pan_x();
        state.pan_y = clip.crop.pan_y();
        state.rotation_deg = clip.crop.rotation_deg();
        state.aspect_is_vertical = clip.crop.aspect_ratio() == AspectRatio::Vertical9x16;
        state.clip_muted = clip.muted;
        state.volume_value = vol;
        state.volume_label = if mixed_volume {
            "Misto".to_owned()
        } else {
            format!("{}%", (vol * 100.0).round() as u32)
        };
    }

    state
}
