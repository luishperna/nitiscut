//! Editor application service (`EditorSession`) orchestrating magnetic timeline edits,
//! contextual/batch operations (RF01, RF03–RF08, RF10), and Undo/Redo history.

use crate::error::EditorError;
use crate::selection::SelectionState;
use nitiscut_domain::{
    AspectRatio, AudioClip, AudioClipId, AutoEditPlan, AutoEditSummary, ClipId, CropFrame,
    DomainError, DomainEvent, LayerId, OverlayContent, OverlayId, OverlayItem, OverlayPosition,
    PlaybackSpeed, SourceClipWindow, TimecodeMs, Timeline, VideoClip, VolumeLevel,
};
use std::collections::{HashMap, HashSet};

const DEFAULT_MAX_HISTORY: usize = 100;

#[derive(Debug, Clone)]
struct EditorSnapshot {
    timeline: Timeline,
    selection: SelectionState,
    selected_overlay: Option<OverlayId>,
    selected_audio_clip: Option<AudioClipId>,
    playhead: TimecodeMs,
}

/// Captured style/transform properties for the Format Painter tool.
///
/// Only properties supported by the target element are applied (e.g. applying a
/// Take's brush onto a Text overlay copies shared position/scale/rotation).
#[derive(Debug, Clone)]
pub struct FormatBrush {
    pub norm_x: Option<f32>,
    pub norm_y: Option<f32>,
    pub scale: Option<f32>,
    pub rotation_deg: Option<f32>,
    pub speed: Option<PlaybackSpeed>,
    pub aspect_ratio: Option<AspectRatio>,
    pub volume: Option<VolumeLevel>,
    pub muted: Option<bool>,
    pub font_size_px: Option<u32>,
}

/// Stateful application service for Edit mode (`[ Editar ]`).
///
/// Pure Rust with zero dependency on UI, capture hardware, or FFmpeg.
#[derive(Debug)]
pub struct EditorSession {
    timeline: Timeline,
    selection: SelectionState,
    selection_anchor: Option<ClipId>,
    selected_overlay: Option<OverlayId>,
    selected_audio_clip: Option<AudioClipId>,
    playhead: TimecodeMs,
    undo_stack: Vec<EditorSnapshot>,
    redo_stack: Vec<EditorSnapshot>,
    max_history: usize,
    undo_batch_active: bool,
    undo_batch_pushed: bool,
    last_undo_tag: Option<String>,
    format_brush: Option<FormatBrush>,
}

impl Default for EditorSession {
    fn default() -> Self {
        Self::new(Timeline::new())
    }
}

impl EditorSession {
    /// Creates a new editing session wrapping an initial [`Timeline`].
    #[must_use]
    pub fn new(timeline: Timeline) -> Self {
        Self {
            timeline,
            selection: SelectionState::new(),
            selection_anchor: None,
            selected_overlay: None,
            selected_audio_clip: None,
            playhead: TimecodeMs::ZERO,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_history: DEFAULT_MAX_HISTORY,
            undo_batch_active: false,
            undo_batch_pushed: false,
            last_undo_tag: None,
            format_brush: None,
        }
    }

    /// Starts a grouped edit gesture (e.g. mouse drag or slider scrub) so all intermediate
    /// mutations produce a single Undo snapshot instead of flooding the history.
    pub fn begin_undo_batch(&mut self) {
        self.undo_batch_active = true;
        self.undo_batch_pushed = false;
    }

    /// Ends a grouped edit gesture started with [`Self::begin_undo_batch`].
    pub fn end_undo_batch(&mut self) {
        self.undo_batch_active = false;
        self.undo_batch_pushed = false;
    }

    /// Read-only access to the current [`Timeline`].
    #[must_use]
    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    /// Read-only access to the current [`SelectionState`].
    #[must_use]
    pub fn selection(&self) -> &SelectionState {
        &self.selection
    }

    /// Current playhead position on the timeline.
    #[must_use]
    pub const fn playhead(&self) -> TimecodeMs {
        self.playhead
    }

    /// Moves the playhead, clamping automatically to `[0, total_duration_ms]`.
    pub fn seek(&mut self, position: TimecodeMs) {
        let max_ms = self.timeline.total_duration_ms();
        self.playhead = TimecodeMs::new(position.as_u64().min(max_ms));
    }

    /// Steps the playhead forward or backward by `delta_frames` at `fps` (e.g. `±1` frame at 30fps),
    /// clamping cleanly to `[0, total_duration_ms]`.
    pub fn seek_frames(&mut self, delta_frames: i32, fps: u32) -> TimecodeMs {
        let rate = u64::from(fps.max(1));
        let cur_ms = self.playhead.as_u64();
        let cur_frame = (cur_ms.saturating_mul(rate)) / 1_000;
        let next_frame = (cur_frame as i64 + i64::from(delta_frames)).max(0) as u64;
        let target_ms = if next_frame == 0 {
            0
        } else {
            (next_frame.saturating_mul(1_000).saturating_add(rate - 1)) / rate
        };
        self.seek(TimecodeMs::new(target_ms));
        self.playhead
    }

    /// Jumps the playhead to the start of the previous take (clip) on the base track.
    ///
    /// If the playhead is mid-way through a take, jumps to the start of the current take;
    /// if already at a take boundary, jumps to the start of the preceding take (or `0`).
    pub fn seek_previous_take(&mut self) -> TimecodeMs {
        let current_ms = self.playhead.as_u64();
        let target_ms = self
            .timeline
            .base_track
            .placements()
            .into_iter()
            .rev()
            .find(|p| p.start_ms < current_ms)
            .map_or(0, |p| p.start_ms);
        self.seek(TimecodeMs::new(target_ms));
        self.playhead
    }

    /// Jumps the playhead to the start of the next take (clip) on the base track,
    /// or to the end of the timeline if already on the last take.
    pub fn seek_next_take(&mut self) -> TimecodeMs {
        let current_ms = self.playhead.as_u64();
        let total_ms = self.timeline.total_duration_ms();
        let target_ms = self
            .timeline
            .base_track
            .placements()
            .into_iter()
            .find(|p| p.start_ms > current_ms)
            .map_or(total_ms, |p| p.start_ms);
        self.seek(TimecodeMs::new(target_ms));
        self.playhead
    }

    /// Returns `true` if an undo step is available.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Returns `true` if a redo step is available.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Appends a recorded `.mp4` clip to the magnetic base track (RF01, RF06).
    pub fn append_video_clip(&mut self, clip: VideoClip) -> ClipId {
        self.push_undo_snapshot();
        let id = self.timeline.base_track.append_clip(clip);
        if !self.timeline.base_track.locked {
            self.selection.select_single(id);
        }
        tracing::debug!(?id, "appended video clip to magnetic base track");
        id
    }

    /// Selects a single clip for contextual inspection (RF03).
    pub fn select_clip(&mut self, id: ClipId) -> Result<(), EditorError> {
        if self.timeline.base_track.locked {
            return Ok(());
        }
        if self.timeline.base_track.clip(id).is_none() {
            return Err(EditorError::Domain(DomainError::ClipNotFound(id)));
        }
        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.selection.select_single(id);
        self.selection_anchor = Some(id);
        Ok(())
    }

    /// Toggles selection state for a clip (`Ctrl+Click`).
    pub fn toggle_clip_selection(&mut self, id: ClipId) -> Result<(), EditorError> {
        if self.timeline.base_track.locked {
            return Ok(());
        }
        if self.timeline.base_track.clip(id).is_none() {
            return Err(EditorError::Domain(DomainError::ClipNotFound(id)));
        }
        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.selection.toggle(id);
        self.selection_anchor = Some(id);
        Ok(())
    }

