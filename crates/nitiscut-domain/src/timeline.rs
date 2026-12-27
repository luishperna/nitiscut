//! Core Timeline Aggregate Root, MagneticTrack (RF01), OverlayLayer stack (RF06–RF07),
//! and dedicated AudioTrack (RF08, RF10).

use crate::error::DomainError;
use crate::value_objects::{AspectRatio, CropFrame, ExportPreset, PlaybackSpeed, VolumeLevel};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Strongly-typed identifier for a [`VideoClip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClipId(Uuid);

impl ClipId {
    /// Generates a new unique clip identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ClipId {
    fn default() -> Self {
        Self::new()
    }
}

/// Strongly-typed identifier for an [`OverlayItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OverlayId(Uuid);

impl OverlayId {
    /// Generates a new unique overlay item identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for OverlayId {
    fn default() -> Self {
        Self::new()
    }
}

/// Strongly-typed identifier for an [`OverlayLayer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LayerId(Uuid);

impl LayerId {
    /// Generates a new unique overlay layer identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for LayerId {
    fn default() -> Self {
        Self::new()
    }
}

/// Strongly-typed identifier for an [`AudioClip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AudioClipId(Uuid);

impl AudioClipId {
    /// Generates a new unique audio clip identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for AudioClipId {
    fn default() -> Self {
        Self::new()
    }
}

/// A video segment referencing a standard `.mp4` source file (zero proprietary containers).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoClip {
    /// Unique clip identifier.
    pub id: ClipId,
    /// Path to the standard `.mp4` source file.
    pub source_path: PathBuf,
    /// Inclusive trim start in the source media (ms).
    in_ms: u64,
    /// Exclusive trim end in the source media (ms).
    out_ms: u64,
    /// Total available duration of the underlying source file (ms), bounding edge extension.
    source_duration_ms: u64,
    /// Playback speed multiplier (`0.5x`–`4.0x`, RF05).
    pub speed: PlaybackSpeed,
    /// Framing, zoom, and pan transform (RF03, RF04, RF05).
    pub crop: CropFrame,
    /// Audio volume multiplier (`0.0`–`2.0`, RF03, RF05).
    pub volume: VolumeLevel,
    /// Whether the clip's embedded audio is muted (RF03, RF05).
    pub muted: bool,
}

impl VideoClip {
    /// Minimum trimmed clip duration in milliseconds (prevents zero-length collapse).
    pub const MIN_DURATION_MS: u64 = 250;

    /// Creates a new validated `VideoClip`.
    pub fn new(source_path: PathBuf, in_ms: u64, out_ms: u64) -> Result<Self, DomainError> {
        Self::new_trimmed(source_path, in_ms, out_ms, out_ms)
    }

    /// Creates a new validated `VideoClip` with an explicit underlying `source_duration_ms`
    /// so edge-trim extensions stay bounded to the real source media length.
    pub fn new_trimmed(
        source_path: PathBuf,
        in_ms: u64,
        out_ms: u64,
        source_duration_ms: u64,
    ) -> Result<Self, DomainError> {
        if out_ms <= in_ms {
            return Err(DomainError::InvalidClipRange { in_ms, out_ms });
        }
        Ok(Self {
            id: ClipId::new(),
            source_path,
            in_ms,
            out_ms,
            source_duration_ms: source_duration_ms.max(out_ms),
            speed: PlaybackSpeed::normal(),
            crop: CropFrame::identity(),
            volume: VolumeLevel::normal(),
            muted: false,
        })
    }

    /// Total duration of the underlying source media in milliseconds.
    #[must_use]
    pub const fn source_duration_ms(&self) -> u64 {
        self.source_duration_ms
    }

    /// Trims or extends the start edge (`in_ms`) by an effective timeline delta in milliseconds.
    ///
    /// Positive `delta_eff_ms` shortens from the left; negative extends back toward `0`.
    pub fn trim_in_by_effective_delta(&mut self, delta_eff_ms: i64) {
        let raw_delta = (delta_eff_ms as f64 * f64::from(self.speed.value())).round() as i64;
        let max_in = self.out_ms.saturating_sub(Self::MIN_DURATION_MS);
        let next_in = (self.in_ms as i64 + raw_delta).clamp(0, max_in as i64) as u64;
        self.in_ms = next_in;
    }

    /// Trims or extends the end edge (`out_ms`) by an effective timeline delta in milliseconds.
    ///
    /// Negative `delta_eff_ms` shortens from the right; positive extends up to `source_duration_ms`.
    pub fn trim_out_by_effective_delta(&mut self, delta_eff_ms: i64) {
        let raw_delta = (delta_eff_ms as f64 * f64::from(self.speed.value())).round() as i64;
        let min_out = self
            .in_ms
            .saturating_add(Self::MIN_DURATION_MS)
            .min(self.source_duration_ms);
        let next_out = (self.out_ms as i64 + raw_delta)
            .clamp(min_out as i64, self.source_duration_ms as i64) as u64;
        self.out_ms = next_out;
    }

    /// Inclusive trim start in milliseconds.
    #[must_use]
    pub const fn in_ms(&self) -> u64 {
        self.in_ms
    }

    /// Exclusive trim end in milliseconds.
    #[must_use]
    pub const fn out_ms(&self) -> u64 {
        self.out_ms
    }

    /// Raw untimed duration in the source media (`out_ms - in_ms`).
    #[must_use]
    pub const fn raw_duration_ms(&self) -> u64 {
        self.out_ms - self.in_ms
    }

    /// Effective duration on the timeline after applying playback speed.
    #[must_use]
    pub fn effective_duration_ms(&self) -> u64 {
        self.speed.effective_duration_ms(self.raw_duration_ms())
    }

