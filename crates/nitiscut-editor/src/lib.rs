//! Editor application layer (use cases, batch selection, layer management, Undo/Redo).
//!
//! Full editing use cases for RF01, RF03–RF08 are implemented in TASK-05.

/// Errors emitted by editor use cases.
#[derive(Debug, thiserror::Error)]
pub enum EditorError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