    /// Selects a contiguous range of clips between the last anchor clip and `to_index` (`Shift+Click`).
    pub fn select_clip_range(&mut self, to_index: usize) -> Result<usize, EditorError> {
        if self.timeline.base_track.locked {
            return Ok(0);
        }
        let clips = self.timeline.base_track.clips();
        if to_index >= clips.len() {
            return Ok(0);
        }
        let anchor_index = self
            .selection_anchor
            .and_then(|aid| clips.iter().position(|c| c.id == aid))
            .or_else(|| clips.iter().position(|c| self.selection.is_selected(c.id)))
            .unwrap_or(to_index);
        let start = anchor_index.min(to_index);
        let end = anchor_index.max(to_index);
        let ids: Vec<ClipId> = clips[start..=end].iter().map(|c| c.id).collect();
        let count = ids.len();
        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.selection.select_all(ids);
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(clips[anchor_index].id);
        }
        Ok(count)
    }

    /// Selects all clips on the magnetic base track simultaneously (`Ctrl+A`, RF04).
    pub fn select_all_clips(&mut self) -> usize {
        if self.timeline.base_track.locked {
            return 0;
        }
        let all_ids: Vec<ClipId> = self
            .timeline
            .base_track
            .clips()
            .iter()
            .map(|c| c.id)
            .collect();
        let count = all_ids.len();
        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.selection.select_all(all_ids);
        count
    }

    /// Clears the current clip, overlay, and audio clip selection.
    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.selection_anchor = None;
        self.selected_overlay = None;
        self.selected_audio_clip = None;
    }

    /// Returns the currently selected base-track video clips in timeline order.
    #[must_use]
    pub fn selected_clips_in_order(&self) -> Vec<VideoClip> {
        self.timeline
            .base_track
            .clips()
            .iter()
            .filter(|c| self.selection.is_selected(c.id))
            .cloned()
            .collect()
    }

    /// Attempts an instant lossless in-memory merge when 2+ selected clips are contiguous on
    /// the timeline and belong to the exact same source `.mp4` with matching clip settings.
    ///
    /// Returns `Ok(Some(merged_id))` when merged immediately, or `Ok(None)` when the selected
    /// clips come from different files / non-contiguous segments and require FFmpeg concatenation.
    pub fn try_merge_selected_clips_in_memory(&mut self) -> Result<Option<ClipId>, EditorError> {
        if self.timeline.base_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let clips = self.timeline.base_track.clips();
        let selected_indices: Vec<usize> = clips
            .iter()
            .enumerate()
            .filter_map(|(i, c)| self.selection.is_selected(c.id).then_some(i))
            .collect();
        if selected_indices.len() < 2 {
            return Err(EditorError::NoClipsSelected);
        }
        let contiguous_on_timeline = selected_indices.windows(2).all(|w| w[0] + 1 == w[1]);
        if !contiguous_on_timeline {
            return Ok(None);
        }
        let refs: Vec<&VideoClip> = selected_indices.iter().map(|&i| &clips[i]).collect();
        let Some(merged) = VideoClip::try_merge_contiguous(&refs) else {
            return Ok(None);
        };
        let ids: Vec<ClipId> = refs.iter().map(|c| c.id).collect();
        let new_id = self.replace_clips_with_merged(&ids, merged)?;
        Ok(Some(new_id))
    }

    /// Atomically replaces `replaced_ids` with a single `merged_clip` (with Undo/Redo support)
    /// and selects the resulting merged clip.
    pub fn replace_clips_with_merged(
        &mut self,
        replaced_ids: &[ClipId],
        merged_clip: VideoClip,
    ) -> Result<ClipId, EditorError> {
        if self.timeline.base_track.locked {
            return Err(EditorError::TrackLocked);
        }
        if replaced_ids.len() < 2 {
            return Err(EditorError::NoClipsSelected);
        }
        self.push_undo_snapshot();
        let new_id = self
            .timeline
            .base_track
            .replace_clips_with(replaced_ids, merged_clip)?;
        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.selection.select_single(new_id);
        self.selection_anchor = Some(new_id);
        let max_ms = self.timeline.total_duration_ms();
        if self.playhead.as_u64() > max_ms {
            self.playhead = TimecodeMs::new(max_ms);
        }
        Ok(new_id)
    }

    /// Returns the currently selected audio clip ID, if any.
    #[must_use]
    pub const fn selected_audio_clip_id(&self) -> Option<AudioClipId> {
        self.selected_audio_clip
    }

    /// Returns the currently selected audio clip, if any.
    #[must_use]
    pub fn selected_audio_clip(&self) -> Option<&AudioClip> {
        let id = self.selected_audio_clip?;
        self.timeline
            .audio_track
            .clips()
            .iter()
            .find(|c| c.id == id)
    }

    /// Selects an audio clip by its 0-based index on the dedicated audio track,
    /// clearing base video clip and overlay selection.
    pub fn select_audio_clip_at(&mut self, index: usize) -> Result<AudioClipId, EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(id) = self.timeline.audio_track.clips().get(index).map(|c| c.id) else {
            return Err(EditorError::NoClipsSelected);
        };
        self.selection.clear();
        self.selection_anchor = None;
        self.selected_overlay = None;
        self.selected_audio_clip = Some(id);
        Ok(id)
    }

    /// Moves an audio clip on the dedicated audio track to a new timeline start timestamp.
    pub fn move_audio_clip(&mut self, index: usize, new_start_ms: u64) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(id) = self.timeline.audio_track.clips().get(index).map(|c| c.id) else {
            return Err(EditorError::NoClipsSelected);
        };
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.start_ms = new_start_ms;
        }
        Ok(())
    }

    /// Trims or extends the left edge of an audio clip by `delta_ms`.
    pub fn trim_audio_clip_start(
        &mut self,
        index: usize,
        delta_ms: i64,
    ) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(id) = self.timeline.audio_track.clips().get(index).map(|c| c.id) else {
            return Err(EditorError::NoClipsSelected);
        };
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.trim_start_by_delta(delta_ms);
        }
        Ok(())
    }

    /// Trims or extends the right edge of an audio clip by `delta_ms`.
    pub fn trim_audio_clip_end(&mut self, index: usize, delta_ms: i64) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(id) = self.timeline.audio_track.clips().get(index).map(|c| c.id) else {
            return Err(EditorError::NoClipsSelected);
        };
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.trim_end_by_delta(delta_ms);
        }
        Ok(())
    }

    /// Trims or extends the left edge of an audio clip to an absolute timestamp (`target_start_ms`),
    /// avoiding incremental pointer-delta oscillation during continuous edge drags.
    pub fn trim_audio_clip_start_to(
        &mut self,
        index: usize,
        target_start_ms: u64,
    ) -> Result<bool, EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some((id, prev_start, prev_dur)) = self
            .timeline
            .audio_track
            .clips()
            .get(index)
            .map(|c| (c.id, c.start_ms, c.duration_ms()))
        else {
            return Err(EditorError::NoClipsSelected);
        };
        let mut preview = self.timeline.audio_track.clips()[index].clone();
        preview.trim_start_to(target_start_ms);
        if preview.start_ms == prev_start && preview.duration_ms() == prev_dur {
            return Ok(false);
        }
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.trim_start_to(target_start_ms);
        }
        Ok(true)
    }

    /// Trims or extends the right edge of an audio clip to an absolute timestamp (`target_end_ms`),
    /// avoiding incremental pointer-delta oscillation during continuous edge drags.
    pub fn trim_audio_clip_end_to(
        &mut self,
        index: usize,
        target_end_ms: u64,
    ) -> Result<bool, EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some((id, prev_dur)) = self
            .timeline
            .audio_track
            .clips()
            .get(index)
            .map(|c| (c.id, c.duration_ms()))
        else {
            return Err(EditorError::NoClipsSelected);
        };
        let mut preview = self.timeline.audio_track.clips()[index].clone();
        preview.trim_end_to(target_end_ms);
        if preview.duration_ms() == prev_dur {
            return Ok(false);
        }
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.trim_end_to(target_end_ms);
        }
        Ok(true)
    }

    /// Splits the currently selected audio clip (or, if the playhead moved past it onto another
    /// audio clip, the clip under the playhead) at the playhead position, selecting the left
    /// (preceding) half so intro trims and two-point cuts can be deleted immediately.
    pub fn split_selected_audio_at_playhead(
        &mut self,
    ) -> Result<(AudioClipId, AudioClipId), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(selected_id) = self.selected_audio_clip else {
            return Err(EditorError::NoClipsSelected);
        };
        let split_ms = self.playhead.as_u64();
        let target_id = self
            .timeline
            .audio_track
            .clips()
            .iter()
            .find(|c| c.id == selected_id && split_ms > c.start_ms && split_ms < c.end_ms())
            .or_else(|| {
                self.timeline
                    .audio_track
                    .clips()
                    .iter()
                    .find(|c| split_ms > c.start_ms && split_ms < c.end_ms())
            })
            .map_or(selected_id, |c| c.id);

        let mut candidate = self.timeline.clone();
        let (left_id, right_id) = candidate.audio_track.split_clip(target_id, split_ms)?;
        self.push_undo_snapshot();
        self.timeline = candidate;
        self.selected_audio_clip = Some(left_id);
        Ok((left_id, right_id))
    }

    /// Splits whichever unlocked audio clip currently spans the playhead (used as a fallback
    /// when splitting at the exact end of the video where no base clip interior exists).
    ///
    /// When splitting at or beyond the end of the base video track, selects the right-hand
    /// trailing piece so the user can press `Delete` immediately to discard excess music.
    pub fn split_audio_under_playhead(
        &mut self,
    ) -> Result<(AudioClipId, AudioClipId), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let split_ms = self.playhead.as_u64();
        let Some(target_id) = self
            .timeline
            .audio_track
            .clips()
            .iter()
            .find(|c| split_ms > c.start_ms && split_ms < c.end_ms())
            .map(|c| c.id)
        else {
            return Err(EditorError::NoClipsSelected);
        };

        let video_end_ms = self.timeline.base_track.total_duration_ms();
        let mut candidate = self.timeline.clone();
        let (left_id, right_id) = candidate.audio_track.split_clip(target_id, split_ms)?;
        self.push_undo_snapshot();
        self.timeline = candidate;
        self.selection.clear();
        self.selected_overlay = None;
        self.selected_audio_clip = Some(if video_end_ms > 0 && split_ms >= video_end_ms {
            right_id
        } else {
            left_id
        });
        Ok((left_id, right_id))
    }

    /// Sets mute state on the currently selected audio clip.
    pub fn set_selected_audio_muted(&mut self, muted: bool) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(id) = self.selected_audio_clip else {
            return Err(EditorError::NoClipsSelected);
        };
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.muted = muted;
        }
        Ok(())
    }

    /// Sets volume level on the currently selected audio clip.
    pub fn set_selected_audio_volume(&mut self, volume: VolumeLevel) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(id) = self.selected_audio_clip else {
            return Err(EditorError::NoClipsSelected);
        };
        self.push_coalesced_undo_snapshot("audio_volume");
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.volume = volume;
        }
        Ok(())
    }

    /// Removes the currently selected audio clip with Undo support.
    pub fn remove_selected_audio_clip(&mut self) -> Result<AudioClip, EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(id) = self.selected_audio_clip else {
            return Err(EditorError::NoClipsSelected);
        };
        let removed = self.remove_audio_clip(id)?;
        self.selected_audio_clip = None;
        Ok(removed)
    }

    /// Returns the currently selected overlay ID, if any.
    #[must_use]
    pub const fn selected_overlay_id(&self) -> Option<OverlayId> {
        self.selected_overlay
    }

    /// Returns `(layer_name, &OverlayItem)` for the currently selected overlay, if any.
    #[must_use]
    pub fn selected_overlay(&self) -> Option<(&str, &OverlayItem)> {
        self.selected_overlay
            .and_then(|id| self.timeline.overlay_item(id))
    }

    /// Selects an overlay item for contextual inspection and clears base clip selection.
    pub fn select_overlay(&mut self, id: OverlayId) -> Result<(), EditorError> {
        if self.timeline.is_overlay_locked(id) {
            return Ok(());
        }
        if self.timeline.overlay_item(id).is_none() {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        }
        self.selection.clear();
        self.selected_audio_clip = None;
        self.selected_overlay = Some(id);
        Ok(())
    }

    /// Toggles visibility of the base video track in preview.
    pub fn toggle_base_track_visible(&mut self) {
        self.timeline.base_track.visible = !self.timeline.base_track.visible;
    }

    /// Toggles lock state of the base video track (prevents selecting/editing/splitting/deleting).
    pub fn toggle_base_track_locked(&mut self) {
        self.timeline.base_track.locked = !self.timeline.base_track.locked;
        if self.timeline.base_track.locked {
            self.selection.clear();
        }
    }

    /// Toggles visibility of an overlay layer by its top-to-bottom UI index.
    pub fn toggle_overlay_layer_visible(&mut self, ui_index: usize) {
        let Some(id) = self.overlay_id_at_ui_index(ui_index) else {
            return;
        };
        for layer in self.timeline.overlay_layers_bottom_to_top_mut() {
            if layer.items().iter().any(|item| item.id == id) {
                layer.visible = !layer.visible;
                break;
            }
        }
    }

    /// Toggles lock state of an overlay layer by its top-to-bottom UI index.
    pub fn toggle_overlay_layer_locked(&mut self, ui_index: usize) {
        let Some(id) = self.overlay_id_at_ui_index(ui_index) else {
            return;
        };
        for layer in self.timeline.overlay_layers_bottom_to_top_mut() {
            if layer.items().iter().any(|item| item.id == id) {
                layer.locked = !layer.locked;
                if layer.locked && self.selected_overlay == Some(id) {
                    self.selected_overlay = None;
                }
                break;
            }
        }
    }

    /// Toggles lock state of the dedicated bottom audio track.
    pub fn toggle_audio_track_locked(&mut self) {
        self.timeline.audio_track.locked = !self.timeline.audio_track.locked;
        if self.timeline.audio_track.locked {
            self.selected_audio_clip = None;
        }
    }

    /// Resolves an overlay ID from its top-to-bottom UI display index (matching `TimelineSnapshot::overlay_tracks`).
    #[must_use]
    pub fn overlay_id_at_ui_index(&self, ui_index: usize) -> Option<OverlayId> {
        self.timeline
            .overlay_layers_bottom_to_top()
            .iter()
            .rev()
            .flat_map(|layer| layer.items().iter())
            .nth(ui_index)
            .map(|item| item.id)
    }

    /// Moves an overlay item's start timestamp on the timeline (used for drag-and-drop).
    pub fn move_overlay(&mut self, id: OverlayId, start_ms: u64) -> Result<(), EditorError> {
        if self.timeline.is_overlay_locked(id) {
            return Ok(());
        }
        if self.timeline.overlay_item(id).is_none() {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        }
        self.push_undo_snapshot();
        if let Some(item) = self.timeline.overlay_item_mut(id) {
            item.start_ms = start_ms;
        }
        Ok(())
    }

    /// Trims or extends the left edge (`start_ms` + `duration_ms`) of an overlay on the timeline.
    pub fn trim_overlay_start(&mut self, id: OverlayId, delta_ms: i64) -> Result<(), EditorError> {
        if self.timeline.is_overlay_locked(id) || delta_ms == 0 {
            return Ok(());
        }
        let Some((_, current)) = self.timeline.overlay_item(id) else {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        };
        let end_ms = current.end_ms();
        let new_start = if delta_ms >= 0 {
            current.start_ms.saturating_add(delta_ms as u64)
        } else {
            current.start_ms.saturating_sub(delta_ms.unsigned_abs())
        };
        let clamped_start = new_start.min(end_ms.saturating_sub(250));
        let new_dur = end_ms.saturating_sub(clamped_start).max(250);
        if clamped_start == current.start_ms && new_dur == current.duration_ms() {
            return Ok(());
        }
        self.push_undo_snapshot();
        if let Some(item) = self.timeline.overlay_item_mut(id) {
            item.start_ms = clamped_start;
            let _ = item.set_duration_ms(new_dur);
        }
        Ok(())
    }

    /// Trims or extends the right edge (`duration_ms`) of an overlay on the timeline.
    pub fn trim_overlay_end(&mut self, id: OverlayId, delta_ms: i64) -> Result<(), EditorError> {
        if self.timeline.is_overlay_locked(id) || delta_ms == 0 {
            return Ok(());
        }
        let Some((_, current)) = self.timeline.overlay_item(id) else {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        };
        let cur_dur = current.duration_ms();
        let new_dur = if delta_ms >= 0 {
            cur_dur.saturating_add(delta_ms as u64)
        } else {
            cur_dur.saturating_sub(delta_ms.unsigned_abs())
        }
        .max(250);
        if new_dur == cur_dur {
            return Ok(());
        }
        self.push_undo_snapshot();
        if let Some(item) = self.timeline.overlay_item_mut(id) {
            let _ = item.set_duration_ms(new_dur);
        }
        Ok(())
    }

    /// Updates the duration (ms) of the currently selected overlay.
    pub fn set_selected_overlay_duration(&mut self, duration_ms: u64) -> Result<(), EditorError> {
        let id = self.selected_overlay.ok_or(EditorError::NoClipsSelected)?;
        if self.timeline.is_overlay_locked(id) {
            return Ok(());
        }
        if self.timeline.overlay_item(id).is_none() {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        }
        self.push_undo_snapshot();
        if let Some(item) = self.timeline.overlay_item_mut(id) {
            item.set_duration_ms(duration_ms)?;
        }
        Ok(())
    }

    /// Updates the text string of the currently selected Text overlay.
    pub fn set_selected_overlay_text(&mut self, text: String) -> Result<(), EditorError> {
        let id = self.selected_overlay.ok_or(EditorError::NoClipsSelected)?;
        if self.timeline.is_overlay_locked(id) {
            return Ok(());
        }
        if self.timeline.overlay_item(id).is_none() {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        }
        self.push_coalesced_undo_snapshot(&format!("overlay_text:{id:?}"));
        if let Some(item) = self.timeline.overlay_item_mut(id) {
            if let OverlayContent::Text { text: current, .. } = &mut item.content {
                *current = text;
            }
        }
        Ok(())
    }

    /// Updates the font size (px) of the currently selected Text overlay.
    pub fn set_selected_overlay_font_size(&mut self, font_size_px: u32) -> Result<(), EditorError> {
        let id = self.selected_overlay.ok_or(EditorError::NoClipsSelected)?;
        if self.timeline.is_overlay_locked(id) {
            return Ok(());
        }
        if self.timeline.overlay_item(id).is_none() {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        }
        self.push_undo_snapshot();
        if let Some(item) = self.timeline.overlay_item_mut(id) {
            if let OverlayContent::Text {
                font_size_px: current,
                ..
            } = &mut item.content
            {
                *current = font_size_px.clamp(12, 160);
            }
        }
        Ok(())
    }

    /// Updates the normalized position and scale of the currently selected overlay.
    pub fn set_selected_overlay_position(
        &mut self,
        position: OverlayPosition,
    ) -> Result<(), EditorError> {
        let id = self.selected_overlay.ok_or(EditorError::NoClipsSelected)?;
        if self.timeline.is_overlay_locked(id) {
            return Ok(());
        }
        if self.timeline.overlay_item(id).is_none() {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(id)));
        }
        self.push_undo_snapshot();
        if let Some(item) = self.timeline.overlay_item_mut(id) {
            item.position = position;
        }
        Ok(())
    }

    /// Splits the currently selected overlay item (or, if the playhead moved past it onto another
    /// unlocked overlay, the topmost unlocked overlay under the playhead) at the playhead position,
    /// placing the right-hand half on a new layer and selecting the left (preceding) half so
    /// intro trims and two-point cuts can be deleted immediately.
    pub fn split_selected_overlay_at_playhead(
        &mut self,
    ) -> Result<(OverlayId, OverlayId), EditorError> {
        let Some(selected_id) = self.selected_overlay else {
            return Err(EditorError::NoClipsSelected);
        };
        if self.timeline.is_overlay_locked(selected_id) {
            return Err(EditorError::TrackLocked);
        }
        let split_ms = self.playhead.as_u64();
        let target_id = match self.timeline.overlay_item(selected_id) {
            Some((_, item)) if split_ms > item.start_ms && split_ms < item.end_ms() => selected_id,
            _ => self
                .timeline
                .overlay_layers_bottom_to_top()
                .iter()
                .rev()
                .filter(|layer| !layer.locked)
                .flat_map(|layer| layer.items().iter())
                .find(|item| split_ms > item.start_ms && split_ms < item.end_ms())
                .map_or(selected_id, |item| item.id),
        };
        if self.timeline.is_overlay_locked(target_id) {
            return Err(EditorError::TrackLocked);
        }
        let Some((layer_name, item)) = self.timeline.overlay_item(target_id) else {
            return Err(EditorError::Domain(DomainError::OverlayNotFound(target_id)));
        };
        let layer_name_owned = layer_name.to_owned();
        let (left, right) = item.split_at(split_ms)?;
        let left_id = left.id;
        let right_id = right.id;

        self.push_undo_snapshot();
        if let Some(existing) = self.timeline.overlay_item_mut(target_id) {
            *existing = left;
        }
        let _ = self
            .timeline
            .add_overlay_on_new_layer(format!("{layer_name_owned} (2)"), right);
        self.selected_overlay = Some(left_id);
        Ok((left_id, right_id))
    }

    /// Removes the currently selected overlay item (and prunes its empty layer).
    pub fn remove_selected_overlay(&mut self) -> Result<OverlayItem, EditorError> {
        let id = self.selected_overlay.ok_or(EditorError::NoClipsSelected)?;
        if self.timeline.is_overlay_locked(id) {
            return Err(EditorError::NoClipsSelected);
        }
        let removed = self.remove_overlay(id)?;
        self.selected_overlay = None;
        Ok(removed)
    }

    /// Splits the clip under the current playhead without creating gaps (RF01, RF05),
    /// selecting the left (preceding) clip so intro trims and two-point segment cuts can be
    /// deleted immediately.
    pub fn split_at_playhead(&mut self) -> Result<DomainEvent, EditorError> {
        if self.timeline.base_track.locked {
            return Err(EditorError::NoClipsSelected);
        }
        let mut candidate = self.timeline.clone();
        let (original_id, left_id, right_id) = candidate
            .base_track
            .split_at_timeline_ms(self.playhead.as_u64())?;

        self.push_undo_snapshot();
        self.timeline = candidate;
        self.selection.select_single(left_id);

        tracing::debug!(?original_id, ?left_id, ?right_id, "split clip at playhead");
        Ok(DomainEvent::ClipSplit {
            original_id,
            left_id,
            right_id,
        })
    }

    /// Deletes all currently selected clips and closes gaps magnetically (RF01, RF03, RF04, RF05).
    ///
    /// Moves the playhead to the cut point where the first deleted clip started (i.e. the start
    /// of the next take after magnetic ripple, or the new end of the timeline if the last take
    /// was removed) so the editor never loses their place.
    pub fn delete_selected_clips(&mut self) -> Result<DomainEvent, EditorError> {
        if self.timeline.base_track.locked || self.selection.is_empty() {
            return Err(EditorError::NoClipsSelected);
        }

        let ids = self.selection.clip_ids();
        let first_deleted_start_ms = self
            .timeline
            .base_track
            .placements()
            .into_iter()
            .find(|p| ids.contains(&p.clip_id))
            .map(|p| p.start_ms);

        self.push_undo_snapshot();
        self.timeline.base_track.remove_clips(&ids);
        self.selection.clear();
        if let Some(start_ms) = first_deleted_start_ms {
            self.playhead = TimecodeMs::new(start_ms);
        }
        self.clamp_playhead();

        tracing::debug!(
            count = ids.len(),
            playhead_ms = self.playhead.as_u64(),
            "deleted selected clips with magnetic ripple"
        );
        Ok(DomainEvent::ClipsDeleted { deleted_ids: ids })
    }

    /// Reorders a clip on the magnetic base track without leaving gaps (RF01).
    pub fn move_clip(&mut self, from_index: usize, to_index: usize) -> Result<(), EditorError> {
        if self.timeline.base_track.locked || from_index == to_index {
            return Ok(());
        }
        let mut candidate = self.timeline.clone();
        candidate.base_track.move_clip(from_index, to_index)?;
        self.push_undo_snapshot();
        self.timeline = candidate;
        Ok(())
    }

    /// Trims or extends the left edge (`in_ms`) of a base track clip (RF01 auto-ripple).
    pub fn trim_clip_start(&mut self, index: usize, delta_eff_ms: i64) -> Result<(), EditorError> {
        if self.timeline.base_track.locked || delta_eff_ms == 0 {
            return Ok(());
        }
        if self.timeline.base_track.clips().get(index).is_none() {
            return Ok(());
        }
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.base_track.clips_mut().get_mut(index) {
            clip.trim_in_by_effective_delta(delta_eff_ms);
        }
        self.clamp_playhead();
        Ok(())
    }

    /// Trims or extends the right edge (`out_ms`) of a base track clip (RF01 auto-ripple).
    pub fn trim_clip_end(&mut self, index: usize, delta_eff_ms: i64) -> Result<(), EditorError> {
        if self.timeline.base_track.locked || delta_eff_ms == 0 {
            return Ok(());
        }
        if self.timeline.base_track.clips().get(index).is_none() {
            return Ok(());
        }
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.base_track.clips_mut().get_mut(index) {
            clip.trim_out_by_effective_delta(delta_eff_ms);
        }
        self.clamp_playhead();
        Ok(())
    }

    /// Applies playback speed (`0.5x`–`4.0x`) to the selected clip(s) (RF03, RF04, RF05).
    pub fn set_selected_speed(&mut self, speed: PlaybackSpeed) -> Result<usize, EditorError> {
        self.mutate_selected_clips(|clip| clip.speed = speed)
    }

    /// Applies zoom/pan/aspect-ratio framing to the selected clip(s) (RF03, RF04, RF05).
    pub fn set_selected_crop(&mut self, crop: CropFrame) -> Result<usize, EditorError> {
        self.mutate_selected_clips(|clip| clip.crop = crop)
    }

    /// Applies an aspect ratio (`16:9` or `9:16`) across all base video clips while preserving
    /// each clip's individual zoom and pan settings.
    pub fn set_all_clips_aspect_ratio(
        &mut self,
        aspect: AspectRatio,
    ) -> Result<usize, EditorError> {
        if self.timeline.base_track.locked {
            return Err(EditorError::TrackLocked);
        }
        if self.timeline.base_track.is_empty() {
            return Ok(0);
        }
        self.push_undo_snapshot();
        let mut updated = 0;
        for clip in self.timeline.base_track.clips_mut() {
            if let Ok(next_crop) = CropFrame::new(
                clip.crop.zoom(),
                clip.crop.pan_x(),
                clip.crop.pan_y(),
                aspect,
            )
            .and_then(|c| c.with_rotation(clip.crop.rotation_deg()))
            {
                clip.crop = next_crop;
                updated += 1;
            }
        }
        Ok(updated)
    }

    /// Applies audio volume level to the selected clip(s) (RF03, RF04, RF05).
    pub fn set_selected_volume(&mut self, volume: VolumeLevel) -> Result<usize, EditorError> {
        self.mutate_selected_clips(|clip| clip.volume = volume)
    }

    /// Mutes or unmutes the selected clip(s) (RF03, RF04, RF05).
    pub fn set_selected_muted(&mut self, muted: bool) -> Result<usize, EditorError> {
        self.mutate_selected_clips(|clip| clip.muted = muted)
    }

    /// Adds an overlay (Text, Image, or PiP Video) onto a new top-most layer above the base
    /// video track (RF05, RF06, RF07).
    pub fn add_overlay_on_new_layer(
        &mut self,
        layer_name: impl Into<String>,
        item: OverlayItem,
    ) -> DomainEvent {
        self.push_undo_snapshot();
        let (layer_id, overlay_id) = self.timeline.add_overlay_on_new_layer(layer_name, item);
        tracing::debug!(?layer_id, ?overlay_id, "added overlay on new upper layer");
        DomainEvent::OverlayAdded {
            layer_id,
            overlay_id,
        }
    }

    /// Reorders an overlay layer in the strict bottom-to-top rendering stack (RF07).
    pub fn reorder_overlay_layer(
        &mut self,
        from_index: usize,
        to_index: usize,
    ) -> Result<(), EditorError> {
        let layers = self.timeline.overlay_layers_bottom_to_top();
        if layers.get(from_index).is_some_and(|l| l.locked)
            || layers.get(to_index).is_some_and(|l| l.locked)
        {
            return Err(EditorError::TrackLocked);
        }
        let mut candidate = self.timeline.clone();
        candidate.move_overlay_layer(from_index, to_index)?;
        self.push_undo_snapshot();
        self.timeline = candidate;
        Ok(())
    }

    /// Removes an overlay item by ID (pruning empty layers automatically).
    pub fn remove_overlay(&mut self, overlay_id: OverlayId) -> Result<OverlayItem, EditorError> {
        if self.timeline.is_overlay_locked(overlay_id) {
            return Err(EditorError::TrackLocked);
        }
        let mut candidate = self.timeline.clone();
        let removed = candidate.remove_overlay(overlay_id)?;
        self.push_undo_snapshot();
        self.timeline = candidate;
        self.clamp_playhead();
        Ok(removed)
    }

    /// Attaches an external audio clip or recorded voiceover to the dedicated bottom audio track
    /// (RF08, RF10).
    pub fn attach_audio_clip(&mut self, clip: AudioClip) -> (AudioClipId, Option<DomainEvent>) {
        self.push_undo_snapshot();
        let start_ms = clip.start_ms;
        let duration_ms = clip.duration_ms();
        let is_voiceover = clip.is_voiceover;
        let id = self.timeline.audio_track.add_clip(clip);

        let event = if is_voiceover {
            Some(DomainEvent::VoiceoverAttached {
                audio_clip_id: id,
                start_ms,
                duration_ms,
            })
        } else {
            None
        };

        (id, event)
    }

    /// Removes an audio clip from the dedicated bottom audio track (RF08).
    pub fn remove_audio_clip(&mut self, id: AudioClipId) -> Result<AudioClip, EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let mut candidate = self.timeline.clone();
        let removed = candidate.audio_track.remove_clip(id)?;
        self.push_undo_snapshot();
        self.timeline = candidate;
        self.clamp_playhead();
        Ok(removed)
    }

    /// Updates mute state on a specific clip in the dedicated audio track (RF08).
    pub fn set_audio_clip_muted(
        &mut self,
        id: AudioClipId,
        muted: bool,
    ) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        if self.timeline.audio_track.clip_mut(id).is_none() {
            return Err(EditorError::Domain(DomainError::AudioClipNotFound(id)));
        }
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.muted = muted;
        }
        Ok(())
    }

    /// Updates volume level on a specific clip in the dedicated audio track (RF08).
    pub fn set_audio_clip_volume(
        &mut self,
        id: AudioClipId,
        volume: VolumeLevel,
    ) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        if self.timeline.audio_track.clip_mut(id).is_none() {
            return Err(EditorError::Domain(DomainError::AudioClipNotFound(id)));
        }
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(id) {
            clip.volume = volume;
        }
        Ok(())
    }

    /// Reverts the last editing action.
    pub fn undo(&mut self) -> Result<(), EditorError> {
        let prev = self.undo_stack.pop().ok_or(EditorError::NothingToUndo)?;
        self.last_undo_tag = None;
        self.undo_batch_active = false;
        self.undo_batch_pushed = false;
        let current = self.capture_snapshot();
        self.redo_stack.push(current);
        self.restore_snapshot(prev);
        Ok(())
    }

    /// Reapplies the last undone editing action.
    pub fn redo(&mut self) -> Result<(), EditorError> {
        let next = self.redo_stack.pop().ok_or(EditorError::NothingToRedo)?;
        self.last_undo_tag = None;
        self.undo_batch_active = false;
        self.undo_batch_pushed = false;
        let current = self.capture_snapshot();
        self.undo_stack.push(current);
        self.restore_snapshot(next);
        Ok(())
    }

    /// Returns the IDs of all overlay layers in strict bottom-to-top order (RF07).
    #[must_use]
    pub fn overlay_layer_ids(&self) -> Vec<LayerId> {
        self.timeline
            .overlay_layers_bottom_to_top()
            .iter()
            .map(|l| l.id)
            .collect()
    }

    fn mutate_selected_clips(
        &mut self,
        mut apply: impl FnMut(&mut VideoClip),
    ) -> Result<usize, EditorError> {
        if self.timeline.base_track.locked {
            return Err(EditorError::TrackLocked);
        }
        if self.selection.is_empty() {
            return Err(EditorError::NoClipsSelected);
        }

        let selected_ids: HashSet<ClipId> = self.selection.clip_ids().into_iter().collect();
        self.push_undo_snapshot();

        let mut updated = 0_usize;
        for clip in self.timeline.base_track.clips_mut() {
            if selected_ids.contains(&clip.id) {
                apply(clip);
                updated += 1;
            }
        }

        self.clamp_playhead();
        Ok(updated)
    }

    fn capture_snapshot(&self) -> EditorSnapshot {
        EditorSnapshot {
            timeline: self.timeline.clone(),
            selection: self.selection.clone(),
            selected_overlay: self.selected_overlay,
            selected_audio_clip: self.selected_audio_clip,
            playhead: self.playhead,
        }
    }

    fn restore_snapshot(&mut self, snapshot: EditorSnapshot) {
        self.timeline = snapshot.timeline;
        self.selection = snapshot.selection;
        self.selected_overlay = snapshot.selected_overlay.filter(|id| {
            self.timeline.overlay_item(*id).is_some() && !self.timeline.is_overlay_locked(*id)
        });
        self.selected_audio_clip = snapshot.selected_audio_clip.filter(|id| {
            !self.timeline.audio_track.locked
                && self
                    .timeline
                    .audio_track
                    .clips()
                    .iter()
                    .any(|c| c.id == *id)
        });
        self.playhead = snapshot.playhead;
        if self.timeline.base_track.locked {
            self.selection.clear();
        } else {
            let valid_ids: HashSet<ClipId> = self
                .timeline
                .base_track
                .clips()
                .iter()
                .map(|c| c.id)
                .collect();
            self.selection.retain_valid(&valid_ids);
        }
        self.clamp_playhead();
    }

    fn push_undo_snapshot(&mut self) {
        if self.undo_batch_active {
            if self.undo_batch_pushed {
                return;
            }
            self.undo_batch_pushed = true;
        }
        self.last_undo_tag = None;
        let snap = self.capture_snapshot();
        if self.undo_stack.len() >= self.max_history {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(snap);
        self.redo_stack.clear();
    }

    fn push_coalesced_undo_snapshot(&mut self, tag: &str) {
        if self.undo_batch_active {
            self.push_undo_snapshot();
            return;
        }
        if self.last_undo_tag.as_deref() == Some(tag) {
            return;
        }
        let snap = self.capture_snapshot();
        if self.undo_stack.len() >= self.max_history {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(snap);
        self.redo_stack.clear();
        self.last_undo_tag = Some(tag.to_owned());
    }

    fn clamp_playhead(&mut self) {
        let max_ms = self.timeline.total_duration_ms();
        if self.playhead.as_u64() > max_ms {
            self.playhead = TimecodeMs::new(max_ms);
        }
    }

    /// Rewrites media paths in the active timeline and undo/redo history after renaming the project folder.
    pub fn rebase_media_paths(&mut self, old_root: &std::path::Path, new_root: &std::path::Path) {
        self.timeline.rebase_paths(old_root, new_root);
        for snap in &mut self.undo_stack {
            snap.timeline.rebase_paths(old_root, new_root);
        }
        for snap in &mut self.redo_stack {
            snap.timeline.rebase_paths(old_root, new_root);
        }
    }

    /// Toggles mute on an audio/voiceover clip by its 0-based index on the dedicated audio track.
    pub fn toggle_audio_clip_muted_at(&mut self, index: usize) -> Result<bool, EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(clip_id) = self.timeline.audio_track.clips().get(index).map(|c| c.id) else {
            return Err(EditorError::NoClipsSelected);
        };
        let next_muted = !self
            .timeline
            .audio_track
            .clips()
            .get(index)
            .map(|c| c.muted)
            .unwrap_or(false);
        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.audio_track.clip_mut(clip_id) {
            clip.muted = next_muted;
        }
        Ok(next_muted)
    }

    /// Removes an audio/voiceover clip by its 0-based index on the dedicated audio track.
    pub fn remove_audio_clip_at(&mut self, index: usize) -> Result<(), EditorError> {
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(clip_id) = self.timeline.audio_track.clips().get(index).map(|c| c.id) else {
            return Err(EditorError::NoClipsSelected);
        };
        self.push_undo_snapshot();
        self.timeline.audio_track.remove_clip(clip_id)?;
        self.clamp_playhead();
        Ok(())
    }

    /// Duplicates the currently selected element (Take(s), Overlay, or Audio clip)
    /// preserving all of its properties and selecting the newly pasted copy.
    pub fn duplicate_selected(&mut self) -> Result<(), EditorError> {
        if let Some(overlay_id) = self.selected_overlay {
            if self.timeline.is_overlay_locked(overlay_id) {
                return Err(EditorError::TrackLocked);
            }
            let Some((layer_name, orig)) = self.timeline.overlay_item(overlay_id) else {
                return Err(EditorError::NoClipsSelected);
            };
            let new_layer_name = format!("{layer_name} (cópia)");
            let mut dup = orig.clone();
            dup.id = OverlayId::new();
            dup.start_ms = orig.end_ms();

            self.push_undo_snapshot();
            let (_, new_id) = self.timeline.add_overlay_on_new_layer(new_layer_name, dup);
            self.selection.clear();
            self.selection_anchor = None;
            self.selected_audio_clip = None;
            self.selected_overlay = Some(new_id);
            return Ok(());
        }

        if let Some(audio_id) = self.selected_audio_clip {
            if self.timeline.audio_track.locked {
                return Err(EditorError::TrackLocked);
            }
            let Some(orig) = self
                .timeline
                .audio_track
                .clips()
                .iter()
                .find(|c| c.id == audio_id)
                .cloned()
            else {
                return Err(EditorError::NoClipsSelected);
            };
            let mut dup = orig.clone();
            dup.id = AudioClipId::new();
            dup.start_ms = orig.end_ms();

            self.push_undo_snapshot();
            let new_id = self.timeline.audio_track.add_clip(dup);
            self.selection.clear();
            self.selection_anchor = None;
            self.selected_overlay = None;
            self.selected_audio_clip = Some(new_id);
            return Ok(());
        }

        if self.selection.is_empty() {
            return Err(EditorError::NoClipsSelected);
        }
        if self.timeline.base_track.locked {
            return Err(EditorError::TrackLocked);
        }

        let mut selected_with_idx: Vec<(usize, VideoClip)> = self
            .timeline
            .base_track
            .clips()
            .iter()
            .enumerate()
            .filter(|(_, c)| self.selection.is_selected(c.id))
            .map(|(idx, c)| (idx, c.clone()))
            .collect();
        if selected_with_idx.is_empty() {
            return Err(EditorError::NoClipsSelected);
        }

        let insert_at = selected_with_idx
            .last()
            .map(|(idx, _)| idx + 1)
            .unwrap_or(self.timeline.base_track.len());

        self.push_undo_snapshot();
        let mut new_ids = Vec::with_capacity(selected_with_idx.len());
        for (offset, (_, mut dup)) in selected_with_idx.drain(..).enumerate() {
            dup.id = ClipId::new();
            let new_id = self
                .timeline
                .base_track
                .insert_clip(insert_at + offset, dup)?;
            new_ids.push(new_id);
        }

        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.selection.clear();
        for id in &new_ids {
            self.selection.toggle(*id);
        }
        self.selection_anchor = new_ids.first().copied();
        Ok(())
    }

    /// Returns whether the Format Painter brush is currently armed with copied properties.
    #[must_use]
    pub fn is_format_brush_active(&self) -> bool {
        self.format_brush.is_some()
    }

    /// Cancels any active Format Painter brush without modifying the timeline.
    pub fn cancel_format_brush(&mut self) {
        self.format_brush = None;
    }

    /// Toggles the Format Painter tool:
    /// - If already active, cancels it and returns `Ok(false)`.
    /// - Otherwise, captures the properties of the currently selected element and returns `Ok(true)`.
    pub fn toggle_format_brush(&mut self) -> Result<bool, EditorError> {
        if self.format_brush.is_some() {
            self.format_brush = None;
            return Ok(false);
        }

        if let Some(overlay_id) = self.selected_overlay {
            let Some((_, item)) = self.timeline.overlay_item(overlay_id) else {
                return Err(EditorError::NoClipsSelected);
            };
            let font_size_px = match &item.content {
                OverlayContent::Text { font_size_px, .. } => Some(*font_size_px),
                _ => None,
            };
            self.format_brush = Some(FormatBrush {
                norm_x: Some(item.position.x_norm()),
                norm_y: Some(item.position.y_norm()),
                scale: Some(item.position.scale()),
                rotation_deg: Some(item.position.rotation_deg()),
                speed: None,
                aspect_ratio: None,
                volume: None,
                muted: None,
                font_size_px,
            });
            return Ok(true);
        }

        if let Some(audio_id) = self.selected_audio_clip {
            let Some(audio) = self
                .timeline
                .audio_track
                .clips()
                .iter()
                .find(|c| c.id == audio_id)
            else {
                return Err(EditorError::NoClipsSelected);
            };
            self.format_brush = Some(FormatBrush {
                norm_x: None,
                norm_y: None,
                scale: None,
                rotation_deg: None,
                speed: None,
                aspect_ratio: None,
                volume: Some(audio.volume),
                muted: Some(audio.muted),
                font_size_px: None,
            });
            return Ok(true);
        }

        let selected = self.selected_clips_in_order();
        let Some(clip) = selected.first() else {
            return Err(EditorError::NoClipsSelected);
        };
        self.format_brush = Some(FormatBrush {
            norm_x: Some((0.5 + clip.crop.pan_x()).clamp(0.0, 1.0)),
            norm_y: Some((0.5 + clip.crop.pan_y()).clamp(0.0, 1.0)),
            scale: Some(clip.crop.zoom()),
            rotation_deg: Some(clip.crop.rotation_deg()),
            speed: Some(clip.speed),
            aspect_ratio: Some(clip.crop.aspect_ratio()),
            volume: Some(clip.volume),
            muted: Some(clip.muted),
            font_size_px: None,
        });
        Ok(true)
    }

    /// Applies the active Format Painter brush to a base video clip, transferring all
    /// compatible properties (full style from another Take; position/scale/rotation from
    /// an Overlay; volume/mute from an Audio clip), then disarms the brush.
    pub fn apply_format_brush_to_clip(&mut self, id: ClipId) -> Result<bool, EditorError> {
        let Some(brush) = self.format_brush.take() else {
            return Ok(false);
        };
        if self.timeline.base_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(existing) = self.timeline.base_track.clip(id).cloned() else {
            return Err(EditorError::Domain(DomainError::ClipNotFound(id)));
        };

        let next_zoom = brush
            .scale
            .map(|s| s.clamp(0.05, 5.0))
            .unwrap_or(existing.crop.zoom());
        let next_pan_x = brush
            .norm_x
            .map(|nx| (nx - 0.5).clamp(-1.0, 1.0))
            .unwrap_or(existing.crop.pan_x());
        let next_pan_y = brush
            .norm_y
            .map(|ny| (ny - 0.5).clamp(-1.0, 1.0))
            .unwrap_or(existing.crop.pan_y());
        let next_aspect = brush.aspect_ratio.unwrap_or(existing.crop.aspect_ratio());
        let next_rot = brush.rotation_deg.unwrap_or(existing.crop.rotation_deg());
        let next_crop = CropFrame::new(next_zoom, next_pan_x, next_pan_y, next_aspect)?
            .with_rotation(next_rot)?;

        self.push_undo_snapshot();
        if let Some(clip) = self.timeline.base_track.clip_mut(id) {
            clip.crop = next_crop;
            if let Some(speed) = brush.speed {
                clip.speed = speed;
            }
            if let Some(volume) = brush.volume {
                clip.volume = volume;
            }
            if let Some(muted) = brush.muted {
                clip.muted = muted;
            }
        }
        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.selection.select_single(id);
        self.selection_anchor = Some(id);
        self.clamp_playhead();
        Ok(true)
    }

    /// Applies the active Format Painter brush to an overlay item, transferring shared
    /// position/scale/rotation (and font size when both source and target are Text overlays),
    /// then disarms the brush.
    pub fn apply_format_brush_to_overlay(&mut self, id: OverlayId) -> Result<bool, EditorError> {
        let Some(brush) = self.format_brush.take() else {
            return Ok(false);
        };
        if self.timeline.is_overlay_locked(id) {
            return Err(EditorError::TrackLocked);
        }
        let Some((_, existing)) = self.timeline.overlay_item(id) else {
            return Err(EditorError::NoClipsSelected);
        };
        let existing_pos = existing.position;
        let is_text = matches!(existing.content, OverlayContent::Text { .. });

        let has_applicable = brush.norm_x.is_some()
            || brush.norm_y.is_some()
            || brush.scale.is_some()
            || brush.rotation_deg.is_some()
            || (is_text && brush.font_size_px.is_some());

        if has_applicable {
            let next_x = brush
                .norm_x
                .map(|v| v.clamp(0.0, 1.0))
                .unwrap_or(existing_pos.x_norm());
            let next_y = brush
                .norm_y
                .map(|v| v.clamp(0.0, 1.0))
                .unwrap_or(existing_pos.y_norm());
            let next_scale = brush
                .scale
                .map(|v| v.clamp(0.05, 5.0))
                .unwrap_or(existing_pos.scale());
            let next_rot = brush.rotation_deg.unwrap_or(existing_pos.rotation_deg());
            let next_pos =
                OverlayPosition::new(next_x, next_y, next_scale)?.with_rotation(next_rot)?;

            self.push_undo_snapshot();
            if let Some(item) = self.timeline.overlay_item_mut(id) {
                item.position = next_pos;
                if let (OverlayContent::Text { font_size_px, .. }, Some(new_size)) =
                    (&mut item.content, brush.font_size_px)
                {
                    *font_size_px = new_size;
                }
            }
        }

        self.selection.clear();
        self.selection_anchor = None;
        self.selected_audio_clip = None;
        self.selected_overlay = Some(id);
        Ok(true)
    }

    /// Applies the active Format Painter brush to an audio clip, transferring shared
    /// volume and mute settings, then disarms the brush.
    pub fn apply_format_brush_to_audio(&mut self, index: usize) -> Result<bool, EditorError> {
        let Some(brush) = self.format_brush.take() else {
            return Ok(false);
        };
        if self.timeline.audio_track.locked {
            return Err(EditorError::TrackLocked);
        }
        let Some(clip_id) = self.timeline.audio_track.clips().get(index).map(|c| c.id) else {
            return Err(EditorError::NoClipsSelected);
        };

        if brush.volume.is_some() || brush.muted.is_some() {
            self.push_undo_snapshot();
            if let Some(clip) = self.timeline.audio_track.clip_mut(clip_id) {
                if let Some(volume) = brush.volume {
                    clip.volume = volume;
                }
                if let Some(muted) = brush.muted {
                    clip.muted = muted;
                }
            }
        }

        self.selection.clear();
        self.selection_anchor = None;
        self.selected_overlay = None;
        self.selected_audio_clip = Some(clip_id);
        Ok(true)
    }

    /// Captures a read-only snapshot of all base-track clips for offline auto-edit scanning.
    #[must_use]
    pub fn snapshot_source_windows(&self) -> Vec<SourceClipWindow> {
        self.timeline
            .base_track
            .clips()
            .iter()
            .map(|clip| SourceClipWindow {
                source_path: clip.source_path.clone(),
                in_ms: clip.in_ms(),
                out_ms: clip.out_ms(),
                source_duration_ms: clip.source_duration_ms(),
                crop: clip.crop,
                volume: clip.volume,
                muted: clip.muted,
            })
            .collect()
    }

    /// Captures a read-only snapshot of the currently selected base-track clips in timeline order
    /// for offline auto-edit scanning, returning `(clip_ids, windows, combined_effective_ms)`.
    #[must_use]
    pub fn snapshot_selected_source_windows(&self) -> (Vec<ClipId>, Vec<SourceClipWindow>, u64) {
        let mut clip_ids = Vec::new();
        let mut windows = Vec::new();
        let mut total_effective_ms: u64 = 0;

        for clip in self.timeline.base_track.clips() {
            if self.selection.is_selected(clip.id) {
                clip_ids.push(clip.id);
                total_effective_ms =
                    total_effective_ms.saturating_add(clip.effective_duration_ms());
                windows.push(SourceClipWindow {
                    source_path: clip.source_path.clone(),
                    in_ms: clip.in_ms(),
                    out_ms: clip.out_ms(),
                    source_duration_ms: clip.source_duration_ms(),
                    crop: clip.crop,
                    volume: clip.volume,
                    muted: clip.muted,
                });
            }
        }

        (clip_ids, windows, total_effective_ms)
    }

    /// Applies an [`AutoEditPlan`] atomically to the targeted base-track clips as a single Undo
    /// step, keeping all unselected clips untouched in their original chronological positions.
    ///
    /// Preserves each source clip's framing (`crop`), `volume`, and `source_duration_ms` so the
    /// user can still trim edges or undo everything with `Ctrl+Z`.
    pub fn apply_auto_edit_plan(
        &mut self,
        target_clip_ids: &[ClipId],
        windows: &[SourceClipWindow],
        plan: &AutoEditPlan,
    ) -> Result<AutoEditSummary, EditorError> {
        if self.timeline.base_track.locked {
            return Err(EditorError::TrackLocked);
        }
        if target_clip_ids.is_empty()
            || target_clip_ids.len() != windows.len()
            || plan.segments.is_empty()
        {
            return Err(EditorError::Domain(DomainError::EmptyTimeline));
        }

        let mut segments_by_window: Vec<Vec<VideoClip>> =
            (0..windows.len()).map(|_| Vec::new()).collect();
        let mut generated_duration_ms: u64 = 0;
        let mut generated_count: usize = 0;

        for seg in &plan.segments {
            let Some(src) = windows.get(seg.source_clip_index) else {
                return Err(EditorError::Domain(DomainError::IndexOutOfBounds {
                    index: seg.source_clip_index,
                    len: windows.len(),
                }));
            };
            let mut clip = VideoClip::new_trimmed(
                src.source_path.clone(),
                seg.in_ms,
                seg.out_ms,
                src.source_duration_ms,
            )?;
            clip.speed = plan.applied_speed;
            clip.crop = src.crop;
            clip.volume = src.volume;
            clip.muted = plan.mute_audio || src.muted;
            generated_duration_ms =
                generated_duration_ms.saturating_add(clip.effective_duration_ms());
            generated_count += 1;
            segments_by_window[seg.source_clip_index].push(clip);
        }

        let target_index_by_id: HashMap<ClipId, usize> = target_clip_ids
            .iter()
            .copied()
            .enumerate()
            .map(|(idx, id)| (id, idx))
            .collect();

        let existing_clips = self.timeline.base_track.clips();
        let mut new_clips =
            Vec::with_capacity(existing_clips.len().saturating_add(generated_count));
        let mut matched_targets: usize = 0;
        let mut running_ms: u64 = 0;
        let mut first_generated_start_ms: Option<u64> = None;

        for clip in existing_clips {
            if let Some(&win_idx) = target_index_by_id.get(&clip.id) {
                matched_targets += 1;
                for gen_clip in std::mem::take(&mut segments_by_window[win_idx]) {
                    if first_generated_start_ms.is_none() {
                        first_generated_start_ms = Some(running_ms);
                    }
                    running_ms = running_ms.saturating_add(gen_clip.effective_duration_ms());
                    new_clips.push(gen_clip);
                }
            } else {
                running_ms = running_ms.saturating_add(clip.effective_duration_ms());
                new_clips.push(clip.clone());
            }
        }

        if matched_targets == 0 {
            return Err(EditorError::Domain(DomainError::EmptyTimeline));
        }

        self.push_undo_snapshot();
        self.timeline.base_track.replace_clips(new_clips);
        self.selection.clear();
        self.selection_anchor = None;
        self.selected_overlay = None;
        self.selected_audio_clip = None;
        self.playhead = TimecodeMs::new(first_generated_start_ms.unwrap_or(0));

        Ok(AutoEditSummary {
            original_duration_ms: plan.original_duration_ms,
            resulting_duration_ms: generated_duration_ms,
            segment_count: generated_count,
            applied_speed: plan.applied_speed.value(),
        })
    }
}