    /// Splits this clip at an offset (in effective timeline milliseconds) from its start.
    ///
    /// Both resulting clips preserve the original speed, crop, volume, and mute state.
    pub fn split_at_effective_offset(
        &self,
        offset_effective_ms: u64,
    ) -> Result<(Self, Self), DomainError> {
        let eff_duration = self.effective_duration_ms();
        if offset_effective_ms == 0 || offset_effective_ms >= eff_duration {
            return Err(DomainError::SplitOutOfBounds {
                at_ms: offset_effective_ms,
                duration_ms: eff_duration,
            });
        }

        let raw_offset =
            (offset_effective_ms as f64 * f64::from(self.speed.value())).round() as u64;
        let split_source_ms = self
            .in_ms
            .saturating_add(raw_offset)
            .clamp(self.in_ms + 1, self.out_ms - 1);

        let left = Self {
            id: ClipId::new(),
            source_path: self.source_path.clone(),
            in_ms: self.in_ms,
            out_ms: split_source_ms,
            source_duration_ms: self.source_duration_ms,
            speed: self.speed,
            crop: self.crop,
            volume: self.volume,
            muted: self.muted,
        };

        let right = Self {
            id: ClipId::new(),
            source_path: self.source_path.clone(),
            in_ms: split_source_ms,
            out_ms: self.out_ms,
            source_duration_ms: self.source_duration_ms,
            speed: self.speed,
            crop: self.crop,
            volume: self.volume,
            muted: self.muted,
        };

        Ok((left, right))
    }

    /// Attempts to merge 2 or more contiguous segments from the exact same `.mp4` source file
    /// with identical clip properties into a single [`VideoClip`] without re-encoding.
    #[must_use]
    pub fn try_merge_contiguous(clips: &[&Self]) -> Option<Self> {
        let first = *clips.first()?;
        let last = *clips.last()?;
        if clips.len() < 2 {
            return None;
        }
        for pair in clips.windows(2) {
            let a = pair[0];
            let b = pair[1];
            if a.source_path != b.source_path
                || a.out_ms != b.in_ms
                || a.speed != b.speed
                || a.crop != b.crop
                || a.volume != b.volume
                || a.muted != b.muted
            {
                return None;
            }
        }
        Some(Self {
            id: ClipId::new(),
            source_path: first.source_path.clone(),
            in_ms: first.in_ms,
            out_ms: last.out_ms,
            source_duration_ms: first.source_duration_ms.max(last.source_duration_ms),
            speed: first.speed,
            crop: first.crop,
            volume: first.volume,
            muted: first.muted,
        })
    }

    /// Returns `true` if exporting this clip requires re-encoding via `filter_complex`
    /// instead of lossless `-c copy`.
    #[must_use]
    pub fn requires_reencode(&self, target_aspect: AspectRatio) -> bool {
        !self.speed.is_normal()
            || !self.crop.is_identity_for(target_aspect)
            || !self.volume.is_normal()
            || self.muted
    }
}

/// Computed magnetic timeline placement for a [`VideoClip`] (derived dynamically, zero gaps).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipPlacement {
    /// Clip identifier.
    pub clip_id: ClipId,
    /// Contiguous start position on the timeline (ms).
    pub start_ms: u64,
    /// Contiguous end position on the timeline (ms).
    pub end_ms: u64,
}

impl ClipPlacement {
    /// Effective duration of this placed clip (`end_ms - start_ms`).
    #[must_use]
    pub const fn duration_ms(self) -> u64 {
        self.end_ms - self.start_ms
    }
}

/// Base visual track enforcing magnetic auto-ripple invariants (RF01, RF06).
///
/// Gaps cannot exist by construction: every clip's start timestamp is computed
/// strictly as the cumulative sum of preceding clips' effective durations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MagneticTrack {
    clips: Vec<VideoClip>,
    /// Whether the base video track is visible in preview.
    pub visible: bool,
    /// Whether the base video track is locked against edits.
    pub locked: bool,
}

impl Default for MagneticTrack {
    fn default() -> Self {
        Self::new()
    }
}

