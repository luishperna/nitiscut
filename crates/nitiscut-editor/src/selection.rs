//! Clip selection state supporting contextual single-clip (RF03) and batch (RF04) editing.

use nitiscut_domain::ClipId;
use std::collections::HashSet;

/// Tracks which base-track video clips are currently selected in the editor.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SelectionState {
    selected_clips: HashSet<ClipId>,
}

impl SelectionState {
    /// Creates an empty selection.
    #[must_use]
    pub fn new() -> Self {
        Self {
            selected_clips: HashSet::new(),
        }
    }

    /// Selects a single clip, replacing any previous selection (RF03).
    pub fn select_single(&mut self, id: ClipId) {
        self.selected_clips.clear();
        self.selected_clips.insert(id);
    }

    /// Toggles selection membership for a clip (multi-select).
    pub fn toggle(&mut self, id: ClipId) {
        if !self.selected_clips.remove(&id) {
            self.selected_clips.insert(id);
        }
    }

    /// Selects all provided clip IDs simultaneously (`Ctrl+A`, RF04).
    pub fn select_all(&mut self, ids: impl IntoIterator<Item = ClipId>) {
        self.selected_clips.clear();
        self.selected_clips.extend(ids);
    }

    /// Clears the current selection.
    pub fn clear(&mut self) {
        self.selected_clips.clear();
    }

    /// Removes any selected IDs that are no longer present in `valid_ids`.
    pub fn retain_valid(&mut self, valid_ids: &HashSet<ClipId>) {
        self.selected_clips.retain(|id| valid_ids.contains(id));
    }

    /// Returns `true` if `id` is currently selected.
    #[must_use]
    pub fn is_selected(&self, id: ClipId) -> bool {
        self.selected_clips.contains(&id)
    }

    /// Returns `true` if no clips are selected.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.selected_clips.is_empty()
    }

    /// Number of selected clips.
    #[must_use]
    pub fn len(&self) -> usize {
        self.selected_clips.len()
    }

    /// Returns `true` when more than one clip is selected (batch editing mode, RF04).
    #[must_use]
    pub fn is_batch(&self) -> bool {
        self.selected_clips.len() > 1
    }

    /// Returns all currently selected clip IDs.
    #[must_use]
    pub fn clip_ids(&self) -> Vec<ClipId> {
        self.selected_clips.iter().copied().collect()
    }
}
