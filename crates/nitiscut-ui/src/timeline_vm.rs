//! Decoupled ViewModel projecting [`EditorSession`] / [`Timeline`] into
//! Slint-ready Magnetic Timeline & Layer Stack structures (TASK-10, RF01, RF06–RF08).

use nitiscut_domain::{OverlayContent, TimecodeMs};
use nitiscut_editor::EditorSession;
use std::path::PathBuf;

/// Presentation DTO for a single clip on the magnetic base track.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineClipDto {
    /// Zero-based sequential index on the magnetic track.
    pub index: i32,
    /// Path to the `.mp4` source file (used to look up cached filmstrip thumbnails & audio waveforms).
    pub source_path: PathBuf,
    /// Inclusive source trim start (ms) for accurate waveform slicing.
    pub in_ms: u64,
    /// Raw source segment duration (ms) for accurate waveform slicing.
    pub raw_duration_ms: u64,
    /// Full source file duration (ms), used to map timeline tiles onto the filmstrip atlas.
    pub source_total_ms: u64,
    /// Audio volume multiplier (`0.0..=2.0`).
    pub volume: f32,
    /// Display filename/label.
    pub label: String,
    /// Formatted effective duration (e.g., `"4.0s"`).
    pub duration_label: String,
    /// Formatted speed multiplier (e.g., `"1.0x"`).
    pub speed_label: String,
    /// Whether the clip is muted.
    pub muted: bool,
    /// Whether the clip is currently selected.
    pub selected: bool,
    /// Normalized start position (`0.0..=1.0`).
    pub start_fraction: f32,
    /// Normalized width (`0.0..=1.0`).
    pub width_fraction: f32,
}

/// Presentation DTO for an overlay track row (ordered top-most Z-order first for UI).
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayTrackDto {
    /// Zero-based top-to-bottom UI index matching `EditorSession::overlay_id_at_ui_index`.
    pub index: i32,
    /// Layer name.
    pub layer_name: String,
    /// Short summary label of the overlay item.
    pub item_label: String,
    /// Overlay kind (`0` = Text, `1` = Image, `2` = PiP).
    pub kind: i32,
    /// Optional media source path for thumbnail preview (Image or PiP).
    pub media_path: Option<PathBuf>,
    /// Normalized start position (`0.0..=1.0`).
    pub start_fraction: f32,
    /// Normalized width (`0.0..=1.0`).
    pub width_fraction: f32,
    /// Whether this overlay is currently selected in the inspector.
    pub selected: bool,
    /// Whether this overlay layer is visible in preview.
    pub visible: bool,
    /// Whether this overlay layer is locked against edits.
    pub locked: bool,
}

/// Presentation DTO for rendering an overlay live on top of the Edit viewport (bottom-to-top, RF07).
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportOverlayDto {
    /// Top-to-bottom UI index matching `OverlayTrackDto::index`.
    pub ui_index: i32,
    /// Overlay kind (`0` = Text, `1` = Image, `2` = PiP).
    pub kind: i32,
    /// Display text (for Text overlays) or filename label (for PiP/Image).
    pub text: String,
    /// Font size in pixels (for Text overlays).
    pub font_size: f32,
    /// Optional image/video file path (for Image or PiP overlays).
    pub media_path: Option<PathBuf>,
    /// Normalized start position on the timeline (`0.0..=1.0`).
    pub start_fraction: f32,
    /// Normalized end position on the timeline (`0.0..=1.0`).
    pub end_fraction: f32,
    /// Normalized horizontal center (`0.0..=1.0`).
    pub x_norm: f32,
    /// Normalized vertical center (`0.0..=1.0`).
    pub y_norm: f32,
    /// Relative scale factor.
    pub scale: f32,
    /// Clockwise rotation in degrees (`-180.0..=180.0`).
    pub rotation_deg: f32,
    /// Whether this overlay is currently selected.
    pub selected: bool,
    /// Whether this overlay's layer is visible.
    pub visible: bool,
    /// Whether this overlay's layer is locked.
    pub locked: bool,
}

/// Presentation DTO for a clip on the dedicated bottom audio/voiceover track (RF08, RF10).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioClipDto {
    /// Zero-based index on the dedicated audio track.
    pub index: i32,
    /// Source media path for waveform lookup.
    pub source_path: std::path::PathBuf,
    /// Trim start offset inside the source audio (ms).
    pub source_start_ms: u64,
    /// Active duration of this audio clip segment (ms).
    pub duration_ms: u64,
    /// Gain multiplier (`0.0..=2.0`) for visual waveform scaling.
    pub volume: f32,
    /// Display filename/label.
    pub label: String,
    /// Formatted duration.
    pub duration_label: String,
    /// Whether recorded via live voiceover (RF10).
    pub is_voiceover: bool,
    /// Whether muted.
    pub muted: bool,
    /// Whether this audio clip is currently selected.
    pub selected: bool,
    /// Normalized start position (`0.0..=1.0`).
    pub start_fraction: f32,
    /// Normalized width (`0.0..=1.0`).
    pub width_fraction: f32,
}