impl MagneticTrack {
    /// Creates an empty magnetic track.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            clips: Vec::new(),
            visible: true,
            locked: false,
        }
    }

    /// Returns a read-only slice of all clips in sequential order.
    #[must_use]
    pub fn clips(&self) -> &[VideoClip] {
        &self.clips
    }

    /// Returns a mutable slice of all clips (used for batch operations, RF04).
    pub fn clips_mut(&mut self) -> &mut [VideoClip] {
        &mut self.clips
    }

    /// Returns `true` when there are no clips on the base track.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.clips.is_empty()
    }

    /// Number of clips on the base track.
    #[must_use]
    pub fn len(&self) -> usize {
        self.clips.len()
    }

    /// Replaces all clips on the magnetic track atomically (preserving track visibility/lock).
    pub fn replace_clips(&mut self, clips: Vec<VideoClip>) {
        self.clips = clips;
    }

    /// Appends a clip to the end of the magnetic track (immediately contiguous).
    pub fn append_clip(&mut self, clip: VideoClip) -> ClipId {
        let id = clip.id;
        self.clips.push(clip);
        id
    }

    /// Inserts a clip at `index`, shifting subsequent clips forward magnetically.
    pub fn insert_clip(&mut self, index: usize, clip: VideoClip) -> Result<ClipId, DomainError> {
        if index > self.clips.len() {
            return Err(DomainError::IndexOutOfBounds {
                index,
                len: self.clips.len(),
            });
        }
        let id = clip.id;
        self.clips.insert(index, clip);
        Ok(id)
    }

    /// Removes a clip by ID and closes the gap automatically (auto-ripple, RF01).
    pub fn remove_clip(&mut self, id: ClipId) -> Result<VideoClip, DomainError> {
        let pos = self
            .clips
            .iter()
            .position(|c| c.id == id)
            .ok_or(DomainError::ClipNotFound(id))?;
        Ok(self.clips.remove(pos))
    }

    /// Replaces all clips matching `ids` with a single `replacement` clip inserted at the
    /// position of the first matched clip, closing gaps magnetically (RF01).
    pub fn replace_clips_with(
        &mut self,
        ids: &[ClipId],
        replacement: VideoClip,
    ) -> Result<ClipId, DomainError> {
        let first_pos = self
            .clips
            .iter()
            .position(|c| ids.contains(&c.id))
            .ok_or_else(|| DomainError::ClipNotFound(ids.first().copied().unwrap_or_default()))?;
        self.clips.retain(|c| !ids.contains(&c.id));
        let new_id = replacement.id;
        let insert_at = first_pos.min(self.clips.len());
        self.clips.insert(insert_at, replacement);
        Ok(new_id)
    }

    /// Removes multiple clips by ID in batch, closing all gaps magnetically (RF01, RF04).
    pub fn remove_clips(&mut self, ids: &[ClipId]) -> usize {
        let before = self.clips.len();
        self.clips.retain(|c| !ids.contains(&c.id));
        before - self.clips.len()
    }

    /// Reorders a clip from `from_index` to `to_index` without leaving gaps (RF01).
    pub fn move_clip(&mut self, from_index: usize, to_index: usize) -> Result<(), DomainError> {
        let len = self.clips.len();
        if from_index >= len {
            return Err(DomainError::IndexOutOfBounds {
                index: from_index,
                len,
            });
        }
        if to_index >= len {
            return Err(DomainError::IndexOutOfBounds {
                index: to_index,
                len,
            });
        }
        let clip = self.clips.remove(from_index);
        self.clips.insert(to_index, clip);
        Ok(())
    }

    /// Finds the clip covering `playhead_ms` and splits it into two contiguous clips (RF01, RF05).
    ///
    /// Returns `(original_clip_id, left_clip_id, right_clip_id)`.
    pub fn split_at_timeline_ms(
        &mut self,
        playhead_ms: u64,
    ) -> Result<(ClipId, ClipId, ClipId), DomainError> {
        let total = self.total_duration_ms();
        if playhead_ms == 0 || playhead_ms >= total {
            return Err(DomainError::SplitOutOfBounds {
                at_ms: playhead_ms,
                duration_ms: total,
            });
        }

        let mut cursor = 0_u64;
        for idx in 0..self.clips.len() {
            let clip_dur = self.clips[idx].effective_duration_ms();
            let clip_end = cursor.saturating_add(clip_dur);
            if playhead_ms > cursor && playhead_ms < clip_end {
                let offset = playhead_ms - cursor;
                let original_id = self.clips[idx].id;
                let (left, right) = self.clips[idx].split_at_effective_offset(offset)?;
                let left_id = left.id;
                let right_id = right.id;
                self.clips[idx] = left;
                self.clips.insert(idx + 1, right);
                return Ok((original_id, left_id, right_id));
            }
            cursor = clip_end;
        }

        Err(DomainError::SplitOutOfBounds {
            at_ms: playhead_ms,
            duration_ms: total,
        })
    }

    /// Returns a reference to a clip by ID.
    #[must_use]
    pub fn clip(&self, id: ClipId) -> Option<&VideoClip> {
        self.clips.iter().find(|c| c.id == id)
    }

    /// Returns a mutable reference to a clip by ID.
    pub fn clip_mut(&mut self, id: ClipId) -> Option<&mut VideoClip> {
        self.clips.iter_mut().find(|c| c.id == id)
    }

    /// Computes contiguous magnetic placements for all clips.
    #[must_use]
    pub fn placements(&self) -> Vec<ClipPlacement> {
        let mut cursor = 0_u64;
        let mut out = Vec::with_capacity(self.clips.len());
        for clip in &self.clips {
            let duration = clip.effective_duration_ms();
            let end = cursor.saturating_add(duration);
            out.push(ClipPlacement {
                clip_id: clip.id,
                start_ms: cursor,
                end_ms: end,
            });
            cursor = end;
        }
        out
    }

    /// Computes the magnetic placement for a specific clip ID.
    #[must_use]
    pub fn placement_of(&self, id: ClipId) -> Option<ClipPlacement> {
        self.placements().into_iter().find(|p| p.clip_id == id)
    }

    /// Total duration of the magnetic track in milliseconds.
    #[must_use]
    pub fn total_duration_ms(&self) -> u64 {
        self.clips.iter().fold(0_u64, |acc, clip| {
            acc.saturating_add(clip.effective_duration_ms())
        })
    }
}

/// Normalized position, scale, and rotation for an overlay element (aspect-ratio independent).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OverlayPosition {
    /// Horizontal anchor in `0.0..=1.0` (`0.5` = center).
    x_norm: f32,
    /// Vertical anchor in `0.0..=1.0` (`0.5` = center).
    y_norm: f32,
    /// Relative scale in `0.05..=5.0` (`1.0` = default size).
    scale: f32,
    /// Clockwise rotation angle in degrees (`-180.0..=180.0`, `0.0` = upright).
    #[serde(default)]
    rotation_deg: f32,
}

impl OverlayPosition {
    /// Centered overlay at `1.0` scale and `0°` rotation.
    #[must_use]
    pub const fn centered() -> Self {
        Self {
            x_norm: 0.5,
            y_norm: 0.5,
            scale: 1.0,
            rotation_deg: 0.0,
        }
    }

    /// Creates a validated overlay position with `0°` rotation.
    pub fn new(x_norm: f32, y_norm: f32, scale: f32) -> Result<Self, DomainError> {
        if !x_norm.is_finite() || !(0.0..=1.0).contains(&x_norm) {
            return Err(DomainError::InvalidTransform(format!(
                "overlay x_norm {x_norm} must be in 0.0..=1.0"
            )));
        }
        if !y_norm.is_finite() || !(0.0..=1.0).contains(&y_norm) {
            return Err(DomainError::InvalidTransform(format!(
                "overlay y_norm {y_norm} must be in 0.0..=1.0"
            )));
        }
        if !scale.is_finite() || !(0.05..=5.0).contains(&scale) {
            return Err(DomainError::InvalidTransform(format!(
                "overlay scale {scale} must be in 0.05..=5.0"
            )));
        }
        Ok(Self {
            x_norm,
            y_norm,
            scale,
            rotation_deg: 0.0,
        })
    }

