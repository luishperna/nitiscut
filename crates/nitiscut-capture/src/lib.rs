//! Capture bounded context adapter (nokhwa video + cpal audio toggle, RF09).
//!
//! Concrete capture and zero-copy fan-out pipelines are implemented in TASK-03.

/// Errors emitted by the capture subsystem.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
