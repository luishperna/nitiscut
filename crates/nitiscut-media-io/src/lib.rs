//! Media I/O bounded context: FFmpeg HW recording, export planner, and live voiceover (RF10).
//!
//! Export pipeline builder is implemented in TASK-06; recorder and voiceover in TASK-07.

/// Errors emitted by media recording, export, or voiceover adapters.
#[derive(Debug, thiserror::Error)]
pub enum MediaIoError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