    /// Returns a copy of this `OverlayPosition` with a validated rotation angle in degrees.
    pub fn with_rotation(mut self, rotation_deg: f32) -> Result<Self, DomainError> {
        if !rotation_deg.is_finite() {
            return Err(DomainError::InvalidTransform(format!(
                "overlay rotation_deg {rotation_deg} must be finite"
            )));
        }
        let mut normalized = ((rotation_deg + 180.0).rem_euclid(360.0)) - 180.0;
        if (normalized + 180.0).abs() < 0.0001 && rotation_deg > 0.0 {
            normalized = 180.0;
        }
        self.rotation_deg = normalized;
        Ok(self)
    }

    /// Returns the clockwise rotation angle in degrees (`-180.0..=180.0`).
    #[must_use]
    pub const fn rotation_deg(self) -> f32 {
        self.rotation_deg
    }

    /// Horizontal normalized coordinate.
    #[must_use]
    pub const fn x_norm(self) -> f32 {
        self.x_norm
    }

    /// Vertical normalized coordinate.
    #[must_use]
    pub const fn y_norm(self) -> f32 {
        self.y_norm
    }

    /// Relative scale factor.
    #[must_use]
    pub const fn scale(self) -> f32 {
        self.scale
    }
}

impl Default for OverlayPosition {
    fn default() -> Self {
        Self::centered()
    }
}

/// Supported overlay content types (RF05, RF06).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayContent {
    /// Text caption / title overlay.
    Text {
        /// Text string to render.
        text: String,
        /// Font size in pixels.
        font_size_px: u32,
    },
    /// Static image overlay (PNG/JPG/WebP).
    Image {
        /// Path to the image file.
        source_path: PathBuf,
    },
    /// Secondary video / Picture-in-Picture overlay (also supports future screen capture PiP).
    PipVideo {
        /// Path to the secondary `.mp4` file.
        source_path: PathBuf,
        /// Inclusive trim start (ms).
        in_ms: u64,
        /// Exclusive trim end (ms).
        out_ms: u64,
        /// Whether secondary video audio is muted.
        muted: bool,
    },
}

/// An overlay element placed on an [`OverlayLayer`] above the base video track (RF06, RF07).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayItem {
    /// Unique overlay item identifier.
    pub id: OverlayId,
    /// Timeline start timestamp (ms).
    pub start_ms: u64,
    /// Display duration (ms, strictly `> 0`).
    duration_ms: u64,
    /// Normalized screen position and scale.
    pub position: OverlayPosition,
    /// Visual content payload.
    pub content: OverlayContent,
}

impl OverlayItem {
    /// Creates a validated overlay item.
    pub fn new(
        start_ms: u64,
        duration_ms: u64,
        position: OverlayPosition,
        content: OverlayContent,
    ) -> Result<Self, DomainError> {
        if duration_ms == 0 {
            return Err(DomainError::InvalidDuration);
        }
        if let OverlayContent::PipVideo { in_ms, out_ms, .. } = &content {
            if *out_ms <= *in_ms {
                return Err(DomainError::InvalidClipRange {
                    in_ms: *in_ms,
                    out_ms: *out_ms,
                });
            }
        }
        Ok(Self {
            id: OverlayId::new(),
            start_ms,
            duration_ms,
            position,
            content,
        })
    }

    /// Overlay duration in milliseconds.
    #[must_use]
    pub const fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// Updates overlay duration in milliseconds (must be strictly `> 0`).
    pub fn set_duration_ms(&mut self, duration_ms: u64) -> Result<(), DomainError> {
        if duration_ms == 0 {
            return Err(DomainError::InvalidDuration);
        }
        self.duration_ms = duration_ms;
        Ok(())
    }

    /// Splits this overlay item at timeline timestamp `split_ms` into two contiguous items.
    pub fn split_at(&self, split_ms: u64) -> Result<(Self, Self), DomainError> {
        let end = self.end_ms();
        if split_ms <= self.start_ms || split_ms >= end {
            return Err(DomainError::SplitOutOfBounds {
                at_ms: split_ms,
                duration_ms: self.duration_ms,
            });
        }
        let left_dur = split_ms - self.start_ms;
        let right_dur = end - split_ms;
        let right_content = match &self.content {
            OverlayContent::Text { text, font_size_px } => OverlayContent::Text {
                text: text.clone(),
                font_size_px: *font_size_px,
            },
            OverlayContent::Image { source_path } => OverlayContent::Image {
                source_path: source_path.clone(),
            },
            OverlayContent::PipVideo {
                source_path,
                in_ms,
                out_ms,
                muted,
            } => {
                let next_in = in_ms.saturating_add(left_dur).min(out_ms.saturating_sub(1));
                OverlayContent::PipVideo {
                    source_path: source_path.clone(),
                    in_ms: next_in,
                    out_ms: *out_ms,
                    muted: *muted,
                }
            }
        };
        let left = Self {
            id: self.id,
            start_ms: self.start_ms,
            duration_ms: left_dur,
            position: self.position,
            content: self.content.clone(),
        };
        let right = Self {
            id: OverlayId::new(),
            start_ms: split_ms,
            duration_ms: right_dur,
            position: self.position,
            content: right_content,
        };
        Ok((left, right))
    }

    /// Overlay end timestamp on the timeline (`start_ms + duration_ms`).
    #[must_use]
    pub const fn end_ms(&self) -> u64 {
        self.start_ms.saturating_add(self.duration_ms)
    }
}

