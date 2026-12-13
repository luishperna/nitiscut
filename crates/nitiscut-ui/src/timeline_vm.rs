//! Decoupled ViewModel projecting [`EditorSession`] / [`Timeline`] into
//! Slint-ready Magnetic Timeline & Layer Stack structures (TASK-10, RF01, RF06–RF08).

use nitiscut_domain::{OverlayContent, TimecodeMs};
use nitiscut_editor::EditorSession;

/// Presentation DTO for a single clip on the magnetic base track.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineClipDto {
    /// Zero-based sequential index on the magnetic track.
    pub index: i32,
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
    /// Layer name.
    pub layer_name: String,
    /// Short summary label of the overlay item.
    pub item_label: String,
    /// Normalized start position (`0.0..=1.0`).
    pub start_fraction: f32,
    /// Normalized width (`0.0..=1.0`).
    pub width_fraction: f32,
}

/// Presentation DTO for a clip on the dedicated bottom audio/voiceover track (RF08, RF10).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioClipDto {
    /// Display filename/label.
    pub label: String,
    /// Formatted duration.
    pub duration_label: String,
    /// Whether recorded via live voiceover (RF10).
    pub is_voiceover: bool,
    /// Whether muted.
    pub muted: bool,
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
    /// Dedicated bottom audio/voiceover clips (RF08, RF10).
    pub audio_clips: Vec<AudioClipDto>,
    /// Normalized playhead position (`0.0..=1.0`).
    pub playhead_fraction: f32,
    /// Formatted total duration timecode.
    pub total_duration_label: String,
    /// Formatted current playhead timecode.
    pub playhead_timecode: String,
}

fn format_short_seconds(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}

/// Projects an [`EditorSession`] into a [`TimelineSnapshot`] with normalized fractions.
#[must_use]
pub fn build_timeline_snapshot(session: &EditorSession) -> TimelineSnapshot {
    let timeline = session.timeline();
    let total_ms = timeline.total_duration_ms();
    let denom = (total_ms.max(1)) as f64;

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
                label,
                duration_label: format_short_seconds(placement.duration_ms()),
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
    let mut overlay_tracks = Vec::new();
    for layer in timeline.overlay_layers_bottom_to_top().iter().rev() {
        for item in layer.items() {
            let item_label = match &item.content {
                OverlayContent::Text { text, .. } => format!("T: {text}"),
                OverlayContent::Image { source_path } => {
                    let name = source_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Imagem".to_owned());
                    format!("IMG: {name}")
                }
                OverlayContent::PipVideo { source_path, .. } => {
                    let name = source_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "PiP".to_owned());
                    format!("PiP: {name}")
                }
            };

            overlay_tracks.push(OverlayTrackDto {
                layer_name: layer.name.clone(),
                item_label,
                start_fraction: (item.start_ms as f64 / denom) as f32,
                width_fraction: (item.duration_ms() as f64 / denom) as f32,
            });
        }
    }

    let audio_clips: Vec<AudioClipDto> = timeline
        .audio_track
        .clips()
        .iter()
        .map(|clip| {
            let label = clip
                .source_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Áudio".to_owned());

            AudioClipDto {
                label,
                duration_label: format_short_seconds(clip.duration_ms()),
                is_voiceover: clip.is_voiceover,
                muted: clip.muted,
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

    TimelineSnapshot {
        base_clips,
        overlay_tracks,
        audio_clips,
        playhead_fraction,
        total_duration_label: TimecodeMs::new(total_ms).format_smpte(30),
        playhead_timecode: session.playhead().format_smpte(30),
    }
}
