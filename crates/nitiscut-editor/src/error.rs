//! Typed errors for the editor application layer.

/// Errors emitted by editor use cases.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum EditorError {
    /// Underlying domain invariant violation.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),

    /// An operation requiring at least one selected clip was invoked with an empty selection.
    #[error("no video clips are currently selected")]
    NoClipsSelected,

    /// Undo was requested when the undo stack is empty.
    #[error("nothing to undo")]
    NothingToUndo,

    /// Redo was requested when the redo stack is empty.
    #[error("nothing to redo")]
    NothingToRedo,

    /// An edit operation targeted a locked track or layer.
    #[error("track is locked")]
    TrackLocked,
}