/// A visual overlay layer stacked above the base [`MagneticTrack`] (RF06, RF07).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayLayer {
    /// Unique layer identifier.
    pub id: LayerId,
    /// Human-readable label shown in the timeline UI.
    pub name: String,
    /// Whether this overlay layer is visible in preview.
    pub visible: bool,
    /// Whether this overlay layer is locked against selection/dragging/editing.
    pub locked: bool,
    /// Overlay items placed on this layer.
    items: Vec<OverlayItem>,
}

impl OverlayLayer {
    /// Creates a new empty overlay layer.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: LayerId::new(),
            name: name.into(),
            visible: true,
            locked: false,
            items: Vec::new(),
        }
    }

    /// Read-only slice of items on this layer.
    #[must_use]
    pub fn items(&self) -> &[OverlayItem] {
        &self.items
    }

    /// Finds a mutable reference to an overlay item on this layer by ID.
    pub fn item_mut(&mut self, id: OverlayId) -> Option<&mut OverlayItem> {
        self.items.iter_mut().find(|item| item.id == id)
    }

    /// Adds an item to this overlay layer.
    pub fn add_item(&mut self, item: OverlayItem) -> OverlayId {
        let id = item.id;
        self.items.push(item);
        id
    }

    /// Removes an item from this layer by ID.
    pub fn remove_item(&mut self, id: OverlayId) -> Result<OverlayItem, DomainError> {
        let pos = self
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or(DomainError::OverlayNotFound(id))?;
        Ok(self.items.remove(pos))
    }

    /// Returns `true` if this layer has no overlay items.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// An external audio or synchronized voiceover clip on the dedicated [`AudioTrack`] (RF08, RF10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioClip {
    /// Unique audio clip identifier.
    pub id: AudioClipId,
    /// Path to the audio file (AAC/WAV/MP3).
    pub source_path: PathBuf,
    /// Timeline start timestamp (ms).
    pub start_ms: u64,
    /// Offset into the source audio file (ms), non-zero after splitting an audio clip.
    #[serde(default)]
    pub source_start_ms: u64,
    /// Audio duration (ms, strictly `> 0`).
    duration_ms: u64,
    /// Volume multiplier (`0.0`–`2.0`).
    pub volume: VolumeLevel,
    /// Whether this audio clip is muted.
    pub muted: bool,
    /// Marks whether this clip was recorded via live voiceover (RF10).
    pub is_voiceover: bool,
}

impl AudioClip {
    /// Creates a validated `AudioClip`.
    pub fn new(
        source_path: PathBuf,
        start_ms: u64,
        duration_ms: u64,
        is_voiceover: bool,
    ) -> Result<Self, DomainError> {
        if duration_ms == 0 {
            return Err(DomainError::InvalidDuration);
        }
        Ok(Self {
            id: AudioClipId::new(),
            source_path,
            start_ms,
            source_start_ms: 0,
            duration_ms,
            volume: VolumeLevel::normal(),
            muted: false,
            is_voiceover,
        })
    }

    /// Duration of the audio clip in milliseconds.
    #[must_use]
    pub const fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// End timestamp on the timeline (`start_ms + duration_ms`).
    #[must_use]
    pub const fn end_ms(&self) -> u64 {
        self.start_ms.saturating_add(self.duration_ms)
    }

    /// Trims or extends the left edge of this audio clip by `delta_ms`.
    ///
    /// Positive `delta_ms` shortens from the left (advancing `start_ms` and `source_start_ms`);
    /// negative `delta_ms` extends back toward `0` when source headroom allows.
    pub fn trim_start_by_delta(&mut self, delta_ms: i64) {
        const MIN_AUDIO_MS: u64 = 250;
        if delta_ms > 0 {
            let max_shrink = self.duration_ms.saturating_sub(MIN_AUDIO_MS);
            let shrink = (delta_ms as u64).min(max_shrink);
            self.start_ms = self.start_ms.saturating_add(shrink);
            self.source_start_ms = self.source_start_ms.saturating_add(shrink);
            self.duration_ms = self.duration_ms.saturating_sub(shrink);
        } else if delta_ms < 0 {
            let want_extend = delta_ms.unsigned_abs();
            let max_extend = self.start_ms.min(self.source_start_ms);
            let extend = want_extend.min(max_extend);
            self.start_ms = self.start_ms.saturating_sub(extend);
            self.source_start_ms = self.source_start_ms.saturating_sub(extend);
            self.duration_ms = self.duration_ms.saturating_add(extend);
        }
    }

    /// Trims or extends the right edge (duration) of this audio clip by `delta_ms`.
    pub fn trim_end_by_delta(&mut self, delta_ms: i64) {
        const MIN_AUDIO_MS: u64 = 250;
        let next = (self.duration_ms as i64 + delta_ms).max(MIN_AUDIO_MS as i64) as u64;
        self.duration_ms = next;
    }

    /// Trims or extends the left edge of this audio clip toward an absolute timeline timestamp
    /// (`target_start_ms`), keeping its right edge (`end_ms`) fixed and clamping safely.
    pub fn trim_start_to(&mut self, target_start_ms: u64) {
        let delta_ms = if target_start_ms >= self.start_ms {
            (target_start_ms - self.start_ms).min(i64::MAX as u64) as i64
        } else {
            -((self.start_ms - target_start_ms).min(i64::MAX as u64) as i64)
        };
        self.trim_start_by_delta(delta_ms);
    }

    /// Trims or extends the right edge of this audio clip to an absolute timeline timestamp
    /// (`target_end_ms`), preserving at least `250 ms` of clip duration.
    pub fn trim_end_to(&mut self, target_end_ms: u64) {
        const MIN_AUDIO_MS: u64 = 250;
        self.duration_ms = target_end_ms
            .saturating_sub(self.start_ms)
            .max(MIN_AUDIO_MS);
    }