/// Full immutable snapshot of the timeline ready to push into Slint models.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineSnapshot {
    /// Contiguous base video clips (RF01, RF06).
    pub base_clips: Vec<TimelineClipDto>,
    /// Overlay tracks ordered top-to-bottom visually (highest Z-order at index 0, RF07).
    pub overlay_tracks: Vec<OverlayTrackDto>,
    /// Overlays ordered bottom-to-top for live Viewport rendering (highest Z-order drawn last, RF07).
    pub viewport_overlays: Vec<ViewportOverlayDto>,
    /// Dedicated bottom audio/voiceover clips (RF08, RF10).
    pub audio_clips: Vec<AudioClipDto>,
    /// Normalized playhead position (`0.0..=1.0`).
    pub playhead_fraction: f32,
    /// Ratio of actual media duration (`total_ms`) to ruler display duration (`display_ms`), `0.0..=1.0`.
    pub content_end_fraction: f32,
    /// Normalized start of the active selection relative to `total_ms` (`0.0..=1.0`).
    pub selection_start_fraction: f32,
    /// Normalized width of the active selection relative to `total_ms` (`0.0..=1.0`), `0.0` when nothing selected.
    pub selection_width_fraction: f32,
    /// Formatted total duration timecode.
    pub total_duration_label: String,
    /// Display duration of the ruler (`0.0..=1.0`) in seconds, used for fixed-scale timeline layout.
    pub display_duration_secs: f32,
    /// Formatted current playhead timecode.
    pub playhead_timecode: String,
    /// Evenly spaced SMPTE timecode labels along the top ruler (`00:00:00:00`, ...).
    pub ruler_ticks: Vec<String>,
    /// Whether the base magnetic video track is visible.
    pub base_track_visible: bool,
    /// Whether the base magnetic video track is locked.
    pub base_track_locked: bool,
    /// Whether the dedicated bottom audio track is locked.
    pub audio_track_locked: bool,
}