    /// Splits this audio clip at a timeline timestamp `split_ms` into two contiguous clips,
    /// preserving the exact source audio offset for the right-hand half.
    pub fn split_at(&self, split_ms: u64) -> Result<(Self, Self), DomainError> {
        let end = self.end_ms();
        if split_ms <= self.start_ms || split_ms >= end {
            return Err(DomainError::SplitOutOfBounds {
                at_ms: split_ms,
                duration_ms: self.duration_ms,
            });
        }
        let left_dur = split_ms - self.start_ms;
        let right_dur = end - split_ms;
        let left = Self {
            id: self.id,
            source_path: self.source_path.clone(),
            start_ms: self.start_ms,
            source_start_ms: self.source_start_ms,
            duration_ms: left_dur,
            volume: self.volume,
            muted: self.muted,
            is_voiceover: self.is_voiceover,
        };
        let right = Self {
            id: AudioClipId::new(),
            source_path: self.source_path.clone(),
            start_ms: split_ms,
            source_start_ms: self.source_start_ms.saturating_add(left_dur),
            duration_ms: right_dur,
            volume: self.volume,
            muted: self.muted,
            is_voiceover: self.is_voiceover,
        };
        Ok((left, right))
    }
}

/// Dedicated bottom audio/voiceover track (RF08, RF10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    clips: Vec<AudioClip>,
    /// Whether this audio track is locked against edits.
    pub locked: bool,
}

impl Default for AudioTrack {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioTrack {
    /// Creates an empty dedicated audio track.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            clips: Vec::new(),
            locked: false,
        }
    }

    /// Read-only slice of audio clips.
    #[must_use]
    pub fn clips(&self) -> &[AudioClip] {
        &self.clips
    }

    /// Adds an audio/voiceover clip to the track.
    pub fn add_clip(&mut self, clip: AudioClip) -> AudioClipId {
        let id = clip.id;
        self.clips.push(clip);
        id
    }

    /// Removes an audio clip by ID.
    pub fn remove_clip(&mut self, id: AudioClipId) -> Result<AudioClip, DomainError> {
        let pos = self
            .clips
            .iter()
            .position(|c| c.id == id)
            .ok_or(DomainError::AudioClipNotFound(id))?;
        Ok(self.clips.remove(pos))
    }

    /// Returns a mutable reference to an audio clip by ID.
    pub fn clip_mut(&mut self, id: AudioClipId) -> Option<&mut AudioClip> {
        self.clips.iter_mut().find(|c| c.id == id)
    }

    /// Splits an audio clip by ID at timeline timestamp `split_ms` into two clips.
    pub fn split_clip(
        &mut self,
        id: AudioClipId,
        split_ms: u64,
    ) -> Result<(AudioClipId, AudioClipId), DomainError> {
        let pos = self
            .clips
            .iter()
            .position(|c| c.id == id)
            .ok_or(DomainError::AudioClipNotFound(id))?;
        let (left, right) = self.clips[pos].split_at(split_ms)?;
        let left_id = left.id;
        let right_id = right.id;
        self.clips[pos] = left;
        self.clips.insert(pos + 1, right);
        Ok((left_id, right_id))
    }

    /// Returns `true` when no external audio or voiceover clips have been added.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.clips.is_empty()
    }

    /// Returns the farthest end timestamp across all audio clips.
    #[must_use]
    pub fn end_ms(&self) -> u64 {
        self.clips.iter().map(AudioClip::end_ms).max().unwrap_or(0)
    }
}

/// Timeline Aggregate Root enforcing all composition invariants:
///
/// - **RF01:** `base_track` is strictly magnetic (zero gaps).
/// - **RF06:** `base_track` is always the visual base layer; overlays are always above it.
/// - **RF07:** `overlay_layers` are ordered strictly bottom-to-top (`index 0` is right above base,
///   `index len - 1` renders on top of all lower layers).
/// - **RF08:** `audio_track` is a dedicated track positioned at the bottom of the timeline.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    /// Base visual magnetic track (RF01, RF06).
    pub base_track: MagneticTrack,
    /// Overlay layers ordered strictly bottom-to-top (RF06, RF07).
    overlay_layers: Vec<OverlayLayer>,
    /// Dedicated external audio and voiceover track (RF08, RF10).
    pub audio_track: AudioTrack,
    /// Last persisted playhead position in milliseconds (restored on project reopen).
    #[serde(default)]
    pub saved_playhead_ms: u64,
    /// Last persisted timeline horizontal zoom scale in pixels per second (restored on reopen).
    #[serde(default)]
    pub saved_timeline_zoom: Option<f32>,
    /// Last persisted timeline horizontal scroll offset in logical pixels (restored on reopen).
    #[serde(default)]
    pub saved_timeline_scroll_x: Option<f32>,
}

impl Timeline {
    /// Creates an empty timeline.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            base_track: MagneticTrack::new(),
            overlay_layers: Vec::new(),
            audio_track: AudioTrack::new(),
            saved_playhead_ms: 0,
            saved_timeline_zoom: None,
            saved_timeline_scroll_x: None,
        }
    }

    /// Returns overlay layers in strict bottom-to-top rendering order (RF07).
    ///
    /// Index `0` renders directly over `base_track`; the last element renders on top of everything.
    #[must_use]
    pub fn overlay_layers_bottom_to_top(&self) -> &[OverlayLayer] {
        &self.overlay_layers
    }

    /// Returns mutable overlay layers in strict bottom-to-top rendering order (RF07).
    pub fn overlay_layers_bottom_to_top_mut(&mut self) -> &mut [OverlayLayer] {
        &mut self.overlay_layers
    }

    /// Returns `true` if the layer owning `overlay_id` is currently locked.
    #[must_use]
    pub fn is_overlay_locked(&self, overlay_id: OverlayId) -> bool {
        self.overlay_layers
            .iter()
            .find(|layer| layer.items().iter().any(|item| item.id == overlay_id))
            .is_some_and(|layer| layer.locked)
    }

    /// Adds a new overlay item on a newly created top-most layer (RF06, RF07).
    pub fn add_overlay_on_new_layer(
        &mut self,
        layer_name: impl Into<String>,
        item: OverlayItem,
    ) -> (LayerId, OverlayId) {
        let mut layer = OverlayLayer::new(layer_name);
        let layer_id = layer.id;
        let overlay_id = layer.add_item(item);
        self.overlay_layers.push(layer);
        (layer_id, overlay_id)
    }

    /// Adds an overlay item to an existing overlay layer.
    pub fn add_overlay_to_layer(
        &mut self,
        layer_id: LayerId,
        item: OverlayItem,
    ) -> Result<OverlayId, DomainError> {
        let layer = self
            .overlay_layers
            .iter_mut()
            .find(|l| l.id == layer_id)
            .ok_or(DomainError::LayerNotFound(layer_id))?;
        Ok(layer.add_item(item))
    }

    /// Reorders an overlay layer in the bottom-to-top stack (RF07).
    pub fn move_overlay_layer(
        &mut self,
        from_index: usize,
        to_index: usize,
    ) -> Result<(), DomainError> {
        let len = self.overlay_layers.len();
        if from_index >= len {
            return Err(DomainError::IndexOutOfBounds {
                index: from_index,
                len,
            });
        }
        if to_index >= len {
            return Err(DomainError::IndexOutOfBounds {
                index: to_index,
                len,
            });
        }
        let layer = self.overlay_layers.remove(from_index);
        self.overlay_layers.insert(to_index, layer);
        Ok(())
    }

    /// Finds an overlay item across all layers by ID, returning `(layer_name, &OverlayItem)`.
    #[must_use]
    pub fn overlay_item(&self, overlay_id: OverlayId) -> Option<(&str, &OverlayItem)> {
        for layer in &self.overlay_layers {
            if let Some(item) = layer.items().iter().find(|item| item.id == overlay_id) {
                return Some((layer.name.as_str(), item));
            }
        }
        None
    }

    /// Finds a mutable overlay item across all layers by ID.
    pub fn overlay_item_mut(&mut self, overlay_id: OverlayId) -> Option<&mut OverlayItem> {
        for layer in &mut self.overlay_layers {
            if let Some(item) = layer.item_mut(overlay_id) {
                return Some(item);
            }
        }
        None
    }

    /// Removes an overlay item from whichever layer owns it, pruning empty layers automatically.
    pub fn remove_overlay(&mut self, overlay_id: OverlayId) -> Result<OverlayItem, DomainError> {
        for idx in 0..self.overlay_layers.len() {
            if let Ok(removed) = self.overlay_layers[idx].remove_item(overlay_id) {
                if self.overlay_layers[idx].is_empty() {
                    self.overlay_layers.remove(idx);
                }
                return Ok(removed);
            }
        }
        Err(DomainError::OverlayNotFound(overlay_id))
    }

    /// Total timeline duration in milliseconds (governed by the magnetic base track,
    /// extended if overlays or audio extend beyond it).
    #[must_use]
    pub fn total_duration_ms(&self) -> u64 {
        let base = self.base_track.total_duration_ms();
        let overlays_end = self
            .overlay_layers
            .iter()
            .flat_map(|layer| layer.items().iter())
            .map(OverlayItem::end_ms)
            .max()
            .unwrap_or(0);
        let audio_end = self.audio_track.end_ms();
        base.max(overlays_end).max(audio_end)
    }

    /// Computes a clean whole-second ruler scale `(display_duration_ms, tick_step_ms)`
    /// so every timeline ruler marker lands on an exact integer second (e.g. `1s`, `2s`, `5s`, `10s`).
    #[must_use]
    pub fn ruler_scale_ms(&self) -> (u64, u64) {
        Self::ruler_scale_for_duration(self.total_duration_ms())
    }

    /// Collects sorted, deduplicated magnetic snap target timestamps (in ms) across the timeline:
    /// `0`, every base video clip start/end (including the exact end of the video), visible
    /// overlay boundaries, other audio clip boundaries, and optionally the active playhead.
    #[must_use]
    pub fn snap_targets_ms(
        &self,
        exclude_audio: Option<AudioClipId>,
        include_playhead_ms: Option<u64>,
    ) -> Vec<u64> {
        let mut points =
            Vec::with_capacity(2 + self.base_track.len() * 2 + self.audio_track.clips().len() * 2);
        points.push(0);

        for placement in self.base_track.placements() {
            points.push(placement.start_ms);
            points.push(placement.end_ms);
        }

        for layer in &self.overlay_layers {
            if !layer.visible {
                continue;
            }
            for item in layer.items() {
                points.push(item.start_ms);
                points.push(item.end_ms());
            }
        }

        for clip in self.audio_track.clips() {
            if Some(clip.id) == exclude_audio {
                continue;
            }
            points.push(clip.start_ms);
            points.push(clip.end_ms());
        }

        if let Some(ph) = include_playhead_ms {
            points.push(ph);
        }

        points.sort_unstable();
        points.dedup();
        points
    }

    /// Pure helper computing `(display_duration_ms, tick_step_ms)` for any duration in milliseconds.
    #[must_use]
    pub fn ruler_scale_for_duration(total_ms: u64) -> (u64, u64) {
        if total_ms == 0 {
            return (10_000, 2_000);
        }
        const CANDIDATE_STEPS_SECS: [u64; 9] = [1, 2, 5, 10, 15, 30, 60, 120, 300];
        let total_secs = total_ms.div_ceil(1_000).max(1);
        for step in CANDIDATE_STEPS_SECS {
            let intervals = total_secs.div_ceil(step);
            if intervals <= 8 {
                let display_ms = (intervals * step).max(step) * 1_000;
                return (display_ms, step * 1_000);
            }
        }
        let step = 600_u64;
        let intervals = total_secs.div_ceil(step);
        (intervals * step * 1_000, step * 1_000)
    }

    /// Returns `true` when this timeline can be exported using FFmpeg's lossless fast path
    /// (`-c copy`) without invoking `filter_complex`.
    #[must_use]
    pub fn can_export_with_stream_copy(&self, preset: &ExportPreset) -> bool {
        if self.base_track.is_empty() || !self.base_track.visible {
            return false;
        }
        let has_visible_overlays = self
            .overlay_layers
            .iter()
            .any(|l| l.visible && !l.is_empty());
        if has_visible_overlays || !self.audio_track.is_empty() {
            return false;
        }
        self.base_track
            .clips()
            .iter()
            .all(|clip| !clip.requires_reencode(preset.aspect_ratio))
    }

    /// Rewrites any media path inside `old_root` so it points to the equivalent path under `new_root`
    /// (used when renaming an active project folder on disk).
    pub fn rebase_paths(&mut self, old_root: &Path, new_root: &Path) {
        let remap = |path: &mut PathBuf| {
            if let Ok(rel) = path.strip_prefix(old_root) {
                *path = new_root.join(rel);
            }
        };

        for clip in &mut self.base_track.clips {
            remap(&mut clip.source_path);
        }
        for layer in &mut self.overlay_layers {
            for item in &mut layer.items {
                match &mut item.content {
                    OverlayContent::Image { source_path }
                    | OverlayContent::PipVideo { source_path, .. } => remap(source_path),
                    OverlayContent::Text { .. } => {}
                }
            }
        }
        for clip in &mut self.audio_track.clips {
            remap(&mut clip.source_path);
        }
    }

    /// Removes clips referencing files that no longer exist on disk (e.g. after external deletion).
    pub fn retain_existing_media(&mut self) {
        self.base_track.clips.retain(|c| c.source_path.is_file());
        for layer in &mut self.overlay_layers {
            layer.items.retain(|item| match &item.content {
                OverlayContent::Image { source_path }
                | OverlayContent::PipVideo { source_path, .. } => source_path.is_file(),
                OverlayContent::Text { .. } => true,
            });
        }
        self.overlay_layers.retain(|l| !l.items.is_empty());
        self.audio_track.clips.retain(|c| c.source_path.is_file());
    }
}