fn format_whole_seconds(ms: u64) -> String {
    let secs = (ms as f64 / 1000.0).round() as u64;
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Projects an [`EditorSession`] into a [`TimelineSnapshot`] with normalized fractions
/// aligned to whole-second ruler intervals.
#[must_use]
pub fn build_timeline_snapshot(session: &EditorSession) -> TimelineSnapshot {
    let timeline = session.timeline();
    let total_ms = timeline.total_duration_ms();
    let (display_ms, tick_step_ms) = timeline.ruler_scale_ms();
    let denom = display_ms.max(1) as f64;

    let placements = timeline.base_track.placements();
    let base_clips: Vec<TimelineClipDto> = timeline
        .base_track
        .clips()
        .iter()
        .zip(placements.iter())
        .enumerate()
        .map(|(idx, (clip, placement))| {
            let label = clip
                .source_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("Clip {}", idx + 1));

            TimelineClipDto {
                index: idx as i32,
                source_path: clip.source_path.clone(),
                in_ms: clip.in_ms(),
                raw_duration_ms: clip.raw_duration_ms(),
                source_total_ms: clip
                    .source_duration_ms()
                    .max(clip.in_ms().saturating_add(clip.raw_duration_ms())),
                volume: clip.volume.value(),
                label,
                duration_label: format_whole_seconds(placement.duration_ms()),
                speed_label: format!("{:.1}x", clip.speed.value()),
                muted: clip.muted,
                selected: session.selection().is_selected(clip.id),
                start_fraction: (placement.start_ms as f64 / denom) as f32,
                width_fraction: (placement.duration_ms() as f64 / denom) as f32,
            }
        })
        .collect();

    // Reverse bottom-to-top layers so the top-most visual layer (highest Z-order)
    // is rendered at the top of the UI timeline stack (RF07).
    let selected_ov = session.selected_overlay_id();
    let mut overlay_tracks = Vec::new();
    let mut viewport_overlays_top_down = Vec::new();
    for layer in timeline.overlay_layers_bottom_to_top().iter().rev() {
        for item in layer.items() {
            let ui_index = overlay_tracks.len() as i32;
            let is_selected = selected_ov == Some(item.id);
            let start_fraction = (item.start_ms as f64 / denom).clamp(0.0, 1.0) as f32;
            let width_fraction = (item.duration_ms() as f64 / denom).clamp(0.0, 1.0) as f32;
            let end_fraction = (item.end_ms() as f64 / denom).clamp(0.0, 1.0) as f32;

            let (item_label, kind, text, font_size, media_path) = match &item.content {
                OverlayContent::Text { text, font_size_px } => {
                    (text.clone(), 0, text.clone(), *font_size_px as f32, None)
                }
                OverlayContent::Image { source_path } => {
                    let name = source_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Imagem".to_owned());
                    (name.clone(), 1, name, 24.0, Some(source_path.clone()))
                }
                OverlayContent::PipVideo { source_path, .. } => {
                    let name = source_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "PiP".to_owned());
                    (name.clone(), 2, name, 14.0, Some(source_path.clone()))
                }
            };

            overlay_tracks.push(OverlayTrackDto {
                index: ui_index,
                layer_name: layer.name.clone(),
                item_label,
                kind,
                media_path: media_path.clone(),
                start_fraction,
                width_fraction,
                selected: is_selected,
                visible: layer.visible,
                locked: layer.locked,
            });

            viewport_overlays_top_down.push(ViewportOverlayDto {
                ui_index,
                kind,
                text,
                font_size,
                media_path,
                start_fraction,
                end_fraction,
                x_norm: item.position.x_norm(),
                y_norm: item.position.y_norm(),
                scale: item.position.scale(),
                rotation_deg: item.position.rotation_deg(),
                selected: is_selected,
                visible: layer.visible,
                locked: layer.locked,
            });
        }
    }
    // Reverse back to strict bottom-to-top order for Viewport Z-order rendering (RF07).
    viewport_overlays_top_down.reverse();
    let viewport_overlays = viewport_overlays_top_down;

    let selected_audio = session.selected_audio_clip_id();
    let audio_clips: Vec<AudioClipDto> = timeline
        .audio_track
        .clips()
        .iter()
        .enumerate()
        .map(|(idx, clip)| {
            let label = clip
                .source_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Áudio".to_owned());

            AudioClipDto {
                index: idx as i32,
                source_path: clip.source_path.clone(),
                source_start_ms: clip.source_start_ms,
                duration_ms: clip.duration_ms(),
                volume: clip.volume.value(),
                label,
                duration_label: format_whole_seconds(clip.duration_ms()),
                is_voiceover: clip.is_voiceover,
                muted: clip.muted,
                selected: selected_audio == Some(clip.id),
                start_fraction: (clip.start_ms as f64 / denom) as f32,
                width_fraction: (clip.duration_ms() as f64 / denom) as f32,
            }
        })
        .collect();

    let playhead_ms = session.playhead().as_u64();
    let playhead_fraction = if total_ms == 0 {
        0.0
    } else {
        (playhead_ms as f64 / denom).clamp(0.0, 1.0) as f32
    };
    let content_end_fraction = if total_ms == 0 {
        1.0
    } else {
        (total_ms as f64 / denom).clamp(0.0001, 1.0) as f32
    };

    // Compute aggregate selection span normalized to actual media duration (`total_ms`)
    // for the minimalist overview bar in the viewport player controls.
    let mut sel_min = f32::INFINITY;
    let mut sel_max = 0.0_f32;
    let mut has_sel = false;
    for c in &base_clips {
        if c.selected {
            has_sel = true;
            sel_min = sel_min.min(c.start_fraction);
            sel_max = sel_max.max(c.start_fraction + c.width_fraction);
        }
    }
    for o in &overlay_tracks {
        if o.selected {
            has_sel = true;
            sel_min = sel_min.min(o.start_fraction);
            sel_max = sel_max.max(o.start_fraction + o.width_fraction);
        }
    }
    for a in &audio_clips {
        if a.selected {
            has_sel = true;
            sel_min = sel_min.min(a.start_fraction);
            sel_max = sel_max.max(a.start_fraction + a.width_fraction);
        }
    }
    let (selection_start_fraction, selection_width_fraction) = if has_sel && total_ms > 0 {
        let start = (sel_min / content_end_fraction).clamp(0.0, 1.0);
        let end = (sel_max / content_end_fraction).clamp(start, 1.0);
        (start, (end - start).max(0.0))
    } else {
        (0.0, 0.0)
    };

    // Build exact whole-second SMPTE timecode ticks for the top ruler (e.g. 00:00:00:00, 00:00:02:00, ...)
    let num_ticks = display_ms / tick_step_ms.max(1);
    let ruler_ticks: Vec<String> = (0..=num_ticks)
        .map(|i| TimecodeMs::new(i * tick_step_ms).format_smpte(30))
        .collect();

    TimelineSnapshot {
        base_clips,
        overlay_tracks,
        viewport_overlays,
        audio_clips,
        playhead_fraction,
        content_end_fraction,
        selection_start_fraction,
        selection_width_fraction,
        total_duration_label: TimecodeMs::new(total_ms).format_smpte(30),
        display_duration_secs: (display_ms.max(1) as f64 / 1000.0) as f32,
        playhead_timecode: session.playhead().format_smpte(30),
        ruler_ticks,
        base_track_visible: timeline.base_track.visible,
        base_track_locked: timeline.base_track.locked,
        audio_track_locked: timeline.audio_track.locked,
    }
}