/// Returns the closest snap target in `targets` within `threshold_ms` of `raw_ms`.
#[must_use]
pub fn snap_position_ms(raw_ms: u64, targets: &[u64], threshold_ms: u64) -> Option<u64> {
    if threshold_ms == 0 || targets.is_empty() {
        return None;
    }
    targets
        .iter()
        .copied()
        .filter_map(|t| {
            let dist = raw_ms.abs_diff(t);
            (dist <= threshold_ms).then_some((dist, t))
        })
        .min_by_key(|&(dist, t)| (dist, t))
        .map(|(_, t)| t)
}

/// Snaps a moving clip interval `[raw_start_ms, raw_start_ms + duration_ms]` to `targets`
/// by checking both its left edge (`start`) and right edge (`end`).
///
/// Returns `Some((snapped_start_ms, guide_ms))` where `guide_ms` is the exact target edge
/// that engaged the magnetic snap.
#[must_use]
pub fn snap_range_ms(
    raw_start_ms: u64,
    duration_ms: u64,
    targets: &[u64],
    threshold_ms: u64,
) -> Option<(u64, u64)> {
    if threshold_ms == 0 || targets.is_empty() {
        return None;
    }
    let raw_end_ms = raw_start_ms.saturating_add(duration_ms);

    let left_snap = snap_position_ms(raw_start_ms, targets, threshold_ms)
        .map(|t| (raw_start_ms.abs_diff(t), t, t));

    let right_snap = snap_position_ms(raw_end_ms, targets, threshold_ms).and_then(|t| {
        let start = t.checked_sub(duration_ms)?;
        Some((raw_end_ms.abs_diff(t), start, t))
    });

    match (left_snap, right_snap) {
        (Some(l), Some(r)) => {
            if l.0 <= r.0 {
                Some((l.1, l.2))
            } else {
                Some((r.1, r.2))
            }
        }
        (Some(l), None) => Some((l.1, l.2)),
        (None, Some(r)) => Some((r.1, r.2)),
        (None, None) => None,
    }
}

#[cfg(test)]
mod snap_tests {
    use super::*;

    #[test]
    fn snaps_position_to_closest_target_within_threshold() {
        let targets = [0, 5_000, 12_500, 30_000];
        assert_eq!(snap_position_ms(29_750, &targets, 400), Some(30_000));
        assert_eq!(snap_position_ms(5_180, &targets, 400), Some(5_000));
        assert_eq!(snap_position_ms(8_000, &targets, 400), None);
    }

    #[test]
    fn snaps_moving_audio_range_on_both_left_and_right_edges() {
        let targets = [0, 10_000, 30_000];
        // Left edge near 10s
        assert_eq!(
            snap_range_ms(9_820, 8_000, &targets, 300),
            Some((10_000, 10_000))
        );
        // Right edge near 30s (raw_start = 21_900, raw_end = 29_900 -> start = 22_000, guide = 30_000)
        assert_eq!(
            snap_range_ms(21_900, 8_000, &targets, 300),
            Some((22_000, 30_000))
        );
    }

    #[test]
    fn absolute_audio_trim_clamps_without_oscillating() {
        let mut clip = AudioClip::new(PathBuf::from("song.mp3"), 2_000, 10_000, false).unwrap();
        clip.trim_start_to(5_000);
        assert_eq!(clip.start_ms, 5_000);
        assert_eq!(clip.source_start_ms, 3_000);
        assert_eq!(clip.end_ms(), 12_000);

        // Trimming to the same position again is idempotent
        clip.trim_start_to(5_000);
        assert_eq!(clip.start_ms, 5_000);
        assert_eq!(clip.end_ms(), 12_000);

        clip.trim_end_to(9_000);
        assert_eq!(clip.start_ms, 5_000);
        assert_eq!(clip.duration_ms, 4_000);
        assert_eq!(clip.end_ms(), 9_000);

        // Cannot shrink below 250ms
        clip.trim_end_to(5_050);
        assert_eq!(clip.duration_ms, 250);
    }
}
